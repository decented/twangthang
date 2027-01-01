//! [`ClientSession`]: one player's side of a match. Wraps the local
//! [`FieldSim`], turns its events into messages and incoming messages into sim
//! calls, keeps the host clock, sends 10 Hz snapshots and handles ghost mode.

use serde::{Deserialize, Serialize};use std::collections::BTreeMap;

use twang_core::{
    clamp_handicap, layout_for_with, BallEntry, BallId, FieldEvent, FieldExtras, FieldLayout, FieldSim, FieldSnapshot, Grip, Slot, Tunables, Vec2,
    HANDICAP_DEFAULT,
};

use crate::presence::{self, PresenceSigner, SeatPresenceState};
use crate::proto::{
    self, ArrivalLane, EpochMember, FieldStats, LobbyView, MatchPhase, MatchStateView, RejectReason, ResultsView, StartInfo,
    ToClient, ToHost, WireError,
};
use crate::routing::{opponents, opponents_in_display_order};
use crate::style::Style;
use crate::transport::{ClientNetEvent, ClientTransport, HostIdentity};

/// Clock-sync rounds: on join and this often.
pub const SYNC_EVERY_MS: u64 = 5000;
/// Pings per round.
pub use crate::proto::SYNC_PINGS;
const SYNC_PING_GAP_MS: u64 = 40;
const SYNC_ROUND_TIMEOUT_MS: u64 = 2000;
/// Lossy snapshot period (10 Hz).
pub const SNAPSHOT_EVERY_MS: u64 = 100;
const STATS_EVERY_MS: u64 = 2000;
/// Longest sim step taken in one update (a stalled frame doesn't explode the sim).
const MAX_DT: f32 = 0.1;
/// `ToHost::StillReady` while ready in the lobby or on the results screen: during the 3-2-1, and otherwise.
pub const STILL_READY_COUNTDOWN_MS: u64 = 500;
pub const STILL_READY_MS: u64 = 1000;
/// A roster that says "not ready" for me this long after it arrived (and after my tap) is believed.
const READY_SETTLE_MS: u64 = 1000;
/// The most balls the host may have this client hold, waiting to arrive and
/// live on its field together: every field's capped balls handed to this one.
/// It bounds the memory and frame time a host can cost us; it does not track
/// the host's own accounting (lane hand-offs are not capped there).
const MAX_HELD_BALLS: usize = crate::host::MAX_PLAYERS * crate::host::MAX_LIVE_PER_FIELD;

/// Where this player is in the flow.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientPhase {
    /// Joining; the text is the current stage.
    Connecting(String),
    /// Linked to a host whose identity is proven: show "Join <name>'s game?"
    /// (with the key prefix) and call [`ClientSession::confirm_host`] or
    /// [`ClientSession::leave`]. The lobby has not been entered yet.
    ConfirmHost(HostIdentity),
    Lobby,
    Countdown,
    Playing,
    /// The match ended; waiting for the results.
    Over,
    Results,
    /// "Host left the game".
    HostLeft,
    /// "Lost connection" (the text says why).
    Disconnected(String),
    /// The join failed before connecting.
    Failed(String),
    Rejected(RejectReason),
}

/// Things the app may want to react to (sound, haptics, screens).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SessionEvent {
    /// Everything the local sim emitted (bounces, catches, fires, goals...).
    Field(FieldEvent),
    LobbyChanged,
    CountdownStarted,
    MatchStarted,
    /// A ball is on its way here (incoming-lane warning starts).
    Incoming { ball: BallId },
    /// A ball arrived through a portal or well (or dropped in).
    BallArrived { ball: BallId },
    LifeLost { lives: u8 },
    /// I am out: ghost mode.
    Eliminated,
    BumperPlaced { by: Slot },
    MatchOver { winner: Option<Slot> },
    Results,
    /// The host went back to the lobby from the results screen.
    BackToLobby,
    /// A seat's persona (key and attestation) arrived or changed.
    PersonaChanged { slot: Slot },
    HostLeft,
    Disconnected(String),
    /// A Keep handed this player a way back: its key and an invite secret bound
    /// to this player (see [`crate::proto::ToClient::KeepPass`]). Only sent by a
    /// host whose key is the one the link proved; anything else is dropped. The
    /// session saves nothing; the app decides.
    KeepPass { host_key: [u8; 32], secret: [u8; 32] },
    /// The host removed this player and said why (a Keep whose invite was
    /// revoked). The link ends right after, which also arrives as
    /// [`SessionEvent::Disconnected`] (reason "Kicked"). Not a ban.
    Removed { reason: String },
    /// Migration setup from the host, reassembled from its parts, or a record
    /// dropped for a protocol error (counted, [`ClientSession::migration_rejected`];
    /// the link stays open). Surfaced only: the session acts on nothing.
    Migration(crate::migration::wire::Received<crate::proto::ToClientMigration>),
}

/// A seat's runtime key and raw persona attestation, **as the host relayed
/// them**. Unverified: check the attestation against `pubkey` before showing
/// a persona (and, for [`LobbyView::host_slot`], that `pubkey` is the key the
/// host proved on connecting).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatPersona {
    pub pubkey: [u8; 32],
    pub attestation: Option<Vec<u8>>,
    /// The seat's inbox relays as the host relayed them (0-3 `wss://` URLs,
    /// checked with [`crate::proto::inbox_relays_ok`]). Empty when withheld.
    pub inbox_relays: Vec<String>,
}

/// A persona being reassembled from its parts.
#[derive(Debug, Serialize, Deserialize)]
struct PersonaParts {
    pubkey: [u8; 32],
    inbox_relays: Vec<String>,
    parts: u8,
    next: u8,
    data: Vec<u8>,
}

/// The lobby epoch as last received, and what we made of it.
#[derive(Serialize, Deserialize)]struct ClientEpoch {
    id: u32,
    members: Vec<EpochMember>,
    /// Well-formed, and seats us at our own slot with our own key and nonce.
    own_ok: bool,
    /// Until when (this session's `update` clock) the viewer's own nonce in it
    /// is young enough: its creation time plus [`presence::EPOCH_TTL_MS`].
    /// Zero when the epoch does not carry one of our nonces.
    fresh_until: u64,
    /// Presence digest, when the host key is known.
    digest: Option<[u8; 32]>,
    /// Seats whose relayed signature verified for this epoch.
    sig_ok: std::collections::BTreeSet<Slot>,
}

/// How seats stood when `Start` arrived.
#[derive(Serialize, Deserialize)]struct Frozen {
    /// Per slot: the persona key the seat had, and its state (`Present` only
    /// if it was `Present`; everything else is frozen as `Unverified`).
    seats: [(Option<[u8; 32]>, SeatPresenceState); crate::host::MAX_PLAYERS],
    /// When `Start` arrived.
    since: u64,
    /// When `MatchOver` arrived (or the host called the match off): the first
    /// epoch carrying a nonce of mine created after that ends the freeze, or
    /// 10 s later at the latest.
    over_at: Option<u64>,
}

/// Most nonces remembered (a superset of 20 s: an honest
/// host's first epoch after a long match carries a pre-match nonce, which must
/// still be recognised as ours, if stale).
const MAX_NONCES: usize = 16;

/// An incoming-ball warning: a ball that will appear at the top edge, or out of
/// the dimension hole (`hole_window` is `Some`, and `(x, y)` is the hole's centre).
#[derive(Clone, Debug, PartialEq)]
pub struct IncomingWarning {
    pub ball: BallId,
    /// Entry x (field units).
    pub x: f32,
    /// Entry y (field units): the hole's centre for a dimension-hole copy, the
    /// top edge (`field_h - ball_radius`) otherwise.
    pub y: f32,
    /// `Some(window)` when the ball comes out of that window's dimension hole
    /// (draw the warning at `(x, y)`, along `velocity`); `None` for a lane arrival
    /// or a fresh drop-in.
    pub hole_window: Option<u32>,
    /// Entry velocity (field units per second, heading downward): the
    /// direction the ball will come in at.
    pub velocity: Vec2,
    /// Sender (`None` for a fresh drop-in).
    pub from: Option<Slot>,
    /// The lane it comes in through (`None` for a fresh drop-in or a hole copy).
    pub lane: Option<ArrivalLane>,
    pub power: bool,
    /// Host time it arrives.
    pub arrive_at: u64,
    /// 0 → 1 over the transit window.
    pub progress: f32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Incoming {
    entry: BallEntry,
    from: Option<Slot>,
    lane: Option<ArrivalLane>,
    arrive_at: u64,
    announced_at: u64,
}

/// The two latest snapshots of an opponent's field, for interpolation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SnapshotPair {
    pub prev: Option<(FieldSnapshot, u64)>,
    /// The snapshot and the local time it was received.
    pub latest: (FieldSnapshot, u64),
}

impl SnapshotPair {
    /// Ball positions interpolated for local time `now` (render one snapshot
    /// period behind, between `prev` and `latest`).
    pub fn interpolated(&self, now: u64) -> FieldSnapshot {
        let (latest, t1) = &self.latest;
        let Some((prev, t0)) = &self.prev else { return latest.clone() };
        let span = t1.saturating_sub(*t0).max(1) as f32;
        let a = ((now.saturating_sub(SNAPSHOT_EVERY_MS).saturating_sub(*t0)) as f32 / span).clamp(0.0, 1.0);
        let mut out = latest.clone();
        for b in &mut out.balls {
            if let Some(p) = prev.balls.iter().find(|p| p.id == b.id) {
                b.pos = p.pos.lerp(b.pos, a);
            }
        }
        out
    }
}

/// Why an out player can't place a rock now ([`ClientSession::rock_hold`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RockHold {
    /// All the rocks one player may have are standing. One has to break first.
    AllStanding,
    /// This many milliseconds since the last one are left to wait.
    Wait(u64),
}

/// 32 fresh bytes from the OS RNG; `None` if it fails (nothing is then proven).
fn fresh_nonce() -> Option<[u8; 32]> {
    let mut n = [0u8; 32];
    match getrandom::fill(&mut n) {
        Ok(()) => Some(n),
        Err(e) => {
            log::error!("[client] no OS randomness ({e}); seat presence is off");
            None
        }
    }
}

/// Pongs implying a clock offset (or RTT) beyond this are ignored.
const MAX_CLOCK_OFFSET_MS: u64 = 86_400_000;

/// Host-clock estimate from ping/pong rounds (lowest-RTT sample of each round).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ClockSync {
    offset: Option<i64>,
    best_rtt: Option<u64>,
    round_started: Option<u64>,
    pings_sent: u32,
    next_id: u32,
    round_first_id: u32,
    samples: Vec<(u64, i64)>,
    last_round: Option<u64>,
}

impl ClockSync {
    /// host time ≈ local + offset.
    pub fn offset_ms(&self) -> Option<i64> {
        self.offset
    }

    pub fn rtt_ms(&self) -> Option<u64> {
        self.best_rtt
    }

    pub fn host_now(&self, local: u64) -> u64 {
        (local as i64).saturating_add(self.offset.unwrap_or(0)).max(0) as u64
    }

    /// Whether a ping round is open (pings sent, samples pending).
    pub fn round_open(&self) -> bool {
        self.round_started.is_some()
    }

    /// Start a fresh round at the next `tick`, keeping the offset until it
    /// completes. An open round is aborted (its samples may straddle a held
    /// host clock) and its late pongs are dropped (their ids are below the
    /// next round's first id).
    pub fn restart(&mut self) {
        self.round_started = None;
        self.pings_sent = 0;
        self.samples.clear();
        self.round_first_id = self.next_id;
        self.last_round = None;
    }

    /// Keep host time at `local` within `[low, high]` by moving the offset
    /// (an open round and its samples are kept). Returns the change in ms:
    /// negative when the estimate was above `high`, positive when below
    /// `low`, 0 when already inside or unsynced (an unsynced clock stays
    /// unsynced).
    pub fn bound(&mut self, local: u64, low: u64, high: u64) -> i64 {
        let Some(offset) = self.offset else {
            return 0;
        };
        let host = self.host_now(local);
        let target = host.clamp(low, high.max(low));
        let change = target as i64 - host as i64;
        self.offset = Some(offset.saturating_add(change));
        change
    }

    /// Pings to send now.
    fn tick(&mut self, local: u64) -> Vec<ToHost> {
        let mut out = Vec::new();
        match self.round_started {
            None => {
                if self.last_round.is_none_or(|t| local >= t + SYNC_EVERY_MS) {
                    self.round_started = Some(local);
                    self.pings_sent = 0;
                    self.samples.clear();
                    self.round_first_id = self.next_id;
                }
            }
            Some(start) => {
                if local >= start + SYNC_ROUND_TIMEOUT_MS || self.samples.len() as u32 >= SYNC_PINGS {
                    self.finish_round(local);
                    return out;
                }
            }
        }
        if let Some(start) = self.round_started {
            while self.pings_sent < SYNC_PINGS && local >= start + self.pings_sent as u64 * SYNC_PING_GAP_MS {
                out.push(ToHost::Ping { id: self.next_id, client_t: local });
                self.next_id += 1;
                self.pings_sent += 1;
            }
        }
        out
    }

    fn on_pong(&mut self, id: u32, client_t: u64, host_t: u64, local: u64) {
        if self.round_started.is_none() || id < self.round_first_id || local < client_t {
            return;
        }
        let rtt = local - client_t;
        // Host stamped host_t about half an RTT after we sent. i128: host_t is
        // the host's to choose; an offset over a day is nonsense, not a clock.
        let offset = host_t as i128 - (client_t as i128 + rtt as i128 / 2);
        if offset.abs() > MAX_CLOCK_OFFSET_MS as i128 || rtt > MAX_CLOCK_OFFSET_MS {
            return;
        }
        let offset = offset as i64;
        self.samples.push((rtt, offset));
        if self.samples.len() as u32 >= SYNC_PINGS {
            self.finish_round(local);
        }
    }

    fn finish_round(&mut self, local: u64) {
        if let Some(&(rtt, offset)) = self.samples.iter().min_by_key(|(rtt, _)| *rtt) {
            self.offset = Some(offset);
            self.best_rtt = Some(rtt);
        }
        self.round_started = None;
        self.last_round = Some(local);
    }
}

/// One player's session.
#[derive(Serialize, Deserialize)]pub struct ClientSession {
    #[serde(skip, default = "crate::migration::null_client")]transport: Box<dyn ClientTransport>,
    name: String,
    /// My inbox relays as the host forwards them (see [`ClientSession::set_own_inbox_relays`]).
    own_relays: Vec<String>,
    style: Style,
    phase: ClientPhase,
    slot: Option<Slot>,
    lobby: Option<LobbyView>,
    start: Option<StartInfo>,
    sim: Option<FieldSim>,
    state: Option<MatchStateView>,
    results: Option<ResultsView>,
    winner: Option<Option<Slot>>,
    incoming: Vec<Incoming>,
    snapshots: BTreeMap<Slot, SnapshotPair>,
    clock: ClockSync,
    stats: FieldStats,
    rally: u32,
    stats_dirty: bool,
    last_stats: u64,
    last_snapshot: u64,
    last_now: Option<u64>,
    ghost: bool,
    ghost_target: Option<Slot>,
    /// Lanes and tabs in the match's seeded display order (the default); off, the canonical by-slot order.
    seeded_order: bool,
    last_bumper: Option<u64>,
    ready: bool,
    /// Local time of my last `Ready(true)`, and of the last `StillReady` keepalive.
    ready_set_at: u64,
    still_ready_at: u64,
    /// Local time the newest `Lobby` roster arrived (it carries the host's view of my ready flag).
    lobby_seen_at: u64,
    /// Lobby or results: host time the 3-2-1 ends, while the host's countdown runs.
    rematch_end: Option<u64>,
    /// Local time at which the current `rematch_end` arrived: the fallback 3-2-1 runs from here until the clock offset is known.
    rematch_recv_at: u64,
    /// The match that just began was announced by a rematch 3-2-1 that already
    /// ran on the results screen: its own countdown is not shown a second time.
    countdown_shown: bool,
    /// The handicap I ask for (tenths); sent on being seated and when changed.
    handicap: u8,
    /// My thumb offset (this phone only, never sent): set on my field, now and at every
    /// start, so a rematch keeps it. `None` = the tunables' `band_offset` / `band_lift`.
    grip: Option<Grip>,
    /// Level fixtures (static bumpers, target rings, fixed wells) for my own field; solo Climb only.
    extras: Option<FieldExtras>,
    events: Vec<SessionEvent>,
    lives_seen: Option<u8>,
    connected: bool,
    /// The host as its transport proved it (QUIC), from `Connected`.
    host: Option<HostIdentity>,
    personas: BTreeMap<Slot, SeatPersona>,
    persona_parts: BTreeMap<Slot, PersonaParts>,
    /// This link's migration envelope reassembly (one record in progress). In
    /// no checkpoint image; carried across the staged copy of a migration step.
    #[serde(skip)]
    migration_rx: crate::migration::wire::Reassembler,
    /// This connection's `Hello` nonce (`None`: the OS RNG failed, so no
    /// seat can be proven).
    nonce: Option<[u8; 32]>,
    /// Every nonce we sent (the `Hello` one, then each `Fresh`) with its
    /// creation time on our clock, newest last.
    nonces: Vec<([u8; 32], u64)>,
    /// When we last sent a nonce.
    last_fresh_at: u64,
    /// We sent our `Hello` on this connection.
    said_hello: bool,
    /// Our runtime key, and what signs for it (none for the host's own seat:
    /// the host signs that one).
    presence_pubkey: Option<[u8; 32]>,
    #[serde(skip)]presence_signer: Option<std::sync::Arc<std::sync::Mutex<PresenceSigner>>>,
    /// The host key when the transport does not prove one (in-process).
    host_key_override: Option<[u8; 32]>,
    epoch: Option<ClientEpoch>,
    /// The epoch received just before `epoch`: its signatures still vouch
    /// for a seat while it is fresh and the seat's key is unchanged. Only one.
    prev_epoch: Option<ClientEpoch>,
    /// Each seat's state at the moment `Start` arrived; shown from then
    /// until `MatchOver` (or the host calling the match off).
    frozen: Option<Frozen>,
    /// Per slot: the key that seat first showed and when. One entry per
    /// slot, so churn on other slots cannot flush it. And the latest `update` time.
    first_seen: [Option<([u8; 32], u64)>; crate::host::MAX_PLAYERS],
    /// The post-match `Fresh` has been sent for this match: a repeat
    /// `MatchOver`, or `Results`, sends no second one.
    post_match_sent: bool,
    presence_now: u64,
    migration_bot: bool,
    migration_security_fence: Option<decented_net::migration::Hash>,
    migration_root: Option<decented_net::migration::Hash>,
    migration_expired_seen: BTreeMap<Slot, [u8; 32]>,
    migration_frozen_pins: BTreeMap<Slot, [u8; 32]>,/// Recent epoch times, to limit how often we look at (and sign) epochs.
    sign_times: Vec<u64>,
    /// The host's epoch did not seat us correctly: it is lying about our seat.
    host_problem: bool,
    /// The app dialed this link over Bluetooth ([`Self::expect_host_binding`]):
    /// the welcome was signed with a one-time door key, and the host key is
    /// only what a [`ToClient::HostKey`] binds to it.
    expect_host_binding: bool,
    /// That binding, once it verified: the welcome (door) key and the host's
    /// runtime key.
    host_binding: Option<([u8; 32], [u8; 32])>,
    /// The app dialled this link itself over the LAN door or Bluetooth
    /// ([`Self::dialled_nearby`]). Off unless it says so; in no checkpoint, and
    /// never carried to another link.
    #[serde(skip)]
    dialled_nearby: bool,
}

impl ClientSession {
    /// Stage one local operation/frame on a private complete field copy. The
    /// original session, UI events and network effects stay unchanged until
    /// every generated reliable intent has been journaled atomically.
    pub fn migration_step(
        &mut self,
        journal: &mut decented_net::migration::IntentJournal,
        now: u64,
        incoming: &[ClientNetEvent],
        rtt: Option<u32>,
        operation: impl FnOnce(&mut Self) -> decented_net::migration::Result<()>,
    ) -> decented_net::migration::Result<MigrationClientBatch> {
        self.migration_step_inner(journal, now, incoming, rtt, None, None, operation)
    }
    /// Apply certified recovery effects at frozen authority C while security
    /// freshness continues on real local time. No controller or user operation,
    /// prediction, countdown catch-up or periodic game traffic runs here.
    pub fn migration_recovery_step(
        &mut self,
        journal: &mut decented_net::migration::IntentJournal,
        now: u64,
        logical_ms: u64,
        incoming: &[ClientNetEvent],
        rtt: Option<u32>,
    ) -> decented_net::migration::Result<MigrationClientBatch> {
        self.migration_step_inner(journal, now, incoming, rtt, Some(logical_ms), None, |_| {
            Ok(())
        })
    }
    /// Refresh presence views during a quiet commit wait or recovery pause.
    /// The human player's runner supplies its actual local monotonic time in
    /// the same domain as its nonce creation times. This performs no frame,
    /// signing, transport, event or journal operation, including after Ready.
    /// A restored bot's security clock needs its own explicit mapping.
    pub fn migration_refresh_presence(
        &mut self,
        local_ms: u64,
    ) -> decented_net::migration::Result<()> {
        if self.migration_bot || local_ms < self.presence_now {
            return Err(decented_net::migration::Error::Bounds);
        }
        self.presence_now = local_ms;
        Ok(())
    }
    pub(crate) fn migration_bot_step_at(
        &mut self,
        journal: &mut decented_net::migration::IntentJournal,
        logical_ms: u64,
        security_ms: u64,
        incoming: &[ClientNetEvent],
        recovering: bool,
        operation: impl FnOnce(&mut Self) -> decented_net::migration::Result<()>,
    ) -> decented_net::migration::Result<MigrationClientBatch> {
        self.migration_step_inner(
            journal,
            logical_ms,
            incoming,
            Some(0),
            recovering.then_some(logical_ms),
            Some(security_ms),
            operation,
        )
    }
    #[expect(clippy::too_many_arguments, reason = "Preserve the reviewed native migration staging interface.")]
    fn migration_step_inner(
        &mut self,
        journal: &mut decented_net::migration::IntentJournal,
        now: u64,
        incoming: &[ClientNetEvent],
        rtt: Option<u32>,
        frozen: Option<u64>,
        security_override: Option<u64>,
        operation: impl FnOnce(&mut Self) -> decented_net::migration::Result<()>,
    ) -> decented_net::migration::Result<MigrationClientBatch> {
        use decented_net::migration::{Error, MAX_BATCH, MAX_JOURNAL_BYTES};
        let security = security_override.unwrap_or(now);
        if incoming.len() > MAX_BATCH
            || security < self.presence_now
            || security.checked_add(presence::FREEZE_MAX_MS).is_none()
        {
            return Err(Error::Bounds);
        }
        let mut bytes = 0usize;
        for event in incoming {
            let (ClientNetEvent::Reliable(payload) | ClientNetEvent::Lossy(payload)) = event else {
                return Err(Error::Invalid(
                    "physical connection event in armed game batch",
                ));
            };
            bytes = bytes.checked_add(payload.len()).ok_or(Error::Bounds)?;
            if payload.len() > decented_net::MAX_RELIABLE_LEN || bytes > MAX_JOURNAL_BYTES {
                return Err(Error::Bounds);
            }
        }
        let saved = crate::migration::encode_component(self)?;
        let mut staged: Self = crate::migration::decode_component(&saved)?;
        staged.presence_signer = self.presence_signer.clone();
        staged.migration_rx = self.migration_rx.clone();
        // User operations may inspect presence or send a security-sensitive
        // command. Give them this transaction's captured time before invoking
        // them, without moving the physics/frame clock.
        staged.presence_now = security;
        let capture = std::sync::Arc::new(std::sync::Mutex::new(MigrationCapture {
            incoming: incoming.iter().cloned().collect(),
            reliable: vec![],
            lossy: vec![],
            bytes: 0,
            rtt,
            closed: false,
            overflow: false,
        }));
        staged.transport = Box::new(MigrationClientTransport(capture.clone()));
        let result = (|| {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                operation(&mut staged)?;
                Ok::<_, Error>(staged.update_inner_at(now, frozen, security))
            }));
            let events = result.map_err(|_| Error::Invalid("client transaction panic"))??;
            staged.migration_validate()?;
            crate::migration::encode_component(&staged)?;
            let capture = capture.lock().map_err(|_| Error::Closed)?;
            if capture.overflow {
                return Err(Error::Bounds);
            }
            if !capture.incoming.is_empty() {
                return Err(Error::Gap);
            }
            let ids = journal.append_batch(&capture.reliable)?;
            let reliable = ids
                .into_iter()
                .zip(capture.reliable.iter().cloned())
                .collect();
            Ok::<_, Error>(MigrationClientBatch {
                reliable,
                lossy: capture.lossy.clone(),
                events,
                closed: capture.closed,
            })
        })();
        let batch = result?;
        // Nothing fallible follows the journal append. Preserve the live local
        // transport; captured sends/close never touched it during speculation.
        std::mem::swap(&mut staged.transport, &mut self.transport);
        *self = staged;
        Ok(batch)
    }
    #[cfg(test)]
    pub(crate) fn migration_security_now(&self) -> u64 {
        self.presence_now
    }
    pub(crate) fn migration_validate(&self) -> decented_net::migration::Result<()> {
        use decented_net::migration::Error;
        if self
            .presence_now
            .checked_add(presence::FREEZE_MAX_MS)
            .is_none()
        {
            return Err(Error::Bounds);
        }
        if [&self.migration_expired_seen, &self.migration_frozen_pins]
            .iter()
            .any(|map| {
                map.len() > crate::host::MAX_PLAYERS
                    || map
                        .keys()
                        .any(|slot| *slot as usize >= crate::host::MAX_PLAYERS)
            })
            || (self.migration_bot || self.migration_security_fence.is_some())
                && self.migration_root.is_none()
        {
            return Err(Error::Invalid("retained security pins/context"));
        }
        if self
            .slot
            .is_some_and(|s| s >= crate::host::MAX_PLAYERS as u8)
        {
            return Err(Error::Invalid("retained client seat"));
        }
        if let Some(sim) = &self.sim {
            if self.slot != Some(sim.owner()) {
                return Err(Error::Invalid("retained field owner"));
            }
            crate::sanity::tunables_ok(sim.tunables())
                .map_err(|_| Error::Invalid("retained field tunables"))?;
            sim.validate_checkpoint().map_err(Error::Invalid)?;
            if self.start.as_ref().is_none_or(|st| st.seed != sim.layout().seed) {
                return Err(Error::Invalid("retained field epoch"));
            }
        }
        for (&owner, pair) in &self.snapshots {
            let Some(st) = &self.start else { return Err(Error::Invalid("retained frame without start")) };
            for (snap, _) in pair.prev.iter().chain(std::iter::once(&pair.latest)) {
                if snap.owner != owner || snap.rocks.epoch != st.seed || !st.slots.contains(&owner)
                    || !crate::sanity::snapshot_ok(snap, &st.tunables, u64::MAX) {
                    return Err(Error::Invalid("retained remote field"));
                }
            }
        }
        Ok(())
    }
    pub(crate) fn migration_replace_transport(&mut self, transport: Box<dyn ClientTransport>) {
        self.transport = transport;
    }
    pub(crate) fn migration_last_now(&self) -> Option<u64> {
        self.last_now
    }
    /// Re-measure the host clock now: the next frame starts a fresh
    /// clock-sync round (an open one is aborted); the offset holds until it
    /// completes. An armed client whose host-time estimate ran too far ahead
    /// of the commits (the host held its game clock) calls this.
    pub fn migration_resync_clock(&mut self) {
        self.clock.restart();
    }
    /// Keep this client's host-time estimate at `local_now` within
    /// `[low, high]` by moving its clock offset (an open sync round is
    /// kept). An armed client bounds its estimate to the commits it saw this
    /// way before each frame it runs. Returns the change in ms (negative:
    /// the estimate was above `high`); 0 while unsynced.
    pub fn migration_bound_clock(&mut self, local_now: u64, low: u64, high: u64) -> i64 {
        self.clock.bound(local_now, low, high)
    }
    /// The bounded recovery clock correction: this client's host-time
    /// estimate at `frozen_local` (its last frame before the freeze) minus the
    /// frozen authority time C. Wall downtime is not part of it. Zero while
    /// the clock is unsynced.
    pub fn migration_clock_delta(&self, frozen_local: u64, logical_ms: u64) -> i64 {
        self.clock.offset.map_or(0, |_| (self.clock.host_now(frozen_local) as i64).saturating_sub(logical_ms as i64))
    }
    /// Retained-session rebase at the recovery barrier (and again at `Resume`
    /// with `delta` 0): host time at `local_ms` reads C, the clock-sync state
    /// restarts (no open round survives), the field's match-time coordinate
    /// moves by `-delta` (its origin is derived from the client's own field
    /// time at the freeze), and the remote thumbnail cache is cleared. Every
    /// check runs before any mutation; a correction over 250 ms is refused.
    ///
    /// The field moves by exactly `-delta` (no millisecond rounding), and not
    /// at all when `delta` is 0 (the `Resume` re-anchor). A field younger than
    /// the correction is clamped to time 0 rather than refused: it moves by
    /// less than `delta`, and the remaining lead (under 250 ms) is inside the
    /// host's own hole-timing tolerance.
    pub fn migration_rebase_clock(&mut self, local_ms: u64, logical_ms: u64, delta: i64) -> Result<f64, &'static str> {
        let frozen_host = u64::try_from(i128::from(logical_ms) + i128::from(delta)).map_err(|_| "migration clock correction")?;
        let field = match (&self.sim, delta) {
            (None, _) | (_, 0) => None,
            (Some(sim), _) => Some((sim.time() - delta as f64 / 1000.0).max(0.0)),
        };
        self.rebase_clock_to(local_ms, frozen_host, logical_ms, field)
    }
    /// Retain this player's live field while replacing the host clock after an
    /// authenticated recovery barrier. `frozen_host_ms` is captured when field
    /// prediction stops, not estimated from the wall clock after reconnect.
    /// Security nonce ages remain on local time.
    pub fn rebase_for_migration(
        &mut self,
        local_ms: u64,
        frozen_host_ms: u64,
        logical_ms: u64,
        field_origin_ms: u64,
    ) -> Result<f64, &'static str> {
        let field = match &self.sim {
            Some(_) if logical_ms < field_origin_ms => return Err("migration field origin"),
            Some(_) => Some((logical_ms - field_origin_ms) as f64 / 1000.0),
            None => None,
        };
        self.rebase_clock_to(local_ms, frozen_host_ms, logical_ms, field)
    }
    /// Shared by both rebases: `field_target` is the field's new match time
    /// in seconds (`None` leaves the field untouched). The ghost-bumper
    /// cooldown stamp (client-estimated host time) moves by the same
    /// correction as the clock. Clock-sync IDs keep counting, so no pong
    /// from before the rebase can match a later round.
    fn rebase_clock_to(&mut self, local_ms: u64, frozen_host_ms: u64, logical_ms: u64, field_target: Option<f64>) -> Result<f64, &'static str> {
        let offset = i64::try_from(i128::from(logical_ms) - i128::from(local_ms))
            .map_err(|_| "migration clock offset")?;
        if frozen_host_ms.abs_diff(logical_ms) > 250 {
            return Err("migration host clock correction exceeds 250 ms");
        }
        let delta = frozen_host_ms as i64 - logical_ms as i64;
        let correction = match (self.sim.as_mut(), field_target) {
            (Some(sim), Some(target)) => sim.rebase_clock(target)?,
            _ => 0.0,
        };
        let next_id = self.clock.next_id;
        self.clock = ClockSync {
            offset: Some(offset),
            next_id,
            round_first_id: next_id,
            ..ClockSync::default()
        };
        self.last_bumper = self.last_bumper.map(|at| at.saturating_add_signed(-delta));
        self.last_now = Some(local_ms);
        self.presence_now = self.presence_now.max(local_ms);
        self.snapshots.clear();
        Ok(correction)
    }pub fn new(transport: Box<dyn ClientTransport>, name: &str, style: impl Into<Style>) -> Self {
        let style = style.into();
        ClientSession {
            transport,
            name: proto::clean_name(name),
            own_relays: Vec::new(),
            style,
            phase: ClientPhase::Connecting("Connecting…".into()),
            slot: None,
            lobby: None,
            start: None,
            sim: None,
            state: None,
            results: None,
            winner: None,
            incoming: Vec::new(),
            snapshots: BTreeMap::new(),
            clock: ClockSync::default(),
            stats: FieldStats::default(),
            rally: 0,
            stats_dirty: false,
            last_stats: 0,
            last_snapshot: 0,
            last_now: None,
            ghost: false,
            ghost_target: None,
            seeded_order: true,
            last_bumper: None,
            ready: false,
            ready_set_at: 0,
            still_ready_at: 0,
            lobby_seen_at: 0,
            rematch_end: None,
            rematch_recv_at: 0,
            countdown_shown: false,
            handicap: HANDICAP_DEFAULT,
            grip: None,
            extras: None,
            events: Vec::new(),
            lives_seen: None,
            connected: false,
            host: None,
            personas: BTreeMap::new(),
            persona_parts: BTreeMap::new(),
            migration_rx: Default::default(),
            nonce: fresh_nonce(),
            nonces: Vec::new(),
            last_fresh_at: 0,
            said_hello: false,
            presence_pubkey: None,
            presence_signer: None,
            host_key_override: None,
            epoch: None,
            prev_epoch: None,
            frozen: None,
            first_seen: [None; crate::host::MAX_PLAYERS],
            post_match_sent: false,
            presence_now: 0,
            migration_bot: false,
            migration_security_fence: None,
            migration_root: None,
            migration_expired_seen: BTreeMap::new(),
            migration_frozen_pins: BTreeMap::new(),sign_times: Vec::new(),
            host_problem: false,
            expect_host_binding: false,
            host_binding: None,
            dialled_nearby: false,
        }
    }

    /// A fresh session joining again over `transport` with this one's name,
    /// style, forwarded relays and presence signer (a failed armed switch
    /// rejoins the ordinary lobby). It shows the host on `ConfirmHost` again.
    /// [`Self::dialled_nearby`] is not carried over: a room that armed had no guests.
    pub(crate) fn rejoin(&self, transport: Box<dyn ClientTransport>) -> ClientSession {
        let mut fresh = ClientSession::new(transport, &self.name, self.style);
        fresh.own_relays = self.own_relays.clone();
        fresh.presence_pubkey = self.presence_pubkey;
        fresh.presence_signer = self.presence_signer.clone();
        fresh
    }

    // ─── Seat presence ───────────────────────────────────────────

    /// Prove my seat: `pubkey` is my runtime key (the one my link proves to the
    /// host) and `signer` signs a presence digest with it (see
    /// [`presence::signer_from_keys`]). Without it every seat is
    /// [`SeatPresenceState::Unverified`] to me and the match still plays.
    pub fn set_presence_signer(&mut self, pubkey: [u8; 32], signer: PresenceSigner) {
        self.presence_pubkey = Some(pubkey);
        self.presence_signer = Some(std::sync::Arc::new(std::sync::Mutex::new(signer)));
    }

    /// What my link told the host about me: my attestation (if any) and inbox
    /// relays. My presence signature covers my name and the relays the host
    /// forwards for me ([`proto::forwarded_relays`]); an epoch that seats
    /// me with another name or other relays is a host problem and I do not
    /// sign it. Call before the first epoch arrives.
    pub fn set_own_inbox_relays(&mut self, attestation: Option<&str>, relays: &[String]) {
        self.own_relays = proto::forwarded_relays(attestation, relays);
    }

    /// The name-and-relays digest the host should list for my seat.
    fn own_info(&self) -> [u8; 32] {
        presence::info_hash(&self.name, &self.own_relays)
    }

    /// Whether `info` is what I told the host: my name with my relays.
    ///
    /// On a link the app dialled nearby ([`Self::dialled_nearby`]), and only
    /// there, the host may seat me as a guest without the attestation I sent
    /// (its clock is off, say), and then forwards no relays either. It has told
    /// me so by now ([`ToClient::Persona`] for my own seat), so my name alone
    /// is right too.
    fn is_own_info(&self, me: Slot, my_key: [u8; 32], info: &[u8; 32]) -> bool {
        let as_guest = self.dialled_nearby && self.personas.get(&me).is_some_and(|p| p.pubkey == my_key && p.attestation.is_none());
        *info == self.own_info() || (as_guest && *info == presence::info_hash(&self.name, &[]))
    }

    /// The digest of what the host showed us for `slot`: its lobby name and the
    /// relays of its persona. `None` until both are known.
    fn shown_info(&self, slot: Slot) -> Option<[u8; 32]> {
        let name = &self.lobby.as_ref()?.players.iter().find(|p| p.slot == slot)?.name;
        let relays = self.personas.get(&slot).map(|p| p.inbox_relays.as_slice()).unwrap_or(&[]);
        Some(presence::info_hash(name, relays))
    }

    /// For the host player's own seat: the host signs it itself
    /// ([`crate::HostAuthority::set_presence_signer`]), so this session only
    /// needs to know it *is* the host (`pubkey`: the host's key), to check
    /// that the epoch seats it and to verify the other seats.
    pub fn set_host_seat(&mut self, pubkey: [u8; 32]) {
        self.presence_pubkey = Some(pubkey);
        self.presence_signer = None;
        self.host_key_override = Some(pubkey);
    }

    /// The host's key when the transport does not prove it (in-process
    /// loopback: tests, practice). Ignored when the transport proved one.
    pub fn set_host_pubkey(&mut self, pubkey: [u8; 32]) {
        self.host_key_override = Some(pubkey);
    }

    /// This link was dialed over Bluetooth. Only the app says so, never the
    /// host: the welcome was signed with the door's one-time key, not the
    /// host's. [`Self::host_key`] stays `None` (every seat unverified) until a
    /// [`ToClient::HostKey`] signed by the host's runtime key over that welcome
    /// key verifies; from then on it is the runtime key, and so is
    /// [`Self::host_identity`]'s. Call it before the link connects.
    pub fn expect_host_binding(&mut self) {
        self.expect_host_binding = true;
    }

    /// This phone dialled the game itself over the LAN door or Bluetooth, where
    /// a host may seat a player as a guest. Only the app says so, from what it
    /// dialled: never from anything the host says, and never for a room code, a
    /// link, an invite or a Keep, wherever that room turns out to be. Without
    /// it a host that drops my relays is lying about my seat. Call it before
    /// the link connects.
    pub fn dialled_nearby(&mut self) {
        self.dialled_nearby = true;
    }

    /// The host key the presence digest uses: the transport's proof, else the
    /// in-process override. After a takeover the transport's proof is gone and
    /// this is the promoted standby's key
    /// ([`Self::migration_authority_handoff`]).
    /// Over Bluetooth ([`Self::expect_host_binding`]) the welcome's key is a
    /// door key: the host key is the runtime key bound to it, `None` before.
    pub fn host_key(&self) -> Option<[u8; 32]> {
        match &self.host {
            Some(_) if self.expect_host_binding => self.host_binding.map(|(_, runtime)| runtime),
            Some(h) => presence::parse_hex32(&h.pubkey),
            None => self.host_key_override,
        }
    }

    pub fn migration_bind_endpoint(
        &mut self,
        endpoint: &decented_net::migration::PlayerEndpoint,
    ) -> decented_net::migration::Result<()> {
        use decented_net::migration::Error;
        let root = &endpoint.descriptor().root;
        let digest = root.digest()?;
        if root.game_version != u32::from(proto::PROTO_VERSION)
            || root.checkpoint_version != crate::host::checkpoint::SCHEMA {
            return Err(Error::Invalid("native migration protocol"));
        }
        let member = root.member(endpoint.player())?;
        if self.migration_root.is_some()
            || self.slot != Some(member.seat)
            || self
                .presence_pubkey
                .is_some_and(|key| member.key != Some(key))
            || self.host_key() != Some(root.host)
        {
            return Err(Error::Unauthorized);
        }
        self.migration_root = Some(digest);
        Ok(())
    }
    /// True only after [`Self::migration_bind_endpoint`] bound this human
    /// client to exactly this armed root.
    pub(crate) fn migration_bound_to(&self, root: &decented_net::migration::Root) -> bool {
        !self.migration_bot && root.digest().is_ok_and(|d| self.migration_root == Some(d))
    }
    pub(crate) fn migration_bind_bot_context(
        &mut self,
        context: &decented_net::migration::Context,
    ) -> decented_net::migration::Result<()> {
        self.migration_check_bot_context(context)?;
        self.migration_root = Some(context.descriptor);
        self.migration_bot = true;
        Ok(())
    }
    /// Undo [`ClientSession::migration_bind_bot_context`] (a failed arming
    /// attempt, before anything ran under the binding).
    pub(crate) fn migration_unbind_bot_context(&mut self) {
        self.migration_root = None;
        self.migration_bot = false;
    }
    pub(crate) fn migration_check_bot_context(
        &self,
        context: &decented_net::migration::Context,
    ) -> decented_net::migration::Result<()> {
        context.validate()?;
        if self.migration_root.is_some() {
            return Err(decented_net::migration::Error::Conflict);
        }
        Ok(())
    }
    pub(crate) fn migration_matches_bot_context(
        &self,
        context: &decented_net::migration::Context,
    ) -> bool {
        self.migration_bot && self.migration_root == Some(context.descriptor)
    }
    /// Only an authenticated signed close may replace the host trust binding.
    /// Keep actual human nonce/signing/freeze clocks; old live epoch proofs are
    /// not proofs from the successor. The runtime presents the new host key.
    pub fn migration_authority_handoff(
        &mut self,
        root: &decented_net::migration::Root,
        promotion: &decented_net::migration::Promotion,
    ) -> decented_net::migration::Result<()> {
        use decented_net::migration::Error;
        if root.game_version != u32::from(proto::PROTO_VERSION)
            || root.checkpoint_version != crate::host::checkpoint::SCHEMA {
            return Err(Error::Invalid("native migration protocol"));
        }
        promotion.verify(&root.context()?)?;
        let fence = promotion.final_receipt.digest(&root.context()?)?;
        if self.migration_root != Some(root.digest()?) {
            return Err(Error::Unauthorized);
        }
        if self.migration_security_fence == Some(fence) {
            return Ok(());
        }
        // An unknown host key is not a match, except for a bot, which has none
        // of its own: it is bound by the host's own context
        // ([`Self::migration_bind_bot_context`]). A known key must match.
        let host_mismatch = match self.host_key() {
            Some(k) => k != root.host,
            None => !self.migration_bot,
        };
        if self.migration_security_fence.is_some() || host_mismatch {
            return Err(Error::Unauthorized);
        }
        self.host = None;
        self.host_key_override = Some(root.standby);
        // The successor is named by the signed close, not by any link binding.
        self.expect_host_binding = false;
        self.host_binding = None;
        self.dialled_nearby = false;
        self.epoch = None;
        self.prev_epoch = None;
        self.migration_security_fence = Some(fence);
        Ok(())
    }

    pub(crate) fn migration_revalidate_bot_security(
        &mut self,
        root: &decented_net::migration::Root,
        promotion: &decented_net::migration::Promotion,
        now_ms: u64,
    ) -> decented_net::migration::Result<()> {
        let saved = crate::migration::encode_component(self)?;
        if now_ms.checked_add(presence::FREEZE_MAX_MS).is_none() {
            return Err(decented_net::migration::Error::Bounds);
        }
        if self.migration_security_fence.is_some() {
            return Err(decented_net::migration::Error::Conflict);
        }
        self.migration_authority_handoff(root, promotion)?;
        self.migration_expired_seen = self
            .first_seen
            .iter()
            .enumerate()
            .filter_map(|(slot, entry)| entry.map(|(key, _)| (slot as Slot, key)))
            .collect();
        self.migration_frozen_pins = self
            .frozen
            .as_ref()
            .map(|freeze| {
                freeze
                    .seats
                    .iter()
                    .enumerate()
                    .filter_map(|(slot, (key, _))| key.map(|key| (slot as Slot, key)))
                    .collect()
            })
            .unwrap_or_default();
        self.nonces.clear();
        self.frozen = None;
        self.presence_now = now_ms;
        self.last_fresh_at = now_ms;
        self.sign_times = vec![now_ms; presence::MAX_SIGNS_PER_SEC];
        let mut expected: Self = crate::migration::decode_component(&saved)?;
        expected.host = None;
        expected.host_key_override = self.host_key_override;
        expected.expect_host_binding = false;
        expected.host_binding = None;
        expected.epoch = None;
        expected.prev_epoch = None;
        expected.migration_security_fence = self.migration_security_fence;
        expected.migration_expired_seen = self.migration_expired_seen.clone();
        expected.migration_frozen_pins = self.migration_frozen_pins.clone();
        expected.nonces.clear();
        expected.frozen = None;
        expected.presence_now = self.presence_now;
        expected.last_fresh_at = self.last_fresh_at;
        expected.sign_times = self.sign_times.clone();
        if crate::migration::encode_component(&expected)?
            != crate::migration::encode_component(self)?
        {
            return Err(decented_net::migration::Error::Conflict);
        }
        Ok(())
    }/// Is the seat in `slot` really in this lobby now? `Present` only while the
    /// current epoch carries one of my own nonces created under
    /// [`presence::EPOCH_TTL_MS`] ago on my clock and the seat has a valid
    /// signature over it, its key is the seat's `Persona` key, and, for the
    /// host's seat, the key the transport proved. `Checking` only for 5 s from
    /// when the seat (slot and key) first appeared, never renewed by later
    /// epochs; after that `Present` or `Unverified`. An expired epoch makes
    /// every seat `Unverified`. A new epoch starts with no signatures, but a
    /// seat that signed the immediately previous epoch (still fresh, same key)
    /// stays `Present` meanwhile, so a heartbeat causes no blip.
    ///
    /// From `Start` through `MatchOver` a seat that was `Present` when `Start`
    /// arrived stays so, and any other is `Unverified`: the decision
    /// point is the lobby, so seats do not decay mid-match. The freeze is keyed
    /// by the seat's key (a different key is never `Present`, and latches
    /// `host_problem`), and ignores epochs during the match. It ends at
    /// the first epoch carrying a nonce of mine created after `MatchOver`, 10 s
    /// after `MatchOver`, or 10 minutes after `Start`, whichever comes first
    ///; then the live rules resume (the `Checking` window does not
    /// restart for unchanged seats).
    ///
    /// A seat is `Present` only while the viewer's own nonce in the current
    /// epoch is under 15 s old, not merely while the epoch is recent.
    ///
    /// `Checking` carries no persona: draw the plain `Hello` name with a
    /// spinner, not the persona and not the previous display. The memory behind
    /// the window is one entry per slot, so other slots cannot flush it. A
    /// seat vacated mid-match leaves the freeze: whoever takes the slot
    /// is `Unverified` until an epoch after the match proves them, and that is
    /// not a host problem.
    pub fn seat_presence(&self, slot: Slot) -> SeatPresenceState {
        use SeatPresenceState::Unverified;
        // A bot seat (the host's say-so) has no identity to prove: nothing below applies.
        if self.is_bot(slot) {
            return SeatPresenceState::Bot;
        }
        let Some(f) = self.active_freeze() else { return self.live_presence(slot) };
        // Frozen: the Start-time state, but only while the seat is the same
        // key, in the lobby, nothing is wrong with the host, and the freeze is
        // not older than the longest match.
        let Some(&(key, state)) = f.seats.get(slot as usize) else { return Unverified };
        let same_key = key.is_some() && self.personas.get(&slot).map(|p| p.pubkey) == key;
        let listed = self.lobby.as_ref().is_none_or(|l| l.players.iter().any(|p| p.slot == slot));
        if self.host_problem || !same_key || !listed {
            return Unverified;
        }
        state
    }

    /// The host's lobby says `slot` is a bot seat. Such a seat
    /// shows no persona and is never recorded.
    pub fn is_bot(&self, slot: Slot) -> bool {
        self.lobby.as_ref().is_some_and(|l| l.players.iter().any(|p| p.slot == slot && p.bot))
    }

    /// The persona the app may show for `slot`: only while the seat is
    /// [`SeatPresenceState::Present`]. While `Checking` or `Unverified`
    /// this is `None`, and the app shows the plain `Hello` name. The attestation
    /// must still verify, as ever; [`ClientSession::personas`] is the raw,
    /// unproven relay and must not be drawn from directly.
    pub fn verified_persona(&self, slot: Slot) -> Option<&SeatPersona> {
        if self.seat_presence(slot) == SeatPresenceState::Present { self.personas.get(&slot) } else { None }
    }

    /// The freeze, while it holds: from `Start` until the first epoch with a
    /// post-match nonce, 10 s after `MatchOver`, or 10 minutes after `Start`,
    /// whichever comes first.
    fn active_freeze(&self) -> Option<&Frozen> {
        self.frozen.as_ref().filter(|f| {
            self.presence_now < f.since.saturating_add(presence::FREEZE_MAX_MS)
                && f.over_at.is_none_or(|t| self.presence_now < t.saturating_add(presence::POST_MATCH_FREEZE_MS))
        })
    }

    /// [`ClientSession::seat_presence`] evaluated now, ignoring the match freeze.
    fn live_presence(&self, slot: Slot) -> SeatPresenceState {
        use SeatPresenceState::*;
        if self.host_problem
            || self.presence_pubkey.is_none()
            || self.nonce.is_none()
            || self.slot.is_none()
            || self.host_key().is_none()
        {
            return Unverified;
        }
        // A seat the lobby does not list is nobody.
        if self.lobby.as_ref().is_some_and(|l| !l.players.iter().any(|p| p.slot == slot)) {
            return Unverified;
        }
        let member = self.epoch.as_ref().and_then(|e| e.members.iter().find(|m| m.slot == slot));
        let persona = self.personas.get(&slot).map(|p| p.pubkey);
        let Some(seen_key) = persona.or(member.map(|m| m.pubkey)) else { return Unverified ;};
        let checking = || {
            if self.migration_expired_seen.get(&slot) == Some(&seen_key) {
                Unverified
            } else {match self.first_seen.get(slot as usize) {
            Some(&Some((k, t))) if k == seen_key && self.presence_now < t.saturating_add(presence::CHECKING_MS) => {Checking}
            _ => Unverified,
        }
            }};
        let Some(ep) = &self.epoch else { return checking() ;};
        if !ep.own_ok || ep.digest.is_none() {
            return Unverified;
        }
        if self.presence_now >= ep.fresh_until {
            return Unverified;
        }
        let Some(member) = member else { return checking() };
        if persona != Some(member.pubkey) {
            return checking();
        }
        // The seat signed for its own name and relays; what the host showed us must be those.
        match self.shown_info(slot) {
            None => return checking(),
            Some(shown) if shown != member.info => return Unverified,
            Some(_) => {}
        }
        if self.lobby.as_ref().and_then(|l| l.host_slot) == Some(slot) && Some(member.pubkey) != self.host_key() {
            return Unverified;
        }
        if ep.sig_ok.contains(&slot) || self.previous_epoch_vouches(slot, ep, member) {
            Present
        } else {
            checking()
        }
    }

    /// Did `slot` sign the immediately previous epoch, which is still
    /// fresh, passed every acceptance check (so holds my own nonce), and lists the same
    /// key for the slot as the current one?
    fn previous_epoch_vouches(&self, slot: Slot, current: &ClientEpoch, member: &EpochMember) -> bool {
        let Some(prev) = &self.prev_epoch else { return false };
        prev.own_ok
            && prev.digest.is_some()
            && prev.id.wrapping_add(1) == current.id
            && self.presence_now < prev.fresh_until
            && prev.sig_ok.contains(&slot)
            && prev.members.iter().any(|m| m.slot == slot && m.pubkey == member.pubkey && m.info == member.info)
    }

    /// The host sent a lobby epoch that does not seat me correctly (wrong
    /// slot, key or nonce, a duplicate key or slot, or malformed): it is lying
    /// about my seat. I refused to sign and, from then on, trust no seat on
    /// this connection; the app can show "Host problem — leave?". Sticky.
    pub fn host_problem(&self) -> bool {
        self.host_problem
    }

    /// The id of the lobby epoch the seat states refer to.
    pub fn presence_epoch(&self) -> Option<u32> {
        self.epoch.as_ref().map(|e| e.id)
    }

    /// Remember when a seat (slot and key) first appeared; the 5 s `Checking`
    /// window runs from there and later epochs do not renew it.
    fn note_seen(&mut self, slot: Slot, pubkey: [u8; 32], now: u64) {
        if self
            .migration_expired_seen
            .get(&slot)
            .is_some_and(|key| *key != pubkey)
        {
            self.migration_expired_seen.remove(&slot);
        }let Some(entry) = self.first_seen.get_mut(slot as usize) else { return ;};
        if entry.is_some_and(|(k, _)| k == pubkey) {
            return;
        }
        *entry = Some((pubkey, now));
    }

    /// The player in `slot` is gone (a `Lobby` without it, or the host
    /// reports the seat empty). A frozen seat leaves the freeze, so whoever
    /// takes the slot next is a new seat, not a swap of the frozen one.
    fn vacate(&mut self, slot: Slot) {
        self.migration_expired_seen.remove(&slot);
        self.migration_frozen_pins.remove(&slot);if let Some(e) = self.first_seen.get_mut(slot as usize) {
            *e = None;
        }
        if let Some(seat) = self.frozen.as_mut().and_then(|f| f.seats.get_mut(slot as usize)) {
            *seat = (None, SeatPresenceState::Unverified);
        }
    }

    /// While the seats are frozen, an epoch that gives a frozen slot
    /// another key is the host lying about who is here.
    fn frozen_key_conflict(&self, members: &[EpochMember]) -> bool {
        if members.iter().any(|member| {
            self.migration_frozen_pins
                .get(&member.slot)
                .is_some_and(|key| *key != member.pubkey)
        }) {
            return true;
        }let Some(f) = &self.frozen else { return false };
        members.iter().any(|m| {f.seats.get(m.slot as usize).is_some_and(|&(k, _)| k.is_some_and(|k| k != m.pubkey))})
    }

    fn on_epoch(&mut self, id: u32, members: Vec<EpochMember>, now: u64) {
        let (Some(me), Some(my_key)) = (self.slot, self.presence_pubkey) else { return };
        if self.frozen.is_some() && self.active_freeze().is_none() {
            self.frozen = None; // timed out
        }
        if self.frozen_key_conflict(&members) {
            log::warn!("[client] epoch {id} changes a seat's key during a match; trusting nothing from this host");
            self.host_problem = true;
        }
        // While the seats are frozen, an epoch is ignored for presence
        // (no signature, no state change) unless the match is over and it
        // carries a nonce of mine created since: that one ends the freeze.
        let born = members
            .iter()
            .find(|m| m.slot == me && m.pubkey == my_key)
            .and_then(|m| self.nonces.iter().find(|(n, _)| *n == m.nonce))
            .map(|&(_, t)| t);
        let over_at = self.active_freeze().map(|f| f.over_at);
        let thaws = matches!((over_at, born), (Some(Some(o)), Some(t)) if t >= o);
        if over_at.is_some() && !thaws {
            return;
        }
        if self.epoch.as_ref().is_some_and(|e| id <= e.id) {
            log::warn!("[client] ignoring epoch {id}: not newer than the current one");
            return;
        }
        // At most MAX_SIGNS_PER_SEC epochs a second are looked at; above that
        // the epoch is ignored (a host cannot make us sign on demand).
        self.sign_times.retain(|&t| now < t.saturating_add(1000));
        if self.sign_times.len() >= presence::MAX_SIGNS_PER_SEC {
            log::warn!("[client] ignoring epoch {id}: too many epochs per second");
            return;
        }
        self.sign_times.push(now);
        // Well formed: slots in range and strictly ascending (so distinct),
        // and one key, one seat.
        let shaped = members.len() <= crate::host::MAX_PLAYERS
            && members.iter().all(|m| (m.slot as usize) < crate::host::MAX_PLAYERS)
            && members.windows(2).all(|w| w[0].slot < w[1].slot)
            && members.iter().enumerate().all(|(i, a)| members[i + 1..].iter().all(|b| a.pubkey != b.pubkey));
        // Our entry: our slot and key, carrying one of the nonces we sent.
        let mine_entry = members.iter().find(|m| m.slot == me && m.pubkey == my_key);
        let my_nonce_born = mine_entry.and_then(|m| self.nonces.iter().find(|(n, _)| *n == m.nonce)).map(|&(_, t)| t);
        // ... and the name and relays I sent.
        let mine = members.iter().filter(|m| m.slot == me).count() == 1
            && my_nonce_born.is_some()
            && mine_entry.is_some_and(|m| self.is_own_info(me, my_key, &m.info));
        let own_ok = shaped && mine;
        // Young enough to vouch for anyone, or to be signed: under 15 s old.
        let fresh_until = if own_ok { my_nonce_born.map_or(0, |t| t.saturating_add(presence::EPOCH_TTL_MS)) } else { 0 };
        let digest = self.host_key().map(|hk| presence::digest(&hk, id, &members));
        if !own_ok {
            log::warn!("[client] epoch {id} does not seat me correctly; not signing");
            // (No nonce: our own RNG failed, which is not the host's fault.)
            self.host_problem |= self.nonce.is_some();
        } else {
            for m in &members {
                self.note_seen(m.slot, m.pubkey, now);
            }
            if now >= fresh_until {
                log::info!("[client] epoch {id} carries a stale nonce of mine; not signing");
            }
        }
        // The freeze ends with the first epoch accepted after the match that
        // carries a post-match nonce of mine.
        if thaws {
            self.frozen = None;
        }
        let sign = own_ok && !self.host_problem && now < fresh_until;
        self.prev_epoch = self.epoch.take();
        self.epoch = Some(ClientEpoch { id, members, own_ok, fresh_until, digest, sig_ok: Default::default() });
        if let (true, Some(d), Some(signer)) = (sign, digest, &self.presence_signer) {
            let sig = sign_presence(signer,&d);
            self.send(&ToHost::Presence { epoch_id: id, sig });
        }
    }

    fn on_seat_presence(&mut self, slot: Slot, epoch_id: u32, sig: [u8; 64]) {
        let Some(ep) = self.epoch.as_mut().filter(|e| e.id == epoch_id).or(self.prev_epoch.as_mut().filter(|e| e.id == epoch_id))
        else {
            return;
        };
        let (Some(d), Some(m)) = (ep.digest, ep.members.iter().find(|m| m.slot == slot)) else { return };
        if ep.own_ok && presence::verify(&m.pubkey, &d, &sig) {
            ep.sig_ok.insert(slot);
        }
    }

    /// The host's runtime key, bound to this link's welcome key
    /// ([`ToClient::HostKey`]). Taken only when the app said to expect it
    /// ([`Self::expect_host_binding`]), ignored otherwise. One that does not
    /// verify, or a second naming another key, is a host problem.
    fn on_host_key(&mut self, runtime: [u8; 32], sig: [u8; 64], now: u64) {
        if !self.expect_host_binding {
            log::debug!("[client] a HostKey on a link that expects none: ignored");
            return;
        }
        // The key the transport proved: the one that signed this link's welcome.
        let welcome = match (self.host_binding, &self.host) {
            (Some((welcome, _)), _) => Some(welcome),
            (None, Some(h)) => presence::parse_hex32(&h.pubkey),
            (None, None) => None,
        };
        let Some(welcome) = welcome else {
            log::warn!("[client] a HostKey with no welcome key to bind it to: ignored");
            return;
        };
        let ok = presence::verify(&runtime, &presence::host_key_digest(&welcome, &runtime), &sig);
        match self.host_binding {
            Some((_, bound)) if ok && bound == runtime => return,
            Some(_) => {
                log::warn!("[client] a second HostKey names another key; trusting nothing from this host");
                self.host_problem = true;
                return;
            }
            None if !ok => {
                log::warn!("[client] the HostKey does not verify against the welcome key; trusting nothing from this host");
                self.host_problem = true;
                return;
            }
            None => {}
        }
        self.host_binding = Some((welcome, runtime));
        if let (Some(h), Ok(pk)) = (self.host.as_mut(), decented_net::PublicKey::from_slice(&runtime)) {
            h.pubkey = pk.to_hex();
            h.npub = decented_net::npub_of(&pk);
        }
        // An epoch that came before the binding has no digest (no host key
        // then): work it out now, and sign the current one if still fresh.
        let host_problem = self.host_problem;
        if let Some(ep) = self.prev_epoch.as_mut().filter(|e| e.digest.is_none()) {
            ep.digest = Some(presence::digest(&runtime, ep.id, &ep.members));
        }
        let mut sign = None;
        if let Some(ep) = self.epoch.as_mut().filter(|e| e.digest.is_none()) {
            let d = presence::digest(&runtime, ep.id, &ep.members);
            ep.digest = Some(d);
            if ep.own_ok && !host_problem && now < ep.fresh_until {
                sign = Some((ep.id, d));
            }
        }
        if let (Some((epoch_id, d)), Some(signer)) = (sign, &self.presence_signer) {
            let sig = sign_presence(signer, &d);
            self.send(&ToHost::Presence { epoch_id, sig });
        }
    }

    // ─── Read-only views for the app ────────────────────────────────────────

    pub fn phase(&self) -> &ClientPhase {
        &self.phase
    }
    /// The host as the transport proved it (`None` in-process).
    pub fn host_identity(&self) -> Option<&HostIdentity> {
        self.host.as_ref()
    }

    /// Each seat's key and attestation as the host relayed them (unverified).
    /// Crate-private on purpose: a relayed persona proves nothing about who is
    /// in the lobby now. Apps read [`ClientSession::verified_persona`].
    #[allow(dead_code)] // kept for the crate's own tests and tools; apps must not read it
    pub(crate) fn personas(&self) -> &BTreeMap<Slot, SeatPersona> {
        &self.personas
    }

    /// Swap the tunables of the running sim (practice / developer sliders):
    /// the sim uses them from its next sub-step and this session's own sanity
    /// checks at once. The field layout stays as the match began. Refused if
    /// they fail the sanity check. Don't use it in an online match: the other
    /// players keep the host's settings.
    pub fn set_tunables(&mut self, t: Tunables) -> Result<(), String> {
        crate::sanity::tunables_ok(&t)?;
        if let Some(sim) = self.sim.as_mut() {
            sim.set_tunables(t.clone());
        }
        if let Some(st) = self.start.as_mut() {
            st.tunables = t;
        }
        Ok(())
    }

    pub fn my_slot(&self) -> Option<Slot> {
        self.slot
    }
    pub fn lobby(&self) -> Option<&LobbyView> {
        self.lobby.as_ref()
    }
    pub fn start_info(&self) -> Option<&StartInfo> {
        self.start.as_ref()
    }
    pub fn sim(&self) -> Option<&FieldSim> {
        self.sim.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn asteroid_test_field(&mut self) -> &mut FieldSim {
        self.sim.as_mut().unwrap()
    }
    pub fn match_state(&self) -> Option<&MatchStateView> {
        self.state.as_ref()
    }
    pub fn results(&self) -> Option<&ResultsView> {
        self.results.as_ref()
    }
    pub fn winner(&self) -> Option<Option<Slot>> {
        self.winner
    }
    pub fn stats(&self) -> FieldStats {
        self.stats
    }
    pub fn clock(&self) -> &ClockSync {
        &self.clock
    }
    pub fn is_ghost(&self) -> bool {
        self.ghost
    }
    pub fn ghost_target(&self) -> Option<Slot> {
        self.ghost_target
    }
    pub fn rtt_ms(&self) -> Option<u32> {
        self.transport.rtt_ms()
    }
    /// Latest snapshots of every other field (thumbnails, ghost view).
    pub fn snapshots(&self) -> &BTreeMap<Slot, SnapshotPair> {
        &self.snapshots
    }
    /// Milliseconds until play starts (countdown), in host time.
    /// `None` after a rematch 3-2-1: that one is drawn on the results screen
    /// ([`Self::rematch_countdown_ms`]), and play begins at once.
    pub fn countdown_ms(&self, local_now: u64) -> Option<u64> {
        let s = self.start.as_ref()?;
        (self.phase == ClientPhase::Countdown && !self.countdown_shown).then(|| s.start_at.saturating_sub(self.clock.host_now(local_now)))
    }
    /// Lobby or results: milliseconds left on the host's 3-2-1 (everyone is
    /// ready), in host time (until the clock offset is known: counted from the
    /// moment the message arrived, so a new joiner still sees it); `None` when no countdown runs. At 0 the host sends
    /// `Start`.
    pub fn rematch_countdown_ms(&self, local_now: u64) -> Option<u64> {
        let end = self.rematch_end?;
        if !matches!(self.phase, ClientPhase::Lobby | ClientPhase::Results) {
            return None;
        }
        // Never longer than the host's 3 s, whatever the clock says.
        let cap = crate::host::COUNTDOWN_MS;
        if self.clock.offset_ms().is_none() {
            // Before the clock has synced, host time is a guess. Show the host's countdown as
            // it arrived, timed from the moment it did (local monotonic), so a joiner still sees 3-2-1.
            return Some(cap.saturating_sub(local_now.saturating_sub(self.rematch_recv_at)));
        }
        Some(end.saturating_sub(self.clock.host_now(local_now)).min(cap))
    }
    /// The host-clock end time of the running rematch 3-2-1 (it changes when the host restarts it).
    pub fn rematch_ends_at(&self) -> Option<u64> {
        self.rematch_end.filter(|_| matches!(self.phase, ClientPhase::Lobby | ClientPhase::Results))
    }
    /// Match time so far (host clock).
    pub fn match_time_ms(&self, local_now: u64) -> Option<u64> {
        let s = self.start.as_ref()?;
        Some(self.clock.host_now(local_now).saturating_sub(s.start_at))
    }
    fn alive_in(state: Option<&MatchStateView>, start: Option<&StartInfo>) -> Vec<Slot> {
        match (state, start) {
            (Some(st), _) => st.players.iter().filter(|p| p.alive).map(|p| p.slot).collect(),
            (None, Some(s)) => s.slots.clone(),
            (None, None) => Vec::new(),
        }
    }

    /// The living players, ascending (everyone in the match until the first
    /// state arrives). The input to [`opponents`].
    pub fn alive_slots(&self) -> Vec<Slot> {
        Self::alive_in(self.state.as_ref(), self.start.as_ref())
    }

    /// A match is in play and every player still alive is a bot seat (by the host's lobby
    /// flags), with at least one person having been in the match: nobody is left to play
    /// for, and the host may end the game (`HostAuthority::end_early`). Derived from the
    /// lobby and match state a phone already has; a seat missing from the lobby (a person
    /// who left) counts as a person, as it does on the host.
    pub fn only_bots_left(&self) -> bool {
        let (Some(st), Some(start)) = (self.state.as_ref(), self.start.as_ref()) else { return false };
        if self.phase != ClientPhase::Playing || st.phase != MatchPhase::Playing {
            return false;
        }
        let mut alive = st.players.iter().filter(|p| p.alive).peekable();
        alive.peek().is_some() && alive.all(|p| self.is_bot(p.slot)) && start.slots.iter().any(|&s| !self.is_bot(s))
    }

    /// Lanes, thumbnails and tabs in the match's seeded display order (the default,
    /// for multiplayer) or the canonical by-slot order (solo practice). Local only: it
    /// never goes on the wire. Set before the match starts.
    pub fn set_seeded_order(&mut self, seeded: bool) {
        self.seeded_order = seeded;
    }

    /// The living players `slot` can send to, in lane order: `opponents(slot)` for
    /// the match as this phone sees it, in the match's seeded display order (the same
    /// on every phone, a different one each match). Lanes, thumbnails and spectator
    /// tabs all use this order. Who can send to whom is still `opponents` alone.
    pub fn opponents_of(&self, slot: Slot) -> Vec<Slot> {
        Self::lanes_in(self.seeded_order, self.state.as_ref(), self.start.as_ref(), slot)
    }

    fn lanes_in(seeded: bool, state: Option<&MatchStateView>, start: Option<&StartInfo>, slot: Slot) -> Vec<Slot> {
        let alive = Self::alive_in(state, start);
        match start {
            Some(info) if seeded => opponents_in_display_order(info.seed, &info.slots, &alive, slot),
            _ => opponents(&alive, slot),
        }
    }

    /// The layout of `slot`'s field as this phone sees it: the seed of
    /// the match (which gives its wells and hole), and lanes `opponents(slot)` among the living now. For drawing
    /// any field (thumbnails, the ghost's view). `None` before the match starts.
    pub fn layout_of(&self, slot: Slot) -> Option<FieldLayout> {
        let info = self.start.as_ref()?;
        let mut l = layout_for_with(info.mode, slot, &opponents(&info.slots, slot), info.seed, &info.tunables);
        l.lanes = self.opponents_of(slot);
        if self.extras.as_ref().is_some_and(|e| e.no_schedule) {
            l.obstacles = false;
        }
        Some(l)
    }

    /// Incoming-ball warnings (lane arrivals and dimension-hole copies), with progress for `local_now`.
    pub fn incoming(&self, local_now: u64) -> Vec<IncomingWarning> {
        let host = self.clock.host_now(local_now);
        let top = self.start.as_ref().map_or(0.0, |s| s.tunables.field_h - s.tunables.ball_radius);
        self.incoming
            .iter()
            .map(|i| {
                let span = i.arrive_at.saturating_sub(i.announced_at).max(1) as f32;
                let (x, lane) = self.placed(i);
                IncomingWarning {
                    ball: i.entry.id,
                    x,
                    y: i.entry.hole.map_or(top, |h| h.y),
                    hole_window: i.entry.hole.map(|h| h.window),
                    velocity: i.entry.velocity,
                    from: i.from,
                    lane,
                    power: i.entry.power,
                    arrive_at: i.arrive_at,
                    progress: (host.saturating_sub(i.announced_at) as f32 / span).clamp(0.0, 1.0),
                }
            })
            .collect()
    }

    // ─── Input ──────────────────────────────────────────────────────────────

    /// Raw thumb points in field coordinates (0..=2 of them).
    pub fn set_touches(&mut self, touches: &[Vec2]) {
        if let Some(sim) = self.sim.as_mut() {
            if !self.ghost {
                sim.set_touches(touches);
            }
        }
    }

    pub fn set_ready(&mut self, ready: bool) {
        self.ready = ready;
        if ready {
            self.ready_set_at = self.presence_now;
            self.still_ready_at = self.presence_now;
        }
        self.send(&ToHost::Ready(ready));
    }

    /// The host's roster says I am ready (its answer to my last `Ready`, not
    /// my own flag): what the results screen's button label follows.
    pub fn ready_confirmed(&self) -> bool {
        let Some(me) = self.slot else { return false };
        self.lobby.as_ref().is_some_and(|l| l.players.iter().any(|p| p.slot == me && p.ready))
    }

    /// Ask for a handicap (tenths, clamped to 5..=15). It is remembered and sent
    /// to the host at once when in the lobby, and again on every seating; once
    /// the match starts it is locked.
    pub fn set_handicap(&mut self, tenths: u8) {
        self.handicap = clamp_handicap(tenths);
        if self.phase == ClientPhase::Lobby {
            self.send(&ToHost::SetHandicap(self.handicap));
        }
    }

    /// Set my thumb offset on my own field, now if a match is running and on
    /// every field I play from now on. It is a property of my hands on this phone: it
    /// is not part of the tunables and is never sent to the host.
    pub fn set_grip(&mut self, grip: Grip) {
        let grip = grip.clamped();
        self.grip = Some(grip);
        if let Some(sim) = &mut self.sim {
            if sim.grip() != Some(grip) {
                sim.set_grip(grip);
            }
        }
    }

    /// Only local Climb and custom matches have field fixtures. They
    /// never become a placement grant on a remote phone.
    pub fn practice_exits(&mut self) -> Vec<twang_core::ShardExit> {
        if self.extras.is_none() { return vec![]; }
        let exits = self.sim.as_mut().map_or_else(Vec::new, |s| s.take_shard_exits(true));
        if self.phase == ClientPhase::Playing && !self.ghost { exits } else { vec![] }
    }

    /// Hand a static rock chip to its opponent on the same loopback hub.
    pub fn practice_arrival(&mut self, e: twang_core::ShardExit) -> bool {
        self.phase == ClientPhase::Playing && !self.ghost && self.extras.is_some()
            && matches!(e.source, twang_core::RockSource::Fixture(_))
            && self.sim.as_mut().is_some_and(|s| s.warn_shard(e, 0))
    }

    /// Give my own field a level's fixtures (Climb: static bumpers, target rings, fixed
    /// wells), now if a match is running and on every field I play from now on. Local
    /// only, like [`set_grip`](Self::set_grip): nothing is sent, so it is for a practice
    /// match where every player gets the same list.
    pub fn set_field_extras(&mut self, extras: FieldExtras) {
        if let Some(sim) = &mut self.sim {
            sim.set_extras(extras.clone());
        }
        self.extras = Some(extras);
    }

    /// The handicap I asked for, in tenths. The host's seat view
    /// ([`LobbyView`]) says what it holds.
    pub fn handicap(&self) -> u8 {
        self.handicap
    }

    pub fn is_ready(&self) -> bool {
        self.ready
    }

    /// Ghost: look at the next living player's field.
    pub fn cycle_ghost_target(&mut self) {
        let Some(st) = &self.state else { return };
        // The tabs' order (the match's display order), not the roster's.
        let alive: Vec<Slot> = self.slot.map_or_else(
            || st.players.iter().filter(|p| p.alive).map(|p| p.slot).collect(),
            |me| self.opponents_of(me),
        );
        if alive.is_empty() {
            self.ghost_target = None;
            return;
        }
        let i = self.ghost_target.and_then(|t| alive.iter().position(|&s| s == t)).map(|i| (i + 1) % alive.len()).unwrap_or(0);
        self.ghost_target = Some(alive[i]);
    }

    /// Ghost: watch `slot`'s field directly (a tap on its tab). False, and nothing
    /// changes, unless I am a ghost and `slot` is another living player.
    pub fn set_ghost_target(&mut self, slot: Slot) -> bool {
        let live = self.ghost && Some(slot) != self.slot && self.state.as_ref().is_some_and(|st| st.players.iter().any(|p| p.slot == slot && p.alive));
        if live {
            self.ghost_target = Some(slot);
        }
        live
    }

    /// A lane arrival as this phone draws it. The host numbers lanes in the
    /// canonical (by-slot) order; this phone's lanes are in the display order, so
    /// the sender's lane is found by who it is (`from`) and the entry x follows it.
    /// Anything it cannot place (no sender, lane counts disagree after an
    /// elimination race, no sim) is left as the host sent it.
    fn local_lane(&self, lane: ArrivalLane, from: Option<Slot>, entry: &mut BallEntry) -> ArrivalLane {
        let (Some(me), Some(from), Some(info)) = (self.slot, from, self.start.as_ref()) else { return lane };
        let lanes = self.opponents_of(me);
        let Some(index) = lanes.iter().position(|&s| s == from) else { return lane };
        if lanes.len() != lane.count as usize || index == lane.index as usize {
            return lane;
        }
        let local = ArrivalLane { index: index as u8, ..lane };
        entry.x = local.x(info.tunables.field_w);
        local
    }

    /// Where a pending arrival comes in, by the lanes this phone has NOW: the
    /// sender's lane here (its index and the lane count in my sim, so an
    /// elimination between the announcement and the spawn, or one the host
    /// handled just before it numbered the lane, cannot put the ball in a lane
    /// labelled with someone else) and the ball's fraction across it. A sender
    /// no longer in my lanes, no sim, or the canonical order (solo practice): as
    /// announced.
    fn placed(&self, i: &Incoming) -> (f32, Option<ArrivalLane>) {
        let announced = (i.entry.x, i.lane);
        let (true, Some(lane), Some(from), Some(sim), Some(info)) = (self.seeded_order, i.lane, i.from, self.sim.as_ref(), self.start.as_ref()) else { return announced };
        let lanes = &sim.layout().lanes;
        let Some(index) = lanes.iter().position(|&s| s == from) else { return announced };
        if lanes.len() > u8::MAX as usize {
            return announced;
        }
        let now = ArrivalLane { index: index as u8, count: lanes.len() as u8, frac: lane.frac };
        (now.x(info.tunables.field_w), Some(now))
    }

    /// Out: how many of my rocks are still standing, as the host last said.
    pub fn rocks_standing(&self) -> usize {
        self.state.as_ref().and_then(|s| s.players.iter().find(|p| Some(p.slot) == self.slot)).map_or(0, |p| p.rocks.into())
    }

    /// Out: why another rock can't be placed yet, or `None` if it can.
    pub fn rock_hold(&self, local_now: u64) -> Option<RockHold> {
        if self.rocks_standing() >= twang_core::MAX_PLACED_ROCKS {
            return Some(RockHold::AllStanding);
        }
        match self.bumper_cooldown_ms(local_now) {
            0 => None,
            ms => Some(RockHold::Wait(ms)),
        }
    }

    /// Out: milliseconds of the wait after my last rock that are left.
    pub fn bumper_cooldown_ms(&self, local_now: u64) -> u64 {
        let Some(t) = self.start.as_ref().map(|s| &s.tunables) else { return 0 };
        let cd = (t.bumper_cooldown * 1000.0) as u64;
        self.last_bumper.map(|at| (at + cd).saturating_sub(self.clock.host_now(local_now))).unwrap_or(0)
    }

    /// Out: place a rock on the watched field. False if not allowed now (see [`Self::rock_hold`]).
    pub fn place_bumper(&mut self, pos: Vec2, local_now: u64) -> bool {
        if !self.ghost || self.phase != ClientPhase::Playing || self.rock_hold(local_now).is_some() {
            return false;
        }
        let Some(target) = self.ghost_target else { return false };
        let Some(epoch) = self.start.as_ref().map(|s| s.seed) else { return false };
        self.last_bumper = Some(self.clock.host_now(local_now));
        self.send(&ToHost::PlaceBumper { epoch, target, pos });
        true
    }

    /// The player accepted the host shown in [`ClientPhase::ConfirmHost`]:
    /// enter the lobby. Does nothing in any other phase.
    pub fn confirm_host(&mut self) {
        if matches!(self.phase, ClientPhase::ConfirmHost(_)) {
            self.enter_lobby();
        }
    }

    fn enter_lobby(&mut self) {
        self.phase = ClientPhase::Connecting("Joined!".into());
        let hello = ToHost::Hello { name: self.name.clone(), style: self.style, nonce: self.nonce.unwrap_or([0; 32]) };
        if let Some(n) = self.nonce {
            self.nonces.push((n, self.presence_now));
        }
        self.last_fresh_at = self.presence_now;
        self.said_hello = true;
        self.send(&hello);
    }

    /// Leave the room (also: decline the host on the confirm screen).
    pub fn leave(&mut self) {
        self.transport.close();
        self.phase = ClientPhase::Disconnected("left".into());
    }

    // ─── The frame ──────────────────────────────────────────────────────────

    /// Advance to local time `now` (ms): network, clock, countdown, spawns, sim,
    /// snapshots. Returns what happened.
    pub fn update(&mut self, now: u64) -> Vec<SessionEvent> {
        self.update_inner(now, None)
    }
    fn update_inner(&mut self, now: u64, frozen: Option<u64>) -> Vec<SessionEvent> {
        self.update_inner_at(now, frozen, now)
    }
    fn update_inner_at(
        &mut self,
        now: u64,
        frozen: Option<u64>,
        security_now: u64,
    ) -> Vec<SessionEvent> {
        self.presence_now = security_now;
        while let Some(ev) = self.transport.poll() {
            self.on_net_at(ev, now, frozen);
        }
        self.roll_nonce(self.presence_now);
        // No traffic until the player has accepted the host.
        if frozen.is_none() &&self.connected && !matches!(self.phase, ClientPhase::ConfirmHost(_)) {
            for ping in self.clock.tick(now) {
                self.send(&ping);
            }
        }
        if frozen.is_none() {self.keep_ready_alive(self.presence_now);
        }let host_now = frozen.unwrap_or_else(||self.clock.host_now(now));
        if frozen.is_none()
            &&self.phase == ClientPhase::Countdown && self.start.as_ref().is_some_and(|s| host_now >= s.start_at) {
            self.phase = ClientPhase::Playing;
            self.events.push(SessionEvent::MatchStarted);
        }
        let dt = if frozen.is_some() {
            0.0
        } else {self.last_now.map(|t| now.saturating_sub(t) as f32 / 1000.0).unwrap_or(0.0).min(MAX_DT)};
        self.last_now = Some(now);
        if matches!(self.phase, ClientPhase::Countdown | ClientPhase::Playing) {
            self.spawn_due(host_now);
            if let Some(sim) = self.sim.as_mut() {
                let evs = sim.step(dt);
                let mut exits = sim.take_shard_exits(false);
                // The host hears that a rock broke before it is sent any of its chunks.
                if let (false, Some(epoch)) = (self.ghost, self.start.as_ref().map(|s| s.seed)) {
                    for ev in &evs {
                        if let FieldEvent::BumperBroken { serial, .. } = *ev {
                            self.send(&ToHost::RockBroken { epoch, serial });
                        }
                    }
                }
                if !self.ghost && self.phase == ClientPhase::Playing {
                    exits.sort_by_key(|e| (e.to, e.placement, e.index));
                    for fan in exits.chunk_by(|a,b| a.to == b.to && a.placement == b.placement) {
                        self.send(&ToHost::Shards(fan.to_vec()));
                    }
                }
                for ev in evs {
                    self.on_field_event(&ev, host_now);
                    self.events.push(SessionEvent::Field(ev));
                }
            }
            if frozen.is_none()
                &&self.phase == ClientPhase::Playing && now >= self.last_snapshot + SNAPSHOT_EVERY_MS {
                self.last_snapshot = now;
                if let Some(sim) = &self.sim {
                    if !self.ghost {
                        let mut snap = sim.snapshot();
                        // Over 1 KiB (a field with very many balls): send as many as fit.
                        proto::fit_snapshot(&mut snap);
                        self.send_lossy(&ToHost::Snapshot(snap));
                    }
                }
            }
            if frozen.is_none() &&self.stats_dirty && now >= self.last_stats + STATS_EVERY_MS {
                self.send_stats(now);
            }
        }
        std::mem::take(&mut self.events)
    }

    /// A seated client in Lobby/Results sends a new random nonce every
    /// [`presence::NONCE_ROLL_MS`]; the host puts the latest in each epoch.
    /// So does one that said Hello and is not seated yet (a Bluetooth joiner
    /// waiting for the host's Accept): the host holds the latest, and the
    /// first epoch after the Accept carries a nonce still fresh on our clock.
    fn roll_nonce(&mut self, now: u64) {
        let seated = self.slot.is_some() && matches!(self.phase, ClientPhase::Lobby | ClientPhase::Results);
        let waiting = self.slot.is_none() && self.said_hello && matches!(self.phase, ClientPhase::Connecting(_));
        if !(seated || waiting)
            || !self.connected
            || self.nonce.is_none()
            || now < self.last_fresh_at.saturating_add(presence::NONCE_ROLL_MS)
        {
            return;
        }
        self.issue_nonce(now);
    }

    fn issue_nonce(&mut self, now: u64) {
        let Some(nonce) = fresh_nonce() else { return };
        self.last_fresh_at = now;
        if self.nonces.len() >= MAX_NONCES {
            self.nonces.remove(0);
        }
        self.nonces.push((nonce, now));
        self.send(&ToHost::Fresh { nonce });
    }

    /// The match is over (or called off). Start the 10 s clock on the
    /// freeze and send a nonce at once, which the host takes outside its usual
    /// limits and folds into the next epoch; an epoch carrying it ends the freeze.
    ///
    /// `MatchOver`, `Results` and a called-off match all come here, and
    /// whichever arrives first starts the clock and sends the nonce; a repeat
    /// of any of them does neither.
    fn end_freeze_clock(&mut self, now: u64) {
        self.migration_frozen_pins.clear();if let Some(f) = self.frozen.as_mut() {
            f.over_at.get_or_insert(now);
        }
        if std::mem::replace(&mut self.post_match_sent, true) {
            return;
        }
        if self.slot.is_some() && self.connected && self.nonce.is_some() {
            self.issue_nonce(now);
        }
    }

    fn on_net_at(&mut self, ev: ClientNetEvent, now: u64, frozen: Option<u64>) {
        match ev {
            ClientNetEvent::Progress(t) => {
                if matches!(self.phase, ClientPhase::Connecting(_)) {
                    self.phase = ClientPhase::Connecting(t);
                }
            }
            ClientNetEvent::Connected { host } => {
                self.connected = true;
                self.migration_rx.drop_record();
                self.host = host.clone();
                self.host_binding = None;
                match host {
                    Some(h) => self.phase = ClientPhase::ConfirmHost(h),
                    None => self.enter_lobby(),
                }
            }
            ClientNetEvent::Failed(why) => {
                self.phase = ClientPhase::Failed(why);
            }
            ClientNetEvent::Reliable(b) => match proto::decode::<ToClient>(&b) {
                Ok(msg) => self.on_msg_at(msg, now, frozen),
                Err(WireError::Version(v)) => {
                    log::warn!("[client] host speaks protocol {v}");
                    self.phase = ClientPhase::Rejected(RejectReason::Version);
                }
                Err(e) => log::warn!("[client] bad message: {e:?}"),
            },
            ClientNetEvent::Lossy(b) => {
                if frozen.is_some() || matches!(self.phase, ClientPhase::ConfirmHost(_)) {
                    return;
                }
                if let Ok(ToClient::Snapshot(s)) = proto::decode::<ToClient>(&b) {
                    self.on_snapshot(s, now);
                }
            }
            ClientNetEvent::Disconnected { host_left, reason } => {
                self.connected = false;
                if matches!(self.phase, ClientPhase::Rejected(_) | ClientPhase::Failed(_)) {
                    return;
                }
                if host_left {
                    self.phase = ClientPhase::HostLeft;
                    self.events.push(SessionEvent::HostLeft);
                } else {
                    self.phase = ClientPhase::Disconnected(reason.clone());
                    self.events.push(SessionEvent::Disconnected(reason));
                }
            }
        }
    }

    fn on_msg_at(&mut self, msg: ToClient, now: u64, frozen: Option<u64>) {
        // Old reliable outputs stay exact, but their old-host presence proofs
        // cannot become successor proofs or elicit new signatures in recovery.
        if frozen.is_some()
            && self.migration_security_fence.is_some()
            && matches!(&msg, ToClient::Epoch { .. } | ToClient::SeatPresence { .. })
        {
            if let ToClient::Epoch { members, .. } = &msg {
                self.host_problem |= self.frozen_key_conflict(members);
            }
            return;
        }
        // The player has not accepted this host yet: only a refusal or a
        // removal counts (an honest host refuses at `Joined`, before any Hello).
        if matches!(self.phase, ClientPhase::ConfirmHost(_))
            && !matches!(msg, ToClient::Reject { .. } | ToClient::Removed { .. })
        {
            return;
        }match msg {
            ToClient::Welcome { slot } => {
                // Seated once: after our Hello, while joining, on a seat that exists.
                if !self.said_hello
                    || self.slot.is_some()
                    || !matches!(self.phase, ClientPhase::Connecting(_))
                    || slot as usize >= crate::host::MAX_PLAYERS
                {
                    log::warn!("[client] ignoring Welcome to seat {slot} in {:?}", self.phase);
                    return;
                }
                self.slot = Some(slot);
                self.phase = ClientPhase::Lobby;
                // Seated: tell the host my handicap (it seats everyone at 1.0).
                if self.handicap != HANDICAP_DEFAULT {
                    self.send(&ToHost::SetHandicap(self.handicap));
                }
            }
            ToClient::Reject { reason } => {
                self.phase = ClientPhase::Rejected(reason);
            }
            ToClient::Lobby(mut l) => {
                // Names go on screen: cleaned as the host cleans its own.
                for p in &mut l.players {
                    p.name = proto::clean_name(&p.name);
                }
                // Seats nobody holds any more lose their persona (and the app is told).
                let gone: Vec<Slot> = self.personas.keys().copied().filter(|s| !l.players.iter().any(|p| p.slot == *s)).collect();
                for slot in gone {
                    self.personas.remove(&slot);
                    self.events.push(SessionEvent::PersonaChanged { slot });
                }
                self.persona_parts.retain(|s, _| l.players.iter().any(|p| p.slot == *s));
                for slot in 0..crate::host::MAX_PLAYERS as Slot {
                    if !l.players.iter().any(|p| p.slot == slot) {
                        self.vacate(slot);
                    }
                }
                self.lobby = Some(l);
                self.lobby_seen_at = self.presence_now;
                self.events.push(SessionEvent::LobbyChanged);
            }
            ToClient::Persona { slot, pubkey, part, parts, bytes, inbox_relays } => self.on_persona(slot, pubkey, part, parts, bytes, inbox_relays),
            ToClient::Epoch { epoch_id, members } => {self.on_epoch(epoch_id, members, self.presence_now)}
            ToClient::SeatPresence { slot, epoch_id, sig } => self.on_seat_presence(slot, epoch_id, sig),
            ToClient::ToLobby => {
                if matches!(self.phase, ClientPhase::Lobby) {
                    return;
                }
                if !matches!(
                    self.phase,
                    ClientPhase::Countdown | ClientPhase::Playing | ClientPhase::Over | ClientPhase::Results
                ) {
                    return;
                }
                self.phase = ClientPhase::Lobby;
                // A match called off: the clock on the freeze starts here.
                if self.frozen.as_ref().is_some_and(|f| f.over_at.is_none()) {
                    self.end_freeze_clock(self.presence_now);
                }
                self.sim = None;
                self.start = None;
                self.state = None;
                self.results = None;
                self.winner = None;
                self.incoming.clear();
                self.snapshots.clear();
                self.ghost = false;
                self.ghost_target = None;
                self.ready = false;
                self.rematch_end = None;
                self.countdown_shown = false;
                // A -/+ press during the hand-over (still in Results) updated only my
                // own value; tell the host so the lobby and my stepper agree.
                self.send(&ToHost::SetHandicap(self.handicap));
                self.events.push(SessionEvent::BackToLobby);
            }
            ToClient::Start(info) => self.on_start(info),
            ToClient::BallEnter { entry, from, arrive_at, lane } => {
                // Never spawn a ball the sim can't run; an ignored entry is
                // respawned elsewhere by the host's transit timeout.
                if !matches!(self.phase, ClientPhase::Countdown | ClientPhase::Playing) {
                    return;
                }
                // So is a new ball past what this client will hold at once.
                let live = self.sim.as_ref().map_or(0, |s| s.balls().len());
                if self.incoming.len() + live >= MAX_HELD_BALLS && !self.incoming.iter().any(|i| i.entry.id == entry.id) {
                    log::warn!("[client] holding {MAX_HELD_BALLS} balls already: ignoring ball {}", entry.id);
                    return;
                }
                let Some(t) = self.start.as_ref().map(|s| &s.tunables) else { return };
                let Some(entry) = crate::sanity::clean_entry(entry, t) else {
                    log::warn!("[client] ignoring a non-finite ball entry from the host");
                    return;
                };
                // A lane the receiver cannot place is dropped (the ball still arrives, by x).
                let mut entry = entry;
                let lane = lane.filter(ArrivalLane::is_sane).map(|l| self.local_lane(l, from, &mut entry));
                let host_now = frozen.unwrap_or_else(||self.clock.host_now(now));
                self.incoming.retain(|i| i.entry.id != entry.id);
                self.incoming.push(Incoming { entry, from, arrive_at, lane, announced_at: host_now.min(arrive_at) });
                self.events.push(SessionEvent::Incoming { ball: entry.id });
            }
            ToClient::RemoveBall { ball } => {
                self.incoming.retain(|i| i.entry.id != ball);
                if let Some(sim) = self.sim.as_mut() {
                    sim.remove_ball(ball);
                }
            }
            ToClient::Shards { delivery, chips } => {
                if self.phase != ClientPhase::Playing || self.ghost || chips.is_empty()
                    || chips.len() > 5 || delivery == 0 || delivery.checked_add(chips.len() as u64).is_none() {
                    return;
                }
                let (Some(sim), Some(st)) = (&mut self.sim, &self.start) else { return };
                for (i, e) in chips.into_iter().enumerate() {
                    let twang_core::RockSource::Ghost(by) = e.source else { continue };
                    if by != e.from && by != e.to && st.slots.contains(&by) && st.slots.contains(&e.from) {
                        sim.warn_shard(e, delivery + i as u64);
                    }
                }
            }
            ToClient::BumperPlaced { epoch, serial, by, pos } => {
                let fits = self.start.as_ref().is_some_and(|s| s.seed == epoch && s.slots.contains(&by) && crate::sanity::in_field(pos, &s.tunables, 0.0));
                if let (Some(sim), true) = (self.sim.as_mut(), fits) {
                    if sim.place_ordered(epoch, serial, by, pos) {
                        self.events.push(SessionEvent::BumperPlaced { by });
                    } else if !self.ghost && !sim.bumpers().iter().any(|b| b.serial == serial) {
                        // It is not standing here, so the host must not count it.
                        self.send(&ToHost::RockBroken { epoch, serial });
                    }
                }
            }
            ToClient::State(st) => self.on_state(st),
            ToClient::MatchOver { winner } => {
                // Only a match this client is in can end.
                if self.start.is_none()
                    || !matches!(self.phase, ClientPhase::Countdown | ClientPhase::Playing | ClientPhase::Over)
                {
                    return;
                }
                self.end_freeze_clock(self.presence_now);
                self.winner = Some(winner);
                self.phase = ClientPhase::Over;
                // Everyone starts the results not ready (the host resets its flags too).
                self.ready = false;
                self.rematch_end = None;
                self.incoming.clear();
                self.events.push(SessionEvent::MatchOver { winner });
                self.send_stats(now);
            }
            ToClient::Results(mut r) => {
                // Results end a match this client is in (a repeat is taken as before).
                let Some(start) = self.start.as_ref() else { return };
                if !matches!(
                    self.phase,
                    ClientPhase::Countdown | ClientPhase::Playing | ClientPhase::Over | ClientPhase::Results
                ) {
                    return;
                }
                // One row per seat of this match, at most.
                let mut seen = std::collections::BTreeSet::new();
                if r.standings.len() > start.slots.len()
                    || !r.standings.iter().all(|p| start.slots.contains(&p.slot) && seen.insert(p.slot))
                {
                    log::warn!("[client] ignoring results that do not fit this match's seats");
                    return;
                }
                for p in &mut r.standings {
                    p.name = proto::clean_name(&p.name);
                }
                // Results implies MatchOver, whichever comes first.
                self.end_freeze_clock(self.presence_now);
                self.results = Some(r);
                self.phase = ClientPhase::Results;
                self.events.push(SessionEvent::Results);
            }
            ToClient::Pong { id, client_t, host_t } => {
                if frozen.is_none() {self.clock.on_pong(id, client_t, host_t, now);
                }
            }
            ToClient::Snapshot(s) => {
                if frozen.is_none() {self.on_snapshot(s, now);
                }
            }
            ToClient::RematchCountdown { ends_at } => {
                if matches!(self.phase, ClientPhase::Lobby | ClientPhase::Results) {
                    if self.rematch_end != Some(ends_at) {
                        self.rematch_recv_at = now;
                    }
                    self.rematch_end = Some(ends_at);
                }
            }
            ToClient::RematchCancelled => self.rematch_end = None,
            ToClient::Migration(part) => self.on_migration(part),
            ToClient::KeepPass { host_key, secret } => {
                // The pass names the Keep's key. It is only believed when that is the key the
                // transport proved for this link (the welcome is signed with it). `host_key()` can
                // also come from `set_host_pubkey` (and a promoted standby after a takeover); that
                // key can only be the one the app named, so it cannot be used to claim another's.
                // With no key known (plain loopback) nothing matches and the pass is dropped.
                if self.host_key() == Some(host_key) {
                    self.events.push(SessionEvent::KeepPass { host_key, secret });
                } else {
                    log::warn!("[client] a Keep pass for a key other than the host's: dropped");
                }
            }
            ToClient::HostKey { runtime, sig } => self.on_host_key(runtime, sig, now),
            ToClient::Removed { reason } => {
                let reason: String = reason.chars().filter(|c| !c.is_control()).take(proto::MAX_REMOVED_REASON_CHARS).collect();
                self.events.push(SessionEvent::Removed { reason });
            }
        }
    }

    /// One migration envelope part: reassemble, and surface a complete payload
    /// or a dropped record. Never touches game state or the link.
    fn on_migration(&mut self, part: proto::MigrationPart) {
        use crate::migration::wire::Received;
        match self.migration_rx.receive(part) {
            Ok(Some(msg)) => self
                .events
                .push(SessionEvent::Migration(Received::Payload(msg))),
            Ok(None) => {}
            Err(why) => {
                log::warn!("[client] migration record dropped: {why:?}");
                self.events
                    .push(SessionEvent::Migration(Received::Rejected(why)));
            }
        }
    }

    /// Migration records dropped for a protocol error on this link.
    pub fn migration_rejected(&self) -> u32 {
        self.migration_rx.rejected()
    }

    /// Lobby or results, ready: tell the host I am still here (it cancels the
    /// 3-2-1 for a ready player it has not heard from for 1.5 s), every 500 ms
    /// during the countdown and every second otherwise. And if the host has
    /// settled on "not ready" for me (it cleared a flag it could not confirm,
    /// or dropped a tap), stop claiming ready.
    fn keep_ready_alive(&mut self, now: u64) {
        if !self.connected || !matches!(self.phase, ClientPhase::Lobby | ClientPhase::Results) || !self.ready {
            return;
        }
        let every = if self.rematch_end.is_some() { STILL_READY_COUNTDOWN_MS } else { STILL_READY_MS };
        if now >= self.still_ready_at.saturating_add(every) {
            self.still_ready_at = now;
            self.send(&ToHost::StillReady);
        }
        let host_says_no = self.lobby.is_some() && !self.ready_confirmed();
        if host_says_no && self.lobby_seen_at > self.ready_set_at && now >= self.lobby_seen_at.saturating_add(READY_SETTLE_MS) {
            self.ready = false;
        }
    }

    fn on_persona(&mut self, slot: Slot, pubkey: Option<[u8; 32]>, part: u8, parts: u8, bytes: Vec<u8>, inbox_relays: Vec<String>) {
        if slot as usize >= crate::host::MAX_PLAYERS {
            return;
        }
        let Some(pubkey) = pubkey else {
            self.persona_parts.remove(&slot);
            self.vacate(slot);
            if self.personas.remove(&slot).is_some() {
                self.events.push(SessionEvent::PersonaChanged { slot });
            }
            return;
        };
        // A seat frozen at Start cannot change hands mid-match.
        if self.migration_frozen_pins
            .get(&slot)
            .is_some_and(|key| *key != pubkey)
            || self.active_freeze().is_some_and(|f| {f.seats.get(slot as usize).is_some_and(|&(k, _)| k.is_some_and(|k| k != pubkey))}) {
            log::warn!("[client] the host changed slot {slot}'s persona key during a match; trusting nothing from this host");
            self.host_problem = true;
            return;
        }
        let done = |s: &mut Self, attestation: Option<Vec<u8>>, inbox_relays: Vec<String>| {
            s.persona_parts.remove(&slot);
            let now = s.presence_now;
            s.note_seen(slot, pubkey, now);
            s.personas.insert(slot, SeatPersona { pubkey, attestation, inbox_relays });
            s.events.push(SessionEvent::PersonaChanged { slot });
        };
        // Inbox relays ride on the first part only, and must pass the same checks decented-net applies.
        let relays_ok = proto::inbox_relays_ok(&inbox_relays) && (part == 0 || inbox_relays.is_empty());
        if parts == 0 {
            if !relays_ok {
                log::warn!("[client] bad inbox relays for slot {slot}");
                self.persona_parts.remove(&slot);
                return;
            }
            return done(self, None, inbox_relays);
        }
        let chunk_cap = if part == 0 && !inbox_relays.is_empty() { proto::PERSONA_FIRST_CHUNK } else { proto::PERSONA_CHUNK };
        let bad = parts > proto::MAX_PERSONA_PARTS || part >= parts || bytes.len() > chunk_cap || !relays_ok;
        if part == 0 {
            self.persona_parts.remove(&slot);
            if !bad {
                self.persona_parts.insert(slot, PersonaParts { pubkey, inbox_relays, parts, next: 0, data: Vec::new() });
            }
        }
        let Some(asm) = self.persona_parts.get_mut(&slot) else { return };
        if bad || asm.pubkey != pubkey || asm.parts != parts || asm.next != part {
            log::warn!("[client] malformed persona for slot {slot}");
            self.persona_parts.remove(&slot);
            return;
        }
        asm.data.extend_from_slice(&bytes);
        asm.next += 1;
        if asm.next == asm.parts {
            let data = std::mem::take(&mut asm.data);
            let relays = std::mem::take(&mut asm.inbox_relays);
            if data.len() <= proto::MAX_ATTESTATION {
                done(self, Some(data), relays);
            } else {
                self.persona_parts.remove(&slot);
            }
        }
    }

    fn on_start(&mut self, info: StartInfo) {
        let Some(me) = self.slot else { return };
        // A match starts from the lobby (or straight from the results): a repeated `Start` mid-match is a
        // hostile host re-arming the countdown, and must not count as another match.
        if !matches!(self.phase, ClientPhase::Lobby | ClientPhase::Results) {
            log::warn!("[client] ignoring Start in {:?}", self.phase);
            return;
        }
        // The host's settings run in our sim: refuse ones that would hang or
        // crash it (a zero step, a ball wider than the field, NaN...).
        let slots_ok = (2..=crate::host::MAX_PLAYERS).contains(&info.slots.len())
            && info.slots.contains(&me)
            && info.slots.windows(2).all(|w| w[0] < w[1])
            && info.handicaps.len() == info.slots.len();
        if let Err(why) = crate::sanity::tunables_ok(&info.tunables).and_then(|_| {
            if slots_ok { Ok(()) } else { Err("bad player list".to_string()) }
        }) {
            log::warn!("[client] refusing the host's match settings: {why}");
            self.transport.close();
            self.connected = false;
            self.phase = ClientPhase::Failed("The host sent game settings this version can't play.".into());
            return;
        }
        // Seats keep the state they have right now until the match is over.
        let mut seats = [(None, SeatPresenceState::Unverified); crate::host::MAX_PLAYERS];
        for (i, seat) in seats.iter_mut().enumerate() {
            let slot = i as Slot;
            let key = self.personas.get(&slot).map(|p| p.pubkey);
            // Only a seat that is Present right now stays Present.
            let present = self.live_presence(slot) == SeatPresenceState::Present;
            *seat = (key, if present { SeatPresenceState::Present } else { SeatPresenceState::Unverified });
        }
        self.frozen = Some(Frozen { seats, since: self.presence_now, over_at: None });
        self.post_match_sent = false;
        let lanes = if self.seeded_order { opponents_in_display_order(info.seed, &info.slots, &info.slots, me) } else { opponents(&info.slots, me) };
        let layout = layout_for_with(info.mode, me, &lanes, info.seed, &info.tunables);
        let mut sim = FieldSim::new(layout, info.tunables.clone(), me);
        sim.enable_match_asteroids();
        // Only my own handicap runs on my field.
        if let Some(i) = info.slots.iter().position(|&s| s == me) {
            sim.set_handicap(info.handicaps[i]);
        }
        if let Some(grip) = self.grip {
            sim.set_grip(grip);
        }
        if let Some(extras) = &self.extras {
            sim.set_extras(extras.clone());
        }
        self.sim = Some(sim);
        self.state = None;
        self.results = None;
        self.winner = None;
        self.incoming.clear();
        self.snapshots.clear();
        self.stats = FieldStats::default();
        self.rally = 0;
        self.ghost = false;
        self.ghost_target = None;
        self.last_bumper = None;
        self.lives_seen = None;
        self.ready = false;
        // A rematch 3-2-1 ran on the results screen: play begins at once, no second countdown.
        // (judged by the times: a start that is not at that 3-2-1's end still gets its own GET READY)
        self.countdown_shown = self.rematch_end.take().is_some_and(|end| info.start_at <= end);
        self.start = Some(info);
        self.phase = ClientPhase::Countdown;
        self.events.push(SessionEvent::CountdownStarted);
    }

    fn on_state(&mut self, st: MatchStateView) {
        if let Some(me) = self.slot.and_then(|s| st.players.iter().find(|p| p.slot == s)) {
            if self.lives_seen.is_some_and(|l| me.lives < l) {
                self.events.push(SessionEvent::LifeLost { lives: me.lives });
            }
            self.lives_seen = Some(me.lives);
            if !me.alive && !self.ghost && st.phase != MatchPhase::Countdown {
                self.ghost = true;
                self.events.push(SessionEvent::Eliminated);
                if let Some(sim) = self.sim.as_mut() {
                    sim.set_touches(&[]);
                }
            }
        }
        self.state = Some(st);
        // Eliminations re-divide the lanes.
        if let (Some(me), Some(sim)) = (self.slot, self.sim.as_mut()) {
            let lanes = Self::lanes_in(self.seeded_order, self.state.as_ref(), self.start.as_ref(), me);
            if sim.layout().lanes != lanes {
                sim.set_lanes(lanes);
            }
        }
        if self.ghost && !self.state.as_ref().is_some_and(|s| s.players.iter().any(|p| Some(p.slot) == self.ghost_target && p.alive)) {
            self.ghost_target = None;
            self.cycle_ghost_target();
        }
    }

    fn on_snapshot(&mut self, s: FieldSnapshot, now: u64) {
        if Some(s.owner) == self.slot {
            return;
        }
        // Thumbnails draw these: nothing non-finite or off the field.
        // The host relays only snapshots that are not from the future; so do we.
        let elapsed = self.match_time_ms(now).unwrap_or(0);
        if !self.start.as_ref().is_some_and(|st| st.seed == s.rocks.epoch && st.slots.contains(&s.owner) && crate::sanity::snapshot_ok(&s, &st.tunables, elapsed)) {
            return;
        }
        match self.snapshots.get_mut(&s.owner) {
            Some(pair) => {
                if s.time_ms <= pair.latest.0.time_ms {
                    return; // Out of order: keep the newer one.
                }
                let old = std::mem::replace(&mut pair.latest, (s, now));
                pair.prev = Some(old);
            }
            None => {
                self.snapshots.insert(s.owner, SnapshotPair { prev: None, latest: (s, now) });
            }
        }
    }

    fn spawn_due(&mut self, host_now: u64) {
        let due: Vec<Incoming> = {
            let (due, keep): (Vec<_>, Vec<_>) = self.incoming.drain(..).partition(|i| host_now >= i.arrive_at);
            self.incoming = keep;
            due
        };
        for mut i in due {
            i.entry.x = self.placed(&i).0;
            if let Some(sim) = self.sim.as_mut() {
                sim.spawn_ball(i.entry);
                self.send(&ToHost::BallArrived { ball: i.entry.id });
                self.events.push(SessionEvent::BallArrived { ball: i.entry.id });
            }
        }
    }

    fn on_field_event(&mut self, ev: &FieldEvent, host_now: u64) {
        match *ev {
            FieldEvent::BallExited { id, via, velocity, power, last_hitter, family, .. } => {
                self.send(&ToHost::BallExit { ball: id, via, velocity, power, last_hitter, family, sent_at: host_now });
            }
            FieldEvent::Split { parent, child, .. } => {
                self.send(&ToHost::BallSplit { parent, child });
            }
            FieldEvent::Fused { kept, gone, .. } => {
                self.send(&ToHost::BallFused { kept, gone });
            }
            FieldEvent::GoalConceded { id, last_hitter } => {
                self.send(&ToHost::GoalConceded { ball: id, last_hitter });
                self.rally = 0;
            }
            FieldEvent::BandBounce { .. } => self.bump_rally(),
            FieldEvent::Caught { .. } => {
                self.stats.catches += 1;
                self.bump_rally();
            }
            FieldEvent::Fired { power, .. } => {
                if power {
                    self.stats.power_shots += 1;
                    self.stats_dirty = true;
                }
            }
            // One snap, however many balls it let go.
            FieldEvent::BandSnapped { ball: Some(_), .. } => {
                self.stats.snaps += 1;
                self.stats_dirty = true;
            }
            _ => {}
        }
    }

    fn bump_rally(&mut self) {
        self.rally += 1;
        self.stats.longest_rally = self.stats.longest_rally.max(self.rally);
        self.stats_dirty = true;
    }

    fn send_stats(&mut self, now: u64) {
        self.stats_dirty = false;
        self.last_stats = now;
        let s = self.stats;
        self.send(&ToHost::Stats(s));
    }

    fn send(&mut self, msg: &ToHost) {
        match proto::encode(msg) {
            Ok(b) => self.transport.send_reliable(b),
            Err(e) => log::error!("[client] cannot encode {msg:?}: {e:?}"),
        }
    }

    fn send_lossy(&mut self, msg: &ToHost) {
        match proto::encode(msg) {
            Ok(b) => self.transport.send_lossy(b),
            Err(e) => log::warn!("[client] snapshot too large: {e:?}"),
        }
    }
}

pub struct MigrationClientBatch {
    pub reliable: Vec<(u64, Vec<u8>)>,
    pub lossy: Vec<Vec<u8>>,
    pub events: Vec<SessionEvent>,
    pub closed: bool,
}
struct MigrationCapture {
    incoming: std::collections::VecDeque<ClientNetEvent>,
    reliable: Vec<Vec<u8>>,
    lossy: Vec<Vec<u8>>,
    bytes: usize,
    rtt: Option<u32>,
    closed: bool,
    overflow: bool,
}
impl MigrationCapture {
    fn send(&mut self, bytes: Vec<u8>, reliable: bool) {
        use decented_net::migration::{MAX_JOURNAL_BYTES, MAX_JOURNAL_RECORDS};
        if self.overflow
            || bytes.len() > decented_net::MAX_RELIABLE_LEN
            || self.reliable.len() + self.lossy.len() >= MAX_JOURNAL_RECORDS
            || self
                .bytes
                .checked_add(bytes.len())
                .is_none_or(|n| n > MAX_JOURNAL_BYTES)
        {
            self.overflow = true;
            return;
        }
        self.bytes += bytes.len();
        if reliable {
            self.reliable.push(bytes);
        } else {
            self.lossy.push(bytes);
        }
    }
}
struct MigrationClientTransport(std::sync::Arc<std::sync::Mutex<MigrationCapture>>);
fn sign_presence(signer: &std::sync::Mutex<PresenceSigner>, digest: &[u8; 32]) -> [u8; 64] {
    // A callback panic is contained by the transaction boundary. Poisoning
    // does not replace the original service or prevent a later explicit retry.
    let signer = signer.lock().unwrap_or_else(|poison| poison.into_inner());
    signer(digest)
}
impl ClientTransport for MigrationClientTransport {
    fn poll(&mut self) -> Option<ClientNetEvent> {
        self.0.lock().unwrap().incoming.pop_front()
    }
    fn send_reliable(&mut self, bytes: Vec<u8>) {
        self.0.lock().unwrap().send(bytes, true);
    }
    fn send_lossy(&mut self, bytes: Vec<u8>) {
        self.0.lock().unwrap().send(bytes, false);
    }
    fn rtt_ms(&self) -> Option<u32> {
        self.0.lock().unwrap().rtt
    }
    fn close(&mut self) {
        self.0.lock().unwrap().closed = true;}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A transport that hands out scripted events and records what was sent.
    struct Scripted {
        events: Vec<ClientNetEvent>,
        sent: Arc<Mutex<Vec<Vec<u8>>>>,
        closed: Arc<Mutex<bool>>,
    }

    impl ClientTransport for Scripted {
        fn poll(&mut self) -> Option<ClientNetEvent> {
            (!self.events.is_empty()).then(|| self.events.remove(0))
        }
        fn send_reliable(&mut self, bytes: Vec<u8>) {
            self.sent.lock().unwrap().push(bytes);
        }
        fn send_lossy(&mut self, _: Vec<u8>) {}
        fn rtt_ms(&self) -> Option<u32> {
            None
        }
        fn close(&mut self) {
            *self.closed.lock().unwrap() = true;
        }
    }

    type Sent = Arc<Mutex<Vec<Vec<u8>>>>;

    fn scripted(host: Option<HostIdentity>) -> (ClientSession, Sent, Arc<Mutex<bool>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let closed = Arc::new(Mutex::new(false));
        let t = Scripted {
            events: vec![ClientNetEvent::Connected { host }],
            sent: Arc::clone(&sent),
            closed: Arc::clone(&closed),
        };
        (ClientSession::new(Box::new(t), "Ava", 2), sent, closed)
    }

    fn hellos(sent: &Mutex<Vec<Vec<u8>>>) -> usize {
        sent.lock()
            .unwrap()
            .iter()
            .filter(|b| matches!(proto::decode::<ToHost>(b), Ok(ToHost::Hello { .. })))
            .count()
    }

    #[test]
    fn a_snap_that_lets_three_balls_go_is_one_snap_and_each_catch_is_a_return() {
        use twang_core::SnapReason;
        let (mut s, ..) = scripted(None);
        for id in 1..=3 {
            s.on_field_event(&FieldEvent::Caught { id, sag: 0.1, pos: Vec2::ZERO, speed_in: 1.0 }, 0);
        }
        for id in 1..=3 {
            s.on_field_event(&FieldEvent::Snapped { id }, 0);
        }
        s.on_field_event(&FieldEvent::BandSnapped { reason: SnapReason::Held, ball: Some(1) }, 0);
        // A full stretch with nothing held is not counted, as before.
        s.on_field_event(&FieldEvent::BandSnapped { reason: SnapReason::Stretched, ball: None }, 0);
        assert_eq!((s.stats.snaps, s.stats.catches, s.rally), (1, 3, 3));
    }

    #[test]
    fn migration_setup_in_two_parts_is_surfaced_and_touches_nothing_else() {
        use crate::migration::wire::{split, Received, Reject};
        use crate::proto::ToClientMigration;
        let armed = ToClientMigration::Armed {
            armed: vec![1; 400],
            certificate: vec![2; 1004],
        };
        let parts = split(&armed).unwrap();
        assert_eq!(parts.len(), 2);
        let wire = |p: &proto::MigrationPart| {
            ClientNetEvent::Reliable(proto::encode(&ToClient::Migration(p.clone())).unwrap())
        };
        // The same session with and without the migration messages (and a stray part 1 after them).
        let run = |extra: Vec<ClientNetEvent>| {
            let sent = Arc::new(Mutex::new(Vec::new()));
            let closed = Arc::new(Mutex::new(false));
            let mut events = vec![ClientNetEvent::Connected { host: None }];
            events.extend(extra);
            let t = Scripted {
                events,
                sent: Arc::clone(&sent),
                closed: Arc::clone(&closed),
            };
            let mut s = ClientSession::new(Box::new(t), "Ava", 2);
            let evs = s.update(0);
            let kinds: Vec<_> = sent
                .lock()
                .unwrap()
                .iter()
                .map(|b| std::mem::discriminant(&proto::decode::<ToHost>(b).unwrap()))
                .collect();
            let closed = *closed.lock().unwrap();
            (s, evs, kinds, closed)
        };
        let (plain, plain_evs, plain_sent, _) = run(vec![]);
        let (s, evs, sent, closed) = run(vec![wire(&parts[0]), wire(&parts[1]), wire(&parts[1])]);
        let mut expected = plain_evs.clone();
        expected.push(SessionEvent::Migration(Received::Payload(armed)));
        expected.push(SessionEvent::Migration(Received::Rejected(
            Reject::OutOfOrder,
        )));
        assert_eq!(evs, expected);
        assert_eq!(sent, plain_sent, "nothing sent in reply");
        assert!(!closed && s.connected, "a bad record keeps the link");
        assert_eq!(*s.phase(), *plain.phase());
        assert_eq!(s.migration_rejected(), 1);
        assert_eq!(plain.migration_rejected(), 0);
    }

    #[test]
    fn a_proven_host_must_be_confirmed_before_the_lobby() {
        let host = HostIdentity { name: "Mum".into(), pubkey: "a1b2c3d4e5f6".into(), npub: "npub1qwertyuiopas".into(), attestation: None, inbox_relays: Vec::new() };
        let (mut s, sent, _) = scripted(Some(host.clone()));
        s.update(0);
        s.update(6_000);
        assert_eq!(*s.phase(), ClientPhase::ConfirmHost(host.clone()));
        assert!(sent.lock().unwrap().is_empty(), "nothing (not even pings) before the player accepts");
        assert_eq!(host.npub_prefix(), "qwertyui");
        s.confirm_host();
        assert_eq!(hellos(&sent), 1, "accepting sends the lobby hello");
        assert!(matches!(s.phase(), ClientPhase::Connecting(_)));
        s.confirm_host();
        assert_eq!(hellos(&sent), 1, "only once");
    }

    #[test]
    fn declining_the_host_leaves_without_a_hello() {
        let host = HostIdentity { name: "Stranger".into(), pubkey: "ff".into(), npub: "npub1x".into(), attestation: None, inbox_relays: Vec::new() };
        let (mut s, sent, closed) = scripted(Some(host));
        s.update(0);
        s.leave();
        assert!(*closed.lock().unwrap());
        assert_eq!(hellos(&sent), 0);
    }

    #[test]
    fn an_in_process_transport_goes_straight_to_the_lobby() {
        let (mut s, sent, _) = scripted(None);
        s.update(0);
        assert_eq!(hellos(&sent), 1);
    }

    /// On the confirm screen only a refusal or a removal counts. A host
    /// that sends `Welcome`, `MatchOver` or `Results` before the player
    /// accepted it moves nothing and gets nothing back.
    #[test]
    fn an_unconfirmed_host_cannot_skip_the_confirm_screen() {
        let host = HostIdentity { name: "Mum".into(), pubkey: "a1b2c3d4e5f6".into(), npub: "npub1qwertyuiopas".into(), attestation: None, inbox_relays: Vec::new() };
        let results = ToClient::Results(proto::ResultsView { winner: Some(0), standings: Vec::new() });
        for msg in [ToClient::Welcome { slot: 0 }, ToClient::MatchOver { winner: Some(0) }, results] {
            let (mut s, sent, _) = scripted(Some(host.clone()));
            s.update(0);
            s.on_msg_at(msg.clone(), 10, None);
            let evs = s.update(6_000);
            assert_eq!(*s.phase(), ClientPhase::ConfirmHost(host.clone()), "{msg:?}");
            assert_eq!(s.slot, None, "{msg:?}");
            assert!(evs.is_empty(), "{msg:?}: {evs:?}");
            assert!(sent.lock().unwrap().is_empty(), "{msg:?}: nothing sent");
        }
        // A refusal still gets through.
        let (mut s, _, _) = scripted(Some(host));
        s.update(0);
        s.on_msg_at(ToClient::Reject { reason: RejectReason::Unverified }, 10, None);
        assert_eq!(*s.phase(), ClientPhase::Rejected(RejectReason::Unverified));
    }

    /// `Welcome` seats a client once, after its Hello, in range.
    #[test]
    fn welcome_seats_once_after_hello_and_only_in_range() {
        // Before any Hello: ignored.
        let (mut s, _, _) = scripted(None);
        s.on_msg_at(ToClient::Welcome { slot: 0 }, 0, None);
        assert_eq!(s.slot, None);
        assert!(matches!(s.phase(), ClientPhase::Connecting(_)));
        s.update(0);
        // A seat that cannot exist: ignored.
        s.on_msg_at(ToClient::Welcome { slot: crate::host::MAX_PLAYERS as Slot }, 10, None);
        assert_eq!(s.slot, None);
        assert!(matches!(s.phase(), ClientPhase::Connecting(_)));
        s.on_msg_at(ToClient::Welcome { slot: 2 }, 20, None);
        assert_eq!((s.slot, s.phase().clone()), (Some(2), ClientPhase::Lobby));
        // A second one changes nothing.
        s.on_msg_at(ToClient::Welcome { slot: 3 }, 30, None);
        assert_eq!((s.slot, s.phase().clone()), (Some(2), ClientPhase::Lobby));
    }

    #[test]
    fn clock_sync_picks_the_lowest_rtt_sample() {
        let mut c = ClockSync::default();
        // Host clock runs 10 s ahead of ours.
        let skew = 10_000i64;
        let pings = c.tick(1000);
        assert_eq!(pings.len(), 1);
        let mut sent: Vec<(u32, u64)> = Vec::new();
        let mut local = 1000;
        for p in pings {
            if let ToHost::Ping { id, client_t } = p {
                sent.push((id, client_t));
            }
        }
        while sent.len() < 5 {
            local += 40;
            for p in c.tick(local) {
                if let ToHost::Ping { id, client_t } = p {
                    sent.push((id, client_t));
                }
            }
        }
        // RTTs 300, 80 (symmetric), 200, 250, 400.
        let rtts = [300u64, 80, 200, 250, 400];
        for (i, (id, t)) in sent.iter().enumerate() {
            let rtt = rtts[i];
            let host_t = (*t as i64 + skew + rtt as i64 / 2) as u64;
            c.on_pong(*id, *t, host_t, t + rtt);
        }
        assert_eq!(c.rtt_ms(), Some(80));
        assert_eq!(c.offset_ms(), Some(skew));
        assert_eq!(c.host_now(5000), 15_000);
    }
}
#[cfg(test)]
mod migration_pause_tests {
    use super::*;
    #[test]
    fn paused_wall_time_is_not_prediction_skew_or_a_security_extension() {
        let mut client = ClientSession::new(crate::migration::null_client(), "Player", 0);
        client.slot = Some(0);
        client.clock.offset = Some(0);
        client.last_now = Some(6100);
        let mut sim = FieldSim::new(
            FieldLayout::new(twang_core::Mode::Duel, vec![1]),
            Tunables::default(),
            0,
        );
        sim.step(5.1);
        client.sim = Some(sim);
        client.nonces.push(([3; 32], 100));
        client.presence_now = 6100;
        let frozen = client.clock.host_now(6100);
        let nonces = client.nonces.clone();
        let correction = client
            .rebase_for_migration(6800, frozen, 6000, 1000)
            .unwrap();
        assert!((correction + 0.1).abs() < 0.01);
        assert_eq!(client.clock.host_now(6800), 6000);
        assert_eq!(client.last_now, Some(6800));
        assert_eq!(client.nonces, nonces);
        assert_eq!(client.presence_now, 6800);
        let time = client.sim.as_ref().unwrap().time();
        assert!(client.rebase_for_migration(7000, 6400, 6000, 1000).is_err());
        assert_eq!(client.sim.as_ref().unwrap().time(), time);
        assert_eq!(client.last_now, Some(6800));
    }
    #[test]
    fn early_field_takeover_clamps_and_exact_rebase_keeps_timers() {
        let field = |seconds: f32| {
            let mut sim = FieldSim::new(FieldLayout::new(twang_core::Mode::Duel, vec![1]), Tunables::default(), 0);
            sim.step(seconds);
            sim
        };
        let mut client = ClientSession::new(crate::migration::null_client(), "Player", 0);
        client.slot = Some(0);
        client.clock.offset = Some(0);
        client.clock.next_id = 7;
        // The field is 40 ms old and the correction is 120 ms: clamped to 0,
        // not refused (which would leave this survivor paused).
        client.sim = Some(field(0.040));
        client.last_bumper = Some(6000);
        client.migration_rebase_clock(6200, 5880, 120).unwrap();
        assert_eq!(client.sim.as_ref().unwrap().time(), 0.0);
        assert_eq!(client.last_bumper, Some(5880));
        assert_eq!(client.clock.host_now(6200), 5880);
        assert_eq!((client.clock.next_id, client.clock.round_first_id), (7, 7));
        // A negative correction moves the cooldown stamp forward.
        client.migration_rebase_clock(6300, 5880, -30).unwrap();
        assert_eq!(client.last_bumper, Some(5910));
        // The field moves by exactly -delta (no millisecond rounding), and
        // the delta-0 re-anchor at Resume leaves it bit-identical.
        client.sim = Some(field(5.1234567));
        let before = client.sim.as_ref().unwrap().time();
        client.migration_rebase_clock(6400, 5880, 16).unwrap();
        let after = client.sim.as_ref().unwrap().time();
        assert!((after - (before - 0.016)).abs() < 1e-9, "{before} {after}");
        client.migration_rebase_clock(6500, 5880, 0).unwrap();
        assert_eq!(client.sim.as_ref().unwrap().time().to_bits(), after.to_bits());
    }
}

#[cfg(test)]
mod migration_transaction_tests {
    use super::*;
    use decented_net::migration::{DeliveryJournal, Error, IntentJournal, MAX_JOURNAL_RECORDS};
    /// Seated in the lobby, with no match started.
    fn seated() -> (
        ClientSession,
        std::sync::Arc<std::sync::Mutex<MigrationCapture>>,
    ) {
        let capture = std::sync::Arc::new(std::sync::Mutex::new(MigrationCapture {
            incoming: Default::default(),
            reliable: vec![],
            lossy: vec![],
            bytes: 0,
            rtt: None,
            closed: false,
            overflow: false,
        }));
        let mut client = ClientSession::new(
            Box::new(MigrationClientTransport(capture.clone())),
            "Player",
            0,
        );
        client.slot = Some(0);
        client.phase = ClientPhase::Lobby;
        client.clock.offset = Some(0);
        (client, capture)
    }
    fn playing() -> (
        ClientSession,
        std::sync::Arc<std::sync::Mutex<MigrationCapture>>,
    ) {
        let (mut client, capture) = seated();
        client.on_start(StartInfo {
            seed: 42,
            mode: twang_core::Mode::Duel,
            slots: vec![0, 1],
            start_at: 0,
            tunables: Tunables::default(),
            handicaps: vec![10, 10],
        });
        client.phase = ClientPhase::Playing;
        client.last_now = Some(0);
        let keys = decented_net::Keys::generate();
        let (key, signer) = crate::presence::signer_from_keys(&keys);
        client.set_presence_signer(key, signer);
        (client, capture)
    }
    fn ball_enter(id: BallId, arrive_at: u64) -> ToClient {
        ToClient::BallEnter { entry: twang_core::BallEntry::drop_in(id, 0.5, 0.0, 1.0), from: Some(1), arrive_at, lane: None }
    }
    /// A rock the host counts but this field won't put up is reported back, so it stops counting.
    #[test]
    fn a_rock_this_field_cannot_take_is_reported_as_not_standing() {
        let (mut client, capture) = seated();
        client.on_start(StartInfo {
            seed: 42,
            mode: twang_core::Mode::Party,
            slots: vec![0, 1, 2],
            start_at: 0,
            tunables: Tunables::default(),
            handicaps: vec![10; 3],
        });
        client.phase = ClientPhase::Playing;
        let place = |client: &mut ClientSession, epoch: u64, serial: u32, by: Slot| {
            capture.lock().unwrap().reliable.clear();
            client.on_msg_at(ToClient::BumperPlaced { epoch, serial, by, pos: Vec2::new(0.1 * serial as f32, 1.2) }, 0, None);
            let sent: Vec<ToHost> = capture.lock().unwrap().reliable.iter().map(|b| proto::decode(b).unwrap()).collect();
            (client.sim.as_ref().unwrap().bumpers().len(), sent)
        };
        for serial in 1..=3 {
            assert_eq!(place(&mut client, 42, serial, 2), (serial as usize, vec![]));
        }
        let broken = |serial| vec![ToHost::RockBroken { epoch: 42, serial }];
        assert_eq!(place(&mut client, 42, 4, 2), (3, broken(4)), "a fourth of one player's");
        assert_eq!(place(&mut client, 42, 2, 2), (3, vec![]), "a repeat of one that stands");
        assert_eq!(place(&mut client, 42, 4, 2), (3, broken(4)), "a repeat of one that doesn't");
        assert_eq!(place(&mut client, 41, 5, 1), (3, vec![]), "another match's");
        assert_eq!(place(&mut client, 42, 5, 7), (3, vec![]), "nobody's");
        assert_eq!(place(&mut client, 42, 5, 1), (4, vec![]), "another player's first");
        client.ghost = true;
        assert_eq!(place(&mut client, 42, 4, 2), (4, vec![]), "a player who is out has no field to report");
    }
    /// The balls a host can make this client hold (waiting and on the
    /// field) are bounded; an honest stream below the bound is untouched.
    #[test]
    fn a_ball_enter_flood_is_bounded_and_an_honest_stream_is_not() {
        let (mut client, _) = playing();
        let flood = MAX_HELD_BALLS as BallId + 700;
        // Some due now (they become live balls), the rest far ahead.
        for id in 1..=600 {
            client.on_msg_at(ball_enter(id, 0), 0, None);
        }
        client.update(16);
        assert!(!client.sim.as_ref().unwrap().balls().is_empty());
        for id in 601..=flood {
            client.on_msg_at(ball_enter(id, u64::MAX), 16, None);
        }
        let held = client.incoming.len() + client.sim.as_ref().unwrap().balls().len();
        assert_eq!(held, MAX_HELD_BALLS, "held up to the bound and no further");
        // A repeat of a waiting ball still replaces it at the bound.
        client.on_msg_at(ball_enter(700, 5), 16, None);
        assert!(client.incoming.iter().any(|i| i.entry.id == 700 && i.arrive_at == 5));
        assert_eq!(client.incoming.len() + client.sim.as_ref().unwrap().balls().len(), MAX_HELD_BALLS);

        let (mut client, _) = playing();
        for id in 1..=40 {
            client.on_msg_at(ball_enter(id, u64::MAX), 0, None);
        }
        assert_eq!(client.incoming.len(), 40);
        // Outside a running match nothing is queued.
        for phase in [ClientPhase::Over, ClientPhase::Results, ClientPhase::Lobby] {
            let (mut client, _) = playing();
            client.phase = phase.clone();
            client.on_msg_at(ball_enter(1, u64::MAX), 0, None);
            assert!(client.incoming.is_empty(), "{phase:?}");
        }
    }
    fn row(slot: Slot, name: &str) -> proto::PlayerResult {
        proto::PlayerResult { slot, name: name.into(), style: Style::palette(0), goals: 0, lives_left: 0, stats: Default::default(), handicap: 10, out_by: None }
    }
    /// Names a host relays are cleaned like the host's own; results must
    /// list distinct seats of this match, no more rows than it had seats.
    #[test]
    fn relayed_names_are_cleaned_and_impossible_results_are_ignored() {
        let (mut client, _) = playing();
        let player = proto::LobbyPlayer { slot: 1, name: "Eve\u{202E}lin".into(), style: Style::palette(1), ready: false, link: proto::LinkKind::Lan, rtt_ms: None, handicap: 10, bot: false };
        client.on_msg_at(ToClient::Lobby(proto::LobbyView { players: vec![player], ..Default::default() }), 10, None);
        assert_eq!(client.lobby.as_ref().unwrap().players[0].name, "Evelin");
        let bad = [
            ("an unknown seat", vec![row(0, "A"), row(2, "B")]),
            ("a seat twice", vec![row(0, "A"), row(0, "A")]),
            ("more rows than seats", vec![row(0, "A"), row(1, "B"), row(1, "B")]),
        ];
        for (why, standings) in bad {
            let (mut client, capture) = playing();
            let sent = capture.lock().unwrap().reliable.len();
            client.on_msg_at(ToClient::Results(proto::ResultsView { winner: Some(0), standings }), 10, None);
            assert_eq!(*client.phase(), ClientPhase::Playing, "{why}");
            assert!(client.results.is_none(), "{why}");
            assert_eq!(capture.lock().unwrap().reliable.len(), sent, "{why}: nothing sent");
        }
        let (mut client, _) = playing();
        let standings = vec![row(1, "B\u{200B}ob\u{2066}"), row(0, "Ann")];
        client.on_msg_at(ToClient::Results(proto::ResultsView { winner: Some(1), standings }), 10, None);
        assert_eq!(*client.phase(), ClientPhase::Results);
        let names: Vec<_> = client.results.as_ref().unwrap().standings.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Bob", "Ann"]);
    }
    /// A `Welcome` in the middle of a match changes nothing, so a second
    /// `Start` stays refused.
    #[test]
    fn a_second_welcome_mid_match_changes_nothing() {
        let (mut client, capture) = playing();
        let sent = capture.lock().unwrap().reliable.len();
        client.on_msg_at(ToClient::Welcome { slot: 1 }, 10, None);
        assert_eq!((client.slot, client.phase().clone()), (Some(0), ClientPhase::Playing));
        let seed = client.start.as_ref().unwrap().seed;
        client.on_msg_at(
            ToClient::Start(StartInfo {
                seed: seed + 1,
                mode: twang_core::Mode::Duel,
                slots: vec![0, 1],
                start_at: 0,
                tunables: Tunables::default(),
                handicaps: vec![10, 10],
            }),
            20,
            None,
        );
        assert_eq!(client.start.as_ref().unwrap().seed, seed);
        assert_eq!(*client.phase(), ClientPhase::Playing);
        assert_eq!(capture.lock().unwrap().reliable.len(), sent, "nothing sent");
    }
    /// `MatchOver` and `Results` end only a match this client is in. In
    /// the lobby with no match started they are ignored; from the countdown,
    /// play or the end screen they are taken. A `MatchOver` after the results
    /// changes nothing.
    #[test]
    fn match_over_and_results_end_only_a_started_match() {
        let results = || ToClient::Results(proto::ResultsView { winner: Some(1), standings: vec![row(1, "B"), row(0, "A")] });
        for msg in [ToClient::MatchOver { winner: Some(1) }, results()] {
            let (mut client, capture) = seated();
            let events = client.events.len();
            client.on_msg_at(msg.clone(), 10, None);
            assert_eq!(*client.phase(), ClientPhase::Lobby, "{msg:?}");
            assert!(client.winner.is_none() && client.results.is_none(), "{msg:?}");
            assert_eq!(client.events.len(), events, "{msg:?}: no event");
            assert!(capture.lock().unwrap().reliable.is_empty(), "{msg:?}: nothing sent");
        }
        for phase in [ClientPhase::Countdown, ClientPhase::Playing, ClientPhase::Over] {
            let (mut client, _) = playing();
            client.phase = phase.clone();
            client.on_msg_at(ToClient::MatchOver { winner: Some(1) }, 10, None);
            assert_eq!((client.phase().clone(), client.winner), (ClientPhase::Over, Some(Some(1))), "{phase:?}");
            assert!(client.events.iter().any(|e| matches!(e, SessionEvent::MatchOver { winner: Some(1) })), "{phase:?}");
            let (mut client, _) = playing();
            client.phase = phase.clone();
            client.on_msg_at(results(), 10, None);
            assert_eq!(*client.phase(), ClientPhase::Results, "{phase:?}");
            assert!(client.results.is_some(), "{phase:?}");
        }
        let (mut client, _) = playing();
        client.on_msg_at(results(), 10, None);
        client.on_msg_at(ToClient::MatchOver { winner: Some(0) }, 20, None);
        assert_eq!((client.phase().clone(), client.winner), (ClientPhase::Results, None));
    }
    fn endpoint_fixture() -> (
        decented_net::migration::Root,
        decented_net::migration::PlayerEndpoint,
        decented_net::migration::Sequencer,
        decented_net::Keys,
    ) {
        use decented_net::migration::*;
        let original = decented_net::Keys::generate();
        let standby = decented_net::Keys::generate();
        let player = decented_net::Keys::generate();
        let root = Root {
            session: fresh_session().unwrap(),
            app: "twang-native-security-test".into(),
            transport_version: 7,
            game_version: u32::from(proto::PROTO_VERSION),
            checkpoint_version: crate::host::checkpoint::SCHEMA,
            host: original.public_key().to_bytes(),
            standby: standby.public_key().to_bytes(),
            controller: original.public_key().to_bytes(),
            code: room_code_hash("ABCDEF").unwrap(),
            created_day: 20741,
            roster_revision: 1,
            members: vec![Member {
                player: 1,
                seat: 0,
                key: Some(player.public_key().to_bytes()),
            }],
            config: [1; 32],
            content: [2; 32],
            limits: ResourceLimits::default(),
        };
        let mut descriptor = Descriptor::offer(root.clone(), &original).unwrap();
        descriptor.consent(&standby).unwrap();
        let image = SessionImage::initial(&root, &[(1, 9)], vec![0], 1, 100).unwrap();
        let capability = CapabilityAck::sign(
            &root,
            1,
            state_hash(&image.encode(&root).unwrap()).unwrap(),
            1,
            &player,
        )
        .unwrap();
        let mut activation = Activation::new_session(descriptor.clone(), image).unwrap();
        activation.acknowledge(capability.clone()).unwrap();
        let (seq, armed) = activation
            .arm(&standby, |bytes| Ok(bytes.to_vec()))
            .unwrap();
        let certificate = seq.membership_certificate(&standby).unwrap();
        let policy = EndpointPolicy {
            descriptor: descriptor.clone(),
            role: LinkRole::Original,
            promotion: None,
            membership: Some(certificate.clone()),
        };
        let binding = ConnectionBinding {
            session: root.session,
            descriptor: root.digest().unwrap(),
            term: 0,
            client: LinkRole::Player,
            server: LinkRole::Original,
        };
        let channel = Channel::new_bound(
            &policy,
            binding,
            ChannelSide::Client,
            player.public_key().to_bytes(),
            root.host,
            [7; 32],
        )
        .unwrap();
        let endpoint = PlayerEndpoint::new(
            descriptor,
            &armed,
            &capability,
            certificate,
            channel,
            player,
        )
        .unwrap();
        (root, endpoint, seq, standby)
    }
    fn door_identity(door: &decented_net::Keys) -> HostIdentity {
        HostIdentity {
            name: "Bluetooth game".into(),
            pubkey: door.public_key().to_hex(),
            npub: decented_net::npub_of(&door.public_key()),
            attestation: None,
            inbox_relays: vec![],
        }
    }

    /// With no host key (none proven, or a Bluetooth link before its
    /// binding), neither migration check passes: an unknown key is not the
    /// root's host.
    #[test]
    fn the_migration_checks_fail_closed_while_the_host_key_is_unknown() {
        let (root, endpoint, mut seq, key) = endpoint_fixture();
        let (mut client, _wire) = playing();
        client.presence_pubkey = None;
        client.presence_signer = None;
        let original = HostIdentity {
            name: "Original".into(),
            pubkey: decented_net::PublicKey::from_slice(&root.host).unwrap().to_hex(),
            npub: String::new(),
            attestation: None,
            inbox_relays: vec![],
        };
        assert_eq!(client.host_key(), None);
        assert!(matches!(client.migration_bind_endpoint(&endpoint), Err(Error::Unauthorized)));
        // A Bluetooth link whose welcome key is the root's host, not yet bound.
        client.host = Some(original.clone());
        client.expect_host_binding();
        assert_eq!(client.host_key(), None);
        assert!(matches!(client.migration_bind_endpoint(&endpoint), Err(Error::Unauthorized)));
        assert!(client.migration_root.is_none());
        // Bound with the host proven, then the key is gone: no handoff.
        client.expect_host_binding = false;
        client.migration_bind_endpoint(&endpoint).unwrap();
        client.host = None;
        client.host_key_override = None;
        let promotion = seq.promote(&key).unwrap();
        assert!(matches!(client.migration_authority_handoff(&root, &promotion), Err(Error::Unauthorized)));
        assert!(client.migration_security_fence.is_none());
        assert_eq!(client.host_key(), None);
    }

    /// "I dialled this nearby" belongs to the one link it was said about: off by
    /// default, and gone from a rejoin, a checkpoint copy and a takeover's host.
    #[test]
    fn having_dialled_nearby_is_never_carried_to_another_link() {
        let me = [7; 32];
        let guest_info = presence::info_hash("Player", &[]);
        let mut client = ClientSession::new(crate::migration::null_client(), "Player", 0);
        client.presence_pubkey = Some(me);
        client.set_own_inbox_relays(Some("att"), &["wss://relay.example/v1".to_string()]);
        let seat = SeatPersona { pubkey: me, attestation: None, inbox_relays: vec![] };
        client.personas.insert(1, seat.clone());
        assert!(!client.is_own_info(1, me, &guest_info), "off unless the app says so");
        client.dialled_nearby();
        assert!(client.is_own_info(1, me, &guest_info));
        let mut again = client.rejoin(crate::migration::null_client());
        again.personas.insert(1, seat);
        assert!(!again.is_own_info(1, me, &guest_info));
        let copy: ClientSession = crate::migration::decode_component(&crate::migration::encode_component(&client).unwrap()).unwrap();
        assert!(!copy.is_own_info(1, me, &guest_info));
    }

    /// The flag off, a `HostKey` changes nothing; on, the host key is unknown
    /// until one verifies against the welcome key, then it is the runtime key.
    #[test]
    fn a_host_key_binding_is_taken_only_when_expected_and_only_once() {
        let door = decented_net::Keys::generate();
        let dk = door.public_key().to_bytes();
        let runtime = decented_net::Keys::generate();
        let (rk, sign) = crate::presence::signer_from_keys(&runtime);
        let sig = sign(&crate::presence::host_key_digest(&dk, &rk));

        let (mut off, _) = seated();
        off.host = Some(door_identity(&door));
        off.on_msg_at(ToClient::HostKey { runtime: rk, sig }, 10, None);
        assert_eq!(off.host_key(), Some(dk), "flag off: the welcome key stays the host key");
        assert_eq!(off.host_identity().unwrap().pubkey, door.public_key().to_hex());
        assert!(!off.host_problem);

        let (mut on, _) = seated();
        on.host = Some(door_identity(&door));
        on.expect_host_binding();
        assert_eq!(on.host_key(), None, "no host key before the binding");
        on.on_msg_at(ToClient::HostKey { runtime: rk, sig }, 10, None);
        assert_eq!(on.host_key(), Some(rk));
        assert_eq!(on.host_identity().unwrap().pubkey, runtime.public_key().to_hex());
        assert_eq!(on.host_identity().unwrap().npub, decented_net::npub_of(&runtime.public_key()));
        // The same binding again is harmless; another key is a host problem.
        on.on_msg_at(ToClient::HostKey { runtime: rk, sig }, 20, None);
        assert!(!on.host_problem);
        let (other, sign_other) = crate::presence::signer_from_keys(&decented_net::Keys::generate());
        let other_sig = sign_other(&crate::presence::host_key_digest(&dk, &other));
        on.on_msg_at(ToClient::HostKey { runtime: other, sig: other_sig }, 30, None);
        assert!(on.host_problem);
        assert_eq!(on.host_key(), Some(rk), "the first binding stands");

        // Signed over the runtime key instead of the door key: binds nothing.
        let (mut forged, _) = seated();
        forged.host = Some(door_identity(&door));
        forged.expect_host_binding();
        let bad = sign(&crate::presence::host_key_digest(&rk, &rk));
        forged.on_msg_at(ToClient::HostKey { runtime: rk, sig: bad }, 10, None);
        assert_eq!(forged.host_key(), None);
        assert!(forged.host_problem);
    }

    #[test]
    fn unsigned_human_handoff_preserves_actual_clocks_and_cannot_relabel_old_host_proofs() {
        let (root, endpoint, mut seq, key) = endpoint_fixture();
        let (mut client, wire) = playing();
        client.presence_pubkey = None;
        client.presence_signer = None;
        client.host = Some(crate::transport::HostIdentity {
            name: "Original".into(),
            pubkey: decented_net::PublicKey::from_slice(&root.host)
                .unwrap()
                .to_hex(),
            npub: String::new(),
            attestation: None,
            inbox_relays: vec![],
        });
        client.presence_now = 100;
        client.nonces = vec![([3; 32], 25)];
        client.sign_times = vec![40];
        client.first_seen[1] = Some(([4; 32], 10));
        let frozen = crate::migration::encode_component(&client.frozen).unwrap();
        client.migration_bind_endpoint(&endpoint).unwrap();
        let promotion = seq.promote(&key).unwrap();
        let mut invalid = promotion.clone();
        invalid.signature[0] ^= 1;
        let before = crate::migration::encode_component(&client).unwrap();
        assert!(client.migration_authority_handoff(&root, &invalid).is_err());
        assert_eq!(crate::migration::encode_component(&client).unwrap(), before);
        client
            .migration_authority_handoff(&root, &promotion)
            .unwrap();
        assert_eq!(client.host_key(), Some(root.standby));
        assert!(client.host.is_none());
        assert_eq!(client.nonces, vec![([3; 32], 25)]);
        assert_eq!(client.sign_times, vec![40]);
        assert_eq!(client.first_seen[1], Some(([4; 32], 10)));
        assert_eq!(client.presence_now, 100);
        assert_eq!(
            crate::migration::encode_component(&client.frozen).unwrap(),
            frozen
        );
        let after = crate::migration::encode_component(&client).unwrap();
        client
            .migration_authority_handoff(&root, &promotion)
            .unwrap();
        assert_eq!(crate::migration::encode_component(&client).unwrap(), after);
        let epoch = proto::encode(&ToClient::Epoch {
            epoch_id: 1,
            members: vec![],
        })
        .unwrap();
        let mut intents = IntentJournal::default();
        client
            .migration_recovery_step(
                &mut intents,
                101,
                0,
                &[ClientNetEvent::Reliable(epoch)],
                None,
            )
            .unwrap();
        assert!(client.epoch.is_none());
        assert!(client.prev_epoch.is_none());
        assert!(!client.host_problem);
        assert_eq!(client.sign_times, vec![40]);
        assert!(wire.lock().unwrap().reliable.is_empty());
    }
    #[test]
    fn bot_security_revalidation_expires_claims_but_preserves_frozen_seat_keys() {
        let (root, _, mut seq, key) = endpoint_fixture();
        let promotion = seq.promote(&key).unwrap();
        for epoch in [false, true] {
            let (mut client, wire) = playing();
            client
                .migration_bind_bot_context(&root.context().unwrap())
                .unwrap();
            let mut seats = [(None, SeatPresenceState::Unverified); crate::host::MAX_PLAYERS];
            seats[1] = (Some([4; 32]), SeatPresenceState::Present);
            client.frozen = Some(Frozen {
                seats,
                since: 50_000,
                over_at: None,
            });
            client.presence_now = 50_000;
            client.first_seen[1] = Some(([4; 32], 49_999));
            client.nonces = vec![([3; 32], 49_999)];
            let game = crate::migration::encode_component(&(
                &client.sim,
                &client.incoming,
                &client.clock,
                client.last_now,
            ))
            .unwrap();
            client
                .migration_revalidate_bot_security(&root, &promotion, 100)
                .unwrap();
            assert_eq!(client.presence_now, 100);
            assert!(client.frozen.is_none());
            assert_eq!(client.migration_frozen_pins.get(&1), Some(&[4; 32]));
            assert_eq!(client.seat_presence(1), SeatPresenceState::Unverified);
            assert!(client.nonces.is_empty());
            assert_eq!(client.sign_times, vec![100; presence::MAX_SIGNS_PER_SEC]);
            assert_eq!(
                crate::migration::encode_component(&(
                    &client.sim,
                    &client.incoming,
                    &client.clock,
                    client.last_now
                ))
                .unwrap(),
                game
            );
            let message = if epoch {
                ToClient::Epoch {
                    epoch_id: 1,
                    members: vec![EpochMember {
                        slot: 1,
                        pubkey: [5; 32],
                        nonce: [6; 32],
                        info: [7; 32],
                    }],
                }
            } else {
                ToClient::Persona {
                    slot: 1,
                    pubkey: Some([5; 32]),
                    part: 0,
                    parts: 0,
                    bytes: vec![],
                    inbox_relays: vec![],
                }
            };
            let bytes = proto::encode(&message).unwrap();
            let mut intents = IntentJournal::default();
            client
                .migration_bot_step_at(
                    &mut intents,
                    0,
                    101,
                    &[ClientNetEvent::Reliable(bytes)],
                    true,
                    |_| Ok(()),
                )
                .unwrap();
            assert!(client.host_problem);
            assert_eq!(intents.tail(), 0);
            assert!(wire.lock().unwrap().reliable.is_empty());
        }
    }
    #[test]
    fn full_journal_rolls_back_whole_field_frame_and_preserves_live_transport_and_signer() {
        let (mut client, wire) = playing();
        let before = crate::migration::encode_component(&client).unwrap();
        let mut full = IntentJournal::default();
        full.append_batch(&vec![vec![]; MAX_JOURNAL_RECORDS])
            .unwrap();
        assert!(matches!(
            client.migration_step(&mut full, 16, &[], None, |c| {
                c.set_ready(true);
                Ok(())
            }),
            Err(Error::Bounds)
        ));
        assert_eq!(crate::migration::encode_component(&client).unwrap(), before);
        assert!(client.presence_signer.is_some());
        assert_eq!(full.tail(), MAX_JOURNAL_RECORDS as u64);
        assert!(wire.lock().unwrap().reliable.is_empty());
        let mut journal = IntentJournal::default();
        let batch = client
            .migration_step(&mut journal, 16, &[], Some(7), |c| {
                c.set_ready(true);
                Ok(())
            })
            .unwrap();
        assert_eq!(batch.reliable.len(), 1);
        assert_eq!(batch.reliable[0].0, 1);
        assert_eq!(
            proto::decode::<ToHost>(&batch.reliable[0].1).unwrap(),
            ToHost::Ready(true)
        );
        assert_eq!(
            journal.pending().next().unwrap(),
            (1, batch.reliable[0].1.as_slice())
        );
        assert!(client.sim.as_ref().unwrap().time() > 0.0);
        assert!(client.presence_signer.is_some());
        assert!(wire.lock().unwrap().reliable.is_empty());
        client.set_ready(false);
        assert_eq!(
            wire.lock().unwrap().reliable.len(),
            1,
            "the live transport was retained"
        );
    }
    #[test]
    fn incoming_ball_effect_and_its_arrival_intent_commit_once_as_one_client_transaction() {
        let (mut client, _) = playing();
        let mut journal = IntentJournal::default();
        let mut delivery = DeliveryJournal::default();
        let t = Tunables::default();
        let ball = twang_core::hole_id(1);
        let entry = BallEntry::from_hole(
            ball,
            1,
            Vec2::new(0.4, 1.5),
            Vec2::new(0.3, 1.2),
            false,
            Some(1),
            &t,
        );
        let bytes = proto::encode(&ToClient::BallEnter {
            entry,
            from: Some(1),
            arrive_at: 0,
            lane: None,
        })
        .unwrap();
        let mut applied = 0;
        for _ in 0..2 {
            delivery
                .apply(1, &bytes, |bytes| {
                    applied += 1;
                    let batch = client.migration_step(
                        &mut journal,
                        0,
                        &[ClientNetEvent::Reliable(bytes.to_vec())],
                        None,
                        |_| Ok(()),
                    )?;
                    assert!(batch
                        .events
                        .iter()
                        .any(|e| matches!(e,SessionEvent::BallArrived{ball:b} if *b==ball)));
                    Ok(())
                })
                .unwrap();
        }
        assert_eq!(applied, 1);
        assert_eq!(delivery.applied(), 1);
        let arrivals=journal.pending().filter(|(_,bytes)|matches!(proto::decode::<ToHost>(bytes),Ok(ToHost::BallArrived{ball:b,..}) if b==ball)).count();
        assert_eq!(arrivals, 1);
    }
    #[test]
    fn bot_security_time_ages_without_moving_its_game_frame_or_resumed_physics_clock() {
        let (mut client, _) = playing();
        let mut intents = IntentJournal::default();
        client.last_now = Some(14_900);
        client.presence_now = 14_900;
        let field = crate::migration::encode_component(client.sim.as_ref().unwrap()).unwrap();
        client
            .migration_bot_step_at(&mut intents, 14_900, 15_300, &[], true, |_| Ok(()))
            .unwrap();
        assert_eq!(client.presence_now, 15_300);
        assert_eq!(client.last_now, Some(14_900));
        assert_eq!(
            crate::migration::encode_component(client.sim.as_ref().unwrap()).unwrap(),
            field
        );
        assert!(client
            .migration_bot_step_at(&mut intents, 14_900, 15_299, &[], true, |_| panic!(
                "backwards security callback"
            ))
            .is_err());
        client
            .migration_bot_step_at(&mut intents, 14_916, 15_316, &[], false, |_| Ok(()))
            .unwrap();
        assert_eq!(client.last_now, Some(14_916));
        assert_eq!(client.presence_now, 15_316);
        assert!(client.sim.as_ref().unwrap().time() > 0.0);
        assert!(client.sim.as_ref().unwrap().time() < 0.017);
        let saved = crate::migration::encode_component(&client).unwrap();
        assert!(client
            .migration_bot_step_at(&mut intents, 14_916, u64::MAX, &[], true, |_| panic!(
                "overflow security callback"
            ))
            .is_err());
        assert_eq!(crate::migration::encode_component(&client).unwrap(), saved);
    }
    #[test]
    fn migration_recovery_holds_field_time_but_security_uses_real_local_time() {
        let (mut client, wire) = playing();
        let mut intents = IntentJournal::default();
        client.nonces = vec![([3; 32], 0)];
        let field = crate::migration::encode_component(client.sim.as_ref().unwrap()).unwrap();
        let batch = client
            .migration_recovery_step(&mut intents, 60_000, 0, &[], None)
            .unwrap();
        assert_eq!(client.presence_now, 60_000);
        assert_eq!(client.nonces, vec![([3; 32], 0)]);
        assert_eq!(
            crate::migration::encode_component(client.sim.as_ref().unwrap()).unwrap(),
            field
        );
        assert!(batch.reliable.is_empty());
        assert!(batch.lossy.is_empty());
        assert!(wire.lock().unwrap().reliable.is_empty());
        let tunables = Tunables::default();
        let ball = twang_core::hole_id(1);
        let entry = BallEntry::from_hole(
            ball,
            1,
            Vec2::new(0.4, 1.5),
            Vec2::new(0.3, 1.2),
            false,
            Some(1),
            &tunables,
        );
        let bytes = proto::encode(&ToClient::BallEnter {
            entry,
            from: Some(1),
            arrive_at: 0,
            lane: None,
        })
        .unwrap();
        let batch = client
            .migration_recovery_step(
                &mut intents,
                60_001,
                0,
                &[ClientNetEvent::Reliable(bytes)],
                None,
            )
            .unwrap();
        assert!(batch
            .events
            .iter()
            .any(|e| matches!(e,SessionEvent::BallArrived{ball:b} if *b==ball)));
        assert_eq!(client.sim.as_ref().unwrap().time(), 0.0);
        assert_eq!(client.presence_now, 60_001);
        assert_eq!(intents.pending().filter(|(_,b)|matches!(proto::decode::<ToHost>(b),Ok(ToHost::BallArrived{ball:b,..}) if b==ball)).count(),1);
    }
    #[test]
    fn quiet_wait_presence_expires_without_frames_signatures_or_journal_changes() {
        // This may run after the final Ready has sealed both journals.
        for post_match in [false, true] {
            let (mut client, wire) = playing();
            let key = [4; 32];
            client.personas.insert(
                1,
                SeatPersona {
                    pubkey: key,
                    attestation: None,
                    inbox_relays: vec![],
                },
            );
            let mut seats = [(None, SeatPresenceState::Unverified); crate::host::MAX_PLAYERS];
            seats[1] = (Some(key), SeatPresenceState::Present);
            client.frozen = Some(Frozen {
                seats,
                since: 0,
                over_at: post_match.then_some(100),
            });
            let deadline = if post_match {
                100 + presence::POST_MATCH_FREEZE_MS
            } else {
                presence::FREEZE_MAX_MS
            };
            let signing_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let calls = signing_calls.clone();
            client.presence_signer = Some(std::sync::Arc::new(std::sync::Mutex::new(Box::new(
                move |_| {
                    calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    [0; 64]
                },
            ))));
            let mut intents = IntentJournal::default();
            intents.append_batch(&[vec![9]]).unwrap();
            let mut delivery = DeliveryJournal::default();
            delivery.apply(1, &[8], |_| Ok(())).unwrap();
            let journal_tail = intents.tail();
            let applied = delivery.applied();
            let originals = intents
                .pending()
                .map(|(n, b)| (n, b.to_vec()))
                .collect::<Vec<_>>();
            client.migration_refresh_presence(deadline - 1).unwrap();
            assert!(client.verified_persona(1).is_some());
            let saved = crate::migration::encode_component(&client).unwrap();
            client.migration_refresh_presence(deadline).unwrap();
            assert_eq!(client.seat_presence(1), SeatPresenceState::Unverified);
            assert!(client.verified_persona(1).is_none());
            assert_eq!(client.last_now, Some(0));
            assert_eq!(signing_calls.load(std::sync::atomic::Ordering::Relaxed), 0);
            assert!(wire.lock().unwrap().reliable.is_empty());
            assert!(wire.lock().unwrap().lossy.is_empty());
            assert_eq!(intents.tail(), journal_tail);
            assert_eq!(delivery.applied(), applied);
            assert_eq!(
                intents
                    .pending()
                    .map(|(n, b)| (n, b.to_vec()))
                    .collect::<Vec<_>>(),
                originals
            );
            // The cached read clock is the sole changed field.
            let mut expected: ClientSession = crate::migration::decode_component(&saved).unwrap();
            expected.presence_now = deadline;
            assert_eq!(
                crate::migration::encode_component(&client).unwrap(),
                crate::migration::encode_component(&expected).unwrap()
            );
            let expired = crate::migration::encode_component(&client).unwrap();
            assert!(client.migration_refresh_presence(deadline - 1).is_err());
            assert_eq!(
                crate::migration::encode_component(&client).unwrap(),
                expired
            );
        }
    }
    #[test]
    fn client_operation_uses_captured_security_time_before_its_frame() {
        let (mut client, wire) = playing();
        let mut intents = IntentJournal::default();
        client
            .migration_step(&mut intents, 16, &[], None, |staged| {
                assert_eq!(staged.presence_now, 16);
                assert_eq!(staged.last_now, Some(0));
                Ok(())
            })
            .unwrap();
        let saved = crate::migration::encode_component(&client).unwrap();
        assert!(client
            .migration_step(&mut intents, 15, &[], None, |_| panic!(
                "stale time ran callback"
            ))
            .is_err());
        assert_eq!(crate::migration::encode_component(&client).unwrap(), saved);
        client.migration_bot = true;
        assert!(
            client.migration_refresh_presence(100).is_err(),
            "human refresh cannot guess a restored bot's clock mapping"
        );
        let saved = crate::migration::encode_component(&client).unwrap();
        assert!(client
            .migration_step(&mut intents, u64::MAX, &[], None, |_| panic!(
                "overflow ran callback"
            ))
            .is_err());
        assert_eq!(crate::migration::encode_component(&client).unwrap(), saved);
        assert!(wire.lock().unwrap().reliable.is_empty());
    }
    #[test]
    fn recovery_ball_announcements_and_clock_samples_never_use_pause_wall_time() {
        let (mut client, _) = playing();
        let mut intents = IntentJournal::default();
        let tunables = Tunables::default();
        let ball = twang_core::hole_id(1);
        let entry = BallEntry::from_hole(
            ball,
            1,
            Vec2::new(0.4, 1.5),
            Vec2::new(0.3, 1.2),
            false,
            Some(1),
            &tunables,
        );
        let arrival = proto::encode(&ToClient::BallEnter {
            entry,
            from: Some(1),
            arrive_at: 200,
            lane: None,
        })
        .unwrap();
        let pings = client.clock.tick(1000);
        let (id, client_t) = pings
            .into_iter()
            .find_map(|m| {
                if let ToHost::Ping { id, client_t } = m {
                    Some((id, client_t))
                } else {
                    None
                }
            })
            .unwrap();
        let clock = crate::migration::encode_component(&client.clock).unwrap();
        let pong = proto::encode(&ToClient::Pong {
            id,
            client_t,
            host_t: 60_000,
        })
        .unwrap();
        let mut snapshot = client.sim.as_ref().unwrap().snapshot();
        snapshot.owner = 1;
        snapshot.time_ms = 10_000;
        let thumbnail = proto::encode(&ToClient::Snapshot(snapshot)).unwrap();
        client
            .migration_recovery_step(
                &mut intents,
                60_000,
                0,
                &[
                    ClientNetEvent::Reliable(arrival),
                    ClientNetEvent::Reliable(pong),
                    ClientNetEvent::Lossy(thumbnail.clone()),
                    ClientNetEvent::Reliable(thumbnail),
                ],
                None,
            )
            .unwrap();
        assert_eq!(client.incoming.len(), 1);
        assert_eq!(client.incoming[0].announced_at, 0);
        assert_eq!(client.incoming[0].arrive_at, 200);
        assert_eq!(client.sim.as_ref().unwrap().time(), 0.0);
        assert!(client.snapshots.is_empty());
        assert_eq!(
            crate::migration::encode_component(&client.clock).unwrap(),
            clock
        );
        assert_eq!(client.presence_now, 60_000);
    }
    #[test]
    fn client_callback_fault_or_capture_overflow_keeps_state_and_journal_unchanged() {
        let (mut client, wire) = playing();
        let before = crate::migration::encode_component(&client).unwrap();
        let mut journal = IntentJournal::default();
        assert!(client
            .migration_step(&mut journal, 16, &[], None, |c| {
                c.set_ready(true);
                Err(Error::Invalid("test action fault"))
            })
            .is_err());
        assert_eq!(crate::migration::encode_component(&client).unwrap(), before);
        assert!(client.presence_signer.is_some());
        assert!(client
            .migration_step(&mut journal, 16, &[], None, |c| {
                c.leave();
                panic!("test action panic")
            })
            .is_err());
        assert_eq!(crate::migration::encode_component(&client).unwrap(), before);
        assert!(client.presence_signer.is_some());
        assert!(!wire.lock().unwrap().closed);
        assert!(client
            .migration_step(&mut journal, 16, &[], None, |c| {
                for _ in 0..=MAX_JOURNAL_RECORDS {
                    c.set_ready(true);
                }
                Ok(())
            })
            .is_err());
        assert_eq!(crate::migration::encode_component(&client).unwrap(), before);
        assert_eq!(journal.tail(), 0);
        assert!(wire.lock().unwrap().reliable.is_empty());
    }
    #[test]
    fn replacing_or_removing_staged_runtime_signer_cannot_change_original_on_error_or_panic() {
        for panic in [false, true] {
            for remove in [false, true] {
                let (mut client, _) = playing();
                let before = crate::migration::encode_component(&client).unwrap();
                let original = client.presence_signer.as_ref().unwrap().clone();
                let original_key = client.presence_pubkey.unwrap();
                let mut journal = IntentJournal::default();
                assert!(client
                    .migration_step(&mut journal, 16, &[], None, |staged| {
                        let key = decented_net::Keys::generate();
                        let (pk, signer) = crate::presence::signer_from_keys(&key);
                        if remove {
                            staged.set_host_seat(pk);
                        } else {
                            staged.set_presence_signer(pk, signer);
                        }
                        if panic {
                            panic!("runtime replacement test panic");
                        }
                        Err(Error::Invalid("runtime replacement test fault"))
                    })
                    .is_err());
                assert_eq!(crate::migration::encode_component(&client).unwrap(), before);
                assert!(std::sync::Arc::ptr_eq(
                    &original,
                    client.presence_signer.as_ref().unwrap()
                ));
                let digest = [7; 32];
                let signature = (client.presence_signer.as_ref().unwrap().lock().unwrap())(&digest);
                assert!(crate::presence::verify(&original_key, &digest, &signature));
                assert_eq!(journal.tail(), 0);
            }
        }
    }
    #[test]
    fn signing_service_can_retry_after_a_contained_callback_panic() {
        let (mut client, _) = playing();
        let before = crate::migration::encode_component(&client).unwrap();
        let key = decented_net::Keys::generate();
        let (public, signer) = crate::presence::signer_from_keys(&key);
        let first = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let once = first.clone();
        client.set_presence_signer(
            public,
            Box::new(move |digest| {
                if once.swap(false, std::sync::atomic::Ordering::Relaxed) {
                    panic!("one signing fault");
                }
                signer(digest)
            }),
        );
        let before_signed = crate::migration::encode_component(&client).unwrap();
        let mut journal = IntentJournal::default();
        let action = |c: &mut ClientSession| {
            let digest = [9; 32];
            let signature = sign_presence(c.presence_signer.as_ref().unwrap(), &digest);
            assert!(crate::presence::verify(&public, &digest, &signature));
            Ok(())
        };
        assert!(client
            .migration_step(&mut journal, 16, &[], None, action)
            .is_err());
        assert_eq!(
            crate::migration::encode_component(&client).unwrap(),
            before_signed
        );
        assert_eq!(journal.tail(), 0);
        client
            .migration_step(&mut journal, 16, &[], None, action)
            .unwrap();
        assert!(!first.load(std::sync::atomic::Ordering::Relaxed));
        assert_ne!(crate::migration::encode_component(&client).unwrap(), before);
    }
}