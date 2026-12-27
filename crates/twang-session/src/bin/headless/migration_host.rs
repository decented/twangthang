//! `twang-headless migration-host`: a phone-like host process for the host
//! migration kill trial. Test harness only — not for real rooms: it
//! admits by a key allowlist (or, with `--standby any`, every human) and
//! accepts any non-empty attestation.
//!
//! It hosts a LAN room with its own playing seat (as a phone host does: a
//! loopback client next to the room's QUIC listener, played by a bot), waits
//! for `--players` humans (its own seat included; default 2, a duel; more
//! play the regular party match) to be seated with the chosen standby device
//! among them, arms the room with it over the room's own messages, switches
//! to protected play, attaches its own seat (`HostSwitch::attach_own`),
//! starts the match in the first armed batch and hosts it as the armed
//! original (`LivePrimary`, the `HostPlayerRoute`s and its `HostSelfRoute`),
//! the way the app's `drive_host_armed` does, until it is killed or
//! `--seconds` pass.
//!
//! Its stdout carries one JSON line per barrier, flushed at once, for the test
//! process: `ready` (address, LAN token, room code), `armed` (session, every
//! human protected, its own seat attached) and `playing` (the armed match is
//! in play with balls on the field). `paused` reports a fault with the
//! longest frame gap and per-step maxima; `stopped` ends a run that was not
//! killed.
//!
//! Synthetic identity: the runtime key under `--data-dir`
//! (`Identity::load_or_create`) and its Signet attestation from
//! `<data-dir>/attestation.json`, both written there by the test; with
//! `--test-identity` the host mints that attestation itself at start-up,
//! from a throwaway persona, as the tests do. The host admits only the pinned
//! `--standby` key and its own (each with an attestation), proven by the QUIC
//! handshake; with `--standby any` it admits any human whose attestation
//! passes the real Signet verifier, and the standby is the other admitted
//! human with the lowest peer id (the first to finish the QUIC handshake;
//! phones, whose runtime keys are not known in advance). The room has
//! `--players` seats, so a stray joiner is refused rather than stalling the
//! lobby. The devices verify the host's attestation. Fidelity limit: with a
//! pinned standby the host side does not run the real Signet admission,
//! while the standby verifies the host with the real verifier.
//!
//! Phones: `--lan-port 7715` (the discovery port the app listens on) lets
//! them find the room, and `--lobby-seconds` (default 60; lobby, arming and
//! switch together, timed from just before the room opens) leaves time to
//! join them by hand.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use decented_net::migration::{Error, PlayerQueue, SessionImage};
use decented_net::{Identity, RoomInfo};
use serde_json::json;
use twang_core::Difficulty;
use twang_session::migration::{
    ArmingState, BatchTime, HostArming, HostSwitch, RunnerClock, RuntimeEvent, SwitchState,
};
use twang_session::net::QuicHost;
use twang_session::presence::signer_from_keys;
use twang_session::transport::{HostNetEvent, HostTransport, PeerKey};
use twang_session::{
    BotCrew, BotPlayer, ClientSession, HostAuthority, HostConfig, HostPhase, LoopClock,
    LoopbackConfig, LoopbackHub, MuxHostTransport, PeerPersona, PersonaCheck,
};

/// Armed commits in play (balls on the field) before the `playing` line.
const PLAYING_COMMITS: u64 = 20;

pub struct MigrationArgs {
    pub data_dir: PathBuf,
    pub standby: String,
    pub seed: Option<u64>,
    pub seconds: u64,
    /// The humans the lobby waits for, the host's own seat included.
    pub players: usize,
    /// The LAN beacon port; a free one when `None`.
    pub lan_port: Option<u16>,
    /// Mint the host's own attestation instead of reading
    /// `<data-dir>/attestation.json`.
    pub test_identity: bool,
    /// Lobby, arming and switch together must finish within this, timed
    /// from just before the room opens (before `ready`).
    pub lobby_seconds: u64,
}

/// Who may stand by: one pinned runtime key, or (`any`) the first other
/// human seated in the full lobby.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standby {
    Any,
    Key([u8; 32]),
}

impl Standby {
    pub fn parse(text: &str) -> Option<Standby> {
        if text == "any" {
            return Some(Standby::Any);
        }
        unhex32(text).map(Standby::Key)
    }

    /// Whether a peer presenting `key` is a player of this room.
    fn admits(&self, own: [u8; 32], key: [u8; 32]) -> bool {
        match self {
            Standby::Any => true,
            Standby::Key(standby) => key == own || key == *standby,
        }
    }

    /// The standby among the room's admitted peers (peer, runtime key), in
    /// the order given: lowest peer id first, i.e. QUIC handshake order.
    fn pick(
        &self,
        own: [u8; 32],
        peers: impl IntoIterator<Item = (PeerKey, [u8; 32])>,
    ) -> Option<PeerKey> {
        peers
            .into_iter()
            .find(|&(_, key)| match self {
                Standby::Any => key != own,
                Standby::Key(standby) => key == *standby,
            })
            .map(|(peer, _)| peer)
    }
}

/// Whether a peer presenting `key` and `attestation` may join this room. A
/// pinned standby and the host's own (in-process) seat need a non-empty
/// attestation; under `--standby any` every other human's must pass the real
/// Signet verifier for this app and that key.
fn admit(
    standby: Standby,
    own: [u8; 32],
    key: [u8; 32],
    attestation: Option<&str>,
    now: u64,
) -> Result<(), String> {
    if !standby.admits(own, key) {
        return Err("not a player of this test room".into());
    }
    let attestation = match attestation {
        Some(a) if !a.is_empty() => a,
        _ => return Err("missing attestation".into()),
    };
    if standby != Standby::Any || key == own {
        return Ok(());
    }
    let runtime = nostr::PublicKey::from_byte_array(key);
    decented_signet::attestation::verify_attestation(
        twang_session::net::APP_TAG,
        attestation,
        &runtime,
        now,
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The lobby is full: every expected human joined and is seated.
fn lobby_full(players: usize, humans: usize, seated: usize) -> bool {
    humans == players && seated == players
}

/// The LAN beacon port: the explicit one, or a free port so trials never
/// share one.
fn beacon_port(explicit: Option<u16>) -> Result<u16, String> {
    if let Some(port) = explicit {
        return Ok(port);
    }
    UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
        .and_then(|s| s.local_addr())
        .map_err(|e| e.to_string())
        .map(|a| a.port())
}

/// The host's runtime key under `dir` and its Signet attestation: minted
/// for that key by a throwaway persona with `test_identity`, else read from
/// `<dir>/attestation.json`.
fn host_identity(dir: &std::path::Path, test_identity: bool) -> Result<Identity, String> {
    if test_identity {
        let runtime = Identity::load_or_create(dir).map_err(|e| format!("identity: {e}"))?;
        let persona = nostr::Keys::generate();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_secs();
        let event = decented_signet::attestation::unsigned_attestation(
            twang_session::net::APP_TAG,
            &persona.public_key(),
            &nostr::PublicKey::from_byte_array(runtime.pubkey().to_bytes()),
            now,
        )
        .sign_with_keys(&persona)
        .map_err(|e| e.to_string())?;
        let json = serde_json::to_string(&event).map_err(|e| e.to_string())?;
        return Ok(runtime.with_attestation(json));
    }
    let attestation = std::fs::read_to_string(dir.join("attestation.json"))
        .map_err(|e| format!("Missing synthetic attestation in --data-dir ({e})"))?;
    Ok(Identity::load_or_create(dir)
        .map_err(|e| format!("identity: {e}"))?
        .with_attestation(attestation.trim().to_owned()))
}

/// One machine-readable stdout line, flushed at once: the test process reads
/// these lines as its process-control barrier.
fn emit(value: serde_json::Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex32(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

/// The room's listener, shared by the authority (through the mux) and the
/// migration coordinators, and the peers that ever joined it.
#[derive(Clone)]
struct NetworkHost(Arc<Mutex<QuicHost>>, Arc<Mutex<BTreeSet<PeerKey>>>);

impl HostTransport for NetworkHost {
    fn poll(&mut self) -> Option<HostNetEvent> {
        let event = self.0.lock().unwrap().poll()?;
        if let HostNetEvent::Joined { peer, .. } = &event {
            self.1.lock().unwrap().insert(*peer);
        }
        Some(event)
    }
    fn send_reliable(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        self.0.lock().unwrap().send_reliable(peer, bytes);
    }
    fn send_lossy(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        self.0.lock().unwrap().send_lossy(peer, bytes);
    }
    fn kick(&mut self, peer: PeerKey) {
        self.0.lock().unwrap().kick(peer);
    }
    fn disconnect(&mut self, peer: PeerKey) {
        self.0.lock().unwrap().disconnect(peer);
    }
    fn confirm_timeout(&mut self, peer: PeerKey) {
        self.0.lock().unwrap().confirm_timeout(peer);
    }
    fn set_open(&mut self, open: bool) {
        self.0.lock().unwrap().set_open(open);
    }
    fn set_open_keeping_token(&mut self, open: bool) {
        self.0.lock().unwrap().set_open_keeping_token(open);
    }
    fn rtt_ms(&self, peer: PeerKey) -> Option<u32> {
        self.0.lock().unwrap().rtt_ms(peer)
    }
    fn shutdown(&mut self) {
        self.0.lock().unwrap().shutdown();
    }
}

/// The device's game-facing time, as the app keeps it: held from the frozen
/// lobby through arming and the switch, then continuous (the armed room
/// resumes at the frozen lobby's time).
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
    /// Hold back `ms` of game time (what `LivePrimary::pace` capped): the
    /// clock reads that much less from now on and stays continuous.
    fn absorb(&mut self, ms: u64) {
        self.shift += ms;
    }
}

pub fn run(a: &MigrationArgs) -> Result<(), String> {
    let dir = &a.data_dir;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let standby = Standby::parse(&a.standby).ok_or("Invalid --standby public key")?;
    let identity = host_identity(dir, a.test_identity)?;
    let own_key = identity.pubkey().to_bytes();
    let mut cfg = twang_session::net::net_config(dir).lan_only();
    cfg.lan_port = beacon_port(a.lan_port)?;
    let setup_cap = Duration::from_secs(a.lobby_seconds);
    let admission = PersonaCheck::new(move |p| {
        admit(
            standby,
            own_key,
            p.pubkey,
            p.attestation.as_deref(),
            unix_now(),
        )
    });

    let handle = decented_net::host(
        &cfg,
        &identity,
        RoomInfo {
            name: "Headless migration".into(),
            // No seat for a stray joiner: the lobby waits for exactly this many.
            max_players: a.players as u8,
        },
    );
    let network = NetworkHost(
        Arc::new(Mutex::new(QuicHost::new(handle))),
        Arc::new(Mutex::new(BTreeSet::new())),
    );
    let runner = RunnerClock::start();
    let seed = a.seed.unwrap_or(7);
    let hub = LoopbackHub::new(LoopClock::real(), seed);
    let mut host = HostAuthority::new(
        Box::new(MuxHostTransport::new(hub.host(), Box::new(network.clone()))),
        HostConfig {
            room_name: "Headless migration".into(),
            require_persona: Some(admission.clone()),
            host_pubkey: Some(own_key),
            seed: Some(seed),
            ..HostConfig::default()
        },
    );
    let (key, signer) = signer_from_keys(identity.keys());
    host.set_presence_signer(key, signer);
    // The host's own seat, as on a phone host: a loopback client.
    let mut me = ClientSession::new(
        Box::new(hub.connect_as(
            LoopbackConfig::PERFECT,
            Some(PeerPersona {
                pubkey: own_key,
                attestation: identity.attestation().map(str::to_owned),
                inbox_relays: Vec::new(),
            }),
        )),
        "Host",
        0,
    );
    me.set_host_seat(own_key);
    let (key, signer) = signer_from_keys(identity.keys());
    me.set_presence_signer(key, signer);
    let mut bots = BotCrew::new(hub, Difficulty::Normal, seed);
    // Plays the host's seat: it acts only in the 3-2-1 and in play.
    let mut hands = BotPlayer::new(Difficulty::Hard, seed ^ 0x5eed);
    let mut time = SessionTime {
        hold_from: None,
        shift: 0,
    };

    // Ready: the listener's loopback address, LAN token and room code.
    let wait = Instant::now();
    let (addr, token, code) = loop {
        let wall = runner.now_ms();
        host.update(wall);
        me.update(wall);
        {
            let n = network.0.lock().unwrap();
            if let Some(e) = n.failure() {
                return Err(format!("The room failed to open: {e}"));
            }
            if n.is_ready() {
                let h = n.handle().ok_or("Missing host handle")?;
                let port = h.local_addr().ok_or("Missing listening address")?.port();
                break (
                    SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port),
                    h.lan_token(),
                    h.code().to_string(),
                );
            }
        }
        if wait.elapsed() > Duration::from_secs(10) {
            return Err("The room never opened".into());
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    emit(
        json!({"event":"ready","addr":addr.to_string(),"token":token,"room_code":code,
        "host_pubkey":hex(&own_key),"synthetic_identity":true,"pid":std::process::id()}),
    );

    // The lobby: every expected human seated (the host's seat among them),
    // the standby among them.
    let selected = loop {
        let wall = runner.now_ms();
        host.update(wall);
        bots.update(wall);
        me.update(wall);
        let seated = me.lobby().map_or(0, |l| l.players.len());
        if lobby_full(a.players, host.human_count(), seated) {
            let n = network.0.lock().unwrap();
            let peers = network.1.lock().unwrap();
            let admitted = peers.iter().filter_map(|&peer| {
                n.migration_peer_key(peer, &admission)
                    .ok()
                    .map(|key| (peer, key))
            });
            if let Some(peer) = standby.pick(own_key, admitted) {
                break peer;
            }
        }
        if wait.elapsed() > setup_cap {
            return Err(format!(
                "The lobby timed out with {} humans",
                host.human_count()
            ));
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    let host_slot = me.my_slot().ok_or("The host has no seat")?;

    // Arming over the room's own messages, then the switch.
    let mut arming = HostArming::start(
        &mut host,
        &bots,
        &mut network.0.lock().unwrap(),
        &cfg,
        &identity,
        selected,
    );
    let armed = loop {
        let wall = runner.now_ms();
        let now = time.at(wall);
        host.update(now);
        if !host.migration_frozen() {
            bots.update(now);
        }
        me.update(now);
        let state = arming
            .poll(&mut host, &mut bots, &mut network.0.lock().unwrap(), wall)
            .clone();
        if host.migration_frozen() {
            time.hold(wall);
        }
        match state {
            ArmingState::Armed => break arming.take_armed().ok_or("Armed without a room")?,
            ArmingState::Refused { reason } | ArmingState::Unprotected { reason } => {
                return Err(format!("Arming failed: {reason}"))
            }
            _ => {}
        }
        if wait.elapsed() > setup_cap {
            return Err(format!("Arming timed out in {state:?}"));
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    let mut switch = HostSwitch::start(
        &mut host,
        &mut bots,
        &mut network.0.lock().unwrap(),
        armed,
        &identity,
        runner,
    );
    let unprotected = loop {
        let wall = runner.now_ms();
        let now = time.at(wall);
        host.update(now);
        me.update(now);
        switch.poll(&mut host, &mut bots, &mut network.0.lock().unwrap(), wall);
        match switch.state().clone() {
            SwitchState::Switching => {}
            SwitchState::Protected { unprotected } => break unprotected,
            SwitchState::Unprotected { reason } => return Err(format!("Switch failed: {reason}")),
        }
        if wait.elapsed() > setup_cap {
            return Err("The switch timed out".into());
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    time.release(runner.now_ms());
    // The phone host's own seat joins in process, before the first armed
    // commit.
    let own_seat = switch.attach_own(&mut me);
    let (mut live, mut routes) = switch.take_room().ok_or("No armed room")?;
    let root = switch.descriptor().root.clone();
    // The lobby authority stays frozen (superseded) and is never updated
    // again; the armed room owns the pinned listener.
    let base = SessionImage::decode(&root, live.primary().committed_image())
        .map_err(|e| format!("The armed image: {e}"))?
        .logical_ms;
    let names: Vec<String> = unprotected
        .iter()
        .map(|u| format!("{}: {}", u.name, u.reason))
        .chain(own_seat.as_ref().err().map(|e| format!("own seat: {e}")))
        .collect();
    let host_player = root
        .members
        .iter()
        .find(|m| m.key == Some(root.host))
        .map(|m| m.player);
    let token_rotated = network
        .0
        .lock()
        .unwrap()
        .handle()
        .is_none_or(|h| h.lan_token() != token);
    emit(
        json!({"event":"armed","room_code":code,"session":hex(&root.session),
        "standby":hex(&root.standby),"members":root.members.len(),
        "humans":live.authority().human_count(),"host_member":host_player.is_some(),
        "host_player":host_player,"host_slot":host_slot,"own_seat":own_seat.is_ok(),
        "routes":routes.len(),"lan_token_rotated":token_rotated,
        "all_protected":names.is_empty(),"unprotected":names,"base_ms":base}),
    );
    let mut own = own_seat.map_err(|e| format!("The host's own seat was refused: {e}"))?;
    if !names.is_empty() {
        return Err("Not every human is protected".into());
    }

    // The armed original, as the app's host frame drives it.
    let mut start_pending = true;
    let mut playing_commits = 0u64;
    let mut playing_sent = false;
    let mut commits = 0u64;
    let mut paused: Option<String> = None;
    // The longest gap between two armed frames: a stall over the 250 ms
    // game/security budget pauses the room as skew.
    let (mut last_frame, mut max_gap_ms) = (runner.now_ms(), 0u64);
    // The soft behind pause (`LivePrimary::behind`): since when, and how
    // many times it showed.
    let (mut behind_since, mut behind_pauses) = (None::<u64>, 0u64);
    // The longest time each step of the frame took: own seat, pair link
    // (probe and poll with publish), listener and routes, own seat's
    // outputs, stage, and the sleep between frames.
    let mut step_ms = [0u64; 6];
    let mut lap = Instant::now();
    let mut step = |i: usize, step_ms: &mut [u64; 6]| {
        step_ms[i] = step_ms[i].max(lap.elapsed().as_millis() as u64);
        lap = Instant::now();
    };
    while runner.now_ms() < a.seconds * 1000 {
        let wall = runner.now_ms();
        max_gap_ms = max_gap_ms.max(wall - last_frame);
        last_frame = wall;
        // Paced to the commits: while they are late the game clock holds at
        // 250 ms past the last one, then runs on from there (no jump). The
        // next batch declares the hold; security time stays `wall`.
        let (now, game) = if paused.is_none() {
            let raw = time.at(wall).max(base);
            let game = live.pace(raw);
            time.absorb(raw - game);
            (time.at(wall), game)
        } else {
            let now = time.at(wall);
            (now, now.max(base))
        };
        step(5, &mut step_ms);
        let mut fault = |e: &dyn std::fmt::Display| {
            paused.get_or_insert_with(|| e.to_string());
        };
        // The own seat first: its intents and views join this frame's batch.
        if let Err(e) = own.step(&mut me, live.primary(), now, wall, |c| {
            hands.drive(c, now);
            Ok(())
        }) {
            log::warn!("the host's own seat frame failed: {e}");
        }
        step(0, &mut step_ms);
        let mut net = network.0.lock().unwrap();
        if let Err(e) = live.probe() {
            log::debug!("probe: {e}");
        }
        match live.poll() {
            Ok(events) => {
                for event in events {
                    match event {
                        RuntimeEvent::Committed {
                            outputs,
                            selected_views,
                            ..
                        } => {
                            commits += 1;
                            let departed = live.departed().to_vec();
                            for route in routes.iter_mut() {
                                match route.refresh(live.primary()) {
                                    Ok(()) => {}
                                    Err(Error::Closed) if departed.contains(&route.player()) => {}
                                    Err(e) => log::debug!("route refresh: {e}"),
                                }
                                route.discard_views(&selected_views);
                                if let Err(e) =
                                    route.publish(&mut net, live.primary(), &outputs, wall)
                                {
                                    log::debug!("route publish: {e}");
                                }
                            }
                            if let Err(e) = own.refresh(live.primary()) {
                                log::warn!("own seat refresh: {e}");
                            }
                            own.discard_views(&selected_views);
                            if let Err(e) = own.publish(live.primary(), &outputs, wall) {
                                log::warn!("own seat publish: {e}");
                            }
                            let authority = live.authority();
                            let balls = authority.phase() == HostPhase::Playing
                                && authority.ledger().iter().any(|(_, s)| {
                                    matches!(s, twang_session::BallState::OnField(_))
                                });
                            if balls {
                                playing_commits += 1;
                            }
                        }
                        RuntimeEvent::Membership(certificate) => {
                            match live.route_membership(&net, &certificate) {
                                Ok(_) => {
                                    for route in routes.iter_mut() {
                                        let _ = route.update_membership(&certificate);
                                    }
                                }
                                Err(e) => log::warn!("membership not routed: {e}"),
                            }
                        }
                        RuntimeEvent::Promoted(_) => {
                            fault(&"superseded: the standby took over");
                        }
                    }
                }
            }
            Err(e) => log::debug!("armed poll: {e}"),
        }
        step(1, &mut step_ms);
        // The pinned listener: player frames, dropped links (they park),
        // and late re-dials after the switch's route window.
        while let Some(event) = net.poll() {
            match event {
                HostNetEvent::Reliable { peer, bytes } => {
                    if let Some(route) = routes
                        .iter_mut()
                        .find(|r| r.peer() == peer && r.failure().is_none())
                    {
                        let _ = route.receive(&net, &bytes, wall, live.primary());
                    }
                }
                HostNetEvent::Left { peer } => {
                    if let Some(route) = routes.iter_mut().find(|r| r.peer() == peer) {
                        route.link_dropped(wall, &mut live);
                    }
                }
                HostNetEvent::Joined { peer, .. } => {
                    match live.attach_route(&net, peer, &admission) {
                        Ok(route) => routes.push(route),
                        Err(e) => {
                            log::info!("a pinned connection was refused: {e}");
                            net.disconnect(peer);
                        }
                    }
                }
                HostNetEvent::Lossy { .. } => {}
            }
        }
        for route in routes.iter_mut().filter(|r| r.failure().is_none()) {
            match route.poll(&net, wall, live.primary()) {
                Ok(_) if route.drained() => {}
                Ok(_) => {
                    if let Err(e) = route.flush(&mut net, wall) {
                        log::debug!("route flush: {e}");
                    }
                }
                Err(e) => log::debug!("route poll: {e}"),
            }
        }
        drop(net);
        step(2, &mut step_ms);
        // The own seat applies what this frame published and acknowledges it.
        if let Some(e) = own.poll(&mut me, live.primary(), now, wall).error {
            log::warn!("own seat poll: {e}");
        }
        step(3, &mut step_ms);
        // One batch at the armed game time; after a hitch, back-to-back
        // batches of at most 50 ms. The security time is the real monotonic
        // clock, never the held game time.
        if paused.is_none() && live.failure().is_none() && !live.has_pending() {
            let committed = live.primary().receipt().logical_ms;
            let time = BatchTime::toward(committed, game, wall);
            let mut queues: Vec<&PlayerQueue> = routes.iter().map(|r| r.queue()).collect();
            queues.push(own.queue());
            let start = start_pending;
            let staged = live.stage(time, &queues, &BTreeMap::new(), |h, _| {
                if start {
                    let _ = h.start(time.logical_ms);
                }
                Ok(())
            });
            drop(queues);
            match staged {
                Ok(true) => start_pending = false,
                Ok(false) => {}
                Err(e) => log::debug!("stage: {e}"),
            }
        }
        if let Some(e) = live.failure().cloned() {
            paused.get_or_insert_with(|| e.to_string());
        }
        let committed = live.primary().receipt().logical_ms;
        match (live.behind(), behind_since) {
            (true, None) => {
                behind_since = Some(wall);
                behind_pauses += 1;
                emit(
                    json!({"event":"behind","committed_ms":committed,"game_ms":game,
                    "pending":live.has_pending()}),
                );
            }
            (false, Some(since)) => {
                behind_since = None;
                emit(
                    json!({"event":"caught_up","committed_ms":committed,"game_ms":game,
                    "behind_ms":wall - since}),
                );
            }
            _ => {}
        }
        step(4, &mut step_ms);
        if let Some(reason) = &paused {
            emit(
                json!({"event":"paused","reason":reason,"max_frame_gap_ms":max_gap_ms,
                "committed_ms":committed,"game_ms":game,"behind_pauses":behind_pauses,
                "step_max_ms":step_ms,"steps":["own_step","pair_link","listener_routes",
                "own_poll","stage","sleep"]}),
            );
            return Err(format!("The armed room paused: {reason}"));
        }
        if !playing_sent && playing_commits >= PLAYING_COMMITS {
            if let Some(info) = me.start_info() {
                playing_sent = true;
                emit(json!({"event":"playing","commits":commits,
                    "playing_commits":playing_commits,"seed":info.seed,
                    "slots":info.slots,"start_at":info.start_at,"host_slot":host_slot,
                    "host_player":own.player(),"client_phase":format!("{:?}", me.phase()),
                    "logical_ms":live.primary().receipt().logical_ms,
                    "max_frame_gap_ms":max_gap_ms,"step_max_ms":step_ms}));
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    emit(json!({"event":"stopped","commits":commits,"behind_pauses":behind_pauses}));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN: [u8; 32] = [1; 32];
    const PEER_B: [u8; 32] = [2; 32];
    const PEER_C: [u8; 32] = [3; 32];

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("twang-mh-{tag}-{}-{nanos}", std::process::id()))
    }

    #[test]
    fn standby_any_admits_every_attested_human_and_picks_the_first_other() {
        let any = Standby::parse("any").expect("--standby any parses");
        assert_eq!(any, Standby::Any);
        assert!(any.admits(OWN, OWN) && any.admits(OWN, PEER_B) && any.admits(OWN, PEER_C));
        // Lowest peer id first, never the host's own key.
        assert_eq!(any.pick(OWN, [(4, OWN), (5, PEER_C), (6, PEER_B)]), Some(5));
        assert_eq!(any.pick(OWN, [(4, OWN)]), None);
    }

    #[test]
    fn a_hex_standby_still_filters() {
        let pinned = Standby::parse(&hex(&PEER_C)).expect("a hex key parses");
        assert_eq!(pinned, Standby::Key(PEER_C));
        assert!(pinned.admits(OWN, OWN) && pinned.admits(OWN, PEER_C));
        assert!(
            !pinned.admits(OWN, PEER_B),
            "an unpinned key is not a player"
        );
        assert_eq!(pinned.pick(OWN, [(4, PEER_B), (5, PEER_C)]), Some(5));
        assert_eq!(pinned.pick(OWN, [(4, PEER_B)]), None);
        assert_eq!(Standby::parse("not-a-key"), None);
    }

    #[test]
    fn standby_any_admits_only_a_verifying_attestation() {
        let dir = temp_dir("admit");
        std::fs::create_dir_all(&dir).unwrap();
        let phone = host_identity(&dir, true);
        let _ = std::fs::remove_dir_all(&dir);
        let phone = phone.expect("a minted identity");
        let (key, good) = (phone.pubkey().to_bytes(), phone.attestation().unwrap());
        let now = unix_now();
        assert_eq!(admit(Standby::Any, OWN, key, Some(good), now), Ok(()));
        assert!(
            admit(Standby::Any, OWN, key, Some("garbage"), now).is_err(),
            "a garbage attestation is refused under any"
        );
        assert!(
            admit(Standby::Any, OWN, PEER_B, Some(good), now).is_err(),
            "another key's attestation is refused under any"
        );
        assert!(admit(Standby::Any, OWN, key, None, now).is_err());
        // A pinned key keeps today's check: any non-empty attestation.
        assert_eq!(
            admit(Standby::Key(PEER_B), OWN, PEER_B, Some("garbage"), now),
            Ok(())
        );
        assert!(admit(Standby::Key(PEER_B), OWN, key, Some(good), now).is_err());
    }

    #[test]
    fn the_lobby_waits_for_every_expected_human() {
        assert!(lobby_full(2, 2, 2));
        assert!(!lobby_full(3, 2, 2), "--players 3 waits for a third human");
        assert!(!lobby_full(3, 3, 2), "--players 3 waits for the third seat");
        assert!(
            lobby_full(3, 3, 3),
            "--players 3 is full with three humans seated"
        );
    }

    #[test]
    fn an_explicit_lan_port_is_the_beacon_port() {
        assert_eq!(beacon_port(Some(7715)).unwrap(), 7715);
        assert_ne!(beacon_port(None).unwrap(), 0);
    }

    #[test]
    fn test_identity_mints_a_verifiable_attestation() {
        let dir = temp_dir("minted");
        std::fs::create_dir_all(&dir).unwrap();
        let minted = host_identity(&dir, true);
        let required = host_identity(&dir, false);
        let runtime = Identity::load_or_create(&dir).unwrap().pubkey();
        let _ = std::fs::remove_dir_all(&dir);
        let identity = minted.expect("minted without attestation.json");
        assert!(
            required.is_err(),
            "without the flag the file is still required"
        );
        assert_eq!(
            identity.pubkey(),
            runtime,
            "the runtime key persists in --data-dir"
        );
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        decented_signet::attestation::verify_attestation(
            twang_session::net::APP_TAG,
            identity.attestation().expect("an attestation"),
            &nostr::PublicKey::from_byte_array(identity.pubkey().to_bytes()),
            now,
        )
        .expect("the minted attestation verifies");
    }
}
