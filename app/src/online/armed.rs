//! Host migration in the app: the armed room's roles, owned by the
//! [`OnlineMatch`] that the lobby, game and results screens hand on to one
//! another (see `docs/host-migration.md`, "App wiring").
//!
//! One [`MigrationRole`] at a time holds every migration object of this
//! device: the arming coordinator, the switch, the armed runtime
//! (`LivePrimary`, the player routes and the phone host's own `HostSelfRoute`
//! on the host; the `ClientPlayerRoute` on a client; `LiveStandby` beside the
//! standby device's own seat), the takeover and the successor. The app keeps
//! owning the player's `ClientSession` (every route borrows it per call)
//! until a takeover hands it to the promoted device's `OwnSeat`.
//!
//! Only the role mutates the client and the authority. Screens read
//! [`OnlineMatch::me`], [`OnlineMatch::authority`] and
//! [`OnlineMatch::migration_state`]; they change things only through
//! [`OnlineMatch::client_command`] (journaled in the role's next client
//! frame), the host controls (staged in the next armed batch) and the three
//! arming actions. So no screen can bypass the commit barrier, the journals
//! or the frozen lobby.
//!
//! [`OnlineMatch::advance`] drives the role every frame on whichever of the
//! lobby, game or results screens holds the match; a standby whose player
//! left keeps running in the install's [`BackgroundSlot`]. Per role:
//! - host arming and switch: the native update (a no-op while frozen), the
//!   bots only while the lobby is not frozen, the host's own player at the
//!   held time, then the coordinator on the room's own listener;
//! - host armed: the own seat's client frame, `probe` (every frame, in every
//!   phase), `poll` (publish on `Committed`, certify on `Membership`), the
//!   pinned listener (a late re-dial attaches with `attach_route`), the
//!   routes, the own seat's outputs, then one batch;
//! - standby device: `LiveStandby` (everything queued on the pair link is
//!   read and installed first, each install feeding its own seat; then the
//!   latch, then promotion once its watch expired or the original left),
//!   then its own seat; after promotion the takeover (`SurvivorLinks`,
//!   `OwnSeat`, barrier, `Resume`), then the successor;
//! - client: `ClientArming`, then `ClientSwitch`, then its route (outputs,
//!   then the frame, then `watch_standby` → `recover` → resume).

use super::{Clock, OnlineMatch, Role};
use crate::online::persona::admission_check;
use decented_net::migration::{
    Descriptor, Error, PlayerQueue, Receipt, Recovery, RecoveryBarrier, RecoveryPhase, SessionImage,
};
use decented_net::{Identity, Keys, NetConfig};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use twang_core::{Slot, Vec2};
use twang_session::migration::{
    self, ArmingState, BatchTime, ClientArming, ClientPlayerRoute, ClientSwitch, HostArming,
    HostPlayerRoute, HostSelfRoute, HostSwitch, LivePrimary, LiveStandby, LiveSuccessor,
    OriginalLink, OwnSeat, PromoteRefused, PromotedStandby, RecoveringPlayer, RunnerClock,
    RuntimeEvent, Services, SurvivorLinks, SwitchState,
};
use twang_session::net::{QuicClient, QuicHost};
use twang_session::presence::signer_from_keys;
use twang_session::transport::{ClientNetEvent, ClientTransport, HostNetEvent, HostTransport};
use twang_session::{
    BotPlayer, ClientPhase, ClientSession, HostAuthority, PersonaCheck, SessionEvent, Style,
};

/// How long after a takeover's `Resume` the state reads
/// [`MigrationState::Resumed`] before it settles on
/// [`MigrationState::UnprotectedAfterTakeover`] (presentation only; 7b may
/// change it).
pub const RESUMED_NOTICE_MS: u64 = 5000;

/// What the screens show about host migration on this device.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum MigrationState {
    /// Nothing armed and nothing in progress.
    #[default]
    Idle,
    /// Host: the chosen backup was asked; waiting for its person.
    Asking,
    /// This device was asked to be the backup: answer with
    /// [`OnlineMatch::answer_consent`].
    ConsentRequested,
    /// Consent given: the lobby is held while the room arms and switches.
    Arming,
    /// The room plays protected. Host: `unprotected` names the players the
    /// switch left out (and why); a client's list is empty.
    Armed { unprotected: Vec<String> },
    /// This device (or the room) plays on without protection.
    Unprotected { reason: String },
    /// Arming never began or stopped before activation.
    Refused { reason: String },
    /// The armed room stopped committing (host), or this device waits for
    /// committed progress (client).
    Paused { reason: String },
    /// The original is gone: this device is resuming on the backup.
    Recovering,
    /// Just resumed after a takeover (for [`RESUMED_NOTICE_MS`]).
    Resumed,
    /// Playing on after a takeover: no backup, no second takeover.
    UnprotectedAfterTakeover,
}

/// Shown when the backup is lost and the armed room pauses: the original's
/// soft pause (`LivePrimary::paused` is `migration::BACKUP_LOST`: its standby
/// watch reads `Paused`; it clears by itself), or a latched `Unauthorized`/
/// `Closed` (the pair link's keys or connection are gone).
pub const BACKUP_LOST: &str = "Backup lost — the room is paused";
/// Shown while the armed room's commits are late (the backup's receipts are
/// slow, or this phone stalled): the original's soft pause
/// `LivePrimary::behind`. Session time holds at 250 ms past the last commit
/// meanwhile, and the room plays on by itself once the commits catch up. A
/// short wait, so it reads calmly; a lost backup reads [`BACKUP_LOST`].
pub const BEHIND: &str = "Waiting for the backup…";
/// [`BEHIND`] when it begins before [`START_WAIT_MS`] of the match has
/// committed: the wait on the match's first batches, as both phones switch
/// to the field.
pub const STARTING: &str = "Getting the backup ready…";
/// How much committed play a behind pause may start within to read as
/// [`STARTING`]. Game time holds at 250 ms past the last commit, so a pause
/// that starts before this much play committed waits on the first batches.
pub const START_WAIT_MS: u64 = 300;
/// Shown on an original whose standby took over while it still ran.
pub const SUPERSEDED: &str = "The backup took over the room — this phone no longer hosts it";
/// The documented end of a session whose successor stopped (a second host
/// failure is never taken over).
pub const SECOND_FAILURE: &str = "The new host stopped responding, so the game has ended.";
/// The host after a takeover (the promoted phone's player) left the room on
/// purpose: the same ending as a native host's leave
/// (`SessionEvent::HostLeft`), not a failure.
pub const HOST_LEFT: &str = "The host left the game.";
/// The ordinary loss path: the link to the host is gone and nothing can take
/// the room over for this device.
pub const LOST_HOST: &str = "Lost the connection to the host.";
/// A background standby (its player had left) stopped: nothing is left to run.
pub const BACKGROUND_STOPPED: &str = "The background backup stopped.";
/// A client waits for committed progress (frozen, or its link to the original
/// gone while the standby may still take over).
pub const WAITING_FOR_HOST: &str = "Waiting for the host";
/// The same after a takeover.
pub const WAITING_FOR_NEW_HOST: &str = "Waiting for the new host";

#[cfg(test)]
thread_local! {
    /// Test only: real time spent between a standby frame's clock sample and
    /// its `promote()` (a slow intake or restore, as on a phone).
    pub(super) static PROMOTE_DELAY_MS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Test only: each survivor's takeover clock correction at its cut, in
    /// order: (which survivor, correction in ms, whether it was accepted).
    pub(super) static CUTS: std::cell::RefCell<Vec<(&'static str, i64, bool)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// A survivor's takeover clock correction at its cut (refused over 250 ms
/// in either sign).
fn note_cut(who: &'static str, delta: i64, accepted: bool) {
    log::info!("online: takeover cut ({who}): clock correction {delta} ms, accepted {accepted}");
    #[cfg(test)]
    CUTS.with(|c| c.borrow_mut().push((who, delta, accepted)));
}

/// A paused armed room's reason, in words.
pub fn paused_reason(error: &Error) -> String {
    match error {
        Error::Unauthorized | Error::Closed => BACKUP_LOST.into(),
        Error::Invalid(why) if *why == migration::BACKUP_LOST => BACKUP_LOST.into(),
        Error::Invalid(why) if why.contains("skew") => {
            "The game fell too far behind — the room is paused".into()
        }
        other => format!("The room is paused ({other:?})"),
    }
}

/// Why this device's armed session ended, in words.
pub fn ended_reason(error: &Error) -> String {
    match error {
        Error::Invalid(why) if why.contains("successor stopped") => SECOND_FAILURE.into(),
        Error::Invalid(why) if why.contains("deadline") => {
            "The takeover did not finish in time, so the game has ended.".into()
        }
        Error::Invalid(why) if why.contains("correction") => {
            "This phone's clock was too far out to resume, so the game has ended.".into()
        }
        Error::Closed => LOST_HOST.into(),
        other => format!("The game has ended ({other:?})."),
    }
}

/// The arming coordinator's state as the screens show it. Refusals keep the
/// coordinators' own words (an online-code room, a Bluetooth player, ...).
pub fn arming_state(state: &ArmingState, consent_requested: bool) -> MigrationState {
    match state {
        ArmingState::Idle => MigrationState::Idle,
        ArmingState::Asking if consent_requested => MigrationState::ConsentRequested,
        ArmingState::Asking => MigrationState::Asking,
        ArmingState::AwaitingConsent
        | ArmingState::Activating
        | ArmingState::Armed
        | ArmingState::Switching => MigrationState::Arming,
        ArmingState::Unprotected { reason } => MigrationState::Unprotected {
            reason: reason.clone(),
        },
        ArmingState::Refused { reason } => MigrationState::Refused {
            reason: reason.clone(),
        },
    }
}

/// A link lost under the successor ends the session: the one takeover was
/// used, so this is the documented second failure.
fn successor_lost(error: &Error) -> String {
    match error {
        Error::Closed => SECOND_FAILURE.into(),
        other => ended_reason(other),
    }
}

/// The phone host's own seat in the armed room's unprotected list, when the
/// armed room refused it (`HostSwitch::attach_own`): the host plays on
/// nowhere, so it must say so instead of reading plainly armed.
fn own_seat_unprotected(name: &str, error: &Error) -> String {
    format!("{name}: this phone's own seat could not join the protected room ({error})")
}

fn dead_link_reason(error: &Error) -> String {
    match error {
        Error::Closed => LOST_HOST.into(),
        other => ended_reason(other),
    }
}

/// What host migration needs from the install to arm a room it hosts or
/// joins (`Online::arming_setup`).
pub struct ArmingSetup {
    pub cfg: NetConfig,
    pub identity: Identity,
    pub background: BackgroundSlot,
}

/// Where a match goes when its screen lets go of it while its standby must
/// run on (the standby device's player left an armed room): `Online::tick`
/// pumps it until the room ends, then drops it.
#[derive(Clone, Default)]
pub struct BackgroundSlot(Rc<RefCell<Vec<OnlineMatch>>>);

impl BackgroundSlot {
    pub(super) fn keep(&self, m: OnlineMatch) {
        match self.0.try_borrow_mut() {
            Ok(mut kept) => kept.push(m),
            Err(_) => {
                log::warn!("online: the background slot is busy; the background backup stops")
            }
        }
    }

    /// A background standby still runs.
    pub fn has_any(&self) -> bool {
        self.0
            .try_borrow()
            .map(|kept| !kept.is_empty())
            .unwrap_or(true)
    }

    /// Drive every background standby one frame; drop the ones whose room
    /// ended (outside the borrow: a drop may close links).
    pub fn pump(&self) {
        let done = {
            let Ok(mut kept) = self.0.try_borrow_mut() else {
                return;
            };
            for m in kept.iter_mut() {
                m.pump_background();
            }
            let (keep, done): (Vec<OnlineMatch>, Vec<OnlineMatch>) = std::mem::take(&mut *kept)
                .into_iter()
                .partition(|m| m.in_background());
            *kept = keep;
            done
        };
        if !done.is_empty() {
            log::info!("online: {} background backup(s) ended", done.len());
        }
        drop(done);
    }
}

/// A joiner's QUIC link shared by its `ClientSession` and its arming
/// coordinator, which reads and writes the same connection.
struct SharedClient(Arc<Mutex<QuicClient>>);

impl SharedClient {
    fn with<R>(&self, f: impl FnOnce(&mut QuicClient) -> R) -> Option<R> {
        self.0.lock().ok().map(|mut q| f(&mut q))
    }
}

impl ClientTransport for SharedClient {
    fn poll(&mut self) -> Option<ClientNetEvent> {
        self.with(|q| q.poll()).flatten()
    }
    fn send_reliable(&mut self, bytes: Vec<u8>) {
        self.with(|q| q.send_reliable(bytes));
    }
    fn send_lossy(&mut self, bytes: Vec<u8>) {
        self.with(|q| q.send_lossy(bytes));
    }
    fn rtt_ms(&self) -> Option<u32> {
        self.with(|q| q.rtt_ms()).flatten()
    }
    fn close(&mut self) {
        self.with(|q| q.close());
    }
}

/// A transport that carries nothing: the stand-in client once a takeover
/// handed the real one to the promoted device's own seat.
struct NullLink;
impl ClientTransport for NullLink {
    fn poll(&mut self) -> Option<ClientNetEvent> {
        None
    }
    fn send_reliable(&mut self, _: Vec<u8>) {}
    fn send_lossy(&mut self, _: Vec<u8>) {}
    fn rtt_ms(&self) -> Option<u32> {
        None
    }
    fn close(&mut self) {}
}

fn placeholder_client() -> ClientSession {
    ClientSession::new(Box::new(NullLink), "", Style::palette(0))
}

/// The network, identity and admission this device arms with, the room code
/// it joined (a host reads its own), and a joiner's shared ordinary link.
struct MigrationNet {
    cfg: NetConfig,
    identity: Identity,
    admission: PersonaCheck,
    code: Option<String>,
    client: Option<Arc<Mutex<QuicClient>>>,
}

/// A host control in an armed room, run inside the next staged batch
/// (operations may run twice on fresh private authorities, so they carry
/// data only).
#[derive(Clone, Copy, Debug)]
pub(super) enum HostOp {
    Start,
    ToLobby,
    Kick(Slot),
    EndEarly,
}

fn apply_ops(ops: &[HostOp], h: &mut HostAuthority, now: u64) {
    for op in ops {
        match op {
            HostOp::Start => {
                let _ = h.start(now);
            }
            HostOp::ToLobby => {
                h.to_lobby();
            }
            HostOp::Kick(slot) => {
                h.kick(*slot);
            }
            HostOp::EndEarly => {
                h.end_early(now);
            }
        }
    }
}

pub(super) type Command = Box<dyn FnOnce(&mut ClientSession)>;

/// Screen commands that stay coalesced while they wait for an armed client
/// frame: only the newest of each key waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandKey {
    Grip,
    Handicap,
    Ready,
    GhostTarget,
}

/// How a screen command waits when the client lives behind the armed role
/// ([`OnlineMatch::client_command_as`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandKind {
    /// Runs once, in order (a join's setup, `confirm_host`).
    Once,
    /// Idempotent state the screens set again and again (the grip every
    /// frame, the handicap): a newer one replaces the one waiting.
    Latest(CommandKey),
    /// A tap at the current session time (a bumper, a ready toggle). It is
    /// dropped once its frame has passed ([`STALE_TAP_MS`]) while the route
    /// was frozen or latched; with a key, a newer tap replaces it.
    Tap(Option<CommandKey>),
}

/// A tap that waited longer than this (session time) is stale: the route was
/// frozen or latched meanwhile, and the person saw nothing happen. Live play
/// runs a deferred command one frame later; 250 ms is the armed room's own
/// game/security skew budget, past which it pauses anyway.
pub const STALE_TAP_MS: u64 = 250;
/// The most screen commands that wait for an armed client frame. Coalescing
/// and stale taps keep the queue far below it; past it the oldest go.
pub const MAX_DEFERRED_COMMANDS: usize = 32;

/// A screen command waiting for the role's next client frame.
pub(super) struct Deferred {
    key: Option<CommandKey>,
    /// Session time of a tap.
    at: Option<u64>,
    run: Command,
}

impl Deferred {
    fn stale(&self, now: u64) -> bool {
        self.at
            .is_some_and(|at| now.saturating_sub(at) > STALE_TAP_MS)
    }
}

/// Drop stale taps and every command a newer one of the same key replaces,
/// then bound the queue (oldest first). Order is kept.
fn tidy(queue: &mut Vec<Deferred>, now: u64) {
    queue.retain(|d| !d.stale(now));
    let mut seen: Vec<CommandKey> = Vec::new();
    let mut keep = vec![true; queue.len()];
    for (i, d) in queue.iter().enumerate().rev() {
        if let Some(k) = d.key {
            if seen.contains(&k) {
                keep[i] = false;
            } else {
                seen.push(k);
            }
        }
    }
    let mut keep = keep.into_iter();
    queue.retain(|_| keep.next().unwrap_or(true));
    if queue.len() > MAX_DEFERRED_COMMANDS {
        let over = queue.len() - MAX_DEFERRED_COMMANDS;
        log::warn!("online: {over} waiting screen commands dropped (queue full)");
        queue.drain(..over);
    }
}

/// The frame's client work inside the role's journaled client step: the
/// autopilot or the thumbs, then the screens' queued commands (stale taps
/// dropped first).
fn frame_op(
    c: &mut ClientSession,
    commands: &mut Vec<Deferred>,
    touches: &[Vec2],
    autopilot: &mut Option<BotPlayer>,
    now: u64,
) {
    match autopilot {
        Some(bot) => bot.drive(c, now),
        None => c.set_touches(touches),
    }
    tidy(commands, now);
    for command in commands.drain(..) {
        (command.run)(c);
    }
}

/// Commands a frame did not run (its step froze or failed) go first next
/// time, still coalesced and bounded with the ones queued since.
fn requeue(pending: &mut Vec<Deferred>, mut left: Vec<Deferred>, now: u64) {
    if !left.is_empty() {
        left.append(pending);
        *pending = left;
        tidy(pending, now);
    }
}

/// The standby runtime and the descriptor it consented to.
struct Standby {
    live: LiveStandby,
    descriptor: Descriptor,
}

pub(super) struct ClientSide {
    arming: ClientArming,
    standby: Option<Standby>,
}

pub(super) struct SwitchSide {
    switch: ClientSwitch,
    standby: Option<Standby>,
}

pub(super) struct RemoteSide {
    route: ClientPlayerRoute,
    /// The standby device: its runtime beside its own seat.
    standby: Option<Standby>,
    /// The link to the original closed (session time); only the standby
    /// link, or the standby runtime, can carry on.
    link_lost_at: Option<u64>,
    /// Why this device is unprotected while it plays armed.
    unprotected: Option<String>,
    /// The standby device's player left: its route's link is closed, so its
    /// seat parks and departs like any human's, while the standby runtime
    /// keeps running in the background until the room ends. The route stays
    /// to build the `OwnSeat` if that seat is still a member at C.
    seat_left: bool,
    /// Session time of the last client step that ran (not frozen): the own
    /// seat's clock-correction point at a takeover.
    last_step: u64,
    /// The host time that step ran at, as it recorded it (`None` while the
    /// clock is unsynced): the own seat's cut. A frame received since can
    /// still move the clock (a sync round completing, the lead bound), so
    /// `last_step` read through the clock at the barrier is not it.
    last_host: Option<u64>,
    /// The room committed fresh progress after this seat's link to the
    /// original was lost, so its seat stopped stepping while the room played
    /// on: `last_step` is then no correction point at a takeover.
    played_on: bool,
}

impl RemoteSide {
    fn new(
        route: ClientPlayerRoute,
        standby: Option<Standby>,
        unprotected: Option<String>,
        now: u64,
    ) -> Box<RemoteSide> {
        Box::new(RemoteSide {
            route,
            standby,
            link_lost_at: None,
            unprotected,
            seat_left: false,
            last_step: now,
            last_host: None,
            played_on: false,
        })
    }
}

pub(super) struct HostRoom {
    live: LivePrimary,
    routes: Vec<HostPlayerRoute>,
    /// The playing phone host's own seat, in process.
    own: Option<HostSelfRoute>,
    ops: Vec<HostOp>,
    /// The armed initial (frozen) game time.
    base: u64,
    unprotected: Vec<String>,
    /// A latched pause (the runtime's fault, or superseded by a takeover).
    paused: Option<String>,
    link: super::HostLink,
    /// The soft behind pause in progress: the runner time it began, and
    /// whether it began at the start of play ([`STARTING`]).
    behind: Option<(u64, bool)>,
}

#[allow(
    clippy::large_enum_variant,
    reason = "one stage per takeover, which is itself boxed in its role and moved rarely"
)]
enum TakeoverStage {
    Driving(Recovery),
    Barrier(RecoveryBarrier),
}

pub(super) struct Takeover {
    links: SurvivorLinks,
    stage: TakeoverStage,
    /// The standby device's own seat; `None` for a seatless takeover (the
    /// seat was retired before C).
    own: Option<OwnSeat>,
    /// The own seat's clock-correction point: the session time of its last
    /// stepped frame and the host time that frame recorded (`None` while
    /// unsynced). `None` when nobody stepped it up to the freeze (its player
    /// left, or its link was lost while the room played on): it is then
    /// rebased to C with no correction.
    own_frozen: Option<(u64, Option<u64>)>,
    resume_host: Option<QuicHost>,
    keys: Keys,
    admission: PersonaCheck,
    /// The standby device's player had left: this runs in the background.
    left: bool,
}

pub(super) struct SuccessorRoom {
    live: LiveSuccessor,
    /// C, the frozen time, and the session time the room resumed at.
    c: u64,
    resumed_local: u64,
    /// The runner clock at `Resume`: the successor's security time runs on
    /// it from there (`sec0 + (game - C)`), never backwards from what
    /// recovery committed on the same clock.
    sec0: u64,
    ops: Vec<HostOp>,
    /// The promoted device's player had left: this runs in the background
    /// while any other human remains.
    left: bool,
}

/// This device's part in host migration. See the module docs.
#[derive(Default)]
pub(super) enum MigrationRole {
    /// Ordinary play (also a host before `choose_backup`, and a joiner that
    /// cannot arm).
    #[default]
    Plain,
    ClientArming(Box<ClientSide>),
    ClientSwitch(Box<SwitchSide>),
    Remote(Box<RemoteSide>),
    Recovering(Box<RecoveringPlayer>),
    HostArming(Box<HostArming>),
    HostSwitch(Box<HostSwitch>),
    HostArmed(Box<HostRoom>),
    Takeover(Box<Takeover>),
    Successor(Box<SuccessorRoom>),
    /// The armed session ended ([`OnlineMatch::migration_ended`] says why).
    Ended,
}

/// Host migration state of one [`OnlineMatch`].
pub(super) struct Migration {
    role: MigrationRole,
    net: Option<MigrationNet>,
    /// The device's one runner clock for every migration object.
    runner: RunnerClock,
    /// Session time held across arming and the switch.
    shift: u64,
    hold_from: Option<u64>,
    /// Screen commands waiting for the next armed client frame.
    pending: Vec<Deferred>,
    /// The thumbs, for the next armed client frame.
    touches: Vec<Vec2>,
    state: MigrationState,
    /// The armed session ended, and why; told to the screens once.
    ended: Option<String>,
    end_told: bool,
    /// Session time this device resumed after a takeover.
    resumed_at: Option<u64>,
    /// After a failed re-dial: the host this device rejoins, confirmed
    /// automatically on its `ConfirmHost` (no screen shows one).
    rejoin_host: Option<String>,
    background: Option<BackgroundSlot>,
    /// Test hook: the armed room refuses the phone host's own seat.
    #[cfg(test)]
    refuse_own_for_test: bool,
}

impl Default for Migration {
    fn default() -> Self {
        Migration {
            role: MigrationRole::Plain,
            net: None,
            runner: RunnerClock::start(),
            shift: 0,
            hold_from: None,
            pending: Vec::new(),
            touches: Vec::new(),
            state: MigrationState::Idle,
            ended: None,
            end_told: false,
            resumed_at: None,
            rejoin_host: None,
            background: None,
            #[cfg(test)]
            refuse_own_for_test: false,
        }
    }
}

impl Migration {
    pub(super) fn is_plain(&self) -> bool {
        matches!(self.role, MigrationRole::Plain)
    }

    /// The room's authority lives in this role (an armed original, or the
    /// promoted device after a takeover).
    pub(super) fn hosts(&self) -> bool {
        matches!(
            self.role,
            MigrationRole::HostArmed(_) | MigrationRole::Successor(_)
        )
    }

    pub(super) fn authority(&self) -> Option<&HostAuthority> {
        match &self.role {
            MigrationRole::HostArmed(r) => Some(r.live.authority()),
            MigrationRole::Successor(s) => Some(s.live.authority()),
            _ => None,
        }
    }

    /// The client the screens read, when the role owns it (after a takeover
    /// the promoted device's seat).
    pub(super) fn client(&self) -> Option<&ClientSession> {
        match &self.role {
            MigrationRole::Takeover(t) => t.own.as_ref().map(|o| o.client()),
            MigrationRole::Successor(s) => s.live.own_client(),
            _ => None,
        }
    }

    /// Whether local UI commands wait for the role's next client frame (the
    /// client lives behind a journaled endpoint, or is in flight between two).
    pub(super) fn defers_commands(&self) -> bool {
        match &self.role {
            MigrationRole::ClientSwitch(_)
            | MigrationRole::Remote(_)
            | MigrationRole::Recovering(_)
            | MigrationRole::Takeover(_)
            | MigrationRole::Successor(_) => true,
            MigrationRole::HostArmed(r) => r.own.is_some(),
            _ => false,
        }
    }

    /// Queue a screen command for the role's next client frame at session
    /// time `now`: stale taps and replaced commands go, and the queue stays
    /// bounded however long the route is frozen or latched.
    pub(super) fn defer(&mut self, kind: CommandKind, now: u64, command: Command) {
        let (key, at) = match kind {
            CommandKind::Once => (None, None),
            CommandKind::Latest(key) => (Some(key), None),
            CommandKind::Tap(key) => (key, Some(now)),
        };
        self.pending.push(Deferred {
            key,
            at,
            run: command,
        });
        tidy(&mut self.pending, now);
    }

    pub(super) fn set_touches(&mut self, touches: &[Vec2]) {
        self.touches.clear();
        self.touches.extend_from_slice(touches);
    }

    /// Queue a host control for the next armed batch. `None`: not armed
    /// here (the native authority decides; a frozen one refuses).
    pub(super) fn host_op(&mut self, op: HostOp) -> Option<Result<(), String>> {
        match &mut self.role {
            MigrationRole::HostArmed(r) if r.paused.is_none() => {
                r.ops.push(op);
                Some(Ok(()))
            }
            MigrationRole::Successor(s) => {
                s.ops.push(op);
                Some(Ok(()))
            }
            MigrationRole::HostArmed(_) => Some(Err("The room is paused.".into())),
            _ => None,
        }
    }

    /// Bots in the armed room's committed state.
    pub(super) fn bots(&self) -> Option<usize> {
        match &self.role {
            MigrationRole::HostArmed(r) => Some(r.live.bots().len()),
            MigrationRole::Successor(s) => Some(s.live.bots().len()),
            _ => None,
        }
    }

    /// An armed room (or one switching to it) seats nobody new: no bot
    /// changes and no waiting joiner let in.
    pub(super) fn bots_fixed(&self) -> Result<(), String> {
        match &self.role {
            MigrationRole::HostSwitch(_)
            | MigrationRole::HostArmed(_)
            | MigrationRole::Takeover(_)
            | MigrationRole::Successor(_) => Err("Not while the room has a backup.".into()),
            _ => Ok(()),
        }
    }

    /// The end of the armed session, once, for the screens' ordinary
    /// "connection lost" path.
    pub(super) fn take_end_notice(&mut self) -> Option<String> {
        if self.end_told {
            return None;
        }
        let reason = self.ended.clone()?;
        self.end_told = true;
        Some(reason)
    }

    /// The role runs on with nobody playing on this device: the standby whose
    /// player left, or its seatless takeover and successor while any human
    /// remains.
    fn runs_in_background(&self) -> bool {
        match &self.role {
            MigrationRole::Remote(side) => side.seat_left && side.standby.is_some(),
            MigrationRole::Takeover(t) => t.left,
            MigrationRole::Successor(room) => {
                let own = usize::from(room.live.own_client().is_some());
                room.left && room.live.authority().human_count() > own
            }
            _ => false,
        }
    }

    /// The slot to move this (left) match into, when its role must outlive
    /// the screen that let go of it.
    pub(super) fn background_for_leaver(&mut self) -> Option<BackgroundSlot> {
        if self.runs_in_background() {
            self.background.take()
        } else {
            None
        }
    }

    /// The armed standby device's runtime (tests only).
    #[cfg(test)]
    fn standby_mut(&mut self) -> Option<&mut LiveStandby> {
        match &mut self.role {
            MigrationRole::Remote(r) => r.standby.as_mut().map(|s| &mut s.live),
            _ => None,
        }
    }
}

/// Bound on the standby's catch-up polls in one frame ([`standby_intake`]).
const STANDBY_INTAKE_POLLS: usize = 8;

/// Read and process everything queued on the standby's pair link before its
/// watch is looked at, in the same frame: each poll moves what the network
/// holds into the ingress and installs what is complete, and it runs again
/// while it still installs or frames stay queued. A standby frame stall alone
/// then cannot make a live original look silent. Returns the receipts
/// installed, in order (the standby device's own seat's committed progress).
fn standby_intake(live: &mut LiveStandby) -> Vec<Receipt> {
    let mut installed = Vec::new();
    for _ in 0..STANDBY_INTAKE_POLLS {
        match live.poll() {
            Ok(receipts) => {
                let idle = receipts.is_empty();
                installed.extend(receipts);
                if idle && live.queued_bytes() == 0 {
                    break;
                }
            }
            Err(e) => {
                log::warn!("online: standby fault: {e}");
                break;
            }
        }
    }
    installed
}

impl OnlineMatch {
    // ─── setup ──────────────────────────────────────────────────────────

    /// Host: this room may be armed (`choose_backup`). Only a room on the
    /// network (a [`super::HostLink`]) can; the coordinator still refuses an
    /// online-code room or one with a Bluetooth player, in its own words.
    pub fn enable_migration(&mut self, setup: ArmingSetup) {
        if !matches!(self.role, Role::Host { link: Some(_), .. }) {
            return;
        }
        self.mig.net = Some(MigrationNet {
            cfg: setup.cfg,
            identity: setup.identity,
            admission: admission_check(),
            code: None,
            client: None,
        });
        self.mig.background = Some(setup.background);
    }

    /// Join over QUIC with host migration: `code` is the room code this
    /// device dialled (a Nearby room's or a typed one) and `rejoin` the
    /// original's LAN address and token (a Nearby or address join), which the
    /// armed switch re-dials. A join by address (`rejoin` without a code)
    /// takes the room code from the host's offer, which arrives over its
    /// admitted link. With neither (a Bluetooth join) this device cannot arm.
    pub fn join_quic(
        link: QuicClient,
        my_name: &str,
        style: Style,
        keys: &Keys,
        setup: ArmingSetup,
        code: Option<&str>,
        rejoin: Option<(SocketAddr, String)>,
    ) -> OnlineMatch {
        let shared = Arc::new(Mutex::new(link));
        let mut m = Self::join_on(
            Clock::Real(Instant::now()),
            Box::new(SharedClient(shared.clone())),
            my_name,
            style,
            Some(keys),
        );
        let admission = admission_check();
        let arming = match (code, &rejoin) {
            (Some(code), _) => Some(ClientArming::new(
                &setup.cfg,
                &setup.identity,
                code,
                &admission,
            )),
            (None, Some(_)) => Some(ClientArming::by_address(
                &setup.cfg,
                &setup.identity,
                &admission,
            )),
            (None, None) => None,
        };
        if let Some(mut arming) = arming {
            if let Some((addr, token)) = &rejoin {
                arming = arming.rejoin(*addr, token);
            }
            m.mig.role = MigrationRole::ClientArming(Box::new(ClientSide {
                arming,
                standby: None,
            }));
        }
        m.mig.net = Some(MigrationNet {
            cfg: setup.cfg,
            identity: setup.identity,
            admission,
            code: code.map(str::to_owned),
            client: Some(shared),
        });
        m.mig.background = Some(setup.background);
        m
    }

    /// An empty, left match: what stays behind when a match moves to the
    /// background slot.
    pub(super) fn placeholder() -> OnlineMatch {
        let mut m = Self::join_on(
            Clock::Real(Instant::now()),
            Box::new(NullLink),
            "",
            Style::palette(0),
            None,
        );
        m.left = true;
        m
    }

    // ─── time ───────────────────────────────────────────────────────────

    /// The session's game-facing time: the clock, held across arming and the
    /// switch (the armed room resumes at the frozen lobby's time), and
    /// jumping forward if the attempt falls back to the unarmed lobby.
    pub(super) fn session_now(&self) -> u64 {
        let now = self.clock.now();
        self.mig
            .hold_from
            .unwrap_or(now)
            .saturating_sub(self.mig.shift)
    }

    /// The real monotonic security clock at the frame's sample of session
    /// time `now`: the session clock without the arming hold or its shift.
    /// Before the first arming it equals session time (the native host
    /// stamps its security times on it); the armed original keeps using it
    /// through and after the freeze, so pausing or rebasing game time never
    /// extends a security lifetime. Taken from the same sample as `now`, so
    /// game and security time move together within a frame (no skew from a
    /// slow frame between two clock reads).
    fn security_at(&self, now: u64) -> u64 {
        match self.mig.hold_from {
            None => now.saturating_add(self.mig.shift),
            Some(_) => self.clock.now(),
        }
    }

    fn hold(&mut self) {
        if self.mig.hold_from.is_none() {
            self.mig.hold_from = Some(self.clock.now());
        }
    }

    /// End the hold: `keep` (the armed room started) keeps time continuous;
    /// otherwise time catches up with the unarmed room's clock.
    fn release(&mut self, keep: bool) {
        if let Some(h) = self.mig.hold_from.take() {
            if keep {
                self.mig.shift += self.clock.now().saturating_sub(h);
            }
        }
    }

    fn end(&mut self, reason: String) -> MigrationRole {
        log::warn!("online: armed session ended: {reason}");
        self.mig.ended = Some(reason);
        MigrationRole::Ended
    }

    fn after_takeover(&self, now: u64) -> MigrationState {
        match self.mig.resumed_at {
            Some(at) if now.saturating_sub(at) < RESUMED_NOTICE_MS => MigrationState::Resumed,
            _ => MigrationState::UnprotectedAfterTakeover,
        }
    }

    fn unlock_bluetooth(&self) {
        if let Role::Host {
            link: Some(link), ..
        } = &self.role
        {
            link.lock_bluetooth(false);
        }
    }

    // ─── what the screens read ──────────────────────────────────────────

    /// Host migration on this device, for the screens.
    pub fn migration_state(&self) -> MigrationState {
        self.mig.state.clone()
    }

    /// Set what [`Self::migration_state`] reads, for screen tests.
    #[cfg(test)]
    pub(crate) fn set_migration_state(&mut self, state: MigrationState) {
        self.mig.state = state;
    }

    /// The room code a promoted joiner serves (it has no `HostLink` to read
    /// it from), or the code a joiner arrived by.
    pub fn room_code(&self) -> Option<String> {
        self.mig.net.as_ref()?.code.clone()
    }

    /// Why this device's armed session ended, once it has (the screens are
    /// also told through `SessionEvent::Disconnected`).
    pub fn migration_ended(&self) -> Option<&str> {
        self.mig.ended.as_deref()
    }

    /// The player has left, but this device still runs the room's standby
    /// (or, after the host failed, its seatless takeover and successor, while
    /// any human remains). It lives in the install's background slot then.
    pub fn in_background(&self) -> bool {
        self.left && self.mig.runs_in_background()
    }

    /// Drive a background standby one frame; a no-op otherwise.
    pub fn pump_background(&mut self) {
        if !self.in_background() {
            return;
        }
        let now = self.session_now();
        let _ = self.drive_migration(now);
    }

    // ─── the three arming actions ───────────────────────────────────────

    /// Host: make the player in `slot` the backup (asks that device's
    /// person). A refusal shows as [`MigrationState::Refused`] with a reason.
    /// While arming and armed the Bluetooth door stays shut.
    pub fn choose_backup(&mut self, slot: Slot) {
        let refused = |reason: &str| MigrationState::Refused {
            reason: reason.into(),
        };
        if !self.mig.is_plain() {
            self.mig.state = refused("Arming is already in progress.");
            return;
        }
        let (
            Role::Host {
                host,
                link: Some(link),
                ..
            },
            Some(crew),
            Some(net),
        ) = (&mut self.role, self.crew.as_mut(), self.mig.net.as_ref())
        else {
            self.mig.state = refused("Arming needs a room opened on this phone's network.");
            return;
        };
        let Some(peer) = host.peer_of_slot(slot) else {
            self.mig.state = refused("That player is not seated.");
            return;
        };
        let arming =
            link.with_lan(|q| HostArming::start(host, crew, q, &net.cfg, &net.identity, peer));
        let state = arming.state().clone();
        if !state.is_finished() {
            // No Bluetooth peer is present (the coordinator checked); none
            // gets in while the room arms or is armed.
            link.lock_bluetooth(true);
            self.mig.role = MigrationRole::HostArming(Box::new(arming));
        }
        self.mig.state = arming_state(&state, false);
    }

    /// The person's answer when asked to be the backup.
    pub fn answer_consent(&mut self, yes: bool) {
        let link = self.mig.net.as_ref().and_then(|n| n.client.clone());
        if let (MigrationRole::ClientArming(side), Some(link)) = (&mut self.mig.role, link) {
            if let Ok(mut q) = link.lock() {
                side.arming.answer(&mut q, yes);
            }
            self.mig.state = arming_state(side.arming.state(), side.arming.consent_requested());
        }
    }

    /// Host: abandon arming before the room is armed (the lobby is released).
    /// A device asked to be the backup declines.
    pub fn cancel_arming(&mut self) {
        let asked = matches!(&self.mig.role, MigrationRole::ClientArming(side) if side.arming.consent_requested());
        if asked {
            self.answer_consent(false);
            return;
        }
        if let (
            MigrationRole::HostArming(arming),
            Role::Host {
                host,
                link: Some(link),
                ..
            },
            Some(crew),
        ) = (&mut self.mig.role, &mut self.role, self.crew.as_mut())
        {
            link.with_lan(|q| arming.cancel(host, crew, q, "The host cancelled arming."));
        }
    }

    // ─── leaving ────────────────────────────────────────────────────────

    /// Leave the armed role (before the native leave). The standby device's
    /// player leaving is special: its route's link closes, so its seat parks
    /// and departs like any human's, and the role stays, running the standby
    /// in the background until the room ends. The promoted phone's player
    /// leaving closes the room as a native host does, so the survivors read
    /// "host left". Every other role is dropped: an armed original that goes
    /// is taken over by the standby; a standby device that goes pauses the
    /// armed room as backup lost.
    pub(super) fn leave_migration(&mut self) {
        match std::mem::take(&mut self.mig.role) {
            MigrationRole::Successor(mut room) => {
                log::info!("online: the promoted host's player left; the room closes");
                room.live.shutdown();
                self.mig.role = MigrationRole::Ended;
            }
            MigrationRole::Remote(mut side) if side.standby.is_some() => {
                if !side.seat_left {
                    log::info!("online: the standby's player left; the standby runs on");
                    side.route.network_mut().close();
                    side.seat_left = true;
                }
                self.mig.role = MigrationRole::Remote(side);
            }
            MigrationRole::Remote(mut side) => {
                side.route.network_mut().close();
                self.mig.role = MigrationRole::Ended;
            }
            MigrationRole::Plain => {}
            other => {
                drop(other);
                self.mig.role = MigrationRole::Ended;
            }
        }
        self.mig.pending.clear();
    }

    /// After a failed re-dial the fresh session shows the same host on
    /// `ConfirmHost`; this device confirms it (and nothing else) itself.
    pub(super) fn confirm_rejoin(&mut self) {
        let Some(host) = self.mig.rejoin_host.as_deref() else {
            return;
        };
        let same = match self.me.phase() {
            ClientPhase::ConfirmHost(h) => Some(h.pubkey == host),
            _ => None,
        };
        match same {
            Some(true) => {
                self.me.confirm_host();
                self.mig.rejoin_host = None;
            }
            Some(false) => {
                log::warn!("online: the rejoin reached a different host; not confirmed");
                self.mig.rejoin_host = None;
            }
            None => {}
        }
    }

    // ─── the frame ──────────────────────────────────────────────────────

    /// Drive this device's role one frame at session time `now`. Returns the
    /// local player's session events.
    pub(super) fn drive_migration(&mut self, now: u64) -> Vec<SessionEvent> {
        let wall = self.mig.runner.now_ms();
        let mut evs = Vec::new();
        let role = std::mem::take(&mut self.mig.role);
        self.mig.role = match role {
            MigrationRole::Plain => MigrationRole::Plain,
            MigrationRole::Ended => MigrationRole::Ended,
            MigrationRole::ClientArming(side) => {
                self.drive_client_arming(side, now, wall, &mut evs)
            }
            MigrationRole::ClientSwitch(side) => self.drive_client_switch(side, now),
            MigrationRole::Remote(side) => self.drive_remote(side, now, wall, &mut evs),
            MigrationRole::Recovering(player) => self.drive_recovering(player, now, wall, &mut evs),
            MigrationRole::HostArming(arming) => {
                self.drive_host_arming(arming, now, wall, &mut evs)
            }
            MigrationRole::HostSwitch(switch) => {
                self.drive_host_switch(switch, now, wall, &mut evs)
            }
            MigrationRole::HostArmed(room) => self.drive_host_armed(room, now, wall, &mut evs),
            MigrationRole::Takeover(t) => self.drive_takeover(t, now, wall, &mut evs),
            MigrationRole::Successor(room) => self.drive_successor(room, now, wall, &mut evs),
        };
        evs
    }

    /// The standby device's runtime from its own bootstrap and the descriptor
    /// it consented to (in `Armed`, or in `Switching` when the host's
    /// `Switch` came before the bootstrap was ready).
    fn start_standby(&self, side: &mut ClientSide) {
        if side.standby.is_some() {
            return;
        }
        let Some(net) = self.mig.net.as_ref() else {
            return;
        };
        let Some(descriptor) = side.arming.descriptor() else {
            return;
        };
        let Some(boot) = side.arming.take_standby() else {
            return;
        };
        // Every app room signs presence, so the replicated runner does.
        match LiveStandby::new(
            descriptor.clone(),
            boot,
            net.identity.clone(),
            true,
            self.mig.runner,
        ) {
            Ok(live) => side.standby = Some(Standby { live, descriptor }),
            Err(e) => log::warn!("online: the standby runtime could not start: {e}"),
        }
    }

    fn drive_client_arming(
        &mut self,
        mut side: Box<ClientSide>,
        now: u64,
        wall: u64,
        evs: &mut Vec<SessionEvent>,
    ) -> MigrationRole {
        if let Some(bot) = self.autopilot.as_mut() {
            bot.drive(&mut self.me, now);
        }
        let events = self.me.update(now);
        if let Some(link) = self.mig.net.as_ref().and_then(|n| n.client.clone()) {
            if let Ok(mut q) = link.lock() {
                side.arming.poll(&mut q, &events, wall);
            }
        }
        evs.extend(events);
        // A join by address learns the room code from the host's verified
        // offer: the promoted standby resumes the room on it.
        if let (Some(net), Some(code)) = (self.mig.net.as_mut(), side.arming.room_code()) {
            if net.code.is_none() {
                net.code = Some(code.to_owned());
            }
        }
        if let Some(sb) = side.standby.as_mut() {
            if let Err(e) = sb.live.poll() {
                log::warn!("online: standby fault while arming: {e}");
            }
        }
        let state = side.arming.state().clone();
        self.mig.state = arming_state(&state, side.arming.consent_requested());
        match state {
            ArmingState::AwaitingConsent | ArmingState::Activating => self.hold(),
            ArmingState::Armed => {
                self.hold();
                self.start_standby(&mut side);
            }
            ArmingState::Switching => {
                self.hold();
                self.start_standby(&mut side);
                // Without its running standby the standby device's switch
                // rejoins the ordinary lobby, as a failed re-dial does.
                if let Some(switch) = side
                    .arming
                    .take_switch(side.standby.as_ref().map(|s| &s.live))
                {
                    return MigrationRole::ClientSwitch(Box::new(SwitchSide {
                        switch,
                        standby: side.standby.take(),
                    }));
                }
            }
            ArmingState::Unprotected { .. } | ArmingState::Refused { .. } => {
                self.release(false);
                side.standby = None;
            }
            ArmingState::Idle | ArmingState::Asking => {}
        }
        MigrationRole::ClientArming(side)
    }

    fn drive_client_switch(&mut self, mut side: Box<SwitchSide>, now: u64) -> MigrationRole {
        // The session's own update does not run while it switches: its link
        // is closed and its game time is held at the freeze.
        if !side.switch.state().is_finished() {
            side.switch.poll(&mut self.me);
        }
        if let Some(sb) = side.standby.as_mut() {
            if let Err(e) = sb.live.poll() {
                log::warn!("online: standby fault while switching: {e}");
            }
        }
        match side.switch.state().clone() {
            SwitchState::Switching => {
                self.mig.state = MigrationState::Arming;
                MigrationRole::ClientSwitch(side)
            }
            SwitchState::Protected { .. } => {
                self.release(true);
                let Some(route) = side.switch.take_route() else {
                    return self.end("The switch finished without a route.".into());
                };
                self.mig.state = MigrationState::Armed {
                    unprotected: Vec::new(),
                };
                MigrationRole::Remote(RemoteSide::new(route, side.standby.take(), None, now))
            }
            SwitchState::Unprotected { reason } => {
                self.mig.state = MigrationState::Unprotected {
                    reason: reason.clone(),
                };
                if let Some(route) = side.switch.take_route() {
                    // It has its route but no standby link: it plays armed,
                    // unprotected.
                    self.release(true);
                    return MigrationRole::Remote(RemoteSide::new(
                        route,
                        side.standby.take(),
                        Some(reason),
                        now,
                    ));
                }
                // The re-dial failed: a fresh session rejoins the ordinary
                // lobby on the switch's own link, so no arming from here.
                self.release(false);
                self.mig.pending.clear();
                if let Some(client) = side.switch.take_client() {
                    self.mig.rejoin_host = self.me.host_identity().map(|h| h.pubkey.clone());
                    self.me = client;
                }
                if let Some(net) = self.mig.net.as_mut() {
                    net.client = None;
                }
                MigrationRole::Plain
            }
        }
    }

    /// A route call failed. `Some`: the session ends here.
    fn route_lost(
        &mut self,
        side: &mut RemoteSide,
        error: Error,
        now: u64,
    ) -> Option<MigrationRole> {
        if side.route.under_successor() {
            if side.route.host_left() {
                return Some(self.end(HOST_LEFT.into()));
            }
            return Some(self.end(successor_lost(&error)));
        }
        if side.route.protected() || side.standby.is_some() {
            // A closed original is expected before the watch fires: keep
            // watching the standby link (or let the standby runtime promote).
            side.link_lost_at.get_or_insert(now);
            return None;
        }
        Some(self.end(dead_link_reason(&error)))
    }

    fn drive_remote(
        &mut self,
        mut side: Box<RemoteSide>,
        now: u64,
        wall: u64,
        evs: &mut Vec<SessionEvent>,
    ) -> MigrationRole {
        // The standby device: its runtime first, and promotion once due.
        if let Some(sb) = side.standby.as_mut() {
            for receipt in standby_intake(&mut sb.live) {
                // Each install is the own seat's term-0 committed progress.
                if !side.seat_left {
                    match side.route.note_standby_install(&receipt, now) {
                        Ok(fresh) => side.played_on |= fresh && side.link_lost_at.is_some(),
                        Err(e) => log::debug!("online: own seat progress not noted: {e}"),
                    }
                }
            }
            // A latched standby can never promote (`promote` would hand it
            // back every frame), so it stops here: this device is then an
            // ordinary unprotected client, and the ordinary loss path applies.
            let expired = sb.live.expired();
            if let Some(error) = sb.live.failure().cloned() {
                log::warn!("online: the standby latched a fault and stops: {error}");
                side.standby = None;
                side.unprotected = Some(format!("This phone can no longer take over ({error:?})."));
            } else if matches!(sb.live.original(), OriginalLink::Left) || expired == Ok(true) {
                log::info!(
                    "online: the standby promotes (original link {:?})",
                    sb.live.original()
                );
                let Standby { live, descriptor } = side.standby.take().expect("standby");
                #[cfg(test)]
                std::thread::sleep(std::time::Duration::from_millis(
                    PROMOTE_DELAY_MS.with(|d| d.get()),
                ));
                match live.promote() {
                    Ok(promoted) => return self.begin_takeover(promoted, descriptor, side),
                    Err(PromoteRefused {
                        standby: Some(back),
                        ..
                    }) => {
                        side.standby = Some(Standby {
                            live: *back,
                            descriptor,
                        })
                    }
                    Err(PromoteRefused {
                        error,
                        standby: None,
                    }) => {
                        side.unprotected =
                            Some(format!("This phone can no longer take over ({error:?})."));
                    }
                }
            }
        }
        if side.seat_left {
            // The player left: only the standby runtime matters now.
            if side.standby.is_none() {
                return self.end(BACKGROUND_STOPPED.into());
            }
            return MigrationRole::Remote(side);
        }
        // The route: committed outputs, then this frame's client step.
        if side.link_lost_at.is_none() {
            let polled = side.route.poll(&mut self.me, now, wall);
            for received in polled.received {
                evs.extend(received.events);
            }
            if let Some(error) = polled.error {
                if let Some(ended) = self.route_lost(&mut side, error, now) {
                    return ended;
                }
            }
        }
        if side.link_lost_at.is_none() {
            let mut commands = std::mem::take(&mut self.mig.pending);
            let touches = std::mem::take(&mut self.mig.touches);
            let autopilot = &mut self.autopilot;
            let result = side.route.step(&mut self.me, now, wall, |c| {
                frame_op(c, &mut commands, &touches, autopilot, now);
                Ok(())
            });
            self.mig.touches = touches;
            requeue(&mut self.mig.pending, commands, now);
            match result {
                Ok(step) => {
                    if !step.frozen {
                        side.last_step = now;
                        let clock = self.me.clock();
                        side.last_host = clock.offset_ms().map(|_| clock.host_now(now));
                    }
                    evs.extend(step.batch.events);
                }
                Err(error) => {
                    if let Some(ended) = self.route_lost(&mut side, error, now) {
                        return ended;
                    }
                }
            }
        }
        // The prepared standby link: the signed `Promote` starts recovery.
        if side.route.protected() && side.unprotected.is_none() {
            match side.route.watch_standby(wall) {
                Ok(Some(promotion)) => {
                    self.mig.state = MigrationState::Recovering;
                    let RemoteSide { route, .. } = *side;
                    return match route.recover(&self.me, promotion, wall) {
                        Ok(recovering) => MigrationRole::Recovering(Box::new(recovering)),
                        Err(e) => self.end(ended_reason(&e)),
                    };
                }
                Ok(None) => {}
                Err(e) if side.link_lost_at.is_some() => return self.end(dead_link_reason(&e)),
                Err(_) => side.unprotected = Some(BACKUP_LOST.into()),
            }
        }
        if let Some(at) = side.link_lost_at {
            if side.standby.is_none() && now.saturating_sub(at) > migration::SESSION_LOST_AFTER_MS {
                return self.end(LOST_HOST.into());
            }
        }
        let frozen = side.route.frozen_at().is_some();
        self.mig.state = if side.route.under_successor() {
            if frozen {
                MigrationState::Paused {
                    reason: WAITING_FOR_NEW_HOST.into(),
                }
            } else {
                self.after_takeover(now)
            }
        } else if frozen || side.link_lost_at.is_some() {
            MigrationState::Paused {
                reason: WAITING_FOR_HOST.into(),
            }
        } else if let Some(reason) = &side.unprotected {
            MigrationState::Unprotected {
                reason: reason.clone(),
            }
        } else {
            MigrationState::Armed {
                unprotected: Vec::new(),
            }
        };
        MigrationRole::Remote(side)
    }

    fn drive_recovering(
        &mut self,
        mut player: Box<RecoveringPlayer>,
        now: u64,
        wall: u64,
        evs: &mut Vec<SessionEvent>,
    ) -> MigrationRole {
        self.mig.state = MigrationState::Recovering;
        match player.step(&mut self.me, self.autopilot.as_mut(), now, wall) {
            Ok(frame) => {
                if let Some(delta) = frame.clock_delta {
                    note_cut("client", delta, true);
                }
                evs.extend(frame.events)
            }
            Err(e) => {
                if player.paused().is_some() && player.clock_delta().is_none() {
                    note_cut("client", player.frozen_delta(), false);
                }
                return self.end(ended_reason(&e));
            }
        }
        if !player.resumed() {
            return MigrationRole::Recovering(player);
        }
        match player.into_resumed() {
            Ok(route) => {
                self.mig.resumed_at = Some(now);
                self.mig.state = MigrationState::Resumed;
                MigrationRole::Remote(RemoteSide::new(route, None, None, now))
            }
            Err(e) => self.end(ended_reason(&e)),
        }
    }

    /// Whether the standby's player left or not, its seat is driven while it
    /// is still a member at C: seated, or kept seatless by its departure
    /// batch (the successor's first batch retires it). Only a seat retired
    /// before C takes over seatless.
    fn begin_takeover(
        &mut self,
        mut promoted: PromotedStandby,
        descriptor: Descriptor,
        side: Box<RemoteSide>,
    ) -> MigrationRole {
        // Release the signed `Promote` to an original that is still live (a
        // promotion on an expired watch), so it stops publishing. `promote`
        // took its own runner sample, later than this frame's `wall`: the
        // promoted poll refuses an earlier clock.
        if let Err(e) = promoted.poll(self.mig.runner.now_ms()) {
            log::warn!("online: the promoted standby could not tell the original: {e}");
        }
        self.mig.state = MigrationState::Recovering;
        let own_frozen =
            (!side.seat_left && !side.played_on).then_some((side.last_step, side.last_host));
        let room = self
            .me
            .lobby()
            .map(|l| l.room_name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "Twang".into());
        let (links, recovery) = match SurvivorLinks::open(promoted.into_link()) {
            Ok(x) => x,
            Err(e) => return self.end(ended_reason(&e)),
        };
        let root = descriptor.root.clone();
        let member_at_c = match SessionImage::decode(&root, recovery.sequencer().image()) {
            Ok(image) => image.members.iter().any(|m| m.key == Some(root.standby)),
            Err(e) => return self.end(ended_reason(&e)),
        };
        let RemoteSide {
            route, seat_left, ..
        } = *side;
        // The route's link to the original goes; its endpoint (journals,
        // sender) is the own seat's.
        let (_original, endpoint) = route.into_parts();
        let own = if member_at_c {
            let client = std::mem::replace(&mut self.me, placeholder_client());
            match OwnSeat::new(&descriptor, client, endpoint) {
                Ok(own) => Some(own),
                Err(e) => return self.end(ended_reason(&e)),
            }
        } else {
            log::info!(
                "online: seatless takeover (the standby's seat retired before C, left={seat_left})"
            );
            None
        };
        let Some(net) = self.mig.net.as_ref() else {
            return self.end("No network for the takeover.".into());
        };
        let code = net.code.clone().unwrap_or_default();
        let resume_host = match migration::start_resume_host(
            &net.cfg,
            &net.identity,
            &room,
            &code,
            descriptor,
            recovery.promotion().clone(),
        ) {
            Ok(h) => Some(h),
            Err(e) => {
                log::warn!("online: the resume host could not open: {e}");
                None
            }
        };
        let keys = net.identity.keys().clone();
        let admission = net.admission.clone();
        log::info!("online: promoted to host");
        MigrationRole::Takeover(Box::new(Takeover {
            links,
            stage: TakeoverStage::Driving(recovery),
            own,
            own_frozen,
            resume_host,
            keys,
            admission,
            left: seat_left,
        }))
    }

    fn drive_takeover(
        &mut self,
        t: Box<Takeover>,
        now: u64,
        wall: u64,
        evs: &mut Vec<SessionEvent>,
    ) -> MigrationRole {
        self.mig.state = MigrationState::Recovering;
        let Takeover {
            mut links,
            stage,
            mut own,
            own_frozen,
            resume_host,
            keys,
            admission,
            left,
        } = *t;
        let svc = {
            let (keys, admission) = (keys.clone(), admission.clone());
            move || Services {
                admission: Some(admission.clone()),
                presence: Some(signer_from_keys(&keys)),
            }
        };
        let stage = match stage {
            TakeoverStage::Driving(mut recovery) => {
                let phase = links.drive(&mut recovery, own.as_mut(), &keys, now, wall, &svc);
                // The own seat's replayed outputs raise their events once.
                evs.extend(links.take_own_events());
                match phase {
                    Ok(RecoveryPhase::Ready) => {
                        let mut barrier = match links.barrier(recovery, &keys, wall, &svc) {
                            Ok(b) => b,
                            Err(e) => return self.end(ended_reason(&e)),
                        };
                        if let Some(own) = own.as_mut() {
                            // A stall or suspension spanning the original's
                            // death leaves `last_step` stale with no flag set,
                            // so Fray refuses its correction (before touching
                            // the client): rebase it as unplayed instead.
                            // The cut is the host time the last stepped frame
                            // recorded (an unsynced clock confirms 0).
                            let ready = match own_frozen {
                                Some((frozen, host)) => {
                                    let c = barrier.promotion().final_receipt.logical_ms;
                                    let (cut, delta) = match host {
                                        Some(host) => (
                                            own.ready_at_host(&mut barrier, frozen, host, now, wall),
                                            (host as i64).saturating_sub(c as i64),
                                        ),
                                        None => (
                                            own.ready_at_host(&mut barrier, frozen, c, now, wall),
                                            0,
                                        ),
                                    };
                                    note_cut("own seat", delta, cut.is_ok());
                                    match cut {
                                        Err(Error::Unauthorized | Error::Bounds) => {
                                            log::warn!(
                                                "online: the seat's correction was refused; rebasing it unplayed"
                                            );
                                            own.ready_unplayed(&mut barrier, now, wall)
                                        }
                                        other => other.map(|_| ()),
                                    }
                                }
                                None => own.ready_unplayed(&mut barrier, now, wall),
                            };
                            if let Err(e) = ready {
                                return self.end(ended_reason(&e));
                            }
                        }
                        TakeoverStage::Barrier(barrier)
                    }
                    Ok(_) => TakeoverStage::Driving(recovery),
                    Err(e) => return self.end(ended_reason(&e)),
                }
            }
            TakeoverStage::Barrier(mut barrier) => match links.drive_barrier(&mut barrier, wall) {
                Ok(true) => {
                    let c = barrier.promotion().final_receipt.logical_ms;
                    let actor = match links.resume(barrier, &keys, wall) {
                        Ok((actor, _resume)) => actor,
                        Err(e) => return self.end(ended_reason(&e)),
                    };
                    if let Some(own) = own.as_mut() {
                        if let Err(e) = own.resumed(c, now, self.autopilot.as_mut()) {
                            return self.end(ended_reason(&e));
                        }
                    }
                    let live = match links.into_successor(actor, own, resume_host, keys) {
                        Ok(live) => live,
                        Err(e) => return self.end(ended_reason(&e)),
                    };
                    self.mig.resumed_at = Some(now);
                    self.mig.state = MigrationState::Resumed;
                    let sec0 = self.mig.runner.now_ms();
                    return MigrationRole::Successor(Box::new(SuccessorRoom {
                        live,
                        c,
                        resumed_local: now,
                        sec0,
                        ops: Vec::new(),
                        left,
                    }));
                }
                Ok(false) => TakeoverStage::Barrier(barrier),
                Err(e) => return self.end(ended_reason(&e)),
            },
        };
        MigrationRole::Takeover(Box::new(Takeover {
            links,
            stage,
            own,
            own_frozen,
            resume_host,
            keys,
            admission,
            left,
        }))
    }

    fn drive_successor(
        &mut self,
        mut room: Box<SuccessorRoom>,
        now: u64,
        wall: u64,
        evs: &mut Vec<SessionEvent>,
    ) -> MigrationRole {
        if let Err(e) = room.live.poll(wall) {
            return self.end(ended_reason(&e));
        }
        if room.live.own_client().is_some() {
            let mut commands = std::mem::take(&mut self.mig.pending);
            let touches = std::mem::take(&mut self.mig.touches);
            let autopilot = &mut self.autopilot;
            let result = room.live.own_frame(now, |c| {
                frame_op(c, &mut commands, &touches, autopilot, now);
                Ok(())
            });
            self.mig.touches = touches;
            requeue(&mut self.mig.pending, commands, now);
            match result {
                Ok(frame) => evs.extend(frame.events),
                Err(e) => log::warn!("online: own seat frame refused: {e}"),
            }
        }
        // At least one batch per frame, each at most 50 ms of game time:
        // after a slow frame, stage again after each commit until caught up.
        let game = room.c + now.saturating_sub(room.resumed_local);
        for _ in 0..8 {
            let last = room.live.receipt().logical_ms;
            if last >= game {
                break;
            }
            let time = BatchTime::toward(last, game, room.sec0 + (game - room.c));
            let ops = std::mem::take(&mut room.ops);
            match room.live.stage(time, |h, _| {
                apply_ops(&ops, h, time.logical_ms);
                Ok(())
            }) {
                Ok(true) => {}
                Ok(false) => {
                    room.ops = ops;
                    break;
                }
                Err(e) => return self.end(ended_reason(&e)),
            }
            if let Err(e) = room.live.commit(wall) {
                return self.end(ended_reason(&e));
            }
        }
        room.live.flush(wall);
        self.mig.state = self.after_takeover(now);
        MigrationRole::Successor(room)
    }

    fn drive_host_arming(
        &mut self,
        mut arming: Box<HostArming>,
        now: u64,
        wall: u64,
        evs: &mut Vec<SessionEvent>,
    ) -> MigrationRole {
        let (
            Role::Host {
                host,
                link: Some(link),
                ..
            },
            Some(crew),
        ) = (&mut self.role, self.crew.as_mut())
        else {
            return MigrationRole::Plain;
        };
        host.update(now);
        // Armed bots never run natively: the crew arms inside the frozen
        // window, so it is never updated once the lobby is frozen.
        if !host.migration_frozen() {
            crew.update(now);
        }
        if let Some(bot) = self.autopilot.as_mut() {
            bot.drive(&mut self.me, now);
        }
        evs.extend(self.me.update(now));
        let state = link.with_lan(|q| arming.poll(host, crew, q, wall).clone());
        let frozen = host.migration_frozen();
        if frozen {
            self.hold();
        }
        self.mig.state = arming_state(&state, false);
        match state {
            ArmingState::Armed => {
                let Some(armed) = arming.take_armed() else {
                    return self.end("Arming finished without an armed room.".into());
                };
                let Some(identity) = self.mig.net.as_ref().map(|n| n.identity.clone()) else {
                    return self.end("No network for the armed room.".into());
                };
                let runner = self.mig.runner;
                let (
                    Role::Host {
                        host,
                        link: Some(link),
                        ..
                    },
                    Some(crew),
                ) = (&mut self.role, self.crew.as_mut())
                else {
                    return self.end("The room's transport is gone.".into());
                };
                let switch =
                    link.with_lan(|q| HostSwitch::start(host, crew, q, armed, &identity, runner));
                MigrationRole::HostSwitch(Box::new(switch))
            }
            ArmingState::Refused { .. } | ArmingState::Unprotected { .. } => {
                self.release(false);
                self.unlock_bluetooth();
                MigrationRole::Plain
            }
            _ => MigrationRole::HostArming(arming),
        }
    }

    fn drive_host_switch(
        &mut self,
        mut switch: Box<HostSwitch>,
        now: u64,
        wall: u64,
        evs: &mut Vec<SessionEvent>,
    ) -> MigrationRole {
        let (
            Role::Host {
                host,
                link: Some(link),
                ..
            },
            Some(crew),
        ) = (&mut self.role, self.crew.as_mut())
        else {
            return self.end("The room's transport is gone.".into());
        };
        // Both no-ops while frozen and armed; the bots are not updated.
        host.update(now);
        if let Some(bot) = self.autopilot.as_mut() {
            bot.drive(&mut self.me, now);
        }
        evs.extend(self.me.update(now));
        link.with_lan(|q| {
            switch.poll(host, crew, q, wall);
        });
        let link = link.clone();
        match switch.state().clone() {
            SwitchState::Switching => {
                self.mig.state = MigrationState::Arming;
                MigrationRole::HostSwitch(switch)
            }
            SwitchState::Protected { unprotected } => {
                let own_name = self
                    .me
                    .my_slot()
                    .and_then(|s| host.lobby().players.into_iter().find(|p| p.slot == s))
                    .map(|p| p.name)
                    .unwrap_or_else(|| "This phone".into());
                self.release(true);
                // The phone host's own seat joins in process, before the
                // first armed commit. A refused seat is listed unprotected.
                #[cfg(test)]
                let attached = if self.mig.refuse_own_for_test {
                    Err(Error::Unauthorized)
                } else {
                    switch.attach_own(&mut self.me)
                };
                #[cfg(not(test))]
                let attached = switch.attach_own(&mut self.me);
                let (own, own_refused) = match attached {
                    Ok(route) => (Some(route), None),
                    Err(e) => {
                        log::warn!("online: the host's own seat was refused: {e}");
                        (None, Some(own_seat_unprotected(&own_name, &e)))
                    }
                };
                let Some((live, routes)) = switch.take_room() else {
                    return self.end("The armed room was not handed over.".into());
                };
                let base = SessionImage::decode(
                    &switch.descriptor().root,
                    live.primary().committed_image(),
                )
                .map(|i| i.logical_ms)
                .unwrap_or(now);
                let unprotected: Vec<String> = unprotected
                    .iter()
                    .map(|u| format!("{}: {}", u.name, u.reason))
                    .chain(own_refused)
                    .collect();
                self.mig.state = MigrationState::Armed {
                    unprotected: unprotected.clone(),
                };
                // The lobby authority stays frozen (superseded) and is never
                // updated again; the armed room owns the pinned listener.
                log::info!("online: room armed at game time {base}; {} left out", unprotected.len());
                MigrationRole::HostArmed(Box::new(HostRoom {
                    live,
                    routes,
                    own,
                    ops: Vec::new(),
                    base,
                    unprotected,
                    paused: None,
                    link,
                    behind: None,
                }))
            }
            SwitchState::Unprotected { reason } => {
                // Before the pin: the lobby is thawed and plays on unarmed.
                self.release(false);
                self.unlock_bluetooth();
                self.mig.state = MigrationState::Unprotected { reason };
                MigrationRole::Plain
            }
        }
    }

    fn drive_host_armed(
        &mut self,
        mut room: Box<HostRoom>,
        now: u64,
        wall: u64,
        evs: &mut Vec<SessionEvent>,
    ) -> MigrationRole {
        // The security time is the real monotonic clock, from this frame's
        // own sample, taken before pacing moves the shift.
        let security = self.security_at(now);
        // Session time is paced to the commits first (the soft behind
        // pause): while they are late it holds at 250 ms past the last one,
        // and the shift keeps it continuous, so neither the own seat nor the
        // batches jump when it runs on. The next batch declares the hold.
        let (now, game) = if room.paused.is_none() {
            let raw = now.max(room.base);
            let game = room.live.pace(raw);
            self.mig.shift += raw - game;
            (if game < raw { game } else { now }, game)
        } else {
            (now, now.max(room.base))
        };
        let admission = self
            .mig
            .net
            .as_ref()
            .map(|n| n.admission.clone())
            .unwrap_or_else(admission_check);
        // The own seat first: its intents and views join this frame's batch.
        if let Some(own) = room.own.as_mut() {
            let mut commands = std::mem::take(&mut self.mig.pending);
            let touches = std::mem::take(&mut self.mig.touches);
            let autopilot = &mut self.autopilot;
            let result = own.step(&mut self.me, room.live.primary(), now, wall, |c| {
                frame_op(c, &mut commands, &touches, autopilot, now);
                Ok(())
            });
            self.mig.touches = touches;
            requeue(&mut self.mig.pending, commands, now);
            match result {
                Ok(step) => evs.extend(step.batch.events),
                Err(e) => log::warn!("online: the host's own seat frame failed: {e}"),
            }
        }
        if room.paused.is_none() {
            let HostRoom {
                live,
                routes,
                own,
                paused,
                link,
                ..
            } = &mut *room;
            link.with_lan(|q| {
                // The driver probes every frame, in every phase, a batch
                // pending or not (`LivePrimary::probe` coalesces).
                if let Err(e) = live.probe() {
                    log::debug!("online: probe: {e}");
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
                                    let departed = live.departed().to_vec();
                                    for route in routes.iter_mut() {
                                        match route.refresh(live.primary()) {
                                            Ok(()) => {}
                                            // A retired member's queue is closed.
                                            Err(Error::Closed)
                                                if departed.contains(&route.player()) => {}
                                            Err(e) => log::debug!("online: route refresh: {e}"),
                                        }
                                        route.discard_views(&selected_views);
                                        if let Err(e) =
                                            route.publish(q, live.primary(), &outputs, wall)
                                        {
                                            log::debug!("online: route publish: {e}");
                                        }
                                    }
                                    if let Some(o) = own.as_mut() {
                                        if let Err(e) = o.refresh(live.primary()) {
                                            log::warn!("online: own seat refresh: {e}");
                                        }
                                        o.discard_views(&selected_views);
                                        if let Err(e) = o.publish(live.primary(), &outputs, wall) {
                                            log::warn!("online: own seat publish: {e}");
                                        }
                                    }
                                }
                                RuntimeEvent::Membership(certificate) => {
                                    match live.route_membership(q, &certificate) {
                                        Ok(_) => {
                                            for route in routes.iter_mut() {
                                                let _ = route.update_membership(&certificate);
                                            }
                                        }
                                        Err(e) => log::warn!("online: membership not routed: {e}"),
                                    }
                                }
                                RuntimeEvent::Promoted(_) => {
                                    // The standby took over: this original is superseded.
                                    paused.get_or_insert_with(|| SUPERSEDED.into());
                                }
                            }
                        }
                    }
                    Err(e) => log::debug!("online: armed poll: {e}"),
                }
                // The pinned listener: player frames, dropped links (they
                // park), and late re-dials after the switch's route window.
                while let Some(event) = q.poll() {
                    match event {
                        HostNetEvent::Reliable { peer, bytes } => {
                            if let Some(route) = routes
                                .iter_mut()
                                .find(|r| r.peer() == peer && r.failure().is_none())
                            {
                                let _ = route.receive(q, &bytes, wall, live.primary());
                            }
                        }
                        HostNetEvent::Left { peer } => {
                            if let Some(route) = routes.iter_mut().find(|r| r.peer() == peer) {
                                route.link_dropped(wall, live);
                            }
                        }
                        HostNetEvent::Joined { peer, .. } => {
                            match live.attach_route(q, peer, &admission) {
                                Ok(route) => {
                                    log::info!(
                                        "online: a late re-dial attached (player {})",
                                        route.player()
                                    );
                                    routes.push(route);
                                }
                                Err(e) => {
                                    log::info!("online: a pinned connection was refused: {e}");
                                    q.disconnect(peer);
                                }
                            }
                        }
                        HostNetEvent::Lossy { .. } => {}
                    }
                }
                for route in routes.iter_mut().filter(|r| r.failure().is_none()) {
                    match route.poll(q, wall, live.primary()) {
                        Ok(_) if route.drained() => {}
                        Ok(_) => {
                            if let Err(e) = route.flush(q, wall) {
                                log::debug!("online: route flush: {e}");
                            }
                        }
                        Err(e) => log::debug!("online: route poll: {e}"),
                    }
                }
            });
        }
        // The own seat applies what this frame published and acknowledges it.
        if let Some(own) = room.own.as_mut() {
            let polled = own.poll(&mut self.me, room.live.primary(), now, wall);
            for received in polled.received {
                evs.extend(received.events);
            }
            if let Some(e) = polled.error {
                log::warn!("online: own seat poll: {e}");
            }
        }
        // One batch at the armed game time (it resumes at the frozen image's
        // time); after a hitch, back-to-back batches of at most 50 ms. The
        // security time is the real monotonic clock, never the held game
        // time: the same clock the native host stamped its security times
        // on before the freeze, so the first armed batch carries the whole
        // freeze and every deadline that fell inside it fires there.
        if room.paused.is_none() && room.live.failure().is_none() && !room.live.has_pending() {
            let committed = room.live.primary().receipt().logical_ms;
            let time = BatchTime::toward(committed, game, security);
            let ops = std::mem::take(&mut room.ops);
            let HostRoom {
                live, routes, own, ..
            } = &mut *room;
            let mut queues: Vec<&PlayerQueue> = routes.iter().map(|r| r.queue()).collect();
            if let Some(o) = own.as_ref() {
                queues.push(o.queue());
            }
            let staged = live.stage(time, &queues, &BTreeMap::new(), |h, _| {
                apply_ops(&ops, h, time.logical_ms);
                Ok(())
            });
            drop(queues);
            match staged {
                // The batch leaves in this frame, not at the next poll.
                Ok(true) => {
                    if let Err(e) = live.flush() {
                        log::debug!("online: flush: {e}");
                    }
                }
                Ok(false) => room.ops = ops,
                Err(e) => {
                    log::debug!("online: stage: {e}");
                    room.ops = ops;
                }
            }
        }
        if let Some(e) = room.live.failure().cloned() {
            if room.paused.is_none() {
                log::warn!("online: the armed room paused: {e}");
            }
            room.paused.get_or_insert_with(|| paused_reason(&e));
        }
        // A latched pause is the reason first. The soft backup-lost and
        // behind pauses are read afresh every frame and clear by themselves
        // once the standby answers again and the commits catch up; the room
        // keeps polling and staging meanwhile.
        let behind = room.paused.is_none() && room.live.paused().is_none() && room.live.behind();
        match (behind, room.behind) {
            (true, None) => {
                let authority = room.live.authority();
                let starting = matches!(authority.phase(), twang_session::HostPhase::Countdown | twang_session::HostPhase::Playing)
                    && authority.match_state().is_some_and(|m| m.elapsed_ms < START_WAIT_MS);
                let committed = room.live.primary().receipt();
                log::info!(
                    "online: the armed room waits for the backup (game time {now}, last commit {} at {}{})",
                    committed.index,
                    committed.logical_ms,
                    if starting { ", at the start of play" } else { "" }
                );
                room.behind = Some((wall, starting));
            }
            (false, Some((since, _))) => {
                log::info!("online: the backup caught up after {} ms", wall.saturating_sub(since));
                room.behind = None;
            }
            _ => {}
        }
        self.mig.state = match (&room.paused, room.live.paused()) {
            (Some(reason), _) => MigrationState::Paused {
                reason: reason.clone(),
            },
            (None, Some(e)) => MigrationState::Paused {
                reason: paused_reason(&e),
            },
            (None, None) if behind => MigrationState::Paused {
                reason: if room.behind.is_some_and(|(_, starting)| starting) { STARTING } else { BEHIND }.into(),
            },
            (None, None) => MigrationState::Armed {
                unprotected: room.unprotected.clone(),
            },
        };
        MigrationRole::HostArmed(room)
    }
}

#[cfg(test)]
mod tests {
    //! The app wiring on real QUIC loopback: three phones (the phone host,
    //! the standby phone and a client) arm over the room's messages, play,
    //! and survive a host that is killed (never advanced again, nothing
    //! closed).

    use super::*;
    use crate::online::host_link::{HostLink, BT_LOCKED};
    use crate::online::persona::{unix_now, APP_ID};
    use crate::platform::ble::{BleAdvert, NoBle};
    use decented_net::RoomInfo;
    use std::time::Duration;
    use twang_core::Tunables;
    use twang_session::PeerPersona;

    /// A runtime identity with a My Signet approval for Twang.
    fn approved() -> Identity {
        let persona = nostr::Keys::generate();
        let runtime = Identity::ephemeral();
        let event = decented_signet::attestation::unsigned_attestation(
            APP_ID,
            &persona.public_key(),
            &nostr::PublicKey::from_byte_array(runtime.pubkey().to_bytes()),
            unix_now(),
        )
        .sign_with_keys(&persona)
        .unwrap();
        runtime.with_attestation(serde_json::to_string(&event).unwrap())
    }

    /// An off-grid room: LAN only, so arming is possible.
    fn lan_cfg() -> NetConfig {
        NetConfig::new(
            std::env::temp_dir().join(format!("twang-app-armed-{}", std::process::id())),
            APP_ID,
        )
        .lan_only()
    }

    fn setup(cfg: &NetConfig, id: &Identity) -> ArmingSetup {
        ArmingSetup {
            cfg: cfg.clone(),
            identity: id.clone(),
            background: BackgroundSlot::default(),
        }
    }

    fn is_armed(s: &MigrationState) -> bool {
        matches!(s, MigrationState::Armed { unprotected } if unprotected.is_empty())
    }

    fn after_takeover(s: &MigrationState) -> bool {
        matches!(
            s,
            MigrationState::Resumed | MigrationState::UnprotectedAfterTakeover
        )
    }

    /// The phones (each with its install's background slot), the states each
    /// showed in order (no repeats) and the session ends told to its screens.
    struct Room {
        phones: Vec<OnlineMatch>,
        slots: Vec<BackgroundSlot>,
        seen: Vec<Vec<MigrationState>>,
        told: Vec<Vec<String>>,
        /// Every session event each phone's frames surfaced.
        events: Vec<Vec<SessionEvent>>,
        link: HostLink,
        /// The phone host's clock when it runs on [`HostClock`].
        host_clock: Option<HostClock>,
        /// Held for the room's life, and dropped last (after the phones).
        _one_room: std::sync::MutexGuard<'static, ()>,
    }

    /// One armed room at a time. Each room drives three phones on one test
    /// thread against the product's real-time thresholds; rooms running side
    /// by side on a loaded machine starve each other into real pauses and
    /// promotions. A test that panics poisons nothing: the next room takes
    /// the lock regardless.
    static ONE_ROOM: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Every [`Room::run`] budget (and the room's opening) is scaled by this;
    /// [`Room::run_within`] is not.
    /// Those budgets only bound how long a test waits for something that
    /// should happen; one test thread drives all three phones, and a loaded
    /// machine (the whole suite on every core) can starve it for a while.
    const BUDGET_SCALE: u64 = 4;

    /// The phone host's session clock as a time seam: real elapsed time
    /// plus `extra`, which a test bumps to stretch a freeze without the
    /// coordinators' windows (on the runner clock) seeing it.
    #[derive(Clone)]
    struct HostClock {
        ms: Arc<std::sync::atomic::AtomicU64>,
        start: Instant,
        extra: Arc<std::sync::atomic::AtomicU64>,
    }

    impl HostClock {
        fn new() -> HostClock {
            HostClock {
                ms: Arc::new(std::sync::atomic::AtomicU64::new(1)),
                start: Instant::now(),
                extra: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            }
        }

        fn sync(&self) {
            use std::sync::atomic::Ordering::Relaxed;
            let now = self.start.elapsed().as_millis() as u64 + 1 + self.extra.load(Relaxed);
            self.ms.fetch_max(now, Relaxed);
        }

        fn skip(&self, ms: u64) {
            self.extra
                .fetch_add(ms, std::sync::atomic::Ordering::Relaxed);
            self.sync();
        }
    }

    impl Room {
        fn note(&mut self) {
            self.seen.resize(self.phones.len(), Vec::new());
            for (seen, p) in self.seen.iter_mut().zip(&self.phones) {
                let s = p.migration_state();
                if seen.last() != Some(&s) {
                    seen.push(s);
                }
            }
        }

        /// Advance the phones that are alive, one frame each (and every
        /// install's background slot), until `cond`. The budget is scaled
        /// by [`BUDGET_SCALE`]: it only bounds the wait.
        fn run(
            &mut self,
            alive: &[bool],
            secs: u64,
            what: &str,
            cond: impl FnMut(&[OnlineMatch]) -> bool,
        ) {
            self.run_within(alive, secs * BUDGET_SCALE, what, cond);
        }

        /// [`Room::run`] with an unscaled budget, for a wait whose budget
        /// is the test's only upper bound on a product deadline.
        fn run_within(
            &mut self,
            alive: &[bool],
            secs: u64,
            what: &str,
            mut cond: impl FnMut(&[OnlineMatch]) -> bool,
        ) {
            let t = Instant::now();
            self.told.resize(self.phones.len(), Vec::new());
            self.events.resize(self.phones.len(), Vec::new());
            loop {
                self.note();
                if cond(&self.phones) {
                    return;
                }
                if let Some(c) = &self.host_clock {
                    c.sync();
                }
                for i in 0..self.phones.len() {
                    if alive.get(i).copied().unwrap_or(false) {
                        self.advance_phone(i);
                    }
                }
                for s in &self.slots {
                    s.pump();
                }
                assert!(
                    t.elapsed() < Duration::from_secs(secs),
                    "timed out ({secs} s) waiting for: {what}; states {:?}; ended {:?}",
                    self.phones
                        .iter()
                        .map(|p| p.migration_state())
                        .collect::<Vec<_>>(),
                    self.phones
                        .iter()
                        .map(|p| p.migration_ended().map(str::to_owned))
                        .collect::<Vec<_>>()
                );
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        /// One frame of phone `i`, recording what it surfaced.
        fn advance_phone(&mut self, i: usize) {
            self.told.resize(self.phones.len(), Vec::new());
            self.events.resize(self.phones.len(), Vec::new());
            for e in self.phones[i].advance(0.0) {
                if let SessionEvent::Disconnected(reason) = &e {
                    self.told[i].push(reason.clone());
                }
                self.events[i].push(e);
            }
        }

        /// Every phone alive, for `span` of real time, at a phone's frame
        /// rate: one frame each per `frame`, the host first and the others
        /// half a frame later (two phones' frames fall at independent
        /// phases). `each` sees the phones after every host frame.
        fn run_paced(
            &mut self,
            frame: Duration,
            span: Duration,
            mut each: impl FnMut(&[OnlineMatch]),
        ) {
            let start = Instant::now();
            let mut next = start;
            while start.elapsed() < span {
                self.note();
                if let Some(c) = &self.host_clock {
                    c.sync();
                }
                self.advance_phone(0);
                each(&self.phones);
                std::thread::sleep((next + frame / 2).saturating_duration_since(Instant::now()));
                for i in 1..self.phones.len() {
                    self.advance_phone(i);
                }
                for s in &self.slots {
                    s.pump();
                }
                // A late frame delays the next one; frames never bunch up.
                next = (next + frame).max(Instant::now());
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
            }
        }

        fn in_order(&self, i: usize, want: &[fn(&MigrationState) -> bool]) -> bool {
            let mut it = self.seen[i].iter();
            want.iter().all(|w| it.any(w))
        }
    }

    /// The phone host (0), "Backup" (1) and "Other" (2), every one seated in
    /// an off-grid room on real QUIC loopback, joined as Nearby players are.
    fn seated_room() -> Room {
        seated_room_on(None, false)
    }

    /// [`seated_room`], the phone host on `host_clock` when given; the
    /// joiners join by LAN address and token alone (no room code) when
    /// `by_address`.
    fn seated_room_on(host_clock: Option<HostClock>, by_address: bool) -> Room {
        seated_with_rules(host_clock, by_address, Tunables::default())
    }

    fn seated_with_rules(host_clock: Option<HostClock>, by_address: bool, rules: Tunables) -> Room {
        let one_room = ONE_ROOM.lock().unwrap_or_else(|e| e.into_inner());
        // The host clock starts with the room: the wait for the lock is not
        // session time.
        let host_clock = host_clock.map(|c| HostClock {
            start: Instant::now(),
            ..c
        });
        let cfg = lan_cfg();
        let host_id = approved();
        let handle = decented_net::host(
            &cfg,
            &host_id,
            RoomInfo {
                name: "Armed".into(),
                max_players: 8,
            },
        );
        let link = HostLink::new(handle);
        let own = PeerPersona {
            pubkey: host_id.pubkey().to_bytes(),
            attestation: host_id.attestation().map(str::to_owned),
            inbox_relays: vec![],
        };
        let mut host = match &host_clock {
            None => OnlineMatch::host(
                link.clone(),
                own,
                host_id.keys(),
                "Armed",
                "Host",
                Style::palette(0),
                rules,
            ),
            Some(c) => OnlineMatch::host_on(
                Clock::Manual(c.ms.clone()),
                Box::new(link.clone()),
                Some(link.clone()),
                super::super::HostPersonas {
                    own: Some(own),
                    require: true,
                    nearby_guests: true,
                },
                Some(host_id.keys()),
                "Armed",
                "Host",
                Style::palette(0),
                rules,
            ),
        };
        let host_setup = setup(&cfg, &host_id);
        let mut slots = vec![host_setup.background.clone()];
        host.enable_migration(host_setup);
        let t = Instant::now();
        while !link.is_ready() {
            if let Some(c) = &host_clock {
                c.sync();
            }
            let _ = host.advance(0.0);
            assert!(
                t.elapsed() < Duration::from_secs(10 * BUDGET_SCALE),
                "the room never opened: {:?}",
                link.failure()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        let addr = SocketAddr::from(([127, 0, 0, 1], link.local_addr().unwrap().port()));
        let (token, code) = (link.lan_token().unwrap(), link.code().unwrap());
        let mut join = |name: &str, colour: u8| {
            let id = approved();
            let s = setup(&cfg, &id);
            slots.push(s.background.clone());
            let quic = QuicClient::new(decented_net::join_addr(&cfg, &id, addr, &token));
            OnlineMatch::join_quic(
                quic,
                name,
                Style::palette(colour),
                id.keys(),
                s,
                (!by_address).then_some(code.as_str()),
                Some((addr, token.clone())),
            )
        };
        let phones = vec![host, join("Backup", 1), join("Other", 2)];
        let mut room = Room {
            phones,
            slots,
            seen: Vec::new(),
            told: Vec::new(),
            events: Vec::new(),
            link,
            host_clock,
            _one_room: one_room,
        };
        let all = [true, true, true];
        room.run(&all, 15, "both joiners asked to confirm the host", |p| {
            p[1..]
                .iter()
                .all(|c| matches!(c.me().phase(), ClientPhase::ConfirmHost(_)))
        });
        for c in &mut room.phones[1..] {
            c.client_command(|client| client.confirm_host());
        }
        room.run(&all, 15, "everyone seated", |p| {
            p[0].lobby().is_some_and(|l| l.players.len() == 3)
                && p[1..].iter().all(|c| {
                    matches!(c.me().phase(), ClientPhase::Lobby) && c.me().my_slot().is_some()
                })
        });
        room
    }

    fn slot_of(m: &OnlineMatch, name: &str) -> Slot {
        m.lobby()
            .unwrap()
            .players
            .iter()
            .find(|p| p.name == name)
            .unwrap()
            .slot
    }

    /// [`seated_room`] armed: the host chooses "Backup", its person says yes,
    /// and every phone reads `Armed`.
    fn armed_room() -> Room {
        arm_seated(seated_room())
    }

    fn arm_seated(mut room: Room) -> Room {
        let all = [true, true, true];
        let seat = slot_of(&room.phones[0], "Backup");
        room.phones[0].choose_backup(seat);
        assert_eq!(room.phones[0].migration_state(), MigrationState::Asking);
        assert!(
            room.link.bluetooth_locked(),
            "the Bluetooth door shuts while arming"
        );
        room.run(&all, 10, "the backup is asked", |p| {
            p[1].migration_state() == MigrationState::ConsentRequested
        });
        room.phones[1].answer_consent(true);
        room.run(&all, 30, "every phone armed", |p| {
            p.iter().all(|x| is_armed(&x.migration_state()))
        });
        assert!(
            room.phones[0].is_host() && room.phones[0].authority().is_some(),
            "the armed host keeps its room"
        );
        room
    }

    /// Real QUIC clients and host images. Stage only legal room settings
    /// and human inputs so a single fast delivery can exercise the grant.
    #[test]
    #[ignore = "bounded three-phone loopback with real clocks"]
    fn armed_ghost_surplus_crossing_survives_takeover() {
        let t = Tunables {
            min_ball_speed: 3.2,
            base_ball_speed: 3.2,
            max_ball_speed: 3.2,
            respawn_speed: 3.2,
            max_width: 1.1,
            bumper_radius: 0.12,
            wells_per_window_min: 0,
            wells_per_window_max: 0,
            hole_life: 0.0,
            ..Tunables::default()
        };
        let mut room = arm_seated(seated_with_rules(None, false, t));
        let all = [true; 3];
        // Only the original host leaves its field undefended.
        for p in &mut room.phones[1..] {
            p.set_touches(&[Vec2::new(0.02, 0.14), Vec2::new(0.98, 0.14)]);
        }
        assert_eq!(room.phones[0].start(), Ok(()));
        room.run_within(&all, 45, "host eliminated, both survivors still playing", |p| {
            p[0].me().is_ghost() && p.iter().all(|m| is_armed(&m.migration_state()))
        });
        let ghost = room.phones[0].me().my_slot().unwrap();
        let check = |p: &[OnlineMatch]| {
            for (i, m) in p.iter().enumerate() {
                assert!(is_armed(&m.migration_state()), "seat {i}: {:?}", m.migration_state());
                assert!(matches!(m.me().phase(), ClientPhase::Playing));
                assert_eq!(m.me().is_ghost(), i == 0);
                assert!(m.migration_ended().is_none());
            }
        };
        let times = |p: &[OnlineMatch]| [1, 2].map(|i| p[i].me().sim().unwrap().time());
        let mut shot = None;
        // Time one tap ahead of a visible returned ball. The chunks fly on the
        // way it was going, and from a high central asteroid some of them have a
        // clear path over the dividing line.
        room.run_within(&all, 20, "rising ball near the centre", |p| {
            check(p);
            for i in [1, 2] {
                for b in p[i].me().sim().unwrap().balls() {
                    if b.vel.y > 1.0 && (0.4..1.0).contains(&b.pos.y) && b.vel.length() > 3.05 {
                        let x = b.pos.x + b.vel.x * ((1.55 - b.pos.y) / b.vel.y);
                        if (0.32..=0.68).contains(&x) {
                            shot = Some((i, Vec2::new(x, 1.55)));
                            return true;
                        }
                    }
                }
            }
            false
        });
        let (i, pos) = shot.unwrap();
        let j = 3 - i;
        let slot = room.phones[i].me().my_slot().unwrap();
        let now = room.phones[0].now();
        let before = times(&room.phones);
        room.phones[0].client_command(move |c| {
            assert!(c.set_ghost_target(slot));
            assert!(c.place_bumper(pos, now));
        });
        let mut burst = false;
        let mut received = false;
        room.run_within(&all, 5, "grant, surplus burst and crossing", |p| {
            check(p);
            let field = p[i].me().sim().unwrap();
            if !burst && field.rock_bursts().iter().any(|b| b.0 == pos && b.1 == 5) {
                burst = true;
                eprintln!("five fragments on phone {i}");
            }
            if !received && p[j].me().sim().unwrap().shard_warnings().next().is_some() {
                received = true;
                eprintln!("arrival on phone {j}");
            }
            burst && received
        });
        let placements = room.events[i].iter().filter(|e| {
            matches!(e, SessionEvent::BumperPlaced { by } if *by == ghost)
        }).count();
        assert_eq!(placements, 1);
        eprintln!("one grant from {ghost:?} on phone {i} at {pos:?}");
        let crossed = times(&room.phones);
        room.run_within(&all, 5, "armed play after delivery", |p| {
            check(p);
            let t = times(p);
            (0..2).all(|k| t[k] > crossed[k] + 0.5 && t[k] > before[k])
        });
        eprintln!("both fields advanced {before:?} -> {crossed:?} -> {:?}", times(&room.phones));
        // Kill the original host exactly as in the existing takeover test.
        let alive = [false, true, true];
        room.run(&alive, 15, "both survivors resumed", |p| {
            p[1..].iter().all(|m| after_takeover(&m.migration_state()))
        });
        assert!(room.phones[1].is_host());
        assert_eq!(room.phones[1].authority().unwrap().human_count(), 2);
        let resumed = times(&room.phones);
        room.run_within(&alive, 5, "both resumed fields advance", |p| {
            for m in &p[1..] {
                assert!(after_takeover(&m.migration_state()));
                assert!(m.migration_ended().is_none() && !m.me().is_ghost());
                assert!(matches!(m.me().phase(), ClientPhase::Playing));
            }
            let t = times(p);
            (0..2).all(|k| t[k] > resumed[k] + 0.5)
        });
        assert!(room.told[1..].iter().all(Vec::is_empty));
        eprintln!("both resumed {resumed:?} -> {:?}", times(&room.phones));
    }

    /// [`armed_room`] in a match: every phone played by its bot, all playing.
    fn playing_armed_room() -> Room {
        let mut room = armed_room();
        for p in &mut room.phones {
            p.set_autopilot(true);
        }
        assert_eq!(room.phones[0].start(), Ok(()), "queued for the next batch");
        room.run(&[true, true, true], 15, "everyone playing", |p| {
            p.iter()
                .all(|x| matches!(x.me().phase(), ClientPhase::Playing))
        });
        room
    }

    /// The app-level takeover. A phone host, the standby phone and a client
    /// arm over the room's messages and play a match through the armed
    /// commits; the Bluetooth door stays shut. The host is killed (never
    /// advanced again, nothing closed): the standby promotes on its watch,
    /// the client recovers and resumes on the same room code, and the
    /// promoted phone hosts with its own seat while the killed host's player
    /// departs. Then the new host dies too: the client's session ends with
    /// the documented reason, told to its screens once.
    #[test]
    fn an_app_host_standby_and_client_arm_play_and_survive_a_killed_host() {
        let mut room = armed_room();
        let all = [true, true, true];
        // The Bluetooth door stays shut while armed: it will not open.
        let cfg = lan_cfg();
        let (_radio, rx) = decented_net::virtual_link_queue(4);
        let bt = decented_net::host_virtual(
            &cfg,
            &approved(),
            RoomInfo {
                name: "BLE".into(),
                max_players: 8,
            },
            rx,
        );
        assert_eq!(
            room.link
                .start_bluetooth(bt, Arc::new(NoBle), BleAdvert::new([1, 2, 3, 4], 0)),
            Err(BT_LOCKED.to_string())
        );
        assert!(
            room.phones[0].add_bot().is_err(),
            "an armed room seats nobody new"
        );

        // A match through the armed commits, every phone played by its bot.
        for p in &mut room.phones {
            p.set_autopilot(true);
        }
        assert_eq!(room.phones[0].start(), Ok(()), "queued for the next batch");
        room.run(&all, 15, "everyone playing", |p| {
            p.iter()
                .all(|x| matches!(x.me().phase(), ClientPhase::Playing))
        });
        let t = Instant::now();
        room.run(&all, 10, "a moment of play", |_| {
            t.elapsed() > Duration::from_millis(1500)
        });
        // A loaded machine can leave the host's soft behind pause open for a
        // while (commits stall for 100 ms or more), so wait for it to clear
        // rather than sampling one frame.
        room.run(&all, 15, "every phone armed after a moment of play", |p| {
            p.iter().all(|x| is_armed(&x.migration_state()))
        });
        assert!(room.link.bluetooth_locked());

        // Kill the host: it is never advanced again and closes nothing.
        let killed = Instant::now();
        let alive = [false, true, true];
        room.run(&alive, 15, "both survivors resumed", |p| {
            after_takeover(&p[1].migration_state()) && after_takeover(&p[2].migration_state())
        });
        let resumed_ms = killed.elapsed().as_millis();
        assert!(room.phones[1].is_host(), "the promoted phone hosts");
        assert!(
            room.phones[1].migration_ended().is_none()
                && room.phones[2].migration_ended().is_none()
        );
        assert_eq!(
            room.phones[1].authority().unwrap().human_count(),
            2,
            "the killed host's player departed"
        );
        assert!(
            room.phones[1].me().my_slot().is_some(),
            "the promoted phone keeps its seat"
        );
        // The successor commits on: its game time moves.
        let before = room.phones[1].authority().unwrap().lobby().players.len();
        let t = Instant::now();
        room.run(&alive, 10, "play goes on", |_| {
            t.elapsed() > Duration::from_secs(1)
        });
        assert!(
            room.phones[1..]
                .iter()
                .all(|p| p.migration_ended().is_none()),
            "{:?} {:?}",
            room.phones[1].migration_ended(),
            room.phones[2].migration_ended()
        );
        assert_eq!(
            room.phones[1].authority().map(|a| a.lobby().players.len()),
            Some(before)
        );
        assert!(
            room.phones[1..]
                .iter()
                .all(|p| after_takeover(&p.migration_state())),
            "{:?}",
            room.phones
                .iter()
                .map(|p| p.migration_state())
                .collect::<Vec<_>>()
        );
        assert!(
            room.in_order(
                0,
                &[
                    |s| *s == MigrationState::Asking,
                    |s| *s == MigrationState::Arming,
                    is_armed
                ]
            ),
            "host {:?}",
            room.seen[0]
        );
        assert!(
            room.in_order(
                1,
                &[
                    |s| *s == MigrationState::ConsentRequested,
                    |s| *s == MigrationState::Arming,
                    is_armed,
                    |s| *s == MigrationState::Recovering,
                    after_takeover
                ]
            ),
            "standby {:?}",
            room.seen[1]
        );
        assert!(
            room.in_order(
                2,
                &[
                    |s| *s == MigrationState::Arming,
                    is_armed,
                    |s| *s == MigrationState::Recovering,
                    after_takeover
                ]
            ),
            "client {:?}",
            room.seen[2]
        );
        println!(
            "APP TAKEOVER resumed_after_kill_ms={resumed_ms} states={:?}",
            room.seen
        );

        // A second host failure is not taken over: the session ends.
        let alive = [false, false, true];
        room.run(&alive, 15, "the client's session ends", |p| {
            p[2].migration_ended().is_some()
        });
        assert_eq!(room.phones[2].migration_ended(), Some(SECOND_FAILURE));
        room.run(&alive, 2, "the end reaches the screens", |_| true);
        let _ = room.phones[2].advance(0.0);
        assert_eq!(
            room.told[2],
            vec![SECOND_FAILURE.to_string()],
            "told once, as a lost connection"
        );
    }

    /// The standby phone's player leaves an armed room. Its screen lets go
    /// of the match, which moves to the install's background slot: the
    /// device stays the standby while its seat parks and departs after 30 s
    /// like any human's, and the room plays on armed. Then the host is
    /// killed: the background standby promotes without a seat and the client
    /// resumes under it.
    #[test]
    fn the_standby_players_leave_keeps_the_standby_and_a_seatless_takeover_resumes_the_client() {
        let mut room = armed_room();
        let mut standby = room.phones.remove(1);
        standby.leave();
        assert!(standby.in_background(), "the standby runs on");
        drop(standby);
        assert!(room.slots[1].has_any(), "the background slot keeps it");
        let both = [true, true];
        let left = Instant::now();
        room.run_within(&both, 45, "the standby's seat departed", |p| {
            p[0].authority().is_some_and(|a| a.human_count() == 2)
        });
        let departed_ms = left.elapsed().as_millis();
        assert!(
            departed_ms >= u128::from(migration::PARKED_DEPARTURE_MS),
            "departed after {departed_ms} ms"
        );
        // The frame that brought the departure commit computed its behind
        // pause before the commit arrived, so wait for both to read armed.
        room.run(&both, 10, "both phones armed after the departure", |p| {
            is_armed(&p[0].migration_state()) && is_armed(&p[1].migration_state())
        });
        assert!(room.slots[1].has_any(), "the standby still runs");

        // Kill the host.
        let killed = Instant::now();
        room.run(&[false, true], 15, "the client resumed", |p| {
            after_takeover(&p[1].migration_state())
        });
        let resumed_ms = killed.elapsed().as_millis();
        {
            let kept = room.slots[1].0.borrow();
            let promoted = &kept[0];
            assert!(
                promoted.is_host() && promoted.in_background(),
                "the background standby hosts"
            );
            assert_eq!(
                promoted.authority().unwrap().human_count(),
                1,
                "only the client remains seated"
            );
            assert!(promoted.migration_ended().is_none());
        }
        let t = Instant::now();
        room.run(&[false, true], 10, "the room goes on", |_| {
            t.elapsed() > Duration::from_secs(1)
        });
        assert!(
            after_takeover(&room.phones[1].migration_state())
                && room.phones[1].migration_ended().is_none()
        );
        assert!(room.slots[1].has_any());
        println!("APP SEATLESS TAKEOVER seat_departed_after_ms={departed_ms} resumed_after_kill_ms={resumed_ms}");
    }

    /// The standby phone's player leaves mid-match and the host is killed
    /// 2 s later, well inside the 30 s park: the seat is still a member at C,
    /// so the background standby takes it over as its own (unplayed) seat.
    /// It was not stepped since the leave, so it is rebased to C with no
    /// clock correction (its stale last frame would read seconds behind C
    /// and Fray refuses over 250 ms, which ended the whole takeover). The
    /// client resumes and the room goes on.
    #[test]
    fn the_standby_players_leave_then_a_kill_inside_the_park_still_resumes_the_client() {
        let mut room = playing_armed_room();
        let mut standby = room.phones.remove(1);
        standby.leave();
        assert!(standby.in_background(), "the standby runs on");
        drop(standby);
        let both = [true, true];
        let left = Instant::now();
        room.run(&both, 10, "two seconds of play after the leave", |_| {
            left.elapsed() > Duration::from_secs(2)
        });
        assert_eq!(
            room.phones[0].authority().unwrap().human_count(),
            3,
            "the left seat is still parked, not departed"
        );

        room.run(&[false, true], 15, "the client resumed", |p| {
            after_takeover(&p[1].migration_state()) || p[1].migration_ended().is_some()
        });
        assert!(
            room.phones[1].migration_ended().is_none(),
            "{:?}",
            room.phones[1].migration_ended()
        );
        {
            let kept = room.slots[1].0.borrow();
            let promoted = &kept[0];
            assert!(
                promoted.is_host() && promoted.in_background(),
                "the background standby hosts"
            );
            assert!(
                promoted.me().my_slot().is_some(),
                "the promoted phone keeps its own seat"
            );
            assert!(
                promoted.migration_ended().is_none(),
                "{:?}",
                promoted.migration_ended()
            );
        }
        let t = Instant::now();
        room.run(&[false, true], 10, "the room goes on", |_| {
            t.elapsed() > Duration::from_secs(1)
        });
        assert!(
            after_takeover(&room.phones[1].migration_state())
                && room.phones[1].migration_ended().is_none()
        );
        assert!(room.slots[1].has_any());
    }

    /// Only the standby phone's own player link to the host drops; the pair
    /// link stays up and the room plays on, so that seat stops stepping. The
    /// host is killed 2 s later: the standby promotes with its seat (still a
    /// member at C), rebased with no correction, and both survivors resume.
    #[test]
    fn the_standby_players_link_drop_then_a_kill_inside_the_park_still_resumes_both() {
        let mut room = playing_armed_room();
        match &mut room.phones[1].mig.role {
            MigrationRole::Remote(side) => side.route.network_mut().close(),
            _ => panic!("the standby phone is not armed"),
        }
        let all = [true, true, true];
        room.run(
            &all,
            5,
            "the standby phone's player link lost",
            |p| matches!(&p[1].mig.role, MigrationRole::Remote(s) if s.link_lost_at.is_some()),
        );
        let dropped = Instant::now();
        room.run(&all, 10, "two seconds of play after the drop", |_| {
            dropped.elapsed() > Duration::from_secs(2)
        });
        assert!(
            room.phones[0].migration_ended().is_none() && room.phones[0].is_host(),
            "the original plays on"
        );
        assert!(
            matches!(&room.phones[1].mig.role, MigrationRole::Remote(s) if s.standby.is_some()),
            "the standby runs on"
        );

        let alive = [false, true, true];
        room.run(&alive, 15, "both survivors resumed", |p| {
            (after_takeover(&p[1].migration_state()) && after_takeover(&p[2].migration_state()))
                || p[1].migration_ended().is_some()
                || p[2].migration_ended().is_some()
        });
        assert!(
            room.phones[1].migration_ended().is_none()
                && room.phones[2].migration_ended().is_none(),
            "{:?} {:?}",
            room.phones[1].migration_ended(),
            room.phones[2].migration_ended()
        );
        assert!(room.phones[1].is_host(), "the promoted phone hosts");
        assert!(
            room.phones[1].me().my_slot().is_some(),
            "the promoted phone keeps its seat"
        );
        let t = Instant::now();
        room.run(&alive, 10, "play goes on", |_| {
            t.elapsed() > Duration::from_secs(1)
        });
        assert!(
            room.phones[1..]
                .iter()
                .all(|p| p.migration_ended().is_none() && after_takeover(&p.migration_state())),
            "{:?}",
            room.phones
                .iter()
                .map(|p| (p.migration_state(), p.migration_ended()))
                .collect::<Vec<_>>()
        );
    }

    /// The standby phone's seat stops stepping across the original's death
    /// (a long stall or a brief suspension) with no leave and no link drop,
    /// so its last frame is stale by more than Fray's 250 ms correction
    /// bound with no flag set. The refused correction falls back to the
    /// unplayed rebase instead of ending the takeover, and both survivors
    /// resume. (A stall that also stops the host committing leaves C behind
    /// every phone, the client's own correction included; that is not this
    /// case, so the seat's last frame is held stale directly.)
    #[test]
    fn a_stale_standby_seat_at_the_kill_falls_back_to_an_unplayed_rebase() {
        let mut room = playing_armed_room();
        fn hold_stale(p: &mut OnlineMatch) {
            let now = p.session_now();
            let clock = p.me().clock();
            let host = clock.offset_ms().map(|_| clock.host_now(now.saturating_sub(1_000)));
            if let MigrationRole::Remote(side) = &mut p.mig.role {
                assert!(
                    !side.seat_left && !side.played_on,
                    "no leave and no link-drop flag"
                );
                side.last_step = now.saturating_sub(1_000);
                side.last_host = host;
            }
        }
        let alive = [false, true, true];
        let killed = Instant::now();
        while killed.elapsed() < Duration::from_secs(15)
            && matches!(&room.phones[1].mig.role, MigrationRole::Remote(_))
        {
            hold_stale(&mut room.phones[1]);
            let mut once = false;
            room.run(&alive, 1, "one frame", |_| {
                std::mem::replace(&mut once, true)
            });
        }
        assert!(
            !matches!(&room.phones[1].mig.role, MigrationRole::Remote(_)),
            "the standby took over"
        );

        let alive = [false, true, true];
        room.run(&alive, 15, "both survivors resumed", |p| {
            (after_takeover(&p[1].migration_state()) && after_takeover(&p[2].migration_state()))
                || p[1].migration_ended().is_some()
                || p[2].migration_ended().is_some()
        });
        assert!(
            room.phones[1].migration_ended().is_none()
                && room.phones[2].migration_ended().is_none(),
            "{:?} {:?}",
            room.phones[1].migration_ended(),
            room.phones[2].migration_ended()
        );
        assert!(room.phones[1].is_host(), "the promoted phone hosts");
        assert!(
            room.phones[1].me().my_slot().is_some(),
            "the promoted phone keeps its seat"
        );
    }

    /// A standby that latches a fault can never promote, so the standby phone
    /// drops it at once and plays on as an ordinary unprotected client (never
    /// "waiting for the host"). Its pair link is gone, so the original
    /// latches and shows "Backup lost — the room is paused". When the host
    /// then leaves, the standby phone takes the ordinary loss path.
    #[test]
    fn a_latched_standby_stops_and_its_phone_takes_the_ordinary_loss_path() {
        let mut room = armed_room();
        let all = [true, true, true];
        {
            let live = room.phones[1].mig.standby_mut().expect("the armed standby");
            assert!(live.failure().is_none());
            // Its own listener goes: the next guard fails `Closed` and latches.
            live.pair_network_mut().0.shutdown();
        }
        room.run_within(&all, 5, "the standby phone unprotected", |p| matches!(p[1].migration_state(), MigrationState::Unprotected { reason } if reason.contains("can no longer take over")));
        assert!(
            room.phones[1].mig.standby_mut().is_none(),
            "the latched standby was dropped"
        );
        room.run(&all, 5, "the original paused as backup lost", |p| {
            p[0].migration_state()
                == MigrationState::Paused {
                    reason: BACKUP_LOST.into(),
                }
        });
        match &room.phones[0].mig.role {
            MigrationRole::HostArmed(r) => {
                assert!(r.live.failure().is_some(), "a dropped pair link latches")
            }
            _ => panic!("not armed"),
        }
        room.phones[0].leave();
        let left = Instant::now();
        room.run_within(
            &[false, true, true],
            migration::SESSION_LOST_AFTER_MS / 1000 + 3,
            "the standby phone's session ended",
            |p| p[1].migration_ended().is_some(),
        );
        assert_eq!(room.phones[1].migration_ended(), Some(LOST_HOST));
        println!(
            "APP LATCHED STANDBY ended_after_leave_ms={} states={:?}",
            left.elapsed().as_millis(),
            room.seen[1]
        );
    }

    /// A standby phone that stops running (never advanced) pauses the armed
    /// room softly: the original keeps polling, its runtime is not latched,
    /// and the screens read "Backup lost — the room is paused".
    #[test]
    fn a_silent_standby_pauses_the_armed_room_softly_as_backup_lost() {
        let mut room = armed_room();
        room.run(&[true, false, true], 5, "the original paused", |p| {
            p[0].migration_state()
                == MigrationState::Paused {
                    reason: BACKUP_LOST.into(),
                }
        });
        match &room.phones[0].mig.role {
            MigrationRole::HostArmed(r) => {
                assert!(
                    r.paused.is_none() && r.live.failure().is_none(),
                    "the soft pause latched"
                );
                assert_eq!(
                    r.live.paused(),
                    Some(Error::Invalid(migration::BACKUP_LOST))
                );
            }
            _ => panic!("not armed"),
        }
        assert!(
            room.phones[0].migration_ended().is_none()
                && room.phones[2].migration_ended().is_none(),
            "nobody is thrown out"
        );
    }

    /// The armed lobby at the 30 fps menu frame rate (`MENU_FPS`): every
    /// phone advances once per 33 ms, the backup half a frame after the
    /// host. The host sends each batch in the frame that stages it, so the
    /// backup's next frame answers and the host's next frame commits: about
    /// one commit per host frame (two frames per commit when the batch
    /// waited for the next poll), each up to 50 ms of game time. So when
    /// the frames hold 30 fps the lobby's game time keeps up with real time
    /// and the host never shows the behind pause. A loaded machine that
    /// cannot hold the frame rate checks only the commits per frame (some
    /// receipts then miss the next frame, so the bound has slack).
    #[test]
    fn an_armed_lobby_at_30_fps_commits_every_frame_and_keeps_real_time() {
        let mut room = armed_room();
        let receipt = |p: &OnlineMatch| match &p.mig.role {
            MigrationRole::HostArmed(r) => {
                let receipt = r.live.primary().receipt();
                (receipt.index, receipt.logical_ms)
            }
            _ => panic!("the host left the armed room"),
        };
        let behind =
            |p: &OnlineMatch| matches!(&p.mig.role, MigrationRole::HostArmed(r) if r.live.behind());
        let frame = Duration::from_secs_f32(1.0 / crate::render::pacing::MENU_FPS);
        // A second to settle into the paced cycle, then four measured.
        room.run_paced(frame, Duration::from_secs(1), |_| {});
        let (index, logical) = receipt(&room.phones[0]);
        let (mut frames, mut behind_frames) = (0u64, 0u64);
        let t = Instant::now();
        room.run_paced(frame, Duration::from_secs(4), |p| {
            frames += 1;
            behind_frames += u64::from(behind(&p[0]));
        });
        let wall = t.elapsed().as_millis() as u64;
        let (last, now) = receipt(&room.phones[0]);
        let (commits, game) = (last - index, now - logical);
        let held = frames * 40 >= wall;
        println!(
            "TWANG ARMED LOBBY 30 FPS wall_ms={wall} game_ms={game} host_frames={frames} commits={commits} behind_frames={behind_frames} frame_rate_held={held}"
        );
        match &room.phones[0].mig.role {
            MigrationRole::HostArmed(r) => assert!(
                r.paused.is_none() && r.live.failure().is_none(),
                "the host latched a pause: {:?}",
                room.seen[0]
            ),
            _ => panic!("the host left the armed room"),
        }
        // Waiting for the next poll caps it at one commit per two frames.
        assert!(
            commits * 100 >= frames * 60,
            "{commits} commits in {frames} host frames"
        );
        if held {
            assert_eq!(
                behind_frames, 0,
                "the host showed the behind pause in {behind_frames} of {frames} frames"
            );
            assert!(
                game * 100 >= wall * 90,
                "game time ran at {}% of real time ({game} ms in {wall} ms)",
                game * 100 / wall
            );
        }
    }

    /// The backup phone stalls (not advanced, nothing closed) for 400 ms
    /// mid-match, so the batch on the wire gets its receipt 400 ms late:
    /// past the 250 ms game/security budget. The host shows a soft pause
    /// (backup lost, and behind while its paced session time holds at the
    /// budget), never a latched one, and plays on armed by itself once the
    /// receipts come back; the backup, whose own stall the watch grace
    /// covers, does not promote.
    ///
    /// Mid-match means past [`START_WAIT_MS`] of committed play, which is
    /// what the host reads to tell the wait from the start-of-play one, so
    /// the stall waits for that rather than for wall time (on a loaded
    /// machine committed play falls behind the clock). Backup lost outranks
    /// behind, so which of the two is on screen at a given frame is a race;
    /// the host must show one of them, read behind meanwhile, and never
    /// call it the start-of-play wait (the stall begins with the host
    /// armed, so no wait from the start of play is still going on).
    #[test]
    fn a_backup_stall_past_the_skew_budget_soft_pauses_the_host_and_play_goes_on() {
        let mut room = playing_armed_room();
        let all = [true, true, true];
        let played = |p: &OnlineMatch| match &p.mig.role {
            MigrationRole::HostArmed(r) => {
                r.live.authority().match_state().map_or(0, |m| m.elapsed_ms)
            }
            _ => 0,
        };
        room.run(&all, 10, "half a second of committed play, armed", |p| {
            played(&p[0]) >= START_WAIT_MS + 200 && is_armed(&p[0].migration_state())
        });
        let committed = |p: &OnlineMatch| match &p.mig.role {
            MigrationRole::HostArmed(r) => r.live.primary().receipt().logical_ms,
            _ => 0,
        };
        let behind =
            |p: &OnlineMatch| matches!(&p.mig.role, MigrationRole::HostArmed(r) if r.live.behind());
        let before = committed(&room.phones[0]);
        let (mut host, mut behind_seen) = (Vec::new(), false);
        let t = Instant::now();
        room.run(&[true, false, true], 5, "the backup's stall", |p| {
            host.push(p[0].migration_state());
            behind_seen |= behind(&p[0]);
            t.elapsed() > Duration::from_millis(400)
        });
        room.run(&all, 10, "the host armed again", |p| {
            host.push(p[0].migration_state());
            behind_seen |= behind(&p[0]);
            is_armed(&p[0].migration_state())
        });
        assert!(behind_seen, "the host never showed the behind pause");
        // Half a second of play committed after it; a loaded machine may
        // wait for the backup again meanwhile, so it ends once armed.
        let resumed = committed(&room.phones[0]);
        // The backup's seat reads "Waiting for the host" in any frame no
        // commit reached it for 100 ms (as a loaded machine can leave it),
        // so wait for it to read armed too rather than sampling one frame;
        // a backup that promoted never reads armed again.
        room.run(&all, 10, "a moment of play, the backup armed", |p| {
            host.push(p[0].migration_state());
            committed(&p[0]) >= resumed + 500
                && is_armed(&p[0].migration_state())
                && is_armed(&p[1].migration_state())
        });
        assert!(
            host.iter().any(|s| matches!(s, MigrationState::Paused { reason } if reason == BACKUP_LOST || reason == BEHIND)),
            "the host never showed a soft pause: {host:?}"
        );
        for state in &host {
            assert!(
                !matches!(state, MigrationState::Paused { reason } if reason != BACKUP_LOST && reason != BEHIND),
                "the host paused for another reason: {state:?}"
            );
        }
        assert!(
            is_armed(&room.phones[0].migration_state()),
            "the host plays on armed: {:?} after {host:?}",
            room.phones[0].migration_state()
        );
        assert!(
            is_armed(&room.phones[1].migration_state())
                && matches!(room.phones[1].mig.role, MigrationRole::Remote(_))
                && !room.phones[1].is_host()
                && !room.seen[1]
                    .iter()
                    .any(|s| *s == MigrationState::Recovering || after_takeover(s)),
            "the backup promoted on its own stall: {:?}",
            room.seen[1]
        );
        assert!(committed(&room.phones[0]) > before, "the match moves on");
        assert!(room.phones.iter().all(|p| p.migration_ended().is_none()));
    }

    /// A backup that stalls as the match starts (as phones can while both
    /// switch to the field) holds the host before any play has committed:
    /// the host reads "Getting the backup ready…", not the mid-match
    /// "Waiting for the backup…", and plays on armed once it answers.
    #[test]
    fn a_backup_stall_at_the_start_of_play_reads_as_getting_the_backup_ready() {
        let mut room = armed_room();
        for p in &mut room.phones {
            p.set_autopilot(true);
        }
        assert_eq!(room.phones[0].start(), Ok(()), "queued for the next batch");
        room.run(&[true, true, true], 10, "the match committed as started", |p| {
            p[0].authority().is_some_and(|a| a.phase() == twang_session::HostPhase::Playing)
        });
        let mut host = Vec::new();
        let t = Instant::now();
        room.run(&[true, false, true], 5, "the backup's stall", |p| {
            host.push(p[0].migration_state());
            t.elapsed() > Duration::from_millis(400)
        });
        room.run(&[true, true, true], 15, "everyone playing", |p| {
            host.push(p[0].migration_state());
            is_armed(&p[0].migration_state())
                && p.iter().all(|x| matches!(x.me().phase(), ClientPhase::Playing))
        });
        let paused: Vec<_> = host
            .iter()
            .filter_map(|s| match s {
                MigrationState::Paused { reason } => Some(reason.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            paused.contains(&STARTING),
            "the host never read as getting the backup ready: {paused:?}"
        );
        assert!(
            paused.iter().all(|r| *r == STARTING || *r == BACKUP_LOST),
            "the start-of-play wait read otherwise: {paused:?}"
        );
    }

    /// The takeover correction bound after a soft pause. The backup phone
    /// stalls 450 ms mid-match, so the host's paced clock holds for about
    /// 200 ms. Right after the host plays on armed again it is killed. Every
    /// survivor (the client, and the standby's own seat) must still resume:
    /// each one's clock correction at the cut is within the 250 ms cap, so
    /// none is refused.
    #[test]
    fn a_host_killed_right_after_a_soft_pause_still_resumes_every_survivor() {
        soft_pause_takeover(false, Some(450), 0);
    }

    /// The takeover correction bound while play resumes after a soft pause.
    /// The backup phone stalls 450 ms mid-match; once the host plays on
    /// armed again, the room catches up to the host's held clock, and the
    /// host is killed 100-250 ms later (one fresh room per offset). Both
    /// survivors resume, each with a correction within the 250 ms cap in
    /// either sign.
    #[test]
    fn a_host_killed_while_play_resumes_after_a_soft_pause_still_resumes_every_survivor() {
        for kill_after in [100, 150, 200, 250] {
            soft_pause_takeover(false, Some(450), kill_after);
        }
    }

    /// A takeover from the armed lobby (term 0, where no client freezes):
    /// the host is killed in the lobby and both survivors resume within the
    /// cap.
    #[test]
    fn a_host_killed_in_the_armed_lobby_resumes_every_survivor() {
        soft_pause_takeover(true, None, 0);
    }

    /// After a takeover the client's host trust is the promoted standby's
    /// key (its transport proof is gone), and the presence check pins the
    /// lobby's host seat to that key. The persona check pins it to the same
    /// key: while the survivor still lists the original's seat as the host's
    /// (the controller seat does not move at promotion), that seat is pinned
    /// to the standby key, not left unpinned.
    #[test]
    fn a_survivor_pins_the_host_seat_to_the_key_its_presence_check_uses() {
        let mut room = armed_room();
        let standby = match &room.phones[1].mig.role {
            MigrationRole::Remote(side) => side.standby.as_ref().unwrap().descriptor.root.standby,
            _ => panic!("the backup holds the standby"),
        };
        let original = room.phones[2].lobby().unwrap().host_slot.unwrap();
        assert_eq!(
            room.phones[2].persona_pin(),
            room.phones[2].me().host_key().map(|k| (original, k)),
            "before the kill: the proven host key"
        );
        let alive = [false, true, true];
        let (mut handed, t) = (0, Instant::now());
        while !(after_takeover(&room.phones[1].migration_state())
            && after_takeover(&room.phones[2].migration_state()))
        {
            assert!(t.elapsed() < Duration::from_secs(15), "the survivors never resumed");
            let p = &room.phones[2];
            let host_slot = p.lobby().and_then(|l| l.host_slot);
            if p.me().host_key() == Some(standby) {
                if let Some(slot) = host_slot {
                    handed += 1;
                    assert_eq!(
                        p.persona_pin(),
                        Some((slot, standby)),
                        "a handed-off survivor pins the host seat to the standby key"
                    );
                }
            }
            let mut once = false;
            room.run(&alive, 1, "one frame", |_| std::mem::replace(&mut once, true));
        }
        assert!(handed > 0, "no frame between the handoff and the original seat's retirement");
    }

    /// As above, after the backup stalled 450 ms in the lobby (the host's
    /// clock holds there too): killed at once, and while play resumes.
    #[test]
    fn a_host_killed_in_the_lobby_after_a_soft_pause_resumes_every_survivor() {
        for kill_after in [0, 150, 250] {
            soft_pause_takeover(true, Some(450), kill_after);
        }
    }

    /// An armed room (playing unless `lobby`), the backup stalled for
    /// `stall` ms (if any), then the host killed `kill_after` ms after it
    /// plays on armed again. Every survivor must resume, and each cut's
    /// clock correction must be accepted and within 250 ms.
    fn soft_pause_takeover(lobby: bool, stall: Option<u64>, kill_after: u64) {
        let mut room = if lobby {
            armed_room()
        } else {
            playing_armed_room()
        };
        let all = [true, true, true];
        // In play, the stall begins mid-match from an armed host: past
        // [`START_WAIT_MS`] of committed play, not wall time (on a loaded
        // machine committed play falls behind the clock, and a stall in the
        // start-of-play wait is another scenario).
        let mid_match = |p: &OnlineMatch| match &p.mig.role {
            MigrationRole::HostArmed(r) => {
                r.live.authority().match_state().map_or(0, |m| m.elapsed_ms)
                    >= START_WAIT_MS + 200
                    && is_armed(&p.migration_state())
            }
            _ => false,
        };
        let t = Instant::now();
        room.run(&all, 5, "clocks synced", |p| {
            t.elapsed() > Duration::from_millis(500)
                && p.iter().all(|x| x.me().clock().offset_ms().is_some())
                && (lobby || mid_match(&p[0]))
        });
        if let Some(stall) = stall {
            let t = Instant::now();
            room.run(&[true, false, true], 5, "the backup's stall", |_| {
                t.elapsed() > Duration::from_millis(stall)
            });
            room.run(&all, 10, "the host armed again", |p| {
                is_armed(&p[0].migration_state())
            });
        }
        let t = Instant::now();
        room.run(&all, 5, "play resumed", |_| {
            t.elapsed() >= Duration::from_millis(kill_after)
        });
        CUTS.with(|c| c.borrow_mut().clear());
        // Killed: never advanced again, nothing closed.
        let alive = [false, true, true];
        room.run(&alive, 15, "both survivors resumed", |p| {
            let ended = p[1..]
                .iter()
                .map(|x| x.migration_ended().map(str::to_owned))
                .collect::<Vec<_>>();
            assert!(
                ended.iter().all(Option::is_none),
                "a survivor ended (lobby {lobby}, stall {stall:?}, killed {kill_after} ms after play resumed): {ended:?}; cuts {:?}",
                CUTS.with(|c| c.borrow().clone())
            );
            after_takeover(&p[1].migration_state()) && after_takeover(&p[2].migration_state())
        });
        let cuts = CUTS.with(|c| c.borrow().clone());
        println!(
            "APP TAKEOVER CUT lobby={lobby} stall_ms={stall:?} kill_after_ms={kill_after} cuts={cuts:?}"
        );
        assert!(room.phones[1..]
            .iter()
            .all(|p| p.migration_ended().is_none()));
        for who in ["client", "own seat"] {
            assert!(
                cuts.iter()
                    .any(|(w, d, ok)| *w == who && *ok && d.unsigned_abs() <= 250),
                "no accepted {who} cut within 250 ms (lobby {lobby}, stall {stall:?}, killed {kill_after} ms after play resumed): {cuts:?}"
            );
        }
    }

    /// The own seat is cut at the host time its last stepped frame recorded,
    /// not at that frame's local time read through the clock as it stands at
    /// the barrier: the seat keeps running a client frame for each output it
    /// receives while frozen (a sync round completing, the lead bound), so
    /// its clock can move after its last step. Here it moves a second ahead,
    /// which read at the frozen time Fray would refuse.
    #[test]
    fn the_own_seat_cut_uses_the_host_time_its_last_step_recorded() {
        let cuts = own_seat_clock_moved_while_frozen(false);
        assert!(
            cuts.iter()
                .any(|(w, d, ok)| *w == "own seat" && *ok && d.unsigned_abs() <= 250),
            "no accepted own seat cut within 250 ms: {cuts:?}"
        );
    }

    /// As above, for a last stepped frame that ran unsynced (no host time
    /// recorded): the seat confirms exactly 0, however its clock moved since.
    #[test]
    fn an_own_seat_last_stepped_unsynced_confirms_no_correction() {
        let cuts = own_seat_clock_moved_while_frozen(true);
        assert!(
            cuts.iter()
                .any(|(w, d, ok)| *w == "own seat" && *ok && *d == 0),
            "no accepted own seat cut of 0: {cuts:?}"
        );
    }

    /// A playing armed room whose host is killed. Once the standby phone's
    /// own seat freezes (its last stepped frame is behind it), its clock is
    /// moved one second ahead, as a frame received while frozen can move it;
    /// with `unsynced` its last stepped frame is held as one that recorded no
    /// host time. Both survivors must resume; returns the takeover cuts.
    fn own_seat_clock_moved_while_frozen(unsynced: bool) -> Vec<(&'static str, i64, bool)> {
        let mut room = playing_armed_room();
        let all = [true, true, true];
        let t = Instant::now();
        room.run(&all, 5, "clocks synced", |p| {
            t.elapsed() > Duration::from_millis(500)
                && p.iter().all(|x| x.me().clock().offset_ms().is_some())
        });
        CUTS.with(|c| c.borrow_mut().clear());
        // Killed: never advanced again, nothing closed.
        let alive = [false, true, true];
        let (mut moved, mut frozen_frames) = (false, 0);
        let killed = Instant::now();
        while killed.elapsed() < Duration::from_secs(15)
            && matches!(&room.phones[1].mig.role, MigrationRole::Remote(_))
        {
            let p = &mut room.phones[1];
            let now = p.session_now();
            if let MigrationRole::Remote(side) = &mut p.mig.role {
                if side.route.frozen_at().is_some() {
                    frozen_frames += 1;
                    if unsynced {
                        side.last_host = None;
                    }
                    if !moved {
                        let host = p.me.clock().host_now(now) + 1_000;
                        assert_eq!(p.me.migration_bound_clock(now, host, host), 1_000);
                        moved = true;
                    }
                }
            }
            let mut once = false;
            room.run(&alive, 1, "one frame", |_| {
                std::mem::replace(&mut once, true)
            });
        }
        assert!(
            moved,
            "the standby phone's own seat never froze before it took over"
        );
        room.run(&alive, 15, "both survivors resumed", |p| {
            (after_takeover(&p[1].migration_state()) && after_takeover(&p[2].migration_state()))
                || p[1].migration_ended().is_some()
                || p[2].migration_ended().is_some()
        });
        assert!(
            room.phones[1..]
                .iter()
                .all(|p| p.migration_ended().is_none()),
            "a survivor ended"
        );
        let cuts = CUTS.with(|c| c.borrow().clone());
        println!(
            "APP OWN SEAT CUT unsynced={unsynced} frozen_frames={frozen_frames} cuts={cuts:?}"
        );
        cuts
    }

    /// The standby promotes while the original still runs: the host phone
    /// stalls (not advanced, nothing closed) past the standby's watch on a
    /// still-live pair link, and the standby's promotion takes real time (as
    /// on a phone). The signed `Promote` must still reach the original: once
    /// it runs again it pauses as superseded instead of hosting on unaware.
    #[test]
    fn a_standby_promoting_on_a_live_original_tells_it_and_it_stands_down() {
        let mut room = playing_armed_room();
        let all = [true, true, true];
        PROMOTE_DELAY_MS.with(|d| d.set(3));
        room.run(&[false, true, true], 10, "the standby promoted", |p| {
            p[1].migration_state() == MigrationState::Recovering
        });
        PROMOTE_DELAY_MS.with(|d| d.set(0));
        room.run(&all, 5, "the original superseded", |p| {
            p[0].migration_state()
                == MigrationState::Paused {
                    reason: SUPERSEDED.into(),
                }
        });
        assert!(
            room.phones[0].migration_ended().is_none(),
            "the original is not thrown out"
        );
    }

    /// The promoted phone's own seat keeps raising its session events under
    /// the successor, as it did as the original's client: the lobby change a
    /// kick commits reaches the screens of the phone that now hosts.
    #[test]
    fn the_promoted_phone_keeps_surfacing_its_session_events_after_the_takeover() {
        let mut room = armed_room();
        let alive = [false, true, true];
        room.run(&alive, 15, "both survivors resumed", |p| {
            after_takeover(&p[1].migration_state()) && after_takeover(&p[2].migration_state())
        });
        room.events[1].clear();
        let other = slot_of(&room.phones[1], "Other");
        room.phones[1].kick(other);
        let t = Instant::now();
        while !room.events[1].contains(&SessionEvent::LobbyChanged) {
            assert!(
                t.elapsed() < Duration::from_secs(10),
                "the promoted phone surfaced no lobby change: {:?}",
                room.events[1]
            );
            let t = Instant::now();
            room.run(&alive, 5, "a moment", |_| {
                t.elapsed() > Duration::from_millis(100)
            });
        }
    }

    /// Decision 6: a promoted backup hosts through the armed route only. Its
    /// match stays `Role::Joiner` with no `HostLink`, so there is no
    /// Bluetooth door to open (`start_bluetooth_host` needs `link()`).
    #[test]
    fn a_promoted_backup_has_no_host_link_and_so_no_bluetooth_door() {
        let mut room = armed_room();
        let alive = [false, true, true];
        room.run(&alive, 15, "both survivors resumed", |p| {
            after_takeover(&p[1].migration_state()) && after_takeover(&p[2].migration_state())
        });
        let promoted = &room.phones[1];
        assert!(promoted.is_host(), "the backup took the room over");
        assert!(matches!(promoted.role, Role::Joiner), "promoted, yet still a joiner's match");
        assert!(promoted.link().is_none(), "no HostLink, so no Bluetooth door");
    }

    /// A declined backup leaves the room unarmed with the coordinator's
    /// reason, and the Bluetooth door unlocked again.
    #[test]
    fn a_declined_backup_leaves_the_room_unarmed_and_the_door_unlocked() {
        let mut room = seated_room();
        let all = [true, true, true];
        let seat = slot_of(&room.phones[0], "Backup");
        room.phones[0].choose_backup(seat);
        assert!(room.link.bluetooth_locked());
        room.run(&all, 10, "the backup is asked", |p| {
            p[1].migration_state() == MigrationState::ConsentRequested
        });
        room.phones[1].answer_consent(false);
        room.run(&all, 10, "the host refused", |p| {
            matches!(p[0].migration_state(), MigrationState::Refused { .. })
        });
        assert!(
            !room.link.bluetooth_locked(),
            "the door unlocks once the room is unarmed"
        );
        // The decliner's history, not one frame: on a loaded machine its
        // Refused screen can move on before the host's frame reads Refused.
        // Once told, it stays refused (the room's own refusal text may
        // follow) or goes idle, nothing else.
        room.note();
        let declined = |s: &MigrationState| matches!(s, MigrationState::Refused { reason } if reason == "You declined to be the backup.");
        let decliner = &room.seen[1];
        assert!(
            decliner.iter().position(declined).is_some_and(|i| decliner[i..]
                .iter()
                .all(|s| matches!(s, MigrationState::Refused { .. }) || *s == MigrationState::Idle)),
            "the decliner was not told it declined, or moved on to another state: {:?}",
            decliner
        );
        assert!(
            room.phones[0].mig.is_plain() && room.phones[0].add_bot().is_ok(),
            "the room plays on unarmed"
        );
    }

    /// A guest walks in while the host is still asking the backup. They are
    /// seated like anyone nearby, and the room then does not arm: a guest could
    /// not cross the switch. The host is told who, and nobody is dropped.
    #[test]
    fn a_guest_who_joins_while_the_backup_is_asked_leaves_the_room_unarmed() {
        let mut room = seated_room();
        let seat = slot_of(&room.phones[0], "Backup");
        room.phones[0].choose_backup(seat);
        room.run(&[true; 3], 10, "the backup is asked", |p| {
            p[1].migration_state() == MigrationState::ConsentRequested
        });
        let (id, addr) = (
            Identity::ephemeral(),
            SocketAddr::from(([127, 0, 0, 1], room.link.local_addr().unwrap().port())),
        );
        let quic = QuicClient::new(decented_net::join_addr(&lan_cfg(), &id, addr, &room.link.lan_token().unwrap()));
        let mut guest = OnlineMatch::join(Box::new(quic), "Pip", Style::palette(3), id.keys());
        guest.dialled_nearby();
        room.phones.push(guest);
        let all = [true; 4];
        room.run(&all, 15, "the guest asked to confirm the host", |p| {
            matches!(p[3].me().phase(), ClientPhase::ConfirmHost(_))
        });
        room.phones[3].client_command(|client| client.confirm_host());
        room.run(&all, 15, "the guest seated", |p| {
            p[0].lobby().is_some_and(|l| l.players.len() == 4) && p[3].me().my_slot().is_some()
        });
        assert!(room.phones[0].has_guests());
        room.phones[1].answer_consent(true);
        room.run(&all, 10, "the host refused", |p| {
            matches!(p[0].migration_state(), MigrationState::Refused { .. })
        });
        assert_eq!(
            room.phones[0].migration_state(),
            MigrationState::Refused { reason: "Arming needs everyone signed in: Pip is not.".into() }
        );
        room.run(&all, 10, "everyone still in the lobby", |p| {
            p.iter().all(|x| x.lobby().is_some_and(|l| l.players.len() == 4))
        });
        assert!(room.phones[0].mig.is_plain() && !room.link.bluetooth_locked());
        assert!(!room.phones.iter().any(|p| p.host_problem()));
    }

    /// The armed original's security time is the real clock. The host's
    /// arming freeze is stretched by 12 s on its session clock (the time
    /// seam; the coordinators' windows run on the runner clock and do not
    /// see it): game time stays held, so the armed room resumes at the
    /// frozen image's time, but its first batch carries the whole freeze as
    /// security time. The room arms and does not pause for having been
    /// frozen, and the lobby heartbeat that fell due during the freeze goes
    /// out in that first commit, at its real time (on held game time it
    /// would wait until up to 5 s of game time later).
    #[test]
    fn a_twelve_second_freeze_keeps_the_armed_hosts_security_time_real() {
        let mut room = seated_room_on(Some(HostClock::new()), false);
        let all = [true, true, true];
        let seat = slot_of(&room.phones[0], "Backup");
        room.phones[0].choose_backup(seat);
        room.run(&all, 10, "the backup is asked", |p| {
            p[1].migration_state() == MigrationState::ConsentRequested
        });
        room.phones[1].answer_consent(true);
        room.run(&all, 10, "the host frozen", |p| {
            p[0].mig.hold_from.is_some()
        });
        let frozen_epoch = match &room.phones[0].role {
            Role::Host { host, .. } => host.epoch_id(),
            Role::Joiner => unreachable!(),
        };
        let held = room.phones[0].now();
        room.host_clock.as_ref().unwrap().skip(12_000);
        assert_eq!(room.phones[0].now(), held, "game time stays held");
        let committed = |p: &OnlineMatch| match &p.mig.role {
            MigrationRole::HostArmed(r) => r.live.primary().receipt().index >= 1,
            _ => false,
        };
        room.run(&all, 30, "the first armed commit", |p| committed(&p[0]));
        let armed = room.phones[0].authority().unwrap();
        assert!(
            armed.epoch_id() > frozen_epoch,
            "the heartbeat due during the freeze went out in the first armed commit"
        );
        room.run(&all, 10, "every phone armed", |p| {
            p.iter().all(|x| is_armed(&x.migration_state()))
        });
        assert!(
            !room.seen[0]
                .iter()
                .any(|s| matches!(s, MigrationState::Paused { .. })),
            "the host never paused: {:?}",
            room.seen[0]
        );
        let now = room.phones[0].now();
        assert!(
            now < held + 12_000,
            "the armed room resumed at the held game time ({held} -> {now})"
        );
    }

    /// Phones that joined by LAN address and token (no room code) take the
    /// room code from the host's offer over their admitted link: the backup
    /// can be chosen, every phone arms, and when the host is killed the
    /// promoted backup resumes the room on that code and the client resumes
    /// on it. A join with neither a code nor an address (Bluetooth) still
    /// cannot arm.
    #[test]
    fn address_joined_phones_arm_and_the_backup_resumes_on_the_offered_code() {
        let mut room = seated_room_on(None, true);
        let all = [true, true, true];
        let code = room.link.code().unwrap();
        for p in &room.phones[1..] {
            assert!(p.mig.net.as_ref().unwrap().code.is_none());
            assert!(matches!(p.mig.role, MigrationRole::ClientArming(_)));
        }
        let seat = slot_of(&room.phones[0], "Backup");
        room.phones[0].choose_backup(seat);
        room.run(&all, 10, "the backup is asked", |p| {
            p[1].migration_state() == MigrationState::ConsentRequested
        });
        room.phones[1].answer_consent(true);
        room.run(&all, 30, "every phone armed", |p| {
            p.iter().all(|x| is_armed(&x.migration_state()))
        });
        assert_eq!(
            room.phones[1].mig.net.as_ref().unwrap().code.as_deref(),
            Some(code.as_str()),
            "the backup took the room code from the offer"
        );
        // Kill the host: the backup promotes on that code.
        room.run(&[false, true, true], 15, "both phones resumed", |p| {
            p[1..].iter().all(|x| after_takeover(&x.migration_state()))
        });
        assert!(room.phones[1].is_host() && room.phones[1].migration_ended().is_none());
        assert!(room.phones[2].migration_ended().is_none());
        // Neither a code nor an address: no arming coordinator.
        let id = approved();
        let cfg = lan_cfg();
        let addr = SocketAddr::from(([127, 0, 0, 1], 9));
        let quic = QuicClient::new(decented_net::join_addr(&cfg, &id, addr, "x"));
        let ble_like = OnlineMatch::join_quic(
            quic,
            "BT",
            Style::palette(3),
            id.keys(),
            setup(&cfg, &id),
            None,
            None,
        );
        assert!(ble_like.mig.is_plain());
    }

    /// After a takeover the promoted phone's player presses Leave: the
    /// successor closes the room as a native host does, so the surviving
    /// client ends with the host's leave (`SessionEvent::HostLeft`, "host
    /// left"), not the second-failure reason.
    #[test]
    fn the_promoted_hosts_leave_ends_the_survivors_with_host_left() {
        let mut room = armed_room();
        room.run(&[false, true, true], 15, "both phones resumed", |p| {
            p[1..].iter().all(|x| after_takeover(&x.migration_state()))
        });
        assert!(matches!(
            room.phones[1].mig.role,
            MigrationRole::Successor(_)
        ));
        room.phones[1].leave();
        assert!(!room.phones[1].in_background(), "the room closes with it");
        let t = Instant::now();
        let mut host_left = false;
        while room.phones[2].migration_ended().is_none() {
            for e in room.phones[2].advance(0.0) {
                match e {
                    SessionEvent::HostLeft => host_left = true,
                    SessionEvent::Disconnected(reason) => {
                        panic!("the survivor was disconnected: {reason}")
                    }
                    _ => {}
                }
            }
            assert!(
                t.elapsed() < Duration::from_secs(10),
                "the survivor never ended: {:?}",
                room.phones[2].migration_state()
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(room.phones[2].migration_ended(), Some(HOST_LEFT));
        assert!(host_left, "told as a native host's leave");
    }

    /// The armed room refuses the phone host's own seat: the host still hosts
    /// the protected room, but its state lists its own seat as unprotected,
    /// with the reason, instead of reading plainly armed.
    #[test]
    fn a_refused_own_seat_is_listed_unprotected_with_its_reason() {
        let mut room = seated_room();
        let all = [true, true, true];
        room.phones[0].mig.refuse_own_for_test = true;
        let seat = slot_of(&room.phones[0], "Backup");
        room.phones[0].choose_backup(seat);
        room.run(&all, 10, "the backup is asked", |p| {
            p[1].migration_state() == MigrationState::ConsentRequested
        });
        room.phones[1].answer_consent(true);
        // The armed host can show a soft pause (behind, or backup lost) for
        // a while on a loaded machine, so wait for it to read armed rather
        // than sampling the frame its role switched.
        room.run(&all, 30, "the clients armed, the host reading armed", |p| {
            p[1..].iter().all(|x| is_armed(&x.migration_state()))
                && matches!(p[0].mig.role, MigrationRole::HostArmed(_))
                && matches!(p[0].migration_state(), MigrationState::Armed { .. })
        });
        match room.phones[0].migration_state() {
            MigrationState::Armed { unprotected } => assert_eq!(
                unprotected,
                vec![own_seat_unprotected("Host", &Error::Unauthorized)],
                "the host's own seat is listed with its reason"
            ),
            other => panic!("the host reads {other:?}"),
        }
    }

    /// The host's pin is refused until its deadline, so the room falls back
    /// to the unarmed lobby and every client's session-bound re-dial fails.
    /// After its budget the client rejoins the thawed lobby on an ordinary
    /// join (the app confirms the same host itself), reads `Unprotected`
    /// ("Rejoining the lobby unarmed") and cannot arm again: it rejoined on
    /// the switch's own link and has no arming coordinator.
    #[test]
    fn a_failed_redial_rejoins_the_unarmed_lobby_and_cannot_arm_again() {
        let mut room = seated_room();
        let all = [true, true, true];
        let seat = slot_of(&room.phones[0], "Backup");
        room.phones[0].choose_backup(seat);
        room.run(&all, 10, "the backup is asked", |p| {
            p[1].migration_state() == MigrationState::ConsentRequested
        });
        room.phones[1].answer_consent(true);
        room.run(&all, 30, "the host switching", |p| {
            matches!(p[0].mig.role, MigrationRole::HostSwitch(_))
        });
        if let MigrationRole::HostSwitch(switch) = &mut room.phones[0].mig.role {
            switch.refuse_pins_for_test();
        }
        room.run(&all, 25, "the host fell back unarmed", |p| {
            matches!(p[0].migration_state(), MigrationState::Unprotected { .. })
        });
        assert!(
            room.phones[0].mig.is_plain() && !room.link.bluetooth_locked(),
            "the room plays on unarmed"
        );
        room.run(&all, 20, "the client rejoined the lobby", |p| {
            matches!(p[2].migration_state(), MigrationState::Unprotected { reason } if reason.contains("Rejoining the lobby unarmed"))
                && matches!(p[2].me().phase(), ClientPhase::Lobby)
                && p[0].lobby().is_some_and(|l| l.players.len() == 3)
        });
        assert!(
            room.phones[2].mig.is_plain()
                && room.phones[2]
                    .mig
                    .net
                    .as_ref()
                    .is_some_and(|n| n.client.is_none()),
            "it kept an arming link"
        );
        // It cannot arm again: asked, it never hears the question.
        let other = slot_of(&room.phones[0], "Other");
        room.phones[0].choose_backup(other);
        assert_eq!(room.phones[0].migration_state(), MigrationState::Asking);
        let t = Instant::now();
        room.run(&all, 5, "a moment", |_| {
            t.elapsed() > Duration::from_secs(1)
        });
        assert_ne!(
            room.phones[2].migration_state(),
            MigrationState::ConsentRequested
        );
        assert_eq!(room.phones[0].migration_state(), MigrationState::Asking);
        room.phones[0].cancel_arming();
        room.run(&all, 5, "the attempt cancelled", |p| p[0].mig.is_plain());
    }

    /// A frozen or latched route queues screen commands for its next client
    /// frame. The grip set every frame keeps one waiting, a newer ready tap
    /// replaces the older, taps whose frame passed meanwhile are dropped, and
    /// the queue stays bounded; on resume only the fresh ones run, in order.
    #[test]
    fn waiting_screen_commands_stay_coalesced_bounded_and_fresh() {
        let ran = Rc::new(RefCell::new(Vec::<String>::new()));
        let cmd = |what: String| -> Command {
            let ran = ran.clone();
            Box::new(move |_: &mut ClientSession| ran.borrow_mut().push(what))
        };
        let mut mig = Migration::default();
        // Ten seconds of a frozen route at 60 Hz: the grip every frame.
        for frame in 0..600u64 {
            mig.defer(
                CommandKind::Latest(CommandKey::Grip),
                frame * 16,
                cmd(format!("grip {frame}")),
            );
        }
        assert_eq!(mig.pending.len(), 1, "one grip waits");
        // Taps made while frozen: a bumper long ago, then two ready toggles.
        mig.defer(CommandKind::Tap(None), 2_000, cmd("old bumper".into()));
        mig.defer(
            CommandKind::Tap(Some(CommandKey::Ready)),
            9_500,
            cmd("ready".into()),
        );
        mig.defer(
            CommandKind::Tap(Some(CommandKey::Ready)),
            9_550,
            cmd("unready".into()),
        );
        assert_eq!(
            mig.pending.len(),
            2,
            "the stale bumper went and the newer ready tap replaced the older"
        );
        // The route resumes at 9 700: the newest grip and the last tap run.
        let mut holder = OnlineMatch::placeholder();
        let client = &mut holder.me;
        let mut commands = std::mem::take(&mut mig.pending);
        frame_op(client, &mut commands, &[], &mut None, 9_700);
        assert_eq!(*ran.borrow(), ["grip 599", "unready"]);
        ran.borrow_mut().clear();
        // One-off commands are bounded too: the oldest go first.
        for i in 0..100 {
            mig.defer(CommandKind::Once, 20_000, cmd(format!("once {i}")));
        }
        assert_eq!(mig.pending.len(), MAX_DEFERRED_COMMANDS);
        // A frame that did not run them (frozen) requeues them ahead of what
        // came meanwhile, still bounded and coalesced.
        let left = std::mem::take(&mut mig.pending);
        mig.defer(
            CommandKind::Latest(CommandKey::Grip),
            20_020,
            cmd("grip last".into()),
        );
        mig.defer(CommandKind::Tap(None), 20_040, cmd("late bumper".into()));
        requeue(&mut mig.pending, left, 20_040);
        assert_eq!(mig.pending.len(), MAX_DEFERRED_COMMANDS);
        // It resumes 300 ms later: the bumper's frame has passed, so it is
        // dropped; the rest run in order.
        let mut commands = std::mem::take(&mut mig.pending);
        frame_op(client, &mut commands, &[], &mut None, 20_340);
        let ran = ran.borrow();
        assert_eq!(ran.first().map(String::as_str), Some("once 70"));
        assert_eq!(ran.last().map(String::as_str), Some("grip last"));
        assert_eq!(ran.len(), MAX_DEFERRED_COMMANDS - 1);
        assert!(!ran.contains(&"late bumper".to_string()));
    }

    #[test]
    fn migration_states_and_reasons_read_plainly() {
        assert_eq!(BACKUP_LOST, "Backup lost — the room is paused");
        // Both backup-lost forms: the soft pause and a dropped pair link.
        assert_eq!(
            paused_reason(&Error::Invalid(migration::BACKUP_LOST)),
            BACKUP_LOST
        );
        assert_eq!(paused_reason(&Error::Unauthorized), BACKUP_LOST);
        assert_eq!(paused_reason(&Error::Closed), BACKUP_LOST);
        assert!(paused_reason(&Error::Invalid("game clock skew over 250 ms")).contains("paused"));
        assert_eq!(
            ended_reason(&Error::Invalid("session lost: the successor stopped")),
            SECOND_FAILURE
        );
        assert_eq!(successor_lost(&Error::Closed), SECOND_FAILURE);
        assert_eq!(dead_link_reason(&Error::Closed), LOST_HOST);
        assert_eq!(
            arming_state(&ArmingState::Asking, true),
            MigrationState::ConsentRequested
        );
        assert_eq!(
            arming_state(&ArmingState::Asking, false),
            MigrationState::Asking
        );
        for s in [
            ArmingState::AwaitingConsent,
            ArmingState::Activating,
            ArmingState::Armed,
            ArmingState::Switching,
        ] {
            assert_eq!(arming_state(&s, false), MigrationState::Arming);
        }
        // The coordinators' refusals keep their own words.
        for reason in [
            "Arming is LAN-only: this room was opened with an online code.",
            "Arming is refused while Bluetooth players are in the room (Kim).",
        ] {
            assert_eq!(
                arming_state(
                    &ArmingState::Refused {
                        reason: reason.into()
                    },
                    false
                ),
                MigrationState::Refused {
                    reason: reason.into()
                }
            );
        }
        let missed = "did not switch to the armed room within 5 s".to_string();
        assert_eq!(
            arming_state(
                &ArmingState::Unprotected {
                    reason: missed.clone()
                },
                false
            ),
            MigrationState::Unprotected { reason: missed }
        );
        // A room with no network refuses with a reason and stays unarmed.
        let mut demo = OnlineMatch::demo_host("Ann", 1, &[("Bo", 2)], 0);
        demo.choose_backup(1);
        assert!(
            matches!(demo.migration_state(), MigrationState::Refused { reason } if reason.contains("network"))
        );
        assert!(demo.mig.is_plain());
    }
}
