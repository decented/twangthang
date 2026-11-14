//! Owned original-authority IO and native adoption after lobby activation.
//! Player endpoints and the app lifecycle remain separate retained owners.
use super::*;
use decented_net::migration::{
    Activity, CertifiedOutput, Channel, Descriptor, MembershipCertificate, PlayerQueue, Primary,
    PrimaryActor, PrimaryEvent, PrimaryUpdate, Promotion, ReceiveQueue, SenderSequence,
    SessionImage, WatchStatus, MAX_BATCH,
};

/// Fray rejects a second pulse probe within this many milliseconds of the last
/// one as `Stale` (`decented-net` `migration.rs`, `ProgressWatch`/`Watch`
/// `probe_with_sequence`: `now_ms - last < 50`). The value is private there, so
/// it is mirrored here; the wrappers coalesce instead of latching on it.
const PROBE_MIN_GAP_MS: u64 = 50;

/// While a batch waits for its receipt, [`LivePrimary::poll`] resends it once
/// this many milliseconds have passed since it was staged or last resent,
/// whether or not a refusal was read: a receipt can be lost without one. It
/// is under the standby-progress watch's 200 ms, so a lost receipt is resent
/// (and the standby answers the identical retry with its receipt again)
/// before the watch shows [`BACKUP_LOST`]. A receipt that arrives after a
/// retry made a duplicate is refused as `Stale` and dropped.
const RETRY_MIN_GAP_MS: u64 = 150;

/// Why the original is paused while its standby makes no progress: Fray's
/// standby-progress watch ([`LivePrimary::status`]) reports `Paused`, so the
/// standby is gone, stalled, or promoted and its `Promote` was not read yet.
/// [`LivePrimary::paused`] reports it, and the app shows it as "Backup lost —
/// the room is paused". It is a soft pause, never latched: it clears by
/// itself once the watch reports `Live` again.
pub const BACKUP_LOST: &str = "backup lost: the room is paused";

/// A player whose term-0 link parked for longer than this (on the original's
/// [`RunnerClock`], counted from the park) is departed by the host: an
/// explicit host-side departure, like a kick, in the next batch staged. This
/// retires the player and its outbox before the outbox bound
/// (`MAX_OUTBOX_RECORDS` / `MAX_OUTBOX_BYTES`) can pause the room.
pub const PARKED_DEPARTURE_MS: u64 = 30_000;

pub enum RuntimeEvent {
    /// The complete native runner has already been adopted. Every game output
    /// carries its commit proof; transport/UI controls may now be applied.
    Committed {
        outputs: Vec<CertifiedOutput>,
        controls: Vec<Effect>,
        /// Refresh the caller's verified queues against `primary()` and then
        /// discard only these selected replaceable views.
        selected_views: Vec<(u64, u64)>,
    },
    /// The old publication capability is closed. Keep the human endpoint and
    /// journals, then consume this owner for its exact warm recovery link.
    Promoted(Promotion),
    /// The standby's signed membership certificate for an installed receipt,
    /// learned over the pair link and now [`LivePrimary::membership_certificate`].
    /// It trails: `Committed` for receipt N comes first, then `Membership`
    /// for N on a later frame. Act on membership here, never on `Committed`.
    Membership(MembershipCertificate),
}

/// The closed original's warm link. `ingress` holds only frames which may
/// cross into recovery (see the classification in `migration::standby`):
/// term-0 traffic read after `Promote` was counted in `obsolete`, never applied.
pub struct OriginalRecoveryLink {
    pub network: crate::net::QuicClient,
    pub channel: Channel,
    pub ingress: ReceiveQueue,
    pub admission: PersonaCheck,
    pub obsolete: super::ObsoleteIngress,
}
impl OriginalRecoveryLink {
    /// Move later physical frames into `ingress` through the same filter.
    pub fn intake(&mut self) -> Result<()> {
        let session = self.channel.binding().session;
        for _ in 0..MAX_BATCH {
            let Some(event) = self.network.poll() else {
                break;
            };
            match event {
                ClientNetEvent::Reliable(bytes) => {
                    if self.obsolete.keep(session, &bytes) {
                        self.ingress.enqueue(bytes)?
                    }
                }
                ClientNetEvent::Progress(_) => {}
                _ => return Err(Error::Closed),
            }
        }
        Ok(())
    }
}

/// Owns every original native authority mutation and receipt-gated adoption.
/// Its read accessors expose no mutable host, bot, actor or transport handle.
pub struct LivePrimary {
    descriptor: Descriptor,
    actor: PrimaryActor,
    /// The standby's index-0 certificate, for the armed receipt. Term-0
    /// player endpoints are built on the armed receipt, so they keep this one
    /// after later certificates replace it in the actor.
    armed_membership: MembershipCertificate,
    network: crate::net::QuicClient,
    ingress: ReceiveQueue,
    admission: PersonaCheck,
    keys: decented_net::Keys,
    persona: crate::PeerPersona,
    presence: bool,
    authority: HostAuthority,
    bots: crate::BotCrew,
    pending: Option<StagedBatch>,
    bot_outputs: Vec<CertifiedOutput>,
    failure: Option<Error>,
    promoted: bool,
    obsolete: super::ObsoleteIngress,
    last_ms: u64,
    last_probe_ms: Option<u64>,
    /// The watch's latest sample was `Paused` ([`Self::paused`]); not a latch.
    watch_paused: bool,
    /// Pair-link frames refused as `Stale` or `Gap` and dropped ([`Self::poll`]).
    refused: u64,
    /// Runner time the pending batch was staged or last resent.
    last_sent: Option<u64>,
    clock: RunnerClock,
    /// Members the latest adopted commit retired.
    departed: Vec<u64>,
    /// Players of the committed image.
    members: Vec<u64>,
    /// Revision of the newest certificate installed on the pinned listener.
    routed_revision: u64,
    /// Members whose player link parked, with the runner-clock time of the
    /// park ([`Self::park`]).
    parked: BTreeMap<u64, u64>,
    /// The driver's game clock is at the skew budget and stopped: the soft
    /// behind pause ([`Self::behind`], [`Self::pace`]).
    behind: bool,
    /// The game time and runner time of the last commit that moved game
    /// time on.
    advanced: (u64, u64),
    /// While behind: since when commits have moved game time on with no
    /// stop of [`FREEZE_AFTER_MS`].
    flowing_since: Option<u64>,
    /// Game time [`Self::pace`] held back since the last staged batch: the
    /// next batch declares it ([`BatchTime::held_ms`]).
    held: u64,
}
impl LivePrimary {
    /// `clock` is the device's [`RunnerClock`]: every watch and framing time
    /// this runner uses is sampled from it here, never supplied by a caller.
    pub fn new(
        descriptor: Descriptor,
        bootstrap: PrimaryBootstrap,
        authority: HostAuthority,
        bots: crate::BotCrew,
        identity: decented_net::Identity,
        clock: RunnerClock,
    ) -> Result<Self> {
        descriptor.verify()?;
        let keys = identity.keys().clone();
        let persona = crate::PeerPersona {
            pubkey: identity.pubkey().to_bytes(),
            attestation: identity.attestation().map(str::to_owned),
            inbox_relays: vec![],
        };
        bootstrap
            .admission
            .check(Some(&persona))
            .map_err(|_| Error::Unauthorized)?;
        let root = &descriptor.root;
        if keys.public_key().to_bytes() != root.host
            || bootstrap.network.migration_keys(&bootstrap.admission)? != (root.host, root.standby)
        {
            return Err(Error::Unauthorized);
        }
        let initial = decented_net::migration::SessionImage::decode(
            root,
            bootstrap.primary.committed_image(),
        )?;
        bootstrap.armed.verify_initial(
            root,
            state_hash(&initial.encode(root)?)?,
            initial.logical_ms,
        )?;
        if checkpoint_batch(&authority, &bots, RunnerLayout::Mux)?.1 != initial.game {
            return Err(Error::Conflict);
        }
        // The lobby finishes only once the index-0 certificate followed
        // `Armed` over the pair link, so the finished `Primary` holds it.
        let armed_membership = bootstrap
            .primary
            .membership_certificate()
            .cloned()
            .ok_or(Error::Gap)?;
        if armed_membership.receipt != bootstrap.armed.receipt {
            return Err(Error::Conflict);
        }
        let presence = authority.presence.is_some();
        let routed_revision = armed_membership.revision;
        let members = initial.members.iter().map(|m| m.player).collect();
        let now_ms = clock.now_ms();
        let actor = PrimaryActor::new(
            descriptor.clone(),
            bootstrap.primary,
            bootstrap.channel,
            super::game_activity(&authority),
            now_ms,
        )?;
        Ok(Self {
            descriptor,
            actor,
            armed_membership,
            network: bootstrap.network,
            ingress: bootstrap.ingress,
            admission: bootstrap.admission,
            keys,
            persona,
            presence,
            authority,
            bots,
            pending: None,
            bot_outputs: vec![],
            failure: None,
            promoted: false,
            obsolete: Default::default(),
            last_ms: now_ms,
            last_probe_ms: None,
            watch_paused: false,
            refused: 0,
            last_sent: None,
            clock,
            departed: Vec::new(),
            members,
            routed_revision,
            parked: BTreeMap::new(),
            behind: false,
            advanced: (initial.logical_ms, now_ms),
            flowing_since: None,
            held: 0,
        })
    }
    pub fn root(&self) -> &decented_net::migration::Root {
        &self.descriptor.root
    }
    pub fn descriptor(&self) -> &Descriptor {
        &self.descriptor
    }
    pub fn authority(&self) -> &HostAuthority {
        &self.authority
    }
    pub fn bots(&self) -> &crate::BotCrew {
        &self.bots
    }
    pub fn primary(&self) -> &Primary {
        self.actor.primary()
    }
    pub fn sender_sequence(&self) -> SenderSequence {
        self.actor.primary().sender_sequence()
    }
    /// The newest standby-signed membership certificate this original learned
    /// over the pair link (index 0 from activation, then one per receipt). It
    /// may trail [`Self::primary`]'s receipt; see [`Self::frontier_membership`].
    pub fn membership_certificate(&self) -> Option<&MembershipCertificate> {
        self.actor.membership_certificate()
    }
    /// The standby's certificate for the armed receipt (index 0).
    pub fn armed_membership(&self) -> &MembershipCertificate {
        &self.armed_membership
    }
    /// The certificate for exactly the committed frontier. `Gap` while it
    /// trails: `Committed` has arrived but its certificate has not yet.
    pub fn frontier_membership(&self) -> Result<&MembershipCertificate> {
        self.membership_certificate()
            .filter(|certificate| &certificate.receipt == self.primary().receipt())
            .ok_or(Error::Gap)
    }
    /// Claim the one initial term-0 route for an armed human on an actual
    /// player connection, under the certificate for the current committed
    /// receipt (never an older one). A refusal concerns that peer only: it is
    /// returned, never latched, so a hostile or stale peer cannot pause the
    /// room.
    pub fn attach_player(&mut self, channel: &Channel) -> Result<PlayerQueue> {
        self.guard()?;
        self.open()?;
        let membership = self.frontier_membership()?.clone();
        self.actor.attach_player(channel, membership)
    }
    /// Members the latest adopted commit retired: a native removal departed
    /// them, or they were kept seatless one batch for an output addressed to
    /// them. Their queues are closed (`PlayerQueue::refresh` returns
    /// `Closed`). A dropped player link is not a departure: its route parks
    /// (`HostPlayerRoute::link_dropped`) and the player stays a member.
    pub fn departed(&self) -> &[u64] {
        &self.departed
    }
    /// Install a certificate this original learned
    /// ([`RuntimeEvent::Membership`]) on its pinned player listener when it
    /// changes the membership: its revision rose since the last installed.
    /// Fray then detaches every link whose key it no longer lists (the
    /// listener reports `Left`) and refuses that key's later connections.
    /// Returns whether it was installed; a certificate with an unchanged
    /// revision is skipped.
    pub fn route_membership(
        &mut self,
        network: &crate::net::QuicHost,
        certificate: &MembershipCertificate,
    ) -> Result<bool> {
        if certificate.revision <= self.routed_revision {
            return Ok(false);
        }
        network.update_player_routes(certificate.clone())?;
        self.routed_revision = certificate.revision;
        Ok(true)
    }
    /// A member's term-0 player link dropped and its route parks
    /// (`HostPlayerRoute::link_dropped` calls this). The park is stamped on
    /// this runner's clock, never a client's; a repeated call keeps the first
    /// stamp, and a player that is no longer a member is ignored. Once the
    /// player has been parked for longer than [`PARKED_DEPARTURE_MS`], the
    /// next [`Self::stage`] departs it (see there). A reconnect inside the
    /// grace would cancel this, but Twang has no term-0 reconnect: a parked
    /// player stays parked until it departs. (The armed switch parks every
    /// roster human at its pin, before any route exists; there, attaching the
    /// player's first route with [`Self::attach_route`] cancels the park.)
    pub fn park(&mut self, player: u64) {
        if self.members.contains(&player) {
            let now_ms = self.clock.now_ms();
            self.parked.entry(player).or_insert(now_ms);
        }
    }
    /// Attach a switched roster human's route on its pinned player
    /// connection `peer` and cancel the park the switch's pin gave it: the
    /// armed room's attach path, in the switch's route window and after
    /// [`super::HostSwitch::take_room`] alike. A client may re-dial up to
    /// [`super::SWITCH_JOIN_MS`] after `Switch`, past the host's route window,
    /// so the app attaches such a late connection with this, never with
    /// [`HostPlayerRoute::attach`] alone: that one leaves the player parked,
    /// and it would depart [`PARKED_DEPARTURE_MS`] after the pin while it
    /// plays. The checks are [`HostPlayerRoute::attach`]'s; Fray grants each
    /// player one initial route only, so a player whose route attached and
    /// whose link then dropped cannot attach again here, and its park stands.
    /// A refusal concerns that peer only (close it).
    pub fn attach_route(
        &mut self,
        network: &crate::net::QuicHost,
        peer: PeerKey,
        admission: &PersonaCheck,
    ) -> Result<HostPlayerRoute> {
        let route = HostPlayerRoute::attach(self, network, peer, admission)?;
        self.unpark(route.player());
        Ok(route)
    }
    /// The player's first route has attached: the park the switch gave it at
    /// the pin is cancelled. Only [`Self::attach_route`] calls this.
    fn unpark(&mut self, player: u64) {
        self.parked.remove(&player);
    }
    /// When `player`'s link parked, on this runner's clock, until it departs.
    pub fn parked_at(&self, player: u64) -> Option<u64> {
        self.parked.get(&player).copied()
    }
    /// The logical peers of the members parked for longer than
    /// [`PARKED_DEPARTURE_MS`] at `now_ms` that still hold a native seat.
    fn due_departures(&self, now_ms: u64) -> Result<Vec<PeerKey>> {
        let due: Vec<u64> = self
            .parked
            .iter()
            .filter(|(_, at)| now_ms.saturating_sub(**at) > PARKED_DEPARTURE_MS)
            .map(|(player, _)| *player)
            .collect();
        if due.is_empty() {
            return Ok(Vec::new());
        }
        let image = SessionImage::decode(self.root(), self.actor.primary().committed_image())?;
        Ok(image
            .members
            .iter()
            .filter(|m| due.contains(&m.player))
            .filter(|m| self.authority.peer_slot.contains_key(&m.logical_peer))
            .map(|m| m.logical_peer)
            .collect())
    }
    pub fn failure(&self) -> Option<&Error> {
        self.failure.as_ref()
    }
    /// Why the room is paused now, if it is. A latched fault ([`Self::failure`])
    /// pauses it for good; it is reported as itself and is never overwritten.
    /// Otherwise, until the original learns the promotion, [`BACKUP_LOST`]
    /// while the latest standby-progress sample ([`Self::poll`] or
    /// [`Self::status`]) was `Paused`: a soft pause that
    /// clears by itself at the next `Live` sample. Meanwhile the original
    /// keeps polling, probing, staging and retrying; nothing commits without
    /// the standby's receipt.
    pub fn paused(&self) -> Option<Error> {
        match &self.failure {
            Some(error) => Some(error.clone()),
            None => {
                (self.watch_paused && self.open().is_ok()).then_some(Error::Invalid(BACKUP_LOST))
            }
        }
    }
    /// The game activity the original's watch runs under, derived from the
    /// committed native state ([`super::game_activity`]).
    pub fn activity(&self) -> Activity {
        super::game_activity(&self.authority)
    }
    /// Pace the driver's game clock `now` to the skew budget, once per frame
    /// before anything uses it (the own seat's frame, the batch), in every
    /// phase and whether or not a batch waits. Returns the game time to
    /// drive this frame: `now`, capped at [`MAX_GAME_GAP_MS`] past the last
    /// commit. The driver adds the difference to its clock's shift (as its
    /// hold across the switch does), so its game-facing clock stops at the
    /// cap, then moves only as commits move the cap, and runs on
    /// continuously once they catch up: game time never runs more than
    /// 250 ms ahead of the commits and never jumps. Security time is not
    /// paced: it stays the real clock.
    ///
    /// The hold is intentional frozen time. [`Self::stage`] declares all of
    /// it taken since the previous batch in the next one
    /// ([`BatchTime::held_ms`]), so the native game/security skew check
    /// re-anchors by it instead of counting it as skew (a commit cycle over
    /// 50 ms would otherwise ratchet the room into the skew latch).
    ///
    /// A capped clock that also stopped is the soft behind pause
    /// ([`Self::behind`]).
    pub fn pace(&mut self, now: u64) -> u64 {
        let committed = self.actor.primary().receipt().logical_ms;
        let lag = now.saturating_sub(committed);
        let wall = self.clock.now_ms();
        let stopped = wall.saturating_sub(self.advanced.1) >= FREEZE_AFTER_MS;
        if lag > MAX_GAME_GAP_MS && stopped {
            self.behind = true;
            self.flowing_since = None;
        } else if self.behind {
            if lag <= MAX_GAME_GAP_MS - MAX_BATCH_LOGICAL_MS {
                self.behind = false;
            } else if stopped {
                self.flowing_since = None;
            } else if wall.saturating_sub(*self.flowing_since.get_or_insert(wall))
                >= BEHIND_CLEAR_MS
            {
                self.behind = false;
            }
            if !self.behind {
                self.flowing_since = None;
            }
        }
        let game = now.min(committed + MAX_GAME_GAP_MS);
        self.held = self.held.saturating_add(now - game);
        game
    }
    /// The soft behind pause: the driver's game clock is at the skew budget
    /// past the last commit and game time stopped: no commit moved it on
    /// for [`FREEZE_AFTER_MS`] (the clients' own freeze rule). Show the room
    /// paused while this holds. Like the [`BACKUP_LOST`] pause it is not a
    /// latch: polling, probing, retrying and staging go on (each batch at
    /// most 50 ms of game time, and nothing commits without the standby's
    /// receipt). It clears by itself once commits bring the lag down to
    /// `MAX_GAME_GAP_MS - MAX_BATCH_LOGICAL_MS`, or once they have moved game
    /// time on with no such stop for [`BEHIND_CLEAR_MS`]: a commit cycle
    /// over 50 ms keeps the clock at the budget for good, but the game runs
    /// on (slower than real time), so that is not a pause. Read through
    /// [`Self::pace`], once per frame. False once a genuine fault latched,
    /// and never reported after `Promote` closed term 0.
    pub fn behind(&self) -> bool {
        self.behind && self.failure.is_none() && self.open().is_ok()
    }
    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }
    /// Pair-link frames [`Self::poll`] dropped as refused (`Stale`/`Gap`)
    /// instead of latching.
    pub fn refused_frames(&self) -> u64 {
        self.refused
    }
    /// Valid Pulses Fray ignored because they answered a probe after its
    /// 200 ms window (`PrimaryActor::late_answers`): no refusal, no freshness.
    pub fn late_answers(&self) -> u64 {
        self.actor.late_answers()
    }
    /// Late chunks of expired pair-link transfers Fray ignored
    /// (`PrimaryActor::late_chunks`): no refusal.
    pub fn late_chunks(&self) -> u64 {
        self.actor.late_chunks()
    }
    /// Raw access to the pair link's transport, for hostile tests only (like
    /// [`super::LiveStandby::pair_network_mut`]). A frame read here never
    /// reaches the actor.
    #[doc(hidden)]
    pub fn pair_network_mut(&mut self) -> &mut crate::net::QuicClient {
        &mut self.network
    }
    /// Term-0 frames ignored after this original read the signed `Promote`.
    pub fn obsolete(&self) -> super::ObsoleteIngress {
        self.obsolete
    }
    /// Frames retained for the recovery link after promotion.
    pub fn queued_bytes(&self) -> usize {
        self.ingress.queued_bytes()
    }
    fn guard(&self) -> Result<()> {
        if self.failure.is_some() {
            return Err(Error::Closed);
        }
        self.guard_connection()
    }
    fn guard_connection(&self) -> Result<()> {
        self.actor.primary().sender_sequence().check_live()?;
        self.admission
            .check(Some(&self.persona))
            .map_err(|_| Error::Unauthorized)?;
        let root = self.root();
        if self.network.migration_keys(&self.admission)? != (root.host, root.standby) {
            return Err(Error::Unauthorized);
        }
        Ok(())
    }
    /// A closed original never stages, probes or reports activity again.
    fn open(&self) -> Result<()> {
        if self.promoted || self.actor.primary().is_closed() {
            return Err(Error::Closed);
        }
        Ok(())
    }
    fn latch<T>(&mut self, result: Result<T>) -> Result<T> {
        if let Err(error) = &result {
            if self.failure.is_none() {
                self.failure = Some(error.clone());
                self.actor.pause(error.clone());
            }
        }
        result
    }
    fn advance(&mut self, now_ms: u64) -> Result<()> {
        if now_ms < self.last_ms {
            return Err(Error::Invalid("backwards original runtime clock"));
        }
        self.last_ms = now_ms;
        Ok(())
    }
    fn services(&self) -> Services {
        Services {
            admission: Some(self.admission.clone()),
            presence: self
                .presence
                .then(|| crate::presence::signer_from_keys(&self.keys)),
        }
    }
    /// Return false while the previous batch waits for a receipt. Operations
    /// run on fresh private runners and may run twice; capture command data,
    /// never side effects outside that runner. A staged batch is only queued:
    /// [`Self::flush`] sends it at once, else the next [`Self::poll`] does.
    ///
    /// Every member parked for longer than [`PARKED_DEPARTURE_MS`] (sampled
    /// once per call) is departed in this batch, before `operation` runs, by
    /// the native kick (`HostAuthority::migration_depart`). Like any native
    /// removal of a member's seat in a batch, it commits as a departure:
    /// the player retires, the membership revision rises and the standby's
    /// next certificate no longer lists it (see [`Self::route_membership`]);
    /// a batch that also addresses the leaver keeps it seatless for that
    /// batch and the next one retires it.
    ///
    /// The batch declares the game time [`Self::pace`] held back since the
    /// previous batch: `time.held_ms` is replaced by it (drivers leave it 0),
    /// and it is used up only once this batch is staged.
    pub fn stage(
        &mut self,
        time: BatchTime,
        queues: &[&decented_net::migration::PlayerQueue],
        rtts: &BTreeMap<PeerKey, Option<u32>>,
        mut operation: impl FnMut(&mut HostAuthority, &mut crate::BotCrew) -> Result<()>,
    ) -> Result<bool> {
        let time = BatchTime {
            held_ms: self.held,
            ..time
        };
        // A batch spanning more than `MAX_BATCH_LOGICAL_MS` of game time is
        // refused before anything runs and is not latched: the driver splits
        // a hitch into back-to-back batches (`BatchTime::toward`).
        if self.failure.is_none() && self.pending.is_none() {
            super::check_batch_span(&self.authority, time)?;
        }
        let result = (|| {
            self.guard()?;
            if self.actor.primary().is_closed() {
                return Err(Error::Closed);
            }
            if self.pending.is_some() {
                return Ok(false);
            }
            let departing = self.due_departures(self.clock.now_ms())?;
            // The closed queue of a member already retired is skipped.
            let queues = queues
                .iter()
                .copied()
                .filter(|q| self.members.contains(&q.player()))
                .collect::<Vec<_>>();
            let staged = try_stage_queued_batch(
                &self.authority,
                &self.bots,
                RunnerLayout::Mux,
                self.actor.primary(),
                self.root(),
                time,
                &queues,
                None,
                &[],
                &self.bot_outputs,
                rtts,
                || {
                    self.guard()?;
                    Ok(self.services())
                },
                |host, bots| {
                    self.guard()?;
                    for peer in &departing {
                        host.migration_depart(*peer);
                    }
                    operation(host, bots)?;
                    self.guard()
                },
            )?;
            self.guard()?;
            staged.prepare_actor(&mut self.actor)?;
            self.pending = Some(staged);
            self.held = 0;
            self.last_sent = Some(self.clock.now_ms());
            Ok(true)
        })();
        self.latch(result)
    }
    /// Samples Fray's standby-progress watch and updates the soft pause
    /// ([`Self::paused`]). `Paused` is returned, never latched.
    pub fn status(&mut self) -> Result<WatchStatus> {
        let result = (|| {
            let now_ms = self.clock.now_ms();
            self.advance(now_ms)?;
            self.guard()?;
            self.watch(now_ms)
        })();
        self.latch(result)
    }
    /// One watch sample. Skipped once a fault latched, so the soft pause can
    /// never replace the real reason, and once the original learned the
    /// promotion: recovery owns the room then, and no backup is lost.
    fn watch(&mut self, now_ms: u64) -> Result<WatchStatus> {
        let status = self.actor.status(now_ms)?;
        if self.open().is_err() {
            self.watch_paused = false;
        } else if self.failure.is_none() {
            self.watch_paused = status == WatchStatus::Paused;
        }
        Ok(status)
    }
    /// Overrides the watch activity until the next adopted commit, which sets
    /// it from the committed game again ([`super::game_activity`]). Drivers
    /// need not call it.
    pub fn set_activity(&mut self, activity: Activity) -> Result<()> {
        let result = self
            .guard()
            .and_then(|()| self.open())
            .and_then(|()| self.actor.set_activity(activity));
        self.latch(result)
    }
    pub fn probe(&mut self) -> Result<()> {
        let result = (|| {
            let now_ms = self.clock.now_ms();
            self.advance(now_ms)?;
            self.guard()?;
            self.open()?;
            if self
                .last_probe_ms
                .is_some_and(|last| now_ms.saturating_sub(last) < PROBE_MIN_GAP_MS)
            {
                return Ok(());
            }
            self.actor.probe(now_ms)?;
            self.last_probe_ms = Some(now_ms);
            Ok(())
        })();
        self.latch(result)
    }
    /// Actual UTC admission is checked before every ingest, release and native
    /// adoption. Framing/watch time is sampled from the runner clock at each
    /// actor call, so native wall cost advances it within this call.
    ///
    /// A pair-link frame that Fray refuses as `Stale` or `Gap` is dropped and
    /// counted ([`Self::refused_frames`]), never latched: such a refusal
    /// records nothing and leaves the actor usable. It covers every
    /// certificate refusal of those kinds (an older or not-yet-installed
    /// receipt, an older certificate) and a duplicate receipt a retry caused.
    /// Two harmless late frames are not refusals at all: Fray ignores and
    /// counts them. A valid Pulse that answers a probe after its 200 ms
    /// window ([`Self::late_answers`]) records no freshness. A chunk of a
    /// transfer Fray's channel just discarded as expired (its chunks arrived
    /// 500 ms or more apart, say across a poll hitch;
    /// [`Self::late_chunks`]) is never assembled. That discarded transfer may
    /// have been the pending batch's receipt, so a batch that waits is resent
    /// once [`RETRY_MIN_GAP_MS`] have passed since it was staged or last
    /// resent, on any poll, refused frame or not; the standby answers an
    /// identical retry with the receipt and certificate again. A lost
    /// certificate alone is replaced by the next commit's. Every other
    /// refusal latches, and so does a replay session that the frame failed.
    ///
    /// Every poll then samples Fray's standby-progress watch
    /// ([`Self::status`]). It reports `Paused` once 200 ms of runner time
    /// pass without standby progress: a receipt whose game time advanced, or,
    /// while both sides are `Activity::Idle`, a Pulse answering a probe. The
    /// room is then paused with [`BACKUP_LOST`] ([`Self::paused`]), softly:
    /// polling, probing and the retry go on, and the pause clears once the
    /// watch reports `Live`. This covers a promotion that never arrived (a
    /// standby that promoted stops answering) as well as a lost or stalled
    /// standby. Each adopted commit sets the watch activity from the committed
    /// game ([`super::game_activity`]); Fray starts a fresh no-progress window
    /// when play resumes after an idle phase.
    ///
    /// There is no game-side stall tolerance: an original that stalls itself
    /// is covered by Fray's deferral ("a local stall is not peer silence"),
    /// which it grants only if a probe went out within 200 ms before the gap.
    /// So a driver probes on every frame, in every phase, a batch pending or
    /// not ([`Self::probe`] coalesces to Fray's 50 ms pacing). Probing stays
    /// the driver's job here: a driver that forgets it risks only a false
    /// soft pause. (The standby probes inside its own poll, since a missing
    /// probe there could cause a false takeover.)
    pub fn poll(&mut self) -> Result<Vec<RuntimeEvent>> {
        let result = (|| {
            self.advance(self.clock.now_ms())?;
            self.guard_connection()?;
            let session = self.descriptor.root.session;
            for _ in 0..MAX_BATCH {
                let Some(event) = self.network.poll() else {
                    break;
                };
                match event {
                    ClientNetEvent::Reliable(bytes) => {
                        if !self.promoted || self.obsolete.keep(session, &bytes) {
                            self.ingress.enqueue(bytes)?
                        }
                    }
                    ClientNetEvent::Progress(_) => {}
                    _ => return Err(Error::Closed),
                }
            }
            let mut events = Vec::new();
            if self.promoted {
                // The closed actor never sees later frames; they wait for
                // the recovery link (term 1) or were counted above (term 0).
                return Ok(events);
            }
            for _ in 0..MAX_BATCH {
                self.guard_connection()?;
                let current = self.clock.now_ms();
                let Some(received) = self.ingress.poll(|wire| {
                    match self.actor.receive_update(wire, current, &self.keys) {
                        // Not consumed: the frame stays queued for a later poll.
                        Err(Error::RateLimited) => Err(Error::RateLimited),
                        result => Ok(result),
                    }
                })?
                else {
                    break;
                };
                self.guard_connection()?;
                let event = match received {
                    Ok(event) => event,
                    Err(Error::Stale | Error::Gap) => {
                        self.refused += 1;
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                match event {
                    Some(PrimaryUpdate::Event(PrimaryEvent::Committed { outputs, .. })) => {
                        let staged = self.pending.take().ok_or(Error::Conflict)?;
                        let selected_views = staged.selected_views().to_vec();
                        let services = self.services();
                        let (runner, certified, controls) =
                            staged.adopt_actor(&mut self.actor, &outputs, services)?;
                        self.guard_connection()?;
                        self.authority = runner.authority;
                        self.bots = runner.bots;
                        let logical = self.actor.primary().receipt().logical_ms;
                        if logical > self.advanced.0 {
                            self.advanced = (logical, self.clock.now_ms());
                        }
                        self.actor
                            .set_activity(super::game_activity(&self.authority))?;
                        self.bot_outputs = certified.clone();
                        let image = SessionImage::decode(
                            &self.descriptor.root,
                            self.actor.primary().committed_image(),
                        )?;
                        let members: Vec<u64> = image.members.iter().map(|m| m.player).collect();
                        self.departed = std::mem::take(&mut self.members)
                            .into_iter()
                            .filter(|p| !members.contains(p))
                            .collect();
                        self.members = members;
                        let members = &self.members;
                        self.parked.retain(|player, _| members.contains(player));
                        events.push(RuntimeEvent::Committed {
                            outputs: certified,
                            controls,
                            selected_views,
                        });
                    }
                    Some(PrimaryUpdate::Event(PrimaryEvent::Promoted(promotion))) => {
                        // Close dropped the pending candidate (or validated
                        // it into the final receipt); neither is adopted here.
                        self.pending = None;
                        self.promoted = true;
                        // The term-0 room is over: the standby took over.
                        self.watch_paused = false;
                        self.obsolete.retain(session, &mut self.ingress)?;
                        events.push(RuntimeEvent::Promoted(promotion));
                        return Ok(events);
                    }
                    Some(PrimaryUpdate::Membership(certificate)) => {
                        events.push(RuntimeEvent::Membership(certificate));
                    }
                    None => {}
                }
            }
            let current = self.clock.now_ms();
            // Standby loss pauses the armed room, softly. Sampled after the
            // frames read above, so a receipt or pulse in this poll counts.
            if self.failure.is_none() {
                self.watch(current)?;
            }
            if self.failure.is_none()
                && self.pending.is_some()
                && self
                    .last_sent
                    .is_none_or(|at| current.saturating_sub(at) >= RETRY_MIN_GAP_MS)
            {
                self.actor.retry()?;
                self.last_sent = Some(current);
            }
            self.send_queued()?;
            self.advance(self.clock.now_ms())?;
            Ok(events)
        })();
        self.latch(result)
    }
    /// Send what the actor has queued for the pair link now, without waiting
    /// for the next [`Self::poll`]: the driver calls it right after
    /// [`Self::stage`] returns `Ok(true)`, so a batch leaves in the frame
    /// that staged it and its commit cycle loses no frame (at the 30 fps
    /// menu rate a frame is 33 ms of the batch's 50 ms). It is `poll`'s own
    /// send loop and reads nothing: no receipt is adopted, no watch sampled,
    /// no retry owed, so only the bytes leave earlier. They leave in queue
    /// order, each after the same connection check as in `poll`; nothing
    /// leaves once a fault latched (Fray's paused actor sends nothing) or
    /// once the original learned the promotion (as `poll` returns before
    /// sending then). A failed check latches as it would in `poll`.
    pub fn flush(&mut self) -> Result<()> {
        let result = (|| {
            self.advance(self.clock.now_ms())?;
            if self.promoted {
                return Ok(());
            }
            self.send_queued()?;
            self.advance(self.clock.now_ms())
        })();
        self.latch(result)
    }
    /// The one send path: [`Self::poll`]'s last step and [`Self::flush`].
    fn send_queued(&mut self) -> Result<()> {
        for _ in 0..MAX_BATCH {
            self.guard_connection()?;
            let current = self.clock.now_ms();
            let Some(wire) = self.actor.poll_send(current)? else {
                break;
            };
            self.network.send_reliable(wire);
        }
        Ok(())
    }
    pub fn into_recovery(self) -> Result<OriginalRecoveryLink> {
        // A real signed close is the sole authority for this handoff. A local
        // pause cannot manufacture a promotion or reset framing/journals.
        let channel = self.actor.into_recovery_channel()?;
        let mut link = OriginalRecoveryLink {
            network: self.network,
            channel,
            ingress: self.ingress,
            admission: self.admission,
            obsolete: self.obsolete,
        };
        // A fence learned outside poll still classifies queued frames.
        if !self.promoted {
            let session = link.channel.binding().session;
            link.obsolete.retain(session, &mut link.ingress)?;
        }
        Ok(link)
    }
}
