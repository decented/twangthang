//! Complete Twang authority state; client match views cannot replace this image.
#[cfg(test)]
use super::checkpoint::{options, MAGIC, Snapshot};
pub use super::checkpoint::{checkpoint, Binding};
pub(crate) use super::checkpoint::{decode_component, encode_component, null_host, ordered_map};
use super::checkpoint::SCHEMA;
use super::{HostAuthority, HostPresence, PersonaCheck};
use crate::presence::PresenceSigner;
use crate::transport::{
    ClientNetEvent, ClientTransport, HostNetEvent, HostTransport, LoopClock, LoopbackHub, PeerKey,
};

#[cfg(test)]
use bincode::Options;
use decented_net::migration::{state_hash, Error, Hash, Result, MAX_IMAGE};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

#[path = "migration/live.rs"]
mod live;
#[path = "migration/lobby.rs"]
mod lobby;
#[path = "migration/players.rs"]
mod players;
#[path = "migration/standby.rs"]
mod standby;
#[path = "migration/successor.rs"]
mod successor;
#[path = "migration/switch.rs"]
mod switch;
pub use super::migration_wire as wire;
pub use live::{LivePrimary, OriginalRecoveryLink, RuntimeEvent, BACKUP_LOST, PARKED_DEPARTURE_MS};
pub use lobby::{
    consent_lobby_offer, thaw_lobby, ArmedHost, ArmedLobbyStandby, ArmingState, ClientArming,
    ConsentedLobby, HostArming, LobbyActivation, LobbyOffer, LobbyStandby, PeerIngress,
    PrimaryBootstrap, StandbyBootstrap, ACTIVATION_WINDOW_MS, ANSWER_WINDOW_MS, CONSENT_WINDOW_MS,
    HELD_PER_PEER_BYTES, HELD_PER_PEER_RECORDS, PEER_EVENT_BYTES, PEER_EVENT_RECORDS,
    PEER_LOSSY_DROPS,
};
pub use players::{
    ClientPlayerRoute, ClientRoutePoll, ClientRouteReceive, ClientRouteStep, HostPlayerRoute,
    HostSelfRoute, RecoveringPlayer, RecoveryFrame, DEFAULT_SEND_WINDOW, FREEZE_AFTER_MS,
    IDLE_COMMIT_EVERY_MS, MAX_HELD_OUTPUT_BYTES, MAX_LEAD_MS, MAX_PLAYER_FRAME,
    SECOND_TAKEOVER_REFUSED, SESSION_LOST_AFTER_MS,
};
pub use standby::{
    LiveStandby, ObsoleteIngress, OriginalLink, OwnSeat, OwnSeatReplay, PromoteRefused,
    PromotedStandby, StandbyRecoveryLink,
};
pub use successor::{
    start_resume_host, LiveSuccessor, OwnFrame, SuccessorCommit, SuccessorIngress, SurvivorLinks,
    MAX_OWN_INBOX, RECONNECT_GRACE_MS, RECONNECT_PROOF_MS,
};
pub use switch::{
    ClientSwitch, HostSwitch, SwitchState, UnprotectedPlayer, SWITCH_JOIN_MS, SWITCH_LEAVE_MS,
    SWITCH_REJOIN_GRACE_MS, SWITCH_ROUTE_MS, SWITCH_TOKEN_HOLD_MS,
};

/// The device's monotonic clock for the migration runners' 200 ms watch.
///
/// Start one per device and hand every runner on that device a copy
/// ([`LivePrimary`], [`LiveStandby`]); the runners sample it themselves, so no
/// promotion can be driven by a caller-supplied watch time. It counts
/// milliseconds since [`RunnerClock::start`] and cannot be set or stepped, by
/// design: there is no constructor from a number.
#[derive(Clone, Copy, Debug)]
pub struct RunnerClock {
    origin: std::time::Instant,
}
impl RunnerClock {
    /// The only constructor: milliseconds count from this instant.
    pub fn start() -> Self {
        Self {
            origin: std::time::Instant::now(),
        }
    }
    /// Monotonic milliseconds since [`Self::start`].
    pub fn now_ms(&self) -> u64 {
        self.origin.elapsed().as_millis() as u64
    }
}

/// Runtime services are recreated locally; no callback or private key enters
/// a checkpoint. A standby supplies its own inactive presence signer.
pub struct Services {
    pub admission: Option<PersonaCheck>,
    pub presence: Option<([u8; 32], PresenceSigner)>,
}
/// One captured runner sample. Security uses actual local monotonic time;
/// logical time alone drives the authority, controllers and game timers.
#[derive(Clone, Copy, Debug)]
pub struct BatchTime {
    pub logical_ms: u64,
    pub security_ms: u64,
    /// Game time the driver's clock held back since the previous batch
    /// (the soft behind pause, `LivePrimary::pace`): intentional frozen
    /// time, excluded from game time only. The game/security skew check
    /// moves its anchor's security component on by it, so the held time is
    /// not skew, while security time stays real and no lifetime is
    /// extended. It is never more than the security time since the previous
    /// batch. `LivePrimary::stage` sets it from its own pacing; every other
    /// stager holds nothing (0).
    pub held_ms: u64,
}
impl BatchTime {
    /// The next back-to-back batch toward `target_logical_ms` from the
    /// committed game time: at most [`MAX_BATCH_LOGICAL_MS`] of game time,
    /// with the actual security time `security_ms` and no hold.
    ///
    /// A frame hitch (a GC pause, a notification shade) leaves the driver
    /// behind real time. It catches up by staging and committing these
    /// batches one after another until game time reaches the target. When
    /// the commits themselves are the bottleneck (a commit round trip over
    /// 50 ms), this clamp leaves a deficit; the term-0 driver bounds it by
    /// pacing its clock (`LivePrimary::pace`), and the batch declares that
    /// hold ([`Self::held_ms`]) so it is not counted as skew.
    pub fn toward(committed_logical_ms: u64, target_logical_ms: u64, security_ms: u64) -> Self {
        Self {
            logical_ms: target_logical_ms
                .min(committed_logical_ms.saturating_add(MAX_BATCH_LOGICAL_MS))
                .max(committed_logical_ms),
            security_ms,
            held_ms: 0,
        }
    }
}
/// The most game time one batch may advance (authority is batched
/// at most every 50 ms of logical time). Staging refuses more (or
/// less than the committed time) with `Bounds`, in every state, before any
/// native work and without latching the runtime: nothing was mutated, and
/// the driver splits the elapsed time with [`BatchTime::toward`].
pub const MAX_BATCH_LOGICAL_MS: u64 = 50;
/// The game/security skew budget (250 ms): the native check
/// refuses a batch whose game time is further than this from its anchor,
/// either way, once the declared hold ([`BatchTime::held_ms`]) is taken off.
/// `LivePrimary::pace` holds the term-0 driver's clock at most this far past
/// the last commit.
pub const MAX_GAME_GAP_MS: u64 = 250;
/// While the term-0 original is behind (`LivePrimary::behind`): commits that
/// moved game time on for this long with no stop of `FREEZE_AFTER_MS` clear
/// it, though the clock may still sit at the budget (a commit cycle over
/// 50 ms keeps it there, and the game runs on, slower than real time).
pub const BEHIND_CLEAR_MS: u64 = 250;
/// The most real security time the first armed batch may carry past the
/// arm-clock sample taken at the freeze (`LobbyOffer::prepare`).
///
/// Game time is held from the freeze to the first armed commit; security
/// time is not (design: intentional frozen arming time is excluded only
/// from game time, while existing security timestamps continue to age). The
/// first term-0 batch therefore names the actual monotonic time, and every
/// security deadline that fell during the freeze fires in that batch. The
/// freeze can legitimately last as long as every arming window together:
/// consent ([`CONSENT_WINDOW_MS`]), activation ([`ACTIVATION_WINDOW_MS`]) and
/// the switch (the pin may retry until [`SWITCH_LEAVE_MS`] +
/// [`SWITCH_ROUTE_MS`] after `Switch`, then routes get another
/// [`SWITCH_ROUTE_MS`]), so the bound is anchored on the end of those windows
/// plus 5 s for the first commit. A
/// later sample is refused (`Closed`): it is not this attempt's clock. The
/// bound only refuses; it never moves a deadline, and a forward jump can
/// only expire maximum lifetimes sooner.
pub const ARMED_FIRST_COMMIT_MAX_MS: u64 =
    CONSENT_WINDOW_MS + ACTIVATION_WINDOW_MS + SWITCH_LEAVE_MS + 2 * SWITCH_ROUTE_MS + 5000;
/// The pure time bound on a batch: game time neither runs backwards nor
/// advances more than [`MAX_BATCH_LOGICAL_MS`] from the committed authority.
pub(crate) fn check_batch_span(host: &HostAuthority, time: BatchTime) -> Result<()> {
    if time.logical_ms < host.now || time.logical_ms - host.now > MAX_BATCH_LOGICAL_MS {
        return Err(Error::Bounds);
    }
    Ok(())
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Effect {
    Reliable { peer: PeerKey, bytes: Vec<u8> },
    Lossy { peer: PeerKey, bytes: Vec<u8> },
    Kick(PeerKey),
    Disconnect(PeerKey),
    ConfirmTimeout(PeerKey),
    Open(bool),
    Shutdown,
}
#[derive(Serialize, Deserialize)]
struct BatchImage {
    schema: u32,
    match_id: u64,
    logical_ms: u64,
    binding: Binding,
    #[serde(deserialize_with = "decented_net::migration::bounded_vec::<_,_,1048576>")]
    runner: Vec<u8>,
    #[serde(deserialize_with = "decented_net::migration::bounded_vec::<_,_,256>")]
    effects: Vec<Effect>,
}
struct Capture {
    events: std::collections::VecDeque<HostNetEvent>,
    rtts: BTreeMap<PeerKey, Option<u32>>,
    effects: Vec<Effect>,
    bytes: usize,
    overflow: bool,
}
impl Capture {
    fn push(&mut self, effect: Effect) {
        let bytes = match &effect {
            Effect::Reliable { bytes, .. } | Effect::Lossy { bytes, .. } => bytes.len(),
            _ => 0,
        };
        if self.overflow
            || bytes > decented_net::MAX_RELIABLE_LEN
            || self.effects.len() >= decented_net::migration::MAX_BATCH
            || self
                .bytes
                .checked_add(bytes)
                .is_none_or(|n| n > decented_net::migration::MAX_OUTBOX_BYTES)
        {
            self.overflow = true;
            return;
        }
        self.bytes += bytes;
        self.effects.push(effect);
    }
}
struct CaptureHost(std::sync::Arc<std::sync::Mutex<Capture>>);
impl HostTransport for CaptureHost {
    fn poll(&mut self) -> Option<HostNetEvent> {
        self.0.lock().unwrap().events.pop_front()
    }
    fn send_reliable(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        self.0
            .lock()
            .unwrap()
            .push(Effect::Reliable { peer, bytes });
    }
    fn send_lossy(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        self.0.lock().unwrap().push(Effect::Lossy { peer, bytes });
    }
    fn kick(&mut self, peer: PeerKey) {
        self.0.lock().unwrap().push(Effect::Kick(peer));
    }
    fn disconnect(&mut self, peer: PeerKey) {
        self.0.lock().unwrap().push(Effect::Disconnect(peer));
    }
    fn confirm_timeout(&mut self, peer: PeerKey) {
        self.0.lock().unwrap().push(Effect::ConfirmTimeout(peer));
    }
    fn set_open(&mut self, open: bool) {
        self.0.lock().unwrap().push(Effect::Open(open));
    }
    fn set_open_keeping_token(&mut self, open: bool) {
        self.set_open(open);
    }
    fn rtt_ms(&self, peer: PeerKey) -> Option<u32> {
        self.0.lock().unwrap().rtts.get(&peer).copied().flatten()
    }
    fn shutdown(&mut self) {
        self.0.lock().unwrap().push(Effect::Shutdown);
    }
}
pub struct ReliableIntent {
    pub player: u64,
    pub sequence: u64,
    pub bytes: Vec<u8>,
}
pub struct LossyInput {
    pub player: u64,
    pub bytes: Vec<u8>,
}
pub fn checkpoint_batch(
    host: &HostAuthority,
    bots: &crate::BotCrew,
    layout: RunnerLayout,
) -> Result<(Binding, Vec<u8>)> {
    if !bots.migration_is_armed() {
        return Err(Error::Invalid("batch needs armed bot journals"));
    }
    if host.migration_clock_anchor.is_none() {
        return Err(Error::Closed);
    }
    let (binding, runner) = checkpoint_runner(host, bots, layout)?;
    let image = BatchImage {
        schema: SCHEMA,
        match_id: u64::from(host.match_count),
        logical_ms: host.now,
        binding: binding.clone(),
        runner,
        effects: vec![],
    };
    Ok((binding, encode_component(&image)?))
}
pub struct StagedBatch {
    image: BatchImage,
    session: decented_net::migration::SessionImage,
    marks: Vec<decented_net::migration::Watermark>,
    base: decented_net::migration::Receipt,
    selected_views: Vec<(u64, u64)>,
}
impl StagedBatch {
    pub fn selected_views(&self) -> &[(u64, u64)] {
        &self.selected_views
    }
    pub fn session(&self) -> &decented_net::migration::SessionImage {
        &self.session
    }
    pub fn effects(&self) -> &[Effect] {
        &self.image.effects
    }
    /// Queue ACKs are speculative metadata. They release reliable proof logs
    /// only after this entire authority batch is installed and acknowledged.
    pub fn acknowledge_deliveries(
        &mut self,
        root: &decented_net::migration::Root,
        primary: &decented_net::migration::Primary,
        queues: &[&decented_net::migration::PlayerQueue],
    ) -> Result<()> {
        use decented_net::migration::Delivery;
        if primary.receipt() != &self.base {
            return Err(Error::Stale);
        }
        if queues.len() > decented_net::migration::MAX_PLAYERS {
            return Err(Error::Bounds);
        }
        let mut marks = self.marks.clone();
        let mut players = std::collections::BTreeSet::new();
        for queue in queues {
            queue.validate_for(root, primary)?;
            if !players.insert(queue.player()) {
                return Err(Error::Conflict);
            }
            if !self
                .session
                .members
                .iter()
                .any(|m| m.player == queue.player() && m.key.is_some())
            {
                // A member this batch departed (a kick, or a park past its
                // grace): its watermark retires here, so its ACK is moot.
                let retiring = marks
                    .iter()
                    .any(|m| m.player == queue.player() && m.retired)
                    && primary
                        .receipt()
                        .watermarks
                        .iter()
                        .any(|m| m.player == queue.player() && !m.retired);
                if retiring {
                    continue;
                }
                return Err(Error::Unauthorized);
            }
            let mark = marks
                .iter_mut()
                .find(|m| m.player == queue.player() && !m.retired)
                .ok_or(Error::Unauthorized)?;
            let ack = queue.output_ack();
            if ack < mark.output_ack
                || ack > primary.output_ceiling(queue.player(), Delivery::Reliable)
            {
                return Err(Error::Invalid("human output ACK"));
            }
            mark.output_ack = ack;
        }
        self.marks = marks;
        Ok(())
    }
    pub fn outputs(
        &self,
        primary: &decented_net::migration::Primary,
    ) -> Result<Vec<decented_net::migration::Output>> {
        use decented_net::migration::{Delivery, Output};
        let mut allocated = BTreeMap::new();
        let mut outputs = Vec::new();
        for effect in &self.image.effects {
            let (peer, bytes, delivery) = match effect {
                Effect::Reliable { peer, bytes } => (*peer, bytes, Delivery::Reliable),
                Effect::Lossy { peer, bytes } => (*peer, bytes, Delivery::Lossy),
                _ => continue,
            };
            let player = self
                .session
                .members
                .iter()
                .find(|m| m.logical_peer == peer)
                .ok_or(Error::Unauthorized)?
                .player;
            let ceiling = allocated
                .entry((player, u8::from(delivery == Delivery::Lossy)))
                .or_insert_with(|| primary.output_ceiling(player, delivery));
            *ceiling = ceiling.checked_add(1).ok_or(Error::Bounds)?;
            outputs.push(Output {
                recipient: player,
                delivery,
                sequence: *ceiling,
                bytes: bytes.clone(),
            });
        }
        Ok(outputs)
    }
    pub fn prepare_actor(
        &self,
        actor: &mut impl decented_net::migration::PublicationActor,
    ) -> Result<()> {
        if actor.primary().receipt() != &self.base {
            return Err(Error::Stale);
        }
        let outputs = self.outputs(actor.primary())?;
        actor.prepare(self.session.clone(), self.marks.clone(), outputs)
    }
    pub fn adopt_actor(
        self,
        actor: &mut impl decented_net::migration::PublicationActor,
        certified: &[decented_net::migration::CertifiedOutput],
        services: Services,
    ) -> Result<(
        RestoredRunner,
        Vec<decented_net::migration::CertifiedOutput>,
        Vec<Effect>,
    )> {
        let root = actor.root().clone();
        actor.adopt(|primary| {
            if primary.receipt().index != self.base.index.checked_add(1).ok_or(Error::Bounds)?
                || primary.receipt().parent != self.base.digest(&root.context()?)?
                || primary.committed_image() != self.session.encode(&root)?
            {
                return Err(Error::Conflict);
            }
            validate_effects(
                &self.image.effects,
                &self.session.members,
                &certified
                    .iter()
                    .map(|r| r.output.clone())
                    .collect::<Vec<_>>(),
            )?;
            if certified.len() != primary.receipt().outputs_count as usize {
                return Err(Error::Conflict);
            }
            for (ordinal, record) in certified.iter().enumerate() {
                record.verify(&root.context()?)?;
                if record.receipt != *primary.receipt() || record.ordinal as usize != ordinal {
                    return Err(Error::Conflict);
                }
            }
            let runner = restore_runner(
                &self.image.runner,
                &self.image.binding,
                null_host(),
                services.admission,
                services.presence,
            )?;
            primary.claim_adoption(&primary.receipt().clone())?;
            let controls = self
                .image
                .effects
                .into_iter()
                .filter(|e| !matches!(e, Effect::Reliable { .. } | Effect::Lossy { .. }))
                .collect();
            Ok((runner, certified.to_vec(), controls))
        })
    }
}
fn validate_effects(
    effects: &[Effect],
    members: &[decented_net::migration::SessionMember],
    outputs: &[decented_net::migration::Output],
) -> Result<()> {
    use decented_net::migration::Delivery;
    let mut outputs = outputs.iter();
    for effect in effects {
        let (peer, bytes, delivery) = match effect {
            Effect::Reliable { peer, bytes } => (*peer, bytes, Delivery::Reliable),
            Effect::Lossy { peer, bytes } => (*peer, bytes, Delivery::Lossy),
            _ => continue,
        };
        let player = members
            .iter()
            .find(|m| m.logical_peer == peer)
            .ok_or(Error::Unauthorized)?
            .player;
        let output = outputs.next().ok_or(Error::Gap)?;
        if output.recipient != player || output.delivery != delivery || output.bytes != *bytes {
            return Err(Error::Conflict);
        }
    }
    if outputs.next().is_some() {
        return Err(Error::Conflict);
    }
    Ok(())
}
/// Keyed human members of `session` with no native seat in `host`: neither
/// their logical peer nor their seat is held. A departure batch that addressed
/// an output to the departing member keeps it so, for exactly that batch (see
/// `stage_batch_limited`), and the next batch retires it.
fn seatless_members(
    session: &decented_net::migration::SessionImage,
    host: &HostAuthority,
) -> Vec<u64> {
    session
        .members
        .iter()
        .filter(|m| {
            m.key.is_some()
                && !host.peer_slot.contains_key(&m.logical_peer)
                && !host.players.contains_key(&m.seat)
        })
        .map(|m| m.player)
        .collect()
}
fn validate_bot_metadata(
    root: &decented_net::migration::Root,
    session: &decented_net::migration::SessionImage,
    marks: &[decented_net::migration::Watermark],
    runner: &RestoredRunner,
) -> Result<()> {
    // Every member is seated natively, except a seatless one (see
    // `seatless_members`); every seated player is a member.
    let seatless = seatless_members(session, &runner.authority);
    for member in &session.members {
        if seatless.contains(&member.player) {
            continue;
        }
        let player = runner
            .authority
            .players
            .get(&member.seat)
            .ok_or(Error::Gap)?;
        if player.peer != Some(member.logical_peer)
            || runner.authority.peer_slot.get(&member.logical_peer) != Some(&member.seat)
            || player.bot != member.key.is_none()
            || player
                .persona
                .as_ref()
                .is_some_and(|persona| member.key != Some(persona.pubkey))
        {
            return Err(Error::Conflict);
        }
    }
    if runner
        .authority
        .players
        .values()
        .filter(|p| p.peer.is_some())
        .count()
        != session.members.len() - seatless.len()
    {
        return Err(Error::Conflict);
    }
    runner.bots.migration_validate_members(
        &root.context()?,
        &session.members,
        runner.layout == RunnerLayout::Mux,
    )?;
    runner
        .bots
        .migration_validate_inputs(marks, &session.inputs)
}
/// Fresh complete runner from a committed session image. The caller supplies
/// the same local services the saved runner requires; nothing else is created.
pub fn committed_runner(
    root: &decented_net::migration::Root,
    image: &[u8],
    services: Services,
) -> Result<RestoredRunner> {
    let session = decented_net::migration::SessionImage::decode(root, image)?;
    let batch: BatchImage = decode_component(&session.game)?;
    if batch.schema != SCHEMA
        || batch.match_id != session.match_id
        || batch.logical_ms != session.logical_ms
    {
        return Err(Error::Conflict);
    }
    restore_runner(
        &batch.runner,
        &batch.binding,
        null_host(),
        services.admission,
        services.presence,
    )
}
/// Arming checks the same complete game/session route binding as later
/// proposals; a common root alone does not establish who owns a game peer.
pub fn validate_initial(
    root: &decented_net::migration::Root,
    session: &decented_net::migration::SessionImage,
    services: Services,
) -> Result<Vec<u8>> {
    session.validate_initial(root)?;
    let image: BatchImage = decode_component(&session.game)?;
    if !image.effects.is_empty() {
        return Err(Error::Conflict);
    }
    let candidate = decented_net::migration::Candidate {
        // Validation-only envelope; the owning actor allocates the wire ID.
        sequence: 1,
        term: 0,
        index: 0,
        parent: [0; 32],
        logical_ms: session.logical_ms,
        image: session.encode(root)?,
        watermarks: session
            .members
            .iter()
            .map(|m| decented_net::migration::Watermark {
                player: m.player,
                input: 0,
                output_ack: 0,
                retired: false,
            })
            .collect(),
        outputs: vec![],
    };
    // `validate_candidate` accepts a member with no native seat (one kept
    // seatless by its departure batch). The initial image has no departure
    // batch behind it: every member is seated. Fray's `validate_initial`
    // already pins the members to the root; this states it on the game side.
    let (bytes, session, runner) = validate_restored(root, &candidate, services)?;
    if !seatless_members(&session, &runner.authority).is_empty() {
        return Err(Error::Invalid("seatless member in the initial image"));
    }
    Ok(bytes)
}
/// Fresh restore and canonical equivalence plus exact captured-output binding.
/// The callback is also used by Fray's standby actor before it may sign.
pub fn validate_candidate(
    root: &decented_net::migration::Root,
    candidate: &decented_net::migration::Candidate,
    services: Services,
) -> Result<Vec<u8>> {
    validate_restored(root, candidate, services).map(|(bytes, _, _)| bytes)
}
/// Which members an accepted candidate held seatless, keyed by the hash of
/// its image. The validator stores it on every acceptance; the next
/// validation reads it when `previous` is that image, instead of restoring
/// the previous runner. The key is the whole image, so a stale entry (a
/// candidate accepted but never installed, a recovery image) never matches:
/// its validation restores, and replaces the entry.
///
/// It also keeps the [`game_activity`] of the last accepted candidate, so the
/// standby learns the activity of each image it installs without a second
/// restore.
#[derive(Default)]
pub struct SeatlessCache(
    Option<(Hash, Vec<u64>)>,
    Option<decented_net::migration::Activity>,
);
impl SeatlessCache {
    /// The [`game_activity`] of the candidate accepted last, if any.
    pub(crate) fn accepted_activity(&self) -> Option<decented_net::migration::Activity> {
        self.1
    }
}
/// Fray's watch activity for a committed game. `Advancing` only while game
/// time runs: a match counting down or playing, or a 3-2-1 (in the lobby or
/// on the results screen) counting to its start, or the end-of-match grace
/// (`Ending`), whose timer (`RESULTS_GRACE_MS`) runs to the results while the
/// driver commits every frame. Everything else is `Idle`: the lobby, the
/// results screen and the armed lobby before the first commit. While
/// both sides are `Idle`, a Pulse answering a probe is standby progress
/// (Fray's "truly idle lobby/results state"); while `Advancing`, only a
/// receipt whose game time advanced is, so a live pulse cannot mask stalled
/// commits.
pub(crate) fn game_activity(host: &HostAuthority) -> decented_net::migration::Activity {
    use super::HostPhase;
    use decented_net::migration::Activity;
    match host.phase {
        HostPhase::Countdown | HostPhase::Playing | HostPhase::Ending => Activity::Advancing,
        HostPhase::Lobby | HostPhase::Results if host.rematch_at.is_some() => Activity::Advancing,
        HostPhase::Lobby | HostPhase::Results => Activity::Idle,
    }
}
/// [`validate_candidate`] against the installed `previous` image, as Fray's
/// restore callback supplies it to the standby and the successor. A member
/// kept seatless (its departure batch addressed an output to it) lives
/// exactly one batch: in the candidate it must be addressed by the
/// candidate's own effects and must have been a seated member of `previous`;
/// and every member seatless in `previous` must be gone from the candidate
/// (retired), whatever its seat there, so a hostile original cannot seat it
/// again and undo the departure. This form has no cache: it restores the
/// previous runner to learn which members `previous` held seatless.
pub fn validate_candidate_after(
    root: &decented_net::migration::Root,
    candidate: &decented_net::migration::Candidate,
    previous: &decented_net::migration::SessionImage,
    services: impl FnMut() -> Services,
) -> Result<Vec<u8>> {
    validate_candidate_cached(
        root,
        candidate,
        previous,
        &mut SeatlessCache::default(),
        services,
    )
}
/// [`validate_candidate_after`] with the validator's [`SeatlessCache`]: the
/// previous runner is restored only when the cache does not hold `previous`
/// (the first validation after activation or after recovery). The checks
/// are the same.
pub fn validate_candidate_cached(
    root: &decented_net::migration::Root,
    candidate: &decented_net::migration::Candidate,
    previous: &decented_net::migration::SessionImage,
    cache: &mut SeatlessCache,
    mut services: impl FnMut() -> Services,
) -> Result<Vec<u8>> {
    let (bytes, session, runner) = validate_restored(root, candidate, services())?;
    let seatless = seatless_members(&session, &runner.authority);
    let image: BatchImage = decode_component(&session.game)?;
    let key = state_hash(&previous.encode(root)?)?;
    let seatless_before = match cache.0.take() {
        Some((cached, players)) if cached == key => players,
        _ => {
            let saved: BatchImage = decode_component(&previous.game)?;
            let supplied = services();
            let before = restore_runner(
                &saved.runner,
                &saved.binding,
                null_host(),
                supplied.admission,
                supplied.presence,
            )?;
            seatless_members(previous, &before.authority)
        }
    };
    if seatless_before
        .iter()
        .any(|player| session.members.iter().any(|m| m.player == *player))
    {
        return Err(Error::Invalid("seatless member past its departure batch"));
    }
    for player in &seatless {
        let member = session
            .members
            .iter()
            .find(|m| m.player == *player)
            .ok_or(Error::Gap)?;
        let addressed = image.effects.iter().any(|effect| {
            matches!(effect, Effect::Reliable { peer, .. } | Effect::Lossy { peer, .. }
                if *peer == member.logical_peer)
        });
        if !addressed || !previous.members.iter().any(|m| m == member) {
            return Err(Error::Invalid("seatless member past its departure batch"));
        }
    }
    cache.0 = Some((state_hash(&session.encode(root)?)?, seatless));
    cache.1 = Some(game_activity(&runner.authority));
    Ok(bytes)
}
fn validate_restored(
    root: &decented_net::migration::Root,
    candidate: &decented_net::migration::Candidate,
    services: Services,
) -> Result<(
    Vec<u8>,
    decented_net::migration::SessionImage,
    RestoredRunner,
)> {
    let session = decented_net::migration::SessionImage::decode(root, &candidate.image)?;
    let image: BatchImage = decode_component(&session.game)?;
    if image.schema != SCHEMA
        || image.match_id != session.match_id
        || image.logical_ms != candidate.logical_ms
        || session.logical_ms != candidate.logical_ms
        || image.binding.config != session.config
    {
        return Err(Error::Conflict);
    }
    let runner = restore_runner(
        &image.runner,
        &image.binding,
        null_host(),
        services.admission,
        services.presence,
    )?;
    if runner.authority.now != session.logical_ms
        || u64::from(runner.authority.match_count) != session.match_id
    {
        return Err(Error::Conflict);
    }
    // Only a takeover revalidates. A term-0 image that already holds one
    // could never be taken over (`migration_revalidate_security` refuses it).
    if candidate.term == 0 && runner.authority.migration_revalidated.is_some() {
        return Err(Error::Invalid("term-0 image already revalidated"));
    }
    validate_bot_metadata(root, &session, &candidate.watermarks, &runner)?;
    let mut budget = Capture {
        events: Default::default(),
        rtts: Default::default(),
        effects: vec![],
        bytes: 0,
        overflow: false,
    };
    for effect in &image.effects {
        budget.push(effect.clone());
    }
    if budget.overflow {
        return Err(Error::Bounds);
    }
    validate_effects(&image.effects, &session.members, &candidate.outputs)?;
    Ok((candidate.image.clone(), session, runner))
}

/// Advance a fresh complete authority and every bot by one bounded batch.
/// Only bot intents present in the previous committed image enter authority
/// processing; newly generated followups remain journaled in the candidate.
/// Stage verified human queues together with the complete authority and bot
/// runner. Queue contents remain available through retries and lost receipts;
/// callers refresh them only after the actor accepts a committed receipt.
#[expect(clippy::too_many_arguments, reason = "Preserve the reviewed native migration staging interface.")]
pub fn stage_queued_batch(
    host: &HostAuthority,
    bots: &crate::BotCrew,
    layout: RunnerLayout,
    primary: &decented_net::migration::Primary,
    root: &decented_net::migration::Root,
    time: BatchTime,
    queues: &[&decented_net::migration::PlayerQueue],
    bot_outputs: &[decented_net::migration::CertifiedOutput],
    rtts: &BTreeMap<PeerKey, Option<u32>>,
    mut services: impl FnMut() -> Services,
    operation: impl FnMut(&mut HostAuthority, &mut crate::BotCrew) -> Result<()>,
) -> Result<StagedBatch> {
    try_stage_queued_batch(
        host,
        bots,
        layout,
        primary,
        root,
        time,
        queues,
        None,
        &[],
        bot_outputs,
        rtts,
        || Ok(services()),
        operation,
    )
}
/// The promoted device's own seat as a local input source of the successor
/// after `Resume`. It has no player link: its reliable intents (contiguous
/// numbers from its own retained journal) and its views are fed to the native
/// authority from the device itself and recorded in the seat's committed input
/// history, and its delivery watermark advances from the outputs its own
/// client applied. Fray's `LocalInputs` covers only keyless members (bots),
/// and this seat is keyed by the standby, so this route is game-side.
pub(super) struct OwnInputs {
    pub player: u64,
    pub originals: Vec<(u64, Vec<u8>)>,
    pub views: Vec<(u64, Vec<u8>)>,
    pub output_ack: u64,
}
#[allow(clippy::too_many_arguments)]
fn try_stage_queued_batch(
    host: &HostAuthority,
    bots: &crate::BotCrew,
    layout: RunnerLayout,
    primary: &decented_net::migration::Primary,
    root: &decented_net::migration::Root,
    time: BatchTime,
    queues: &[&decented_net::migration::PlayerQueue],
    own: Option<&OwnInputs>,
    departures: &[u64],
    bot_outputs: &[decented_net::migration::CertifiedOutput],
    rtts: &BTreeMap<PeerKey, Option<u32>>,
    mut services: impl FnMut() -> Result<Services>,
    mut operation: impl FnMut(&mut HostAuthority, &mut crate::BotCrew) -> Result<()>,
) -> Result<StagedBatch> {
    // A pure time refusal is not a capacity fault: never retry it smaller.
    check_batch_span(host, time)?;
    if queues.len() > decented_net::migration::MAX_PLAYERS {
        return Err(Error::Bounds);
    }
    let mut ordered = BTreeMap::new();
    for queue in queues {
        queue.validate_for(root, primary)?;
        if ordered.insert(queue.player(), *queue).is_some() {
            return Err(Error::Conflict);
        }
    }
    let base = decented_net::migration::SessionImage::decode(root, primary.committed_image())?;
    // A member the previous batch kept seatless left explicitly: none of its
    // queued inputs is fed, and this batch retires it (`stage_batch_limited`).
    let seatless = seatless_members(&base, host);
    let queues = &queues
        .iter()
        .copied()
        .filter(|q| !seatless.contains(&q.player()))
        .collect::<Vec<_>>()[..];
    // The promoted device's own seat is seatless in the base when its term-0
    // departure batch addressed it and the original died before the next
    // batch: it left. It is then no input source (no intent or view of it is
    // fed, its mark takes no ACK) and this batch retires it like any other
    // seatless member; the successor drops the seat once that commits.
    let own = own.filter(|o| !seatless.contains(&o.player));
    if let Some(own) = own {
        if ordered.contains_key(&own.player) {
            return Err(Error::Conflict);
        }
        if !base
            .members
            .iter()
            .any(|m| m.player == own.player && m.key == Some(root.standby))
        {
            return Err(Error::Unauthorized);
        }
    }
    let mut locals = Vec::new();
    for (player, _, _) in bots.migration_cuts()? {
        locals.push(decented_net::migration::LocalInputs {
            player,
            originals: bots.migration_pending(player)?,
        });
    }
    // A legal input backlog can expand into too many native effects. Retry a
    // smaller private prefix, bounded to ten sizes, without consuming journals
    // or changing any resource cap. Rotate fairly across human and bot sources.
    let mut limit = decented_net::migration::MAX_BATCH;
    loop {
        let mut intents = Vec::new();
        let mut lossy = Vec::new();
        let mut bot_cuts = BTreeMap::new();
        let mut selected_views = Vec::new();
        // The own seat takes at most one fair share of the record and byte
        // budgets, originals before views.
        let (mut own_records, mut own_bytes) = (0usize, 0usize);
        if let Some(own) = own {
            let share = (limit / (queues.len() + locals.len() + 1))
                .max(1)
                .min(limit);
            let byte_share =
                decented_net::migration::MAX_JOURNAL_BYTES / (queues.len() + locals.len() + 1);
            let handled = base.inputs.get(&own.player).ok_or(Error::Gap)?.handled();
            for (number, bytes) in own.originals.iter().filter(|(n, _)| *n > handled) {
                if own_records == share || own_bytes + bytes.len() > byte_share {
                    break;
                }
                own_records += 1;
                own_bytes += bytes.len();
                intents.push(ReliableIntent {
                    player: own.player,
                    sequence: *number,
                    bytes: bytes.clone(),
                });
            }
            for (number, bytes) in &own.views {
                if own_records == share || own_bytes + bytes.len() > byte_share {
                    break;
                }
                own_records += 1;
                own_bytes += bytes.len();
                selected_views.push((own.player, *number));
                lossy.push(LossyInput {
                    player: own.player,
                    bytes: bytes.clone(),
                });
            }
        }
        for input in decented_net::migration::select_player_and_local_inputs(
            root,
            primary,
            queues,
            &locals,
            limit - own_records,
            decented_net::migration::MAX_JOURNAL_BYTES - own_bytes,
        )? {
            match input {
                decented_net::migration::SelectedPlayerInput::Reliable {
                    player,
                    number,
                    bytes,
                } => {
                    if base
                        .members
                        .iter()
                        .any(|m| m.player == player && m.key.is_none())
                    {
                        bot_cuts.insert(player, number);
                    } else {
                        intents.push(ReliableIntent {
                            player,
                            sequence: number,
                            bytes,
                        });
                    }
                }
                decented_net::migration::SelectedPlayerInput::Lossy {
                    player,
                    number,
                    bytes,
                } => {
                    selected_views.push((player, number));
                    lossy.push(LossyInput { player, bytes });
                }
            }
        }
        match stage_batch_limited(
            host,
            bots,
            layout,
            primary,
            root,
            time,
            &intents,
            &lossy,
            bot_outputs,
            rtts,
            &mut services,
            &mut operation,
            limit,
            Some(&bot_cuts),
            departures,
        ) {
            Ok(mut staged) => {
                staged.acknowledge_deliveries(root, primary, queues)?;
                if let Some(own) = own {
                    let mark = staged
                        .marks
                        .iter_mut()
                        .find(|m| m.player == own.player && !m.retired)
                        .ok_or(Error::Unauthorized)?;
                    if own.output_ack < mark.output_ack
                        || own.output_ack
                            > primary.output_ceiling(
                                own.player,
                                decented_net::migration::Delivery::Reliable,
                            )
                    {
                        return Err(Error::Invalid("own seat output ACK"));
                    }
                    mark.output_ack = own.output_ack;
                }
                staged.selected_views = selected_views;
                return Ok(staged);
            }
            Err(Error::Bounds) if limit > 0 => limit /= 2,
            Err(error) => return Err(error),
        }
    }
}

#[expect(clippy::too_many_arguments, reason = "Preserve the reviewed native migration staging interface.")]
pub fn stage_batch(
    host: &HostAuthority,
    bots: &crate::BotCrew,
    layout: RunnerLayout,
    primary: &decented_net::migration::Primary,
    root: &decented_net::migration::Root,
    time: BatchTime,
    intents: &[ReliableIntent],
    lossy: &[LossyInput],
    bot_outputs: &[decented_net::migration::CertifiedOutput],
    rtts: &BTreeMap<PeerKey, Option<u32>>,
    mut services: impl FnMut() -> Services,
    operation: impl FnMut(&mut HostAuthority, &mut crate::BotCrew) -> Result<()>,
) -> Result<StagedBatch> {
    stage_batch_limited(
        host,
        bots,
        layout,
        primary,
        root,
        time,
        intents,
        lossy,
        bot_outputs,
        rtts,
        || Ok(services()),
        operation,
        decented_net::migration::MAX_JOURNAL_RECORDS,
        None,
        &[],
    )
}
// A callback's Bounds is an authority/service fault, not evidence that a
// smaller input prefix can fit. Preserve the one-retry rule for those faults.
fn native_callback_error(error: Error) -> Error {
    if error == Error::Bounds {
        Error::Invalid("native callback bounds fault")
    } else {
        error
    }
}
#[expect(clippy::too_many_arguments, reason = "Preserve the reviewed native migration staging interface.")]
fn stage_batch_limited(
    host: &HostAuthority,
    bots: &crate::BotCrew,
    layout: RunnerLayout,
    primary: &decented_net::migration::Primary,
    root: &decented_net::migration::Root,
    time: BatchTime,
    intents: &[ReliableIntent],
    lossy: &[LossyInput],
    bot_outputs: &[decented_net::migration::CertifiedOutput],
    rtts: &BTreeMap<PeerKey, Option<u32>>,
    mut services: impl FnMut() -> Result<Services>,
    mut operation: impl FnMut(&mut HostAuthority, &mut crate::BotCrew) -> Result<()>,
    input_limit: usize,
    selected_bots: Option<&BTreeMap<u64, u64>>,
    departures: &[u64],
) -> Result<StagedBatch> {
    use decented_net::migration::{Delivery, MAX_JOURNAL_BYTES, MAX_JOURNAL_RECORDS};
    primary.sender_sequence().check_live()?;
    let now = time.logical_ms;
    if primary.receipt().term == 0 && !host.migration_clock_running && primary.receipt().index != 0
    {
        return Err(Error::Closed);
    }
    let clock_anchor =
        host.migration_batch_clock(now, time.security_ms, time.held_ms, primary.receipt().term)?;
    primary.receipt().verify(&root.context()?)?;
    if primary.is_closed() || primary.pending().is_some() {
        return Err(Error::Closed);
    }
    if now < host.now
        || now - host.now > MAX_BATCH_LOGICAL_MS
        || intents.len() + lossy.len() > MAX_JOURNAL_RECORDS
        || bot_outputs.len() > decented_net::migration::MAX_BATCH
        || rtts.len() > super::MAX_PLAYERS
    {
        return Err(Error::Bounds);
    }
    let mut input_bytes = 0usize;
    for bytes in intents
        .iter()
        .map(|i| &i.bytes)
        .chain(lossy.iter().map(|i| &i.bytes))
    {
        input_bytes = input_bytes.checked_add(bytes.len()).ok_or(Error::Bounds)?;
        if bytes.len() > decented_net::MAX_RELIABLE_LEN || input_bytes > MAX_JOURNAL_BYTES {
            return Err(Error::Bounds);
        }
    }
    let (binding, base_bytes) = checkpoint_runner(host, bots, layout)?;
    let base = decented_net::migration::SessionImage::decode(root, primary.committed_image())?;
    let saved: BatchImage = decode_component(&base.game)?;
    if saved.runner != base_bytes
        || saved.logical_ms != host.now
        || saved.match_id != u64::from(host.match_count)
        || base.logical_ms != host.now
        || primary.receipt().logical_ms != host.now
        || base.match_id != saved.match_id
        || base.config != binding.config
        || saved.binding != binding
    {
        return Err(Error::Conflict);
    }
    for record in bot_outputs {
        record.verify(&root.context()?)?;
        if record.receipt.index > primary.receipt().index
            || record.receipt.term > primary.receipt().term
            || record.receipt.logical_ms > primary.receipt().logical_ms
        {
            return Err(Error::Stale);
        }
        if record.receipt.index == primary.receipt().index
            && record.receipt.digest(&root.context()?)?
                != primary.receipt().digest(&root.context()?)?
        {
            return Err(Error::Conflict);
        }
    }
    for attempt in 0..2 {
        primary.sender_sequence().check_live()?;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let supplied = services().map_err(native_callback_error)?;
            if supplied.presence.as_ref().is_some_and(|(key, _)| {
                *key != if primary.receipt().term == 0 {
                    root.host
                } else {
                    root.standby
                }
            }) {
                return Err(Error::Unauthorized);
            }
            let capture = std::sync::Arc::new(std::sync::Mutex::new(Capture {
                events: Default::default(),
                rtts: rtts.clone(),
                effects: vec![],
                bytes: 0,
                overflow: false,
            }));
            let mut runner = restore_runner(
                &base_bytes,
                &binding,
                Box::new(CaptureHost(capture.clone())),
                supplied.admission,
                supplied.presence,
            )?;
            runner
                .authority
                .migration_set_security_time(time.security_ms)?;
            runner.authority.migration_clock_anchor = Some(clock_anchor);
            runner.authority.migration_clock_running = true;
            if !runner.bots.migration_is_armed() {
                return Err(Error::Closed);
            }
            validate_bot_metadata(root, &base, &primary.receipt().watermarks, &runner)?;
            let mut session = base.clone();
            let mut events = Vec::new();
            let mut bytes = input_bytes;
            // A committed ordinary departure: a survivor whose link stayed
            // down past the successor's reconnect grace. (A term-0 link drop
            // is not one: the route parks and the player stays.) Its native
            // `Left` runs first among the batch's events; only a remote human
            // with no input in this batch may depart this way. The batch can
            // still address it: the host command (`operation`) and a rematch
            // 3-2-1 reaching 0 in `update` both run before the events are
            // read, as natively. Such an output is kept (v0.1 decision): the
            // member then stays, seatless, for this one batch, and the next
            // batch retires it. Otherwise it retires in this batch.
            //
            // The authority's own seat is local and has no link to drop: the
            // original's in term 0, the promoted standby's afterwards. In term
            // 0 the standby device's seat is a remote human like any other.
            let local = if primary.receipt().term == 0 {
                root.host
            } else {
                root.standby
            };
            let retiring = seatless_members(&base, &runner.authority);
            let mut leaving = Vec::new();
            for player in departures.iter().filter(|p| !retiring.contains(p)) {
                let member = session
                    .members
                    .iter()
                    .find(|m| m.player == *player && m.key.is_some() && m.key != Some(local))
                    .ok_or(Error::Unauthorized)?;
                if leaving.iter().any(|(_, peer)| *peer == member.logical_peer) {
                    return Err(Error::Conflict);
                }
                leaving.push((*player, member.logical_peer));
                events.push(HostNetEvent::Left {
                    peer: member.logical_peer,
                });
            }
            // A seatless member (kept by the previous batch) retires in this
            // one, with no native event: its seat is already gone.
            if intents
                .iter()
                .map(|i| i.player)
                .chain(lossy.iter().map(|i| i.player))
                .any(|p| retiring.contains(&p) || leaving.iter().any(|(l, _)| *l == p))
            {
                return Err(Error::Conflict);
            }
            for (player, _, _) in runner.bots.migration_cuts()? {
                let member = session
                    .members
                    .iter()
                    .find(|m| m.player == player && m.key.is_none())
                    .ok_or(Error::Unauthorized)?;
                for (sequence, payload) in runner.bots.migration_pending(player)? {
                    let history = session.inputs.get_mut(&player).ok_or(Error::Gap)?;
                    if !history.check(sequence, &payload)? {
                        continue;
                    }
                    if selected_bots.is_some_and(|cuts| sequence > *cuts.get(&player).unwrap_or(&0))
                    {
                        break;
                    }
                    if events.len() + intents.len() + lossy.len() >= input_limit
                        || bytes
                            .checked_add(payload.len())
                            .is_none_or(|n| n > MAX_JOURNAL_BYTES)
                    {
                        break;
                    }
                    if history.record(sequence, &payload)? {
                        bytes = bytes.checked_add(payload.len()).ok_or(Error::Bounds)?;
                        if bytes > MAX_JOURNAL_BYTES || events.len() >= MAX_JOURNAL_RECORDS {
                            return Err(Error::Bounds);
                        }
                        events.push(HostNetEvent::Reliable {
                            peer: member.logical_peer,
                            bytes: payload,
                        });
                    }
                }
            }
            for input in intents {
                let member = session
                    .members
                    .iter()
                    .find(|m| m.player == input.player && m.key.is_some())
                    .ok_or(Error::Unauthorized)?;
                if session
                    .inputs
                    .get_mut(&input.player)
                    .ok_or(Error::Gap)?
                    .record(input.sequence, &input.bytes)?
                {
                    events.push(HostNetEvent::Reliable {
                        peer: member.logical_peer,
                        bytes: input.bytes.clone(),
                    });
                }
            }
            for input in lossy {
                let member = session
                    .members
                    .iter()
                    .find(|m| m.player == input.player && m.key.is_some())
                    .ok_or(Error::Unauthorized)?;
                events.push(HostNetEvent::Lossy {
                    peer: member.logical_peer,
                    bytes: input.bytes.clone(),
                });
            }
            if events.len() > MAX_JOURNAL_RECORDS || bytes > MAX_JOURNAL_BYTES {
                return Err(Error::Bounds);
            }
            capture.lock().map_err(|_| Error::Closed)?.events = events.into_iter().collect();
            runner
                .clock
                .store(now, std::sync::atomic::Ordering::Relaxed);
            primary.sender_sequence().check_live()?;
            operation(&mut runner.authority, &mut runner.bots).map_err(native_callback_error)?;
            primary.sender_sequence().check_live()?;
            // Every lossy view of the batch lands at this one instant; relay the
            // newest snapshot per player, not the first.
            runner.authority.migration_hold_snapshot_relays();
            runner.authority.update(now);
            runner
                .bots
                .migration_acknowledge(&root.context()?, primary.receipt())?;
            let mut marks = primary.receipt().watermarks.clone();
            for (player, _, _) in runner.bots.migration_cuts()? {
                let records: Vec<_> = bot_outputs
                    .iter()
                    .filter(|r| r.output.recipient == player)
                    .cloned()
                    .collect();
                runner.bots.migration_step(
                    &root.context()?,
                    player,
                    now,
                    time.security_ms,
                    &records,
                    false,
                )?;
            }
            for (player, applied, _) in runner.bots.migration_cuts()? {
                if applied != primary.output_ceiling(player, Delivery::Reliable) {
                    return Err(Error::Gap);
                }
                marks
                    .iter_mut()
                    .find(|m| m.player == player && !m.retired)
                    .ok_or(Error::Gap)?
                    .output_ack = applied;
            }
            for mark in &mut marks {
                if !mark.retired {
                    mark.input = session
                        .inputs
                        .get(&mark.player)
                        .ok_or(Error::Gap)?
                        .handled();
                }
            }
            let mut captured = capture.lock().map_err(|_| Error::Closed)?;
            if captured.overflow {
                return Err(Error::Bounds);
            }
            if !captured.events.is_empty() {
                return Err(Error::Gap);
            }
            // An explicit departure made natively in this batch: a host
            // `kick` (or the in-match `migration_depart` of a player parked
            // past its grace, or a strike's kick) removed a seat that the base
            // held. It commits as a departure, exactly like one named in
            // `departures`. An input of the leaver fed in this batch is still
            // recorded in its history (which goes with the member), but the
            // native authority reads it after the removal and ignores it, as
            // it ignores a frame from a peer it kicked. The authority's own
            // seat is never departed this way.
            for member in &base.members {
                if member.key.is_none()
                    || retiring.contains(&member.player)
                    || leaving.iter().any(|(player, _)| *player == member.player)
                    || runner.authority.peer_slot.contains_key(&member.logical_peer)
                    || runner.authority.players.contains_key(&member.seat)
                {
                    continue;
                }
                if member.key == Some(local) {
                    return Err(Error::Conflict);
                }
                leaving.push((member.player, member.logical_peer));
            }
            // Nothing is dropped at staging. A departing member addressed by
            // this batch stays a member, seatless, so its output enters the
            // replicated outbox like any other; every other departing member
            // and every seatless member of the base leave the image and their
            // watermarks retire (Fray then prunes their outbox records). The
            // native removal of their seats is checked below against the
            // remaining members.
            let mut kept: Vec<u64> = leaving
                .iter()
                .filter(|(_, peer)| {
                    captured.effects.iter().any(|effect| {
                        matches!(effect, Effect::Reliable { peer: to, .. } | Effect::Lossy { peer: to, .. }
                            if to == peer)
                    })
                })
                .map(|(player, _)| *player)
                .collect();
            let removed: Vec<u64> = retiring
                .iter()
                .copied()
                .chain(leaving.iter().map(|(player, _)| *player))
                .filter(|player| !kept.contains(player))
                .collect();
            if !removed.is_empty() {
                session.members.retain(|m| !removed.contains(&m.player));
                session.inputs.retain(|p, _| !removed.contains(p));
                session.membership_revision = session
                    .membership_revision
                    .checked_add(1)
                    .ok_or(Error::Bounds)?;
                for mark in &mut marks {
                    if removed.contains(&mark.player) {
                        mark.retired = true;
                    }
                }
            }
            kept.sort_unstable();
            let mut seatless = seatless_members(&session, &runner.authority);
            seatless.sort_unstable();
            if seatless != kept {
                return Err(Error::Conflict);
            }
            let (binding, runner_bytes) =
                checkpoint_runner(&runner.authority, &runner.bots, layout)?;
            let image = BatchImage {
                schema: SCHEMA,
                match_id: u64::from(runner.authority.match_count),
                logical_ms: now,
                binding: binding.clone(),
                runner: runner_bytes,
                effects: std::mem::take(&mut captured.effects),
            };
            session.game = encode_component(&image)?;
            session.match_id = image.match_id;
            session.logical_ms = now;
            session.config = binding.config;
            session.validate_successor(root, &base, &marks, now)?;
            session.encode(root)?;
            validate_bot_metadata(root, &session, &marks, &runner)?;
            Ok(StagedBatch {
                image,
                session,
                marks,
                base: primary.receipt().clone(),
                selected_views: Vec::new(),
            })
        }))
        .unwrap_or(Err(Error::Invalid("twang authority batch panic")));
        match result {
            Ok(batch) => return Ok(batch),
            Err(error) if attempt == 1 => return Err(error),
            _ => {}
        }
    }
    Err(Error::Invalid("twang authority batch fault"))
}

enum FrozenCause<'a> {
    Input {
        player: u64,
        sequence: u64,
        bytes: &'a [u8],
    },
    Departures(&'a [u64]),
    LocalOutputs(&'a [decented_net::migration::CertifiedOutput]),
}
struct FrozenBatch {
    image: Vec<u8>,
    outputs: Vec<decented_net::migration::Output>,
    local: Vec<decented_net::migration::LocalRecoveryCut>,
}
fn recovery_ceilings(recovery: &decented_net::migration::Recovery) -> BTreeMap<(u64, u8), u64> {
    use decented_net::migration::Delivery;
    recovery
        .sequencer()
        .receipt()
        .watermarks
        .iter()
        .flat_map(|m| {
            [Delivery::Reliable, Delivery::Lossy]
                .into_iter()
                .map(move |delivery| {
                    (
                        (m.player, u8::from(delivery == Delivery::Lossy)),
                        recovery.sequencer().stream_ceiling(m.player, delivery),
                    )
                })
        })
        .collect()
}
/// Execute one original journal entry on a fresh runner at C. Fray owns the
/// single retry; this adapter never calls the ordinary host/bot frame loops.
/// Exact native restore followed by the approved security-only reset. Fray
/// installs the fixed boundary and owns the only retry; no game frame runs.
pub fn recover_security(
    recovery: &mut decented_net::migration::Recovery,
    keys: &decented_net::Keys,
    now_ms: u64,
    mut services: impl FnMut() -> Services,
) -> Result<decented_net::migration::Receipt> {
    let root = recovery.root().clone();
    let promotion = recovery.promotion().clone();
    recovery.revalidate_security(keys, now_ms, |raw, boundary| {
        let mut session = decented_net::migration::SessionImage::decode(&root, raw)?;
        let saved: BatchImage = decode_component(&session.game)?;
        let supplied = services();
        if supplied
            .presence
            .as_ref()
            .is_some_and(|(key, _)| *key != root.standby)
        {
            return Err(Error::Unauthorized);
        }
        let capture = std::sync::Arc::new(std::sync::Mutex::new(Capture {
            events: Default::default(),
            rtts: Default::default(),
            effects: vec![],
            bytes: 0,
            overflow: false,
        }));
        let mut runner = restore_runner(
            &saved.runner,
            &saved.binding,
            Box::new(CaptureHost(capture.clone())),
            supplied.admission,
            supplied.presence,
        )?;
        runner
            .authority
            .migration_revalidate_security(boundary.fence, now_ms)?;
        runner.authority.authority_pubkey = Some(root.standby);
        runner
            .bots
            .migration_revalidate_security(&root, &promotion, now_ms)?;
        let (binding, runner_bytes) =
            checkpoint_runner(&runner.authority, &runner.bots, runner.layout)?;
        if binding != saved.binding
            || runner.authority.now != session.logical_ms
            || u64::from(runner.authority.match_count) != session.match_id
        {
            return Err(Error::Conflict);
        }
        let capture = capture.lock().map_err(|_| Error::Closed)?;
        if capture.overflow
            || capture
                .effects
                .iter()
                .any(|effect| !matches!(effect, Effect::ConfirmTimeout(_)))
        {
            return Err(Error::Conflict);
        }
        session.game = encode_component(&BatchImage {
            schema: SCHEMA,
            match_id: saved.match_id,
            logical_ms: saved.logical_ms,
            binding,
            runner: runner_bytes,
            effects: capture.effects.clone(),
        })?;
        session.encode(&root)
    })
}

pub fn recover_next(
    recovery: &mut decented_net::migration::Recovery,
    keys: &decented_net::Keys,
    now_ms: u64,
    mut services: impl FnMut() -> Services,
) -> Result<decented_net::migration::Receipt> {
    recovery.poll(now_ms)?;
    let root = recovery.root().clone();
    let promotion = recovery.promotion().clone();
    let previous =
        decented_net::migration::SessionImage::decode(&root, recovery.sequencer().image())?;
    let receipt = recovery.sequencer().receipt().clone();
    let marks = recovery.reconciled_watermarks();
    let elapsed = now_ms;
    let ceilings = recovery_ceilings(recovery);
    let (expected_player, sequence, _) = recovery.next_input()?.ok_or(Error::Gap)?;
    recovery.apply_next(keys, |player, _logical_ms, bytes, histories| {
        if player != expected_player {
            return Err(Error::Conflict);
        }
        let batch = frozen_candidate(
            &root,
            &previous,
            &receipt,
            &promotion,
            &marks,
            &ceilings,
            elapsed,
            FrozenCause::Input {
                player,
                sequence,
                bytes,
            },
            histories,
            services(),
        )?;
        Ok((batch.image, batch.outputs))
    })
}
pub fn recover_departures(
    recovery: &mut decented_net::migration::Recovery,
    keys: &decented_net::Keys,
    now_ms: u64,
    mut services: impl FnMut() -> Services,
) -> Result<decented_net::migration::Receipt> {
    recovery.poll(now_ms)?;
    let root = recovery.root().clone();
    let promotion = recovery.promotion().clone();
    let previous =
        decented_net::migration::SessionImage::decode(&root, recovery.sequencer().image())?;
    let receipt = recovery.sequencer().receipt().clone();
    let marks = recovery.reconciled_watermarks();
    let elapsed = now_ms;
    let ceilings = recovery_ceilings(recovery);
    recovery.commit_departures(keys, |players, _, histories| {
        let batch = frozen_candidate(
            &root,
            &previous,
            &receipt,
            &promotion,
            &marks,
            &ceilings,
            elapsed,
            FrozenCause::Departures(players),
            histories,
            services(),
        )?;
        Ok((batch.image, batch.outputs))
    })
}
/// Install retained bot delivery journals and their original reliable followups
/// before exposing new input cuts to Fray. This also commits the successor's
/// presence authority at C, even when no player is absent and no input is due.
pub fn recover_bots(
    recovery: &mut decented_net::migration::Recovery,
    keys: &decented_net::Keys,
    now_ms: u64,
    records: &[decented_net::migration::CertifiedOutput],
    mut services: impl FnMut() -> Services,
) -> Result<decented_net::migration::Receipt> {
    recovery.poll(now_ms)?;
    if records.len() > decented_net::migration::MAX_OUTBOX_RECORDS {
        return Err(Error::Bounds);
    }
    let root = recovery.root().clone();
    let promotion = recovery.promotion().clone();
    let previous =
        decented_net::migration::SessionImage::decode(&root, recovery.sequencer().image())?;
    let receipt = recovery.sequencer().receipt().clone();
    let marks = recovery.reconciled_watermarks();
    let elapsed = now_ms;
    let ceilings = recovery_ceilings(recovery);
    recovery.commit_local_clients(keys, |histories| {
        let batch = frozen_candidate(
            &root,
            &previous,
            &receipt,
            &promotion,
            &marks,
            &ceilings,
            elapsed,
            FrozenCause::LocalOutputs(records),
            histories,
            services(),
        )?;
        Ok((batch.image, batch.outputs, batch.local))
    })
}
/// A replayed record must be a genuine certified output at or before the
/// recovery's current frontier: never a closed-term record re-signed in term 1
/// at or below C, nor a record from a later or conflicting frontier.
fn check_recovery_record(
    context: &decented_net::migration::Context,
    promotion: &decented_net::migration::Promotion,
    receipt: &decented_net::migration::Receipt,
    record: &decented_net::migration::CertifiedOutput,
) -> Result<()> {
    record.verify(context)?;
    if record.receipt.term == 1 && record.receipt.index <= promotion.final_receipt.index
        || record.receipt.index > receipt.index
        || record.receipt.term > receipt.term
        || record.receipt.logical_ms > receipt.logical_ms
        || (record.receipt.index == receipt.index
            && record.receipt.digest(context)? != receipt.digest(context)?)
    {
        return Err(Error::Conflict);
    }
    Ok(())
}
#[expect(clippy::too_many_arguments, reason = "Preserve the reviewed native migration staging interface.")]
fn frozen_candidate(
    root: &decented_net::migration::Root,
    previous: &decented_net::migration::SessionImage,
    receipt: &decented_net::migration::Receipt,
    promotion: &decented_net::migration::Promotion,
    marks: &[decented_net::migration::Watermark],
    ceilings: &BTreeMap<(u64, u8), u64>,
    elapsed: u64,
    cause: FrozenCause<'_>,
    histories: &BTreeMap<u64, decented_net::migration::HandledInputs>,
    supplied: Services,
) -> Result<FrozenBatch> {
    use decented_net::migration::{Candidate, Delivery, LocalRecoveryCut, Output};
    if supplied
        .presence
        .as_ref()
        .is_some_and(|(key, _)| *key != root.standby)
    {
        return Err(Error::Unauthorized);
    }
    let saved: BatchImage = decode_component(&previous.game)?;
    let capture = std::sync::Arc::new(std::sync::Mutex::new(Capture {
        events: Default::default(),
        rtts: Default::default(),
        effects: vec![],
        bytes: 0,
        overflow: false,
    }));
    let mut runner = restore_runner(
        &saved.runner,
        &saved.binding,
        Box::new(CaptureHost(capture.clone())),
        supplied.admission,
        supplied.presence,
    )?;
    if runner.authority.now != previous.logical_ms || receipt.logical_ms != previous.logical_ms {
        return Err(Error::Conflict);
    }
    validate_bot_metadata(root, previous, &receipt.watermarks, &runner)?;
    // A member C kept seatless (its departure batch addressed an output to
    // it) has no seat to reach natively. It stays through every recovery
    // record until the departures name it; then it is removed with no native
    // `Left`. An input of its drained here is recorded and ignored, as the
    // native host ignores a frame from a peer it removed.
    let seatless = seatless_members(previous, &runner.authority);
    let mut departing = Vec::new();
    let boundary = previous.security_boundary.as_ref().ok_or(Error::Closed)?;
    if runner.authority.authority_pubkey != Some(root.standby)
        || runner.authority.migration_revalidated != Some(boundary.fence)
    {
        return Err(Error::Conflict);
    }
    runner
        .bots
        .migration_acknowledge(&root.context()?, receipt)?;
    let mut events = vec![];
    let mut local = vec![];
    match cause {
        FrozenCause::Input {
            player,
            sequence,
            bytes,
        } => {
            let member = previous
                .members
                .iter()
                .find(|m| m.player == player)
                .ok_or(Error::Unauthorized)?;
            let stale_security = sequence
                <= *boundary.tails.get(&player).ok_or(Error::Unauthorized)?
                && matches!(
                    crate::proto::decode::<crate::proto::ToHost>(bytes),
                    Ok(crate::proto::ToHost::Fresh { .. } | crate::proto::ToHost::Presence { .. })
                );
            if !stale_security && !seatless.contains(&player) {
                events.push(HostNetEvent::Reliable {
                    peer: member.logical_peer,
                    bytes: bytes.to_vec(),
                });
            }
        }
        FrozenCause::Departures(players) => {
            for player in players {
                let member = previous
                    .members
                    .iter()
                    .find(|m| m.player == *player && m.key.is_some())
                    .ok_or(Error::Unauthorized)?;
                departing.push(*player);
                if seatless.contains(player) {
                    continue;
                }
                events.push(HostNetEvent::Left {
                    peer: member.logical_peer,
                });
            }
        }
        FrozenCause::LocalOutputs(records) => {
            for record in records {
                check_recovery_record(&root.context()?, promotion, receipt, record)?;
            }
            for (player, _, _) in runner.bots.migration_cuts()? {
                let delivered = records
                    .iter()
                    .filter(|r| r.output.recipient == player)
                    .cloned()
                    .collect::<Vec<_>>();
                runner.bots.migration_recovery_step(
                    &root.context()?,
                    player,
                    previous.logical_ms,
                    elapsed,
                    &delivered,
                )?;
            }
            for (player, applied, tail) in runner.bots.migration_cuts()? {
                if applied != *ceilings.get(&(player, 0)).unwrap_or(&0) {
                    return Err(Error::Gap);
                }
                local.push(LocalRecoveryCut {
                    player,
                    applied,
                    tail,
                });
            }
        }
    }
    runner
        .authority
        .migration_recover_events(elapsed, &events)?;
    let mut session = previous.clone();
    session.members.retain(|m| {
        runner.authority.peer_slot.get(&m.logical_peer) == Some(&m.seat)
            || (seatless.contains(&m.player) && !departing.contains(&m.player))
    });
    session.inputs = histories
        .iter()
        .filter(|(p, _)| session.members.iter().any(|m| m.player == **p))
        .map(|(p, h)| (*p, h.clone()))
        .collect();
    session.membership_revision = previous
        .membership_revision
        .checked_add(u64::from(session.members != previous.members))
        .ok_or(Error::Bounds)?;
    let mut marks = marks.to_vec();
    for mark in &mut marks {
        if let Some(history) = histories.get(&mark.player) {
            mark.input = history.handled();
        }
        if !session.members.iter().any(|m| m.player == mark.player) {
            mark.retired = true;
        }
        if let Some(cut) = local.iter().find(|c| c.player == mark.player) {
            mark.output_ack = cut.applied;
        }
    }
    validate_bot_metadata(root, &session, &marks, &runner)?;
    let (binding, bytes) = checkpoint_runner(&runner.authority, &runner.bots, runner.layout)?;
    if u64::from(runner.authority.match_count) != previous.match_id {
        return Err(Error::Conflict);
    }
    let mut captured = capture.lock().map_err(|_| Error::Closed)?;
    if captured.overflow {
        return Err(Error::Bounds);
    }
    let image = BatchImage {
        schema: SCHEMA,
        match_id: previous.match_id,
        logical_ms: previous.logical_ms,
        binding,
        runner: bytes,
        effects: std::mem::take(&mut captured.effects),
    };
    let mut allocated = ceilings.clone();
    let mut outputs = vec![];
    for effect in &image.effects {
        let (peer, bytes, delivery) = match effect {
            Effect::Reliable { peer, bytes } => (*peer, bytes, Delivery::Reliable),
            Effect::Lossy { peer, bytes } => (*peer, bytes, Delivery::Lossy),
            _ => continue,
        };
        let recipient = session
            .members
            .iter()
            .find(|m| m.logical_peer == peer)
            .ok_or(Error::Unauthorized)?
            .player;
        let sequence = allocated
            .entry((recipient, u8::from(delivery == Delivery::Lossy)))
            .or_default();
        *sequence = sequence.checked_add(1).ok_or(Error::Bounds)?;
        outputs.push(Output {
            recipient,
            delivery,
            sequence: *sequence,
            bytes: bytes.clone(),
        });
    }
    session.game = encode_component(&image)?;
    session.validate_successor(root, previous, &marks, receipt.logical_ms)?;
    let candidate = Candidate {
        // Validation-only envelope; the owning actor allocates the wire ID.
        sequence: 1,
        term: 1,
        index: receipt.index.checked_add(1).ok_or(Error::Bounds)?,
        parent: receipt.digest(&root.context()?)?,
        logical_ms: receipt.logical_ms,
        image: session.encode(root)?,
        watermarks: marks,
        outputs,
    };
    // The runner has already been freshly restored and re-checkpointed above;
    // validate exact captured outputs without invoking any operation again.
    validate_effects(&image.effects, &session.members, &candidate.outputs)?;
    Ok(FrozenBatch {
        image: candidate.image,
        outputs: candidate.outputs,
        local,
    })
}

#[cfg(test)]
mod publication_tests {
    use super::*;
    use crate::transport::LoopbackConfig;
    use crate::{BotCrew, ClientSession, HostConfig};
    use decented_net::migration::*;
    fn services() -> Services {
        Services {
            admission: None,
            presence: None,
        }
    }
    fn room_with_humans(
        humans: usize,
    ) -> (
        RestoredRunner,
        Root,
        decented_net::Keys,
        decented_net::Keys,
        PrimaryActor,
        StandbyActor,
    ) {
        room_with_players(humans, 2)
    }
    fn room_with_players(
        humans: usize,
        bot_count: usize,
    ) -> (
        RestoredRunner,
        Root,
        decented_net::Keys,
        decented_net::Keys,
        PrimaryActor,
        StandbyActor,
    ) {
        let original = decented_net::Keys::generate();
        let (clock, time) = LoopClock::manual();
        let hub = LoopbackHub::new(clock, 42);
        let mut host = HostAuthority::new(
            Box::new(hub.host()),
            HostConfig {
                seed: Some(42),
                initial_balls: Some(4),
                ..HostConfig::default()
            },
        );
        let mut clients: Vec<_> = (0..humans)
            .map(|i| {
                let key = if i == 0 {
                    original.clone()
                } else {
                    decented_net::Keys::generate()
                };
                let persona = crate::transport::PeerPersona {
                    pubkey: key.public_key().to_bytes(),
                    attestation: None,
                    inbox_relays: vec![],
                };
                ClientSession::new(
                    Box::new(hub.connect_as(LoopbackConfig::PERFECT, Some(persona))),
                    &format!("Player {i}"),
                    i as u8,
                )
            })
            .collect();
        let mut bots = BotCrew::new(hub.clone(), twang_core::Difficulty::Normal, 43);
        for index in 0..bot_count {
            bots.add_bot(
                &host,
                twang_core::Difficulty::Normal,
                &format!("Bot {}", index + 1),
            )
            .unwrap();
        }
        for _ in 0..30 {
            for client in &mut clients {
                client.update(0);
            }
            host.update(0);
            bots.update(0);
            if hub.migration_quiescent().unwrap() {
                break;
            }
        }
        assert!(hub.migration_quiescent().unwrap());
        assert_eq!(host.players.len(), humans + bot_count);
        let standby = decented_net::Keys::generate();
        let binding = checkpoint(&host).unwrap().0;
        let root = Root {
            session: fresh_session().unwrap(),
            app: "twang-batch-test".into(),
            transport_version: 7,
            game_version: u32::from(crate::proto::PROTO_VERSION),
            checkpoint_version: SCHEMA,
            host: original.public_key().to_bytes(),
            standby: standby.public_key().to_bytes(),
            controller: original.public_key().to_bytes(),
            code: room_code_hash("ABCDEF").unwrap(),
            created_day: 20741,
            roster_revision: 1,
            members: host
                .players
                .values()
                .map(|p| Member {
                    player: u64::from(p.slot) + 1,
                    seat: p.slot,
                    key: if p.bot {
                        None
                    } else {
                        Some(p.persona.as_ref().unwrap().pubkey)
                    },
                })
                .collect(),
            config: binding.config,
            content: state_hash(b"built-in-content").unwrap(),
            limits: ResourceLimits::default(),
        };
        let members: Vec<_> = host
            .players
            .values()
            .map(|p| SessionMember {
                player: u64::from(p.slot) + 1,
                seat: p.slot,
                key: if p.bot {
                    None
                } else {
                    Some(p.persona.as_ref().unwrap().pubkey)
                },
                logical_peer: p.peer.unwrap(),
            })
            .collect();
        bots.migration_arm(&root.context().unwrap(), &members, false)
            .unwrap();
        host.migration_arm_clock(0).unwrap();
        let game = checkpoint_batch(&host, &bots, RunnerLayout::Loopback)
            .unwrap()
            .1;
        let routes: Vec<_> = members.iter().map(|m| (m.player, m.logical_peer)).collect();
        let image = SessionImage::initial(&root, &routes, game, 0, 0).unwrap();
        validate_initial(&root, &image, services()).unwrap();
        let seq = Sequencer::arm_session(root.clone(), image.clone(), &standby).unwrap();
        let primary = Primary::armed(
            root.context().unwrap(),
            image.encode(&root).unwrap(),
            seq.receipt().clone(),
        )
        .unwrap();
        let mut descriptor = Descriptor::offer(root.clone(), &original).unwrap();
        descriptor.consent(&standby).unwrap();
        let policy = EndpointPolicy {
            descriptor: descriptor.clone(),
            role: LinkRole::Standby,
            promotion: None,
            membership: None,
        };
        let binding = ConnectionBinding {
            session: root.session,
            descriptor: root.digest().unwrap(),
            term: 0,
            client: LinkRole::Original,
            server: LinkRole::Standby,
        };
        let client = Channel::new(
            &policy,
            binding.clone(),
            ChannelSide::Client,
            root.standby,
            [7; 32],
        )
        .unwrap();
        let server =
            Channel::new(&policy, binding, ChannelSide::Server, root.host, [7; 32]).unwrap();
        let actor =
            PrimaryActor::new(descriptor.clone(), primary, client, Activity::Advancing, 0).unwrap();
        let replica = StandbyActor::new(descriptor, seq, server, 0).unwrap();
        (
            RestoredRunner {
                authority: host,
                bots,
                layout: RunnerLayout::Loopback,
                clock: time,
            },
            root,
            original,
            standby,
            actor,
            replica,
        )
    }
    fn room() -> (
        RestoredRunner,
        Root,
        decented_net::Keys,
        decented_net::Keys,
        PrimaryActor,
        StandbyActor,
    ) {
        room_with_humans(1)
    }
    #[test]
    fn retained_security_intents_are_stale_only_through_the_fixed_original_tail() {
        use decented_net::migration::*;
        let (visible, root, original, key, actor, replica) = room();
        let (mut recovery, _) = replica.begin_recovery(&key, 200, true).unwrap();
        let tls = [8; 32];
        let player = 1;
        let old_nonce = visible.authority.players[&0].nonce;
        let mut intents = IntentJournal::default();
        let delivery = DeliveryJournal::default();
        intents
            .append_batch(&[
                crate::proto::encode(&crate::proto::ToHost::Fresh { nonce: [7; 32] }).unwrap(),
                crate::proto::encode(&crate::proto::ToHost::Presence {
                    epoch_id: visible.authority.epoch_id,
                    sig: [0; 64],
                })
                .unwrap(),
            ])
            .unwrap();
        let sender = actor.primary().sender_sequence();
        let challenge = recovery
            .challenge(1, tls, player, root.host, &key, 200)
            .unwrap();
        let proof = ResumeProof::sign(
            &root,
            &challenge,
            tls,
            delivery.applied(),
            intents.tail(),
            sender.allocate().unwrap(),
            &original,
        )
        .unwrap();
        recovery.accept(1, tls, &proof, 200).unwrap();
        for (player, applied, tail) in visible.bots.migration_cuts().unwrap() {
            recovery.retain_local(player, applied, tail, 200).unwrap();
        }
        recovery.seal(200).unwrap();
        recover_security(&mut recovery, &key, 200, services).unwrap();
        for round in 0..2 {
            recovery.begin_round().unwrap();
            for (player, _, _) in visible.bots.migration_cuts().unwrap() {
                recovery.seal_inputs(player, 0).unwrap();
            }
            if round == 1 {
                intents
                    .append_batch(&[crate::proto::encode(&crate::proto::ToHost::Fresh {
                        nonce: [8; 32],
                    })
                    .unwrap()])
                    .unwrap();
            }
            let request = recovery.issue_input_round(player, tls, &key, 200).unwrap();
            let cut = PlayerControl::seal_round(
                &root,
                recovery.promotion(),
                &request,
                tls,
                &delivery,
                &intents,
                sender.allocate().unwrap(),
                &original,
            )
            .unwrap();
            recovery.accept_player_control(&cut, tls, 200).unwrap();
            for (number, bytes) in intents
                .pending()
                .filter(|(n, _)| *n > if round == 0 { 0 } else { 2 })
            {
                let control = PlayerControl::sign(
                    &root,
                    &request.membership,
                    1,
                    sender.allocate().unwrap(),
                    player,
                    tls,
                    PlayerAction::Intent {
                        number,
                        bytes: bytes.to_vec(),
                    },
                    &original,
                )
                .unwrap();
                recovery.accept_player_control(&control, tls, 200).unwrap();
            }
            while recovery.next_input().unwrap().is_some() {
                recover_next(&mut recovery, &key, 200, services).unwrap();
            }
            let restored = recovery_runner(&recovery);
            // The retained tail is stale; the `Fresh` after it is the one
            // the successor asked for, taken at once.
            assert_eq!(
                restored.authority.players[&0].nonce,
                if round == 0 { old_nonce } else { [8; 32] }
            );
            assert_eq!(restored.authority.counters.bad_input, 0);
            assert_eq!(
                restored.authority.migration_fresh_required.contains(&0),
                round == 0
            );
            let image = SessionImage::decode(&root, recovery.sequencer().image()).unwrap();
            assert_eq!(image.security_boundary.unwrap().tails[&player], 2);
            assert_eq!(
                image.inputs[&player].handled(),
                if round == 0 { 2 } else { 3 }
            );
        }
    }
    #[test]
    fn eight_bot_commits_measure_native_image_and_exact_patch_sizes() {
        let (mut visible, root, original, standby, mut actor, mut replica) =
            room_with_players(0, 8);
        let mut previous = Vec::new();
        let mut wire_ms = 0;
        let mut image_bytes = Vec::new();
        let mut patch_bytes = Vec::new();
        let mut oversized_patches = 0;
        let mut frame_bytes = 0;
        let mut span_wire_model_bytes = 0;
        let mut span_full_clock = actor.primary().receipt().logical_ms;
        let mut span_full_candidates = 0;
        let mut span_delta_candidates = 0;
        let mut full_candidates = 0;
        let mut delta_candidates = 0;
        let mut patch_us = Vec::new();
        let profile_started = std::time::Instant::now();
        for tick in 1..=4000 {
            let now = tick * 16;
            let staged = stage_queued_batch(
                &visible.authority,
                &visible.bots,
                visible.layout,
                actor.primary(),
                &root,
                BatchTime {
                    logical_ms: now,
                    security_ms: now,
                    held_ms: 0,
                },
                &[],
                &previous,
                &BTreeMap::new(),
                services,
                |host, _| {
                    if tick == 1 {
                        host.start(now).unwrap();
                    }
                    Ok(())
                },
            )
            .unwrap();
            let bytes = staged.session.encode(&root).unwrap();
            image_bytes.push(bytes.len());
            let patch_started = std::time::Instant::now();
            match BytePatch::between(actor.primary().committed_image(), &bytes) {
                Ok(patch) => {
                    assert_eq!(
                        patch.apply(actor.primary().committed_image()).unwrap(),
                        bytes
                    );
                    patch_bytes.push(patch.encoded_len().unwrap());
                }
                Err(Error::Bounds) => oversized_patches += 1,
                other => panic!("unexpected patch result: {other:?}"),
            }
            patch_us.push(patch_started.elapsed().as_micros());
            // Compare the specified single-span layout without changing the
            // actual replication path. This is a wire-size model, not a run of
            // a single-span network codec: its patch fields total 80 fixed bytes.
            let span_patch = Patch::between(actor.primary().committed_image(), &bytes).ok();
            staged.prepare_actor(&mut actor).unwrap();
            let candidate = actor.primary().pending().unwrap();
            let full_size = candidate.encode(&root.context().unwrap()).unwrap().len();
            let span_size = span_patch
                .as_ref()
                .map(|patch| full_size - bytes.len() + 80 + patch.insert.len());
            let span_delta = now.saturating_sub(span_full_clock) < 250
                && span_size.is_some_and(|size| size < full_size);
            let span_length = if span_delta {
                span_delta_candidates += 1;
                span_size.unwrap()
            } else {
                span_full_candidates += 1;
                span_full_clock = now;
                full_size
            };
            let span_target = state_hash(&bytes).unwrap();
            let span_descriptor = root.digest().unwrap();
            for mut frame in Frame::split(
                root.session,
                0,
                tick,
                PacketKind::Candidate,
                &vec![0; span_length],
            )
            .unwrap()
            {
                frame.candidate = Some(CandidateManifest {
                    descriptor: span_descriptor,
                    schema: root.checkpoint_version,
                    index: tick,
                    base: candidate.parent,
                    target: span_target,
                });
                span_wire_model_bytes += frame.encode().unwrap().len();
            }
            while replica.receipt().index < tick {
                while let Some(wire) = actor.poll_send(wire_ms).unwrap() {
                    frame_bytes += wire.len();
                    let frame = Frame::decode(&wire).unwrap();
                    if frame.ordinal == 0 {
                        match frame.kind {
                            PacketKind::Candidate => full_candidates += 1,
                            PacketKind::Delta => delta_candidates += 1,
                            other => panic!("unexpected profile packet: {other:?}"),
                        }
                    }
                    replica
                        .receive(
                            &wire,
                            wire_ms,
                            &standby,
                            Activity::Advancing,
                            |candidate, _, _| validate_candidate(&root, candidate, services()),
                        )
                        .unwrap();
                }
                wire_ms += 1;
                assert!(wire_ms < 2_000_000);
            }
            let mut publication = None;
            while let Some(wire) = replica.poll_send(wire_ms).unwrap() {
                if let Some(PrimaryEvent::Committed { outputs, .. }) =
                    actor.receive(&wire, wire_ms, &original).unwrap()
                {
                    publication = Some(outputs);
                }
            }
            let (runner, records, _) = staged
                .adopt_actor(&mut actor, &publication.unwrap(), services())
                .unwrap();
            visible = runner;
            previous = records;
        }
        image_bytes.sort_unstable();
        patch_bytes.sort_unstable();
        patch_us.sort_unstable();
        assert_eq!(full_candidates + delta_candidates, 4000);
        assert!(delta_candidates > full_candidates);
        assert!(
            wire_ms <= 64_000,
            "wire pacing exceeds 64 seconds of game time: {wire_ms}"
        );
        assert_eq!(visible.bots.len(), 8);
        assert!(image_bytes.last().copied().unwrap() < MAX_IMAGE);
        eprintln!("MIGRATION_IMAGE_PROFILE players=8 bots=8 commits={} game_ms=64000 image_p50={} image_max={} patch_p50={} patch_max={} patches_over_64k={} wire_frame_bytes={} paced_wire_ms={} full_candidates={} delta_candidates={} patch_us_p50={} patch_us_p99={} profile_wall_ms={} span_wire_model_bytes={} span_full_candidates={} span_delta_candidates={}",image_bytes.len(),image_bytes[image_bytes.len()/2],image_bytes.last().unwrap(),patch_bytes.get(patch_bytes.len()/2).copied().unwrap_or(0),patch_bytes.last().copied().unwrap_or(0),oversized_patches,frame_bytes,wire_ms,full_candidates,delta_candidates,patch_us[patch_us.len()/2],patch_us[patch_us.len()*99/100],profile_started.elapsed().as_millis(),span_wire_model_bytes,span_full_candidates,span_delta_candidates);
    }

    fn alternate_receipt_signature(
        receipt: &decented_net::migration::Receipt,
        context: &decented_net::migration::Context,
        keys: &decented_net::Keys,
    ) -> decented_net::migration::Receipt {
        use secp256k1::{Keypair, Message, Secp256k1, SecretKey};
        use sha2::{Digest, Sha256};
        let bytes = receipt.encode(context).unwrap();
        let mut hash = Sha256::new();
        hash.update(b"fray/migration/control/v1\0");
        hash.update(&bytes[..bytes.len() - 64]);
        let message: [u8; 32] = hash.finalize().into();
        let secp = Secp256k1::new();
        let secret = SecretKey::from_slice(&keys.secret_key().to_secret_bytes()).unwrap();
        let keypair = Keypair::from_secret_key(&secp, &secret);
        let mut alternate = receipt.clone();
        alternate.signature = secp
            .sign_schnorr_with_aux_rand(&Message::from_digest(message), &keypair, &[19; 32])
            .serialize();
        alternate.verify(context).unwrap();
        assert_ne!(alternate.signature, receipt.signature);
        assert_eq!(
            alternate.digest(context).unwrap(),
            receipt.digest(context).unwrap()
        );
        alternate
    }
    #[test]
    fn frozen_bot_outputs_accept_same_canonical_receipt_signature_and_reject_future_term() {
        use decented_net::migration::*;
        let (visible, root, original, key, actor, _) = room();
        let staged = stage_batch(
            &visible.authority,
            &visible.bots,
            visible.layout,
            actor.primary(),
            &root,
            BatchTime {
                logical_ms: 16,
                security_ms: 16,
                held_ms: 0,
            },
            &[],
            &[],
            &[],
            &BTreeMap::new(),
            services,
            |host, _| {
                host.start(16).unwrap();
                Ok(())
            },
        )
        .unwrap();
        let initial = SessionImage::decode(&root, actor.primary().committed_image()).unwrap();
        let mut seq = Sequencer::arm_session(root.clone(), initial, &key).unwrap();
        let candidate = seq
            .next(
                staged.session.encode(&root).unwrap(),
                16,
                staged.marks.clone(),
                staged.outputs(actor.primary()).unwrap(),
            )
            .unwrap();
        let token = seq.stage(candidate).unwrap();
        seq.install(token, &key).unwrap();
        let mut records = seq
            .publication()
            .iter()
            .filter(|r| r.output.recipient != 1 && r.output.delivery == Delivery::Reliable)
            .cloned()
            .collect::<Vec<_>>();
        assert!(!records.is_empty());
        for record in &mut records {
            record.receipt =
                alternate_receipt_signature(&record.receipt, &root.context().unwrap(), &key);
        }
        let mut descriptor = Descriptor::offer(root.clone(), &original).unwrap();
        descriptor.consent(&key).unwrap();
        let mut recovery = Recovery::begin_session(descriptor, seq, &key, 0).unwrap();
        let restored = recovery_runner(&recovery);
        for (player, applied, tail) in restored.bots.migration_cuts().unwrap() {
            recovery.retain_local(player, applied, tail, 0).unwrap();
        }
        // Sample every frame: a clock jump would count as a local stall.
        for now in (50..250).step_by(50) {
            recovery.poll(now).unwrap();
        }
        recovery.seal(250).unwrap();
        recover_security(&mut recovery, &key, 250, services).unwrap();
        let previous = SessionImage::decode(&root, recovery.sequencer().image()).unwrap();
        let receipt = recovery.sequencer().receipt();
        let marks = recovery.reconciled_watermarks();
        let ceilings = recovery_ceilings(&recovery);
        frozen_candidate(
            &root,
            &previous,
            receipt,
            recovery.promotion(),
            &marks,
            &ceilings,
            250,
            FrozenCause::LocalOutputs(&records),
            recovery.histories(),
            services(),
        )
        .unwrap();
        records[0].receipt.term = 1;
        records[0].receipt =
            alternate_receipt_signature(&records[0].receipt, &root.context().unwrap(), &key);
        assert!(matches!(
            frozen_candidate(
                &root,
                &previous,
                receipt,
                recovery.promotion(),
                &marks,
                &ceilings,
                250,
                FrozenCause::LocalOutputs(&records),
                recovery.histories(),
                services()
            ),
            Err(Error::Conflict)
        ));
    }
    fn recovery_runner(recovery: &decented_net::migration::Recovery) -> RestoredRunner {
        let session = SessionImage::decode(recovery.root(), recovery.sequencer().image()).unwrap();
        let batch: BatchImage = decode_component(&session.game).unwrap();
        restore_runner(&batch.runner, &batch.binding, null_host(), None, None).unwrap()
    }
    #[test]
    fn retained_bot_fields_and_whole_tail_journals_cross_the_complete_recovery_barrier() {
        use decented_net::migration::*;
        let (mut visible, root, original, key, mut actor, mut replica) = room();
        let mut previous = vec![];
        let mut wire_ms = 0;
        let mut frozen_c = 0;
        let mut retained_arrival = false;
        for tick in 1..=240 {
            let staged = stage_batch(
                &visible.authority,
                &visible.bots,
                visible.layout,
                actor.primary(),
                &root,
                BatchTime {
                    logical_ms: tick * 16,
                    security_ms: tick * 16,
                    held_ms: 0,
                },
                &[],
                &[],
                &previous,
                &BTreeMap::new(),
                services,
                |host, _| {
                    if tick == 1 {
                        host.start(16).unwrap();
                    }
                    Ok(())
                },
            )
            .unwrap();
            staged.prepare_actor(&mut actor).unwrap();
            let mut committed = None;
            while committed.is_none() {
                while let Some(wire) = actor.poll_send(wire_ms).unwrap() {
                    replica
                        .receive(
                            &wire,
                            wire_ms,
                            &key,
                            Activity::Advancing,
                            |candidate, _, _| validate_candidate(&root, candidate, services()),
                        )
                        .unwrap();
                }
                while let Some(wire) = replica.poll_send(wire_ms).unwrap() {
                    if let Some(PrimaryEvent::Committed { outputs, .. }) =
                        actor.receive(&wire, wire_ms, &original).unwrap()
                    {
                        committed = Some(outputs);
                    }
                }
                wire_ms += 1;
                assert!(wire_ms < 2000);
            }
            previous = committed.unwrap();
            visible = staged
                .adopt_actor(&mut actor, &previous, services())
                .unwrap()
                .0;
            frozen_c = tick * 16;
            retained_arrival =
                visible
                    .bots
                    .migration_cuts()
                    .unwrap()
                    .iter()
                    .any(|(player, _, _)| {
                        visible
                            .bots
                            .migration_pending(*player)
                            .unwrap()
                            .iter()
                            .any(|(_, bytes)| {
                                matches!(
                                    crate::proto::decode::<crate::proto::ToHost>(bytes),
                                    Ok(crate::proto::ToHost::BallArrived { .. })
                                )
                            })
                    });
            if retained_arrival {
                break;
            }
        }
        assert!(
            retained_arrival,
            "kill boundary must retain a real original BallArrived intent"
        );
        let checkpoint_before =
            checkpoint_runner(&visible.authority, &visible.bots, visible.layout)
                .unwrap()
                .1;
        let physics_before = visible.bots.migration_physics_checkpoints().unwrap();
        let controller_before = physics_before
            .iter()
            .map(|(p, _, controller)| (*p, controller.clone()))
            .collect::<Vec<_>>();
        let promotion_ms = wire_ms + 200;
        let security_stall = 201; // last install occurred at wire_ms - 1
        let (mut recovery, mut warm) = replica.begin_recovery(&key, promotion_ms, true).unwrap();
        assert_eq!(recovery.security_elapsed_ms(), security_stall);
        while let Some(wire) = warm.poll_send(promotion_ms).unwrap() {
            actor.receive(&wire, promotion_ms, &original).unwrap();
        }
        assert!(actor.primary().is_closed());
        for (player, applied, tail) in visible.bots.migration_cuts().unwrap() {
            recovery
                .retain_local(player, applied, tail, promotion_ms)
                .unwrap();
        }
        // Sample every frame: a clock jump would count as a local stall.
        for now in (promotion_ms + 50..promotion_ms + 250).step_by(50) {
            recovery.poll(now).unwrap();
        }
        recovery.seal(promotion_ms + 250).unwrap();
        recover_security(&mut recovery, &key, promotion_ms + 250, services).unwrap();
        let mut recovery_ms = promotion_ms + 250;
        let mut rounds = 0;
        let mut drains = 0;
        while recovery.phase() != RecoveryPhase::Ready {
            rounds += 1;
            assert!(rounds < 100);
            recovery_ms += 1;
            match recovery.phase() {
                RecoveryPhase::Replay => {
                    let mut records = recovery.replay().unwrap();
                    for record in &mut records {
                        if record.receipt.index == recovery.sequencer().receipt().index {
                            record.receipt = alternate_receipt_signature(
                                &record.receipt,
                                &root.context().unwrap(),
                                &key,
                            );
                        }
                    }
                    recover_bots(&mut recovery, &key, recovery_ms, &records, services).unwrap();
                    recovery.begin_round().unwrap();
                }
                RecoveryPhase::AwaitCuts => {
                    let restored = recovery_runner(&recovery);
                    for (player, _, tail) in restored.bots.migration_cuts().unwrap() {
                        recovery.seal_inputs(player, tail).unwrap();
                        for (sequence, bytes) in restored.bots.migration_pending(player).unwrap() {
                            recovery.supply(player, sequence, bytes).unwrap();
                        }
                    }
                }
                RecoveryPhase::Draining => {
                    if recovery.next_input().unwrap().is_some() {
                        let (player, sequence, original_bytes) = recovery
                            .next_input()
                            .unwrap()
                            .map(|(p, n, b)| (p, n, b.to_vec()))
                            .unwrap();
                        recover_next(&mut recovery, &key, recovery_ms, services).unwrap();
                        drains += 1;
                        let committed = recovery.sequencer().receipt().clone();
                        recovery.supply(player, sequence, original_bytes).unwrap();
                        assert_eq!(recovery.sequencer().receipt(), &committed);
                        let records = recovery.replay().unwrap();
                        recover_bots(&mut recovery, &key, recovery_ms, &records, services).unwrap();
                    } else {
                        recovery.begin_round().unwrap();
                    }
                }
                RecoveryPhase::Departures => {
                    recover_departures(&mut recovery, &key, recovery_ms, services).unwrap();
                }
                phase => panic!("unexpected recovery phase {phase:?}"),
            }
            let restored = recovery_runner(&recovery);
            assert_eq!(restored.authority.now, frozen_c);
            assert_eq!(restored.authority.match_count, 1);
            assert_eq!(
                restored
                    .bots
                    .migration_physics_checkpoints()
                    .unwrap()
                    .iter()
                    .map(|(p, _, controller)| (*p, controller.clone()))
                    .collect::<Vec<_>>(),
                controller_before
            );
        }
        assert!(drains > 0);
        assert!(rounds > 1);
        let restored = recovery_runner(&recovery);
        assert!(restored
            .bots
            .migration_security_clocks()
            .iter()
            .all(|security| *security >= promotion_ms + 250));
        assert_eq!(restored.authority.players.len(), 2);
        let physics_final = restored.bots.migration_physics_checkpoints().unwrap();
        // Only the committed departure may change lane labels; every other
        // FieldSim byte and complete controller/RNG remains unchanged at C.
        assert_eq!(physics_final, physics_before);
        assert_eq!(
            checkpoint_runner(&visible.authority, &visible.bots, visible.layout)
                .unwrap()
                .1,
            checkpoint_before
        );
        let mut barrier = RecoveryBarrier::new(recovery, &key, recovery_ms).unwrap();
        for (player, _, _) in restored.bots.migration_cuts().unwrap() {
            let (delivery, intents) = restored.bots.migration_journals(player).unwrap();
            barrier
                .retain_local(player, &delivery, &intents, 0, recovery_ms)
                .unwrap();
        }
        let (mut successor, _, _) = barrier.finish(&key, promotion_ms + 4900).unwrap();
        let staged = stage_batch(
            &restored.authority,
            &restored.bots,
            restored.layout,
            successor.primary(),
            &root,
            BatchTime {
                logical_ms: frozen_c + 16,
                security_ms: promotion_ms + 4916,
                held_ms: 0,
            },
            &[],
            &[],
            &[],
            &BTreeMap::new(),
            services,
            |_, _| Ok(()),
        )
        .unwrap();
        staged.prepare_actor(&mut successor).unwrap();
        let PrimaryEvent::Committed { outputs, .. } = successor
            .commit(&key, |candidate, _, _| {
                validate_candidate(&root, candidate, services())
            })
            .unwrap()
        else {
            panic!("single successor");
        };
        let resumed = staged
            .adopt_actor(&mut successor, &outputs, services())
            .unwrap()
            .0;
        assert_eq!(resumed.authority.match_count, 1);
        assert_eq!(resumed.authority.now, frozen_c + 16);
        assert_eq!(resumed.authority.security_now(), promotion_ms + 4916);
        assert!(resumed
            .bots
            .migration_security_clocks()
            .iter()
            .all(|security| *security == promotion_ms + 4916));
        assert_ne!(
            resumed.bots.migration_physics_checkpoints().unwrap(),
            physics_final
        );
    }

    /// Commit a prepared batch through the replica, which validates it
    /// against its installed image as the standby does.
    fn commit_prepared(
        root: &Root,
        original: &decented_net::Keys,
        key: &decented_net::Keys,
        actor: &mut PrimaryActor,
        replica: &mut StandbyActor,
        wire_ms: &mut u64,
    ) -> Vec<CertifiedOutput> {
        loop {
            while let Some(wire) = actor.poll_send(*wire_ms).unwrap() {
                replica
                    .receive(
                        &wire,
                        *wire_ms,
                        key,
                        Activity::Advancing,
                        |candidate, _, previous| {
                            validate_candidate_after(root, candidate, previous, services)
                        },
                    )
                    .unwrap();
            }
            while let Some(wire) = replica.poll_send(*wire_ms).unwrap() {
                if let Some(PrimaryEvent::Committed { outputs, .. }) =
                    actor.receive(&wire, *wire_ms, original).unwrap()
                {
                    return outputs;
                }
            }
            *wire_ms += 1;
            assert!(*wire_ms < 5000);
        }
    }
    /// A term-0 departure batch that also carries the host's Start (run
    /// before the batch's events) addresses the leaver: it stays a seatless
    /// member for that batch, its Start kept in the outbox. Then either the
    /// next batch retires it, or the standby takes over first and recovery
    /// keeps it through the drains and removes it with the departures, with
    /// no native `Left`. The standby's validator refuses a seatless member
    /// that outlives its departure batch.
    fn kept_departure(takeover: bool) {
        const PRE_BATCHES: usize = 4;
        use decented_net::migration::*;
        let (mut visible, root, original, key, mut actor, mut replica) = room_with_humans(2);
        // A few lobby batches first, so the departure batch runs at a non-zero
        // time with non-empty bot outputs.
        let mut wire_ms = 0;
        let mut previous = vec![];
        let mut now = 0;
        let mut seated_candidate = None;
        for _ in 0..PRE_BATCHES {
            now += 16;
            let staged = stage_batch(
                &visible.authority,
                &visible.bots,
                visible.layout,
                actor.primary(),
                &root,
                BatchTime {
                    logical_ms: now,
                    security_ms: now,
                    held_ms: 0,
                },
                &[],
                &[],
                &previous,
                &BTreeMap::new(),
                services,
                |_, _| Ok(()),
            )
            .unwrap();
            staged.prepare_actor(&mut actor).unwrap();
            seated_candidate = Some(actor.primary().pending().unwrap().clone());
            previous = commit_prepared(
                &root,
                &original,
                &key,
                &mut actor,
                &mut replica,
                &mut wire_ms,
            );
            visible = staged
                .adopt_actor(&mut actor, &previous, services())
                .unwrap()
                .0;
        }
        let leaver = root
            .members
            .iter()
            .find(|m| m.key.is_some() && m.key != Some(root.host))
            .unwrap()
            .player;
        let image_before = SessionImage::decode(&root, actor.primary().committed_image()).unwrap();
        let peer = image_before
            .members
            .iter()
            .find(|m| m.player == leaver)
            .unwrap()
            .logical_peer;
        now += 16;
        let staged = stage_batch_limited(
            &visible.authority,
            &visible.bots,
            visible.layout,
            actor.primary(),
            &root,
            BatchTime {
                logical_ms: now,
                security_ms: now,
                held_ms: 0,
            },
            &[],
            &[],
            &previous,
            &BTreeMap::new(),
            || Ok(services()),
            |host, _| host.start(now).map_err(|_| Error::Closed),
            MAX_JOURNAL_RECORDS,
            None,
            &[leaver],
        )
        .unwrap();
        assert!(staged
            .effects()
            .iter()
            .any(|e| matches!(e, Effect::Reliable { peer: to, .. } if *to == peer)));
        staged.prepare_actor(&mut actor).unwrap();
        let candidate = actor.primary().pending().unwrap().clone();
        let outputs = commit_prepared(
            &root,
            &original,
            &key,
            &mut actor,
            &mut replica,
            &mut wire_ms,
        );
        let visible = staged
            .adopt_actor(&mut actor, &outputs, services())
            .unwrap()
            .0;
        let image_n = SessionImage::decode(&root, actor.primary().committed_image()).unwrap();
        assert!(image_n.members.iter().any(|m| m.player == leaver));
        assert_eq!(
            image_n.membership_revision,
            image_before.membership_revision
        );
        assert_eq!(seatless_members(&image_n, &visible.authority), [leaver]);
        let mark = |receipt: &Receipt| {
            receipt
                .watermarks
                .iter()
                .find(|m| m.player == leaver)
                .unwrap()
                .clone()
        };
        assert!(!mark(actor.primary().receipt()).retired);
        assert!(actor
            .primary()
            .outbox()
            .any(|r| r.output.recipient == leaver));
        // The bound: seated before, addressed now, accepted; seatless before
        // and still seatless, refused.
        validate_candidate_after(&root, &candidate, &image_before, services).unwrap();
        assert_eq!(
            validate_candidate_after(&root, &candidate, &image_n, services),
            Err(Error::Invalid("seatless member past its departure batch"))
        );
        // Nor may it come back seated: a candidate holding the same members
        // with the leaver's native seat back (the batch before its departure,
        // offered again) is refused over `image_n`, though it is valid over
        // an image where the leaver was seated.
        let reseated = seated_candidate.unwrap();
        let session = SessionImage::decode(&root, &reseated.image).unwrap();
        assert_eq!(session.members, image_n.members);
        validate_candidate_after(&root, &reseated, &image_before, services).unwrap();
        assert_eq!(
            validate_candidate_after(&root, &reseated, &image_n, services),
            Err(Error::Invalid("seatless member past its departure batch"))
        );
        // The same refusal from the validator's cache: accepting the
        // departure batch stores its seatless set, and the next validation
        // over `image_n` reads it without restoring the previous runner (one
        // services call, for the candidate's own restore, instead of two).
        let mut cache = SeatlessCache::default();
        let mut calls = 0;
        validate_candidate_cached(&root, &candidate, &image_before, &mut cache, || {
            calls += 1;
            services()
        })
        .unwrap();
        assert_eq!(calls, 2, "an empty cache restores the previous runner");
        calls = 0;
        assert_eq!(
            validate_candidate_cached(&root, &reseated, &image_n, &mut cache, || {
                calls += 1;
                services()
            }),
            Err(Error::Invalid("seatless member past its departure batch"))
        );
        assert_eq!(calls, 1, "the cached seatless set was not used");
        if !takeover {
            let staged = stage_batch(
                &visible.authority,
                &visible.bots,
                visible.layout,
                actor.primary(),
                &root,
                BatchTime {
                    logical_ms: now + 16,
                    security_ms: now + 16,
                    held_ms: 0,
                },
                &[],
                &[],
                &outputs,
                &BTreeMap::new(),
                services,
                |_, _| Ok(()),
            )
            .unwrap();
            staged.prepare_actor(&mut actor).unwrap();
            let next = commit_prepared(
                &root,
                &original,
                &key,
                &mut actor,
                &mut replica,
                &mut wire_ms,
            );
            staged.adopt_actor(&mut actor, &next, services()).unwrap();
            let image = SessionImage::decode(&root, actor.primary().committed_image()).unwrap();
            assert!(!image.members.iter().any(|m| m.player == leaver));
            assert_eq!(
                image.membership_revision,
                image_before.membership_revision + 1
            );
            assert!(mark(actor.primary().receipt()).retired);
            assert!(!actor
                .primary()
                .outbox()
                .any(|r| r.output.recipient == leaver));
            return;
        }
        let promotion_ms = wire_ms + 200;
        let (mut recovery, mut warm) = replica.begin_recovery(&key, promotion_ms, true).unwrap();
        while let Some(wire) = warm.poll_send(promotion_ms).unwrap() {
            actor.receive(&wire, promotion_ms, &original).unwrap();
        }
        assert!(actor.primary().is_closed());
        for (player, applied, tail) in visible.bots.migration_cuts().unwrap() {
            recovery
                .retain_local(player, applied, tail, promotion_ms)
                .unwrap();
        }
        // Sample every frame: a clock jump would count as a local stall.
        for now in (promotion_ms + 50..promotion_ms + 250).step_by(50) {
            recovery.poll(now).unwrap();
        }
        recovery.seal(promotion_ms + 250).unwrap();
        recover_security(&mut recovery, &key, promotion_ms + 250, services).unwrap();
        let mut recovery_ms = promotion_ms + 250;
        let (mut rounds, mut drains, mut seatless_rounds) = (0, 0, 0);
        while recovery.phase() != RecoveryPhase::Ready {
            rounds += 1;
            assert!(rounds < 100);
            recovery_ms += 1;
            match recovery.phase() {
                RecoveryPhase::Replay => {
                    let records = recovery.replay().unwrap();
                    recover_bots(&mut recovery, &key, recovery_ms, &records, services).unwrap();
                    recovery.begin_round().unwrap();
                }
                RecoveryPhase::AwaitCuts => {
                    let restored = recovery_runner(&recovery);
                    for (player, _, tail) in restored.bots.migration_cuts().unwrap() {
                        recovery.seal_inputs(player, tail).unwrap();
                        for (sequence, bytes) in restored.bots.migration_pending(player).unwrap() {
                            recovery.supply(player, sequence, bytes).unwrap();
                        }
                    }
                }
                RecoveryPhase::Draining => {
                    if let Some((player, sequence, bytes)) = recovery
                        .next_input()
                        .unwrap()
                        .map(|(p, n, b)| (p, n, b.to_vec()))
                    {
                        recover_next(&mut recovery, &key, recovery_ms, services).unwrap();
                        drains += 1;
                        recovery.supply(player, sequence, bytes).unwrap();
                        let records = recovery.replay().unwrap();
                        recover_bots(&mut recovery, &key, recovery_ms, &records, services).unwrap();
                    } else {
                        recovery.begin_round().unwrap();
                    }
                }
                RecoveryPhase::Departures => {
                    recover_departures(&mut recovery, &key, recovery_ms, services).unwrap();
                }
                phase => panic!("unexpected recovery phase {phase:?}"),
            }
            let image = SessionImage::decode(&root, recovery.sequencer().image()).unwrap();
            if recovery.phase() != RecoveryPhase::Ready
                && image.members.iter().any(|m| m.player == leaver)
            {
                seatless_rounds += 1;
                assert_eq!(
                    seatless_members(&image, &recovery_runner(&recovery).authority),
                    [leaver]
                );
            }
        }
        let image = SessionImage::decode(&root, recovery.sequencer().image()).unwrap();
        assert!(!image.members.iter().any(|m| m.player == leaver));
        assert!(mark(recovery.sequencer().receipt()).retired);
        let restored = recovery_runner(&recovery);
        // Only the bots remain: the original's seat and the leaver departed.
        assert_eq!(restored.authority.players.len(), 2);
        let mut barrier = RecoveryBarrier::new(recovery, &key, recovery_ms).unwrap();
        for (player, _, _) in restored.bots.migration_cuts().unwrap() {
            let (delivery, intents) = restored.bots.migration_journals(player).unwrap();
            barrier
                .retain_local(player, &delivery, &intents, 0, recovery_ms)
                .unwrap();
        }
        let (mut successor, _, _) = barrier.finish(&key, promotion_ms + 4900).unwrap();
        let staged = stage_batch(
            &restored.authority,
            &restored.bots,
            restored.layout,
            successor.primary(),
            &root,
            BatchTime {
                logical_ms: now + 16,
                security_ms: promotion_ms + 4916,
                held_ms: 0,
            },
            &[],
            &[],
            &[],
            &BTreeMap::new(),
            services,
            |_, _| Ok(()),
        )
        .unwrap();
        staged.prepare_actor(&mut successor).unwrap();
        let PrimaryEvent::Committed { .. } = successor
            .commit(&key, |candidate, _, previous| {
                validate_candidate_after(&root, candidate, previous, services)
            })
            .unwrap()
        else {
            panic!("single successor");
        };
        println!(
            "TWANG KEPT DEPARTURE TAKEOVER drains={drains} rounds={rounds} seatless_rounds={seatless_rounds} retired_by_departures=true successor_committed=true"
        );
    }
    #[test]
    fn a_kept_departure_retires_in_the_next_batch() {
        kept_departure(false);
    }
    #[test]
    fn a_takeover_between_a_kept_departure_and_its_retirement_recovers() {
        kept_departure(true);
    }
    #[test]
    fn frozen_authority_drains_causes_without_countdowns_or_security_clock_freezes() {
        let (mut runner, _, _, _, _, _) = room();
        let host = &mut runner.authority;
        host.rematch_at = Some(0);
        host.rematch_dirty = false;
        host.rematch_reset = false;
        let peer = host.players[&0].peer.unwrap();
        host.migration_recover_events(
            4000,
            &[HostNetEvent::Reliable {
                peer,
                bytes: crate::proto::encode(&crate::proto::ToHost::Fresh { nonce: [7; 32] })
                    .unwrap(),
            }],
        )
        .unwrap();
        assert_eq!(host.now, 0);
        assert_eq!(host.players[&0].last_fresh, 4000);
        assert_eq!(host.players[&0].nonce, [7; 32]);
        assert_eq!(host.phase, super::super::HostPhase::Lobby);
        assert_eq!(host.rematch_at, Some(0));
        assert_eq!(host.match_count, 0);
        assert_eq!(host.migration_security_ms, Some(4000));
        assert!(host.migration_recover_events(3999, &[]).is_err());
        // The protocol deadline is enforced by Recovery, not by this additive
        // authentication age (which also includes the pre-promotion stall).
        let snapshot = checkpoint(host).unwrap();
        let mut aged = restore(&snapshot.1, &snapshot.0, null_host(), None, None).unwrap();
        aged.migration_recover_events(5101, &[]).unwrap();
        assert_eq!(aged.security_now(), 5101);
        aged.now = 1;
        assert!(aged.migration_recover_events(u64::MAX, &[]).is_err());
        assert_eq!(aged.migration_security_ms, Some(5101));
        assert_eq!(host.migration_security_ms, Some(4000));
        host.rematch_at = None;
        host.start(0).unwrap();
        host.m.as_mut().unwrap().start_at = 0;
        host.m.as_mut().unwrap().state_dirty = false;
        let match_before = encode_component(host.m.as_ref().unwrap()).unwrap();
        let rng_before = encode_component(&host.rng).unwrap();
        host.migration_recover_events(
            4500,
            &[HostNetEvent::Reliable {
                peer,
                bytes: crate::proto::encode(&crate::proto::ToHost::Ping {
                    id: 9,
                    client_t: 4000,
                })
                .unwrap(),
            }],
        )
        .unwrap();
        assert_eq!(host.now, 0);
        assert_eq!(host.phase, super::super::HostPhase::Countdown);
        assert_eq!(
            encode_component(host.m.as_ref().unwrap()).unwrap(),
            match_before
        );
        assert_eq!(encode_component(&host.rng).unwrap(), rng_before);
        assert_eq!(host.started_at, Some(4000));
        let saved = checkpoint(host).unwrap();
        let restored = restore(&saved.1, &saved.0, null_host(), None, None).unwrap();
        assert_eq!(restored.security_now(), 4500);
    }

    #[test]
    fn queued_human_backlogs_commit_a_bounded_prefix_alongside_bot_originals_and_views() {
        for padded in [false, true] {
            let (mut visible, root, original, standby, mut actor, mut replica) = room();
            let mut previous = Vec::new();
            let mut wire_ms = 0;
            let mut publish = |staged: StagedBatch,
                               actor: &mut PrimaryActor,
                               replica: &mut StandbyActor| {
                staged.prepare_actor(actor).unwrap();
                let next = actor.primary().receipt().index + 1;
                while replica.receipt().index < next {
                    while let Some(wire) = actor.poll_send(wire_ms).unwrap() {
                        replica
                            .receive(
                                &wire,
                                wire_ms,
                                &standby,
                                Activity::Advancing,
                                |candidate, _, _| validate_candidate(&root, candidate, services()),
                            )
                            .unwrap();
                    }
                    wire_ms += 1;
                    assert!(wire_ms < 20_000);
                }
                let mut records = None;
                while let Some(wire) = replica.poll_send(wire_ms).unwrap() {
                    if let Some(PrimaryEvent::Committed { outputs, .. }) =
                        actor.receive(&wire, wire_ms, &original).unwrap()
                    {
                        records = Some(outputs);
                    }
                }
                let records = records.unwrap();
                let (runner, _, _) = staged.adopt_actor(actor, &records, services()).unwrap();
                (runner, records)
            };
            for tick in 1..=200 {
                let now = tick * 16;
                let staged = stage_queued_batch(
                    &visible.authority,
                    &visible.bots,
                    visible.layout,
                    actor.primary(),
                    &root,
                    BatchTime {
                        logical_ms: now,
                        security_ms: now,
                        held_ms: 0,
                    },
                    &[],
                    &previous,
                    &BTreeMap::new(),
                    services,
                    |host, _| {
                        if tick == 1 {
                            host.start(now).unwrap();
                        }
                        Ok(())
                    },
                )
                .unwrap();
                (visible, previous) = publish(staged, &mut actor, &mut replica);
                if visible
                    .bots
                    .migration_cuts()
                    .unwrap()
                    .iter()
                    .any(|(player, _, _)| {
                        !visible.bots.migration_pending(*player).unwrap().is_empty()
                    })
                {
                    break;
                }
            }
            assert!(visible
                .bots
                .migration_cuts()
                .unwrap()
                .iter()
                .any(|(player, _, _)| !visible
                    .bots
                    .migration_pending(*player)
                    .unwrap()
                    .is_empty()));
            let cert = replica.membership_certificate(&standby).unwrap();
            let mut descriptor = Descriptor::offer(root.clone(), &original).unwrap();
            descriptor.consent(&standby).unwrap();
            let policy = EndpointPolicy {
                descriptor,
                role: LinkRole::Original,
                promotion: None,
                membership: Some(cert.clone()),
            };
            let channel = Channel::new(
                &policy,
                ConnectionBinding {
                    session: root.session,
                    descriptor: root.digest().unwrap(),
                    term: 0,
                    client: LinkRole::Player,
                    server: LinkRole::Original,
                },
                ChannelSide::Server,
                root.host,
                [9; 32],
            )
            .unwrap();
            let mut queue = actor.attach_player(&channel, cert.clone()).unwrap();
            for number in 1..=256 {
                let mut bytes = crate::proto::encode(&crate::proto::ToHost::Ping {
                    id: number as u32,
                    client_t: 0,
                })
                .unwrap();
                if padded {
                    bytes.resize(1024, 0);
                }
                let record = PlayerControl::sign(
                    &root,
                    &cert,
                    0,
                    number,
                    1,
                    [9; 32],
                    PlayerAction::Intent { number, bytes },
                    &original,
                )
                .unwrap();
                queue
                    .receive(&record.encode(&root).unwrap(), actor.primary())
                    .unwrap();
            }
            let view = PlayerControl::sign(
                &root,
                &cert,
                0,
                257,
                1,
                [9; 32],
                PlayerAction::Lossy {
                    number: 1,
                    bytes: vec![0; 1024],
                },
                &original,
            )
            .unwrap();
            queue
                .receive(&view.encode(&root).unwrap(), actor.primary())
                .unwrap();
            let ceiling = actor.primary().output_ceiling(1, Delivery::Reliable);
            let ack = PlayerControl::sign(
                &root,
                &cert,
                0,
                258,
                1,
                [9; 32],
                PlayerAction::Applied {
                    output: ceiling,
                    tail: 256,
                    cut: None,
                },
                &original,
            )
            .unwrap();
            queue
                .receive(&ack.encode(&root).unwrap(), actor.primary())
                .unwrap();
            let old_receipt = actor.primary().receipt().clone();
            let old_proofs = actor.primary().outbox().cloned().collect::<Vec<_>>();
            let staged = stage_queued_batch(
                &visible.authority,
                &visible.bots,
                visible.layout,
                actor.primary(),
                &root,
                BatchTime {
                    logical_ms: visible.authority.now + 16,
                    security_ms: visible.authority.now + 16,
                    held_ms: 0,
                },
                &[&queue],
                &previous,
                &BTreeMap::new(),
                services,
                |_, _| Ok(()),
            )
            .unwrap();
            let handled = staged.session.inputs[&1].handled();
            assert!(
                handled > 0 && handled < 256,
                "native effects force a smaller prefix"
            );
            assert!(staged.marks.iter().any(|m| root
                .members
                .iter()
                .any(|p| p.player == m.player && p.key.is_none())
                && m.input
                    > old_receipt
                        .watermarks
                        .iter()
                        .find(|p| p.player == m.player)
                        .unwrap()
                        .input));
            assert_eq!(queue.pending().count(), 256);
            assert_eq!(
                actor.primary().outbox().cloned().collect::<Vec<_>>(),
                old_proofs
            );
            (visible, previous) = publish(staged, &mut actor, &mut replica);
            queue.refresh(actor.primary()).unwrap();
            assert_eq!(queue.pending().count(), 256 - handled as usize);
            assert!(actor
                .primary()
                .outbox()
                .filter(|r| r.output.recipient == 1)
                .all(|r| r.receipt.index > old_receipt.index));
            assert!(!previous.is_empty());
            assert_eq!(visible.authority.now, actor.primary().receipt().logical_ms);
        }
    }

    #[test]
    fn authority_bot_fields_and_reliable_followups_publish_through_the_same_actor_gate() {
        let (mut visible, root, original, standby, mut actor, mut replica) = room();
        let mut previous = Vec::new();
        let mut wire_ms = 0;
        let mut arrivals = std::collections::BTreeSet::new();
        let mut pongs = 0;
        let ping =
            crate::proto::encode(&crate::proto::ToHost::Ping { id: 7, client_t: 0 }).unwrap();
        for tick in 1..=240u64 {
            let now = tick * 16;
            wire_ms += 16;
            let before = checkpoint_runner(&visible.authority, &visible.bots, visible.layout)
                .unwrap()
                .1;
            let input = if matches!(tick, 2 | 3) {
                vec![ReliableIntent {
                    player: 1,
                    sequence: 1,
                    bytes: ping.clone(),
                }]
            } else {
                vec![]
            };
            let op = |host: &mut HostAuthority, _: &mut BotCrew| {
                if tick == 1 {
                    host.start(now).unwrap();
                }
                Ok(())
            };
            let staged = stage_batch(
                &visible.authority,
                &visible.bots,
                visible.layout,
                actor.primary(),
                &root,
                BatchTime {
                    logical_ms: now,
                    security_ms: now,
                    held_ms: 0,
                },
                &input,
                &[],
                &previous,
                &BTreeMap::new(),
                services,
                op,
            )
            .unwrap();
            pongs+=staged.effects().iter().filter(|e|matches!(e,Effect::Reliable{bytes,..} if matches!(crate::proto::decode::<crate::proto::ToClient>(bytes),Ok(crate::proto::ToClient::Pong{id:7,..})))).count();
            staged.prepare_actor(&mut actor).unwrap();
            assert_eq!(
                checkpoint_runner(&visible.authority, &visible.bots, visible.layout)
                    .unwrap()
                    .1,
                before
            );
            while replica.receipt().index < tick {
                while let Some(wire) = actor.poll_send(wire_ms).unwrap() {
                    replica
                        .receive(
                            &wire,
                            wire_ms,
                            &standby,
                            Activity::Advancing,
                            |candidate, _, _| validate_candidate(&root, candidate, services()),
                        )
                        .unwrap();
                }
                wire_ms += 1;
                assert!(wire_ms < 20_000);
            }
            assert_eq!(
                checkpoint_runner(&visible.authority, &visible.bots, visible.layout)
                    .unwrap()
                    .1,
                before
            );
            let mut committed = None;
            while let Some(wire) = replica.poll_send(wire_ms).unwrap() {
                if let Some(PrimaryEvent::Committed { outputs, .. }) =
                    actor.receive(&wire, wire_ms, &original).unwrap()
                {
                    committed = Some(outputs);
                }
            }
            let certified = committed.unwrap();
            let (next, published, controls) = staged
                .adopt_actor(&mut actor, &certified, services())
                .unwrap();
            assert_eq!(published, certified);
            assert!(controls
                .iter()
                .all(|e| !matches!(e, Effect::Reliable { .. } | Effect::Lossy { .. })));
            visible = next;
            previous = certified;
            for (player, _, _) in visible.bots.migration_cuts().unwrap() {
                for (sequence, bytes) in visible.bots.migration_pending(player).unwrap() {
                    if matches!(
                        crate::proto::decode::<crate::proto::ToHost>(&bytes),
                        Ok(crate::proto::ToHost::BallArrived { .. })
                    ) {
                        arrivals.insert((player, sequence));
                    }
                }
            }
            let installed = SessionImage::decode(&root, replica.image()).unwrap();
            let image: BatchImage = decode_component(&installed.game).unwrap();
            assert_eq!(
                checkpoint_runner(&visible.authority, &visible.bots, visible.layout)
                    .unwrap()
                    .1,
                image.runner
            );
        }
        assert!(!arrivals.is_empty());
        assert_eq!(
            pongs, 1,
            "a retransmitted original intent never executes twice"
        );
        assert_eq!(visible.authority.violations().1, 0);
        assert_eq!(actor.primary().receipt().index, 240);
    }
    #[test]
    fn several_lossy_snapshots_in_one_batch_relay_the_newest() {
        use crate::proto::{ToClient, ToHost};
        let (mut visible, root, original, standby, mut actor, mut replica) = room_with_humans(2);
        let receiver = visible.authority.players[&1].peer.unwrap();
        let snapshot = |epoch: u64, time_ms: u32| {
            crate::proto::encode(&ToHost::Snapshot(twang_core::FieldSnapshot {
                owner: 0,
                rocks: twang_core::RockFrame::new(epoch, vec![]),
                time_ms,
                balls: vec![],
                band: None,
                bumpers: vec![],
            }))
            .unwrap()
        };
        let mut previous = Vec::new();
        let mut wire_ms = 0;
        let mut relayed = Vec::new();
        for tick in 1..=2u64 {
            let now = tick * 16;
            wire_ms += 16;
            // Player 1 (slot 0) sends three views in one batch, in number order.
            let lossy: Vec<LossyInput> = if tick == 2 {
                [10, 20, 30]
                    .into_iter()
                    .map(|t| LossyInput {
                        player: 1,
                        bytes: snapshot(visible.authority.m.as_ref().unwrap().seed, t),
                    })
                    .collect()
            } else {
                vec![]
            };
            let staged = stage_batch(
                &visible.authority,
                &visible.bots,
                visible.layout,
                actor.primary(),
                &root,
                BatchTime {
                    logical_ms: now,
                    security_ms: now,
                    held_ms: 0,
                },
                &[],
                &lossy,
                &previous,
                &BTreeMap::new(),
                services,
                |host: &mut HostAuthority, _: &mut BotCrew| {
                    if tick == 1 {
                        host.start(now).unwrap();
                    }
                    Ok(())
                },
            )
            .unwrap();
            if tick == 2 {
                for effect in staged.effects() {
                    if let Effect::Lossy { peer, bytes } = effect {
                        if let Ok(ToClient::Snapshot(snap)) =
                            crate::proto::decode::<ToClient>(bytes)
                        {
                            if *peer == receiver {
                                relayed.push(snap.time_ms);
                            }
                        }
                    }
                }
            }
            staged.prepare_actor(&mut actor).unwrap();
            while replica.receipt().index < tick {
                while let Some(wire) = actor.poll_send(wire_ms).unwrap() {
                    replica
                        .receive(
                            &wire,
                            wire_ms,
                            &standby,
                            Activity::Advancing,
                            |candidate, _, _| validate_candidate(&root, candidate, services()),
                        )
                        .unwrap();
                }
                wire_ms += 1;
                assert!(wire_ms < 20_000);
            }
            let mut committed = None;
            while let Some(wire) = replica.poll_send(wire_ms).unwrap() {
                if let Some(PrimaryEvent::Committed { outputs, .. }) =
                    actor.receive(&wire, wire_ms, &original).unwrap()
                {
                    committed = Some(outputs);
                }
            }
            let certified = committed.unwrap();
            let (next, _, _) = staged
                .adopt_actor(&mut actor, &certified, services())
                .unwrap();
            visible = next;
            previous = certified;
        }
        // One view per player per batch reaches the other player: the newest.
        assert_eq!(relayed, vec![30]);
        // The older views were still judged: the host remembers the newest time.
        assert_eq!(visible.authority.m.as_ref().unwrap().last_snap_ms[&0], 30);
        assert_eq!(visible.authority.counters.snapshots_throttled, 2);
        assert_eq!(visible.authority.counters.bad_input, 0);
    }
    /// A term-0 image whose authority already holds a takeover's
    /// revalidation could never be promoted (`recover_security` refuses it),
    /// so the standby refuses it. The same batch without it is valid.
    #[test]
    fn a_term_0_candidate_already_revalidated_is_refused() {
        let (visible, root, _, _, actor, _) = room();
        let candidate = |revalidated: Option<fray_session::checkpoint::Hash>| {
            let stage = stage_batch(
                &visible.authority,
                &visible.bots,
                visible.layout,
                actor.primary(),
                &root,
                BatchTime {
                    logical_ms: 16,
                    security_ms: 16,
                    held_ms: 0,
                },
                &[],
                &[],
                &[],
                &BTreeMap::new(),
                services,
                |host, _| {
                    host.migration_revalidated = revalidated;
                    Ok(())
                },
            )
            .unwrap();
            let mut primary = Primary::armed(
                root.context().unwrap(),
                actor.primary().committed_image().to_vec(),
                actor.primary().receipt().clone(),
            )
            .unwrap();
            primary
                .prepare(
                    stage.session.encode(&root).unwrap(),
                    16,
                    stage.marks.clone(),
                    stage.outputs(&primary).unwrap(),
                )
                .unwrap()
                .clone()
        };
        let honest = candidate(None);
        assert_eq!(honest.term, 0);
        validate_candidate(&root, &honest, services()).unwrap();
        assert_eq!(
            validate_candidate(&root, &candidate(Some([7; 32])), services()),
            Err(Error::Invalid("term-0 image already revalidated"))
        );
    }
    #[test]
    fn authority_fault_output_pressure_and_missing_bot_delivery_never_mutate_the_live_runner() {
        let (visible, root, _, standby, actor, _) = room();
        let before = checkpoint_runner(&visible.authority, &visible.bots, visible.layout)
            .unwrap()
            .1;
        let mut attempts = 0;
        assert!(stage_batch(
            &visible.authority,
            &visible.bots,
            visible.layout,
            actor.primary(),
            &root,
            BatchTime {
                logical_ms: 16,
                security_ms: 16,
                held_ms: 0,
            },
            &[],
            &[],
            &[],
            &BTreeMap::new(),
            services,
            |host, _| {
                attempts += 1;
                host.start(16).unwrap();
                Err(Error::Invalid("persistent authority fault"))
            }
        )
        .is_err());
        assert_eq!(attempts, 2);
        assert!(stage_batch(
            &visible.authority,
            &visible.bots,
            visible.layout,
            actor.primary(),
            &root,
            BatchTime {
                logical_ms: 16,
                security_ms: 16,
                held_ms: 0,
            },
            &[],
            &[],
            &[],
            &BTreeMap::new(),
            services,
            |host, _| {
                for _ in 0..=MAX_BATCH {
                    host.transport.set_open(false);
                }
                Ok(())
            }
        )
        .is_err());
        assert_eq!(
            checkpoint_runner(&visible.authority, &visible.bots, visible.layout)
                .unwrap()
                .1,
            before
        );
        let stage = stage_batch(
            &visible.authority,
            &visible.bots,
            visible.layout,
            actor.primary(),
            &root,
            BatchTime {
                logical_ms: 16,
                security_ms: 16,
                held_ms: 0,
            },
            &[],
            &[],
            &[],
            &BTreeMap::new(),
            services,
            |host, _| {
                host.start(16).unwrap();
                Ok(())
            },
        )
        .unwrap();
        let mut primary = Primary::armed(
            root.context().unwrap(),
            actor.primary().committed_image().to_vec(),
            actor.primary().receipt().clone(),
        )
        .unwrap();
        let candidate = primary
            .prepare(
                stage.session.encode(&root).unwrap(),
                16,
                stage.marks.clone(),
                stage.outputs(&primary).unwrap(),
            )
            .unwrap()
            .clone();
        let mut seq = Sequencer::arm_session(
            root.clone(),
            SessionImage::decode(&root, actor.primary().committed_image()).unwrap(),
            &standby,
        )
        .unwrap();
        // Output binding itself is checked before any candidate can install.
        let mut missing = candidate.clone();
        missing.outputs.clear();
        assert!(validate_candidate(&root, &missing, services()).is_err());
        let mut corrupt = candidate.clone();
        corrupt.outputs[0].bytes[0] ^= 1;
        assert!(validate_candidate(&root, &corrupt, services()).is_err());
        validate_candidate(&root, &candidate, services()).unwrap();
        let mut fork_candidate = candidate.clone();
        let bot_output = fork_candidate
            .outputs
            .iter_mut()
            .find(|r| {
                root.members
                    .iter()
                    .any(|m| m.player == r.recipient && m.key.is_none())
            })
            .unwrap();
        bot_output.bytes[0] ^= 1;
        let mut fork = Sequencer::arm_session(
            root.clone(),
            SessionImage::decode(&root, actor.primary().committed_image()).unwrap(),
            &standby,
        )
        .unwrap();
        let token = fork.stage(fork_candidate).unwrap();
        fork.install(token, &standby).unwrap();
        let token = seq.stage(candidate).unwrap();
        let receipt = seq.install(token, &standby).unwrap();
        let certified = primary.acknowledge(receipt).unwrap();
        assert!(certified.iter().any(|r| root
            .members
            .iter()
            .any(|m| m.player == r.output.recipient && m.key.is_none())));
        let next = restore_runner(
            &stage.image.runner,
            &stage.image.binding,
            null_host(),
            None,
            None,
        )
        .unwrap();
        let before = checkpoint_runner(&next.authority, &next.bots, next.layout)
            .unwrap()
            .1;
        assert!(matches!(
            stage_batch(
                &next.authority,
                &next.bots,
                next.layout,
                &primary,
                &root,
                BatchTime {
                    logical_ms: 32,
                    security_ms: 32,
                    held_ms: 0,
                },
                &[],
                &[],
                &[],
                &BTreeMap::new(),
                services,
                |_, _| Ok(())
            ),
            Err(Error::Gap)
        ));
        assert_eq!(
            checkpoint_runner(&next.authority, &next.bots, next.layout)
                .unwrap()
                .1,
            before
        );
        assert!(matches!(
            stage_batch(
                &next.authority,
                &next.bots,
                next.layout,
                &primary,
                &root,
                BatchTime {
                    logical_ms: 32,
                    security_ms: 32,
                    held_ms: 0,
                },
                &[],
                &[],
                fork.publication(),
                &BTreeMap::new(),
                services,
                |_, _| Ok(())
            ),
            Err(Error::Conflict)
        ));
        assert_eq!(
            checkpoint_runner(&next.authority, &next.bots, next.layout)
                .unwrap()
                .1,
            before
        );
    }
    /// The initial image has no departure batch behind it, so the seatless
    /// member `validate_candidate` tolerates is refused there: the same
    /// members over an authority with one human's seat removed.
    #[test]
    fn the_initial_image_refuses_a_seatless_member() {
        let (_, root, _, _, actor, _) = room_with_humans(2);
        let initial = SessionImage::decode(&root, actor.primary().committed_image()).unwrap();
        validate_initial(&root, &initial, services()).unwrap();
        let leaver = initial
            .members
            .iter()
            .find(|m| m.key.is_some() && m.key != Some(root.host))
            .unwrap()
            .clone();
        let mut game: BatchImage = decode_component(&initial.game).unwrap();
        let services_now = services();
        let mut runner = restore_runner(
            &game.runner,
            &game.binding,
            null_host(),
            services_now.admission,
            services_now.presence,
        )
        .unwrap();
        runner.authority.kick(leaver.seat);
        game.runner = checkpoint_runner(&runner.authority, &runner.bots, runner.layout)
            .unwrap()
            .1;
        let mut seatless = initial;
        seatless.game = encode_component(&game).unwrap();
        seatless.validate_initial(&root).unwrap();
        assert_eq!(
            seatless_members(&seatless, &runner.authority),
            [leaver.player]
        );
        assert_eq!(
            validate_initial(&root, &seatless, services()),
            Err(Error::Invalid("seatless member in the initial image"))
        );
    }
    #[test]
    fn human_routes_and_proven_keys_must_match_the_complete_authority_at_arming_and_commit() {
        let (visible, root, _, _, actor, _) = room_with_humans(2);
        let initial = SessionImage::decode(&root, actor.primary().committed_image()).unwrap();
        let mut swapped = initial.clone();
        let humans: Vec<_> = swapped
            .members
            .iter()
            .enumerate()
            .filter(|(_, m)| m.key.is_some())
            .map(|(i, _)| i)
            .collect();
        let a = swapped.members[humans[0]].logical_peer;
        swapped.members[humans[0]].logical_peer = swapped.members[humans[1]].logical_peer;
        swapped.members[humans[1]].logical_peer = a;
        // The root deliberately contains no physical/logical peer identifiers;
        // only the complete game/session binding can catch this initial swap.
        swapped.validate_initial(&root).unwrap();
        assert!(matches!(
            validate_initial(&root, &swapped, services()),
            Err(Error::Conflict)
        ));
        let stage = stage_batch(
            &visible.authority,
            &visible.bots,
            visible.layout,
            actor.primary(),
            &root,
            BatchTime {
                logical_ms: 16,
                security_ms: 16,
                held_ms: 0,
            },
            &[],
            &[],
            &[],
            &BTreeMap::new(),
            services,
            |_, _| Ok(()),
        )
        .unwrap();
        let mut swapped = stage.session.clone();
        let a = swapped.members[humans[0]].logical_peer;
        swapped.members[humans[0]].logical_peer = swapped.members[humans[1]].logical_peer;
        swapped.members[humans[1]].logical_peer = a;
        let candidate = Candidate {
            // Validation-only envelope; the owning actor allocates the wire ID.
            sequence: 1,
            term: 0,
            index: 1,
            parent: actor
                .primary()
                .receipt()
                .digest(&root.context().unwrap())
                .unwrap(),
            logical_ms: 16,
            image: swapped.encode(&root).unwrap(),
            watermarks: stage.marks.clone(),
            outputs: stage.outputs(actor.primary()).unwrap(),
        };
        assert!(matches!(
            validate_candidate(&root, &candidate, services()),
            Err(Error::Conflict)
        ));
        let mut game: BatchImage = decode_component(&initial.game).unwrap();
        let mut runner =
            restore_runner(&game.runner, &game.binding, null_host(), None, None).unwrap();
        runner
            .authority
            .players
            .get_mut(&initial.members[humans[0]].seat)
            .unwrap()
            .persona
            .as_mut()
            .unwrap()
            .pubkey = decented_net::Keys::generate().public_key().to_bytes();
        game.runner = checkpoint_runner(&runner.authority, &runner.bots, runner.layout)
            .unwrap()
            .1;
        let mut changed = initial;
        changed.game = encode_component(&game).unwrap();
        assert!(matches!(
            validate_initial(&root, &changed, services()),
            Err(Error::Conflict)
        ));
    }
}

/// Runtime verifier/signing services must be supplied by the already admitted
/// runner; restore never manufactures credentials or silently disables admission.
pub fn restore(
    bytes: &[u8], expected: &Binding, transport: Box<dyn HostTransport>,
    admission: Option<PersonaCheck>, presence: Option<([u8; 32], PresenceSigner)>,
) -> Result<HostAuthority> {
    super::checkpoint::restore_with_services(bytes, expected, transport, admission,
        presence.map(|(pubkey, signer)| HostPresence { pubkey, signer: Some(signer) }))
}

/// Logical peer namespace used by the saved authority. This is part of the
/// image: switching namespaces during restore would misroute bot messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunnerLayout {
    Loopback,
    Mux,
}
#[derive(Serialize, Deserialize)]
struct RunnerImage {
    schema: u32,
    layout: RunnerLayout,
    logical_ms: u64,
    #[serde(deserialize_with = "decented_net::migration::bounded_vec::<_,_,1048576>")]
    authority: Vec<u8>,
    #[serde(deserialize_with = "decented_net::migration::bounded_vec::<_,_,1048576>")]
    bots: Vec<u8>,
}
/// Authority, full bot fields/controllers and both directions of pending
/// loopback traffic are captured at one completed runner boundary.
pub fn checkpoint_runner(
    host: &HostAuthority,
    bots: &crate::BotCrew,
    layout: RunnerLayout,
) -> Result<(Binding, Vec<u8>)> {
    validate_runner(host, bots, layout)?;
    let (binding, authority) = checkpoint(host)?;
    let image = RunnerImage {
        schema: SCHEMA,
        layout,
        logical_ms: host.now,
        authority,
        bots: bots.migration_checkpoint()?,
    };
    let mut bytes = b"twang/runner-checkpoint/v1\0".to_vec();
    let component = encode_component(&image)?;
    if bytes
        .len()
        .checked_add(component.len())
        .is_none_or(|n| n > MAX_IMAGE)
    {
        return Err(Error::Bounds);
    }
    bytes.extend(component);
    Ok((binding, bytes))
}
pub struct RestoredRunner {
    pub authority: HostAuthority,
    pub bots: crate::BotCrew,
    pub layout: RunnerLayout,
    /// Set to the same logical time passed to authority and bot updates.
    pub clock: std::sync::Arc<std::sync::atomic::AtomicU64>,
}
pub fn restore_runner(
    bytes: &[u8],
    expected: &Binding,
    remote: Box<dyn HostTransport>,
    admission: Option<PersonaCheck>,
    presence: Option<([u8; 32], PresenceSigner)>,
) -> Result<RestoredRunner> {
    const PREFIX: &[u8] = b"twang/runner-checkpoint/v1\0";
    if bytes.len() > MAX_IMAGE || !bytes.starts_with(PREFIX) {
        return Err(Error::Invalid("twang runner bounds/magic"));
    }
    let image: RunnerImage = decode_component(&bytes[PREFIX.len()..])?;
    if image.schema != SCHEMA || !super::checkpoint::current_image(&image.authority) {
        return Err(Error::Invalid("twang runner schema or protocol"));
    }
    let (clock, time) = LoopClock::manual();
    time.store(image.logical_ms, std::sync::atomic::Ordering::Relaxed);
    let (bots, hub) = crate::BotCrew::migration_restore(&image.bots, clock)?;
    let transport: Box<dyn HostTransport> = if bots.migration_is_armed() {
        remote
    } else {
        match image.layout {
            RunnerLayout::Loopback => Box::new(hub.host()),
            RunnerLayout::Mux => {
                Box::new(crate::transport::MuxHostTransport::new(hub.host(), remote))
            }
        }
    };
    let authority = restore(&image.authority, expected, transport, admission, presence)?;
    if authority.now != image.logical_ms
        || checkpoint_runner(&authority, &bots, image.layout)?.1 != bytes
    {
        return Err(Error::Invalid("twang runner roundtrip"));
    }
    Ok(RestoredRunner {
        authority,
        bots,
        layout: image.layout,
        clock: time,
    })
}
fn validate_runner(
    host: &HostAuthority,
    bots: &crate::BotCrew,
    layout: RunnerLayout,
) -> Result<()> {
    bots.migration_validate_clock(host.now)?;
    let mut bound = std::collections::BTreeSet::new();
    for (raw, client_slot) in bots.migration_bindings() {
        let peer = crate::transport::migration_local_peer(raw, layout == RunnerLayout::Mux)?;
        if !bound.insert(peer) {
            return Err(Error::Conflict);
        }
        // A new bot may still have a queued Welcome; a reclaimed seat may
        // still have queued retirement work. Only an authority-owned route is
        // required to agree with the retained client, once it has its seat.
        if let Some(&slot) = host.peer_slot.get(&peer) {
            if !host.players[&slot].bot || client_slot.is_some_and(|s| s != slot) {
                return Err(Error::Invalid("twang bot runner binding"));
            }
        }
    }
    if host
        .players
        .values()
        .any(|p| p.bot && p.peer.is_none_or(|peer| !bound.contains(&peer)))
    {
        return Err(Error::Invalid("twang bot runner missing client"));
    }
    Ok(())
}

/// Called only after Fray verifies and installs the signed promotion. Rebind
/// presence to the successor without transferring creator/controller powers.
pub fn promote_presence(
    host: &mut HostAuthority,
    context: &decented_net::migration::Context,
    promotion: &decented_net::migration::Promotion,
    signer: PresenceSigner,
) -> Result<()> {
    promotion.verify(context)?;
    if host.migration_revalidated != Some(promotion.final_receipt.digest(context)?) {
        return Err(Error::Closed);
    }
    let challenge = [0x51; 32];
    if !crate::presence::verify(&context.standby, &challenge, &signer(&challenge)) {
        return Err(Error::Unauthorized);
    }
    host.authority_pubkey = Some(context.standby);
    host.presence = Some(HostPresence {
        pubkey: context.standby,
        signer: Some(signer),
    });
    Ok(())
}

pub(crate) fn null_hub() -> LoopbackHub {
    LoopbackHub::new(LoopClock::manual().0, 0)
}
pub(crate) fn null_client() -> Box<dyn ClientTransport> {
    Box::new(NullClient)
}
struct NullClient;
impl ClientTransport for NullClient {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::LoopbackConfig;
    use crate::{BotCrew, ClientSession, HostConfig};
    use std::sync::atomic::Ordering;
    use twang_core::Difficulty;
    /// Game time runs only in a countdown, a match in play or its
    /// end-of-match grace; every other state is idle, so an answered probe
    /// is standby progress there.
    #[test]
    fn game_activity_is_advancing_only_while_game_time_runs() {
        use super::super::HostPhase;
        use decented_net::migration::Activity;
        let mut host = HostAuthority::new(null_host(), HostConfig::default());
        for (phase, rematch, expected) in [
            (HostPhase::Lobby, None, Activity::Idle),
            (HostPhase::Lobby, Some(3000), Activity::Advancing),
            (HostPhase::Countdown, None, Activity::Advancing),
            (HostPhase::Playing, None, Activity::Advancing),
            (HostPhase::Ending, None, Activity::Advancing),
            (HostPhase::Results, None, Activity::Idle),
            (HostPhase::Results, Some(3000), Activity::Advancing),
        ] {
            host.phase = phase;
            host.rematch_at = rematch;
            assert_eq!(
                game_activity(&host),
                expected,
                "{phase:?} rematch={rematch:?}"
            );
        }
    }
    #[test]
    fn a_consent_sent_over_the_wire_leaves_the_game_image_byte_identical() {
        use crate::proto::{encode, ToHost, ToHostMigration};
        let (clock, time) = LoopClock::manual();
        let hub = LoopbackHub::new(clock, 42);
        let mut host = HostAuthority::new(Box::new(hub.host()), HostConfig::default());
        let mut link = hub.connect(LoopbackConfig::PERFECT);
        time.store(10, Ordering::Relaxed);
        link.send_reliable(
            encode(&ToHost::Hello {
                name: "Ava".into(),
                style: crate::Style::palette(0),
                nonce: [1; 32],
            })
            .unwrap(),
        );
        for _ in 0..4 {
            host.update(10);
            while link.poll().is_some() {}
        }
        assert_eq!(host.players.len(), 1, "seated");
        let image = checkpoint(&host).unwrap().1;
        let consent = ToHostMigration::Consent {
            descriptor: vec![3; 1200],
            addr: "192.168.1.20:40000".into(),
            token: [4; 32],
        };
        let parts = wire::split(&consent).unwrap();
        assert_eq!(parts.len(), 2);
        // A record half received, then complete and waiting to be taken: the
        // image the offer was prepared from does not change.
        for part in parts {
            link.send_reliable(encode(&ToHost::Migration(part)).unwrap());
            host.update(10);
            assert_eq!(checkpoint(&host).unwrap().1, image);
        }
        let slot = host.players.keys().next().copied().unwrap();
        assert_eq!(
            host.take_migration(),
            vec![(slot, wire::Received::Payload(consent))]
        );
    }

    #[test]
    fn full_ledger_rng_and_transit_state_roundtrip_then_continue_identically() {
        let (clock, time) = LoopClock::manual();
        let hub = LoopbackHub::new(clock, 42);
        let cfg = HostConfig {
            seed: Some(42),
            ..HostConfig::default()
        };
        let mut original = HostAuthority::new(Box::new(hub.host()), cfg);
        let mut me = ClientSession::new(
            Box::new(hub.connect(LoopbackConfig::PERFECT)),
            "Test player",
            0,
        );
        let mut bots = BotCrew::new(hub.clone(), Difficulty::Normal, 43);
        bots.add_bot(&original, Difficulty::Normal, "Test bot")
            .unwrap();
        for now in 0..=100 {
            time.store(now, Ordering::Relaxed);
            me.update(now);
            original.update(now);
            bots.update(now);
        }
        me.set_ready(true);
        for now in (101..=6000).step_by(16) {
            time.store(now, Ordering::Relaxed);
            me.update(now);
            original.update(now);
            bots.update(now);
        }
        assert!(original.m.is_some());
        let (binding, bytes) = checkpoint(&original).unwrap();
        let mut restored = restore(&bytes, &binding, null_host(), None, None).unwrap();
        assert_eq!(checkpoint(&restored).unwrap().1, bytes);
        let mut old = std::mem::replace(&mut original.transport, null_host());
        // Dropping loopback host would close the original clients; keep it alive
        // while both authorities are driven with no new external messages.
        let _ = &mut old;
        let origin = original.now;
        for dt in (0..=600).step_by(16) {
            original.update(origin + dt);
            restored.update(origin + dt);
            assert_eq!(
                checkpoint(&original).unwrap().1,
                checkpoint(&restored).unwrap().1
            );
        }
    }
    fn paired_room(
        pin_config_key: bool,
    ) -> (HostAuthority, Vec<ClientSession>, decented_net::Keys) {
        let keys = decented_net::Keys::generate();
        let other = decented_net::Keys::generate();
        let (pk, signer) = crate::presence::signer_from_keys(&keys);
        let (clock, time) = LoopClock::manual();
        let hub = LoopbackHub::new(clock, 42);
        let mut host = HostAuthority::new(
            Box::new(hub.host()),
            HostConfig {
                seed: Some(42),
                host_pubkey: pin_config_key.then_some(pk),
                ..HostConfig::default()
            },
        );
        host.set_presence_signer(pk, signer);
        let mut clients = Vec::new();
        for (i, key) in [&keys, &other].iter().enumerate() {
            let persona = crate::transport::PeerPersona {
                pubkey: key.public_key().to_bytes(),
                attestation: None,
                inbox_relays: Vec::new(),
            };
            clients.push(ClientSession::new(
                Box::new(hub.connect_as(LoopbackConfig::PERFECT, Some(persona))),
                &format!("Player {i}"),
                i as u8,
            ));
        }
        for now in 0..=100 {
            time.store(now, Ordering::Relaxed);
            for c in &mut clients {
                c.update(now);
            }
            host.update(now);
        }
        assert_eq!(host.players.len(), 2);
        (host, clients, keys)
    }
    /// The successor asks every persona seat for a fresh nonce and sends no
    /// epoch until each has one. The first `Fresh` from such a seat is the
    /// one it asked for: taken however soon after the promotion it comes (a
    /// survivor's roll can fall due during the freeze and go out on its
    /// first frame after `Resume`), never struck. A second one inside
    /// `FRESH_MIN_GAP_MS` is struck as before.
    #[test]
    fn the_fresh_nonce_the_successor_asks_for_is_taken_at_once() {
        use decented_net::migration::{Context, Sequencer};
        let (original, _clients, original_key) = paired_room(true);
        let standby = decented_net::Keys::generate();
        let (new_key, new_signer) = crate::presence::signer_from_keys(&standby);
        let (binding, bytes) = checkpoint(&original).unwrap();
        let mut restored = restore(
            &bytes,
            &binding,
            null_host(),
            None,
            Some((new_key, new_signer)),
        )
        .unwrap();
        let context = Context {
            session: [4; 16],
            descriptor: [5; 32],
            host: original_key.public_key().to_bytes(),
            standby: new_key,
        };
        let mut sequencer = Sequencer::arm(context.clone(), vec![0], 0, vec![], &standby).unwrap();
        let promotion = sequencer.promote(&standby).unwrap();
        let (_, signer) = crate::presence::signer_from_keys(&standby);
        restored
            .migration_revalidate_security(promotion.final_receipt.digest(&context).unwrap(), 200)
            .unwrap();
        promote_presence(&mut restored, &context, &promotion, signer).unwrap();
        let slots = restored.players.keys().copied().collect::<Vec<_>>();
        assert_eq!(slots.len(), 2);
        restored.migration_set_security_time(300).unwrap();
        for &slot in &slots {
            let peer = restored.players[&slot].peer.unwrap();
            restored.on_fresh(peer, slot, [slot + 1; 32]);
            assert_eq!(
                restored.players[&slot].nonce,
                [slot + 1; 32],
                "slot {slot}'s asked-for nonce"
            );
        }
        assert_eq!(
            restored.counters.bad_input, 0,
            "an asked-for nonce was struck"
        );
        assert!(restored.migration_fresh_required.is_empty());
        restored.send_epoch(300);
        assert!(
            restored.epoch.is_some(),
            "the successor's first epoch goes out at once"
        );
        // The gap holds again from the asked-for nonce on.
        restored.migration_set_security_time(400).unwrap();
        let peer = restored.players[&slots[0]].peer.unwrap();
        restored.on_fresh(peer, slots[0], [9; 32]);
        assert_eq!(restored.counters.bad_input, 1);
        assert_eq!(restored.players[&slots[0]].nonce, [slots[0] + 1; 32]);
    }
    #[test]
    fn successor_presence_uses_new_key_and_preserves_original_controller() {
        use decented_net::migration::{Context, Sequencer};
        for pin_config_key in [true, false] {
            let (original, _clients, original_key) = paired_room(pin_config_key);
            let original_controller = original.host_slot();
            assert!(original_controller.is_some());
            let standby = decented_net::Keys::generate();
            let (new_key, new_signer) = crate::presence::signer_from_keys(&standby);
            let (binding, bytes) = checkpoint(&original).unwrap();
            let mut restored = restore(
                &bytes,
                &binding,
                null_host(),
                None,
                Some((new_key, new_signer)),
            )
            .unwrap();
            let context = Context {
                session: [4; 16],
                descriptor: [5; 32],
                host: original_key.public_key().to_bytes(),
                standby: new_key,
            };
            let mut sequencer =
                Sequencer::arm(context.clone(), vec![0], 0, vec![], &standby).unwrap();
            let promotion = sequencer.promote(&standby).unwrap();
            let (_, signer) = crate::presence::signer_from_keys(&standby);
            restored
                .migration_revalidate_security(
                    promotion.final_receipt.digest(&context).unwrap(),
                    200,
                )
                .unwrap();
            promote_presence(&mut restored, &context, &promotion, signer).unwrap();
            assert_eq!(restored.host_slot(), original_controller);
            assert_eq!(restored.presence_key(), Some(new_key));
            assert!(restored.host_signer().is_some());
            assert!(restored.epoch.is_none());
            assert!(restored.last_presence.is_empty());
            restored.send_epoch(200);
            assert!(restored.epoch.is_none());
            let slots = restored.players.keys().copied().collect::<Vec<_>>();
            restored.migration_set_security_time(2200).unwrap();
            for slot in slots {
                let peer = restored.players[&slot].peer.unwrap();
                restored.on_fresh(peer, slot, [slot + 1; 32]);
            }
            restored.send_epoch(2200);
            let epoch = restored.epoch.as_ref().unwrap();
            assert_eq!(
                epoch.digest,
                crate::presence::digest(&new_key, epoch.id, &epoch.members)
            );
            assert_ne!(
                epoch.digest,
                crate::presence::digest(
                    &original_key.public_key().to_bytes(),
                    epoch.id,
                    &epoch.members
                )
            );
        }
    }
    #[test]
    fn canonical_but_inconsistent_ledger_or_roster_images_are_rejected() {
        let (clock, time) = LoopClock::manual();
        let hub = LoopbackHub::new(clock, 42);
        let mut host = HostAuthority::new(
            Box::new(hub.host()),
            HostConfig {
                seed: Some(42),
                ..HostConfig::default()
            },
        );
        let mut bots = BotCrew::new(hub, Difficulty::Normal, 43);
        bots.add_bot(&host, Difficulty::Normal, "Bot one").unwrap();
        bots.add_bot(&host, Difficulty::Normal, "Bot two").unwrap();
        for now in (0..6000).step_by(16) {
            time.store(now, Ordering::Relaxed);
            host.update(now);
            bots.update(now);
        }
        let (binding, good) = checkpoint(&host).unwrap();
        for defect in 0..6 {
            let mut bad = restore(&good, &binding, null_host(), None, None).unwrap();
            match defect {
                0 => bad.players.values_mut().next().unwrap().slot = 7,
                1 => {
                    let m = bad.m.as_mut().unwrap();
                    m.field_count.insert(0, 99);
                }
                2 => {
                    let m = bad.m.as_mut().unwrap();
                    m.transit_count.insert(0, 99);
                }
                3 => {
                    let m = bad.m.as_mut().unwrap();
                    m.slots.push(m.slots[0]);
                }
                4 => {
                    let m = bad.m.as_mut().unwrap();
                    let id = *m.live_ids.iter().next().unwrap();
                    m.balls.insert(id, super::super::BallState::OnField(7));
                }
                5 => {
                    bad.players.values_mut().next().unwrap().peer = Some(999);
                }
                _ => unreachable!(),
            }
            let view = Snapshot {
                schema: SCHEMA,
                game_protocol: crate::proto::PROTO_VERSION,
                binding: &binding,
                requires_admission: false,
                requires_presence: false,
                authority: &bad,
            };
            let mut bytes = MAGIC.to_vec();
            bytes.extend(options().serialize(&view).unwrap());
            assert!(
                restore(&bytes, &binding, null_host(), None, None).is_err(),
                "defect {defect}"
            );
        }
    }
    #[test]
    fn callback_policy_cannot_be_lost_and_corrupt_checkpoints_fail_closed() {
        let check = PersonaCheck::new(|_| Err("test policy".into()));
        let cfg = HostConfig {
            seed: Some(42),
            require_persona: Some(check.clone()),
            ..HostConfig::default()
        };
        let host = HostAuthority::new(null_host(), cfg);
        let (binding, bytes) = checkpoint(&host).unwrap();
        assert!(restore(&bytes, &binding, null_host(), None, None).is_err());
        let restored = restore(&bytes, &binding, null_host(), Some(check.clone()), None).unwrap();
        assert!(restored
            .cfg
            .require_persona
            .as_ref()
            .unwrap()
            .check(None)
            .is_err());
        for len in [0, 1, MAGIC.len(), bytes.len() - 1] {
            assert!(restore(
                &bytes[..len],
                &binding,
                null_host(),
                Some(check.clone()),
                None
            )
            .is_err());
        }
        let mut wrong = binding.clone();
        wrong.config[0] ^= 1;
        assert!(restore(&bytes, &wrong, null_host(), Some(check), None).is_err());
    }
}

#[cfg(test)]
mod bot_runner_tests {
    use super::*;
    use crate::{BotCrew, HostConfig};
    use std::sync::atomic::Ordering;
    use twang_core::Difficulty;
    #[test]
    fn bots_fields_controller_rng_and_queued_messages_restore_together() {
        for layout in [RunnerLayout::Loopback, RunnerLayout::Mux] {
            let (clock, time) = LoopClock::manual();
            let hub = LoopbackHub::new(clock, 42);
            let transport: Box<dyn HostTransport> = match layout {
                RunnerLayout::Loopback => Box::new(hub.host()),
                RunnerLayout::Mux => Box::new(crate::transport::MuxHostTransport::new(
                    hub.host(),
                    null_host(),
                )),
            };
            let mut host = HostAuthority::new(
                transport,
                HostConfig {
                    seed: Some(42),
                    ..HostConfig::default()
                },
            );
            let mut bots = BotCrew::new(hub, Difficulty::Normal, 43);
            bots.add_bot(&host, Difficulty::Normal, "Bot one").unwrap();
            bots.add_bot(&host, Difficulty::Normal, "Bot two").unwrap();
            let mut now = 0u64;
            while now < 6000 {
                time.store(now, Ordering::Relaxed);
                host.update(now);
                bots.update(now);
                now += 16;
            }
            assert!(host.m.is_some());
            let (binding, bytes) = checkpoint_runner(&host, &bots, layout).unwrap();
            let mut restored = restore_runner(&bytes, &binding, null_host(), None, None).unwrap();
            assert_eq!(
                checkpoint_runner(&restored.authority, &restored.bots, restored.layout)
                    .unwrap()
                    .1,
                bytes
            );
            // Canonical bytes with a different peer namespace must not silently
            // reconnect a bot to a human/remote route.
            let prefix = b"twang/runner-checkpoint/v1\0";
            let mut wrong: RunnerImage = decode_component(&bytes[prefix.len()..]).unwrap();
            wrong.layout = if layout == RunnerLayout::Mux {
                RunnerLayout::Loopback
            } else {
                RunnerLayout::Mux
            };
            let mut bad = prefix.to_vec();
            bad.extend(encode_component(&wrong).unwrap());
            assert!(restore_runner(&bad, &binding, null_host(), None, None).is_err());
            for _ in 0..80 {
                time.store(now, Ordering::Relaxed);
                restored.clock.store(now, Ordering::Relaxed);
                host.update(now);
                bots.update(now);
                restored.authority.update(now);
                restored.bots.update(now);
                assert_eq!(
                    checkpoint_runner(&host, &bots, layout).unwrap().1,
                    checkpoint_runner(&restored.authority, &restored.bots, layout)
                        .unwrap()
                        .1,
                    "runner at {now}"
                );
                now += 16;
            }
        }
    }
}

/// The migration checkpoint is read by phones on other builds, so its bytes
/// must not change when `HostConfig` gains a host-side-only field. `GOLDEN` is
/// the checkpoint the build before `auto_rematch` existed (before 0.8.18) wrote for
/// the host below; the next field added to the serialized part of
/// `HostConfig` or `HostAuthority` fails this test. If the layout must change,
/// bump `SCHEMA` instead of editing the golden. The one byte after the schema
/// is `PROTO_VERSION` (a checkpoint only restores on its own protocol): it
/// moved from 13 to 14 with `ToClient::HostKey` and to 15 with
/// `LinkKind::Relayed`, and nothing else did.
#[cfg(test)]
mod checkpoint_layout_pin {
    use super::*;
    use crate::HostConfig;

    const GOLDEN: &str = concat!(
        "7477616e672f617574686f726974792d636865636b706f696e742f763100000000010f993e090b891bc84954a9840692",
        "5f61086ff4df4d3522788601bce722927874190000000000000000000350696e3f800000400000003c0888893e8f5c29",
        "3d0f5c293e19999a3ca3d70a3f7ae1483ca3d70a3e0f5c293d4ccccd3f19999a3e99999a3f4ccccd3f851eb83e99999a",
        "3f4ccccd3f666666402666663df5c28f3e99999a3df5c28f3d75c28f3f8000003f4ccccd404ccccd3fe6666640800000",
        "3ea8f5c33ecccccd4120000040c000003d4ccccd3e4ccccd3f3333333f8000003f0000003fc000003f00000040000000",
        "3f0000003f59999a3f6666663dcccccd3ccccccd3f0000003ee666663f4ccccd3d4ccccd3d4ccccd3fcccccd3ecccccd",
        "3c23d70a3e8f5c293e4ccccd3d75c28f3d4ccccd3f8ccccd40c00000408000000000015e404000000000000342340000",
        "414000004100000040c000004140000000000001000000023f4000003eb333333e4ccccd3f4ccccd3f3333333fd9999a",
        "4220000040c00000420c0000427000003f4000003f19999a3e4ccccd3f4ccccd3f9333333fe000003e4ccccd3f4ccccd",
        "010000000000000007010909090909090909090909090909090909090909090909090909090909090909010201011e25",
        "4ff26f3ba637096c20d03b400cc900000000000000000000000000000000000000000000000000000000000000000000",
        "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
        "000000000000000000000000000000000000000000000000000000000000000000000000010000000000000000010100",
        "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
        "0000000000000000000000000000000000000000000000000000",
    );

    fn pinned_host(auto_rematch: bool) -> HostAuthority {
        let cfg = HostConfig {
            room_name: "Pin".into(),
            seed: Some(7),
            host_pubkey: Some([9; 32]),
            initial_balls: Some(2),
            first_ball_to: Some(1),
            auto_rematch,
            ..HostConfig::default()
        };
        HostAuthority::new(null_host(), cfg)
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    // Preserve the old fixture. Without a live match the only changes
    // allowed are the game schema and protocol headers.
    fn current_hex(bytes: &[u8]) -> String {
        let mut control = bytes.to_vec();
        let at = MAGIC.len() + 4;
        assert_eq!(&control[at-4..at], &2u32.to_be_bytes());
        control[at-4..at].copy_from_slice(&1u32.to_be_bytes());
        assert_eq!(control[at], 16);
        control[at] = 15;
        hex(&control)
    }

    #[test]
    fn the_checkpoint_bytes_match_the_pinned_layout() {
        let (_, bytes) = checkpoint(&pinned_host(true)).unwrap();
        assert_eq!(current_hex(&bytes), GOLDEN);
    }

    #[test]
    fn auto_rematch_is_not_in_the_checkpoint_and_a_restored_host_reads_the_default() {
        let off = pinned_host(false);
        let (binding, bytes) = checkpoint(&off).unwrap();
        assert_eq!(
            current_hex(&bytes),
            GOLDEN,
            "turning auto_rematch off must not change a byte"
        );
        let restored = restore(&bytes, &binding, null_host(), None, None).unwrap();
        assert!(
            restored.cfg.auto_rematch,
            "not carried: a restored host reads the default (on)"
        );
        // A v15 image must not silently restore without asteroid physics.
        let old: Vec<u8> = (0..GOLDEN.len() / 2)
            .map(|i| u8::from_str_radix(&GOLDEN[2 * i..2 * i + 2], 16).unwrap())
            .collect();
        assert!(restore(&old, &binding, null_host(), None, None).is_err());
        assert_eq!(restored.cfg.room_name, "Pin");
        assert_eq!(restored.cfg.seed, Some(7));
        assert_eq!(restored.cfg.host_pubkey, Some([9; 32]));
        assert_eq!(restored.cfg.initial_balls, Some(2));
        assert_eq!(restored.cfg.first_ball_to, Some(1));
        assert!(restored.cfg.auto_rematch);
    }
}
