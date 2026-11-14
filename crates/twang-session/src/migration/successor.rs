//! The promoted standby's side of remote-survivor recovery (takeover steps
//! 2 to 6). Every roster client keeps a prepared `ControlPlayer` link to the
//! standby's passive listener while the room is armed. On promotion the
//! standby announces the signed `Promote` on each such link (its last
//! old-term frame) and runs Fray's `Recovery` over them at frozen time C:
//! a resume challenge bound to that connection's TLS exporter, the client's
//! retained-journal proof, committed replay, sealed input rounds, absent
//! departures after the drain, then the final `RecoveryBarrier` cut with each
//! survivor's bounded clock correction, and `Resume`.
//!
//! Twang's restored bots are Fray members with retained journals, so the
//! driver also retains their cuts, installs their replay (`recover_bots`)
//! and seals their input tails, as the own seat does. A peer's frame never
//! fails recovery: a link whose frame is refused is closed and counted.
//!
//! The same room code is served again by [`start_resume_host`]. That listener
//! stays closed: an ordinary join and a stranger are refused, and a roster
//! key only authenticates. Survivors recover over their prepared links, not
//! over a fresh join.
//!
//! After `Resume`, [`SurvivorLinks::into_successor`] attaches each survivor's
//! recovered link (Fray's one-use warm attachment) and returns
//! [`LiveSuccessor`]: the single unprotected authority, committing through
//! Fray's `SuccessorActor` with no standby. A fresh connection after `Resume`
//! is refused: the room is closed mid-match. Only a survivor whose link
//! dropped may come back, on the resume host's session-bound `Player` role
//! through Fray's reconnect challenge; one that stays away past
//! [`RECONNECT_GRACE_MS`] departs by Twang's native rules.
use super::standby::OwnSeat;
use super::*;
use crate::transport::{HostNetEvent, HostTransport};
use decented_net::migration::SessionMember;
use decented_net::migration::{
    CertifiedOutput, DeliveryJournal, IntentJournal, PlayerInbox, PlayerQueue, PrimaryEvent,
    SessionImage,
};
use decented_net::migration::{
    Channel, Delivery, Descriptor, LinkRole, PacketKind, PlayerControl, Promotion, ReceiveQueue,
    Recovery, RecoveryBarrier, RecoveryCut, RecoveryPhase, RecoveryReady, Resume, ResumeChallenge,
    ResumeProof, Root, SuccessorActor, MAX_BATCH,
};
use std::collections::BTreeMap;

/// Serve the room's existing code as the certified successor: Fray's
/// `resume_host` with the pinned descriptor and the signed promotion. Normal
/// admission stays closed mid-match.
pub fn start_resume_host(
    cfg: &decented_net::NetConfig,
    identity: &decented_net::Identity,
    room: &str,
    code: &str,
    descriptor: Descriptor,
    promotion: Promotion,
) -> Result<crate::net::QuicHost> {
    if identity.pubkey().to_bytes() != descriptor.root.standby {
        return Err(Error::Unauthorized);
    }
    let handle = decented_net::resume_host(
        cfg,
        identity,
        decented_net::RoomInfo {
            name: room.into(),
            max_players: decented_net::MAX_PLAYERS,
        },
        code,
        descriptor,
        promotion,
    )
    .map_err(|_| Error::Invalid("resume host"))?;
    Ok(crate::net::QuicHost::new(handle))
}

/// One survivor's prepared link, now in term 1.
struct Route {
    peer: PeerKey,
    channel: Channel,
    ingress: ReceiveQueue,
    challenged: bool,
    accepted: bool,
    round: bool,
    /// Highest replayed reliable output sequence framed to this link.
    framed: u64,
    cut: Option<RecoveryCut>,
    /// The link's control inbox, made at its final cut, for the one-use warm
    /// attachment after `Resume`.
    inbox: Option<PlayerInbox>,
}

/// The promoted standby's roster links during recovery. Each link is bound to
/// one roster player by the key its connection authenticated; a resume proof
/// is accepted only for the challenge issued on the connection it arrived on.
pub struct SurvivorLinks {
    root: Root,
    promotion: Promotion,
    network: crate::net::QuicHost,
    original: PeerKey,
    admission: PersonaCheck,
    /// Prepared roster links the standby framed in term 0.
    prepared: BTreeMap<PeerKey, Channel>,
    /// The keyed members at C: a roster key that departed before is not one.
    members_at_c: Vec<[u8; 32]>,
    routes: BTreeMap<u64, Route>,
    challenges: BTreeMap<u64, ResumeChallenge>,
    proofs: BTreeMap<u64, Vec<u8>>,
    own_retained: bool,
    own_sealed: bool,
    /// Whether the device's own seat is a member at C (decided at the first
    /// [`Self::drive`]).
    own_seated: Option<bool>,
    /// The own seat's session events from outputs replayed at C, until
    /// [`Self::take_own_events`].
    own_events: Vec<crate::SessionEvent>,
    /// Receipt index after the last `recover_bots` run.
    bots_at: Option<u64>,
    /// Proofs, controls and links refused without harming the room.
    pub refused: usize,
    /// Frames and events from peers with no survivor link.
    pub unrouted: usize,
    last_refusal: Option<Error>,
}
impl SurvivorLinks {
    /// Take the promoted standby's link apart and open every carried prepared
    /// roster link, announcing the signed `Promote` on each.
    pub fn open(link: super::StandbyRecoveryLink) -> Result<(Self, Recovery)> {
        let (recovery, network, original, admission, events, prepared) = link.into_survivor_parts();
        let members_at_c = SessionImage::decode(recovery.root(), recovery.sequencer().image())?
            .members
            .iter()
            .filter_map(|m| m.key)
            .collect();
        let mut links = Self {
            root: recovery.root().clone(),
            promotion: recovery.promotion().clone(),
            network,
            original,
            admission,
            prepared,
            members_at_c,
            routes: BTreeMap::new(),
            challenges: BTreeMap::new(),
            proofs: BTreeMap::new(),
            own_retained: false,
            own_sealed: false,
            own_seated: None,
            own_events: Vec::new(),
            bots_at: None,
            refused: 0,
            unrouted: 0,
            last_refusal: None,
        };
        for event in events {
            links.route(event);
        }
        Ok((links, recovery))
    }
    /// The own seat's session events from the outputs [`Self::drive`] has
    /// replayed to it since the last call, oldest first. Each replayed output
    /// is applied once (the delivery journal skips a duplicate), so each event
    /// is handed out once.
    pub fn take_own_events(&mut self) -> Vec<crate::SessionEvent> {
        std::mem::take(&mut self.own_events)
    }
    /// Why the most recent proof, control or cut was refused, if any.
    pub fn last_refusal(&self) -> Option<&Error> {
        self.last_refusal.as_ref()
    }
    /// Players with a prepared link.
    pub fn players(&self) -> impl Iterator<Item = u64> + '_ {
        self.routes.keys().copied()
    }
    /// Whether this player's resume proof was accepted on its own link.
    pub fn accepted(&self, player: u64) -> bool {
        self.routes.get(&player).is_some_and(|r| r.accepted)
    }
    /// The challenge issued on this player's link.
    pub fn challenge_of(&self, player: u64) -> Option<&ResumeChallenge> {
        self.challenges.get(&player)
    }
    /// The exact proof bytes accepted for this player.
    pub fn proof_of(&self, player: u64) -> Option<&[u8]> {
        self.proofs.get(&player).map(Vec::as_slice)
    }
    /// This player's link: (connection id, TLS exporter, authenticated key).
    pub fn link_of(&self, player: u64) -> Option<(u64, [u8; 32], [u8; 32])> {
        self.routes
            .get(&player)
            .map(|r| (u64::from(r.peer), r.channel.tls(), r.channel.remote_key()))
    }
    /// Route one listener event. Nothing a peer sends fails recovery: a
    /// frame its link's ingress refuses closes that link (counted, no ban).
    fn route(&mut self, event: HostNetEvent) {
        match event {
            HostNetEvent::Joined { peer, .. } => self.join(peer),
            HostNetEvent::Left { peer } => {
                self.routes.retain(|_, r| r.peer != peer);
            }
            HostNetEvent::Reliable { peer, bytes } => {
                let routed = self
                    .routes
                    .iter_mut()
                    .find(|(_, r)| r.peer == peer)
                    .map(|(&player, route)| (player, route.ingress.enqueue(bytes).is_ok()));
                match routed {
                    Some((_, true)) => {}
                    Some((player, false)) => self.close(player),
                    None => self.unrouted += 1,
                }
            }
            HostNetEvent::Lossy { .. } => self.unrouted += 1,
        }
    }
    fn close(&mut self, player: u64) {
        if let Some(route) = self.routes.remove(&player) {
            self.refused += 1;
            self.network.disconnect(route.peer);
        }
    }
    /// A prepared roster link: an admitted `ControlPlayer` connection whose
    /// authenticated key is a roster member other than the pair. A second
    /// link for a routed player never evicts the first.
    /// The game's own admission (persona and attestation) runs first, on the
    /// actual Identify metadata, before the link's one-shot framing.
    fn join(&mut self, peer: PeerKey) {
        if peer == self.original {
            self.unrouted += 1;
            return;
        }
        let refuse = |links: &mut Self| {
            links.unrouted += 1;
            links.network.disconnect(peer);
        };
        let channel = match self.prepared.remove(&peer) {
            Some(channel) => Ok(channel),
            None => self.network.migration_channel(peer, &self.admission),
        };
        let Ok(mut channel) = channel else {
            return refuse(self);
        };
        let key = channel.remote_key();
        let player = self
            .root
            .members
            .iter()
            .find(|m| m.key == Some(key))
            .map(|m| m.player);
        let Some(player) = player else {
            return refuse(self);
        };
        if channel.binding().client != LinkRole::ControlPlayer
            || channel.binding().term != 0
            || key == self.root.host
            || key == self.root.standby
            || self.routes.contains_key(&player)
            || !self.members_at_c.contains(&key)
        {
            return refuse(self);
        }
        if channel.promote_and_announce(&self.promotion).is_err() {
            return refuse(self);
        }
        self.routes.insert(
            player,
            Route {
                peer,
                channel,
                ingress: ReceiveQueue::default(),
                challenged: false,
                accepted: false,
                round: false,
                framed: 0,
                cut: None,
                inbox: None,
            },
        );
    }
    fn intake(&mut self) {
        for _ in 0..MAX_BATCH {
            let Some(event) = self.network.poll() else {
                break;
            };
            self.route(event);
        }
    }
    /// Send every link's queued frames. A link whose send path fails is
    /// closed and counted; that survivor then misses its deadline.
    pub fn flush(&mut self, now_ms: u64) -> Result<()> {
        let mut failed = Vec::new();
        for (&player, route) in &mut self.routes {
            for _ in 0..MAX_BATCH {
                match route.channel.poll_send(now_ms) {
                    Ok(Some(wire)) => self.network.send_reliable(route.peer, wire),
                    Ok(None) => break,
                    Err(_) => {
                        failed.push(player);
                        break;
                    }
                }
            }
        }
        for player in failed {
            self.close(player);
        }
        Ok(())
    }
    /// Reassembled control records, per player, in arrival order. A link
    /// that sends an invalid frame is closed (no ban) and counted.
    fn controls(&mut self, now_ms: u64) -> Vec<(u64, Vec<u8>)> {
        let mut out = Vec::new();
        let mut closed = Vec::new();
        for (&player, route) in &mut self.routes {
            for _ in 0..MAX_BATCH {
                let channel = &mut route.channel;
                match route.ingress.poll(|wire| channel.receive(wire, now_ms)) {
                    Ok(None) => break,
                    Ok(Some(None)) => {}
                    Ok(Some(Some((PacketKind::Control, _, bytes)))) => out.push((player, bytes)),
                    Ok(Some(Some(_))) | Err(_) => {
                        closed.push(player);
                        break;
                    }
                }
            }
        }
        for player in closed {
            self.close(player);
        }
        out
    }
    /// Count a refusal; a refusal that failed recovery itself propagates.
    fn refuse(&mut self, recovery: &Recovery, error: Error) -> Result<()> {
        if recovery.phase() == RecoveryPhase::Failed {
            return Err(error);
        }
        self.refused += 1;
        self.last_refusal = Some(error);
        Ok(())
    }
    /// Offer a resume proof that arrived on `arrived_on`'s link. It is checked
    /// against the challenge issued on that connection and its TLS exporter.
    pub fn offer_proof(
        &mut self,
        recovery: &mut Recovery,
        arrived_on: u64,
        bytes: &[u8],
        keys: &decented_net::Keys,
        now_ms: u64,
    ) -> Result<bool> {
        let Some(route) = self.routes.get(&arrived_on) else {
            self.refused += 1;
            return Ok(false);
        };
        let (connection, tls) = (u64::from(route.peer), route.channel.tls());
        let membership = recovery.sequencer().membership_certificate(keys)?;
        let accepted = ResumeProof::decode_with_certificate(&self.root, &membership, bytes)
            .and_then(|proof| {
                recovery.accept(connection, tls, &proof, now_ms)?;
                Ok(proof.player)
            });
        match accepted {
            Ok(player) if player == arrived_on => {
                self.routes.get_mut(&player).ok_or(Error::Closed)?.accepted = true;
                self.proofs.insert(player, bytes.to_vec());
                Ok(true)
            }
            // Unreachable: Fray binds the proof's player to the challenge's.
            // Counted as a refusal; it never fails the step.
            Ok(_) => {
                self.refused += 1;
                self.last_refusal = Some(Error::Unauthorized);
                Ok(false)
            }
            Err(error) => {
                self.refuse(recovery, error)?;
                Ok(false)
            }
        }
    }
    fn deliver_controls(
        &mut self,
        recovery: &mut Recovery,
        keys: &decented_net::Keys,
        now_ms: u64,
    ) -> Result<()> {
        for (player, bytes) in self.controls(now_ms) {
            if recovery.phase() == RecoveryPhase::Collecting {
                self.offer_proof(recovery, player, &bytes, keys, now_ms)?;
                continue;
            }
            let Some(route) = self.routes.get(&player) else {
                continue;
            };
            let tls = route.channel.tls();
            let result = PlayerControl::decode(&self.root, &bytes).and_then(|record| {
                if record.player != player {
                    return Err(Error::Unauthorized);
                }
                recovery.accept_player_control(&record, tls, now_ms)
            });
            if let Err(error) = result {
                self.refuse(recovery, error)?;
            }
        }
        Ok(())
    }
    /// Frame each survivor's committed reliable replay above what was framed.
    fn replay(&mut self, recovery: &Recovery) -> Result<()> {
        let context = self.root.context()?;
        for record in recovery.replay()? {
            if record.output.delivery != Delivery::Reliable {
                continue;
            }
            let Some(route) = self.routes.get_mut(&record.output.recipient) else {
                continue;
            };
            if !route.accepted || record.output.sequence <= route.framed {
                continue;
            }
            route
                .channel
                .enqueue(PacketKind::Output, &record.encode(&context)?)?;
            route.framed = record.output.sequence;
        }
        Ok(())
    }
    fn begin_round(&mut self, recovery: &mut Recovery) -> Result<bool> {
        match recovery.begin_round() {
            Ok(()) => {
                for route in self.routes.values_mut() {
                    route.round = false;
                }
                self.own_sealed = false;
                Ok(true)
            }
            Err(Error::Gap) => Ok(false),
            Err(error) => Err(error),
        }
    }
    /// One step of frozen recovery at C, in order: collect proofs
    /// on prepared links and the own seat's cut (sealing the cohort after all
    /// answer or 250 ms), commit the security boundary, replay and ACK
    /// committed outputs, seal each survivor's input round and drain it, and
    /// only then depart absent players. Returns the phase reached.
    ///
    /// `own` is the device's own seat. A seat whose term-0 link parked is
    /// still a member at C and still local to this device (it kept its
    /// client and journals), so it is retained, replayed and sealed like any
    /// other: passing `None` for it is refused here, before recovery is
    /// touched (Fray would fail recovery for its missing local state). Only
    /// a seat that actually departed (no longer a member at C), or none at
    /// all, promotes seatless; an `OwnSeat` passed for it is not used. A seat
    /// C kept seatless (its departure batch addressed it) is still a member
    /// at C, so it is driven here too; the successor's first live batch then
    /// retires it and drops the `OwnSeat`, and the device hosts seatless.
    pub fn drive<S: Fn() -> Services>(
        &mut self,
        recovery: &mut Recovery,
        own: Option<&mut OwnSeat>,
        keys: &decented_net::Keys,
        local_ms: u64,
        now_ms: u64,
        svc: &S,
    ) -> Result<RecoveryPhase> {
        let seated = match self.own_seated {
            Some(seated) => seated,
            None => {
                let image = SessionImage::decode(&self.root, recovery.sequencer().image())?;
                let seated = image
                    .members
                    .iter()
                    .any(|m| m.key == Some(self.root.standby));
                self.own_seated = Some(seated);
                seated
            }
        };
        if seated && own.is_none() {
            return Err(Error::Invalid(
                "own seat is a member at C: pass its OwnSeat",
            ));
        }
        let mut own = own.filter(|_| seated);
        self.intake();
        recovery.poll(now_ms)?;
        match recovery.phase() {
            RecoveryPhase::Collecting => {
                for (&player, route) in &mut self.routes {
                    if route.challenged {
                        continue;
                    }
                    route.challenged = true;
                    match recovery.challenge(
                        u64::from(route.peer),
                        route.channel.tls(),
                        player,
                        route.channel.remote_key(),
                        keys,
                        now_ms,
                    ) {
                        Ok(challenge) => {
                            route
                                .channel
                                .enqueue(PacketKind::Control, &challenge.encode(&self.root)?)?;
                            self.challenges.insert(player, challenge);
                        }
                        Err(_) => self.refused += 1,
                    }
                }
                if !self.own_retained {
                    let runner = committed_runner(&self.root, recovery.sequencer().image(), svc())?;
                    for (player, applied, tail) in runner.bots.migration_cuts()? {
                        recovery.retain_local(player, applied, tail, now_ms)?;
                    }
                    if let Some(own) = own.as_deref() {
                        own.retain(recovery, now_ms)?;
                    }
                    self.own_retained = true;
                }
                self.deliver_controls(recovery, keys, now_ms)?;
                recovery.seal(now_ms)?;
            }
            RecoveryPhase::Security => {
                recover_security(recovery, keys, now_ms, svc)?;
            }
            RecoveryPhase::Replay | RecoveryPhase::Draining => {
                self.deliver_controls(recovery, keys, now_ms)?;
                let records = recovery.replay()?;
                if let Some(own) = own.as_deref_mut() {
                    self.own_events
                        .extend(own.replay(recovery, keys, local_ms, &records)?.events);
                }
                if self.bots_at != Some(recovery.sequencer().receipt().index) {
                    recover_bots(recovery, keys, now_ms, &records, svc)?;
                    self.bots_at = Some(recovery.sequencer().receipt().index);
                }
                self.replay(recovery)?;
                recovery.commit_delivery_acks(keys)?;
                let next = if recovery.phase() == RecoveryPhase::Draining {
                    match recovery.next_input() {
                        Ok(next) => next.is_some(),
                        Err(Error::Gap) => return self.finish_step(recovery, now_ms),
                        Err(error) => return Err(error),
                    }
                } else {
                    false
                };
                if next {
                    recover_next(recovery, keys, now_ms, svc)?;
                } else {
                    self.begin_round(recovery)?;
                }
            }
            RecoveryPhase::AwaitCuts => {
                for (&player, route) in &mut self.routes {
                    if !route.accepted || route.round {
                        continue;
                    }
                    let request =
                        recovery.issue_input_round(player, route.channel.tls(), keys, now_ms)?;
                    route.channel.enqueue(
                        PacketKind::Control,
                        &request.encode(&self.root, &self.promotion)?,
                    )?;
                    route.round = true;
                }
                if !self.own_sealed {
                    let runner = committed_runner(&self.root, recovery.sequencer().image(), svc())?;
                    for (player, _, tail) in runner.bots.migration_cuts()? {
                        recovery.seal_inputs(player, tail)?;
                        for (sequence, bytes) in runner.bots.migration_pending(player)? {
                            recovery.supply(player, sequence, bytes)?;
                        }
                    }
                    #[expect(clippy::needless_option_as_deref, reason = "Retain the explicit reviewed reborrow at the migration boundary.")]
                    if let Some(own) = own.as_deref_mut() {
                        own.seal(recovery)?;
                    }
                    self.own_sealed = true;
                }
                self.deliver_controls(recovery, keys, now_ms)?;
            }
            RecoveryPhase::Departures => {
                recover_departures(recovery, keys, now_ms, svc)?;
            }
            RecoveryPhase::Ready | RecoveryPhase::Failed => {}
        }
        self.finish_step(recovery, now_ms)
    }
    fn finish_step(&mut self, recovery: &Recovery, now_ms: u64) -> Result<RecoveryPhase> {
        self.flush(now_ms)?;
        Ok(recovery.phase())
    }
    /// Enter the final barrier (causal recovery is `Ready`), confirm each
    /// restored bot's final journals with no clock correction (bots run on
    /// the authority's logical clock, held at C), and send each accepted
    /// survivor its signed final cut on its own link.
    pub fn barrier<S: Fn() -> Services>(
        &mut self,
        recovery: Recovery,
        keys: &decented_net::Keys,
        now_ms: u64,
        svc: &S,
    ) -> Result<RecoveryBarrier> {
        let runner = committed_runner(&self.root, recovery.sequencer().image(), svc())?;
        let mut barrier = RecoveryBarrier::new(recovery, keys, now_ms)?;
        for (player, _, _) in runner.bots.migration_cuts()? {
            let (delivery, intents) = runner.bots.migration_journals(player)?;
            barrier.retain_local(player, &delivery, &intents, 0, now_ms)?;
        }
        for (&player, route) in &mut self.routes {
            if !route.accepted {
                continue;
            }
            let cut = barrier.issue(player, route.channel.tls(), keys, now_ms)?;
            route.channel.enqueue(
                PacketKind::Control,
                &cut.encode(&self.root, &self.promotion)?,
            )?;
            route.inbox = Some(PlayerInbox::new(&route.channel, cut.membership.clone())?);
            route.cut = Some(cut);
        }
        self.flush(now_ms)?;
        Ok(barrier)
    }
    /// Accept each survivor's `RecoveryReady` (its final journals and clock
    /// correction) on its own link. True once every member is confirmed.
    pub fn drive_barrier(&mut self, barrier: &mut RecoveryBarrier, now_ms: u64) -> Result<bool> {
        self.intake();
        for (player, bytes) in self.controls(now_ms) {
            let Some(route) = self.routes.get(&player) else {
                continue;
            };
            let Some(cut) = route.cut.as_ref() else {
                self.refused += 1;
                continue;
            };
            let tls = route.channel.tls();
            let result = RecoveryReady::decode(&self.root, &self.promotion, cut, &bytes)
                .and_then(|ready| barrier.accept(&ready, tls, now_ms));
            if result.is_err() {
                self.refused += 1;
            }
        }
        self.flush(now_ms)?;
        Ok(barrier.is_ready())
    }
    /// Commit nothing new: sign `Resume` over the confirmed cuts and send it
    /// on every survivor link. [`Self::into_successor`] then runs the match.
    pub fn resume(
        &mut self,
        barrier: RecoveryBarrier,
        keys: &decented_net::Keys,
        now_ms: u64,
    ) -> Result<(SuccessorActor, Resume)> {
        let (successor, _, resume) = barrier.finish(keys, now_ms)?;
        let bytes = resume.encode(&self.root, &self.promotion)?;
        for route in self.routes.values_mut() {
            if route.accepted {
                route.channel.enqueue(PacketKind::Control, &bytes)?;
            }
        }
        self.flush(now_ms)?;
        Ok((successor, resume))
    }
}

/// Runtime services for the successor: the game's admission and, when the
/// room uses presence, the standby key's own signer.
fn successor_services(
    admission: &PersonaCheck,
    keys: &decented_net::Keys,
    presence: bool,
) -> Services {
    Services {
        admission: Some(admission.clone()),
        presence: presence.then(|| crate::presence::signer_from_keys(keys)),
    }
}

/// How long the successor holds a dropped survivor's seat for a reconnect,
/// in security (real monotonic) time from the first batch staged while it
/// was away. Its client ends its own session after [`FREEZE_AFTER_MS`] plus
/// [`SESSION_LOST_AFTER_MS`] without committed progress, so after this no
/// one can come back for the seat: it departs by Twang's native rules (in a
/// match the host-player is eliminated and its balls retired and rerouted),
/// its watermark retires and Fray prunes its outbox records.
pub const RECONNECT_GRACE_MS: u64 = FREEZE_AFTER_MS + SESSION_LOST_AFTER_MS;
/// How long a challenged reconnect may take to prove its journals before
/// the successor closes that connection. The client answers on receipt, so
/// this is many round trips; it is well inside [`RECONNECT_GRACE_MS`], so a
/// survivor whose first reconnect hung can still retry before it departs.
/// Fray's challenge itself stays valid for 5 s; this only closes the link.
pub const RECONNECT_PROOF_MS: u64 = 1000;

/// One survivor's recovered link under the successor.
struct SuccessorRoute {
    peer: Option<PeerKey>,
    /// The peer is on the resume host (a reconnect after `Resume`), not on
    /// the standby listener that carried the prepared link.
    resumed_link: bool,
    /// A reconnect challenge went out; the next control must be the proof.
    challenged: bool,
    /// Poll time by which the challenged connection must prove its journals
    /// (see [`RECONNECT_PROOF_MS`]).
    proof_due: u64,
    /// Security time of the first batch staged while the survivor had no
    /// proven link (dropped, or challenged and not yet proven).
    away_since: Option<u64>,
    channel: Channel,
    ingress: ReceiveQueue,
    queue: PlayerQueue,
    /// A verified control the queue could not take yet (capacity), offered
    /// again first on the next poll.
    parked: Option<Vec<u8>>,
    /// The newest lossy view number this queue accepted.
    newest_view: u64,
}

/// The promoted device's own seat, now local to the authority.
struct OwnLocal {
    player: u64,
    client: crate::client::ClientSession,
    delivery: DeliveryJournal,
    intents: IntentJournal,
    views: Vec<(u64, Vec<u8>)>,
    next_view: u64,
    inbox: std::collections::VecDeque<CertifiedOutput>,
    /// Session events of outputs a failed frame had already applied: they
    /// are not applied again, so the next frame surfaces them first.
    kept_events: Vec<crate::SessionEvent>,
}
/// Most own-seat records waiting for the client: every reliable output the
/// room can retain unacknowledged, plus one window of lossy views.
pub const MAX_OWN_INBOX: usize =
    decented_net::migration::MAX_OUTBOX_RECORDS + decented_net::migration::MAX_LOSSY_VIEWS;
/// Keep a new own-seat view, numbered after `next`, dropping the oldest past
/// Fray's `MAX_LOSSY_VIEWS` (as a remote player's `PlayerQueue` does).
fn push_own_view(views: &mut Vec<(u64, Vec<u8>)>, next: &mut u64, view: Vec<u8>) {
    *next += 1;
    views.push((*next, view));
    if views.len() > decented_net::migration::MAX_LOSSY_VIEWS {
        views.remove(0);
    }
}
/// Queue a committed output for the own client. Past [`MAX_OWN_INBOX`] the
/// oldest lossy record is dropped; with none to drop the own seat is stuck,
/// which is refused (the successor latches) rather than grown.
fn push_own_inbox(
    inbox: &mut std::collections::VecDeque<CertifiedOutput>,
    output: CertifiedOutput,
) -> Result<()> {
    if inbox.len() >= MAX_OWN_INBOX {
        let lossy = inbox
            .iter()
            .position(|r| r.output.delivery == Delivery::Lossy)
            .ok_or(Error::Bounds)?;
        inbox.remove(lossy);
    }
    inbox.push_back(output);
    Ok(())
}
impl OwnLocal {
    fn push_view(&mut self, view: Vec<u8>) {
        push_own_view(&mut self.views, &mut self.next_view, view);
    }
    fn push_inbox(&mut self, output: CertifiedOutput) -> Result<()> {
        push_own_inbox(&mut self.inbox, output)
    }
}

/// What one own-seat frame did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OwnFrame {
    /// Certified outputs applied (reliable once per sequence, plus views).
    pub applied: usize,
    pub views: usize,
    pub intents: u64,
    /// The newest receipt index among the applied outputs.
    pub newest_receipt: Option<u64>,
    /// The seat's session events from the applied outputs and its own
    /// frame, after those a failed frame kept (see
    /// [`LiveSuccessor::own_frame`]).
    pub events: Vec<crate::SessionEvent>,
}

/// What one successor commit published.
#[derive(Clone, Debug, Default)]
pub struct SuccessorCommit {
    pub index: u64,
    /// Certified outputs framed to survivors' recovered links.
    pub framed: usize,
    /// Certified outputs queued for the own seat's client.
    pub own: usize,
    /// Survivors this commit sent no output, which got the successor's
    /// signed membership certificate at the installed receipt instead.
    pub certified: usize,
    /// Every certified output of this commit.
    pub outputs: Vec<CertifiedOutput>,
    /// Survivors this commit departed (away past [`RECONNECT_GRACE_MS`]):
    /// their watermarks retired and their routes are gone.
    pub departed: Vec<u64>,
    /// Survivors whose own native `Leave` this commit applied: they left
    /// the roster and their routes are gone. Not counted as departed.
    pub left: Vec<u64>,
    /// Transport and UI controls of the adopted batch, for the caller.
    pub controls: Vec<Effect>,
    /// Views (player, number) the adopted batch used.
    pub selected_views: Vec<(u64, u64)>,
}

/// Successor ingress refused without harming the room.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SuccessorIngress {
    /// New connections on the standby listener or the resume host: the room
    /// is closed mid-match, and a fresh connection has no route. Only a
    /// survivor whose link dropped is challenged to reconnect.
    pub refused_joins: usize,
    /// Survivors that reconnected after `Resume` with a fresh proof of their
    /// retained journals.
    pub reconnected: usize,
    /// Survivors departed after [`RECONNECT_GRACE_MS`] away.
    pub departed: usize,
    /// Survivors whose own native `Leave` removed them from the roster.
    pub left: usize,
    /// Unproven reconnect connections replaced by the same survivor's
    /// fresh connection (see `reconnect_peer`).
    pub replaced_challenges: usize,
    /// Unproven reconnect connections closed at [`RECONNECT_PROOF_MS`].
    pub expired_challenges: usize,
    pub refused_frames: usize,
    pub accepted_controls: usize,
    pub parked_controls: usize,
    pub dropped_routes: usize,
}

/// The single unprotected authority after `Resume`, the Twang counterpart of
/// [`super::LivePrimary`] with no standby: Fray's `SuccessorActor` is its own
/// sequencer. Every batch (humans, the own seat and the restored crew bots)
/// is staged privately and prepared, then committed (fresh native restore
/// validation, then the signed install) and only then adopted; its certified
/// outputs then go to the survivors' recovered links and to the own seat's
/// client. There is no standby and no second takeover: if this device stops,
/// clients freeze and their sessions end.
pub struct LiveSuccessor {
    root: Root,
    actor: SuccessorActor,
    keys: decented_net::Keys,
    admission: PersonaCheck,
    presence: bool,
    network: crate::net::QuicHost,
    resume_host: Option<crate::net::QuicHost>,
    authority: HostAuthority,
    bots: crate::BotCrew,
    layout: RunnerLayout,
    bot_outputs: Vec<CertifiedOutput>,
    routes: BTreeMap<u64, SuccessorRoute>,
    own: Option<OwnLocal>,
    pending: Option<StagedBatch>,
    /// The grace departures the pending batch carries.
    pending_departures: Vec<u64>,
    /// The installed image's seatless members, for `validate_candidate_cached`.
    seatless: SeatlessCache,
    failure: Option<Error>,
    ingress: SuccessorIngress,
    /// Frames and own-seat records published, in total (outputs and idle
    /// certificates). Only `commit` adds to it.
    published: u64,
}
impl SurvivorLinks {
    /// After [`Self::resume`]: attach each survivor's recovered link to the
    /// successor (Fray's one-use warm attachment, bound to the TLS exporter
    /// of its accepted final cut) and own the match. `own` is the promoted
    /// device's seat after its `resumed`; `resume_host` serves the same code.
    /// A link with no accepted cut is closed.
    pub fn into_successor(
        self,
        mut actor: SuccessorActor,
        own: Option<OwnSeat>,
        resume_host: Option<crate::net::QuicHost>,
        keys: decented_net::Keys,
    ) -> Result<LiveSuccessor> {
        if keys.public_key().to_bytes() != self.root.standby {
            return Err(Error::Unauthorized);
        }
        // The checkpoint binds whether the room runs presence; the services
        // must match it, so the signer is supplied exactly when it does.
        let (runner, presence) = match committed_runner(
            &self.root,
            actor.image(),
            successor_services(&self.admission, &keys, true),
        ) {
            Ok(runner) => (runner, true),
            Err(_) => (
                committed_runner(
                    &self.root,
                    actor.image(),
                    successor_services(&self.admission, &keys, false),
                )?,
                false,
            ),
        };
        let mut routes = BTreeMap::new();
        let mut network = self.network;
        for (player, mut route) in self.routes {
            if !route.accepted || route.cut.is_none() {
                network.disconnect(route.peer);
                continue;
            }
            let queue = actor.attach_warm_player(&route.channel, &mut route.inbox, &keys)?;
            routes.insert(
                player,
                SuccessorRoute {
                    peer: Some(route.peer),
                    resumed_link: false,
                    challenged: false,
                    proof_due: 0,
                    away_since: None,
                    channel: route.channel,
                    ingress: route.ingress,
                    queue,
                    parked: None,
                    newest_view: 0,
                },
            );
        }
        let own = own.map(OwnSeat::into_parts).transpose()?;
        let own = own.map(|(player, client, delivery, intents)| OwnLocal {
            player,
            client,
            delivery,
            intents,
            views: Vec::new(),
            next_view: 0,
            inbox: Default::default(),
            kept_events: Vec::new(),
        });
        Ok(LiveSuccessor {
            root: self.root,
            actor,
            keys,
            admission: self.admission,
            presence,
            network,
            resume_host,
            authority: runner.authority,
            bots: runner.bots,
            layout: runner.layout,
            bot_outputs: Vec::new(),
            routes,
            own,
            pending: None,
            pending_departures: Vec::new(),
            seatless: SeatlessCache::default(),
            failure: None,
            ingress: SuccessorIngress::default(),
            published: 0,
        })
    }
}
impl LiveSuccessor {
    /// Always false: after the one takeover there is no standby, and this
    /// type has no promotion or standby path.
    pub fn protected(&self) -> bool {
        false
    }
    /// The last adopted (committed) authority.
    pub fn authority(&self) -> &HostAuthority {
        &self.authority
    }
    pub fn bots(&self) -> &crate::BotCrew {
        &self.bots
    }
    pub fn primary(&self) -> &decented_net::migration::Primary {
        self.actor.primary()
    }
    pub fn receipt(&self) -> &decented_net::migration::Receipt {
        self.actor.receipt()
    }
    pub fn image(&self) -> &[u8] {
        self.actor.image()
    }
    pub fn failure(&self) -> Option<&Error> {
        self.failure.as_ref().or(self.actor.failure())
    }
    pub fn ingress(&self) -> SuccessorIngress {
        self.ingress
    }
    /// Outputs and idle certificates published so far (survivor frames
    /// plus own-seat records). Unchanged by `stage`.
    pub fn published(&self) -> u64 {
        self.published
    }
    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }
    pub fn players(&self) -> impl Iterator<Item = u64> + '_ {
        self.routes.keys().copied()
    }
    pub fn queue(&self, player: u64) -> Option<&PlayerQueue> {
        self.routes.get(&player).map(|r| &r.queue)
    }
    /// The newest lossy view number this player's queue accepted.
    pub fn newest_view(&self, player: u64) -> Option<u64> {
        self.routes.get(&player).map(|r| r.newest_view)
    }
    /// Whether this player has a proven link (its recovered link, or a
    /// reconnect whose proof was accepted).
    pub fn linked(&self, player: u64) -> bool {
        self.routes
            .get(&player)
            .is_some_and(|r| r.peer.is_some() && !r.challenged)
    }
    pub fn own_client(&self) -> Option<&crate::client::ClientSession> {
        self.own.as_ref().map(|o| &o.client)
    }
    pub fn own_journals(&self) -> Option<(&DeliveryJournal, &IntentJournal)> {
        self.own.as_ref().map(|o| (&o.delivery, &o.intents))
    }
    /// Certified outputs waiting for the own seat's next frame.
    pub fn own_inbox(&self) -> usize {
        self.own.as_ref().map_or(0, |o| o.inbox.len())
    }
    fn services(&self) -> Services {
        successor_services(&self.admission, &self.keys, self.presence)
    }
    fn latch<T>(&mut self, result: Result<T>) -> Result<T> {
        if let Err(error) = &result {
            self.failure.get_or_insert(error.clone());
        }
        result
    }
    fn guard(&self) -> Result<()> {
        if self.failure().is_some() {
            return Err(Error::Closed);
        }
        Ok(())
    }
    fn refuse_join(&mut self, peer: PeerKey, resume_host: bool) {
        self.ingress.refused_joins += 1;
        match (resume_host, self.resume_host.as_mut()) {
            (true, Some(host)) => host.disconnect(peer),
            _ => self.network.disconnect(peer),
        }
    }
    fn drop_route(&mut self, player: u64) {
        if let Some(route) = self.routes.get_mut(&player) {
            route.parked = None;
            route.challenged = false;
            if let Some(peer) = route.peer.take() {
                self.ingress.dropped_routes += 1;
                match (route.resumed_link, self.resume_host.as_mut()) {
                    (true, Some(host)) => host.disconnect(peer),
                    _ => self.network.disconnect(peer),
                }
            }
        }
    }
    /// Close a survivor's link without a ban (for example after the app saw
    /// its transport fault). Its queue and journals stay; the survivor may
    /// reconnect on the resume host within [`RECONNECT_GRACE_MS`].
    pub fn disconnect(&mut self, player: u64) {
        self.drop_route(player);
    }
    fn left(&mut self, peer: PeerKey, resume_host: bool) {
        for route in self.routes.values_mut() {
            if route.peer == Some(peer) && route.resumed_link == resume_host {
                route.peer = None;
                route.parked = None;
                route.challenged = false;
            }
        }
    }
    /// A new connection on the resume host. Only a roster survivor whose
    /// link dropped, on the session-bound `Player` role, is challenged
    /// (Fray's reconnect: a fresh TLS-bound challenge signed by this
    /// successor, answered by a proof of the retained journals). A second
    /// connection never evicts a live (proven) one; anyone else is refused
    /// (no ban). A connection still waiting for its proof is not live: the
    /// same member's fresh connection replaces it with a fresh challenge (a
    /// hung reconnect must not block the survivor's own retry until the
    /// transport times out).
    fn reconnect_peer(&mut self, peer: PeerKey, now_ms: u64) {
        let Some(host) = self.resume_host.as_ref() else {
            return self.refuse_join(peer, true);
        };
        let Ok(mut channel) = host.migration_channel(peer, &self.admission) else {
            return self.refuse_join(peer, true);
        };
        if channel.binding().client != LinkRole::Player {
            return self.refuse_join(peer, true);
        }
        let key = channel.remote_key();
        let player = SessionImage::decode(&self.root, self.actor.image())
            .ok()
            .and_then(|image| {
                image
                    .members
                    .into_iter()
                    .find(|m: &SessionMember| m.key == Some(key))
            })
            .map(|m| m.player);
        let Some(route) = player.and_then(|p| self.routes.get_mut(&p)) else {
            return self.refuse_join(peer, true);
        };
        if route.peer.is_some() && !route.challenged {
            return self.refuse_join(peer, true);
        }
        let sent = self
            .actor
            .membership_certificate(&self.keys)
            .and_then(|membership| {
                let request = route.queue.begin_reconnect(
                    &channel,
                    membership,
                    self.actor.primary(),
                    now_ms,
                    &self.keys,
                )?;
                channel.enqueue(PacketKind::Control, &request.encode(&self.root)?)
            });
        if sent.is_err() {
            return self.refuse_join(peer, true);
        }
        let unproven = route
            .peer
            .replace(peer)
            .map(|old| (old, route.resumed_link));
        route.resumed_link = true;
        route.challenged = true;
        route.proof_due = now_ms.saturating_add(RECONNECT_PROOF_MS);
        route.channel = channel;
        route.ingress = ReceiveQueue::default();
        route.parked = None;
        if let Some((old, resumed)) = unproven {
            self.ingress.replaced_challenges += 1;
            match (resumed, self.resume_host.as_mut()) {
                (true, Some(host)) => host.disconnect(old),
                _ => self.network.disconnect(old),
            }
        }
    }
    /// After a reconnect: frame every retained reliable output the survivor
    /// has not ACKed, in sequence order. Lossy outputs missed meanwhile are
    /// not replayed.
    fn replay(&mut self, player: u64) -> Result<()> {
        let context = self.root.context()?;
        let route = self.routes.get_mut(&player).ok_or(Error::Closed)?;
        let ack = route.queue.output_ack();
        for output in self.actor.outbox() {
            if output.output.recipient == player && output.output.sequence > ack {
                route
                    .channel
                    .enqueue(PacketKind::Output, &output.encode(&context)?)?;
            }
        }
        Ok(())
    }
    /// Read both listeners and feed verified controls into the survivors'
    /// queues. The room is closed mid-match: a fresh connection on the
    /// standby listener is refused (no ban), and on the resume host only a
    /// survivor whose link dropped is challenged to reconnect (see
    /// [`Self::reconnect_peer`]). A refused frame drops only that link.
    pub fn poll(&mut self, now_ms: u64) -> Result<()> {
        self.guard()?;
        for _ in 0..MAX_BATCH {
            let Some(event) = self.network.poll() else {
                break;
            };
            match event {
                HostNetEvent::Joined { peer, .. } => self.refuse_join(peer, false),
                HostNetEvent::Left { peer } => self.left(peer, false),
                HostNetEvent::Reliable { peer, bytes } => {
                    let Some((&player, route)) = self
                        .routes
                        .iter_mut()
                        .find(|(_, r)| r.peer == Some(peer) && !r.resumed_link)
                    else {
                        self.ingress.refused_frames += 1;
                        continue;
                    };
                    if route.ingress.enqueue(bytes).is_err() {
                        self.ingress.refused_frames += 1;
                        self.drop_route(player);
                    }
                }
                HostNetEvent::Lossy { .. } => self.ingress.refused_frames += 1,
            }
        }
        for _ in 0..MAX_BATCH {
            let Some(event) = self.resume_host.as_mut().and_then(|h| h.poll()) else {
                break;
            };
            match event {
                HostNetEvent::Joined { peer, .. } => self.reconnect_peer(peer, now_ms),
                HostNetEvent::Left { peer } => self.left(peer, true),
                HostNetEvent::Reliable { peer, bytes } => {
                    let Some((&player, route)) = self
                        .routes
                        .iter_mut()
                        .find(|(_, r)| r.peer == Some(peer) && r.resumed_link)
                    else {
                        self.ingress.refused_frames += 1;
                        continue;
                    };
                    if route.ingress.enqueue(bytes).is_err() {
                        self.ingress.refused_frames += 1;
                        self.drop_route(player);
                    }
                }
                HostNetEvent::Lossy { .. } => self.ingress.refused_frames += 1,
            }
        }
        let mut dropped = Vec::new();
        let mut reconnected = Vec::new();
        for (&player, route) in &mut self.routes {
            if route.peer.is_none() {
                continue;
            }
            // An unproven reconnect is closed at its deadline, so a hung one
            // cannot hold the survivor's key at the transport (which admits
            // one connection per key) until it times out.
            if route.challenged && now_ms >= route.proof_due {
                self.ingress.expired_challenges += 1;
                dropped.push(player);
                continue;
            }
            if let Some(control) = route.parked.take() {
                match route.queue.receive(&control, self.actor.primary()) {
                    Ok(_) => self.ingress.accepted_controls += 1,
                    Err(Error::Bounds) => {
                        route.parked = Some(control);
                        continue;
                    }
                    Err(_) => {
                        self.ingress.refused_frames += 1;
                        dropped.push(player);
                        continue;
                    }
                }
            }
            for _ in 0..MAX_BATCH {
                let channel = &mut route.channel;
                let frame = match route.ingress.poll(|wire| channel.receive(wire, now_ms)) {
                    Ok(None) => break,
                    Ok(Some(frame)) => frame,
                    Err(_) => {
                        self.ingress.refused_frames += 1;
                        dropped.push(player);
                        break;
                    }
                };
                let Some((kind, _, bytes)) = frame else {
                    continue;
                };
                if kind != PacketKind::Control {
                    self.ingress.refused_frames += 1;
                    dropped.push(player);
                    break;
                }
                if route.challenged {
                    // The first control on a reconnect must be the proof.
                    match route
                        .queue
                        .finish_reconnect(&bytes, self.actor.primary(), now_ms)
                    {
                        Ok(()) => {
                            route.challenged = false;
                            reconnected.push(player);
                            continue;
                        }
                        Err(_) => {
                            self.ingress.refused_frames += 1;
                            dropped.push(player);
                            break;
                        }
                    }
                }
                match route.queue.receive(&bytes, self.actor.primary()) {
                    Ok(_) => self.ingress.accepted_controls += 1,
                    Err(Error::Bounds) => {
                        self.ingress.parked_controls += 1;
                        route.parked = Some(bytes);
                        break;
                    }
                    Err(error) => {
                        self.ingress.refused_frames += 1;
                        if matches!(error, Error::Conflict | Error::Closed) {
                            dropped.push(player);
                            break;
                        }
                    }
                }
                if let Some((number, _)) = route.queue.lossy() {
                    route.newest_view = route.newest_view.max(number);
                }
            }
        }
        for player in dropped {
            self.drop_route(player);
        }
        for player in reconnected {
            self.ingress.reconnected += 1;
            if self.replay(player).is_err() {
                self.drop_route(player);
            }
        }
        self.flush(now_ms);
        Ok(())
    }
    /// One own-seat frame at local time `local_ms`: apply its certified
    /// outputs once (delivery journal, then the client's transaction), run
    /// the frame with `operation`, and keep its journaled intents and views
    /// for the next batch. An output leaves the seat's inbox only after the
    /// transaction that applied it succeeded. A frame that fails part-way
    /// keeps what its successful transactions did: their outputs are not
    /// applied again, and their session events are kept and surface first
    /// in the next frame's [`OwnFrame::events`]. A failed transaction
    /// changes nothing and raises no event; its outputs stay in the inbox
    /// for the next frame. A no-op without an own seat.
    pub fn own_frame(
        &mut self,
        local_ms: u64,
        operation: impl FnOnce(&mut crate::client::ClientSession) -> Result<()>,
    ) -> Result<OwnFrame> {
        self.guard()?;
        let context = self.root.context()?;
        let Some(own) = self.own.as_mut() else {
            return Ok(OwnFrame::default());
        };
        let mut events = std::mem::take(&mut own.kept_events);
        match Self::own_steps(own, &context, local_ms, operation, &mut events) {
            Ok(mut frame) => {
                frame.events = events;
                Ok(frame)
            }
            Err(error) => {
                own.kept_events = events;
                Err(error)
            }
        }
    }
    /// The body of [`Self::own_frame`]: the events of every transaction
    /// that succeeded are pushed to `events`, also when the frame then
    /// fails.
    fn own_steps(
        own: &mut OwnLocal,
        context: &decented_net::migration::Context,
        local_ms: u64,
        operation: impl FnOnce(&mut crate::client::ClientSession) -> Result<()>,
        events: &mut Vec<crate::SessionEvent>,
    ) -> Result<OwnFrame> {
        let mut frame = OwnFrame::default();
        let tail = own.intents.tail();
        while !own.inbox.is_empty() {
            let mut delivery = DeliveryJournal::restore(&own.delivery.checkpoint()?)?;
            let mut intents = IntentJournal::restore(&own.intents.checkpoint()?)?;
            let mut incoming = Vec::new();
            let mut newest = None;
            let taken = own.inbox.len().min(MAX_BATCH);
            for record in own.inbox.iter().take(taken) {
                newest = newest.max(Some(record.receipt.index));
                if record.output.delivery == Delivery::Reliable {
                    // Once per sequence: duplicates skip, gaps are refused.
                    delivery.apply_certified(context, own.player, record, |bytes| {
                        incoming.push(crate::transport::ClientNetEvent::Reliable(bytes.to_vec()));
                        Ok(())
                    })?;
                } else {
                    // Lossy views are not journaled; each is certified too.
                    record.verify(context)?;
                    if record.output.recipient != own.player {
                        return Err(Error::Unauthorized);
                    }
                    incoming.push(crate::transport::ClientNetEvent::Lossy(
                        record.output.bytes.clone(),
                    ));
                }
            }
            let batch =
                own.client
                    .migration_step(&mut intents, local_ms, &incoming, None, |_| Ok(()))?;
            own.delivery = delivery;
            own.intents = intents;
            own.inbox.drain(..taken);
            frame.applied += incoming.len();
            frame.newest_receipt = frame.newest_receipt.max(newest);
            events.extend(batch.events);
            for view in batch.lossy {
                own.push_view(view);
                frame.views += 1;
            }
        }
        let mut intents = IntentJournal::restore(&own.intents.checkpoint()?)?;
        let batch = own
            .client
            .migration_step(&mut intents, local_ms, &[], None, operation)?;
        own.intents = intents;
        events.extend(batch.events);
        for view in batch.lossy {
            own.push_view(view);
            frame.views += 1;
        }
        frame.intents = own.intents.tail() - tail;
        Ok(frame)
    }
    /// Stage one batch over the survivors' queues, the own seat and the crew
    /// bots, and prepare it on the successor. False while one is already
    /// staged. Nothing is visible or sent until [`Self::commit`].
    pub fn stage(
        &mut self,
        time: BatchTime,
        mut operation: impl FnMut(&mut HostAuthority, &mut crate::BotCrew) -> Result<()>,
    ) -> Result<bool> {
        self.guard()?;
        if self.pending.is_some() {
            return Ok(false);
        }
        // A pure time refusal (more than `MAX_BATCH_LOGICAL_MS` of game time)
        // is returned before anything runs and is not latched: the driver
        // splits a hitch into back-to-back batches (`BatchTime::toward`).
        check_batch_span(&self.authority, time)?;
        // A survivor with no proven link is away from the first batch staged
        // without one; past the grace it departs in this batch.
        let mut departures = Vec::new();
        for (&player, route) in &mut self.routes {
            if route.peer.is_some() && !route.challenged {
                route.away_since = None;
                continue;
            }
            let since = *route.away_since.get_or_insert(time.security_ms);
            if time.security_ms.saturating_sub(since) >= RECONNECT_GRACE_MS {
                departures.push(player);
            }
        }
        let result = (|| {
            let image = SessionImage::decode(&self.root, self.actor.image())?;
            let mut rtts = BTreeMap::new();
            for (player, route) in &self.routes {
                let member = image
                    .members
                    .iter()
                    .find(|m| m.player == *player)
                    .ok_or(Error::Gap)?;
                let rtt = match (route.peer, route.resumed_link, self.resume_host.as_ref()) {
                    (Some(peer), true, Some(host)) => host.rtt_ms(peer),
                    (Some(peer), _, _) => self.network.rtt_ms(peer),
                    (None, _, _) => None,
                };
                rtts.insert(member.logical_peer, rtt);
            }
            let queues = self
                .routes
                .iter()
                .filter(|(p, _)| !departures.contains(p))
                .map(|(_, r)| &r.queue)
                .collect::<Vec<_>>();
            let own = self.own.as_ref().map(|o| OwnInputs {
                player: o.player,
                originals: o.intents.pending().map(|(n, b)| (n, b.to_vec())).collect(),
                views: o.views.clone(),
                output_ack: o.delivery.applied(),
            });
            let services = self.services();
            let mut services = Some(services);
            let (admission, keys, presence) =
                (self.admission.clone(), self.keys.clone(), self.presence);
            let staged = try_stage_queued_batch(
                &self.authority,
                &self.bots,
                self.layout,
                self.actor.primary(),
                &self.root,
                time,
                &queues,
                own.as_ref(),
                &departures,
                &self.bot_outputs,
                &rtts,
                || {
                    Ok(services
                        .take()
                        .unwrap_or_else(|| successor_services(&admission, &keys, presence)))
                },
                &mut operation,
            )?;
            staged.prepare_actor(&mut self.actor)?;
            Ok(staged)
        })();
        let staged = self.latch(result)?;
        self.pending = Some(staged);
        self.pending_departures = departures;
        Ok(true)
    }
    /// Commit the staged batch: Fray's fresh restore validation and signed
    /// install, then adoption of exactly that authority, then publication of
    /// its certified outputs. No output is framed or applied before the
    /// install, and none whose receipt is not the installed one.
    pub fn commit(&mut self, now_ms: u64) -> Result<SuccessorCommit> {
        self.guard()?;
        let result = (|| {
            let staged = self.pending.take().ok_or(Error::Stale)?;
            let root = self.root.clone();
            let (admission, keys, presence) =
                (self.admission.clone(), self.keys.clone(), self.presence);
            let cache = &mut self.seatless;
            let event = self.actor.commit(&self.keys, |candidate, _, previous| {
                validate_candidate_cached(&root, candidate, previous, cache, || {
                    successor_services(&admission, &keys, presence)
                })
            })?;
            let PrimaryEvent::Committed { outputs, .. } = event else {
                return Err(Error::Conflict);
            };
            let selected = staged.selected_views().to_vec();
            let services = self.services();
            let (runner, certified, controls) =
                staged.adopt_actor(&mut self.actor, &outputs, services)?;
            self.authority = runner.authority;
            self.bots = runner.bots;
            self.bot_outputs = certified.clone();
            self.publish(certified, controls, selected, now_ms)
        })();
        self.latch(result)
    }
    fn publish(
        &mut self,
        outputs: Vec<CertifiedOutput>,
        controls: Vec<Effect>,
        selected: Vec<(u64, u64)>,
        now_ms: u64,
    ) -> Result<SuccessorCommit> {
        let context = self.root.context()?;
        let receipt = self.actor.receipt().clone();
        for output in &outputs {
            output.verify(&context)?;
            if output.receipt != receipt {
                return Err(Error::Stale);
            }
        }
        let image = SessionImage::decode(&self.root, self.actor.image())?;
        let mut retired = Vec::new();
        for (&player, route) in &mut self.routes {
            match route.queue.refresh(self.actor.primary()) {
                Ok(()) => {}
                Err(Error::Closed) => retired.push(player),
                Err(error) => return Err(error),
            }
            for (owner, number) in &selected {
                if *owner == player {
                    route.queue.discard_lossy(*number);
                }
            }
        }
        // A retired route is a grace departure this batch carried, or the
        // survivor's own native `Leave`; they are counted apart.
        let departures = std::mem::take(&mut self.pending_departures);
        let (departed, left): (Vec<u64>, Vec<u64>) =
            retired.iter().partition(|p| departures.contains(p));
        for player in &retired {
            self.drop_route(*player);
            self.routes.remove(player);
        }
        self.ingress.departed += departed.len();
        self.ingress.left += left.len();
        if let Some(own) = self.own.as_mut() {
            let newest = selected
                .iter()
                .filter(|(p, _)| *p == own.player)
                .map(|(_, n)| *n)
                .max();
            if let Some(newest) = newest {
                own.views.retain(|(n, _)| *n > newest);
            }
            match image.inputs.get(&own.player) {
                Some(history) if history.handled() > own.intents.acknowledged() => {
                    own.intents.acknowledge(history.handled())?
                }
                Some(_) => {}
                // The seat left (its own Leave), or C kept it seatless and
                // this batch retired it: the device keeps hosting, seatless.
                None => self.own = None,
            }
        }
        let mut commit = SuccessorCommit {
            index: receipt.index,
            controls,
            selected_views: selected,
            departed,
            left,
            ..Default::default()
        };
        let mut failed = Vec::new();
        let mut reached = std::collections::BTreeSet::new();
        for output in &outputs {
            let player = output.output.recipient;
            if let Some(own) = self.own.as_mut().filter(|o| o.player == player) {
                own.push_inbox(output.clone())?;
                commit.own += 1;
                continue;
            }
            let Some(route) = self.routes.get_mut(&player) else {
                continue;
            };
            // A challenged reconnect gets the outbox replayed once it
            // proves its journals.
            if route.peer.is_none() || route.challenged || failed.contains(&player) {
                continue;
            }
            match route
                .channel
                .enqueue(PacketKind::Output, &output.encode(&context)?)
            {
                Ok(_) => {
                    commit.framed += 1;
                    reached.insert(player);
                }
                Err(_) => failed.push(player),
            }
        }
        // Liveness for a survivor this commit sent no output (most commits
        // in Twang, and every idle lobby or results commit): the successor's
        // signed membership certificate at the installed receipt. It exists
        // only per install, so it is committed progress, never a pulse; a
        // client counts it only for a receipt newer than any it saw whose
        // logical time advanced, so a replay refreshes nothing.
        let idle = self
            .routes
            .iter()
            .filter(|(p, r)| {
                r.peer.is_some() && !r.challenged && !reached.contains(*p) && !failed.contains(*p)
            })
            .map(|(p, _)| *p)
            .collect::<Vec<_>>();
        if !idle.is_empty() {
            let certificate = self
                .actor
                .membership_certificate(&self.keys)?
                .encode(&self.root)?;
            for player in idle {
                if let Some(route) = self.routes.get_mut(&player) {
                    match route.channel.enqueue(PacketKind::Control, &certificate) {
                        Ok(_) => commit.certified += 1,
                        Err(_) => failed.push(player),
                    }
                }
            }
        }
        for player in failed {
            self.drop_route(player);
        }
        commit.outputs = outputs;
        self.published += (commit.framed + commit.own + commit.certified) as u64;
        self.flush(now_ms);
        Ok(commit)
    }
    /// The promoted device's player leaves: close the room as a native host
    /// does ([`crate::HostAuthority::shutdown`]), so every survivor's link closes
    /// with the host's leave instead of a failure. Both listeners (the
    /// standby's and the resume host) shut down; nothing is sent after.
    pub fn shutdown(&mut self) {
        use crate::transport::HostTransport;
        if let Some(host) = self.resume_host.as_mut() {
            host.shutdown();
        }
        self.network.shutdown();
    }
    /// Release paced frames on every recovered link. A link whose send path
    /// fails is dropped (no ban); the room plays on.
    pub fn flush(&mut self, now_ms: u64) {
        let mut failed = Vec::new();
        for (&player, route) in &mut self.routes {
            let Some(peer) = route.peer else {
                continue;
            };
            loop {
                match route.channel.poll_send(now_ms) {
                    Ok(Some(wire)) => match (route.resumed_link, self.resume_host.as_mut()) {
                        (true, Some(host)) => host.send_reliable(peer, wire),
                        _ => self.network.send_reliable(peer, wire),
                    },
                    Ok(None) => break,
                    Err(_) => {
                        failed.push(player);
                        break;
                    }
                }
            }
        }
        for player in failed {
            self.drop_route(player);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use decented_net::migration::{Output, Receipt, MAX_LOSSY_VIEWS};

    fn record(sequence: u64, delivery: Delivery) -> CertifiedOutput {
        CertifiedOutput {
            receipt: Receipt {
                sequence: 1,
                term: 1,
                index: sequence,
                parent: [0; 32],
                state: [0; 32],
                logical_ms: 0,
                outputs_root: [0; 32],
                outputs_count: 1,
                watermarks: vec![],
                signature: [0; 64],
            },
            ordinal: 0,
            output: Output {
                recipient: 7,
                delivery,
                sequence,
                bytes: vec![sequence as u8],
            },
            siblings: vec![],
        }
    }

    #[test]
    fn own_seat_views_keep_the_newest_window() {
        let (mut views, mut next) = (Vec::new(), 0);
        for n in 0..MAX_LOSSY_VIEWS as u64 + 5 {
            push_own_view(&mut views, &mut next, vec![n as u8]);
        }
        assert_eq!(views.len(), MAX_LOSSY_VIEWS);
        // The oldest five were dropped; numbering stays contiguous.
        assert_eq!(views.first().map(|v| v.0), Some(6));
        assert_eq!(views.last().map(|v| v.0), Some(MAX_LOSSY_VIEWS as u64 + 5));
        assert!(views.windows(2).all(|w| w[1].0 == w[0].0 + 1));
    }

    #[test]
    fn a_full_own_inbox_drops_its_oldest_view_then_refuses() {
        let mut inbox = std::collections::VecDeque::new();
        push_own_inbox(&mut inbox, record(1, Delivery::Reliable)).unwrap();
        push_own_inbox(&mut inbox, record(1, Delivery::Lossy)).unwrap();
        push_own_inbox(&mut inbox, record(2, Delivery::Lossy)).unwrap();
        for n in 2..=(MAX_OWN_INBOX as u64 - 2) {
            push_own_inbox(&mut inbox, record(n, Delivery::Reliable)).unwrap();
        }
        assert_eq!(inbox.len(), MAX_OWN_INBOX);
        // Full: the oldest lossy record makes room, never a reliable one.
        push_own_inbox(&mut inbox, record(MAX_OWN_INBOX as u64, Delivery::Reliable)).unwrap();
        assert_eq!(inbox.len(), MAX_OWN_INBOX);
        let lossy: Vec<u64> = inbox
            .iter()
            .filter(|r| r.output.delivery == Delivery::Lossy)
            .map(|r| r.output.sequence)
            .collect();
        assert_eq!(lossy, [2]);
        push_own_inbox(
            &mut inbox,
            record(MAX_OWN_INBOX as u64 + 1, Delivery::Reliable),
        )
        .unwrap();
        // No lossy record is left to drop: the seat is stuck, refused.
        assert_eq!(
            push_own_inbox(
                &mut inbox,
                record(MAX_OWN_INBOX as u64 + 2, Delivery::Reliable)
            ),
            Err(Error::Bounds)
        );
        assert_eq!(
            inbox.back().map(|r| r.output.sequence),
            Some(MAX_OWN_INBOX as u64 + 1)
        );
        assert_eq!(inbox.len(), MAX_OWN_INBOX);
        assert_eq!(inbox.front().map(|r| r.output.sequence), Some(1));
        assert!(inbox
            .iter()
            .all(|r| r.output.delivery == Delivery::Reliable));
    }
}
