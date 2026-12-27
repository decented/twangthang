//! Kill trial (automated part), the two-player phone-host case: a real
//! subprocess kill. A separate `twang-headless migration-host` process hosts
//! the room over localhost QUIC as a phone host does: it plays its own seat
//! (a `HostSelfRoute`, driven by a bot) and arms the room with the one other
//! device, the standby phone. This process drives that standby phone as the
//! app does (`ClientArming`, `ClientSwitch`, its own seat's
//! `ClientPlayerRoute` beside `LiveStandby`, then the takeover and the
//! successor), on its own thread as on its own phone, played by a bot too.
//!
//! The process-control barrier is the host's JSON stdout lines: `ready`
//! (address, LAN token, room code), `armed` (every human protected, its own
//! seat attached) and `playing` (the armed match is in play). Once the standby
//! phone also plays and has installed a few more armed commits, the host is
//! SIGKILLed. The only survivor is the standby phone's own seat: it must take
//! the successor's authoritative `Resume` within 1000 ms of the kill (measured
//! on the monotonic clock), in the same room code, session and match, on the
//! same seat. The host's player departs (retired at the takeover) and is
//! eliminated, which ends the duel, and the match then completes (results)
//! under the successor.
//!
//! Fidelity limit: the host side does not run the real Signet admission
//! (`migration-host` admits by a key allowlist and accepts any non-empty
//! attestation), while the standby verifies the host with the real verifier.
//!
//! Acceptance runs use a release build, as phones run: the default test
//! build's per-batch signing and hashing can stall the host's frames past the
//! 250 ms game/security skew budget.
//! `cargo test --release --locked -p twang-session --test migration sigkilled -- --ignored --nocapture`

use super::*;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use twang_session::migration::{
    ArmingState, BatchTime, ClientArming, ClientPlayerRoute, ClientSwitch, LiveStandby,
    LiveSuccessor, OriginalLink, OwnSeat, PromoteRefused, PromotedStandby, RunnerClock,
    SurvivorLinks, SwitchState,
};
use twang_session::{BotPlayer, HostPhase};

type Res<T> = std::result::Result<T, String>;

const TRIALS: usize = 10;
const RESUME_LIMIT_MS: u64 = 1000;
/// Standby installs after the device first plays before the kill.
const INSTALLS_BEFORE_KILL: u64 = 20;

fn hex_of(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A synthetic identity in `dir`: a runtime key stored there and a Signet
/// approval for Twang from a throwaway persona (the existing verifier
/// accepts it). Returns the identity and the attestation JSON.
fn synthetic_identity(dir: &std::path::Path) -> (Identity, String) {
    let runtime = Identity::load_or_create(dir).unwrap();
    let persona = nostr::Keys::generate();
    let event = decented_signet::attestation::unsigned_attestation(
        twang_session::net::APP_TAG,
        &persona.public_key(),
        &nostr::PublicKey::from_byte_array(runtime.pubkey().to_bytes()),
        unix_now(),
    )
    .sign_with_keys(&persona)
    .unwrap();
    let json = serde_json::to_string(&event).unwrap();
    (runtime.with_attestation(json.clone()), json)
}

// ─── the host process ──────────────────────────────────────────────────────

/// The host subprocess, its stdout lines (drained on a thread for its whole
/// life, so a full pipe can never stall it) and its stderr.
struct HostProcess {
    child: Child,
    lines: mpsc::Receiver<serde_json::Value>,
    stderr: Arc<Mutex<String>>,
    stdout: Arc<Mutex<Vec<String>>>,
    reaped: bool,
}

impl HostProcess {
    /// `minted`: the host mints its own attestation (`--test-identity`)
    /// instead of reading the one the test wrote.
    fn spawn(data_dir: &std::path::Path, standby: &str, seed: u64, minted: bool) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_twang-headless"))
            .arg("migration-host")
            .arg("--data-dir")
            .arg(data_dir)
            .args(["--standby", standby])
            .args(["--seed", &seed.to_string(), "--seconds", "300"])
            .args(minted.then_some("--test-identity"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn twang-headless");
        let (tx, lines) = mpsc::channel();
        let out = child.stdout.take().unwrap();
        let stdout = Arc::new(Mutex::new(Vec::new()));
        let log = stdout.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(|l| l.ok()) {
                log.lock().unwrap().push(line.clone());
                let value = serde_json::from_str(&line)
                    .unwrap_or_else(|_| serde_json::json!({"event":"text","line":line}));
                if tx.send(value).is_err() {
                    break;
                }
            }
        });
        let stderr = Arc::new(Mutex::new(String::new()));
        let mut err = child.stderr.take().unwrap();
        let sink = stderr.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 1024];
            while let Ok(n) = err.read(&mut buf) {
                if n == 0 {
                    break;
                }
                sink.lock()
                    .unwrap()
                    .push_str(&String::from_utf8_lossy(&buf[..n]));
            }
        });
        Self {
            child,
            lines,
            stderr,
            stdout,
            reaped: false,
        }
    }

    fn check_alive(&mut self) -> Res<()> {
        match self.child.try_wait() {
            Ok(Some(status)) => {
                self.reaped = true;
                Err(format!("the host exited early ({status})"))
            }
            _ => Ok(()),
        }
    }
}

impl Drop for HostProcess {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn fail(trial: usize, host: &HostProcess, what: impl std::fmt::Display) -> ! {
    let stdout = host.stdout.lock().map(|l| l.join("\n")).unwrap_or_default();
    let stderr = host.stderr.lock().map(|e| e.clone()).unwrap_or_default();
    panic!("trial {trial}: {what}\n--- host stdout ---\n{stdout}\n--- host stderr ---\n{stderr}")
}

// ─── the standby phone, driven as the app drives it ───────────────────────

/// The device's game-facing time: held through arming and the switch, then
/// continuous.
struct SessionTime {
    hold_from: Option<u64>,
    shift: u64,
}

impl SessionTime {
    fn at(&self, wall: u64) -> u64 {
        self.hold_from.unwrap_or(wall).saturating_sub(self.shift)
    }
    fn hold(&mut self, wall: u64) {
        self.hold_from.get_or_insert(wall);
    }
    fn release(&mut self, wall: u64) {
        if let Some(held) = self.hold_from.take() {
            self.shift += wall.saturating_sub(held);
        }
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "one short-lived stage per test takeover, which is itself boxed in its role"
)]
enum Stage {
    Driving(Recovery),
    Barrier(RecoveryBarrier),
}

struct Takeover {
    links: SurvivorLinks,
    stage: Stage,
    own: Option<OwnSeat>,
    own_frozen: u64,
    resume_host: Option<QuicHost>,
    descriptor: Descriptor,
}

struct Successor {
    live: LiveSuccessor,
    c: u64,
    resumed_local: u64,
    sec0: u64,
    descriptor: Descriptor,
}

enum Role {
    Arming(Box<ClientArming>),
    Switch(Box<ClientSwitch>),
    Remote(Box<ClientPlayerRoute>),
    Takeover(Box<Takeover>),
    Successor(Box<Successor>),
    Moving,
}

/// The match a client is in: seed, seats and start time.
type MatchMark = (u64, Vec<u8>, u64);

/// What the test reads of the device, written by the device thread after
/// every frame.
#[derive(Clone, Default)]
struct Status {
    role: &'static str,
    error: Option<String>,
    /// On its armed route, clock synced, in play.
    playing: bool,
    has_standby: bool,
    installs: u64,
    seat: Option<u8>,
    seat_name: Option<String>,
    mark: Option<MatchMark>,
    standby_logical: u64,
    standby_session: Option<String>,
    /// Monotonic time this device's own seat took the successor's `Resume`.
    resumed: Option<Instant>,
    /// The players retired at the takeover (recovery `Ready`).
    retired: Option<Vec<u64>>,
    own_player: Option<u64>,
    successor: Option<SuccessorView>,
    client_results: bool,
    max_gap_ms: u64,
    max_step_ms: u64,
}

#[derive(Clone, Debug)]
struct SuccessorView {
    phase: HostPhase,
    session: String,
    same_code: bool,
    term: u64,
    logical_ms: u64,
    failure: Option<String>,
    humans: usize,
    seats: Vec<(u8, String)>,
    start_at: Option<u64>,
    winner: Option<u8>,
    completed: bool,
    /// Every player of the match: slot, alive, lives.
    players: Vec<(u8, bool, u8)>,
    violations: usize,
    members: Vec<Option<[u8; 32]>>,
}

struct Device {
    cfg: NetConfig,
    identity: Identity,
    admission: PersonaCheck,
    code: String,
    host_pubkey: String,
    link: Arc<Mutex<QuicClient>>,
    me: Option<ClientSession>,
    hands: BotPlayer,
    clock: RunnerClock,
    time: SessionTime,
    role: Role,
    standby: Option<(LiveStandby, Descriptor)>,
    link_lost: bool,
    last_step: u64,
    status: Status,
    last_frame: Option<Instant>,
}

impl Device {
    fn services(&self) -> impl Fn() -> migration::Services {
        let admission = self.admission.clone();
        let keys = self.identity.keys().clone();
        move || migration::Services {
            admission: Some(admission.clone()),
            presence: Some(twang_session::presence::signer_from_keys(&keys)),
        }
    }

    fn start_standby(&mut self, arming: &mut ClientArming) -> Res<()> {
        if self.standby.is_some() {
            return Ok(());
        }
        let (Some(descriptor), Some(boot)) = (arming.descriptor(), arming.take_standby()) else {
            return Ok(());
        };
        let live = LiveStandby::new(
            descriptor.clone(),
            boot,
            self.identity.clone(),
            true,
            self.clock,
        )
        .map_err(|e| format!("standby runtime: {e}"))?;
        self.status.standby_session = Some(hex_of(&descriptor.root.session));
        self.standby = Some((live, descriptor));
        Ok(())
    }

    fn frame(&mut self) -> Res<()> {
        let start = Instant::now();
        if let Some(last) = self.last_frame {
            let gap = (start - last).as_millis() as u64;
            self.status.max_gap_ms = self.status.max_gap_ms.max(gap);
        }
        self.last_frame = Some(start);
        let result = self.drive();
        let took = start.elapsed().as_millis() as u64;
        self.status.max_step_ms = self.status.max_step_ms.max(took);
        self.observe();
        result
    }

    fn drive(&mut self) -> Res<()> {
        let wall = self.clock.now_ms();
        let now = self.time.at(wall);
        let role = std::mem::replace(&mut self.role, Role::Moving);
        self.role = match role {
            Role::Arming(arming) => self.drive_arming(arming, now, wall)?,
            Role::Switch(switch) => self.drive_switch(switch, wall)?,
            Role::Remote(route) => self.drive_remote(route, now, wall)?,
            Role::Takeover(t) => self.drive_takeover(t, now, wall)?,
            Role::Successor(room) => self.drive_successor(room, now, wall)?,
            Role::Moving => unreachable!(),
        };
        Ok(())
    }

    fn drive_arming(&mut self, mut arming: Box<ClientArming>, now: u64, wall: u64) -> Res<Role> {
        let me = self.me.as_mut().unwrap();
        let events = me.update(now);
        // The host the person accepts at the join: the synthetic host,
        // verified through the existing Signet verifier.
        if let ClientPhase::ConfirmHost(h) = me.phase() {
            if h.pubkey != self.host_pubkey {
                return Err(format!("an unexpected host {}", h.pubkey));
            }
            let key = unhex32(&h.pubkey);
            self.admission
                .check(Some(&PeerPersona {
                    pubkey: key,
                    attestation: h.attestation.clone(),
                    inbox_relays: h.inbox_relays.clone(),
                }))
                .map_err(|e| format!("the host's persona was refused: {e}"))?;
            me.confirm_host();
        }
        {
            let mut link = self.link.lock().unwrap();
            arming.poll(&mut link, &events, wall);
            if arming.consent_requested() {
                arming.answer(&mut link, true);
            }
        }
        if let Some((standby, _)) = self.standby.as_mut() {
            standby
                .poll()
                .map_err(|e| format!("standby while arming: {e}"))?;
        }
        Ok(match arming.state().clone() {
            ArmingState::AwaitingConsent | ArmingState::Activating => {
                self.time.hold(wall);
                Role::Arming(arming)
            }
            ArmingState::Armed => {
                self.time.hold(wall);
                self.start_standby(&mut arming)?;
                Role::Arming(arming)
            }
            ArmingState::Switching => {
                self.time.hold(wall);
                self.start_standby(&mut arming)?;
                match arming.take_switch(self.standby.as_ref().map(|s| &s.0)) {
                    Some(switch) => Role::Switch(Box::new(switch)),
                    None => Role::Arming(arming),
                }
            }
            state @ (ArmingState::Unprotected { .. } | ArmingState::Refused { .. }) => {
                return Err(format!("arming ended {state:?}"))
            }
            ArmingState::Idle | ArmingState::Asking => Role::Arming(arming),
        })
    }

    fn drive_switch(&mut self, mut switch: Box<ClientSwitch>, wall: u64) -> Res<Role> {
        if !switch.state().is_finished() {
            switch.poll(self.me.as_mut().unwrap());
        }
        if let Some((standby, _)) = self.standby.as_mut() {
            standby
                .poll()
                .map_err(|e| format!("standby while switching: {e}"))?;
        }
        Ok(match switch.state().clone() {
            SwitchState::Switching => Role::Switch(switch),
            SwitchState::Protected { .. } => {
                self.time.release(wall);
                let route = switch
                    .take_route()
                    .ok_or("switched without a route".to_owned())?;
                self.last_step = self.time.at(wall);
                Role::Remote(Box::new(route))
            }
            SwitchState::Unprotected { reason } => {
                return Err(format!("switch unprotected: {reason}"))
            }
        })
    }

    fn drive_remote(
        &mut self,
        mut route: Box<ClientPlayerRoute>,
        now: u64,
        wall: u64,
    ) -> Res<Role> {
        // The standby runtime first: everything queued is installed before
        // its watch is read (each install is the own seat's committed
        // progress), then promotion once its watch expired or the original
        // left.
        if let Some((standby, _)) = self.standby.as_mut() {
            for _ in 0..8 {
                match standby.poll() {
                    Ok(installed) => {
                        let idle = installed.is_empty();
                        for receipt in &installed {
                            self.status.installs += 1;
                            let _ = route.note_standby_install(receipt, now);
                        }
                        if idle && standby.queued_bytes() == 0 {
                            break;
                        }
                    }
                    Err(e) => return Err(format!("standby fault: {e}")),
                }
            }
            if let Some(error) = standby.failure() {
                return Err(format!("the standby latched {error}"));
            }
            let expired = standby.expired();
            if matches!(standby.original(), OriginalLink::Left) || expired == Ok(true) {
                let (live, descriptor) = self.standby.take().unwrap();
                match live.promote() {
                    Ok(promoted) => return self.begin_takeover(promoted, descriptor, *route),
                    Err(PromoteRefused {
                        standby: Some(back),
                        ..
                    }) => self.standby = Some((*back, descriptor)),
                    Err(PromoteRefused { error, .. }) => {
                        return Err(format!("the standby could not take over: {error}"))
                    }
                }
            }
        }
        if !self.link_lost {
            let me = self.me.as_mut().unwrap();
            let polled = route.poll(me, now, wall);
            if polled.error.is_some() {
                // A closed original before the watch fires is expected:
                // the standby runtime takes over.
                self.link_lost = true;
            }
        }
        if !self.link_lost {
            let me = self.me.as_mut().unwrap();
            let hands = &mut self.hands;
            match route.step(me, now, wall, |c| {
                hands.drive(c, now);
                Ok(())
            }) {
                Ok(step) => {
                    if !step.frozen {
                        self.last_step = now;
                    }
                }
                Err(_) => self.link_lost = true,
            }
        }
        Ok(Role::Remote(route))
    }

    fn begin_takeover(
        &mut self,
        mut promoted: PromotedStandby,
        descriptor: Descriptor,
        route: ClientPlayerRoute,
    ) -> Res<Role> {
        // `promote` took its own, later runner sample: poll on a fresh one.
        promoted
            .poll(self.clock.now_ms())
            .map_err(|e| format!("promoted poll: {e}"))?;
        let own_frozen = self.last_step;
        let (links, recovery) = SurvivorLinks::open(promoted.into_link())
            .map_err(|e| format!("survivor links: {e}"))?;
        let root = descriptor.root.clone();
        let image = SessionImage::decode(&root, recovery.sequencer().image())
            .map_err(|e| format!("image at C: {e}"))?;
        if !image.members.iter().any(|m| m.key == Some(root.standby)) {
            return Err("the standby's seat was not a member at C".into());
        }
        let (_original, endpoint) = route.into_parts();
        let own = OwnSeat::new(&descriptor, self.me.take().unwrap(), endpoint)
            .map_err(|e| format!("own seat: {e}"))?;
        self.status.own_player = Some(own.player());
        let resume_host = migration::start_resume_host(
            &self.cfg,
            &self.identity,
            "Resumed",
            &self.code,
            descriptor.clone(),
            recovery.promotion().clone(),
        )
        .map_err(|e| format!("resume host: {e}"))?;
        Ok(Role::Takeover(Box::new(Takeover {
            links,
            stage: Stage::Driving(recovery),
            own: Some(own),
            own_frozen,
            resume_host: Some(resume_host),
            descriptor,
        })))
    }

    fn drive_takeover(&mut self, t: Box<Takeover>, now: u64, wall: u64) -> Res<Role> {
        let Takeover {
            mut links,
            stage,
            mut own,
            own_frozen,
            resume_host,
            descriptor,
        } = *t;
        let keys = self.identity.keys().clone();
        let svc = self.services();
        let stage = match stage {
            Stage::Driving(mut recovery) => {
                match links
                    .drive(&mut recovery, own.as_mut(), &keys, now, wall, &svc)
                    .map_err(|e| format!("takeover drive: {e}"))?
                {
                    RecoveryPhase::Ready => {
                        let receipt = recovery.sequencer().receipt();
                        self.status.retired = Some(
                            receipt
                                .watermarks
                                .iter()
                                .filter(|m| m.retired)
                                .map(|m| m.player)
                                .collect(),
                        );
                        let mut barrier = links
                            .barrier(recovery, &keys, wall, &svc)
                            .map_err(|e| format!("barrier: {e}"))?;
                        if let Some(own) = own.as_mut() {
                            own.ready(&mut barrier, own_frozen, now, wall)
                                .map_err(|e| format!("own seat cut: {e}"))?;
                        }
                        Stage::Barrier(barrier)
                    }
                    _ => Stage::Driving(recovery),
                }
            }
            Stage::Barrier(mut barrier) => {
                if links
                    .drive_barrier(&mut barrier, wall)
                    .map_err(|e| format!("barrier drive: {e}"))?
                {
                    let c = barrier.promotion().final_receipt.logical_ms;
                    let (actor, _resume) = links
                        .resume(barrier, &keys, wall)
                        .map_err(|e| format!("resume: {e}"))?;
                    if let Some(own) = own.as_mut() {
                        own.resumed(c, now, Some(&mut self.hands))
                            .map_err(|e| format!("own seat resume: {e}"))?;
                        self.status.resumed.get_or_insert_with(Instant::now);
                    }
                    let resume_code = resume_host
                        .as_ref()
                        .and_then(|h| h.code().map(str::to_owned));
                    if resume_code.as_deref() != Some(self.code.as_str()) {
                        return Err(format!("the resume host serves {resume_code:?}"));
                    }
                    let live = links
                        .into_successor(actor, own, resume_host, keys)
                        .map_err(|e| format!("successor: {e}"))?;
                    return Ok(Role::Successor(Box::new(Successor {
                        live,
                        c,
                        resumed_local: now,
                        sec0: wall,
                        descriptor,
                    })));
                }
                Stage::Barrier(barrier)
            }
        };
        Ok(Role::Takeover(Box::new(Takeover {
            links,
            stage,
            own,
            own_frozen,
            resume_host,
            descriptor,
        })))
    }

    fn drive_successor(&mut self, mut room: Box<Successor>, now: u64, wall: u64) -> Res<Role> {
        room.live
            .poll(wall)
            .map_err(|e| format!("successor poll: {e}"))?;
        if room.live.own_client().is_some() {
            let hands = &mut self.hands;
            room.live
                .own_frame(now, |c| {
                    hands.drive(c, now);
                    Ok(())
                })
                .map_err(|e| format!("successor own seat: {e}"))?;
        }
        // At least one batch per frame, each at most 50 ms of game time;
        // the security time runs on the runner clock from `Resume`.
        let game = room.c + now.saturating_sub(room.resumed_local);
        for _ in 0..8 {
            let last = room.live.receipt().logical_ms;
            if last >= game {
                break;
            }
            let time = BatchTime::toward(last, game, room.sec0 + (game - room.c));
            if !room
                .live
                .stage(time, |_, _| Ok(()))
                .map_err(|e| format!("successor stage: {e}"))?
            {
                break;
            }
            room.live
                .commit(wall)
                .map_err(|e| format!("successor commit: {e}"))?;
        }
        room.live.flush(wall);
        Ok(Role::Successor(room))
    }

    /// The device's client, wherever its role keeps it.
    fn client(&self) -> Option<&ClientSession> {
        match &self.role {
            Role::Takeover(t) => t.own.as_ref().map(|o| o.client()),
            Role::Successor(s) => s.live.own_client(),
            _ => self.me.as_ref(),
        }
    }

    fn observe(&mut self) {
        let mut s = std::mem::take(&mut self.status);
        s.role = match &self.role {
            Role::Arming(_) => "arming",
            Role::Switch(_) => "switch",
            Role::Remote(_) => "remote",
            Role::Takeover(_) => "takeover",
            Role::Successor(_) => "successor",
            Role::Moving => "moving",
        };
        s.has_standby = self.standby.is_some();
        if let Some((standby, _)) = &self.standby {
            s.standby_logical = standby.receipt().logical_ms;
        }
        if let Some(client) = self.client() {
            s.seat = client.my_slot();
            s.seat_name = client.lobby().and_then(|l| {
                l.players
                    .iter()
                    .find(|p| Some(p.slot) == client.my_slot())
                    .map(|p| p.name.clone())
            });
            s.mark = client
                .start_info()
                .map(|i| (i.seed, i.slots.clone(), i.start_at));
            s.client_results = client.results().is_some();
            s.playing = matches!(self.role, Role::Remote(_))
                && client.clock().offset_ms().is_some()
                && matches!(client.phase(), ClientPhase::Playing);
        }
        if let Role::Successor(room) = &self.role {
            let authority = room.live.authority();
            let root = &room.descriptor.root;
            let summary = authority.summary();
            s.successor = Some(SuccessorView {
                phase: authority.phase(),
                session: hex_of(&root.session),
                same_code: room_code_hash(&self.code).is_ok_and(|h| h == root.code),
                term: room.live.receipt().term,
                logical_ms: room.live.receipt().logical_ms,
                failure: room.live.failure().map(|e| e.to_string()),
                humans: authority.human_count(),
                seats: authority
                    .lobby()
                    .players
                    .iter()
                    .map(|p| (p.slot, p.name.clone()))
                    .collect(),
                start_at: authority.match_state().map(|m| m.start_at),
                winner: summary.winner,
                completed: summary.completed,
                players: authority
                    .match_state()
                    .map(|m| {
                        m.players
                            .iter()
                            .map(|p| (p.slot, p.alive, p.lives))
                            .collect()
                    })
                    .unwrap_or_default(),
                violations: summary.violation_count,
                members: SessionImage::decode(root, room.live.image())
                    .map(|i| i.members.iter().map(|m| m.key).collect())
                    .unwrap_or_default(),
            });
        }
        self.status = s;
    }
}

/// The device's driver loop on its own thread, as on its own phone. The
/// device is built on its thread; the test reads only the [`Status`] it
/// writes after every frame. An error latches and the loop stops driving.
struct DeviceThread {
    status: Arc<Mutex<Status>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl DeviceThread {
    fn spawn(make: impl FnOnce() -> Device + Send + 'static) -> Self {
        let status = Arc::new(Mutex::new(Status::default()));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (shared, halt) = (status.clone(), stop.clone());
        let handle = std::thread::Builder::new()
            .name("standby phone".into())
            .spawn(move || {
                let mut device = make();
                while !halt.load(std::sync::atomic::Ordering::Relaxed) {
                    if device.status.error.is_none() {
                        if let Err(e) = device.frame() {
                            device.status.error = Some(format!(
                                "{e} (role {}, longest loop gap {} ms)",
                                device.status.role, device.status.max_gap_ms
                            ));
                        }
                    }
                    *shared.lock().unwrap() = device.status.clone();
                    std::thread::sleep(Duration::from_millis(1));
                }
            })
            .expect("spawn the device thread");
        Self {
            status,
            stop,
            handle: Some(handle),
        }
    }

    fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }
}

impl Drop for DeviceThread {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

// ─── one trial ─────────────────────────────────────────────────────────────

struct TrialResult {
    resume_ms: u64,
    signal: Option<i32>,
    same_code: bool,
    same_session: bool,
    same_match: bool,
    stable_seats: bool,
    host_player_departed: bool,
    completed: bool,
    invariants: Vec<String>,
    playing_commits: u64,
    loop_gap_ms: u64,
}

/// A trial's temporary directory, removed when the trial ends (also when it
/// fails).
struct TempDir(std::path::PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn kill_trial(trial: usize) -> TrialResult {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = TempDir(
        std::env::temp_dir().join(format!("twang-kill-{}-{trial}-{nanos}", std::process::id())),
    );
    let (host_dir, phone_dir) = (dir.0.join("host"), dir.0.join("phone"));
    std::fs::create_dir_all(&host_dir).unwrap();
    std::fs::create_dir_all(&phone_dir).unwrap();
    // Fresh synthetic identities, each in its own temporary directory. On
    // odd trials the host mints its own attestation for the runtime key
    // stored here (`--test-identity`), which the phone verifies for real.
    let minted = trial % 2 == 1;
    let (host_identity, host_attestation) = synthetic_identity(&host_dir);
    if !minted {
        std::fs::write(host_dir.join("attestation.json"), host_attestation).unwrap();
    }
    let (phone, _) = synthetic_identity(&phone_dir);
    let cfg = NetConfig::new(&phone_dir, twang_session::net::APP_TAG).lan_only();
    let mut host = HostProcess::spawn(
        &host_dir,
        &phone.pubkey().to_hex(),
        1000 + trial as u64,
        minted,
    );
    let started = Instant::now();
    let ready = loop {
        if let Ok(line) = host.lines.recv_timeout(Duration::from_millis(20)) {
            if line["event"] == "ready" {
                break line;
            }
        }
        if let Err(e) = host.check_alive() {
            fail(trial, &host, e);
        }
        if started.elapsed() > Duration::from_secs(15) {
            fail(trial, &host, "no ready line");
        }
    };
    let addr: std::net::SocketAddr = ready["addr"].as_str().unwrap().parse().unwrap();
    let token = ready["token"].as_str().unwrap().to_owned();
    let code = ready["room_code"].as_str().unwrap().to_owned();
    let host_pubkey = ready["host_pubkey"].as_str().unwrap().to_owned();
    assert_eq!(host_pubkey, host_identity.pubkey().to_hex());

    let (device_cfg, device_code, device_key) = (cfg.clone(), code.clone(), host_pubkey.clone());
    let device = DeviceThread::spawn(move || {
        let link = Arc::new(Mutex::new(QuicClient::new(decented_net::join_addr(
            &device_cfg,
            &phone,
            addr,
            &token,
        ))));
        let mut me = ClientSession::new(Box::new(ClientLink(link.clone())), "Backup", 1);
        let (key, signer) = twang_session::presence::signer_from_keys(phone.keys());
        me.set_presence_signer(key, signer);
        let admission = admission();
        let arming =
            ClientArming::new(&device_cfg, &phone, &device_code, &admission).rejoin(addr, &token);
        Device {
            cfg: device_cfg,
            identity: phone,
            admission,
            code: device_code,
            host_pubkey: device_key,
            link,
            me: Some(me),
            hands: BotPlayer::new(Difficulty::Hard, 77 + trial as u64),
            clock: RunnerClock::start(),
            time: SessionTime {
                hold_from: None,
                shift: 0,
            },
            role: Role::Arming(Box::new(arming)),
            standby: None,
            link_lost: false,
            last_step: 0,
            status: Status::default(),
            last_frame: None,
        }
    });

    // The barrier: the host's `armed` and `playing` lines, then the standby
    // phone playing on its armed route with a few more installs.
    let (mut armed, mut playing) = (None, None);
    let mut installs_at_play: Option<u64> = None;
    let before = loop {
        while let Ok(line) = host.lines.try_recv() {
            match line["event"].as_str() {
                Some("armed") => armed = Some(line),
                Some("playing") => playing = Some(line),
                Some("paused") => fail(trial, &host, format!("host paused: {line}")),
                _ => {}
            }
        }
        if let Err(e) = host.check_alive() {
            fail(
                trial,
                &host,
                format!("{e}; device {}", device.status().role),
            );
        }
        let status = device.status();
        if let Some(e) = &status.error {
            fail(trial, &host, format!("device: {e}"));
        }
        if playing.is_some() && status.playing && status.has_standby {
            let at = *installs_at_play.get_or_insert(status.installs);
            if status.installs >= at + INSTALLS_BEFORE_KILL {
                break status;
            }
        }
        if started.elapsed() > Duration::from_secs(90) {
            fail(
                trial,
                &host,
                format!(
                    "the armed match never reached the kill point (device {}, playing line {})",
                    status.role,
                    playing.is_some()
                ),
            );
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    let armed = armed.unwrap();
    let playing = playing.unwrap();
    let host_slot = playing["host_slot"].as_u64().map(|s| s as u8);
    let host_player = playing["host_player"].as_u64();

    // The kill: SIGKILL, timed on the monotonic clock.
    let killed_at = Instant::now();
    host.child.kill().expect("SIGKILL the host");
    let resumed = loop {
        let status = device.status();
        if let Some(e) = &status.error {
            fail(trial, &host, format!("device after the kill: {e}"));
        }
        if let Some(at) = status.resumed {
            break at;
        }
        if killed_at.elapsed() > Duration::from_secs(10) {
            fail(trial, &host, format!("no Resume (device {})", status.role));
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    // The Resume is stamped by the device thread when it installs it: one
    // stamped before the kill would mean the timing is not of this kill.
    if resumed < killed_at {
        fail(
            trial,
            &host,
            "the survivor's Resume is stamped before the kill",
        );
    }
    let resume_ms = resumed.duration_since(killed_at).as_millis() as u64;
    let status = host.child.wait().expect("reap the host");
    host.reaped = true;
    let after_resume = device.status();

    // The same match completes under the successor.
    let done = Instant::now();
    let last = loop {
        let status = device.status();
        if let Some(e) = &status.error {
            fail(trial, &host, format!("device under the successor: {e}"));
        }
        let results = status
            .successor
            .as_ref()
            .is_some_and(|s| s.phase == HostPhase::Results);
        if results && status.client_results {
            break status;
        }
        if done.elapsed() > Duration::from_secs(30) {
            fail(
                trial,
                &host,
                format!(
                    "the match never completed under the successor: {:?}",
                    status.successor
                ),
            );
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    drop(device);
    let successor = last.successor.clone().unwrap();
    let mark = before.mark.clone();

    let same_code = armed["room_code"] == code.as_str() && successor.same_code;
    let same_session = armed["session"] == successor.session.as_str()
        && before.standby_session.as_deref() == Some(successor.session.as_str());
    let same_match = mark.is_some()
        && after_resume.mark == mark
        && last.mark == mark
        && mark.as_ref().map(|m| m.0) == playing["seed"].as_u64()
        && successor.start_at == mark.as_ref().map(|m| m.2)
        && successor.logical_ms > before.standby_logical;
    let stable_seats = before.seat.is_some()
        && after_resume.seat == before.seat
        && last.seat == before.seat
        && before.seat != host_slot
        && successor.seats == vec![(before.seat.unwrap(), "Backup".to_owned())]
        && before.seat_name.as_deref() == Some("Backup");
    let host_player_departed = host_player.is_some()
        && last
            .retired
            .as_ref()
            .is_some_and(|r| r == &vec![host_player.unwrap()])
        && last.own_player.is_some_and(|p| Some(p) != host_player)
        && host_slot.is_some_and(|slot| successor.players.contains(&(slot, false, 0)));
    let completed = successor.completed
        && successor.phase == HostPhase::Results
        && successor.winner == before.seat
        && last.client_results;
    let mut invariants = Vec::new();
    if successor.term != 1 {
        invariants.push(format!("term {}", successor.term));
    }
    if let Some(f) = &successor.failure {
        invariants.push(format!("successor fault {f}"));
    }
    if successor.humans != 1 {
        invariants.push(format!("{} humans after the takeover", successor.humans));
    }
    if successor.violations != 0 {
        invariants.push(format!("{} ledger violations", successor.violations));
    }
    if successor.members != vec![Some(unhex32(armed["standby"].as_str().unwrap()))] {
        invariants.push(format!("members {:?}", successor.members));
    }
    if armed["all_protected"] != true
        || armed["own_seat"] != true
        || armed["host_member"] != true
        || armed["members"] != 2
        || armed["humans"] != 2
    {
        invariants.push(format!("armed line {armed}"));
    }
    let playing_commits = playing["playing_commits"].as_u64().unwrap_or(0);
    drop(host);
    drop(dir);
    TrialResult {
        resume_ms,
        signal: status.signal(),
        same_code,
        same_session,
        same_match,
        stable_seats,
        host_player_departed,
        completed,
        invariants,
        playing_commits,
        loop_gap_ms: last.max_gap_ms,
    }
}

/// Ten independent trials, each with fresh synthetic identities in fresh
/// temporary directories and a fresh host process: the two-player phone-host
/// case (the host plays its own seat; the standby phone is the only other
/// device). Each trial SIGKILLs the host in play; the standby phone's own
/// seat, the only survivor, must take the successor's `Resume` within
/// 1000 ms, and the match must then complete under the successor with the
/// host's player departed and eliminated. On odd trials the host mints its
/// own attestation (`--test-identity`), so the phone's real verifier checks a
/// minted one end to end.
#[test]
#[ignore = "ten real-time trials with a separate host process: run with --release --ignored"]
fn a_sigkilled_phone_host_process_is_taken_over_within_a_second_in_ten_trials() {
    let mut results = Vec::new();
    for trial in 1..=TRIALS {
        let t = Instant::now();
        let r = kill_trial(trial);
        println!(
            "TWANG KILL TRIAL {trial}/{TRIALS} signal={:?} playing_commits_before_kill={} resume_ms={} same_code={} same_session={} same_match={} stable_seats={} host_player_departed={} completed={} invariants={:?} max_loop_gap_ms={} wall_s={:.1}",
            r.signal,
            r.playing_commits,
            r.resume_ms,
            r.same_code,
            r.same_session,
            r.same_match,
            r.stable_seats,
            r.host_player_departed,
            r.completed,
            r.invariants,
            r.loop_gap_ms,
            t.elapsed().as_secs_f64()
        );
        results.push(r);
    }
    let per_trial: Vec<u64> = results.iter().map(|r| r.resume_ms).collect();
    let max_resume = *per_trial.iter().max().unwrap();
    let all = |f: fn(&TrialResult) -> bool| results.iter().all(f);
    let completed = results.iter().filter(|r| r.completed).count();
    let invariants_ok = results.iter().all(|r| r.invariants.is_empty());
    println!(
        "TWANG SUBPROCESS KILL trials={} max_resume_ms={max_resume} per_trial_ms={per_trial:?} same_code={} same_session={} same_match={} stable_seats={} host_player_departed={} completed={completed} sigkill={} invariants={}",
        results.len(),
        all(|r| r.same_code),
        all(|r| r.same_session),
        all(|r| r.same_match),
        all(|r| r.stable_seats),
        all(|r| r.host_player_departed),
        all(|r| r.signal == Some(9)),
        if invariants_ok { "ok" } else { "FAILED" }
    );
    assert_eq!(results.len(), TRIALS);
    assert!(
        max_resume <= RESUME_LIMIT_MS,
        "a resume took {max_resume} ms"
    );
    assert!(all(|r| r.signal == Some(9)), "the host was not SIGKILLed");
    assert!(all(|r| r.same_code), "room code changed");
    assert!(all(|r| r.same_session), "session changed");
    assert!(all(|r| r.same_match), "match changed");
    assert!(all(|r| r.stable_seats), "seats moved");
    assert!(
        all(|r| r.host_player_departed),
        "the host's player did not depart"
    );
    assert_eq!(completed, TRIALS, "a match did not complete");
    assert!(invariants_ok, "invariants failed");
}
