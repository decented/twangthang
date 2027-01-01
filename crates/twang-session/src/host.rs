//! [`HostAuthority`]: the match authority. Runs in the host player's process
//! and owns the lobby, the seed and start time, ball ids and spawns, the ball
//! ledger, hand-off routing, dimension-hole copies, lives, scores, eliminations and
//! the end of the match.

use serde::{Deserialize, Serialize};use std::collections::{BTreeMap, BTreeSet, HashMap};
#[cfg(feature = "native")]
use std::sync::Arc;

use rand::seq::SliceRandom;
use rand::{Rng, SeedableRng};
use rand_pcg::Pcg64Mcg;
#[path = "checkpoint.rs"]
pub(crate) mod checkpoint;
#[cfg(feature = "authority")]
#[path = "authority.rs"]
pub mod authority;
#[cfg(feature = "native")]
#[path = "migration.rs"]
pub mod migration;
use twang_core::{
    clamp_handicap, hole_id, hole_id_n, hole_window, is_hole_id, split_id_n, split_id_owner, BallEntry, BallId, Exit, Mode, Slot, Tunables,
    HANDICAP_DEFAULT, HOLE_ID_BIT, Vec2,
};

#[cfg(feature = "native")]
use crate::presence::PresenceSigner;

#[path = "migration/wire.rs"]
pub mod migration_wire;

use crate::proto::{
    self, clean_name, EpochMember, FieldStats, LinkKind, LobbyPlayer, LobbyView, MatchPhase, MatchStateView,
    PendingPlayer, PlayerResult, PlayerState, RejectReason, ResultsView, StartInfo, ToClient, ToHost, WireError,
};
use crate::routing::{arrival_lane, opponents};
use crate::style::{nearest_free_palette, Style};
use crate::transport::{HostNetEvent, HostTransport, LinkPath, PeerKey, PeerPersona};

/// Players in a room, the host included.
pub const MAX_PLAYERS: usize = 8;
/// Length of the 3-2-1.
pub const COUNTDOWN_MS: u64 = 3000;
/// A ready player in the lobby or on the results screen who has sent nothing
/// for this long is not trusted to be there (a dead phone looks ready): while
/// everyone is ready their ready is cleared, which cancels the 3-2-1. Clients
/// send `ToHost::StillReady` every 500 ms during the countdown and at least
/// once a second otherwise, so 1.5 s is three missed beats.
pub const READY_SILENCE_MS: u64 = 1500;
/// A rematch's opening balls come this much later than a lobby start's. The
/// rematch 3-2-1 was drawn on the results screen, so the field was not in view
/// and the band is not placed yet: the first ball arrives
/// `300 + REMATCH_OPENING_LEAD_MS` after GO instead of 300 ms.
pub const REMATCH_OPENING_LEAD_MS: u64 = 1500;
/// A frame that reaches the countdown's 0 this late (the host stalled) restarts
/// the 3-2-1 instead of starting a match whose clock is already running.
const REMATCH_STALL_MS: u64 = 100;
/// Delay before a conceded ball is replaced.
pub const RESPAWN_DELAY_MS: u64 = 1000;
/// A parent ball that just split is refused another split for this long (host
/// clock): a real split needs a trip back to the band.
pub const SPLIT_COOLDOWN_MS: u64 = 150;
/// Most live balls the host will record on one field. Real play never gets near
/// this; it only stops a broken or cheating client from flooding the ledger.
pub const MAX_LIVE_PER_FIELD: usize = 256;
/// How far (ms) a reported dimension-hole sink may sit outside the fully-open part
/// of its window, on the host's own match clock, to allow for latency.
pub const HOLE_WINDOW_TOLERANCE_MS: u64 = 300;
/// Accepted splits per second, per slot (token bucket refill, host clock).
pub const SPLIT_REFILL_PER_S: u64 = 20;
/// Token bucket capacity: the largest burst of splits accepted from one slot.
/// The bucket starts full each match.
pub const SPLIT_BUCKET_CAP: u64 = 64;
/// Bucket arithmetic is in thousandths of a token, so a refill is exact
/// integer maths: [`SPLIT_REFILL_PER_S`] milli-tokens per millisecond.
const TOKEN: u64 = 1000;
/// Sudden death starts here...
pub const SUDDEN_DEATH_AT_MS: u64 = 180_000;
/// ...and adds a ball this often.
pub const SUDDEN_DEATH_EVERY_MS: u64 = 30_000;
/// How long after `MatchOver` the host waits for final stats before `Results`.
pub const RESULTS_GRACE_MS: u64 = 1000;
const STATE_EVERY_MS: u64 = 1000;
const LOBBY_RTT_EVERY_MS: u64 = 2000;
/// A joiner on the confirm screen ("Join X's game?") is dropped after this.
pub const PENDING_TIMEOUT_MS: u64 = 30_000;
/// At most one snapshot per player is relayed per this many ms (10 Hz).
pub const SNAPSHOT_RELAY_MIN_MS: u64 = 80;
/// Network events handled per `update` (the rest wait for the next frame).
pub const EVENTS_PER_UPDATE: usize = 512;
/// Pings answered per peer per `update`. A client sends
/// [`proto::SYNC_PINGS`] a round, 40 ms apart, rounds 5 s apart; a late
/// frame or a clock restart can stack two rounds, so two rounds are answered.
/// The rest get no Pong (that client's round ends on its own timeout with the
/// samples it has).
const PONGS_PER_UPDATE: u32 = 2 * proto::SYNC_PINGS;
/// `RemoveBall` replies to refused splits sent per seat per `update`; later
/// refusals in that update get none. An honest field splits a ball at most
/// once per band contact, and real play stays well under the
/// [`SPLIT_REFILL_PER_S`] splits a second the host accepts, so an
/// update carries a split or two. An honest split is refused only on a race:
/// the same parent twice inside [`SPLIT_COOLDOWN_MS`] on the host clock, or a
/// parent the host timed out in transit. 16 is 0.8 s of splitting at that full
/// rate with every split refused. A ball left without its reply is played
/// until it leaves the field (its exit or goal is then stale and ignored).
/// One seat's flood adds at most this many commands to an authority step,
/// beside its [`PONGS_PER_UPDATE`] Pongs.
pub const SPLIT_REPLIES_PER_UPDATE: u32 = 16;
/// A peer that sends this many undecodable messages is kicked.
pub const MAX_BAD_MESSAGES: u32 = 20;
/// Most migration setup entries held per slot for
/// [`HostAuthority::take_migration`]; that slot's later ones are dropped (and
/// counted) until the caller drains it. Other slots are unaffected.
pub const MAX_MIGRATION_PENDING: usize = 8;
/// Why a lobby control was refused while arming holds the lobby frozen.
pub const HELD_FOR_ARMING: &str =
    "The lobby is held while the backup is set up; try again shortly.";

/// How long a Bluetooth joiner that confirmed waits for the host's Accept.
pub const ACCEPT_TIMEOUT_MS: u64 = 60_000;
/// [`PENDING_TIMEOUT_MS`] for a Bluetooth joiner: its confirm screen comes
/// after a slower link set-up, and the Accept wait follows it.
pub const BT_PENDING_TIMEOUT_MS: u64 = 60_000;

/// A connected peer that has not said Hello yet (on the confirm screen), or,
/// on a Bluetooth link, one that has but is not accepted yet.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Pending {
    path: LinkPath,
    since: u64,
    persona: Option<PeerPersona>,
    /// Set from the transport's `path` alone (never from anything the joiner
    /// says): a Bluetooth peer is not seated until the host accepts it.
    needs_accept: bool,
    accepted: bool,
    /// The Hello of a joiner waiting for the Accept.
    hello: Option<PendingHello>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PendingHello {
    name: String,
    style: Style,
    /// The joiner's latest freshness nonce: the `Hello` one, then each `Fresh`
    /// it sends while it waits (a wait can outlive a nonce).
    nonce: [u8; 32],
    at: u64,
    /// When the host took `nonce` (the 2 s `Fresh` limit runs from here, and
    /// carries over into the seat).
    nonce_at: u64,
}

/// A Bluetooth joiner waiting at the door, for the host's Accept prompt
/// ([`HostAuthority::join_requests`]). Identify it by `persona` (verify the
/// attestation against `persona.pubkey`) or else by a short npub of that key
/// and "unverified": `hello_name` is whatever the joiner typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinRequest {
    pub peer: PeerKey,
    pub link: LinkKind,
    /// The key and raw attestation the link proved (unverified here).
    pub persona: Option<PeerPersona>,
    /// Its Hello name, sanitised; unproven.
    pub hello_name: String,
}

/// The host's admission check on a joiner's persona (the app's verifier: this
/// crate does not know how to verify an attestation). `Err` is the reason,
/// for the host's log and notice.
#[derive(Clone)]
pub struct PersonaCheck {
    #[cfg(feature = "native")]
    verifier: Option<Arc<PersonaCheckFn>>,
}

/// The verifier behind a [`PersonaCheck`].
#[cfg(feature = "native")]
pub type PersonaCheckFn = dyn Fn(&PeerPersona) -> Result<(), String> + Send + Sync;

impl PersonaCheck {
    // Only the adapter, after the host shell has admitted the connection.
    #[cfg(feature = "authority")]
    fn verified_by_shell() -> Self {
        Self { #[cfg(feature = "native")] verifier: None }
    }

    #[cfg(feature = "native")]
    pub fn new(f: impl Fn(&PeerPersona) -> Result<(), String> + Send + Sync + 'static) -> Self {
        PersonaCheck { verifier: Some(Arc::new(f)) }
    }

    pub fn check(&self, persona: Option<&PeerPersona>) -> Result<(), String> {
        match persona {
            None => Err("no proven key".into()),
            Some(p) if p.attestation.is_none() => Err("not signed in with My Signet".into()),
            Some(p) => {
                #[cfg(feature = "native")]
                if let Some(check) = &self.verifier { return check(p); }
                let _ = p;
                Ok(())
            },
        }
    }
}

impl std::fmt::Debug for PersonaCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PersonaCheck(..)")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HostConfig {
    pub room_name: String,
    pub tunables: Tunables,
    /// Fixed seed for reproducible tests; `None` = random per match.
    pub seed: Option<u64>,
    /// `Some`: every joiner must pass this (a valid persona attestation for
    /// the key its link proved) or is refused with
    /// [`RejectReason::Unverified`] and disconnected (not banned). `None`:
    /// anyone with the code (practice, headless, tests).
    #[serde(skip)]pub require_persona: Option<PersonaCheck>,
    /// The host player's own runtime key: the seat whose persona has it is
    /// [`LobbyView::host_slot`].
    pub host_pubkey: Option<[u8; 32]>,
    /// `None`: the usual `ceil(alive / 2)` balls. `Some(n)`: a fixed `n` balls
    /// (clamped to 1..=4) served at match start and kept in play on every
    /// respawn, whoever is still alive; sudden death still adds extras.
    pub initial_balls: Option<u8>,
    /// The player whose field gets the match's first ball, if they are playing
    /// (a solo match vs bots sets the local player, so a match never starts with
    /// a bot's ball going past them and is never won without a touch). `None`:
    /// every opening ball goes to a random field. Host-side only; not on the wire.
    pub first_ball_to: Option<Slot>,
    /// On the results screen, when every seat is ready the host starts the
    /// 3-2-1 for a rematch on its own. `false`: it never does, and the room
    /// waits there until the host calls [`HostAuthority::to_lobby`] (a Keep
    /// returns its rooms to the lobby itself). The lobby's own start when
    /// everyone is ready is not affected. Default `true`.
    ///
    /// Not part of the migration checkpoint (`skip`): the image layout stays
    /// what builds without this field write, so phones on either build can
    /// restore each other's checkpoints. A Keep never migrates and a phone
    /// host is always `true`, so a restored host reads the default.
    #[serde(skip, default = "default_auto_rematch")]
    pub auto_rematch: bool,
    /// Let people who are close by play without signing in: a peer the
    /// transport marks `nearby` ([`HostNetEvent::Joined`]) that fails
    /// `require_persona` is seated as a guest, with no attestation, instead of
    /// being refused. Everyone else still needs a valid one. Only a room a
    /// phone hosts sets it; default `false`.
    ///
    /// Not part of the migration checkpoint (`skip`): the layout stays as it
    /// was, and a restored host lets no guests in.
    #[serde(skip)]
    pub nearby_guests: bool,
}

fn default_auto_rematch() -> bool {
    true
}

impl Default for HostConfig {
    fn default() -> Self {
        HostConfig {
            room_name: "Twang Thang".into(),
            tunables: Tunables::default(),
            seed: None,
            require_persona: None,
            host_pubkey: None,
            initial_balls: None,
            first_ball_to: None,
            auto_rematch: true,
            nearby_guests: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostPhase {
    Lobby,
    Countdown,
    Playing,
    /// `MatchOver` sent; collecting final stats.
    Ending,
    Results,
}

/// Where a ball is, according to the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BallState {
    OnField(Slot),
    InTransit { to: Slot, arrive_at: u64, deadline: u64 },
    Dead,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Counters {
    pub balls_issued: u32,
    pub handoffs: u32,
    /// Dimension-hole sinks the host accepted.
    pub dimension_sinks: u32,
    /// Copies it sent out of the opponents' holes (one in, N-1 out).
    pub dimension_copies: u32,
    /// Copies it did not send because the receiver's field was full.
    pub dimension_skipped: u32,
    pub goals: u32,
    pub respawns: u32,
    pub transit_timeouts: u32,
    pub disconnect_respawns: u32,
    /// Splits the host recorded.
    pub splits: u32,
    /// Fuses the host recorded.
    pub fuses: u32,
    pub bumpers: u32,
    /// Messages about a ball that is already `Dead` (inherent races: a field
    /// emits an exit in the same frame the host removes it). Logged, ignored.
    pub stale_messages: u32,
    pub snapshots_relayed: u32,
    /// Peer messages refused as malformed: undecodable, non-finite floats,
    /// impossible snapshots. Counted, never forwarded.
    pub bad_input: u32,
    /// Snapshots dropped by the per-player relay rate limit.
    pub snapshots_throttled: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct MatchSummary {
    pub completed: bool,
    pub winner: Option<Slot>,
    pub mode: Option<String>,
    pub players: usize,
    pub duration_ms: u64,
    pub counters: Counters,
    pub violation_count: usize,
    pub violations: Vec<String>,
    pub standings: Vec<PlayerResult>,
}

#[derive(Serialize, Deserialize)]struct Player {
    slot: Slot,
    peer: Option<PeerKey>,
    name: String,
    style: Style,
    /// The style its hello asked for (clamped); `style` is what [`HostAuthority::recolor`] gave it.
    wanted: Style,
    ready: bool,
    link: LinkKind,
    /// In tenths, 5..=15 (lobby only; fixed at Start).
    handicap: u8,
    persona: Option<PeerPersona>,
    /// Its latest freshness nonce: the `Hello` one, then each `Fresh` (seat presence).
    nonce: [u8; 32],
    /// When the host last took a nonce from it.
    last_fresh: u64,
    /// The match just ended: its first `Fresh` is exempt from the rate limit
    /// and the phase gate.
    post_match: bool,
    /// Host time of the last message from this player (any kind): liveness for
    /// the ready countdown, see [`READY_SILENCE_MS`].
    last_heard: u64,
    /// A bot seat: it joined over [`LinkPath::Bot`], has no persona,
    /// is always ready and is never recorded anywhere.
    bot: bool,
    /// The order seats were taken (the newest has the highest): people pick
    /// colours in this order, and a person joining a full lobby takes the
    /// newest bot's seat.
    seq: u64,
}

impl Player {
    /// Bots are always ready; a person is when they said so.
    fn is_ready(&self) -> bool {
        self.bot || self.ready
    }
}

/// Snapshot relay coalescing state, omitted outside completed frames.
type SnapshotRelays = BTreeMap<Slot, (Vec<PeerKey>, Vec<u8>)>;

/// The host's public key and its optional native signing service.
struct HostPresence {
    pubkey: [u8; 32],
    #[cfg(feature = "native")]
    signer: Option<PresenceSigner>,
}

impl HostPresence {
    fn sign_digest(&self, digest: &[u8;32]) -> Option<[u8;64]> {
        #[cfg(feature="native")]
        { self.signer.as_ref().map(|sign|sign(digest)) }
        #[cfg(not(feature="native"))]
        { let _ = digest; None }
    }
}

/// The lobby epoch last sent: who was seated with a proven key, and
/// the verified presence signatures received for it so far.
#[derive(Serialize, Deserialize)]struct Epoch {
    id: u32,
    #[serde(deserialize_with = "fray_session::checkpoint::bounded_vec::<_,_,8>")]members: Vec<EpochMember>,
    digest: [u8; 32],
    #[serde(with = "checkpoint::signature_map")]sigs: BTreeMap<Slot, [u8; 64]>,
}

/// Most placed rocks the host remembers for one player: those standing, and those broken
/// so lately that a chunk may still cross.
const ROCKS_KEPT: usize = 2 * twang_core::MAX_PLACED_ROCKS;
/// How long after it broke a rock's chunks may still cross: the longest flight, and the
/// two seconds of sender skew a ball exit is allowed.
const CHUNKS_CROSS_MS: u64 = (twang_core::SHARD_MAX_FLIGHT * 1000.0) as u64 + 2000;

/// A placed rock. At most five unique ordinals can cross from it once it breaks. Like ball
/// exits, contact and heading belong to the field, admission to the host.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct FanGrant {
    serial: u32,
    by: Slot,
    /// The field it is on.
    owner: Slot,
    /// When that field said it broke. `None` while it stands.
    broken: Option<u64>,
    used: u8,
    /// Power and generation, which the whole fan shares. Speeds differ.
    impact: Option<(u8, bool)>,
}

#[derive(Serialize, Deserialize)]struct Match {
    #[serde(deserialize_with = "fray_session::checkpoint::bounded_vec::<_,_,{ MAX_PLAYERS * ROCKS_KEPT }>")]
    grants: Vec<FanGrant>,
    delivery: u64,
    mode: Mode,
    /// The match seed (the well and hole schedules come from it).
    seed: u64,
    #[serde(deserialize_with = "fray_session::checkpoint::bounded_vec::<_,_,8>")]slots: Vec<Slot>,
    /// Name and colour of every participant (kept if they disconnect).
    info: BTreeMap<Slot, (String, Style)>,
    /// Every participant's handicap (tenths), fixed at Start.
    handicaps: BTreeMap<Slot, u8>,
    start_at: u64,
    /// Host time the `Start` went out. Every client's field sim starts stepping when
    /// it gets the `Start` (the countdown included), so a field's clock reads about
    /// `host time - start_sent_at`: the match clock the hole schedule is judged on.
    start_sent_at: u64,
    lives: BTreeMap<Slot, u8>,
    score: BTreeMap<Slot, u32>,
    alive: BTreeSet<Slot>,
    connected: BTreeSet<Slot>,
    eliminated: Vec<Slot>,
    /// Eliminated slot -> the player whose shot took its last life. Absent for an
    /// own goal or a player still alive. A player who left while still in the match
    /// maps to itself ([`PlayerResult::left`]).
    out_by: BTreeMap<Slot, Slot>,
    balls: BTreeMap<BallId, BallState>,
    /// Every ball in `balls` -> its family (host-issued: the id itself; a
    /// split child: its parent's family). Keys are exactly those of `balls`.
    families: BTreeMap<BallId, BallId>,
    /// [`HostConfig::initial_balls`], clamped: the fixed base ball count.
    fixed_balls: Option<usize>,
    next_ball: BallId,
    /// The next dimension-hole copy id counter ([`twang_core::hole_id`]): its own
    /// id space, apart from `next_ball` spawns and split ids.
    next_hole: u32,
    /// The `time_ms` of each slot's latest accepted snapshot. A snapshot must
    /// strictly advance it (an equal or older one is dropped as bad input), so a
    /// client cannot hold its field clock still. The hole schedule is judged on the
    /// host's own match clock, never on this.
    last_snap_ms: BTreeMap<Slot, u32>,
    /// Balls not `Dead` (kept in step with `balls` by [`Match::set_ball`]).
    live_count: usize,
    /// Balls `OnField(slot)`, per slot (same upkeep).
    field_count: BTreeMap<Slot, usize>,
    /// Balls `InTransit` to each slot (same upkeep).
    transit_count: BTreeMap<Slot, usize>,
    /// The highest split counter `n` accepted from each slot: the next must be higher.
    split_high: BTreeMap<Slot, u32>,
    /// Per-slot split token bucket (absent = full), see [`SPLIT_BUCKET_CAP`].
    split_bucket: BTreeMap<Slot, SplitBucket>,
    /// Ids of the balls that are not `Dead` (same upkeep), so the per-frame
    /// invariant check costs the live balls, not every ball ever issued.
    live_ids: BTreeSet<BallId>,
    /// When each parent id last split (host clock), for the cooldown. Entries
    /// older than the cooldown are dropped, so it stays small.
    last_split: BTreeMap<BallId, u64>,
    pending_respawns: Vec<u64>,
    stats: BTreeMap<Slot, FieldStats>,
    #[serde(with = "checkpoint::ordered_map")]last_bumper: HashMap<Slot, u64>,
    winner: Option<Slot>,
    ended_at: Option<u64>,
    state_dirty: bool,
    last_state: u64,
}

/// A slot's split allowance, in milli-tokens as of host time `at`.
#[derive(Clone, Copy, Serialize, Deserialize)]
struct SplitBucket {
    milli: u64,
    at: u64,
}

impl Match {
    /// Rocks `by` has standing, on any field.
    fn standing(&self, by: Slot) -> usize {
        self.grants.iter().filter(|g| g.by == by && g.broken.is_none()).count()
    }

    fn kept(&self, by: Slot) -> usize {
        self.grants.iter().filter(|g| g.by == by).count()
    }

    /// `owner` says its rock `serial` has broken. Returns whether that is news.
    fn rock_broken(&mut self, owner: Slot, serial: u32, now: u64) -> bool {
        let rock = self.grants.iter_mut().find(|g| g.serial == serial && g.owner == owner && g.broken.is_none());
        rock.map(|g| g.broken = Some(now)).is_some()
    }

    fn forget_old_rocks(&mut self, now: u64) {
        self.grants.retain(|g| g.broken.is_none_or(|at| now.saturating_sub(at) <= CHUNKS_CROSS_MS));
    }

    fn authorize_shards(&mut self, sender: Slot, chips: &[twang_core::ShardExit], t: &Tunables) -> Option<(Slot,u64)> {
        let first = chips.first()?;
        let twang_core::RockSource::Ghost(by) = first.source else { return None };
        let at = self.grants.iter().position(|g| g.serial == first.placement && g.by == by)?;
        let mut grant = self.grants[at];
        if chips.len() > 5 || sender != grant.owner || !self.alive.contains(&sender)
            || !self.alive.contains(&first.to) || self.alive.contains(&by) { return None; }
        let alive = self.alive_vec();
        let canonical = opponents(&alive, sender);
        let display = crate::routing::opponents_in_display_order(self.seed, &self.slots, &alive, sender);
        for e in chips {
            let (i, n) = (e.lane.0 as usize, e.lane.1 as usize);
            if e.epoch != self.seed || e.from != sender || e.to != first.to || e.source != first.source
                || e.placement != grant.serial || !e.valid(t) || n != canonical.len()
                || (canonical.get(i) != Some(&e.to) && display.get(i) != Some(&e.to))
                || grant.used & (1 << e.index) != 0 { return None; }
            let impact = (e.power, e.secondary);
            if grant.impact.is_some_and(|old| old != impact) { return None; }
            grant.impact = Some(impact);
            grant.used |= 1 << e.index;
        }
        let delivery = self.delivery.checked_add(1)?;
        self.delivery = self.delivery.checked_add(chips.len() as u64)?;
        self.grants[at] = grant;
        Some((first.to, delivery))
    }


    /// The living players, ascending: the input to `opponents()`.
    fn alive_vec(&self) -> Vec<Slot> {
        self.alive.iter().copied().collect()
    }

    /// The slot's split tokens (in thousandths) at `now`, after refilling.
    fn split_tokens(&self, slot: Slot, now: u64) -> u64 {
        let cap = SPLIT_BUCKET_CAP * TOKEN;
        match self.split_bucket.get(&slot) {
            None => cap,
            Some(b) => (b.milli + now.saturating_sub(b.at).saturating_mul(SPLIT_REFILL_PER_S)).min(cap),
        }
    }

    /// An unknown ball id that is a split id `sender` or the id's owner could
    /// have minted: a refused split's child (the sender's own range), or an id
    /// at or below the highest counter accepted from its owner. Late news of
    /// such a ball is stale, not a ledger violation.
    fn is_stale_split(&self, sender: Slot, id: BallId) -> bool {
        match split_id_owner(id) {
            Some(owner) => {
                owner == sender
                    || (self.slots.contains(&owner)
                        && self.split_high.get(&owner).is_some_and(|&h| split_id_n(id) <= h))
            }
            None => false,
        }
    }

    fn live(&self) -> usize {
        self.live_count
    }

    /// Record a ball's state, keeping the live counts right. Every write to
    /// `balls` goes through here.
    fn set_ball(&mut self, id: BallId, state: BallState) {
        if let Some(old) = self.balls.insert(id, state) {
            self.count(old, false);
        }
        self.count(state, true);
        if state == BallState::Dead {
            self.live_ids.remove(&id);
        } else {
            self.live_ids.insert(id);
        }
    }

    fn count(&mut self, state: BallState, add: bool) {
        let step = |n: &mut usize| *n = if add { *n + 1 } else { n.saturating_sub(1) };
        match state {
            BallState::Dead => return,
            BallState::OnField(s) => step(self.field_count.entry(s).or_insert(0)),
            BallState::InTransit { to, .. } => step(self.transit_count.entry(to).or_insert(0)),
        }
        step(&mut self.live_count);
    }

    /// Balls recorded `OnField(slot)`.
    fn on_field(&self, slot: Slot) -> usize {
        self.field_count.get(&slot).copied().unwrap_or(0)
    }

    /// Balls recorded on `slot`'s field or on their way to it: what its 256-ball
    /// cap counts.
    fn live_for(&self, slot: Slot) -> usize {
        self.on_field(slot) + self.transit_count.get(&slot).copied().unwrap_or(0)
    }

    /// Balls that should be in play now.
    fn target(&self, now: u64) -> usize {
        if self.alive.len() < 2 {
            return 0;
        }
        let base = self.fixed_balls.unwrap_or_else(|| self.alive.len().div_ceil(2).max(1));
        let elapsed = now.saturating_sub(self.start_at);
        let extra = if elapsed >= SUDDEN_DEATH_AT_MS {
            ((elapsed - SUDDEN_DEATH_AT_MS) / SUDDEN_DEATH_EVERY_MS + 1) as usize
        } else {
            0
        };
        base + extra
    }
}

/// The match authority. Drive it with [`HostAuthority::update`] every frame.
#[derive(Serialize, Deserialize)]pub struct HostAuthority {
    #[serde(skip, default = "checkpoint::null_host")]transport: Box<dyn HostTransport>,
    cfg: HostConfig,
    rng: Pcg64Mcg,
    phase: HostPhase,
    players: BTreeMap<Slot, Player>,
    #[serde(with = "checkpoint::ordered_map")]peer_slot: HashMap<PeerKey, Slot>,
    /// Connected peers that have not said Hello yet.
    #[serde(skip)]pending: BTreeMap<PeerKey, Pending>,
    /// Peers the transport found to be close by ([`HostNetEvent::Joined`]).
    /// Link state: in no checkpoint.
    #[serde(skip)]nearby_peers: BTreeSet<PeerKey>,
    /// Undecodable messages per peer.
    #[serde(with = "checkpoint::ordered_map")]bad_msgs: HashMap<PeerKey, u32>,
    /// When each player's last snapshot was relayed.
    #[serde(with = "checkpoint::ordered_map")]last_snapshot: HashMap<Slot, u64>,
    m: Option<Match>,
    results: Option<ResultsView>,
    counters: Counters,
    violations: Vec<String>,
    violation_count: usize,
    lobby_dirty: bool,
    last_lobby_rtt: u64,
    open: Option<bool>,
    now: u64,
    /// Explicit runner-owned security clock; independent of game C.
    migration_security_ms: Option<u64>,
    migration_revalidated: Option<fray_session::checkpoint::Hash>,
    migration_epoch_floor: Option<u32>,
    migration_fresh_required: BTreeSet<Slot>,
    migration_clock_anchor: Option<(u64, u64)>,
    migration_clock_running: bool,match_count: u32,
    /// Joiners refused for their persona (newest last), for a host notice.
    refusals: Vec<String>,
    // Migration wire state is in no checkpoint or game image: a record arriving
    // between `LobbyOffer::prepare` and `accept` must not change `image.game`,
    // and a peer must not be able to grow committed images.
    /// Each seated peer's migration envelope reassembly (one record in progress).
    #[serde(skip)]
    migration_rx: BTreeMap<PeerKey, migration_wire::Reassembler>,
    /// Migration setup surfaced since the last [`HostAuthority::take_migration`],
    /// oldest first, at most [`MAX_MIGRATION_PENDING`] per slot.
    #[serde(skip)]
    migration_inbox: Vec<(Slot, migration_wire::Received<proto::ToHostMigration>)>,
    /// Migration records dropped for a protocol error, all peers.
    #[serde(skip)]
    migration_rejected: u32,
    /// Migration entries dropped because their slot already had
    /// [`MAX_MIGRATION_PENDING`] waiting.
    #[serde(skip)]
    migration_dropped: u32,
    /// The frozen lobby boundary of host-migration arming
    /// ([`migration::HostArming`]): while set, [`HostAuthority::update`] reads
    /// nothing, ticks nothing and sends nothing, and every lobby control is
    /// refused. Link state: in no checkpoint.
    #[serde(skip)]
    migration_frozen: bool,
    /// Events the arming coordinator held while frozen, handed back when the
    /// boundary ended: the next `update` reads them before anything newer.
    #[serde(skip)]
    migration_held: std::collections::VecDeque<HostNetEvent>,
    /// Until this time (the authority's `now`), opening or closing the room
    /// keeps the listener's LAN token instead of rotating it: set by a
    /// host-migration switch that failed before the pin, whose `Switch`
    /// handed the clients the current token for their fallback rejoin. Link
    /// state: in no checkpoint.
    #[serde(skip)]
    lan_token_held_until: Option<u64>,
    /// A hold asked for (its length, ms) and not started yet: it starts at the
    /// next `update`, on the clock that `update` is given.
    #[serde(skip)]
    lan_token_hold_ms: Option<u64>,
    #[serde(skip)]presence: Option<HostPresence>,
    /// Migration batch only: snapshot relays held until the event drain ends, so
    /// several views from one player in a batch relay the newest, not the oldest.
    #[serde(skip)]snapshot_hold: Option<SnapshotRelays>,
    /// Current migration authority key; original host/controller identity stays
    /// in cfg.host_pubkey and is never granted to the successor.
    authority_pubkey: Option<[u8; 32]>,
    controller_pubkey: Option<[u8; 32]>,
    /// The seated set changed since the last [`Epoch`] was sent.
    epoch_dirty: bool,
    epoch_id: u32,
    epoch: Option<Epoch>,
    /// The newest epoch id each peer has sent a `Presence` for (accepted or
    /// stale): ids must strictly increase.
    #[serde(with = "checkpoint::ordered_map")]last_presence: HashMap<PeerKey, u32>,
    /// When the last epoch was sent.
    last_epoch_at: Option<u64>,
    /// When to send the epoch that folds in the first post-match `Fresh`es.
    post_match_epoch_at: Option<u64>,
    /// When the host last left Lobby/Results for a match.
    started_at: Option<u64>,
    /// Per peer, how many of its bad-message strikes came from presence
    /// messages: they are forgiven on each `to_lobby`.
    #[serde(with = "checkpoint::ordered_map")]presence_strikes: HashMap<PeerKey, u32>,
    /// Pongs sent per peer this update ([`PONGS_PER_UPDATE`]). Cleared at
    /// each frame's start, so it is in no image.
    #[serde(skip)]
    pongs: BTreeMap<PeerKey, u32>,
    /// Refused-split replies sent per seat this update
    /// ([`SPLIT_REPLIES_PER_UPDATE`]). Cleared like `pongs`: in no image.
    #[serde(skip)]
    split_replies: BTreeMap<Slot, u32>,
    /// Lobby or results: the host-clock time the ready 3-2-1 ends, while one runs
    /// (everyone connected is ready, and there are 2+). `Start` goes out then.
    rematch_at: Option<u64>,
    /// Something happened that restarts a running ready 3-2-1 from 3 (a "Not
    /// ready", a leave, a kick, a silent player, a stall). Folded into one
    /// countdown or cancel broadcast per frame by `eval_ready`.
    rematch_reset: bool,
    /// `RematchCountdown` / `RematchCancelled` broadcasts so far (for tests and tools).
    rematch_sends: u32,
    /// A ready flag or the roster changed: `eval_ready` runs at the end of the frame.
    rematch_dirty: bool,
    /// Seats taken so far (the next one's `seq`).
    seats_taken: u64,
}

impl HostAuthority {
    pub fn new(transport: Box<dyn HostTransport>, mut cfg: HostConfig) -> Self {
        if let Err(why) = crate::sanity::tunables_ok(&cfg.tunables) {
            log::error!("[host] unusable tunables ({why}); using the defaults");
            cfg.tunables = Tunables::default();
        }
        let seed = cfg.seed.unwrap_or_else(|| {
            #[cfg(feature = "native")]
            {
                let mut b = [0u8; 8];
                let _ = getrandom::fill(&mut b);
                u64::from_le_bytes(b)
            }
            #[cfg(not(feature = "native"))]
            panic!("pure authority requires an explicit seed")
        });
        let mut h = HostAuthority {
            transport,
            cfg,
            rng: Pcg64Mcg::seed_from_u64(seed),
            phase: HostPhase::Lobby,
            players: BTreeMap::new(),
            peer_slot: HashMap::new(),
            pending: BTreeMap::new(),
            nearby_peers: BTreeSet::new(),
            bad_msgs: HashMap::new(),
            last_snapshot: HashMap::new(),
            m: None,
            results: None,
            counters: Counters::default(),
            violations: Vec::new(),
            violation_count: 0,
            lobby_dirty: true,
            last_lobby_rtt: 0,
            open: None,
            now: 0,
            migration_security_ms: None,
            migration_revalidated: None,
            migration_epoch_floor: None,
            migration_fresh_required: BTreeSet::new(),
            migration_clock_anchor: None,
            migration_clock_running: false,match_count: 0,
            snapshot_hold: None,
            refusals: Vec::new(),
            migration_rx: BTreeMap::new(),
            migration_inbox: Vec::new(),
            migration_rejected: 0,
            migration_dropped: 0,
            migration_frozen: false,
            migration_held: std::collections::VecDeque::new(),
            lan_token_held_until: None,
            lan_token_hold_ms: None,
            presence: None,
            authority_pubkey: None,
            controller_pubkey: None,
            epoch_dirty: false,
            epoch_id: 0,
            epoch: None,
            last_presence: HashMap::new(),
            last_epoch_at: None,
            post_match_epoch_at: None,
            started_at: None,
            presence_strikes: HashMap::new(),
            pongs: BTreeMap::new(),
            split_replies: BTreeMap::new(),
            rematch_at: None,
            rematch_reset: false,
            rematch_sends: 0,
            rematch_dirty: false,
            seats_taken: 0,
        };
        h.set_open(true);
        h
    }

    /// A room whose host has **no seat**: a Keep, which stays up between
    /// matches and plays no ball of its own. Every seat is a remote person or
    /// one of the host's bots. `runtime_keys` are the host's own (the key that
    /// signs the QUIC welcome); they sign the lobby's seat presence, so clients
    /// still see verified seats ([`HostAuthority::set_presence_signer`]).
    /// `cfg.host_pubkey` is cleared: nobody's seat is the host's.
    ///
    /// A match needs two seats and bots count, so a lone person needs a bot:
    /// build a [`LoopbackHub`](crate::transport::LoopbackHub), give the
    /// authority `MuxHostTransport::new(hub.host(), Box::new(quic_host))`
    /// (the remote end is a [`QuicHost`](crate::net::QuicHost), on a Fray
    /// `Listener` room: `QuicHost::new(listener.host(&net_cfg, &id, room))`
    /// with `net_cfg.host_has_player = false`, or [`crate::net::host_room_on`])
    /// and keep a [`BotCrew`](crate::BotCrew) on the hub. No `ClientSession`
    /// is made for the host. A Keep also sets [`HostConfig::auto_rematch`] to
    /// `false` and calls [`HostAuthority::to_lobby`] when it wants the room
    /// back. Tested in `tests/dedicated_host.rs`.
    #[cfg(feature = "native")]
    pub fn new_dedicated(transport: Box<dyn HostTransport>, mut cfg: HostConfig, runtime_keys: &decented_net::Keys) -> Self {
        cfg.host_pubkey = None;
        let mut h = Self::new(transport, cfg);
        let (key, signer) = crate::presence::signer_from_keys(runtime_keys);
        h.set_presence_signer(key, signer);
        h
    }

    // ─── Accessors ──────────────────────────────────────────────────────────

    /// The configuration this host was built with.
    pub fn config(&self) -> &HostConfig {
        &self.cfg
    }

    /// How many rematch countdown starts and cancels the host has broadcast
    /// (at most one per frame, however many ready taps arrive in it).
    pub fn rematch_broadcasts(&self) -> u32 {
        self.rematch_sends
    }

    pub fn phase(&self) -> HostPhase {
        self.phase
    }

    /// True while a match is in play (past the 3-2-1, before the results) and every
    /// seat still alive is a bot (the match began with at least one non-bot seat, which
    /// the host's own always is): nobody is left to play for, so the host may call it
    /// ([`Self::end_early`]).
    pub fn can_end_early(&self) -> bool {
        if self.phase != HostPhase::Playing {
            return false;
        }
        let Some(m) = self.m.as_ref() else { return false };
        let is_bot = |s: &Slot| self.players.get(s).is_some_and(|p| p.bot);
        !m.alive.is_empty() && m.alive.iter().all(is_bot) && m.slots.iter().any(|s| !is_bot(s))
    }

    /// The host calls a match with only bots left: it ends through the same path as a
    /// last-player-standing end (results, `MatchOver`, phase change), the bots placed
    /// by lives left, then goals, then slot; players already out keep their places.
    /// Returns false, doing nothing, when [`Self::can_end_early`] is false.
    pub fn end_early(&mut self, now: u64) -> bool {
        if self.migration_frozen || !self.can_end_early() {
            return false;
        }
        self.now = self.now.max(now);
        let Some(mut m) = self.m.take() else { return false };
        self.end_match(&mut m);
        self.m = Some(m);
        true
    }

    pub fn lobby(&self) -> LobbyView {
        LobbyView {
            room_name: self.cfg.room_name.clone(),
            players: self
                .players
                .values()
                .map(|p| LobbyPlayer {
                    slot: p.slot,
                    name: p.name.clone(),
                    style: p.style,
                    ready: p.is_ready(),
                    link: p.link,
                    rtt_ms: if p.bot { None } else { p.peer.and_then(|k| self.transport.rtt_ms(k)) },
                    handicap: p.handicap,
                    bot: p.bot,
                })
                .collect(),
            pending: self
                .pending
                .iter()
                .map(|(&peer, p)| PendingPlayer {
                    peer,
                    link: link_kind(p.path),
                    awaiting_accept: p.needs_accept && !p.accepted && p.hello.is_some(),
                })
                .collect(),
            host_slot: self.host_slot(),
        }
    }

    /// The host player's own seat (by [`HostConfig::host_pubkey`], or the key
    /// of [`HostAuthority::set_presence_signer`] when that is not set).
    pub fn host_slot(&self) -> Option<Slot> {
        let key = self.controller_pubkey.or(self.cfg.host_pubkey)?;
        self.players.values().find(|p| p.persona.as_ref().is_some_and(|q| q.pubkey == key)).map(|p| p.slot)
    }

    /// The transport peer seated at `slot` (a person on a link; not a bot).
    /// The app names the chosen migration backup by it.
    pub fn peer_of_slot(&self, slot: Slot) -> Option<PeerKey> {
        self.players.get(&slot).filter(|p| !p.bot)?.peer
    }

    /// The player at `slot` came in through a nearby door, or is the host's
    /// own seat: the transport's finding, never a joiner's claim.
    pub fn seat_is_nearby(&self, slot: Slot) -> bool {
        self.players.get(&slot).and_then(|p| p.peer).is_some_and(|p| self.nearby_peers.contains(&p))
    }

    /// The runtime key and raw attestation the link proved for `slot`.
    pub fn persona(&self, slot: Slot) -> Option<&PeerPersona> {
        self.players.get(&slot)?.persona.as_ref()
    }

    /// Give the host's own seat a presence signature: `pubkey` is
    /// the host's runtime key (the one that signs the QUIC welcome) and
    /// `signer` signs a digest with it. The host signs the seat whose proven
    /// key is the host's ([`HostAuthority::host_slot`]) itself, so its own
    /// client need not. The host's key is [`HostConfig::host_pubkey`] when set,
    /// else `pubkey`; if both are set and differ the host signs nothing and
    /// logs an error. With neither no epochs are run: every client sees every
    /// seat unverified.
    #[cfg(feature = "native")]
    pub fn set_presence_signer(&mut self, pubkey: [u8; 32], signer: PresenceSigner) {
        if self.migration_frozen {
            log::warn!("[host] the lobby is held for arming: presence signer unchanged");
            return;
        }
        if self.controller_pubkey.is_none() {
            self.controller_pubkey = self.cfg.host_pubkey.or(Some(pubkey));
        }self.presence = Some(HostPresence { pubkey, signer: Some(signer) });
        if self.cfg.host_pubkey.is_some_and(|k| k != pubkey) {
            log::error!("[host] the presence signer's key is not HostConfig::host_pubkey: not signing the host seat");
        }
        self.epoch_dirty = true;
    }

    /// The id of the lobby epoch last sent (0: none yet).
    pub fn epoch_id(&self) -> u32 {
        self.epoch_id
    }

    /// The host key that goes in the presence digest and marks the host seat:
    /// the proven key ([`HostConfig::host_pubkey`]), else the signer's.
    fn presence_key(&self) -> Option<[u8; 32]> {
        self.authority_pubkey
            .or(self.cfg.host_pubkey).or(self.presence.as_ref().map(|p| p.pubkey))
    }

    fn presence_slot(&self) -> Option<Slot> {
        let key = self.presence_key()?;
        self.players
            .values()
            .find(|p| p.persona.as_ref().is_some_and(|q| q.pubkey == key))
            .map(|p| p.slot)
    }

    /// [`ToClient::HostKey`] for `peer`: the host's runtime key, signed by it
    /// over the key that signed `peer`'s welcome
    /// ([`HostTransport::welcome_key`], else the runtime key itself). `None`
    /// without a signer for the host key.
    fn host_key_binding(&self, peer: PeerKey) -> Option<ToClient> {
        let p = self.host_signer()?;
        let runtime = p.pubkey;
        let welcome = self.transport.welcome_key(peer).unwrap_or(runtime);
        let sig = p.sign_digest(&crate::presence::host_key_digest(&welcome, &runtime))?;
        Some(ToClient::HostKey { runtime, sig })
    }

    /// The signer, when it signs for the host key.
    fn host_signer(&self) -> Option<&HostPresence> {
        let key = self.presence_key()?;
        self.presence.as_ref().filter(|p| {
            #[cfg(feature = "native")]
            { p.pubkey == key && p.signer.is_some() }
            #[cfg(not(feature = "native"))]
            { let _ = (p,key); false }
        })
    }

    /// Why joiners were refused since the last call (persona check).
    pub fn take_refusals(&mut self) -> Vec<String> {
        std::mem::take(&mut self.refusals)
    }

    /// Migration setup from seated players since the last call, oldest first:
    /// each complete payload, or a record dropped for a protocol error. Surfaced
    /// only: the host acts on nothing, and a bad record never closes the link.
    pub fn take_migration(
        &mut self,
    ) -> Vec<(Slot, migration_wire::Received<proto::ToHostMigration>)> {
        std::mem::take(&mut self.migration_inbox)
    }

    /// Migration records dropped for a protocol error, all peers.
    pub fn migration_rejected(&self) -> u32 {
        self.migration_rejected
    }

    /// Migration entries dropped because their slot already had
    /// [`MAX_MIGRATION_PENDING`] waiting for [`HostAuthority::take_migration`].
    pub fn migration_dropped(&self) -> u32 {
        self.migration_dropped
    }

    /// Replace the tunables: the host's sanity checks use them at once, the
    /// next match starts with them. A running match keeps the `Start` it sent.
    pub fn set_tunables(&mut self, t: Tunables) -> Result<(), String> {
        if self.migration_frozen {
            return Err(HELD_FOR_ARMING.into());
        }
        crate::sanity::tunables_ok(&t)?;
        self.cfg.tunables = t;
        Ok(())
    }

    /// Seats held, people and bots.
    pub fn player_count(&self) -> usize {
        self.players.len()
    }

    /// Seated people (not bots).
    pub fn human_count(&self) -> usize {
        self.players.values().filter(|p| !p.bot).count()
    }

    /// Seated bots.
    pub fn bot_count(&self) -> usize {
        self.players.values().filter(|p| p.bot).count()
    }

    pub fn match_state(&self) -> Option<MatchStateView> {
        self.m.as_ref().map(|m| self.state_view(m))
    }

    pub fn results(&self) -> Option<&ResultsView> {
        self.results.as_ref()
    }

    /// The ledger: every ball id issued this match and its state.
    pub fn ledger(&self) -> Vec<(BallId, BallState)> {
        self.m.as_ref().map(|m| m.balls.iter().map(|(k, v)| (*k, *v)).collect()).unwrap_or_default()
    }

    /// The ledger's family for a ball (its own id unless it is a split child).
    pub fn family(&self, ball: BallId) -> Option<BallId> {
        self.m.as_ref().and_then(|m| m.families.get(&ball).copied())
    }

    pub fn counters(&self) -> &Counters {
        &self.counters
    }

    /// Invariant violations seen so far (first 50 kept), and the total count.
    pub fn violations(&self) -> (&[String], usize) {
        (&self.violations, self.violation_count)
    }

    pub fn summary(&self) -> MatchSummary {
        let m = self.m.as_ref();
        MatchSummary {
            completed: matches!(self.phase, HostPhase::Results | HostPhase::Ending)
                && m.is_some_and(|m| m.ended_at.is_some()),
            winner: m.and_then(|m| m.winner),
            mode: m.map(|m| format!("{:?}", m.mode)),
            players: m.map(|m| m.slots.len()).unwrap_or(self.players.len()),
            duration_ms: m
                .map(|m| m.ended_at.unwrap_or(self.now).saturating_sub(m.start_at))
                .unwrap_or(0),
            counters: self.counters.clone(),
            violation_count: self.violation_count,
            violations: self.violations.clone(),
            standings: self.results.as_ref().map(|r| r.standings.clone()).unwrap_or_default(),
        }
    }

    // ─── Commands ───────────────────────────────────────────────────────────

    /// Start a match with everyone in the lobby (2+ seats, bots counted). Duel for 2, Party for more.
    pub fn start(&mut self, now: u64) -> Result<(), String> {
        if self.migration_frozen {
            return Err(HELD_FOR_ARMING.into());
        }
        self.start_at(now, now + COUNTDOWN_MS, 0)
    }

    /// Start a match whose play begins at host time `start_at`. From the lobby
    /// that is `now + COUNTDOWN_MS` (the 3-2-1 is the game screen's). After a
    /// match the 3-2-1 already ran on the results screen, so `start_at` is the
    /// time it ended (already past): clients go straight to play, and `lead`
    /// ([`REMATCH_OPENING_LEAD_MS`]) delays the opening balls.
    fn start_at(&mut self, now: u64, start_at: u64, lead: u64) -> Result<(), String> {
        self.now = now;
        if !matches!(self.phase, HostPhase::Lobby | HostPhase::Results) {
            return Err("a match is already running".into());
        }
        let slots: Vec<Slot> = self.players.keys().copied().collect();
        if slots.len() < 2 {
            return Err("need at least 2 players".into());
        }
        let mode = if slots.len() == 2 { Mode::Duel } else { Mode::Party };
        let seed = self.rng.gen::<u64>();
        // A 3-2-1 other than the one this start ends (e.g. `start` from the results screen while one
        // runs, even in the same millisecond it began: a `lead` of 0 never ends one) is called off, so no phone believes its 3-2-1 was the match's.
        if self.rematch_at.take().is_some_and(|t| t != start_at || lead == 0) {
            self.broadcast(&ToClient::RematchCancelled);
        }
        self.rematch_reset = false;
        self.rematch_dirty = false;
        let lives = self.cfg.tunables.lives.min(255) as u8;
        self.match_count += 1;
        self.counters = Counters::default();
        self.violations.clear();
        self.violation_count = 0;
        self.results = None;
        let mut m = Match {
            mode,
            seed,
            slots: slots.clone(),
            info: self.players.values().map(|p| (p.slot, (p.name.clone(), p.style))).collect(),
            handicaps: self.players.values().map(|p| (p.slot, p.handicap)).collect(),
            start_at,
            start_sent_at: now,
            lives: slots.iter().map(|&s| (s, lives)).collect(),
            score: slots.iter().map(|&s| (s, 0)).collect(),
            alive: slots.iter().copied().collect(),
            connected: slots.iter().copied().collect(),
            eliminated: Vec::new(),
            out_by: BTreeMap::new(),
            balls: BTreeMap::new(),
            families: BTreeMap::new(),
            fixed_balls: self.cfg.initial_balls.map(|n| n.clamp(1, 4) as usize),
            next_ball: 1,
            next_hole: 0,
            last_snap_ms: BTreeMap::new(),
            live_count: 0,
            field_count: BTreeMap::new(),
            transit_count: BTreeMap::new(),
            split_high: BTreeMap::new(),
            split_bucket: BTreeMap::new(),
            live_ids: BTreeSet::new(),
            last_split: BTreeMap::new(),
            pending_respawns: Vec::new(),
            stats: BTreeMap::new(),
            last_bumper: HashMap::new(),
            grants: Vec::new(),
            delivery: 0,
            winner: None,
            ended_at: None,
            state_dirty: true,
            last_state: 0,
        };
        for p in self.players.values_mut() {
            p.ready = false;
        }
        let handicaps = slots.iter().map(|s| m.handicaps.get(s).copied().unwrap_or(HANDICAP_DEFAULT)).collect();
        let info = StartInfo { seed, mode, slots: slots.clone(), start_at, tunables: self.cfg.tunables.clone(), handicaps };
        self.phase = HostPhase::Countdown;
        self.started_at = Some(self.security_now());
        self.set_open(false);
        self.broadcast(&ToClient::Start(info));
        // Opening balls: on distinct random fields, staggered after the 3-2-1.
        let n = m.target(start_at);
        let mut order = slots.clone();
        order.shuffle(&mut self.rng);
        if let Some(i) = self.cfg.first_ball_to.and_then(|f| order.iter().position(|&s| s == f)) {
            order[..=i].rotate_right(1);
        }
        for i in 0..n {
            let to = order[i % order.len()];
            let arrive_at = start_at + 300 + lead + 400 * i as u64;
            self.spawn_ball(&mut m, to, arrive_at);
        }
        self.m = Some(m);
        self.lobby_dirty = true;
        log::info!("[host] match {} started: {mode:?}, {} players, seed {seed}", self.match_count, slots.len());
        Ok(())
    }

    /// The ready rules, once per frame after the frame's messages
    /// are read: in the lobby or on the results screen with 2+ seated players
    /// who are all ready (bots always are), start the 3-2-1; when that stops
    /// being true, cancel it; when something restarts it (`rematch_reset`), run
    /// it again from 3. At most one broadcast comes out of a frame, however
    /// many ready taps arrived in it. Pending joiners are not seated and do not
    /// count.
    fn eval_ready(&mut self) {
        let reset = std::mem::take(&mut self.rematch_reset);
        if !std::mem::take(&mut self.rematch_dirty) && !reset {
            return;
        }
        let may_count_down = match self.phase {
            HostPhase::Lobby => true,
            HostPhase::Results => self.cfg.auto_rematch,
            _ => false,
        };
        let mut all_ready = may_count_down && self.players.len() >= 2 && self.players.values().all(Player::is_ready);
        if all_ready {
            // A ready state the host can't confirm: someone who says they are ready but has been
            // silent (a dead phone) is not. Their ready is cleared, which stops the 3-2-1.
            let now = self.now;
            let mut cleared = false;
            for p in self.players.values_mut() {
                // A bot is the host's own and never goes silent.
                if !p.bot && now.saturating_sub(p.last_heard) > READY_SILENCE_MS {
                    log::info!("[host] slot {} is ready but silent for {} ms: not ready", p.slot, now - p.last_heard);
                    p.ready = false;
                    cleared = true;
                }
            }
            if cleared {
                self.lobby_dirty = true;
                all_ready = false;
            }
        }
        match (all_ready, self.rematch_at) {
            (true, None) => self.begin_rematch_countdown(),
            (true, Some(_)) if reset => self.begin_rematch_countdown(),
            (false, Some(_)) => self.cancel_rematch(),
            _ => {}
        }
    }

    /// Start (or restart) the rematch 3-2-1 from 3 and tell everyone.
    fn begin_rematch_countdown(&mut self) {
        let ends_at = self.now + COUNTDOWN_MS;
        self.rematch_at = Some(ends_at);
        self.rematch_sends += 1;
        log::info!("[host] everyone is ready: rematch 3-2-1 ends at {ends_at}");
        self.broadcast(&ToClient::RematchCountdown { ends_at });
    }

    /// Stop the rematch 3-2-1 (if one runs) and tell everyone.
    fn cancel_rematch(&mut self) {
        if self.rematch_at.take().is_some() {
            self.rematch_sends += 1;
            log::info!("[host] rematch 3-2-1 cancelled");
            self.broadcast(&ToClient::RematchCancelled);
        }
    }

    /// Back to the lobby, keeping everyone connected: clients leave their
    /// results screen, every Ready is cleared, and the room code / LAN beacon
    /// are advertised again so new players can join. `false`: the lobby is
    /// held for arming, and nothing changed.
    pub fn to_lobby(&mut self) -> bool {
        if self.migration_frozen {
            return false;
        }
        if matches!(self.phase, HostPhase::Countdown | HostPhase::Playing | HostPhase::Ending) {
            self.begin_post_match();
        }
        self.rematch_at = None;
        self.phase = HostPhase::Lobby;
        self.m = None;
        self.results = None;
        for p in self.players.values_mut() {
            p.ready = false;
        }
        self.recolor();
        self.broadcast(&ToClient::ToLobby);
        // Presence strikes are forgiven on each return to the lobby.
        for (peer, n) in std::mem::take(&mut self.presence_strikes) {
            if let Some(total) = self.bad_msgs.get_mut(&peer) {
                *total = total.saturating_sub(n);
            }
        }
        if self.human_count() < MAX_PLAYERS {
            self.set_open(true);
        }
        self.lobby_dirty = true;
        self.epoch_dirty = true;
        true
    }

    /// Give out looks: people first, then bots, each in the order
    /// they sat down. Each keeps the style it asked for unless that is
    /// [`Style::too_close`] to someone earlier; a person who is gets the nearest
    /// palette colour (solid) that is not too close to anyone earlier. A bot
    /// always has a solid palette colour, again not too close to anyone earlier,
    /// so it is never close to a person unless the palette has run out (then the last seat
    /// gets the colour farthest from everyone, which can still be close). Of two alike people
    /// the first to join keeps theirs. Called whenever the seats change in any state except a
    /// running match (`kick`, `on_left`, a join, `to_lobby`), and a player whose clash is gone
    /// goes back to their wanted style. Looks never change during a match.
    fn recolor(&mut self) {
        let mut order: Vec<(bool, u64, Slot)> = self.players.values().map(|p| (p.bot, p.seq, p.slot)).collect();
        order.sort_unstable();
        let mut earlier: Vec<Style> = Vec::new();
        for (_, _, slot) in order {
            let Some(p) = self.players.get_mut(&slot) else { continue };
            let want = if p.bot { Style::palette(p.wanted.nearest_palette()) } else { p.wanted };
            let style = if earlier.iter().any(|e| want.too_close(e)) { nearest_free_palette(&want, &earlier) } else { want };
            earlier.push(style);
            if p.style != style {
                p.style = style;
                self.lobby_dirty = true;
            }
        }
    }

    /// Remove a player from the lobby (lobby / results only). `false`: no
    /// such seat, another phase, or the lobby is held for arming.
    pub fn kick(&mut self, slot: Slot) -> bool {
        if self.migration_frozen || !matches!(self.phase, HostPhase::Lobby | HostPhase::Results) {
            return false;
        }
        if let Some(p) = self.players.remove(&slot) {
            if let Some(peer) = p.peer {
                self.peer_slot.remove(&peer);
                self.last_presence.remove(&peer);
                self.transport.kick(peer);
            }
            // The transport's later `Left` finds no seat: release it here, as a leave does.
            self.forget_slot_migration(slot);
            if let Some(m) = self.m.as_mut() {
                m.connected.remove(&slot);
                m.state_dirty = true;
            }
            if self.phase == HostPhase::Lobby {
                self.set_open(true);
            }
            self.lobby_dirty = true;
            self.recolor();
            // Bots are never epoch members: only a person's seat change starts an epoch.
            self.epoch_dirty |= !p.bot;
            // A seat left the results screen: the 3-2-1 stops, and restarts from 3 if the rest are all ready.
            self.rematch_reset = true;
            self.rematch_dirty = true;
            return true;
        }
        false
    }

    /// Drop a joiner who is still on the confirm screen (listed in
    /// [`LobbyView::pending`]). `false`: no such joiner, or the lobby is held
    /// for arming.
    pub fn kick_pending(&mut self, peer: PeerKey) -> bool {
        if self.migration_frozen {
            return false;
        }
        if self.pending.remove(&peer).is_some() {
            self.transport.kick(peer);
            self.lobby_dirty = true;
            return true;
        }
        false
    }

    /// Remove the person on `peer` politely: tell them why
    /// ([`ToClient::Removed`]), close their link without a ban, and free their
    /// seat. Unlike [`HostAuthority::kick`], which bans the key for the room's
    /// life and works only in the lobby and on the results screen, this works in
    /// any phase and the person may join again (a Keep whose invite was revoked:
    /// a new invite lets them back). A seated person in a running match is
    /// eliminated, as for any leaver. An app that predates `Removed` still shows
    /// "removed": the link closes with Fray's "kicked" code. A joiner on the
    /// confirm screen is dropped the same way.
    ///
    /// `false`: nobody by that key (a bot is the host's own and has no link to
    /// close), or the lobby is held for arming.
    pub fn remove_peer(&mut self, peer: PeerKey, reason: &str) -> bool {
        if self.migration_frozen {
            return false;
        }
        let seated = self.peer_slot.get(&peer).and_then(|s| self.players.get(s));
        if seated.is_some_and(|p| p.bot) || (seated.is_none() && !self.pending.contains_key(&peer)) {
            return false;
        }
        let reason: String = reason.chars().filter(|c| !c.is_control()).take(proto::MAX_REMOVED_REASON_CHARS).collect();
        self.send_peer(peer, &ToClient::Removed { reason });
        // Not a ban. Fray lets what was just sent flush before it closes the link.
        self.transport.disconnect(peer);
        self.on_left(peer);
        true
    }

    /// Hand a seated person a Keep's way back ([`ToClient::KeepPass`]): `host_key`
    /// is this host's own key and `secret` an invite bound to them. Send it once,
    /// after they are seated (a client only believes it from the host it
    /// connected to). `false`: that peer is not a seated person, or the lobby is
    /// held for arming.
    pub fn send_keep_pass(&mut self, peer: PeerKey, host_key: [u8; 32], secret: [u8; 32]) -> bool {
        if self.migration_frozen || !self.peer_slot.get(&peer).and_then(|s| self.players.get(s)).is_some_and(|p| !p.bot) {
            return false;
        }
        self.send_peer(peer, &ToClient::KeepPass { host_key, secret });
        true
    }

    /// The host turned the Bluetooth door off: drop every Bluetooth joiner
    /// still waiting to be let in (with or without a Hello). Dropped, not
    /// banned, and those already accepted or seated are untouched. Nothing
    /// happens while the lobby is held for arming (no joiner is waiting then:
    /// arming begins only with none, and later joins are held unread).
    pub fn drop_waiting_bluetooth(&mut self) {
        if self.migration_frozen {
            return;
        }
        let waiting: Vec<PeerKey> = self.pending.iter().filter(|(_, p)| p.needs_accept && !p.accepted).map(|(&k, _)| k).collect();
        for peer in waiting {
            self.pending.remove(&peer);
            self.transport.disconnect(peer);
            self.lobby_dirty = true;
        }
    }

    /// Bluetooth joiners that confirmed and wait for [`Self::accept_pending`]
    /// (or [`Self::kick_pending`]), oldest first.
    pub fn join_requests(&self) -> Vec<JoinRequest> {
        let mut v: Vec<(u64, JoinRequest)> = self
            .pending
            .iter()
            .filter(|(_, p)| p.needs_accept && !p.accepted)
            .filter_map(|(&peer, p)| {
                let h = p.hello.as_ref()?;
                Some((h.at, JoinRequest { peer, link: link_kind(p.path), persona: p.persona.clone(), hello_name: clean_name(&h.name) }))
            })
            .collect();
        v.sort_by_key(|(at, r)| (*at, r.peer));
        v.into_iter().map(|(_, r)| r).collect()
    }

    /// Let a pending Bluetooth joiner in. If it has said Hello it is seated
    /// now, otherwise when its Hello arrives. `false` if `peer` is not a
    /// pending joiner that needed this (LAN and WAN joiners never do), or
    /// the room is armed for host migration (or arming holds it frozen): an
    /// armed room's roster changes only through a committed session update.
    pub fn accept_pending(&mut self, peer: PeerKey) -> bool {
        if self.migration_armed() {
            return false;
        }
        // The captured transaction can advance security time before its game
        // update/expiry sweep. An Accept at that boundary must not revive an
        // already expired request.
        if self
            .pending
            .get(&peer)
            .is_some_and(|p| Self::pending_expiry(p, self.security_now()).is_some())
        {
            self.pending.remove(&peer);
            self.transport.confirm_timeout(peer);
            self.lobby_dirty = true;
            return false;
        }let Some(p) = self.pending.get_mut(&peer) else { return false ;};
        if !p.needs_accept || p.accepted {
            return false;
        }
        p.accepted = true;
        self.lobby_dirty = true;
        if p.hello.is_some() {
            let Some(Pending { path, persona, hello: Some(h), .. }) = self.pending.remove(&peer) else { return true };
            self.seat(peer, path, persona, &h.name, h.style, h.nonce, h.nonce_at);
        }
        true
    }

    /// Tell everyone the host is leaving.
    pub fn shutdown(&mut self) {
        self.migration_held.clear();
        self.transport.shutdown();
    }

    // ─── The frame ──────────────────────────────────────────────────────────

    fn security_now(&self) -> u64 {
        self.migration_security_ms.unwrap_or(self.now)
    }

    pub(crate) fn migration_set_security_time(
        &mut self,
        now_ms: u64,
    ) -> fray_session::checkpoint::Result<()> {
        if now_ms < self.security_now()
            || now_ms.checked_add(crate::presence::FREEZE_MAX_MS).is_none()
        {
            return Err(fray_session::checkpoint::Error::Bounds);
        }
        self.migration_security_ms = Some(now_ms);
        Ok(())
    }

    /// Capture the actual local monotonic clock before the activation pause.
    #[cfg(feature = "native")]
    pub fn migration_arm_clock(&mut self, security_ms: u64) -> fray_session::checkpoint::Result<()> {
        // Reuse the frame sample which established existing security times;
        // accepting another clock origin would release minimum gaps early.
        if self.migration_clock_anchor.is_some() || security_ms != self.security_now() {
            return Err(fray_session::checkpoint::Error::Conflict);
        }
        self.migration_set_security_time(security_ms)?;
        self.migration_clock_anchor = Some((self.now, security_ms));
        Ok(())
    }
    /// The game/security skew check for one batch, and the anchor it
    /// commits. Game time `logical_ms` must stay within the 250 ms budget of
    /// the anchor's game time plus the security time since it, either way.
    /// `held_ms` is the game time the driver's clock held back since the
    /// previous batch (`BatchTime::held_ms`): intentional frozen time,
    /// excluded from game time only. It moves the anchor's security
    /// component on, so it is not counted as skew, while security time
    /// itself stays real (no lifetime is extended). It can be at most the
    /// security time since the previous batch's sample, else it is refused
    /// as skew. The first batch of a clock anchors on its own sample, which
    /// already excludes the whole freeze: the hold is bounded there but not
    /// added.
    #[cfg(feature = "native")]
    pub(crate) fn migration_batch_clock(
        &self,
        logical_ms: u64,
        security_ms: u64,
        held_ms: u64,
        term: u64,
    ) -> fray_session::checkpoint::Result<(u64, u64)> {
        use fray_session::checkpoint::Error;
        if security_ms < self.security_now()
            || security_ms
                .checked_add(crate::presence::FREEZE_MAX_MS)
                .is_none()
        {
            return Err(Error::Bounds);
        }
        if held_ms > security_ms - self.security_now() {
            return Err(Error::Invalid(
                "migration game/security clock skew: hold past the security time",
            ));
        }
        let anchor = if !self.migration_clock_running {
            if term == 1 && self.migration_revalidated.is_none() {
                return Err(Error::Closed);
            }
            if term == 0
                && (self.migration_clock_anchor.is_none()
                    || security_ms.saturating_sub(self.security_now())
                        >= migration::ARMED_FIRST_COMMIT_MAX_MS)
            {
                return Err(Error::Closed);
            }
            (self.now, security_ms)
        } else {
            let (game, security) = self.migration_clock_anchor.ok_or(Error::Closed)?;
            (game, security.checked_add(held_ms).ok_or(Error::Bounds)?)
        };
        let expected = anchor
            .0
            .checked_add(security_ms.checked_sub(anchor.1).ok_or(Error::Bounds)?)
            .ok_or(Error::Bounds)?;
        if expected.abs_diff(logical_ms) > migration::MAX_GAME_GAP_MS {
            return Err(Error::Invalid("migration game/security clock skew"));
        }
        Ok(anchor)
    }

    pub(crate) fn migration_revalidate_security(
        &mut self,
        fence: fray_session::checkpoint::Hash,
        now_ms: u64,
    ) -> fray_session::checkpoint::Result<()> {
        use fray_session::checkpoint::Error;
        let saved = checkpoint::encode_component(self)?;
        let floor = self.epoch_id.checked_add(1).ok_or(Error::Bounds)?;
        if self.migration_revalidated.is_some()
            || fence == [0; 32]
            || now_ms.checked_add(crate::presence::FREEZE_MAX_MS).is_none()
        {
            return Err(Error::Bounds);
        }
        // All checks precede mutation and any captured control effect. Unknown
        // maximum lifetimes expire; only minimum-delay windows restart.
        self.migration_revalidated = Some(fence);
        self.migration_security_ms = Some(now_ms);
        self.migration_clock_anchor = Some((self.now, now_ms));
        self.migration_clock_running = false;
        for (peer, _) in std::mem::take(&mut self.pending) {
            self.transport.confirm_timeout(peer);
        }
        self.epoch_id = floor;
        self.migration_epoch_floor = Some(floor);
        self.epoch = None;
        self.epoch_dirty = true;
        self.last_epoch_at = Some(now_ms);
        self.post_match_epoch_at = None;
        self.started_at = None;
        self.migration_fresh_required = self
            .players
            .values()
            .filter(|p| p.persona.is_some())
            .map(|p| p.slot)
            .collect();
        for player in self.players.values_mut() {
            player.last_fresh = now_ms;
        }
        // Compare every serialized field against the exact restored state,
        // allowing only this enumerated security transition. Game/RNG/timers
        // and player/controller state cannot change through this seam.
        let mut expected: Self = checkpoint::decode_component(&saved)?;
        expected.pending.clear();
        expected.migration_revalidated = self.migration_revalidated;
        expected.migration_security_ms = self.migration_security_ms;
        expected.migration_clock_anchor = self.migration_clock_anchor;
        expected.migration_clock_running = self.migration_clock_running;
        expected.migration_epoch_floor = self.migration_epoch_floor;
        expected.migration_fresh_required = self.migration_fresh_required.clone();
        expected.epoch_id = self.epoch_id;
        expected.epoch = None;
        expected.epoch_dirty = self.epoch_dirty;
        expected.last_epoch_at = self.last_epoch_at;
        expected.post_match_epoch_at = self.post_match_epoch_at;
        expected.started_at = self.started_at;
        for (slot, player) in &mut expected.players {
            player.last_fresh = self.players.get(slot).ok_or(Error::Conflict)?.last_fresh;
        }
        if checkpoint::encode_component(&expected)? != checkpoint::encode_component(self)? {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    fn pending_expiry(p: &Pending, security_now: u64) -> Option<bool> {
        match (&p.hello, p.needs_accept && !p.accepted) {
            (Some(h), true) => {
                (security_now.saturating_sub(h.at) >= ACCEPT_TIMEOUT_MS).then_some(true)
            }
            _ => {
                let limit = if p.path == LinkPath::Bluetooth {
                    BT_PENDING_TIMEOUT_MS
                } else {
                    PENDING_TIMEOUT_MS
                };
                (security_now.saturating_sub(p.since) >= limit).then_some(false)
            }
        }
    }

    /// Apply retained reliable causes at the already installed game C. The
    /// caller owns a private restored authority and captures every output.
    /// Membership departures are supplied only after the reliable drain.
    #[cfg(feature = "native")]
    pub(crate) fn migration_recover_events(
        &mut self,
        security_ms: u64,
        events: &[HostNetEvent],
    ) -> decented_net::migration::Result<()> {
        use decented_net::migration::Error;
        if security_ms < self.security_now()
            || security_ms
                .checked_add(crate::presence::FREEZE_MAX_MS)
                .is_none()
            || events.len() > decented_net::migration::MAX_JOURNAL_RECORDS
        {
            return Err(Error::Bounds);
        }
        let bytes = events.iter().try_fold(0usize, |n, event| {
            let len = match event {
                HostNetEvent::Reliable { bytes, .. } => bytes.len(),
                _ => 0,
            };
            n.checked_add(len).ok_or(Error::Bounds)
        })?;
        if bytes > decented_net::migration::MAX_JOURNAL_BYTES {
            return Err(Error::Bounds);
        }
        if events.iter().any(|event| {
            !matches!(event,
                HostNetEvent::Reliable { peer, bytes } if self.peer_slot.contains_key(peer)
                    && bytes.len() <= decented_net::MAX_RELIABLE_LEN
            ) && !matches!(event, HostNetEvent::Left { peer } if self.peer_slot.contains_key(peer))
        }) {
            return Err(Error::Unauthorized);
        }
        self.migration_set_security_time(security_ms)?;
        for event in events {
            self.on_net(event.clone());
        }
        // Publish only views dirtied by these causes. No countdown, respawn,
        // timeout, automatic rematch or snapshot timer is advanced at C.
        if let Some(mut m) = self.m.take() {
            if m.state_dirty {
                m.state_dirty = false;
                m.last_state = self.now;
                self.broadcast(&ToClient::State(self.state_view(&m)));
            }
            self.m = Some(m);
        }
        let security_now = self.security_now();
        if self.epoch_dirty
            && self
                .last_epoch_at
                .is_none_or(|t| security_now >= t.saturating_add(crate::presence::MIN_EPOCH_GAP_MS))
        {
            self.epoch_dirty = false;
            self.send_epoch(security_now);
        }
        if self.lobby_dirty {
            self.lobby_dirty = false;
            self.broadcast(&ToClient::Lobby(self.lobby()));
        }
        Ok(())
    }

    /// Whether host-migration arming holds this lobby frozen.
    pub fn migration_frozen(&self) -> bool {
        self.migration_frozen
    }

    /// Whether arming holds this lobby frozen or the room is armed (its
    /// migration clock is anchored; a failed attempt clears that). No pending
    /// joiner is seated then: its seat would not be in the armed roster.
    pub(crate) fn migration_armed(&self) -> bool {
        self.migration_frozen || self.migration_clock_anchor.is_some()
    }

    /// Enter the frozen lobby boundary (host-migration arming).
    #[cfg(feature = "native")]
    pub(crate) fn migration_freeze(&mut self) {
        self.migration_frozen = true;
    }

    /// End the frozen lobby boundary. `held` reach the authority at the next
    /// `update`, in order, before anything newer and at that frame's time,
    /// as `update` would have read them. Nothing is read or sent here, so this
    /// is safe while the caller holds the room's transport.
    #[cfg(feature = "native")]
    pub(crate) fn migration_thaw(&mut self, held: impl IntoIterator<Item = HostNetEvent>) {
        self.migration_frozen = false;
        self.migration_held.extend(held);
    }

    /// A host-migration switch failed before the pin: for `window_ms` from
    /// the next `update` (on the clock `update` is given, which the thaw
    /// resumes), the room's opens and closes keep the LAN token its `Switch`
    /// handed the clients, so their fallback rejoin is admitted although the
    /// thaw's replayed `Left`s reopen a room that closed when it filled (and
    /// the last rejoin closes it again). After that, each open or close
    /// rotates the token again, as natively.
    #[cfg(feature = "native")]
    pub(crate) fn hold_lan_token_for(&mut self, window_ms: u64) {
        self.lan_token_hold_ms = Some(window_ms);
    }

    pub fn update(&mut self, now: u64) {
        if !self.begin_update(now) { return; }
        // Events held at a frozen arming boundary come first, stamped with this
        // frame's time, so silence and ready rules judge them as just heard.
        while let Some(ev) = self.migration_held.pop_front() {
            self.on_net(ev);
        }
        // A budget per frame: a burst from one peer can't stall the host's frame.
        for _ in 0..EVENTS_PER_UPDATE {
            let Some(ev) = self.transport.poll() else { break };
            self.on_net(ev);
        }
        self.finish_update();
    }

    fn begin_update(&mut self, now: u64) -> bool {
        if self.migration_frozen {
            // Host-migration arming holds the lobby still (see
            // `migration::HostArming`): nothing is read, ticked or sent, and
            // the clock does not move (the armed image is at this `now`).
            return false;
        }
        self.now = now;
        self.pongs.clear();
        self.split_replies.clear();
        if let Some(window) = self.lan_token_hold_ms.take() {
            self.lan_token_held_until = Some(now.saturating_add(window));
        }
        // The 3-2-1 (lobby or results) reached 0: the match starts at once, before this frame's messages
        // are read, so a "Not ready" that reaches the host after its 0 doesn't count.
        if matches!(self.phase, HostPhase::Lobby | HostPhase::Results) {
            // (not while the roster changed between frames, by the host's own Accept or Kick: judge that first,
            // which cancels or restarts the 3-2-1)
            if let Some(ends_at) = self.rematch_at.filter(|&t| now >= t && !self.rematch_reset && !self.rematch_dirty) {
                if now > ends_at + REMATCH_STALL_MS {
                    // The host itself stalled past the 0: the messages queued behind the stall were
                    // sent before the phones could know. Judge them first and count down again.
                    log::warn!("[host] frame {} ms late for the rematch 0: counting down again", now - ends_at);
                    self.rematch_reset = true;
                    self.rematch_dirty = true;
                } else if let Err(e) = self.start_at(now, ends_at, REMATCH_OPENING_LEAD_MS) {
                    log::warn!("[host] rematch could not start: {e}");
                    self.rematch_at = None;
                    self.broadcast(&ToClient::RematchCancelled);
                }
            }
        }
        true
    }

    fn finish_update(&mut self) {
        let now = self.now;
        self.flush_snapshot_relays();
        // Who is ready or seated is judged once per frame (one countdown or cancel broadcast at most).
        // A running 3-2-1 is also re-judged each frame: a silent ready player stops it.
        if self.rematch_at.is_some() {
            self.rematch_dirty = true;
        }
        self.eval_ready();
        let security_now = self.security_now();// (peer, was waiting for the host's Accept after saying Hello)
        let expired: Vec<(PeerKey, bool)> = self
            .pending
            .iter()
            .filter_map(|(&k, p)| {
                Self::pending_expiry (p, security_now).map(|host_never_answered|(k, host_never_answered))
            })
            .collect();
        for (peer, host_never_answered) in expired {
            // Dropped, not banned: they may simply have been slow. Either way
            // the joiner is told it took too long (and to try again); the
            // host's own screen just loses the row.
            if self.pending.remove(&peer).is_some() {
                if host_never_answered {
                    log::info!("[host] peer {peer} was not accepted within {} s; dropping", ACCEPT_TIMEOUT_MS / 1000);
                } else {
                    log::info!("[host] peer {peer} did not confirm in time; dropping");
                }
                self.transport.confirm_timeout(peer);
                self.lobby_dirty = true;
            }
        }
        if self.phase == HostPhase::Countdown && self.m.as_ref().is_some_and(|m| now >= m.start_at) {
            self.phase = HostPhase::Playing;
            if let Some(m) = self.m.as_mut() {
                m.state_dirty = true;
            }
        }
        if let Some(mut m) = self.m.take() {
            if matches!(self.phase, HostPhase::Countdown | HostPhase::Playing) {
                self.timeouts(&mut m, now);
                self.respawns(&mut m, now);
                if self.phase == HostPhase::Playing {
                    self.check_invariants(&m, now);
                }
            }
            if self.phase == HostPhase::Ending && m.ended_at.is_some_and(|t| now >= t + RESULTS_GRACE_MS) {
                let r = self.build_results(&m);
                self.broadcast(&ToClient::Results(r.clone()));
                self.results = Some(r);
                self.phase = HostPhase::Results;
                log::info!("[host] results sent");
            }
            if m.state_dirty || now >= m.last_state + STATE_EVERY_MS {
                m.state_dirty = false;
                m.last_state = now;
                let v = self.state_view(&m);
                self.broadcast(&ToClient::State(v));
            }
            self.m = Some(m);
        }
        if self.phase == HostPhase::Lobby && now >= self.last_lobby_rtt + LOBBY_RTT_EVERY_MS {
            self.last_lobby_rtt = now;
            self.lobby_dirty = true;
        }
        // Heartbeat: clients show a seat as present only for a short while
        // after an epoch, so the lobby keeps issuing them.
        if matches!(self.phase, HostPhase::Lobby | HostPhase::Results)
            && self.last_epoch_at.is_some_and(|t| security_now >= t + crate::presence::HEARTBEAT_MS)
        {
            self.epoch_dirty = true;
        }
        // The first post-match nonces, folded into one epoch.
        if self.post_match_epoch_at.is_some_and(|t| security_now >= t) {
            self.post_match_epoch_at = None;
            self.epoch_dirty = true;
        }
        // Churn is coalesced: at most one epoch per MIN_EPOCH_GAP_MS.
        if self.epoch_dirty && self.last_epoch_at.is_none_or(|t| security_now >= t + crate::presence::MIN_EPOCH_GAP_MS) {
            self.epoch_dirty = false;
            self.send_epoch(security_now);
        }
        if self.lobby_dirty {
            self.lobby_dirty = false;
            let l = self.lobby();
            self.broadcast(&ToClient::Lobby(l));
        }
    }

    /// Start a new lobby epoch over the seated players with a proven key, tell
    /// every seated client, and sign the host's own seat.
    fn send_epoch(&mut self, now: u64) {
        let Some(host_key) = self.presence_key() else { return ;
        };
        // Every entry must carry a nonce actually issued after revalidation.
        // Omitting an inherited seat or inventing its nonce would falsely
        // accuse an honest host on that client's own-entry checks.
        if !self.migration_fresh_required.is_empty() {
            return;
        }
        let Some(next) = self.epoch_id.checked_add(1) else {
            self.epoch = None;
            return;};
        self.last_epoch_at = Some(now);
        self.epoch_id = next;
        let all: Vec<EpochMember> = self
            .players
            .values()
            .filter_map(|p| {
                p.persona.as_ref().map(|q| EpochMember {
                    slot: p.slot,
                    pubkey: q.pubkey,
                    nonce: p.nonce,
                    // The seat vouches for the name and relays it sent; those are what we forward.
                    info: crate::presence::info_hash(&p.name, &proto::forwarded_relays(q.attestation.as_deref(), &q.inbox_relays)),
                })
            })
            .collect();
        // One key, one seat: seats sharing a key are left out (shown unverified).
        let members: Vec<EpochMember> =
            all.iter().filter(|m| all.iter().filter(|o| o.pubkey == m.pubkey).count() == 1).copied().collect();
        if members.len() != all.len() {
            log::warn!("[host] {} seat(s) share a key and are left out of epoch {}", all.len() - members.len(), self.epoch_id);
        }
        let digest = crate::presence::digest(&host_key, self.epoch_id, &members);
        let mut ep = Epoch { id: self.epoch_id, members: members.clone(), digest, sigs: BTreeMap::new() };
        // The host signs its own seat (the one holding its key), if it has one.
        let mut own: Option<(Slot, [u8; 64])> = None;
        match (self.host_signer(), self.presence_slot()) {
            (Some(hp), Some(slot)) if members.iter().any(|m| m.slot == slot && m.pubkey == hp.pubkey) => {
                let Some(sig) = hp.sign_digest(&digest) else { return; };
                if crate::presence::verify(&hp.pubkey, &digest, &sig) {
                    ep.sigs.insert(slot, sig);
                    own = Some((slot, sig));
                } else {
                    log::warn!("[host] the presence signer does not sign for the host key");
                }
            }
            _ => {
                #[cfg(feature = "native")]
                if self.presence.as_ref().is_some_and(|p| p.signer.is_some()) && self.host_signer().is_none() {
                    log::error!("[host] the presence signer's key is not the host key: not signing the host seat");
                }
            }
        }
        self.epoch = Some(ep);
        self.broadcast(&ToClient::Epoch { epoch_id: self.epoch_id, members });
        if let Some((slot, sig)) = own {
            self.broadcast(&ToClient::SeatPresence { slot, epoch_id: self.epoch_id, sig });
        }
    }

    /// A malformed or misbehaving message from `peer`: counted, and the peer
    /// is kicked after [`MAX_BAD_MESSAGES`].
    fn bad_message(&mut self, peer: PeerKey, why: &str) {
        self.strike(peer, why, false);
    }

    /// A bad message from a presence message (`Presence`, `Fresh`): counted
    /// like any other, and forgiven on the next `to_lobby`.
    fn presence_strike(&mut self, peer: PeerKey, why: &str) {
        self.strike(peer, why, true);
    }

    fn strike(&mut self, peer: PeerKey, why: &str, presence: bool) {
        self.counters.bad_input += 1;
        if presence {
            *self.presence_strikes.entry(peer).or_insert(0) += 1;
        }
        let n = self.bad_msgs.entry(peer).or_insert(0);
        *n += 1;
        if *n == 1 || n.is_power_of_two() {
            log::warn!("[host] bad message from {peer}: {why}");
        }
        if *n >= MAX_BAD_MESSAGES {
            log::warn!("[host] peer {peer} keeps sending garbage; kicking");
            self.drop_peer(peer);
        }
    }

    /// `ToHost::Presence` from the player in `slot`: verify it against the
    /// current epoch and relay it. Epoch ids
    /// from one peer must strictly increase; an older epoch is ignored
    /// silently (a slow link racing a change is not hostile); a future one, a
    /// repeat, a bad signature or a seat without a key counts as a bad message.
    fn on_presence(&mut self, peer: PeerKey, slot: Slot, epoch_id: u32, sig: [u8; 64]) {
        if self
            .migration_epoch_floor
            .is_some_and(|floor| epoch_id <= floor)
        {
            return;
        }// The host signs its own seat; a duplicate from that seat's client is
        // harmless and not counted against it.
        if self.host_signer().is_some() && Some(slot) == self.presence_slot() {
            return;
        }
        if epoch_id > self.epoch_id {
            return self.presence_strike(peer, "presence for an epoch that does not exist yet");
        }
        if self.last_presence.get(&peer).is_some_and(|&last| epoch_id <= last) {
            return self.presence_strike(peer, "presence epoch ids must increase");
        }
        self.last_presence.insert(peer, epoch_id);
        if epoch_id < self.epoch_id {
            return;
        }
        let Some(ep) = self.epoch.as_mut().filter(|e| e.id == epoch_id) else {
            return self.presence_strike(peer, "presence without an epoch");
        };
        let Some(member) = ep.members.iter().find(|m| m.slot == slot).copied() else {
            return self.presence_strike(peer, "presence from a seat without a proven key");
        };
        if ep.sigs.contains_key(&slot) {
            return self.presence_strike(peer, "second presence for one epoch");
        }
        if !crate::presence::verify(&member.pubkey, &ep.digest, &sig) {
            return self.presence_strike(peer, "presence signature does not verify");
        }
        ep.sigs.insert(slot, sig);
        self.broadcast(&ToClient::SeatPresence { slot, epoch_id, sig });
    }

    /// `ToHost::Fresh`: keep the newest nonce per member. Only in
    /// Lobby/Results and at most one per [`crate::presence::FRESH_MIN_GAP_MS`];
    /// anything else is a bad message, except the first one after a match
    ///, which also schedules the epoch that carries it. Otherwise a
    /// `Fresh` starts no epoch, except the one a successor asked the seat for
    /// (`migration_fresh_required`): that one is taken however soon after the
    /// promotion it comes, and lets the first epoch out.
    fn on_fresh(&mut self, peer: PeerKey, slot: Slot, nonce: [u8; 32]) {
        let phase = self.phase;
        let now = self.security_now();
        let asked = self.migration_fresh_required.contains(&slot);
        let Some(p) = self.players.get_mut(&slot) else { return ;};
        // The first Fresh after the match is exempt from both limits.
        let exempt = p.post_match && matches!(phase, HostPhase::Ending | HostPhase::Results | HostPhase::Lobby);
        if !exempt {
            if !matches!(phase, HostPhase::Lobby | HostPhase::Results) {
                // A `Fresh` already in flight when the host started the
                // match is not hostile.
                if self.started_at.is_some_and(|t| now <= t.saturating_add(crate::presence::PHASE_EDGE_GRACE_MS)) {
                    return;
                }
                return self.presence_strike(peer, "fresh nonce outside the lobby");
            }
            // The promotion restarted every seat's gap; the nonce it asked
            // for is not "too often" (the survivor rolls on its own clock).
            if !asked && now < p.last_fresh.saturating_add(crate::presence::FRESH_MIN_GAP_MS) {
                return self.presence_strike(peer, "fresh nonces too often");
            }
        }
        p.nonce = nonce;
        p.last_fresh = now;
        if self.migration_fresh_required.remove(&slot) {
            self.epoch_dirty = true;
        }
        if exempt {
            p.post_match = false;
            self.post_match_epoch_at.get_or_insert(now + crate::presence::POST_MATCH_COALESCE_MS);
        }
    }

    /// `ToHost::Fresh` from a Bluetooth joiner still waiting for the Accept:
    /// it keeps its held `Hello` nonce fresh, so the first epoch after the
    /// Accept carries a nonce under 15 s old on the joiner's clock (else the
    /// joiner cannot sign it and both sides show "unverified" until a
    /// heartbeat later). The same limit as a seated `Fresh`: at most one per
    /// [`crate::presence::FRESH_MIN_GAP_MS`], one held, and it starts no
    /// epoch; the clock carries into the seat. Anyone else not seated is
    /// ignored, as before.
    fn on_waiting_fresh(&mut self, peer: PeerKey, nonce: [u8; 32]) {
        let now = self.security_now();
        let Some(h) = self.pending.get_mut(&peer).filter(|p| p.needs_accept && !p.accepted).and_then(|p| p.hello.as_mut()) else {
            return;
        };
        if now < h.nonce_at.saturating_add(crate::presence::FRESH_MIN_GAP_MS) {
            return self.presence_strike(peer, "fresh nonces too often");
        }
        h.nonce = nonce;
        h.nonce_at = now;
    }

    fn on_net(&mut self, ev: HostNetEvent) {
        match ev {
            HostNetEvent::Joined { peer, path, persona, nearby } => {
                // A bot is the host's own loopback client: it has no persona to check (and gets none).
                let mut persona = if path == LinkPath::Bot { None } else { persona };
                let require = if path == LinkPath::Bot { None } else { self.cfg.require_persona.clone() };
                if let Some(check) = require {
                    let checked = check.check(persona.as_ref());
                    // Close by, in a room that lets guests in: seated by the key the link
                    // proved. An attestation that failed goes no further than here.
                    let guest = persona.as_mut().filter(|_| checked.is_err() && self.cfg.nearby_guests && nearby);
                    if let Some(p) = guest {
                        log::info!("[host] peer {peer} plays as a guest");
                        p.attestation = None;
                        p.inbox_relays.clear();
                    } else if let Err(why) = checked {
                        log::info!("[host] refusing peer {peer}: {why}");
                        self.refusals.push(why);
                        if self.refusals.len() > 16 {
                            self.refusals.remove(0);
                        }
                        self.send_peer(peer, &ToClient::Reject { reason: RejectReason::Unverified });
                        // Refused, not banned: they may sign in and come back.
                        self.transport.disconnect(peer);
                        return;
                    }
                }
                let needs_accept = path == LinkPath::Bluetooth;
                if nearby {
                    self.nearby_peers.insert(peer);
                } else {
                    self.nearby_peers.remove(&peer);
                }
                self.pending.insert(peer, Pending { path, since: self.security_now(), persona, needs_accept, accepted: false, hello: None });
                self.lobby_dirty = true;
            }
            HostNetEvent::Left { peer } => self.on_left(peer),
            HostNetEvent::Reliable { peer, bytes } => match proto::decode::<ToHost>(&bytes) {
                Ok(msg) => self.on_msg(peer, msg),
                Err(WireError::Version(v)) => {
                    log::warn!("[host] peer {peer} speaks protocol {v}; refusing");
                    self.send_peer(peer, &ToClient::Reject { reason: RejectReason::Version });
                    // Refused, not banned: they may come back once updated.
                    self.transport.disconnect(peer);
                }
                Err(e) => self.bad_message(peer, &format!("{e:?}")),
            },
            HostNetEvent::Lossy { peer, bytes } => {
                let Some(&slot) = self.peer_slot.get(&peer) else { return };
                if !matches!(self.phase, HostPhase::Countdown | HostPhase::Playing) {
                    return;
                }
                if let Ok(ToHost::Snapshot(snap)) = proto::decode::<ToHost>(&bytes) {
                    if snap.owner != slot || self.m.as_ref().is_none_or(|m| m.seed != snap.rocks.epoch) {
                        return;
                    }
                    let elapsed = self.m.as_ref().map_or(0, |m| self.now.saturating_sub(m.start_at));
                    if !crate::sanity::snapshot_ok(&snap, &self.cfg.tunables, elapsed) {
                        self.counters.bad_input += 1;
                        return;
                    }
                    // Its field time must strictly advance: an equal or older one is
                    // dropped (counted as bad input) and refreshes nothing.
                    if let Some(m) = self.m.as_mut() {
                        if m.last_snap_ms.get(&slot).is_some_and(|&t| snap.time_ms <= t) {
                            self.counters.bad_input += 1;
                            return;
                        }
                        m.last_snap_ms.insert(slot, snap.time_ms);
                    }
                    // At most ~12 Hz per player, whatever the sender does.
                    if self.last_snapshot.get(&slot).is_some_and(|&t| self.now < t + SNAPSHOT_RELAY_MIN_MS) {
                        self.counters.snapshots_throttled += 1;
                        // A migration batch delivers every view in number order at one
                        // instant: a newer view replaces the one held for this player.
                        if self.snapshot_hold.as_ref().is_some_and(|h| h.contains_key(&slot)) {
                            if let Some(plan) = self.snapshot_relay_plan(slot, snap) {
                                if let Some(hold) = self.snapshot_hold.as_mut() {
                                    hold.insert(slot, plan);
                                }
                            }
                        }
                        return;
                    }
                    self.last_snapshot.insert(slot, self.now);
                    let Some((peers, out)) = self.snapshot_relay_plan(slot, snap) else { return };
                    if let Some(hold) = self.snapshot_hold.as_mut() {
                        hold.insert(slot, (peers, out));
                        return;
                    }
                    self.send_snapshot_relay(peers, out);
                }
            }
        }
    }

    /// Who gets a player's snapshot, and its bytes. Relay as-is to everyone else,
    /// except bots: a bot never reads another field's snapshot (its ghost target
    /// comes from the match state).
    fn snapshot_relay_plan(&self, slot: Slot, snap: twang_core::FieldSnapshot) -> Option<(Vec<PeerKey>, Vec<u8>)> {
        let peers: Vec<PeerKey> =
            self.players.values().filter(|p| p.slot != slot && !p.bot).filter_map(|p| p.peer).collect();
        let out = proto::encode(&ToClient::Snapshot(snap)).ok()?;
        Some((peers, out))
    }

    fn send_snapshot_relay(&mut self, peers: Vec<PeerKey>, out: Vec<u8>) {
        for p in peers {
            self.transport.send_lossy(p, out.clone());
            self.counters.snapshots_relayed += 1;
        }
    }

    /// Migration only: hold snapshot relays through the next event drain.
    #[cfg(feature = "native")]
    pub(crate) fn migration_hold_snapshot_relays(&mut self) {
        self.snapshot_hold = Some(BTreeMap::new());
    }

    /// Send what the drain held: one snapshot per player, the newest.
    fn flush_snapshot_relays(&mut self) {
        for (peers, out) in std::mem::take(&mut self.snapshot_hold).into_iter().flatten().map(|(_, v)| v) {
            self.send_snapshot_relay(peers, out);
        }
    }

    /// An explicit host-side departure in an armed room: the seated `peer`
    /// is kicked whatever the phase (the in-match form of [`Self::kick`]).
    /// `LivePrimary` departs a player parked past its grace this way.
    #[cfg(feature = "native")]
    pub(crate) fn migration_depart(&mut self, peer: PeerKey) {
        self.drop_peer(peer);
    }

    /// Kick a peer whatever its state (pending or seated).
    fn drop_peer(&mut self, peer: PeerKey) {
        if self.pending.remove(&peer).is_some() {
            self.transport.kick(peer);
            self.lobby_dirty = true;
            return;
        }
        self.transport.kick(peer);
        self.on_left(peer);
    }

    /// A seat is gone (left or kicked): the epoch no longer waits for its
    /// `Fresh`, and its queued migration setup goes with it.
    fn forget_slot_migration(&mut self, slot: Slot) {
        self.migration_fresh_required.remove(&slot);
        self.migration_inbox.retain(|(s, _)| *s != slot);
    }

    fn on_left(&mut self, peer: PeerKey) {
        self.bad_msgs.remove(&peer);
        self.migration_rx.remove(&peer);
        self.presence_strikes.remove(&peer);
        self.last_presence.remove(&peer);
        self.nearby_peers.remove(&peer);
        if self.pending.remove(&peer).is_some() {
            self.lobby_dirty = true;
        }
        let Some(slot) = self.peer_slot.remove(&peer) else { return ;};
        self.forget_slot_migration(slot);
        log::info!("[host] slot {slot} disconnected");
        let was_bot = self.players.remove(&slot).is_some_and(|p| p.bot);
        self.lobby_dirty = true;
        // The seated set changed (a bot is never an epoch member, so its leaving
        // does not count). During a match presence is not re-checked; `to_lobby`
        // starts a new epoch.
        if !was_bot && matches!(self.phase, HostPhase::Lobby | HostPhase::Results) {
            self.epoch_dirty = true;
        }
        if let Some(mut m) = self.m.take() {
            m.connected.remove(&slot);
            if m.alive.contains(&slot) && matches!(self.phase, HostPhase::Countdown | HostPhase::Playing) {
                self.eliminate(&mut m, slot, true);
            }
            m.state_dirty = true;
            self.m = Some(m);
        }
        // Colours follow the seats in every state, so a pushed player gets their own back.
        // A running match keeps its looks.
        if matches!(self.phase, HostPhase::Lobby | HostPhase::Results) {
            self.recolor();
        }
        if self.phase == HostPhase::Lobby {
            self.set_open(true);
        }
        // Someone left the results screen: the 3-2-1 stops, and restarts from 3 if the rest are all ready.
        self.rematch_reset = true;
        self.rematch_dirty = true;
    }

    /// One migration envelope part from a seated peer: reassemble, and surface
    /// a complete payload or a dropped record. Counted with its own counter, not
    /// as a strike: it never closes the link.
    fn on_migration(&mut self, peer: PeerKey, part: proto::MigrationPart) {
        use migration_wire::Received;
        let Some(&slot) = self.peer_slot.get(&peer) else {
            return;
        };
        let got = match self.migration_rx.entry(peer).or_default().receive(part) {
            Ok(Some(msg)) => Received::Payload(msg),
            Ok(None) => return,
            Err(why) => {
                self.migration_rejected = self.migration_rejected.saturating_add(1);
                log::warn!("[host] migration record from slot {slot} dropped: {why:?}");
                Received::Rejected(why)
            }
        };
        if self
            .migration_inbox
            .iter()
            .filter(|(s, _)| *s == slot)
            .count()
            >= MAX_MIGRATION_PENDING
        {
            self.migration_dropped = self.migration_dropped.saturating_add(1);
            log::warn!("[host] slot {slot} has {MAX_MIGRATION_PENDING} migration entries waiting: dropping its newest");
            return;
        }
        self.migration_inbox.push((slot, got));
    }

    fn on_msg(&mut self, peer: PeerKey, msg: ToHost) {
        // Migration setup is surfaced, never game input: not even liveness.
        if let ToHost::Migration(part) = msg {
            return self.on_migration(peer, part);
        }
        if let Some(p) = self.peer_slot.get(&peer).and_then(|s| self.players.get_mut(s)) {
            p.last_heard = self.now;
        }
        if let ToHost::Hello { name, style, nonce } = &msg {
            self.on_hello(peer, name, *style, *nonce);
            return;
        }
        if let ToHost::Ping { id, client_t } = msg {
            // A stranger waiting at the Bluetooth door is told nothing, not
            // even the host's clock.
            if self.pending.get(&peer).is_some_and(|p| p.needs_accept && !p.accepted) {
                return;
            }
            // A burst past an honest sync round goes unanswered.
            let sent = self.pongs.entry(peer).or_insert(0);
            if *sent >= PONGS_PER_UPDATE {
                return;
            }
            *sent += 1;
            self.send_peer(peer, &ToClient::Pong { id, client_t, host_t: self.now });
            return;
        }
        if let ToHost::Fresh { nonce } = msg {
            if self.pending.contains_key(&peer) {
                return self.on_waiting_fresh(peer, nonce);
            }
        }
        let Some(&slot) = self.peer_slot.get(&peer) else { return };
        match msg {
            ToHost::Ready(r) => {
                // Only the lobby and the results screen use it; once a match runs a late tap doesn't count.
                // A bot is always ready: nothing it sends changes that.
                if !matches!(self.phase, HostPhase::Lobby | HostPhase::Results) || self.players.get(&slot).is_some_and(|p| p.bot) {
                    return;
                }
                if let Some(p) = self.players.get_mut(&slot) {
                    p.ready = r;
                    self.lobby_dirty = true;
                }
                // A "Not ready" restarts a running 3-2-1 from 3 (or cancels it); judged once, at the end of the frame.
                self.rematch_reset |= !r;
                self.rematch_dirty = true;
            }
            // Liveness only (the stamp was taken above).
            ToHost::StillReady => {}
            ToHost::SetHandicap(t) => {
                // Lobby only: it is fixed once the match starts. A bot's is always 1.0.
                if self.phase != HostPhase::Lobby || self.players.get(&slot).is_some_and(|p| p.bot) {
                    return;
                }
                let clamped = clamp_handicap(t);
                if clamped != t {
                    log::warn!("[host] slot {slot} sent handicap {t}: clamped to {clamped}");
                }
                if let Some(p) = self.players.get_mut(&slot) {
                    if p.handicap != clamped {
                        p.handicap = clamped;
                        self.lobby_dirty = true;
                    }
                }
            }
            ToHost::Stats(s) => {
                if let Some(m) = self.m.as_mut() {
                    m.stats.insert(slot, s);
                }
            }
            ToHost::Snapshot(_) => {}
            ToHost::Presence { epoch_id, sig } => self.on_presence(peer, slot, epoch_id, sig),
            ToHost::Fresh { nonce } => self.on_fresh(peer, slot, nonce),
            other => {
                if !matches!(self.phase, HostPhase::Countdown | HostPhase::Playing) {
                    return;
                }
                let Some(mut m) = self.m.take() else { return };
                self.on_play_msg(&mut m, slot, other);
                self.m = Some(m);
            }
        }
    }

    fn on_hello(&mut self, peer: PeerKey, name: &str, style: Style, nonce: [u8; 32]) {
        // Whatever arrives is pulled inside the brightness floor: a modified client cannot send an invisible colour.
        let style = crate::sanity::style(style);
        let security_now = self.security_now();if self.peer_slot.contains_key(&peer) {
            return;
        }
        if self
            .pending
            .get(&peer)
            .is_some_and(|p| Self::pending_expiry(p, security_now).is_some())
        {
            self.pending.remove(&peer);
            self.transport.confirm_timeout(peer);
            self.lobby_dirty = true;return;
        }
        let Some(p) = self.pending.get_mut(&peer) else { return ;};
        if p.needs_accept && !p.accepted {
            // Bluetooth: anyone in range can open a link. Hold the Hello until
            // the host taps Accept; nobody is seated, told the roster or counted.
            if p.hello.is_none() {
                p.hello = Some(PendingHello { name: name.to_string(), style, nonce, at: security_now, nonce_at: security_now, });
                self.lobby_dirty = true;
            }
            return;
        }
        let Some(Pending { path, persona, .. }) = self.pending.remove(&peer) else { return ;};
        let now = security_now;
        self.seat(peer, path, persona, name, style, nonce, now);
    }

    /// Give a pending peer (that said Hello and is allowed in) a seat, or the
    /// reason it cannot have one. `nonce_at`: when the host took `nonce`, so
    /// the `Fresh` rate limit runs on from there instead of restarting.
    #[allow(clippy::too_many_arguments)]
    fn seat(&mut self, peer: PeerKey, path: LinkPath, persona: Option<PeerPersona>, name: &str, style: Style, nonce: [u8; 32], nonce_at: u64) {
        // An armed room's roster is fixed by its committed membership (a
        // joiner held at the arming boundary, or arriving after, has no seat
        // in it): refused like a match in progress.
        if self.phase != HostPhase::Lobby || self.migration_armed() {
            self.send_peer(peer, &ToClient::Reject { reason: RejectReason::InProgress });
            // Refused, not banned: they may join the next lobby (rematch).
            self.transport.disconnect(peer);
            return;
        }
        let bot = path == LinkPath::Bot;
        let mut free = (0..MAX_PLAYERS as Slot).find(|s| !self.players.contains_key(s));
        if free.is_none() && !bot {
            // Full: a person takes the most recently added bot's seat, so bots never keep a person out.
            let newest = self.players.values().filter(|p| p.bot).max_by_key(|p| p.seq).map(|p| p.slot);
            if let Some(b) = newest {
                log::info!("[host] lobby full: bot in slot {b} makes way for a person");
                self.kick(b);
                free = Some(b);
            }
        }
        let Some(slot) = free else {
            self.send_peer(peer, &ToClient::Reject { reason: RejectReason::Full });
            // Refused, not banned: they may come back when a seat frees up.
            self.transport.disconnect(peer);
            return;
        };
        let link = link_kind(path);
        // A bot has no persona, whatever the link says.
        let persona = if bot { None } else { persona };
        self.seats_taken += 1;
        let seq = self.seats_taken;
        self.players.insert(
            slot,
            Player { slot, peer: Some(peer), name: clean_name(name), style, wanted: style, ready: false, link, handicap: HANDICAP_DEFAULT, persona, nonce, last_fresh: nonce_at, post_match: false, last_heard: self.now, bot, seq },
        );
        self.recolor();
        // Bots are never epoch members: only a person joining starts an epoch.
        self.epoch_dirty |= !bot;
        // A new seat stops a running lobby 3-2-1 (a person needs their own ready; a bot restarts it from 3).
        self.rematch_reset = true;
        self.rematch_dirty = true;
        self.peer_slot.insert(peer, slot);
        // Bluetooth: the joiner knows the host only by the door key that
        // signed its welcome. Now that it is let in, bind the runtime key (the
        // one the presence digest uses) to that key, before the seat.
        if path == LinkPath::Bluetooth {
            match self.host_key_binding(peer) {
                Some(msg) => self.send_peer(peer, &msg),
                None => log::warn!("[host] no presence signer: the Bluetooth joiner in slot {slot} gets no host key"),
            }
        }
        self.send_peer(peer, &ToClient::Welcome { slot });
        // Everyone already seated, to the newcomer; the newcomer, to everyone.
        let others: Vec<Slot> = self.players.keys().copied().filter(|&s| s != slot).collect();
        for s in others {
            for msg in self.persona_msgs(s) {
                self.send_peer(peer, &msg);
            }
        }
        for msg in self.persona_msgs(slot) {
            self.broadcast(&msg);
        }
        self.lobby_dirty = true;
        log::info!("[host] slot {slot} joined ({} players)", self.players.len());
        // Only people close the door: a bot gives way to the next person.
        if self.human_count() >= MAX_PLAYERS {
            self.set_open(false);
        }
    }

    fn on_play_msg(&mut self, m: &mut Match, slot: Slot, msg: ToHost) {
        match msg {
            ToHost::BallArrived { ball } => match m.balls.get(&ball).copied() {
                Some(BallState::InTransit { to, .. }) if to == slot => {
                    m.set_ball(ball, BallState::OnField(slot));
                }
                Some(BallState::Dead) => self.stale(slot, ball, "arrived"),
                None if m.is_stale_split(slot, ball) => self.stale(slot, ball, "arrived"),
                other => self.violation(format!("slot {slot} reports ball {ball} arrived but ledger has {other:?}")),
            },
            ToHost::BallExit { ball, via, velocity, power, last_hitter, family: claimed, sent_at } => {
                match m.balls.get(&ball).copied() {
                    Some(BallState::OnField(s)) if s == slot => {}
                    Some(BallState::Dead) => return self.stale(slot, ball, "exit"),
                    // A split child the host refused (and told the sender to drop).
                    None if m.is_stale_split(slot, ball) => return self.stale(slot, ball, "exit"),
                    other => {
                        return self.violation(format!(
                            "slot {slot} reports ball {ball} exited but ledger has {other:?}"
                        ))
                    }
                }
                // The ledger's family is the truth; a client's claim is only checked.
                let family = m.families.get(&ball).copied().unwrap_or(ball);
                if claimed != family {
                    log::warn!(
                        "[host] slot {slot} says ball {ball} is family {claimed}, ledger says {family}; using the ledger's"
                    );
                    self.counters.bad_input += 1;
                }
                // Routing is `opponents()` and nothing else: a lane exit must name an
                // opponent of the sender; a dimension-hole sink goes to all of them.
                let alive = m.alive_vec();
                let opps = opponents(&alive, slot);
                let (lane_slot, exit_x, lane_geometry) = match via {
                    Exit::Lane { slot: p, x, index, count } => (p, x, (index, count)),
                    Exit::Dimension { window } => {
                        return self.on_dimension_exit(m, slot, ball, window, velocity, power, sent_at);
                    }
                };
                // The sender's own lane geometry (index, count): it chose the lane,
                // so it decides where in it the ball was. It may be a step behind
                // the host's after an elimination, which is honest; nonsense is not.
                let sender_lane = if lane_geometry.0 < lane_geometry.1 {
                    Some((lane_geometry.0 as usize, lane_geometry.1 as usize))
                } else {
                    log::warn!("[host] slot {slot} sent ball {ball} out of a lane that does not exist");
                    self.counters.bad_input += 1;
                    None
                };
                // Never forward a float we wouldn't run ourselves: non-finite
                // numbers retire the ball (it is respawned like a goal ball);
                // speed is capped and positions clamped to the field.
                let (Some(velocity), true) =
                    (crate::sanity::cap_speed(velocity, crate::sanity::arrival_cap(&self.cfg.tunables)), exit_x.is_finite())
                else {
                    log::warn!("[host] slot {slot} sent a non-finite hand-off for ball {ball}; retiring it");
                    self.counters.bad_input += 1;
                    m.set_ball(ball, BallState::Dead);
                    self.on_ball_dead(m);
                    return;
                };
                let exit_x = exit_x.clamp(0.0, self.cfg.tunables.field_w);
                // A lane that is not an opponent's goes to a random opponent,
                // mirrored across the edge.
                let target = if opps.contains(&lane_slot) {
                    Some(lane_slot)
                } else {
                    // Eliminated while the ball was in the air is an honest race;
                    // naming yourself or a seat that is not in the match is not.
                    if lane_slot == slot || !m.slots.contains(&lane_slot) {
                        log::warn!("[host] slot {slot} sent ball {ball} out of lane {lane_slot}, which is not an opponent's");
                        self.counters.bad_input += 1;
                    }
                    self.random_opponent(m, slot)
                };
                let lane_exit = target == Some(lane_slot);
                let Some(to) = target else {
                    // Nobody to send it to (the match is ending): retire it.
                    m.set_ball(ball, BallState::Dead);
                    return;
                };
                let t = &self.cfg.tunables;
                let lane = arrival_lane(&alive, slot, to, exit_x, lane_exit, sender_lane, t.field_w);
                let x_in = lane.map_or(t.field_w - exit_x, |l| l.x(t.field_w));
                // The sender names the last hitter; a seat outside the match is nobody.
                let last_hitter = last_hitter.filter(|h| m.slots.contains(h));
                let entry = BallEntry::arriving(ball, x_in, velocity, power, last_hitter).with_family(family);
                // arrive_at = sent_at + transit_min, with sent_at kept sane.
                let sent_at = sent_at.clamp(self.now.saturating_sub(2000), self.now);
                let arrive_at = sent_at + t.transit_min_ms as u64;
                let deadline = arrive_at + (t.in_transit_timeout * 1000.0) as u64;
                m.set_ball(ball, BallState::InTransit { to, arrive_at, deadline });
                self.counters.handoffs += 1;
                self.send_slot(to, &ToClient::BallEnter { entry, from: Some(slot), arrive_at, lane });
            }
            ToHost::GoalConceded { ball, last_hitter } => {
                match m.balls.get(&ball).copied() {
                    Some(BallState::OnField(s)) if s == slot => {}
                    Some(BallState::Dead) => return self.stale(slot, ball, "goal"),
                    None if m.is_stale_split(slot, ball) => return self.stale(slot, ball, "goal"),
                    other => {
                        return self.violation(format!(
                            "slot {slot} reports a goal with ball {ball} but ledger has {other:?}"
                        ))
                    }
                }
                m.set_ball(ball, BallState::Dead);
                self.counters.goals += 1;
                if let Some(l) = m.lives.get_mut(&slot) {
                    *l = l.saturating_sub(1);
                }
                if let Some(h) = last_hitter {
                    if h != slot {
                        if let Some(sc) = m.score.get_mut(&h) {
                            *sc += 1;
                        }
                    }
                }
                m.state_dirty = true;
                self.on_ball_dead(m);
                if m.lives.get(&slot) == Some(&0) && m.alive.contains(&slot) {
                    if let Some(h) = last_hitter.filter(|&h| h != slot && m.slots.contains(&h)) {
                        m.out_by.insert(slot, h);
                    }
                    self.eliminate(m, slot, false);
                }
            }
            ToHost::BallSplit { parent, child } => {
                let family = match m.balls.get(&parent) {
                    Some(BallState::OnField(s)) if *s == slot => m.families.get(&parent).copied(),
                    _ => None,
                };
                let n = split_id_n(child);
                let ok_child = split_id_owner(child) == Some(slot) && !m.balls.contains_key(&child);
                // Plausibility: counters only go up, a parent cannot
                // split again before it could have got back to the band, and a
                // field holds a bounded number of balls, and a slot's splits are rate
                // limited by a token bucket.
                let fresh_n = m.split_high.get(&slot).is_none_or(|&h| n > h);
                let cooled = m
                    .last_split
                    .get(&parent)
                    .is_none_or(|&at| self.now.saturating_sub(at) >= SPLIT_COOLDOWN_MS);
                let room = m.live_for(slot) < MAX_LIVE_PER_FIELD;
                let tokens = m.split_tokens(slot, self.now);
                let allowed = tokens >= TOKEN;
                let (Some(family), true, true, true, true, true) = (family, ok_child, fresh_n, cooled, room, allowed)
                else {
                    log::warn!("[host] slot {slot}: refused split of {parent} into {child}");
                    self.counters.bad_input += 1;
                    // The sender's sim has made a ball the host will not know:
                    // have it dropped (unless that id is a ball the host does know),
                    // up to a bound per update.
                    let sent = self.split_replies.entry(slot).or_insert(0);
                    if !m.balls.contains_key(&child) && *sent < SPLIT_REPLIES_PER_UPDATE {
                        *sent += 1;
                        self.send_slot(slot, &ToClient::RemoveBall { ball: child });
                    }
                    return;
                };
                m.set_ball(child, BallState::OnField(slot));
                m.families.insert(child, family);
                m.split_high.insert(slot, n);
                m.split_bucket.insert(slot, SplitBucket { milli: tokens - TOKEN, at: self.now });
                let now = self.now;
                m.last_split.retain(|_, &mut at| now.saturating_sub(at) < SPLIT_COOLDOWN_MS);
                m.last_split.insert(parent, now);
                self.counters.splits += 1;
                m.state_dirty = true;
            }
            ToHost::BallFused { kept, gone } => {
                let on_field = |id: BallId| matches!(m.balls.get(&id), Some(BallState::OnField(s)) if *s == slot);
                let same_family = m.families.contains_key(&kept) && m.families.get(&kept) == m.families.get(&gone);
                // The lower id survives (as in the sim): split ids have the top bit set.
                if kept >= gone || !on_field(kept) || !on_field(gone) || !same_family {
                    log::warn!("[host] slot {slot}: refused fuse of {gone} into {kept}");
                    self.counters.bad_input += 1;
                    // The sender's sim holds only `kept` now (it absorbed `gone`). If
                    // `kept` is not a ball the host has on that field (Dead, e.g. timed
                    // out in transit; or a split child the host never recorded), the
                    // recorded `gone` no longer exists there: retire it, or it would be
                    // a phantom for good. Drop `kept` there too, unless the host already
                    // told the sender to (it is in the ledger as Dead).
                    if kept < gone && on_field(gone) && !on_field(kept) {
                        let kept_dead = m.balls.get(&kept) == Some(&BallState::Dead) && same_family;
                        let kept_unknown = !m.balls.contains_key(&kept) && split_id_owner(kept) == Some(slot);
                        if kept_dead || kept_unknown {
                            if kept_unknown {
                                self.send_slot(slot, &ToClient::RemoveBall { ball: kept });
                            }
                            m.set_ball(gone, BallState::Dead);
                            self.on_ball_dead(m);
                            m.state_dirty = true;
                        }
                    }
                    return;
                }
                m.set_ball(gone, BallState::Dead);
                self.counters.fuses += 1;
                m.state_dirty = true;
                // A fuse does not respawn anything by itself, but it can leave the
                // field short (a replacement was put off while a split ball covered
                // for it): top that up after the usual respawn delay, as after a goal.
                self.on_ball_dead(m);
            }
            ToHost::Shards(chips) => {
                if self.phase != HostPhase::Playing { return; }
                m.forget_old_rocks(self.now);
                if let Some((target, delivery)) = m.authorize_shards(slot, &chips, &self.cfg.tunables) {
                    // Chunks are proof enough that their rock has gone.
                    if m.rock_broken(slot, chips[0].placement, self.now) { m.state_dirty = true; }
                    self.send_slot(target, &ToClient::Shards { delivery, chips });
                } else {
                    self.counters.bad_input += 1;
                }
            }
            ToHost::RockBroken { epoch, serial } => {
                // Late news of a rock on a field that has ended is nobody's fault.
                if epoch == m.seed && self.phase == HostPhase::Playing && m.rock_broken(slot, serial, self.now) {
                    m.state_dirty = true;
                }
            }
            ToHost::PlaceBumper { epoch, target, pos } => {
                m.forget_old_rocks(self.now);
                let t = &self.cfg.tunables;
                let cooldown = (t.bumper_cooldown * 1000.0) as u64;
                let ok = epoch == m.seed && m.slots.contains(&slot)
                    && !m.alive.contains(&slot)
                    && m.alive.contains(&target)
                    && target != slot
                    && self.phase == HostPhase::Playing
                    && m.last_bumper.get(&slot).is_none_or(|&at| self.now >= at + cooldown)
                    && m.standing(slot) < twang_core::MAX_PLACED_ROCKS && m.kept(slot) < ROCKS_KEPT
                    && (0.0..=t.field_w).contains(&pos.x)
                    && (0.0..=t.field_h).contains(&pos.y);
                if ok {
                    m.last_bumper.insert(slot, self.now);
                    let Some(serial) = self.counters.bumpers.checked_add(1) else { return };
                    self.counters.bumpers = serial;
                    m.grants.push(FanGrant {
                        serial, by: slot, owner: target, broken: None, used: 0, impact: None,
                    });
                    m.state_dirty = true;
                    self.send_slot(target, &ToClient::BumperPlaced { epoch, serial, by: slot, pos });
                } else {
                    log::debug!("[host] bumper from {slot} on {target} refused");
                }
            }
            _ => {}
        }
    }

    // ─── Ledger mechanics ───────────────────────────────────────────────────

    /// A ball sunk into the dimension hole: one in, N-1 out. Called with
    /// the ball already checked to be live on `slot`'s field.
    ///
    /// The window must exist and be fully open (fades excluded, give or take
    /// [`HOLE_WINDOW_TOLERANCE_MS`]) on the host's own match clock when the sink
    /// arrives; the client's clock is never used. Anything else retires the ball like a
    /// non-finite hand-off (a replacement follows if the field is short). The ball
    /// leaves the sender's field and every *living opponent* ([`opponents`]) gets a
    /// copy out of its hole after `hole_transit`, with an id the host mints in the
    /// hole id space and the sender as its last hitter. A copy that would take the
    /// receiver over [`MAX_LIVE_PER_FIELD`] is not sent.
    #[allow(clippy::too_many_arguments)]
    fn on_dimension_exit(
        &mut self,
        m: &mut Match,
        slot: Slot,
        ball: BallId,
        window: u32,
        velocity: Vec2,
        power: bool,
        sent_at: u64,
    ) {
        let t = self.cfg.tunables.clone();
        let sent_at = sent_at.clamp(self.now.saturating_sub(2000), self.now);
        // The host's own match clock (time since the Start went out: the field sims start then), not anything the client says.
        let field_time = self.now.saturating_sub(m.start_sent_at) as f64 / 1000.0;
        let hw = hole_window(m.seed, window, &t);
        let valid = match (hw, crate::sanity::cap_speed(velocity, crate::sanity::arrival_cap(&t))) {
            (Some(hw), Some(v)) if hw.contains_open(field_time, HOLE_WINDOW_TOLERANCE_MS as f64 / 1000.0, &t) => {
                Some((hw, v))
            }
            _ => None,
        };
        let Some((hw, velocity)) = valid else {
            log::warn!(
                "[host] slot {slot} sank ball {ball} into hole window {window} at match time {field_time:.3}: not open; retiring it"
            );
            self.counters.bad_input += 1;
            m.set_ball(ball, BallState::Dead);
            self.on_ball_dead(m);
            m.state_dirty = true;
            return;
        };
        let opps = opponents(&m.alive_vec(), slot);
        if opps.is_empty() {
            // Nobody to send it to (the match is ending): retire it.
            m.set_ball(ball, BallState::Dead);
            return;
        }
        m.set_ball(ball, BallState::Dead);
        self.counters.dimension_sinks += 1;
        let arrive_at = sent_at + (t.hole_transit.max(0.0) * 1000.0) as u64;
        let deadline = arrive_at + (t.in_transit_timeout * 1000.0) as u64;
        for to in opps {
            if m.live_for(to) >= MAX_LIVE_PER_FIELD || m.next_hole >= HOLE_ID_BIT {
                log::warn!("[host] no room on slot {to}'s field for a copy of ball {ball}; not sent");
                self.counters.dimension_skipped += 1;
                continue;
            }
            let id = hole_id(m.next_hole);
            m.next_hole += 1;
            // The sinker is the last hitter (it scores if the copy is conceded); each
            // copy is a new ball of its own family.
            let entry = BallEntry::from_hole(id, window, hw.pos, velocity, power, Some(slot), &t);
            m.set_ball(id, BallState::InTransit { to, arrive_at, deadline });
            m.families.insert(id, id);
            self.counters.dimension_copies += 1;
            self.send_slot(to, &ToClient::BallEnter { entry, from: Some(slot), arrive_at, lane: None });
        }
        // Normally live stays above target; if every copy was skipped, top up.
        self.on_ball_dead(m);
        m.state_dirty = true;
    }

    /// A random member of `opponents(not)`.
    fn random_opponent(&mut self, m: &Match, not: Slot) -> Option<Slot> {
        opponents(&m.alive_vec(), not).choose(&mut self.rng).copied()
    }

    /// Issue a fresh ball id and send it, dropping in at `arrive_at`.
    fn spawn_ball(&mut self, m: &mut Match, to: Slot, arrive_at: u64) {
        let id = m.next_ball;
        m.next_ball += 1;
        self.counters.balls_issued += 1;
        let t = &self.cfg.tunables;
        let x = self.rng.gen_range(t.entry_x_min..=t.entry_x_max);
        let angle = self.rng.gen_range(-0.35f32..=0.35);
        let entry = BallEntry::drop_in(id, x, angle, t.respawn_speed);
        let deadline = arrive_at + (t.in_transit_timeout * 1000.0) as u64;
        m.set_ball(id, BallState::InTransit { to, arrive_at, deadline });
        m.families.insert(id, id);
        self.send_slot(to, &ToClient::BallEnter { entry, from: None, arrive_at, lane: None });
        m.state_dirty = true;
    }

    /// A ball just died: schedule its replacement if we are now short.
    /// Returns whether a respawn was scheduled.
    fn on_ball_dead(&mut self, m: &mut Match) -> bool {
        if m.live() + m.pending_respawns.len() < m.target(self.now) {
            m.pending_respawns.push(self.now + RESPAWN_DELAY_MS);
            true
        } else {
            false
        }
    }

    /// A ball timed out in transit: replace it at once, only while short of
    /// the target.
    fn on_ball_dead_at(&mut self, m: &mut Match, at: u64) {
        if m.live() + m.pending_respawns.len() < m.target(at) {
            m.pending_respawns.push(at);
        }
    }

    fn respawns(&mut self, m: &mut Match, now: u64) {
        if self.phase != HostPhase::Playing && self.phase != HostPhase::Countdown {
            return;
        }
        // Sudden death (and any other shortfall): top up straight away.
        while m.live() + m.pending_respawns.len() < m.target(now) {
            m.pending_respawns.push(now);
        }
        let mut due: Vec<u64> = Vec::new();
        m.pending_respawns.retain(|&t| {
            if t <= now {
                due.push(t);
                false
            } else {
                true
            }
        });
        for _ in due {
            if m.live() >= m.target(now) {
                continue; // Alive count dropped meanwhile: not needed.
            }
            let opts: Vec<Slot> = m.alive.iter().copied().collect();
            let Some(&to) = opts.choose(&mut self.rng) else { continue };
            let arrive_at = now + self.cfg.tunables.transit_min_ms as u64;
            self.spawn_ball(m, to, arrive_at);
            self.counters.respawns += 1;
        }
    }

    fn timeouts(&mut self, m: &mut Match, now: u64) {
        let expired: Vec<(BallId, Slot)> = m
            .balls
            .iter()
            .filter_map(|(&id, s)| match *s {
                BallState::InTransit { to, deadline, .. } if now > deadline => Some((id, to)),
                _ => None,
            })
            .collect();
        for (id, to) in expired {
            log::warn!("[host] ball {id} timed out in transit to slot {to}; respawning");
            m.set_ball(id, BallState::Dead);
            self.send_slot(to, &ToClient::RemoveBall { ball: id });
            self.counters.transit_timeouts += 1;
            // Replace it, but only up to the target (surplus split balls are not replaced).
            self.on_ball_dead_at(m, now);
            m.state_dirty = true;
        }
    }

    /// Out of lives, or disconnected: ghost. Its balls are moved elsewhere.
    fn eliminate(&mut self, m: &mut Match, slot: Slot, disconnected: bool) {
        if !m.alive.remove(&slot) {
            return;
        }
        m.eliminated.push(slot);
        // Its field has ended, and the rocks on it with it.
        m.grants.retain(|g| g.owner != slot);
        if disconnected {
            m.lives.insert(slot, 0);
            // Remember it left, as opposed to being outplayed: the results say so (a
            // shot never maps a player to itself). Carried across a takeover with the match.
            m.out_by.insert(slot, slot);
        }
        log::info!("[host] slot {slot} eliminated{}", if disconnected { " (disconnected)" } else { "" });
        let held: Vec<BallId> = m
            .balls
            .iter()
            .filter_map(|(&id, s)| match *s {
                BallState::OnField(s) | BallState::InTransit { to: s, .. } if s == slot => Some(id),
                _ => None,
            })
            .collect();
        for id in held {
            m.set_ball(id, BallState::Dead);
            if !disconnected {
                self.send_slot(slot, &ToClient::RemoveBall { ball: id });
            }
            // Surplus split balls are not replaced: count only the respawns scheduled.
            if self.on_ball_dead(m) && disconnected {
                self.counters.disconnect_respawns += 1;
            }
        }
        m.state_dirty = true;
        if m.alive.len() <= 1 {
            self.end_match(m);
        }
    }

    fn end_match(&mut self, m: &mut Match) {
        if m.ended_at.is_some() {
            return;
        }
        // One left (or none): the winner. Several (the host called it early): the best by
        // lives left, then goals, then the lowest slot, as `build_results` orders them.
        m.winner = m
            .alive
            .iter()
            .copied()
            .min_by_key(|s| (std::cmp::Reverse(m.lives.get(s).copied().unwrap_or(0)), std::cmp::Reverse(m.score.get(s).copied().unwrap_or(0)), *s));
        m.ended_at = Some(self.now);
        m.pending_respawns.clear();
        for s in m.balls.values_mut() {
            *s = BallState::Dead;
        }
        m.live_count = 0;
        m.field_count.clear();
        m.transit_count.clear();
        m.live_ids.clear();
        self.phase = HostPhase::Ending;
        // Everyone starts the results screen not ready (the rematch needs a fresh yes from each).
        self.rematch_at = None;
        for p in self.players.values_mut() {
            p.ready = false;
        }
        self.lobby_dirty = true;
        m.state_dirty = true;
        log::info!("[host] match over, winner {:?}", m.winner);
        self.broadcast(&ToClient::MatchOver { winner: m.winner });
        self.begin_post_match();
    }

    /// The match is over (or called off): every member may send one
    /// `Fresh` outside the usual limits, and the host folds them into one epoch.
    fn begin_post_match(&mut self) {
        for p in self.players.values_mut() {
            p.post_match = true;
        }
        self.post_match_epoch_at = None;
    }

    fn check_invariants(&mut self, m: &Match, now: u64) {
        // Only the live balls: a Dead entry was checked while it was live.
        for &id in &m.live_ids {
            let Some(s) = m.balls.get(&id) else { continue };
            match *s {
                BallState::OnField(p) | BallState::InTransit { to: p, .. } if !m.alive.contains(&p) => {
                    self.violation(format!("ball {id} is with eliminated slot {p}"));
                }
                _ => {}
            }
            // Host ids are issued below `next_ball`; split ids are minted by a
            // field in the match and accepted in increasing order of `n`.
            let issued = match split_id_owner(id) {
                Some(s) => m.slots.contains(&s) && m.split_high.get(&s).is_some_and(|&h| split_id_n(id) <= h),
                None if is_hole_id(id) => hole_id_n(id) < m.next_hole,
                None => id < m.next_ball,
            };
            if !issued {
                self.violation(format!("ball {id} was never issued"));
            }
        }
        let (live, pending, target) = (m.live(), m.pending_respawns.len(), m.target(now));
        if live + pending < target {
            self.violation(format!("ball lost without respawn: {live} live + {pending} pending < {target}"));
        }
    }

    fn violation(&mut self, msg: String) {
        log::error!("[host] LEDGER VIOLATION: {msg}");
        self.violation_count += 1;
        if self.violations.len() < 50 {
            self.violations.push(msg);
        }
    }

    fn stale(&mut self, slot: Slot, ball: BallId, what: &str) {
        log::info!("[host] ignoring stale {what} for dead ball {ball} from slot {slot}");
        self.counters.stale_messages += 1;
    }

    // ─── Views and sending ──────────────────────────────────────────────────

    fn state_view(&self, m: &Match) -> MatchStateView {
        MatchStateView {
            phase: match self.phase {
                HostPhase::Countdown => MatchPhase::Countdown,
                HostPhase::Playing => MatchPhase::Playing,
                _ => MatchPhase::Over,
            },
            start_at: m.start_at,
            elapsed_ms: m.ended_at.unwrap_or(self.now).saturating_sub(m.start_at),
            players: m
                .slots
                .iter()
                .map(|&s| PlayerState {
                    slot: s,
                    lives: m.lives.get(&s).copied().unwrap_or(0),
                    score: m.score.get(&s).copied().unwrap_or(0),
                    alive: m.alive.contains(&s),
                    connected: m.connected.contains(&s),
                    rocks: m.standing(s) as u8,
                })
                .collect(),
            balls_in_play: m.live().min(255) as u8,
        }
    }

    fn build_results(&self, m: &Match) -> ResultsView {
        let mut order: Vec<Slot> = Vec::new();
        if let Some(w) = m.winner {
            order.push(w);
        }
        // Anyone still alive (a capped match) by lives then score.
        let mut alive: Vec<Slot> = m.alive.iter().copied().filter(|s| Some(*s) != m.winner).collect();
        alive.sort_by_key(|s| (std::cmp::Reverse(m.lives.get(s).copied().unwrap_or(0)), std::cmp::Reverse(m.score.get(s).copied().unwrap_or(0))));
        order.extend(alive);
        order.extend(m.eliminated.iter().rev().copied());
        let standings = order
            .into_iter()
            .map(|s| {
                let (name, style) = m.info.get(&s).cloned().unwrap_or_else(|| (format!("Player {}", s + 1), Style::palette(s)));
                PlayerResult {
                    slot: s,
                    name,
                    style,
                    goals: m.score.get(&s).copied().unwrap_or(0),
                    lives_left: m.lives.get(&s).copied().unwrap_or(0),
                    stats: m.stats.get(&s).copied().unwrap_or_default(),
                    handicap: m.handicaps.get(&s).copied().unwrap_or(HANDICAP_DEFAULT),
                    out_by: m.out_by.get(&s).copied(),
                }
            })
            .collect();
        ResultsView { winner: m.winner, standings }
    }

    /// The `ToClient::Persona` messages describing `slot`.
    fn persona_msgs(&self, slot: Slot) -> Vec<ToClient> {
        let persona = self.players.get(&slot).and_then(|p| p.persona.as_ref());
        let Some(p) = persona else {
            return vec![ToClient::Persona { slot, pubkey: None, part: 0, parts: 0, bytes: Vec::new(), inbox_relays: Vec::new() }];
        };
        let data = p.attestation.as_deref().map(str::as_bytes).filter(|d| !d.is_empty() && d.len() <= proto::MAX_ATTESTATION);
        let Some(data) = data else {
            return vec![ToClient::Persona { slot, pubkey: Some(p.pubkey), part: 0, parts: 0, bytes: Vec::new(), inbox_relays: Vec::new() }];
        };
        // The inbox relays travel with the attestation (decented-net withholds them together), on the first part.
        // A list that would not pass a client's check is not sent (the transport validated it already).
        let relays = proto::forwarded_relays(p.attestation.as_deref(), &p.inbox_relays);
        // With relays the first part is short, to fit them under the message cap.
        let first_len = if relays.is_empty() { proto::PERSONA_CHUNK } else { proto::PERSONA_FIRST_CHUNK };
        let (first, rest) = data.split_at(data.len().min(first_len));
        let mut chunks: Vec<&[u8]> = vec![first];
        chunks.extend(rest.chunks(proto::PERSONA_CHUNK));
        let parts = chunks.len() as u8;
        chunks
            .into_iter()
            .enumerate()
            .map(|(i, c)| ToClient::Persona {
                slot,
                pubkey: Some(p.pubkey),
                part: i as u8,
                parts,
                bytes: c.to_vec(),
                inbox_relays: if i == 0 { relays.clone() } else { Vec::new() },
            })
            .collect()
    }

    fn set_open(&mut self, open: bool) {
        if self.open != Some(open) {
            self.open = Some(open);
            // In a failed switch's rejoin window the token stays (see
            // `hold_lan_token_for`); otherwise each change rotates it.
            if self
                .lan_token_held_until
                .is_some_and(|until| self.now < until)
            {
                self.transport.set_open_keeping_token(open);
            } else {
                self.lan_token_held_until = None;
                self.transport.set_open(open);
            }
        }
    }

    fn send_peer(&mut self, peer: PeerKey, msg: &ToClient) {
        match proto::encode(msg) {
            Ok(b) => self.transport.send_reliable(peer, b),
            Err(e) => log::error!("[host] cannot encode {msg:?}: {e:?}"),
        }
    }

    fn send_slot(&mut self, slot: Slot, msg: &ToClient) {
        if let Some(peer) = self.players.get(&slot).and_then(|p| p.peer) {
            self.send_peer(peer, msg);
        }
    }

    fn broadcast(&mut self, msg: &ToClient) {
        let Ok(b) = proto::encode(msg) else {
            log::error!("[host] cannot encode {msg:?}");
            return;
        };
        let peers: Vec<PeerKey> = self.players.values().filter_map(|p| p.peer).collect();
        for p in peers {
            self.transport.send_reliable(p, b.clone());
        }
    }
}

fn link_kind(path: LinkPath) -> LinkKind {
    match path {
        LinkPath::Local => LinkKind::Local,
        LinkPath::Lan => LinkKind::Lan,
        LinkPath::Direct => LinkKind::Direct,
        LinkPath::Relayed => LinkKind::Relayed,
        LinkPath::Bluetooth => LinkKind::Bluetooth,
        LinkPath::Bot => LinkKind::Local,
    }
}

#[cfg(all(test, feature = "native"))]
mod tests {
    use super::*;

    /// The peers whose confirmation timed out, and the reliable messages sent.
    type WireLog = (Vec<PeerKey>, Vec<Vec<u8>>);

    #[derive(Clone, Default)]
    struct Wire(std::sync::Arc<std::sync::Mutex<WireLog>>);
    impl HostTransport for Wire {
        fn poll(&mut self) -> Option<HostNetEvent> {
            None
        }
        fn send_reliable(&mut self, _: PeerKey, bytes: Vec<u8>) {
            self.0.lock().unwrap().1.push(bytes);
        }
        fn send_lossy(&mut self, _: PeerKey, _: Vec<u8>) {}
        fn kick(&mut self, _: PeerKey) {}
        fn confirm_timeout(&mut self, peer: PeerKey) {
            self.0.lock().unwrap().0.push(peer);
        }
        fn set_open(&mut self, _: bool) {}
        fn set_open_keeping_token(&mut self, _: bool) {}
        fn rtt_ms(&self, _: PeerKey) -> Option<u32> {
            None
        }
        fn shutdown(&mut self) {}
    }

    /// Records which peers were banned (`kick`) and which only disconnected, and what was sent to whom.
    type CallsLog = (Vec<PeerKey>, Vec<PeerKey>, Vec<(PeerKey, Vec<u8>)>);

    #[derive(Clone, Default)]
    struct Calls(std::sync::Arc<std::sync::Mutex<CallsLog>>);
    impl HostTransport for Calls {
        fn poll(&mut self) -> Option<HostNetEvent> {
            None
        }
        fn send_reliable(&mut self, peer: PeerKey, bytes: Vec<u8>) {
            self.0.lock().unwrap().2.push((peer, bytes));
        }
        fn send_lossy(&mut self, _: PeerKey, _: Vec<u8>) {}
        fn kick(&mut self, peer: PeerKey) {
            self.0.lock().unwrap().0.push(peer);
        }
        fn disconnect(&mut self, peer: PeerKey) {
            self.0.lock().unwrap().1.push(peer);
        }
        fn set_open(&mut self, _: bool) {}
        fn set_open_keeping_token(&mut self, _: bool) {}
        fn rtt_ms(&self, _: PeerKey) -> Option<u32> {
            None
        }
        fn shutdown(&mut self) {}
    }

    fn joined(peer: PeerKey, path: LinkPath) -> HostNetEvent {
        HostNetEvent::Joined { peer, path, persona: None, nearby: false }
    }
    fn guest_hello(peer: PeerKey) -> HostNetEvent {
        let msg = ToHost::Hello { name: format!("Guest {peer}"), style: Style::palette(0), nonce: [peer as u8; 32] };
        HostNetEvent::Reliable { peer, bytes: proto::encode(&msg).unwrap() }
    }

    #[test]
    fn a_v14_hello_is_refused_without_a_ban_and_the_room_is_unchanged() {
        for path in [LinkPath::Lan, LinkPath::Direct, LinkPath::Relayed] {
            let calls = Calls::default();
            let mut host = HostAuthority::new(Box::new(calls.clone()), HostConfig::default());
            for (peer, path) in [(1, LinkPath::Lan), (2, LinkPath::Relayed)] {
                host.on_net(joined(peer, path));
                host.on_net(guest_hello(peer));
            }
            let before = host.lobby();
            assert_eq!(before.players.len(), 2);
            host.on_net(joined(3, path));
            let HostNetEvent::Reliable { mut bytes, .. } = guest_hello(3) else { unreachable!() };
            bytes[0] = 14;
            host.on_net(HostNetEvent::Reliable { peer: 3, bytes });
            {
                let c = calls.0.lock().unwrap();
                assert_eq!((c.0.as_slice(), c.1.as_slice()), (&[][..], &[3][..]), "disconnected, never banned");
                let told: Vec<_> = c.2.iter().filter(|(p, _)| *p == 3).map(|(_, b)| proto::decode::<ToClient>(b).unwrap()).collect();
                assert_eq!(told, [ToClient::Reject { reason: RejectReason::Version }]);
            }
            assert_eq!(host.lobby().players, before.players);
            // The transport reports the closed link, and the row goes with it.
            host.on_net(HostNetEvent::Left { peer: 3 });
            assert_eq!(host.lobby(), before);
        }
    }

    #[test]
    fn the_host_sees_and_can_kick_direct_and_relayed_joiners_before_their_hello() {
        let calls = Calls::default();
        let mut host = HostAuthority::new(Box::new(calls.clone()), HostConfig::default());
        host.on_net(joined(1, LinkPath::Direct));
        host.on_net(joined(2, LinkPath::Relayed));
        let pending = |host: &HostAuthority| host.lobby().pending.iter().map(|p| (p.peer, p.link)).collect::<Vec<_>>();
        assert_eq!(pending(&host), [(1, LinkKind::Direct), (2, LinkKind::Relayed)]);
        assert!(host.kick_pending(2));
        assert_eq!(pending(&host), [(1, LinkKind::Direct)]);
        assert!(host.kick_pending(1));
        assert!(pending(&host).is_empty());
        assert_eq!(calls.0.lock().unwrap().0, [2, 1]);
    }

    #[test]
    fn relayed_direct_and_lan_players_share_a_lobby_in_any_join_order() {
        let paths = [(LinkPath::Lan, LinkKind::Lan), (LinkPath::Direct, LinkKind::Direct), (LinkPath::Relayed, LinkKind::Relayed)];
        for order in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
            let calls = Calls::default();
            let mut host = HostAuthority::new(Box::new(calls.clone()), HostConfig::default());
            for (i, &p) in order.iter().enumerate() {
                let peer = i as PeerKey + 1;
                host.on_net(joined(peer, paths[p].0));
                host.on_net(guest_hello(peer));
            }
            host.update(10);
            let want = order.map(|p| paths[p].1);
            assert_eq!(host.lobby().players.iter().map(|p| p.link).collect::<Vec<_>>(), want);
            // Every seat is sent the same labels, and nobody was turned away.
            let c = calls.0.lock().unwrap();
            assert!(c.0.is_empty() && c.1.is_empty(), "{order:?}");
            for peer in 1..=3 {
                let sent = c.2.iter().rev().filter(|(p, _)| *p == peer).find_map(|(_, b)| match proto::decode(b) {
                    Ok(ToClient::Lobby(l)) => Some(l.players.iter().map(|p| p.link).collect::<Vec<_>>()),
                    _ => None,
                });
                assert_eq!(sent.as_deref(), Some(&want[..]), "{order:?} seat {peer}");
            }
        }
    }

    #[test]
    fn remove_peer_tells_then_disconnects_without_a_ban_and_works_for_a_joiner_who_has_not_said_hello() {
        let calls = Calls::default();
        let mut host = HostAuthority::new(Box::new(calls.clone()), HostConfig::default());
        let hello = |peer: PeerKey| HostNetEvent::Reliable {
            peer,
            bytes: proto::encode(&ToHost::Hello { name: "Ava".into(), style: Style::palette(0), nonce: [1; 32] }).unwrap(),
        };
        for peer in [7, 8] {
            host.on_net(HostNetEvent::Joined { peer, path: LinkPath::Lan, persona: None, nearby: false });
        }
        host.on_net(hello(7));
        assert!(host.peer_slot.contains_key(&7) && host.pending.contains_key(&8));
        let sent_before = calls.0.lock().unwrap().2.len();

        // The seated one: told, then disconnected (not kicked), and the seat is gone.
        assert!(host.remove_peer(7, "Your invite was revoked."));
        assert!(!host.peer_slot.contains_key(&7) && host.players.is_empty());
        {
            let c = calls.0.lock().unwrap();
            assert_eq!((c.0.as_slice(), c.1.as_slice()), (&[][..], &[7][..]), "disconnect, never kick");
            let told: Vec<_> = c.2[sent_before..].iter().filter(|(p, _)| *p == 7).collect();
            let last = told.last().expect("a message to the peer");
            assert_eq!(
                proto::decode::<ToClient>(&last.1),
                Ok(ToClient::Removed { reason: "Your invite was revoked.".into() }),
                "the reason is the last thing sent, before the link drops"
            );
        }
        // The one still on the confirm screen goes the same way.
        assert!(host.remove_peer(8, "x"));
        assert!(host.pending.is_empty());
        assert_eq!(calls.0.lock().unwrap().1, vec![7, 8]);
        // Nobody there now: false, and nothing is sent or closed.
        let (kicks, discs, sends) = {
            let c = calls.0.lock().unwrap();
            (c.0.len(), c.1.len(), c.2.len())
        };
        assert!(!host.remove_peer(7, "again"));
        let c = calls.0.lock().unwrap();
        assert_eq!((c.0.len(), c.1.len(), c.2.len()), (kicks, discs, sends));
    }

    /// A flood of Pings from one peer in one update gets a bounded number
    /// of Pongs; a normal sync round (and the next update) is answered in full.
    #[test]
    fn pings_are_answered_up_to_a_bound_per_peer_per_update() {
        let calls = Calls::default();
        let mut host = HostAuthority::new(Box::new(calls.clone()), HostConfig::default());
        let msg = |peer: PeerKey, m: &ToHost| HostNetEvent::Reliable { peer, bytes: proto::encode(m).unwrap() };
        for peer in [7, 8] {
            host.on_net(HostNetEvent::Joined { peer, path: LinkPath::Lan, persona: None, nearby: false });
            host.on_net(msg(peer, &ToHost::Hello { name: "Ava".into(), style: Style::palette(0), nonce: [1; 32] }));
        }
        let pongs = |calls: &Calls, peer: PeerKey| {
            let c = calls.0.lock().unwrap();
            c.2.iter().filter(|(p, b)| *p == peer && matches!(proto::decode::<ToClient>(b), Ok(ToClient::Pong { .. }))).count()
        };
        assert!(host.begin_update(100));
        for id in 0..300 {
            host.on_net(msg(7, &ToHost::Ping { id, client_t: 1 }));
        }
        for id in 0..crate::client::SYNC_PINGS {
            host.on_net(msg(8, &ToHost::Ping { id, client_t: 1 }));
        }
        host.finish_update();
        assert_eq!(pongs(&calls, 7), PONGS_PER_UPDATE as usize);
        assert_eq!(pongs(&calls, 8), crate::client::SYNC_PINGS as usize, "counted per peer");
        calls.0.lock().unwrap().2.clear();
        assert!(host.begin_update(140));
        for id in 0..crate::client::SYNC_PINGS {
            host.on_net(msg(7, &ToHost::Ping { id, client_t: 2 }));
        }
        host.finish_update();
        assert_eq!(pongs(&calls, 7), crate::client::SYNC_PINGS as usize);
    }

    /// After a promotion's revalidation, kicking a seat that has not
    /// sent its `Fresh` yet does not hold back the epoch for the others, and
    /// its queued migration setup goes with it.
    #[test]
    fn kicking_a_seat_that_owes_its_fresh_lets_the_next_epoch_out() {
        let calls = Calls::default();
        let mut host = HostAuthority::new(Box::new(calls.clone()), HostConfig::default());
        host.authority_pubkey = Some([9; 32]);
        let msg = |peer: PeerKey, m: &ToHost| HostNetEvent::Reliable { peer, bytes: proto::encode(m).unwrap() };
        for peer in [7, 8] {
            let persona = PeerPersona { pubkey: [peer as u8; 32], attestation: None, inbox_relays: Vec::new() };
            host.on_net(HostNetEvent::Joined { peer, path: LinkPath::Lan, persona: Some(persona), nearby: false });
            host.on_net(msg(peer, &ToHost::Hello { name: "Ava".into(), style: Style::palette(0), nonce: [1; 32] }));
        }
        host.migration_revalidate_security([3; 32], 100).unwrap();
        let floor = host.epoch_id();
        assert_eq!(host.migration_fresh_required.len(), 2);
        let (kept, kicked) = (host.peer_slot[&7], host.peer_slot[&8]);
        for slot in [kept, kicked] {
            host.migration_inbox.push((slot, migration_wire::Received::Rejected(migration_wire::Reject::OutOfOrder)));
        }
        assert!(host.kick(kicked));
        host.on_net(HostNetEvent::Left { peer: 8 });
        assert!(!host.migration_fresh_required.contains(&kicked));
        assert!(host.migration_inbox.iter().all(|(s, _)| *s == kept));
        assert_eq!(host.migration_inbox.len(), 1);
        host.on_net(msg(7, &ToHost::Fresh { nonce: [2; 32] }));
        assert!(host.migration_fresh_required.is_empty());
        host.migration_set_security_time(100 + crate::presence::HEARTBEAT_MS).unwrap();
        host.update(host.now);
        assert!(host.epoch_id() > floor, "the epoch goes out for the seat that stayed");
    }

    /// A seat's handicap is always clamped live, so an image holding
    /// one outside 5..=15 is refused (a restore would otherwise copy it into
    /// the next match, whose checkpoints would then all fail).
    #[test]
    fn a_seat_handicap_out_of_range_is_refused_in_a_checkpoint() {
        let mut host = HostAuthority::new(Box::new(Calls::default()), HostConfig::default());
        host.on_net(HostNetEvent::Joined { peer: 7, path: LinkPath::Lan, persona: None, nearby: false });
        let hello = ToHost::Hello { name: "Ava".into(), style: Style::palette(0), nonce: [1; 32] };
        host.on_net(HostNetEvent::Reliable { peer: 7, bytes: proto::encode(&hello).unwrap() });
        let slot = host.peer_slot[&7];
        checkpoint::validate(&host).unwrap();
        for bad in [0, 4, 16, 200] {
            host.players.get_mut(&slot).unwrap().handicap = bad;
            assert!(checkpoint::validate(&host).is_err(), "{bad}");
        }
        for good in [5, 10, 15] {
            host.players.get_mut(&slot).unwrap().handicap = good;
            checkpoint::validate(&host).unwrap();
        }
    }

    /// Kicking a player out of a full lobby opens the room again, as
    /// their leaving does; on the results screen the seat stops counting as
    /// connected.
    #[test]
    fn a_kick_releases_the_seat_as_a_leave_does() {
        let mut host = HostAuthority::new(Box::new(Calls::default()), HostConfig::default());
        for peer in 1..=MAX_PLAYERS as PeerKey {
            host.on_net(HostNetEvent::Joined { peer, path: LinkPath::Lan, persona: None, nearby: false });
            let hello = ToHost::Hello { name: format!("P{peer}"), style: Style::palette(0), nonce: [1; 32] };
            host.on_net(HostNetEvent::Reliable { peer, bytes: proto::encode(&hello).unwrap() });
        }
        assert_eq!(host.open, Some(false), "a full room is closed");
        assert!(host.kick(host.peer_slot[&3]));
        assert_eq!(host.open, Some(true), "a free seat again");

        let slot = host.peer_slot[&4];
        host.m = Some(empty_match());
        host.m.as_mut().unwrap().connected.insert(slot);
        host.phase = HostPhase::Results;
        assert!(host.kick(slot));
        assert!(!host.m.as_ref().unwrap().connected.contains(&slot));
    }

    #[test]
    fn a_long_reason_is_cut_and_control_characters_are_dropped() {
        let calls = Calls::default();
        let mut host = HostAuthority::new(Box::new(calls.clone()), HostConfig::default());
        host.on_net(HostNetEvent::Joined { peer: 7, path: LinkPath::Lan, persona: None, nearby: false });
        let long = format!("a\u{0}b\n{}", "z".repeat(500));
        assert!(host.remove_peer(7, &long));
        let c = calls.0.lock().unwrap();
        let Ok(ToClient::Removed { reason }) = proto::decode::<ToClient>(&c.2.last().unwrap().1) else { panic!("Removed") };
        assert_eq!(reason.chars().count(), proto::MAX_REMOVED_REASON_CHARS);
        assert!(reason.starts_with("abzz") && !reason.contains('\n'));
    }

    #[test]
    fn migration_setup_in_two_parts_is_surfaced_per_slot_and_touches_nothing_else() {
        use migration_wire::{split, Received, Reject};
        use proto::ToHostMigration;
        let wire = Wire::default();
        let mut host = HostAuthority::new(Box::new(wire.clone()), HostConfig::default());
        let msg = |peer: PeerKey, m: &ToHost| HostNetEvent::Reliable {
            peer,
            bytes: proto::encode(m).unwrap(),
        };
        host.on_net(HostNetEvent::Joined {
            peer: 7,
            path: LinkPath::Lan,
            persona: None,
            nearby: false,
        });
        host.on_net(msg(
            7,
            &ToHost::Hello {
                name: "Ava".into(),
                style: Style::palette(0),
                nonce: [1; 32],
            },
        ));
        let slot = *host.peer_slot.get(&7).expect("seated");
        host.on_net(HostNetEvent::Joined {
            peer: 9,
            path: LinkPath::Lan,
            persona: None,
            nearby: false,
        });
        let sends = wire.0.lock().unwrap().1.len();
        let before = migration::encode_component(&host).unwrap();

        let consent = ToHostMigration::Consent {
            descriptor: vec![3; 1200],
            addr: "192.168.1.20:40000".into(),
            token: [4; 32],
        };
        let parts = split(&consent).unwrap();
        assert_eq!(parts.len(), 2);
        host.on_net(msg(7, &ToHost::Migration(parts[0].clone())));
        assert!(
            host.take_migration().is_empty(),
            "nothing until the record completes"
        );
        host.on_net(msg(7, &ToHost::Migration(parts[1].clone())));
        // A stray part, and a part from a peer that is not seated (ignored).
        host.on_net(msg(7, &ToHost::Migration(parts[1].clone())));
        host.on_net(msg(9, &ToHost::Migration(parts[0].clone())));
        assert_eq!(
            host.take_migration(),
            vec![
                (slot, Received::Payload(consent)),
                (slot, Received::Rejected(Reject::OutOfOrder))
            ]
        );
        assert_eq!(host.migration_rejected(), 1);
        assert!(!host.migration_rx.contains_key(&9));
        assert_eq!(
            wire.0.lock().unwrap().1.len(),
            sends,
            "nothing sent in reply"
        );
        // Everything else is exactly as it was: no strike, no liveness stamp, no game state.
        assert_eq!(migration::encode_component(&host).unwrap(), before);
        // A peer that leaves takes its reassembly with it.
        host.on_net(msg(7, &ToHost::Migration(parts[0].clone())));
        assert!(host.migration_rx.contains_key(&7));
        host.on_net(HostNetEvent::Left { peer: 7 });
        assert!(!host.migration_rx.contains_key(&7));
    }

    #[test]
    fn a_flooding_slot_cannot_crowd_out_another_slots_ack() {
        use migration_wire::{split, Received};
        use proto::ToHostMigration;
        let wire = Wire::default();
        let mut host = HostAuthority::new(Box::new(wire.clone()), HostConfig::default());
        let msg = |peer: PeerKey, m: &ToHost| HostNetEvent::Reliable {
            peer,
            bytes: proto::encode(m).unwrap(),
        };
        for (peer, name) in [(7, "Ava"), (8, "Bo")] {
            host.on_net(HostNetEvent::Joined {
                peer,
                path: LinkPath::Lan,
                persona: None,
                nearby: false,
            });
            host.on_net(msg(
                peer,
                &ToHost::Hello {
                    name: name.into(),
                    style: Style::palette(0),
                    nonce: [peer as u8; 32],
                },
            ));
        }
        let (flood, honest) = (host.peer_slot[&7], host.peer_slot[&8]);
        let decline = split(&ToHostMigration::Decline).unwrap().remove(0);
        for _ in 0..100 {
            host.on_net(msg(7, &ToHost::Migration(decline.clone())));
        }
        let ack = ToHostMigration::Ack { ack: vec![5; 140] };
        for part in split(&ack).unwrap() {
            host.on_net(msg(8, &ToHost::Migration(part)));
        }
        let got = host.take_migration();
        assert_eq!(
            got.iter().filter(|(s, _)| *s == flood).count(),
            MAX_MIGRATION_PENDING
        );
        assert_eq!(got.last(), Some(&(honest, Received::Payload(ack))));
        assert_eq!(host.migration_dropped(), 100 - MAX_MIGRATION_PENDING as u32);
        // Drained: the flooding slot may queue again.
        host.on_net(msg(7, &ToHost::Migration(decline.clone())));
        assert_eq!(host.take_migration().len(), 1);
        // A peer that leaves takes its queued entries with it; the other slot's stay.
        host.on_net(msg(7, &ToHost::Migration(decline.clone())));
        host.on_net(msg(8, &ToHost::Migration(decline)));
        host.on_net(HostNetEvent::Left { peer: 7 });
        assert_eq!(
            host.take_migration(),
            vec![(honest, Received::Payload(ToHostMigration::Decline))]
        );
    }

    #[test]
    fn security_deadline_precedes_accept_and_hello_without_advancing_game_time() {
        for held in [false, true] {
            for expired in [false, true] {
                for accept in [false, true] {
                    let wire = Wire::default();
                    let mut host =
                        HostAuthority::new(Box::new(wire.clone()), HostConfig::default());
                    host.now = 100;
                    host.pending.insert(
                        7,
                        Pending {
                            path: LinkPath::Bluetooth,
                            since: 100,
                            persona: None,
                            needs_accept: true,
                            accepted: false,
                            hello: held.then_some(PendingHello {
                                name: "Guest".into(),
                                style: Style::palette(0),
                                nonce: [7; 32],
                                at: 100,
                                nonce_at: 100,
                            }),
                        },
                    );
                    host.migration_security_ms =
                        Some(100 + ACCEPT_TIMEOUT_MS - u64::from(!expired));
                    if accept {
                        assert_eq!(host.accept_pending(7), !expired);
                    } else {
                        host.on_hello(7, "Guest", Style::palette(0), [7; 32]);
                    }
                    assert_eq!(
                        host.now, 100,
                        "security expiry does not move the game frame"
                    );
                    let calls = wire.0.lock().unwrap();
                    if expired {
                        assert_eq!(calls.0, vec![7]);
                        assert!(!host.pending.contains_key(&7));
                        assert!(!host.peer_slot.contains_key(&7));
                        assert!(!calls.1.iter().any(|b| matches!(
                            proto::decode::<ToClient>(b),
                            Ok(ToClient::Welcome { .. })
                        )));
                    } else {
                        assert!(calls.0.is_empty());
                        assert_eq!(host.peer_slot.contains_key(&7), accept && held);
                        assert_eq!(host.pending.contains_key(&7), !(accept && held));
                    }
                }
            }
        }
    }

    #[test]
    fn migration_security_reset_expires_pending_requests_and_preserves_the_game() {
        let wire = Wire::default();
        let mut host = HostAuthority::new(Box::new(wire.clone()), HostConfig::default());
        host.now = 50_000;
        host.rematch_at = Some(50_100);
        host.m = Some(empty_match());
        for (peer, held) in [(7, false), (8, true)] {
            host.pending.insert(
                peer,
                Pending {
                    path: LinkPath::Bluetooth,
                    since: 49_000,
                    persona: None,
                    needs_accept: true,
                    accepted: false,
                    hello: held.then_some(PendingHello {
                        name: "Guest".into(),
                        style: Style::palette(0),
                        nonce: [7; 32],
                        at: 49_100,
                        nonce_at: 49_100,
                    }),
                },
            );
        }
        let game = migration::encode_component(&(
            &host.m,
            &host.rng,
            &host.players,
            host.rematch_at,
            host.now,
        ))
        .unwrap();
        host.migration_revalidate_security([3; 32], 100).unwrap();
        assert!(host.pending.is_empty());
        assert_eq!(wire.0.lock().unwrap().0, vec![7, 8]);
        assert!(wire.0.lock().unwrap().1.is_empty());
        assert_eq!(host.security_now(), 100);
        assert_eq!(host.started_at, None);
        assert!(host.epoch.is_none());
        assert_eq!(
            migration::encode_component(&(
                &host.m,
                &host.rng,
                &host.players,
                host.rematch_at,
                host.now
            ))
            .unwrap(),
            game
        );
        assert!(!host.accept_pending(7));
        assert!(!host.accept_pending(8));
        assert!(host.migration_revalidate_security([3; 32], 200).is_err());
        assert_eq!(wire.0.lock().unwrap().0, vec![7, 8]);
    }
    /// A Bluetooth joiner that reached an armed room (its link was never
    /// held at the arming boundary, so it shows up pending after the thaw)
    /// cannot be accepted, and no other pending joiner is seated either: the
    /// armed roster is fixed. Unarmed, the same Accept seats it.
    #[test]
    fn no_pending_joiner_is_seated_in_an_armed_room() {
        for armed in [true, false] {
            let wire = Wire::default();
            let mut host = HostAuthority::new(Box::new(wire.clone()), HostConfig::default());
            host.now = 100;
            if armed {
                host.migration_arm_clock(100).unwrap();
            }
            assert!(!host.migration_frozen());
            assert_eq!(host.migration_armed(), armed);
            host.pending.insert(
                7,
                Pending {
                    path: LinkPath::Bluetooth,
                    since: 100,
                    persona: None,
                    needs_accept: true,
                    accepted: false,
                    hello: Some(PendingHello {
                        name: "Guest".into(),
                        style: Style::palette(0),
                        nonce: [7; 32],
                        at: 100,
                        nonce_at: 100,
                    }),
                },
            );
            assert_eq!(host.accept_pending(7), !armed);
            assert_eq!(host.peer_slot.contains_key(&7), !armed);
            assert_eq!(host.pending.contains_key(&7), armed);
            // A LAN joiner's Hello (no Accept needed) is refused while armed.
            host.on_net(HostNetEvent::Joined {
                peer: 8,
                path: LinkPath::Lan,
                persona: None,
                nearby: false,
            });
            host.on_hello(8, "Lan", Style::palette(1), [8; 32]);
            assert_eq!(host.peer_slot.contains_key(&8), !armed);
            assert!(!host.pending.contains_key(&8));
            assert_eq!(host.players.len(), if armed { 0 } else { 2 });
            let sent = &wire.0.lock().unwrap().1;
            let rejected = sent.iter().any(|b| {
                matches!(
                    proto::decode::<ToClient>(b),
                    Ok(ToClient::Reject {
                        reason: RejectReason::InProgress
                    })
                )
            });
            assert_eq!(rejected, armed);
        }
    }
    #[test]
    fn migration_uses_one_arm_clock_origin_and_accumulates_short_commit_waits() {
        let mut host = HostAuthority::new(checkpoint::null_host(), HostConfig::default());
        host.now = 50_000;
        assert!(host.migration_arm_clock(50_001).is_err());
        host.migration_arm_clock(50_000).unwrap();
        for step in 1..=4 {
            let logical = 50_000 + step * 16;
            let security = 50_000 + step * 100;
            let anchor = host.migration_batch_clock(logical, security, 0, 0).unwrap();
            host.migration_clock_anchor = Some(anchor);
            host.migration_clock_running = true;
            host.migration_set_security_time(security).unwrap();
            host.now = logical;
        }
        assert!(host.migration_batch_clock(50_080, 50_500, 0, 0).is_err());
        // A legitimate takeover creates a lower local clock origin without
        // rewinding C or carrying old minimum-gap ages into the new domain.
        host.migration_revalidate_security([3; 32], 100).unwrap();
        assert_eq!(host.now, 50_064);
        let anchor = host.migration_batch_clock(50_080, 4900, 0, 1).unwrap();
        assert_eq!(anchor, (50_064, 4900));
        host.migration_clock_anchor = Some(anchor);
        host.migration_clock_running = true;
        host.migration_set_security_time(4900).unwrap();
        assert!(host.migration_batch_clock(50_080, 4899, 0, 1).is_err());
        assert!(host.migration_batch_clock(50_080, 5200, 0, 1).is_err());
    }
    #[test]
    fn migration_epoch_exhaustion_refuses_reset_before_any_control_effect() {
        let wire = Wire::default();
        let mut host = HostAuthority::new(Box::new(wire.clone()), HostConfig::default());
        host.epoch_id = u32::MAX;
        host.pending.insert(
            7,
            Pending {
                path: LinkPath::Bluetooth,
                since: 0,
                persona: None,
                needs_accept: true,
                accepted: false,
                hello: None,
            },
        );
        let before = migration::encode_component(&host).unwrap();
        assert!(host.migration_revalidate_security([3; 32], 100).is_err());
        assert_eq!(host.pending.len(), 1);
        assert!(wire.0.lock().unwrap().0.is_empty());
        assert_eq!(migration::encode_component(&host).unwrap(), before);
    }
    #[test]
    fn intentional_arming_wait_preserves_security_age_and_sets_the_active_anchor_once() {
        let mut host = HostAuthority::new(checkpoint::null_host(), HostConfig::default());
        host.now = 50_000;
        host.started_at = Some(50_000);
        host.migration_arm_clock(50_000).unwrap();
        let anchor = host.migration_batch_clock(50_016, 53_000, 0, 0).unwrap();
        assert_eq!(anchor, (50_000, 53_000));
        host.migration_clock_anchor = Some(anchor);
        host.migration_clock_running = true;
        host.migration_set_security_time(53_000).unwrap();
        assert_eq!(host.now, 50_000);
        assert_eq!(host.started_at, Some(50_000));
        assert!(
            host.security_now() > host.started_at.unwrap() + crate::presence::PHASE_EDGE_GRACE_MS
        );
        assert!(host.migration_batch_clock(50_032, 53_300, 0, 0).is_err());
    }
    #[test]
    fn a_twelve_second_arming_freeze_keeps_security_deadlines_on_real_time() {
        // The armed original's security time is the real monotonic clock:
        // game time is held across a 12 s arming freeze, security time is not.
        let keys = decented_net::Keys::generate();
        let (pubkey, signer) = crate::presence::signer_from_keys(&keys);
        let mut host = HostAuthority::new(checkpoint::null_host(), HostConfig::default());
        host.set_presence_signer(pubkey, signer);
        host.update(50_000);
        // The last heartbeat went out 1 s before the freeze: the next is due
        // at real time 54 000, inside the freeze.
        host.last_epoch_at = Some(49_000);
        let epoch = host.epoch_id();
        host.migration_arm_clock(50_000).unwrap();
        // The first armed batch, 16 ms of game time after the freeze, names
        // the real time 12 s on. It is accepted: the room does not pause for
        // having been frozen.
        let anchor = host.migration_batch_clock(50_016, 62_000, 0, 0).unwrap();
        assert_eq!(anchor, (50_000, 62_000));
        host.migration_clock_anchor = Some(anchor);
        host.migration_clock_running = true;
        host.migration_set_security_time(62_000).unwrap();
        host.update(50_016);
        // The heartbeat that fell due during the freeze goes out in that first
        // batch, at its real time; on held game time it would wait until game
        // time 54 000, 12 s late in real time.
        assert_eq!(host.last_epoch_at, Some(62_000));
        assert_eq!(host.epoch_id(), epoch + 1);
        // The armed clock then runs on that anchor: game and security move
        // together (within the 250 ms skew budget), and never backwards.
        assert!(host.migration_batch_clock(50_066, 62_050, 0, 0).is_ok());
        assert!(host.migration_batch_clock(50_066, 61_999, 0, 0).is_err());
        // The bound is every arming window plus 5 s for the first commit: a
        // longer gap is not this attempt's clock.
        let mut late = HostAuthority::new(checkpoint::null_host(), HostConfig::default());
        late.now = 50_000;
        late.migration_arm_clock(50_000).unwrap();
        let max = migration::ARMED_FIRST_COMMIT_MAX_MS;
        assert!(late
            .migration_batch_clock(50_016, 50_000 + max - 1, 0, 0)
            .is_ok());
        assert!(late.migration_batch_clock(50_016, 50_000 + max, 0, 0).is_err());
    }
    /// An armed host whose first batch committed game time 50 016 at
    /// security time 50 016: the anchor is (50 000, 50 016) and the clock
    /// runs.
    fn running_armed_clock() -> HostAuthority {
        let mut host = HostAuthority::new(checkpoint::null_host(), HostConfig::default());
        host.now = 50_000;
        host.migration_arm_clock(50_000).unwrap();
        let anchor = host.migration_batch_clock(50_016, 50_016, 0, 0).unwrap();
        assert_eq!(anchor, (50_000, 50_016));
        host.migration_clock_anchor = Some(anchor);
        host.migration_clock_running = true;
        host.migration_set_security_time(50_016).unwrap();
        host.now = 50_016;
        host
    }
    #[test]
    fn a_declared_pace_hold_re_anchors_the_skew_check_and_security_stays_real() {
        let mut host = running_armed_clock();
        // 500 ms of real time pass while the commits let game time move on
        // only 50 ms: the driver held its clock 400 ms (the soft behind
        // pause). Undeclared, that is 434 ms of skew, refused as today.
        assert_eq!(
            host.migration_batch_clock(50_066, 50_516, 0, 0),
            Err(decented_net::migration::Error::Invalid(
                "migration game/security clock skew"
            ))
        );
        // Declared, the hold moves the anchor's security component on by
        // exactly that much: game time 50 066 against an expected 50 100.
        let anchor = host.migration_batch_clock(50_066, 50_516, 400, 0).unwrap();
        assert_eq!(anchor, (50_000, 50_416));
        // The hold can be all of the security time since the previous
        // batch, never more.
        assert!(host.migration_batch_clock(50_066, 50_516, 500, 0).is_ok());
        assert!(host.migration_batch_clock(50_066, 50_516, 501, 0).is_err());
        // Unintended skew past the re-anchored budget is still refused, both
        // ways: too little hold declared for a game clock that lags, and a
        // game clock ahead, which no hold can excuse.
        assert!(host.migration_batch_clock(50_066, 50_816, 400, 0).is_err());
        assert!(host.migration_batch_clock(50_400, 50_116, 0, 0).is_err());
        assert!(host.migration_batch_clock(50_400, 50_116, 100, 0).is_err());
        // Commit the held batch: security time stays the real 50 516 (no
        // lifetime is extended), only the anchor moved; holds accumulate.
        host.migration_clock_anchor = Some(anchor);
        host.migration_set_security_time(50_516).unwrap();
        host.now = 50_066;
        assert_eq!(host.security_now(), 50_516);
        let anchor = host.migration_batch_clock(50_116, 50_616, 50, 0).unwrap();
        assert_eq!(anchor, (50_000, 50_466));
        // The hold is measured from the previous batch's security sample.
        assert!(host.migration_batch_clock(50_116, 50_616, 101, 0).is_err());
    }
    #[test]
    fn the_first_armed_batch_bounds_a_declared_hold_but_anchors_on_its_own_sample() {
        // Before the first armed commit the anchor is the batch's own sample:
        // the whole freeze, any hold included, is already excluded from game
        // time. The hold is bounded all the same.
        let mut host = HostAuthority::new(checkpoint::null_host(), HostConfig::default());
        host.now = 50_000;
        host.migration_arm_clock(50_000).unwrap();
        assert_eq!(
            host.migration_batch_clock(50_016, 53_000, 2_000, 0),
            Ok((50_000, 53_000))
        );
        assert!(host.migration_batch_clock(50_016, 53_000, 3_000, 0).is_ok());
        assert!(host.migration_batch_clock(50_016, 53_000, 3_001, 0).is_err());
    }
    #[test]
    fn a_re_anchored_clock_restores_and_revalidates_as_committed() {
        // The moved anchor is authority state: the committed image carries
        // it, so the standby's restore of the candidate holds the anchor the
        // original adopts, and a revalidated takeover starts its own clock
        // from it as from any other.
        let mut host = running_armed_clock();
        let anchor = host.migration_batch_clock(50_066, 50_516, 400, 0).unwrap();
        host.migration_clock_anchor = Some(anchor);
        host.migration_set_security_time(50_516).unwrap();
        host.now = 50_066;
        let image = migration::encode_component(&host).unwrap();
        let mut restored: HostAuthority = migration::decode_component(&image).unwrap();
        assert_eq!(restored.migration_clock_anchor, Some((50_000, 50_416)));
        assert_eq!(migration::encode_component(&restored).unwrap(), image);
        // The restored clock checks the next batch exactly as the original's.
        assert_eq!(
            restored.migration_batch_clock(50_116, 50_616, 50, 0),
            host.migration_batch_clock(50_116, 50_616, 50, 0)
        );
        restored.migration_revalidate_security([3; 32], 100).unwrap();
        assert_eq!(restored.migration_clock_anchor, Some((50_066, 100)));
        assert!(!restored.migration_clock_running);
    }
    fn empty_match() -> Match {
        Match {
            mode: Mode::Duel,
            seed: 0,
            slots: vec![0, 1],
            info: BTreeMap::new(),
            handicaps: BTreeMap::new(),
            start_at: 0,
            start_sent_at: 0,
            lives: BTreeMap::new(),
            score: BTreeMap::new(),
            alive: [0, 1].into_iter().collect(),
            connected: [0, 1].into_iter().collect(),
            eliminated: Vec::new(),
            out_by: BTreeMap::new(),
            balls: BTreeMap::new(),
            families: BTreeMap::new(),
            fixed_balls: None,
            next_ball: 1,
            next_hole: 0,
            last_snap_ms: BTreeMap::new(),
            live_count: 0,
            field_count: BTreeMap::new(),
            transit_count: BTreeMap::new(),
            split_high: BTreeMap::new(),
            split_bucket: BTreeMap::new(),
            live_ids: BTreeSet::new(),
            last_split: BTreeMap::new(),
            pending_respawns: Vec::new(),
            stats: BTreeMap::new(),
            last_bumper: HashMap::new(),
            grants: Vec::new(),
            delivery: 0,
            winner: None,
            ended_at: None,
            state_dirty: false,
            last_state: 0,
        }
    }

    #[test]
    fn shard_actual_ghost_break_routes_once_via_reliable_host_without_ball_credit() {
        let calls = Calls::default();
        let mut host = HostAuthority::new(Box::new(calls.clone()), HostConfig::default());
        for p in 1..=3 {
            host.on_net(joined(p, LinkPath::Lan));
            host.on_net(guest_hello(p));
        }
        host.phase = HostPhase::Playing;
        let mut m = empty_match();
        m.slots.push(2);
        let t = host.cfg.tunables.clone();
        let pos = Vec2::new(0.5, t.field_h-0.05);
        host.on_play_msg(&mut m, 2, ToHost::PlaceBumper { epoch:0, target:0, pos });
        let serial = m.grants[0].serial;
        let mut sender = twang_core::FieldSim::new(twang_core::FieldLayout::new(Mode::Party,vec![1]),t.clone(),0);
        sender.enable_match_asteroids();
        assert!(sender.place_ordered(0,serial,2,pos));
        sender.spawn_ball_at(7,pos-Vec2::Y*0.09,Vec2::Y*4.8,None);
        for _ in 0..30 { sender.step(t.sim_step); }
        // Just under the edge the whole fan leaves, each chunk at its own speed.
        let mut fan = sender.take_shard_exits(false);
        fan.sort_by_key(|e| e.index);
        assert_eq!(fan.len(),5);
        for (i,e) in fan.iter().enumerate() {
            assert!(fan[..i].iter().all(|f| (f.velocity.length()-e.velocity.length()).abs() > 0.001));
        }
        let up = proto::encode(&ToHost::Shards(fan.clone())).unwrap();
        for _ in 0..2 {
            host.on_play_msg(&mut m,0,proto::decode::<ToHost>(&up).unwrap());
        }
        let messages: Vec<_> = calls.0.lock().unwrap().2.iter().filter_map(|(peer,b)| {
            if let Ok(ToClient::Shards { delivery, chips }) = proto::decode::<ToClient>(b) {
                Some((*peer,delivery,chips))
            } else { None }
        }).collect();
        assert_eq!(messages,vec![(2,1,fan)]);
        assert!(m.balls.is_empty() && m.score.is_empty());
        let mut receiver = twang_core::FieldSim::new(twang_core::FieldLayout::new(Mode::Party,vec![0]),t.clone(),1);
        receiver.enable_match_asteroids();
        for (i,&e) in messages[0].2.iter().enumerate() {
            assert!(receiver.warn_shard(e,1+i as u64));
        }
        assert_eq!(receiver.shard_warnings().count(),messages[0].2.len());
    }

    #[test]
    fn shard_host_grant_is_atomic_bounded_and_spent_across_checkpoint() {
        let mut m = empty_match();
        m.slots.push(2);
        m.grants.push(FanGrant { serial: 6, by: 2, owner: 0, broken: None, used: 0, impact: None });
        let fan: Vec<_> = (0..5).map(|index| twang_core::ShardExit {
            epoch: 0, from: 0, to: 1, source: twang_core::RockSource::Ghost(2),
            placement: 6, index, x: 0.4, lane: (0,1), power: 3, secondary: true,
            velocity: Vec2::Y * (0.5 + 0.4 * f32::from(index)),
        }).collect();
        let t = Tunables::default();
        assert!(proto::encode(&ToHost::Shards(fan.clone())).unwrap().len() < proto::MAX_MSG);
        assert!(proto::encode(&ToClient::Shards { delivery: 1, chips: fan.clone() }).unwrap().len() < proto::MAX_MSG);
        {
            let mut wrong = fan[0];
            wrong.power = 5;
            assert!(m.authorize_shards(0,&[fan[1],wrong],&t).is_none());
            wrong = fan[0];
            wrong.placement -= 1;
            assert!(m.authorize_shards(0,&[wrong],&t).is_none());
            wrong = fan[0];
            wrong.velocity.x = f32::NAN;
            assert!(m.authorize_shards(0,&[wrong],&t).is_none());
            for speed in [0.1, 2.5] {
                wrong = fan[1];
                wrong.velocity = Vec2::Y * speed;
                assert!(m.authorize_shards(0,&[fan[0],wrong],&t).is_none());
            }
            wrong = fan[1];
            wrong.power = 2;
            assert!(m.authorize_shards(0,&[fan[0],wrong],&t).is_none());
            wrong = fan[1];
            wrong.secondary = false;
            assert!(m.authorize_shards(0,&[fan[0],wrong],&t).is_none());
        }
        let oversized = proto::encode(&ToHost::Shards(vec![fan[0];6])).unwrap();
        assert!(proto::decode::<ToHost>(&oversized).is_err());
        assert!(m.authorize_shards(1,&fan,&t).is_none());
        assert!(m.authorize_shards(0,&[fan[0];6],&t).is_none());
        assert_eq!(m.authorize_shards(0,&fan[..2],&t),Some((1,1)));
        let bytes = checkpoint::encode_component(&m).unwrap();
        let mut restored: Match = checkpoint::decode_component(&bytes).unwrap();
        assert!(restored.authorize_shards(0,&fan[..2],&t).is_none());
        assert_eq!(restored.authorize_shards(0,&fan[2..],&t),Some((1,3)));
        assert_eq!(restored.delivery,5);
        assert!(restored.balls.is_empty() && restored.score.is_empty());
        m.alive.remove(&1);
        assert!(m.authorize_shards(0,&fan[2..],&t).is_none());
    }

    /// Three players with seat 2 out, and the messages sent so far.
    fn with_one_out() -> (HostAuthority, Match, Calls) {
        let calls = Calls::default();
        let mut host = HostAuthority::new(Box::new(calls.clone()), HostConfig::default());
        for p in 1..=3 {
            host.on_net(joined(p, LinkPath::Lan));
            host.on_net(guest_hello(p));
        }
        host.phase = HostPhase::Playing;
        let mut m = empty_match();
        m.slots.push(2);
        (host, m, calls)
    }

    fn placed(calls: &Calls) -> Vec<u32> {
        calls.0.lock().unwrap().2.iter().filter_map(|(_, b)| match proto::decode::<ToClient>(b) {
            Ok(ToClient::BumperPlaced { serial, .. }) => Some(serial),
            _ => None,
        }).collect()
    }

    #[test]
    fn a_player_out_has_three_rocks_standing_at_most_and_a_broken_one_frees_a_place() {
        let (mut host, mut m, calls) = with_one_out();
        let place = |host: &mut HostAuthority, m: &mut Match, at: u64, target: u8| {
            host.now = at;
            host.on_play_msg(m, 2, ToHost::PlaceBumper { epoch: 0, target, pos: Vec2::new(0.5, 1.2) });
        };
        place(&mut host, &mut m, 0, 0);
        place(&mut host, &mut m, 9_999, 0);
        assert_eq!(placed(&calls), [1], "the wait");
        place(&mut host, &mut m, 10_000, 1);
        place(&mut host, &mut m, 20_000, 0);
        // The three count wherever they are, for as long as they stand.
        place(&mut host, &mut m, 500_000, 1);
        assert_eq!((placed(&calls), m.standing(2)), (vec![1, 2, 3], 3));
        assert_eq!(host.state_view(&m).players.iter().find(|p| p.slot == 2).unwrap().rocks, 3);
        let bytes = checkpoint::encode_component(&m).unwrap();
        m = checkpoint::decode_component(&bytes).unwrap();
        // Only the field it is on can say one broke, in this match, and only once.
        for (slot, epoch, serial) in [(1, 0, 1), (0, 7, 1), (0, 0, 2), (0, 0, 9), (2, 0, 1)] {
            host.on_play_msg(&mut m, slot, ToHost::RockBroken { epoch, serial });
            assert_eq!(m.standing(2), 3, "{slot} {epoch} {serial}");
        }
        host.on_play_msg(&mut m, 0, ToHost::RockBroken { epoch: 0, serial: 1 });
        assert_eq!(m.standing(2), 2);
        place(&mut host, &mut m, 500_001, 0);
        assert_eq!((placed(&calls).len(), m.standing(2)), (4, 3));
        // Chunks that cross say as much as the report does.
        let chip = twang_core::ShardExit { epoch: 0, from: 1, to: 0, source: twang_core::RockSource::Ghost(2),
            placement: 2, index: 0, x: 0.4, lane: (0, 1), power: 1, secondary: false, velocity: Vec2::Y };
        host.on_play_msg(&mut m, 1, ToHost::Shards(vec![chip]));
        assert_eq!((m.standing(2), host.counters.bad_input), (2, 0));
        // A field that ends takes its rocks with it, and no others.
        place(&mut host, &mut m, 600_000, 1);
        let standing = |m: &Match| m.grants.iter().filter(|g| g.broken.is_none()).map(|g| (g.owner, g.serial)).collect::<Vec<_>>();
        assert_eq!(standing(&m), [(0, 3), (0, 4), (1, 5)]);
        host.eliminate(&mut m, 0, false);
        assert_eq!((standing(&m), m.standing(2)), (vec![(1, 5)], 1));
    }

    /// The phone that takes over from a lost host counts the rocks standing as it did.
    #[test]
    fn placed_rocks_and_their_limit_survive_a_change_of_host() {
        let calls = Calls::default();
        let mut host = HostAuthority::new(Box::new(calls.clone()), HostConfig::default());
        for p in 1..=3 {
            host.on_net(joined(p, LinkPath::Lan));
            host.on_net(guest_hello(p));
        }
        host.start(0).unwrap();
        while host.phase() != HostPhase::Playing { host.update(host.now + 16); }
        let mut m = host.m.take().unwrap();
        host.eliminate(&mut m, 2, false);
        let place = ToHost::PlaceBumper { epoch: m.seed, target: 0, pos: Vec2::new(0.5, 1.2) };
        for _ in 0..3 {
            host.on_play_msg(&mut m, 2, place.clone());
            host.now += 10_000;
        }
        assert_eq!(m.standing(2), 3);
        let seed = m.seed;
        host.m = Some(m);
        let (binding, bytes) = migration::checkpoint(&host).unwrap();
        let mut next = migration::restore(&bytes, &binding, checkpoint::null_host(), None, None).unwrap();
        let mut m = next.m.take().unwrap();
        assert_eq!(m.grants, host.m.as_ref().unwrap().grants);
        next.on_play_msg(&mut m, 2, place.clone());
        assert_eq!(next.counters.bumpers, 3, "a fourth is refused here too");
        next.on_play_msg(&mut m, 0, ToHost::RockBroken { epoch: seed, serial: 2 });
        next.on_play_msg(&mut m, 2, place);
        assert_eq!((next.counters.bumpers, m.standing(2)), (4, 3));

        // A ledger that says otherwise is not taken on.
        let good = host.m.as_ref().unwrap().grants[0];
        let refused = |host: &mut HostAuthority, g: FanGrant| {
            host.m.as_mut().unwrap().grants.push(g);
            let bad = checkpoint::validate(host).is_err();
            host.m.as_mut().unwrap().grants.pop();
            bad
        };
        host.counters.bumpers = 9;
        assert!(checkpoint::validate(&host).is_ok());
        assert!(refused(&mut host, FanGrant { serial: 9, ..good }), "four standing");
        let broken = Some(host.now);
        assert!(!refused(&mut host, FanGrant { serial: 9, broken, ..good }));
        assert!(refused(&mut host, FanGrant { serial: 3, broken, ..good }), "the same rock twice");
        assert!(refused(&mut host, FanGrant { serial: 9, broken: broken.map(|at| at + 1), ..good }));
        assert!(refused(&mut host, FanGrant { serial: 9, broken, owner: 2, ..good }), "on a field that has ended");
        assert!(refused(&mut host, FanGrant { serial: 9, broken, by: 1, ..good }), "by a player still in");
    }

    /// A chunk flies for at most `SHARD_MAX_FLIGHT` after its rock breaks, however long the
    /// rock stood and whatever its player has placed since.
    #[test]
    fn a_rocks_last_chunk_crosses_after_it_stood_for_minutes() {
        let (mut host, mut m, calls) = with_one_out();
        let t = host.cfg.tunables.clone();
        let sent = |calls: &Calls| calls.0.lock().unwrap().2.iter()
            .filter(|(_,b)| matches!(proto::decode::<ToClient>(b), Ok(ToClient::Shards { .. }))).count();
        let (mut latest, mut crossed) = (0, 0);
        for round in 0..12u64 {
            let start = 400_000 * round;
            host.now = start;
            // High enough for a chunk on its longest flight to just reach the edge.
            let pos = Vec2::new(0.5, t.field_h - 1.5);
            host.on_play_msg(&mut m, 2, ToHost::PlaceBumper { epoch:0, target:0, pos });
            let serial = m.grants.last().unwrap().serial;
            let mut sender = twang_core::FieldSim::new(twang_core::FieldLayout::new(Mode::Party,vec![1]),t.clone(),0);
            sender.enable_match_asteroids();
            assert!(sender.place_ordered(0,serial,2,pos));
            sender.set_handicap(5);
            let broke = 300_000;
            for tick in 1..700u64 {
                // Two balls: four points, then the rest with some to spare.
                if tick == 5 || tick == 10 {
                    sender.spawn_ball_at(tick as u32,pos-Vec2::Y*0.0849,Vec2::Y*if tick == 5 { 2.4 } else { 1.25 + 0.05*round as f32 },None);
                }
                host.now = start + broke + tick * 1000 / 120;
                for ev in sender.step(t.sim_step) {
                    if let twang_core::FieldEvent::BumperBroken { serial, .. } = ev {
                        host.on_play_msg(&mut m, 0, ToHost::RockBroken { epoch: 0, serial });
                        assert_eq!(m.standing(2), 0);
                        host.on_play_msg(&mut m, 2, ToHost::PlaceBumper { epoch:0, target:0, pos });
                        assert_eq!(m.standing(2), 1);
                    }
                }
                if tick == 6 || tick == 11 { sender.remove_ball(tick as u32-1); }
                let fan = sender.take_shard_exits(false);
                if fan.is_empty() { continue; }
                let before = (sent(&calls), host.counters.bad_input);
                host.on_play_msg(&mut m, 0, ToHost::Shards(fan.clone()));
                assert_eq!((sent(&calls), host.counters.bad_input), (before.0 + 1, before.1));
                latest = latest.max(host.now - start - broke);
                crossed += fan.len();
            }
            assert!(!sender.shards_live());
            let last = m.grants.last().unwrap().serial;
            host.on_play_msg(&mut m, 0, ToHost::RockBroken { epoch: 0, serial: last });
        }
        assert!(crossed >= 10 && latest > 2_500, "{crossed} {latest}");

        // Past the longest flight and the allowed skew nothing is fresh any more.
        let at = m.grants.last().unwrap().broken.unwrap();
        let chip = |index| vec![twang_core::ShardExit { epoch: 0, from: 0, to: 1, source: twang_core::RockSource::Ghost(2),
            placement: m.grants.last().unwrap().serial, index, x: 0.4, lane: (0,1), power: 1, secondary: false, velocity: Vec2::Y }];
        let (ours, stale) = (chip(0), chip(1));
        let count = sent(&calls);
        host.now = at + CHUNKS_CROSS_MS;
        host.on_play_msg(&mut m, 0, ToHost::Shards(ours));
        assert_eq!((sent(&calls), host.counters.bad_input), (count + 1, 0));
        host.now += 1;
        host.on_play_msg(&mut m, 0, ToHost::Shards(stale));
        assert_eq!((sent(&calls), host.counters.bad_input), (count + 1, 1));
        assert!(m.grants.is_empty());
    }

    #[test]
    fn the_live_set_tracks_live_balls_only_however_many_are_dead() {
        let mut m = empty_match();
        // 10 000 balls that lived and died, and three that are still live.
        for n in 0..10_000u32 {
            let id = twang_core::split_id(0, n);
            m.set_ball(id, BallState::OnField(0));
            m.set_ball(id, BallState::Dead);
        }
        let live = [twang_core::split_id(1, 1), twang_core::split_id(1, 2), 5];
        m.set_ball(live[0], BallState::OnField(1));
        m.set_ball(live[1], BallState::InTransit { to: 0, arrive_at: 1, deadline: 2 });
        m.set_ball(live[2], BallState::OnField(0));
        m.set_ball(live[2], BallState::Dead);
        m.set_ball(live[2], BallState::OnField(1));
        assert_eq!(m.balls.len(), 10_003);
        assert_eq!(m.live_ids.len(), 3, "dead entries are not walked");
        assert_eq!(m.live_ids.len(), m.live());
        assert!(m.live_ids.iter().all(|id| !matches!(m.balls[id], BallState::Dead)));
        // Reviving and re-killing a ball leaves the set consistent.
        m.set_ball(live[0], BallState::Dead);
        assert_eq!(m.live_ids.len(), 2);
        assert_eq!(m.live_ids.len(), m.live());
    }

    #[test]
    fn the_split_bucket_starts_full_refills_at_twenty_a_second_and_caps() {
        let mut m = empty_match();
        assert_eq!(m.split_tokens(0, 1_000), SPLIT_BUCKET_CAP * TOKEN, "full at the start of a match");
        m.split_bucket.insert(0, SplitBucket { milli: 0, at: 1_000 });
        assert_eq!(m.split_tokens(0, 1_050), TOKEN, "50 ms is one token");
        assert_eq!(m.split_tokens(0, 2_000), SPLIT_REFILL_PER_S * TOKEN);
        assert_eq!(m.split_tokens(0, 100_000), SPLIT_BUCKET_CAP * TOKEN, "capped");
        assert_eq!(m.split_tokens(1, 1_050), SPLIT_BUCKET_CAP * TOKEN, "per slot");
    }
}

// Natural encounters only. No writes to a field, host ledger or packet.
// Read the same reliable envelopes that the ordinary clients exchange.
#[cfg(all(test, feature = "native"))]
mod natural_party {
    use super::{HostAuthority, HostConfig, HostPhase};
    use crate::proto::{self, ToClient, ToHost};
    use crate::transport::{ClientNetEvent, ClientTransport, LoopbackClient};
    use crate::{BotPlayer, ClientPhase, ClientSession, LoopClock, LoopbackConfig, LoopbackHub, SessionEvent};
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::{atomic::Ordering, Arc, Mutex};
    use twang_core::{BandState, Difficulty, FieldEvent, RockSource, ShardExit};

    #[derive(Default)]
    struct Traffic {
        placements: Vec<(u32,u8)>,
        exits: Vec<ShardExit>,
        receipts: Vec<(u64,ShardExit)>,
    }

    struct Tap(LoopbackClient, Arc<Mutex<Traffic>>);

    impl ClientTransport for Tap {
        fn poll(&mut self) -> Option<ClientNetEvent> {
            let event = self.0.poll()?;
            if let ClientNetEvent::Reliable(bytes) = &event {
                match proto::decode::<ToClient>(bytes).unwrap() {
                    ToClient::BumperPlaced { serial, by, .. } =>
                        self.1.lock().unwrap().placements.push((serial,by)),
                    ToClient::Shards { delivery, chips } => {
                        for (i,e) in chips.into_iter().enumerate() {
                            self.1.lock().unwrap().receipts.push((delivery+i as u64,e));
                        }
                    }
                    _ => {}
                }
            }
            Some(event)
        }

        fn send_reliable(&mut self, bytes: Vec<u8>) {
            if let ToHost::Shards(fan) = proto::decode::<ToHost>(&bytes).unwrap() {
                self.1.lock().unwrap().exits.extend(fan);
            }
            self.0.send_reliable(bytes);
        }

        fn send_lossy(&mut self, bytes: Vec<u8>) { self.0.send_lossy(bytes); }
        fn rtt_ms(&self) -> Option<u32> { self.0.rtt_ms() }
        fn close(&mut self) { self.0.close(); }
    }

    #[derive(Debug, Default)]
    struct Counts {
        eligible: bool,
        grants: usize,
        hits: usize,
        excess_breaks: usize,
        departures: usize,
        receipts: usize,
        cues: usize,
        pops: usize,
        goals: u32,
        credits: u32,
    }

    fn party(seed: u64) -> Counts {
        let (clock,time) = LoopClock::manual();
        let hub = LoopbackHub::new(clock,seed);
        let mut host = HostAuthority::new(Box::new(hub.host()),HostConfig {
            seed: Some(seed), ..HostConfig::default()
        });
        let mut now = 0u64;
        let mut seats = Vec::new();
        for slot in 0..3u8 {
            let traffic = Arc::new(Mutex::new(Traffic::default()));
            let link = if slot < 2 { hub.connect_bot(LoopbackConfig::PERFECT) }
                else { hub.connect(LoopbackConfig::PERFECT) };
            let tap = Tap(link,traffic.clone());
            let client = ClientSession::new(Box::new(tap),"Party",slot);
            let level = if slot == (seed%2) as u8 { Difficulty::Hard } else { Difficulty::Normal };
            seats.push((client,BotPlayer::new(level,seed+97*u64::from(slot)),traffic));
            for _ in 0..500 {
                now += 10;
                time.store(now,Ordering::Relaxed);
                host.update(now);
                for (s,_,_) in &mut seats { s.update(now); }
                if seats[slot as usize].0.my_slot().is_some() { break; }
            }
            assert_eq!(seats[slot as usize].0.my_slot(),Some(slot));
        }
        assert_eq!(host.human_count(),1);
        host.start(now).unwrap();
        let start = now;
        let mut c = Counts::default();
        let mut exits = BTreeMap::new();
        let mut received = BTreeSet::new();
        let mut bursts = BTreeSet::new();
        let mut deliveries = BTreeSet::new();
        let mut goals = BTreeSet::new();
        let mut expected = [0u32;3];
        let mut serials = [0u32;3];
        let mut latest = [0u32;3];
        let mut finished = false;
        for tick in 1..=180*60u64 {
            now = start + tick*1000/60;
            time.store(now,Ordering::Relaxed);
            host.update(now);
            let m = host.m.as_ref().unwrap();
            assert_eq!(m.connected.len(),3);
            if !c.eligible && !m.alive.contains(&2) && m.alive.len()==2 {
                assert_eq!(m.lives[&2],0);
                c.eligible = true;
                eprintln!("seed={seed} t={now} passive eliminated, connected, two living");
            }
            // Each point must have a distinct actual conceded ball and the
            // same scorer. Reports still in transit or after the final goal
            // can remain uncredited, never the other way round.
            c.goals = host.counters().goals;
            c.credits = m.score.values().sum();
            assert!(c.goals as usize <= goals.len() && c.credits <= c.goals);
            for (&slot,&points) in &m.score { assert!(points <= expected[slot as usize]); }

            for (i,(s,bot,tap)) in seats.iter_mut().enumerate() {
                let slot = i as u8;
                let active = s.sim().is_some_and(|f| matches!(f.band_state(),BandState::Taut | BandState::Slack));
                // Seat 2 has no touches until its real elimination. Only
                // that seat may play as ghost, using the normal random drop.
                if (i < 2 && !s.is_ghost()) || (i == 2 && s.is_ghost() && c.eligible) {
                    bot.drive(s,now);
                }
                assert!(i==2 || !active || s.sim().is_none_or(|f| f.band_state()!=BandState::Cooldown),"a bot never lifts");
                let events = s.update(now);
                let wire = std::mem::take(&mut *tap.lock().unwrap());
                for (serial,by) in wire.placements {
                    assert!(c.eligible && by==2 && i<2);
                    let grant = m.grants.iter().find(|g| g.serial == serial).unwrap();
                    assert_eq!((grant.by,grant.owner,grant.used),(2,slot,0));
                    assert!(serial > serials[i]);
                    serials[i] = serial;
                    c.grants += 1;
                    eprintln!("seed={seed} t={now} grant={serial} by={by} field={i}");
                }
                if let Some(sim) = s.sim() {
                    c.pops += sim.shard_pops().iter().filter(|p| p.1 < 0.016).count();
                    for chip in sim.chip_views().filter(|f| f.age < 0.018 && f.heading.is_some()) {
                        if bursts.insert(chip.placement) { c.excess_breaks += 1; }
                    }
                }
                for e in wire.exits {
                    assert_eq!((e.from,e.source),(slot,RockSource::Ghost(2)));
                    assert_eq!(e.lane,(0,1));
                    assert!(bursts.contains(&e.placement));
                    assert_eq!(e.to,1-slot);
                    assert!(exits.insert((e.placement,e.index),e).is_none());
                    c.departures += 1;
                    eprintln!("seed={seed} t={now} crossing={e:?}");
                }
                let arrivals = wire.receipts.len();
                for (delivery,e) in wire.receipts {
                    assert_eq!(e.to,slot);
                    assert_eq!(exits.get(&(e.placement,e.index)),Some(&e));
                    assert!(deliveries.insert(delivery) && received.insert((e.placement,e.index)));
                    let grant = m.grants.iter().find(|g| g.serial == e.placement).unwrap();
                    assert_ne!(grant.used & (1 << e.index),0);
                    assert_eq!(grant.impact,Some((e.power,e.secondary)));
                    c.receipts += 1;
                    latest[i] = e.placement;
                    eprintln!("seed={seed} t={now} receipt={delivery} slot={i} speed={} index={}",e.velocity.length(),e.index);
                }
                if arrivals > 0 {
                    let sim = s.sim().unwrap();
                    let fresh = sim.shard_warnings().filter(|w| w.2==0.0).count();
                    assert_eq!(fresh,arrivals,"receipt without fresh cue");
                    for (p,d,progress) in sim.shard_warnings() {
                        if progress == 0.0 {
                            c.cues += 1;
                            eprintln!("seed={seed} t={now} slot={i} cue={p:?} dir={d:?} fan={}",latest[i]);
                        }
                    }
                }
                for ev in events {
                    match ev {
                        SessionEvent::Field(FieldEvent::BumperHit { by,id }) => {
                            assert_eq!(by,2);
                            c.hits += 1;
                            let sim = s.sim().unwrap();
                            let burst = sim.rock_bursts().iter().find(|b| b.2 < 0.018);
                            let speed = sim.chip_views().filter(|f| f.age < 0.018).map(|f| f.velocity.length()).reduce(f32::max);
                            eprintln!("seed={seed} t={now} field={i} rock={} ball={id} burst={burst:?} fastest={speed:?}",serials[i]);
                        }
                        SessionEvent::Field(FieldEvent::GoalConceded { id,last_hitter }) => {
                            assert!(goals.insert(id),"duplicate goal report for {id}");
                            if let Some(h) = last_hitter.filter(|h| *h != slot) { expected[h as usize] += 1; }
                            eprintln!("seed={seed} t={now} field={i} goal ball={id} last={last_hitter:?}");
                        }
                        _ => {}
                    }
                }
            }
            if host.phase()==HostPhase::Results && seats.iter().all(|(s,_,_)| *s.phase()==ClientPhase::Results) {
                finished = true;
                break;
            }
        }
        assert_eq!(host.violations().1,0);
        assert_eq!(c.grants,host.counters().bumpers as usize);
        assert_eq!(c.receipts,host.m.as_ref().unwrap().delivery as usize);
        assert_eq!(c.cues,c.receipts);
        for key in exits.keys().filter(|key| !received.contains(*key)) {
            eprintln!("seed={seed} unobserved receipt {key:?} at end or cap");
        }
        eprintln!("natural seed={seed} finished={finished} bad_input={} unmatched_departures={} {c:?}",
            host.counters().bad_input,c.departures-c.receipts);
        c
    }

    #[test]
    #[ignore = "12 fixed Party seeds, at most 180 virtual seconds each"]
    fn connected_ghost_and_match_bots() {
        let mut eligible = 0;
        let mut exposed = 0;
        for seed in 6101..=6112 {
            let c = party(seed);
            eligible += usize::from(c.eligible);
            exposed += usize::from(c.cues>0);
        }
        eprintln!("12 natural games eligible={eligible} exposed={exposed} zero_cues={}",12-exposed);
    }
}
