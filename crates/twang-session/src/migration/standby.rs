//! Owned standby replication after lobby activation, its promotion trigger and
//! the obsolete-ingress filter shared by both sides of a promoted warm link.
//!
//! Frame classification after an endpoint has authenticated the signed
//! promotion (the standby when it promotes, the original when it reads
//! `Promote`):
//! - A decoded frame for this pair session in term 0 is obsolete. Candidate and
//!   delta frames are refused after close: they are never restored, installed
//!   or acknowledged. Receipts, liveness and capability records from term 0
//!   have no effect. Both are counted in [`ObsoleteIngress`], never applied.
//! - Every other frame (term 1, another session, or bytes which do not decode)
//!   stays queued in order for the recovery link, whose `Channel` still applies
//!   its normal session/term/role checks. Nothing here can reopen term 0.
//!
//! Retained clients' uncommitted intents resurface through their journals and
//! Fray's recovery drains, never through this stale queue.
use super::*;
use crate::transport::HostNetEvent;
use decented_net::migration::{
    Activity, Armed, CertifiedOutput, Channel, Delivery, DeliveryJournal, Descriptor, Frame,
    IntentJournal, MembershipCertificate, PacketKind, PlayerEndpoint, Receipt, ReceiveQueue,
    Recovery, SenderSequence, SessionId, StandbyActor, StandbyFault, MAX_BATCH, MAX_OUTBOX_RECORDS,
};

/// Fray rejects a second pulse probe within this many milliseconds of the last
/// one as `Stale` (`decented-net` `migration.rs`, `ProgressWatch`/`Watch`
/// `probe_with_sequence`: `now_ms - last < 50`). The value is private there, so
/// it is mirrored here; the wrappers coalesce instead of latching on it.
const PROBE_MIN_GAP_MS: u64 = 50;

/// Term-0 physical frames ignored after the promotion certificate was learned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ObsoleteIngress {
    /// Candidate/delta frames refused after close. No restore, install or ACK.
    pub candidate_frames: usize,
    /// Receipts, liveness, capability and other control frames. No effect.
    pub other_frames: usize,
}
impl ObsoleteIngress {
    pub fn total(&self) -> usize {
        self.candidate_frames + self.other_frames
    }
    /// The single obsolete-ingress filter. Returns true when the frame must be
    /// kept for the recovery link and false when it was counted as obsolete.
    pub(super) fn keep(&mut self, session: SessionId, wire: &[u8]) -> bool {
        let Ok(frame) = Frame::decode(wire) else {
            return true;
        };
        if frame.session != session || frame.term != 0 {
            return true;
        }
        match frame.kind {
            PacketKind::Candidate | PacketKind::Delta | PacketKind::InitialImage => {
                self.candidate_frames += 1
            }
            _ => self.other_frames += 1,
        }
        false
    }
    /// Re-queue only frames which may cross into recovery, preserving order.
    pub(super) fn retain(&mut self, session: SessionId, ingress: &mut ReceiveQueue) -> Result<()> {
        let mut kept = ReceiveQueue::default();
        while let Some(wire) = ingress.poll(|wire| Ok(wire.to_vec()))? {
            if self.keep(session, &wire) {
                kept.enqueue(wire)?;
            }
        }
        *ingress = kept;
        Ok(())
    }
}

fn standby_services(
    keys: &decented_net::Keys,
    admission: &PersonaCheck,
    presence: bool,
) -> Services {
    Services {
        admission: Some(admission.clone()),
        presence: presence.then(|| crate::presence::signer_from_keys(keys)),
    }
}
fn own_admission(admission: &PersonaCheck, persona: &crate::PeerPersona) -> Result<()> {
    admission
        .check(Some(persona))
        .map_err(|_| Error::Unauthorized)
}
/// The standby's own side of the pair link: its runtime approval and its own
/// listener key. Failures here are local faults and latch the standby.
fn own_link(
    network: &crate::net::QuicHost,
    descriptor: &Descriptor,
    admission: &PersonaCheck,
    persona: &crate::PeerPersona,
) -> Result<()> {
    own_admission(admission, persona)?;
    if network
        .handle()
        .ok_or(Error::Closed)?
        .runtime_key()
        .to_bytes()
        != descriptor.root.standby
    {
        return Err(Error::Unauthorized);
    }
    Ok(())
}
/// The original's side: its actual-UTC admission on the authenticated link.
fn original_admitted(
    network: &crate::net::QuicHost,
    descriptor: &Descriptor,
    peer: PeerKey,
    admission: &PersonaCheck,
) -> bool {
    network
        .migration_peer_key(peer, admission)
        .is_ok_and(|key| key == descriptor.root.host)
}

/// Classify one pair-listener event, the same way before and after
/// promotion. The original's reliable frames are returned for the caller's
/// ingress. Its lossy frames are rejected traffic and are not kept.
///
/// The pair link and the game are kept apart. The original's own `Left` is a
/// pair-link event: it is recorded only as [`OriginalLink::Left`] and never
/// enters the game event queue, so a game consumer cannot mistake the
/// pair-link peer for a departing game peer. The original host-player's seat
/// leaves the game only through recovery's departure step. Every other event
/// (early roster events and other peers' traffic) is kept in arrival order in
/// the bounded `pending` queue, under that peer's own budget
/// ([`super::lobby::PEER_EVENT_RECORDS`]): another peer's traffic never fails
/// this call, so it can neither latch the standby nor stall the original's
/// commits. Its lossy datagrams are dropped, its connect/disconnect churn
/// collapses, and a peer over budget has only its own link closed (no ban).
fn route(
    event: HostNetEvent,
    original_peer: PeerKey,
    original: &mut OriginalLink,
    pending: &mut super::lobby::BootstrapEvents,
    network: &mut crate::net::QuicHost,
) -> Result<Option<Vec<u8>>> {
    match event {
        HostNetEvent::Reliable { peer, bytes } if peer == original_peer => return Ok(Some(bytes)),
        HostNetEvent::Lossy { peer, .. } if peer == original_peer => {
            if *original == OriginalLink::Live {
                *original = OriginalLink::Rejected;
            }
            return Ok(None);
        }
        HostNetEvent::Left { peer } if peer == original_peer => {
            *original = OriginalLink::Left;
            return Ok(None);
        }
        _ => {}
    }
    let peer = super::lobby::event_peer(&event);
    if pending.admit_peer(event) == super::lobby::PeerAdmit::Close {
        use crate::transport::HostTransport;
        network.disconnect(peer);
    }
    Ok(None)
}

/// What the standby knows about the original's side of the pair link. Only
/// `Live` replicates. The other states stop replication without latching a
/// standby fault, so a healthy standby can still promote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OriginalLink {
    Live,
    /// The original's transport left. This is the immediate promotion trigger.
    Left,
    /// The original's actual-UTC admission failed (e.g. its signed approval
    /// expired). No later frame from it is processed; promotion still needs
    /// the normal expired watch.
    Unauthorized,
    /// The original sent traffic the pair protocol rejects (not a restore
    /// fault). Replication stops; promotion still needs the expired watch.
    Rejected,
}

/// Promotion was refused. `standby` is returned whenever the refusal happened
/// before the actor was consumed, so the caller can retry later.
pub struct PromoteRefused {
    pub error: Error,
    pub standby: Option<Box<LiveStandby>>,
}
impl std::fmt::Debug for PromoteRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PromoteRefused")
            .field("error", &self.error)
            .field("standby_retained", &self.standby.is_some())
            .finish()
    }
}

/// Owns the standby's sequencer (inside Fray's `StandbyActor`), armed
/// certificate, pair channel, listener, deferred ingress and early roster
/// events. A replicated commit is ACKed only after exact fresh restore and
/// atomic installation. The actor itself makes one fresh retry and then fails.
/// Read accessors expose no mutable actor, sequencer or transport handle.
///
/// Fault kinds. Only three named original-caused conditions are non-latching:
/// the original's transport loss (`Left`), its lapsed actual-UTC admission
/// (`Unauthorized`), and a protocol rejection of its frame (`Rejected`: a
/// lossy frame on the pair link, or Fray's [`StandbyFault::Frame`]). They
/// only move [`OriginalLink`] out of `Live`, which stops replication. Every
/// other error latches `failure` and forbids promotion: the standby's own
/// admission and listener, its clock, resource bounds, restore faults, and
/// every [`StandbyFault::Local`] (replay-session exhaustion, the watch clock,
/// a full receipt queue, post-install replay commit and watch bookkeeping).
pub struct LiveStandby {
    descriptor: Descriptor,
    actor: StandbyActor,
    armed: Armed,
    sender: SenderSequence,
    network: crate::net::QuicHost,
    peer: PeerKey,
    ingress: ReceiveQueue,
    pending: super::lobby::BootstrapEvents,
    admission: PersonaCheck,
    keys: decented_net::Keys,
    persona: crate::PeerPersona,
    presence: bool,
    activity: Activity,
    original: OriginalLink,
    restores: u64,
    /// The installed image's seatless members, for `validate_candidate_cached`.
    seatless: SeatlessCache,
    failure: Option<Error>,
    last_ms: u64,
    last_probe_ms: Option<u64>,
    /// Prepared roster links (`ControlPlayer` to this standby), framed at
    /// their join. Each install's signed membership certificate goes to
    /// every one: a client's committed-progress evidence while the original
    /// sends it nothing. The same channels announce `Promote` at a takeover.
    warm: BTreeMap<PeerKey, Channel>,
    /// Installs whose certificate went out.
    pub certificates_sent: u64,
    clock: RunnerClock,
}
/// Frame a prepared roster link at its join: an admitted `ControlPlayer`
/// connection in term 0 whose key is a roster member other than the pair.
/// Anything else is left unframed (its `Joined` stays queued, so a takeover
/// refuses it as before). The key is authenticated by the handshake, so a
/// member's newer prepared link replaces its older one, which is closed:
/// a client that re-prepares before this standby sees the old link's `Left`
/// keeps getting each install's certificate on the link it now watches.
fn frame_warm(
    network: &mut crate::net::QuicHost,
    root: &decented_net::migration::Root,
    admission: &PersonaCheck,
    warm: &mut BTreeMap<PeerKey, Channel>,
    peer: PeerKey,
) {
    use crate::transport::HostTransport;
    let Ok(channel) = network.migration_channel(peer, admission) else {
        return;
    };
    let key = channel.remote_key();
    if channel.binding().client != decented_net::migration::LinkRole::ControlPlayer
        || channel.binding().term != 0
        || key == root.host
        || key == root.standby
        || !root.members.iter().any(|m| m.key == Some(key))
    {
        return;
    }
    let replaced: Vec<PeerKey> = warm
        .iter()
        .filter(|(p, c)| **p != peer && c.remote_key() == key)
        .map(|(p, _)| *p)
        .collect();
    for old in replaced {
        warm.remove(&old);
        network.disconnect(old);
    }
    warm.insert(peer, channel);
}
impl LiveStandby {
    /// `presence` must match the replicated runner's saved presence policy;
    /// the installed image is restored once here with these services.
    /// `clock` is the device's [`RunnerClock`]: every watch time this runner
    /// uses is sampled from it here, never supplied by a caller.
    pub fn new(
        descriptor: Descriptor,
        bootstrap: StandbyBootstrap,
        identity: decented_net::Identity,
        presence: bool,
        clock: RunnerClock,
    ) -> Result<Self> {
        descriptor.verify()?;
        let keys = identity.keys().clone();
        let persona = crate::PeerPersona {
            pubkey: identity.pubkey().to_bytes(),
            attestation: identity.attestation().map(str::to_owned),
            inbox_relays: vec![],
        };
        let root = &descriptor.root;
        if keys.public_key().to_bytes() != root.standby {
            return Err(Error::Unauthorized);
        }
        own_link(
            &bootstrap.network,
            &descriptor,
            &bootstrap.admission,
            &persona,
        )?;
        super::lobby::check_standby_admission(
            &bootstrap.network,
            &descriptor,
            bootstrap.original_peer,
            &bootstrap.admission,
            false,
        )?;
        if bootstrap.armed.receipt != *bootstrap.sequencer.receipt() {
            return Err(Error::Conflict);
        }
        let activity = super::game_activity(
            &committed_runner(
                root,
                bootstrap.sequencer.image(),
                standby_services(&keys, &bootstrap.admission, presence),
            )?
            .authority,
        );
        let mut pending = super::lobby::BootstrapEvents::default();
        let mut network = bootstrap.network;
        let mut warm = BTreeMap::new();
        for event in bootstrap.pending {
            if let HostNetEvent::Joined { peer, .. } = &event {
                frame_warm(&mut network, root, &bootstrap.admission, &mut warm, *peer);
            }
            if let HostNetEvent::Left { peer } = &event {
                warm.remove(peer);
            }
            pending.push(event)?;
        }
        let sender = bootstrap.sequencer.sender_sequence();
        let now_ms = clock.now_ms();
        let actor = StandbyActor::new(
            descriptor.clone(),
            bootstrap.sequencer,
            bootstrap.channel,
            now_ms,
        )?;
        Ok(Self {
            descriptor,
            actor,
            armed: bootstrap.armed,
            sender,
            network,
            peer: bootstrap.original_peer,
            ingress: bootstrap.ingress,
            pending,
            admission: bootstrap.admission,
            keys,
            persona,
            presence,
            activity,
            original: OriginalLink::Live,
            restores: 0,
            seatless: SeatlessCache::default(),
            failure: None,
            last_ms: now_ms,
            last_probe_ms: None,
            warm,
            certificates_sent: 0,
            clock,
        })
    }
    pub fn root(&self) -> &decented_net::migration::Root {
        &self.descriptor.root
    }
    /// Where roster clients dial their prepared `ControlPlayer` paths: the
    /// standby listener's bound address and LAN token (read-only; the
    /// listener itself stays private, so nobody else can drain its events).
    pub fn control_listener(&self) -> Result<(std::net::SocketAddr, String)> {
        let handle = self.network.handle().ok_or(Error::Closed)?;
        let addr = handle.local_addr().ok_or(Error::Closed)?;
        Ok((addr, handle.lan_token()))
    }
    pub fn armed(&self) -> &Armed {
        &self.armed
    }
    /// This runtime's one shared control counter. The standby device's own
    /// human seat signs its player controls from it
    /// (`PlayerEndpoint::new_with_sender`), never from a second namespace.
    pub fn sender_sequence(&self) -> SenderSequence {
        self.sender.clone()
    }
    pub fn receipt(&self) -> &Receipt {
        self.actor.receipt()
    }
    /// The signed membership certificate for the installed receipt, the one
    /// this standby sends the original after that receipt.
    pub fn membership_certificate(&self) -> Result<MembershipCertificate> {
        self.actor.membership_certificate(&self.keys)
    }
    pub fn image(&self) -> &[u8] {
        self.actor.image()
    }
    pub fn failure(&self) -> Option<&Error> {
        self.failure.as_ref().or(self.actor.failure())
    }
    /// Native fresh-restore attempts made for replicated candidates.
    pub fn restores(&self) -> u64 {
        self.restores
    }
    pub fn original(&self) -> OriginalLink {
        self.original
    }
    /// Physical bytes received from the original and not yet processed.
    pub fn queued_bytes(&self) -> usize {
        self.ingress.queued_bytes()
    }
    pub fn pending_events(&self) -> usize {
        self.pending.events.len()
    }
    /// Traffic from peers other than the original, dropped or closed
    /// without latching (see [`super::lobby::PeerIngress`]).
    pub fn peer_ingress(&self) -> super::lobby::PeerIngress {
        self.pending.peers
    }
    /// Raw access to the pair link's transport and the original's peer, for
    /// hostile tests only (like `ClientPlayerRoute::network_mut`). Anything
    /// sent here bypasses the actor.
    #[doc(hidden)]
    pub fn pair_network_mut(&mut self) -> (&mut crate::net::QuicHost, PeerKey) {
        (&mut self.network, self.peer)
    }
    /// Fresh complete runner restored from the installed committed image.
    pub fn committed_runner(&self) -> Result<RestoredRunner> {
        committed_runner(
            self.root(),
            self.actor.image(),
            standby_services(&self.keys, &self.admission, self.presence),
        )
    }
    /// Latching checks: the standby's own fault state, approval and listener.
    fn guard(&self) -> Result<()> {
        if self.failure.is_some() || self.actor.failure().is_some() {
            return Err(Error::Closed);
        }
        own_link(
            &self.network,
            &self.descriptor,
            &self.admission,
            &self.persona,
        )
    }
    /// Non-latching: true only while the original is still `Live` and its
    /// actual-UTC admission holds now. Otherwise it records `Unauthorized`.
    fn original_live(&mut self) -> bool {
        if self.original != OriginalLink::Live {
            return false;
        }
        if !original_admitted(&self.network, &self.descriptor, self.peer, &self.admission) {
            self.original = OriginalLink::Unauthorized;
            return false;
        }
        true
    }
    fn latch<T>(&mut self, result: Result<T>) -> Result<T> {
        if let Err(error) = &result {
            if self.failure.is_none() {
                self.failure = Some(error.clone());
            }
        }
        result
    }
    fn advance(&mut self, now_ms: u64) -> Result<()> {
        if now_ms < self.last_ms {
            return Err(Error::Invalid("backwards standby runtime clock"));
        }
        self.last_ms = now_ms;
        Ok(())
    }
    /// A fresh runner-clock sample for the actor. It is recorded before use,
    /// so no later call can hand the actor's watch an earlier time.
    fn actor_clock(&mut self) -> Result<u64> {
        let current = self.clock.now_ms();
        self.advance(current)?;
        Ok(current)
    }
    fn drain_network(&mut self) -> Result<()> {
        use crate::transport::HostTransport;
        for _ in 0..MAX_BATCH {
            let Some(event) = self.network.poll() else {
                break;
            };
            match &event {
                HostNetEvent::Joined { peer, .. } if *peer != self.peer => frame_warm(
                    &mut self.network,
                    &self.descriptor.root,
                    &self.admission,
                    &mut self.warm,
                    *peer,
                ),
                HostNetEvent::Left { peer } => {
                    self.warm.remove(peer);
                }
                _ => {}
            }
            // Transport loss is the promotion trigger, not a fault. Already
            // queued frames stay for promotion's classifier.
            let frame = route(
                event,
                self.peer,
                &mut self.original,
                &mut self.pending,
                &mut self.network,
            )?;
            if let Some(bytes) = frame {
                self.ingress.enqueue(bytes)?;
            }
            if self.original != OriginalLink::Live {
                break;
            }
        }
        Ok(())
    }
    /// The activity this standby's Pulses report: that of the installed game
    /// ([`super::game_activity`]), set at construction and by each install.
    pub fn activity(&self) -> Activity {
        self.activity
    }
    /// Overrides the Pulse activity until the next install, which sets it
    /// from the installed game again. Drivers need not call it.
    pub fn set_activity(&mut self, activity: Activity) -> Result<()> {
        let result = self.guard().map(|()| self.activity = activity);
        self.latch(result)
    }
    fn probe_coalesced(&self, now_ms: u64) -> bool {
        self.last_probe_ms
            .is_some_and(|last| now_ms.saturating_sub(last) < PROBE_MIN_GAP_MS)
    }
    /// Probes only a `Live` original; otherwise this is a no-op. A probe within
    /// `PROBE_MIN_GAP_MS` of the last one that reached the actor is a no-op
    /// success, so a per-frame caller cannot latch a healthy standby.
    pub fn probe(&mut self) -> Result<()> {
        let result = (|| {
            let now_ms = self.actor_clock()?;
            self.guard()?;
            if self.original_live() && !self.probe_coalesced(now_ms) {
                self.actor.probe(now_ms)?;
                self.last_probe_ms = Some(now_ms);
            }
            Ok(())
        })();
        self.latch(result)
    }
    pub fn expired(&mut self) -> Result<bool> {
        let result = (|| {
            let now_ms = self.actor_clock()?;
            self.guard()?;
            self.actor.expired(now_ms)
        })();
        self.latch(result)
    }
    /// Move physical frames from the listener into the ordered ingress queue
    /// without running the actor, restore or sending anything.
    pub fn intake(&mut self) -> Result<()> {
        let result = (|| {
            self.actor_clock()?;
            self.guard()?;
            if self.original_live() {
                self.drain_network()?;
            }
            Ok(())
        })();
        self.latch(result)
    }
    /// Returns the receipts installed this call, in order. On the standby
    /// device, pass each one to its own seat's
    /// [`super::ClientPlayerRoute::note_standby_install`] at that seat's
    /// client game time: they are its term-0 committed progress. The
    /// standby's own approval is checked before and after every native
    /// restore attempt; the original's admission before every frame and
    /// every send. A receipt is released only after its complete image is
    /// installed.
    ///
    /// The original's admission is not re-checked inside the restore callback:
    /// a failure there would be indistinguishable from a restore fault to the
    /// actor and would permanently fail it. A candidate admitted at intake may
    /// therefore install if the original's approval lapses during its restore;
    /// the original's own runtime refuses adoption after its approval lapses.
    ///
    /// Every poll of a `Live` original also probes it, paced like
    /// [`Self::probe`] (which a driver may still call; it coalesces), so the
    /// watch that gates [`Self::promote`] stays fresh on an idle original that
    /// answers, whatever the driver does.
    pub fn poll(&mut self) -> Result<Vec<Receipt>> {
        let result = (|| {
            self.actor_clock()?;
            self.guard()?;
            if !self.original_live() {
                return Ok(vec![]);
            }
            self.drain_network()?;
            // The standby probes the original itself on every poll, paced to
            // `PROBE_MIN_GAP_MS`, so a driver that never calls `probe` cannot
            // let its watch expire on an original that is merely idle (or
            // lose Fray's stall deferral, which needs a recent probe) and so
            // cause a false takeover. Queued here, it goes out below.
            {
                let now_ms = self.actor_clock()?;
                if self.original_live() && !self.probe_coalesced(now_ms) {
                    self.actor.probe(now_ms)?;
                    self.last_probe_ms = Some(now_ms);
                }
            }
            let mut installed = Vec::new();
            for _ in 0..MAX_BATCH {
                self.guard()?;
                if !self.original_live() {
                    return Ok(installed);
                }
                let current = self.actor_clock()?;
                let Self {
                    descriptor,
                    actor,
                    network,
                    ingress,
                    admission,
                    keys,
                    persona,
                    presence,
                    activity,
                    restores,
                    seatless,
                    ..
                } = self;
                let received = ingress.poll(|wire| {
                    let result = actor.receive_classified(
                        wire,
                        current,
                        keys,
                        *activity,
                        |candidate, _, previous| {
                            own_link(network, descriptor, admission, persona)?;
                            *restores += 1;
                            let validated = validate_candidate_cached(
                                &descriptor.root,
                                candidate,
                                previous,
                                seatless,
                                || standby_services(keys, admission, *presence),
                            )?;
                            own_link(network, descriptor, admission, persona)?;
                            Ok(validated)
                        },
                    );
                    match result {
                        // Not consumed: the frame stays queued for a later poll.
                        Err(StandbyFault::Frame(Error::RateLimited)) => Err(Error::RateLimited),
                        result => Ok(result),
                    }
                })?;
                let receipt = match received {
                    None => break,
                    Some(Ok(receipt)) => receipt,
                    // The only non-latching receive error: Fray's named
                    // protocol rejection of the original's frame, provided
                    // the standby itself is still healthy.
                    Some(Err(StandbyFault::Frame(_))) if self.guard().is_ok() => {
                        self.original = OriginalLink::Rejected;
                        return Ok(installed);
                    }
                    // Every standby-side fault latches.
                    Some(Err(fault)) => return Err(fault.into_error()),
                };
                self.guard()?;
                if receipt.is_some() {
                    // The installed image is the candidate validated last
                    // (or an identical retry of it, answered without restore).
                    if let Some(activity) = self.seatless.accepted_activity() {
                        self.activity = activity;
                    }
                }
                installed.extend(receipt);
            }
            for _ in 0..MAX_BATCH {
                self.guard()?;
                if !self.original_live() {
                    break;
                }
                let current = self.actor_clock()?;
                let Some(wire) = self.actor.poll_send(current)? else {
                    break;
                };
                self.network.send_reliable(self.peer, wire);
            }
            if !installed.is_empty() {
                self.certify_warm()?;
            }
            self.flush_warm();
            self.actor_clock()?;
            Ok(installed)
        })();
        self.latch(result)
    }
    /// Queue the installed receipt's signed membership certificate on every
    /// prepared roster link. A link that cannot take it is closed (that
    /// client loses its protection, never the room). So is the link of a key
    /// the installed membership no longer holds (a departed member): it gets
    /// no later certificate, and no `Promote` at a takeover.
    fn certify_warm(&mut self) -> Result<()> {
        use crate::transport::HostTransport;
        if self.warm.is_empty() {
            return Ok(());
        }
        let certificate = self.actor.membership_certificate(&self.keys)?;
        let departed: Vec<PeerKey> = self
            .warm
            .iter()
            .filter(|(_, c)| !certificate.members.iter().any(|m| m.key == Some(c.remote_key())))
            .map(|(&p, _)| p)
            .collect();
        for peer in departed {
            self.warm.remove(&peer);
            self.network.disconnect(peer);
        }
        let certificate = certificate.encode(&self.descriptor.root)?;
        let mut failed = Vec::new();
        for (&peer, channel) in &mut self.warm {
            if channel.enqueue(PacketKind::Control, &certificate).is_err() {
                failed.push(peer);
            }
        }
        for peer in failed {
            self.warm.remove(&peer);
            self.network.disconnect(peer);
        }
        self.certificates_sent += 1;
        Ok(())
    }
    /// Release paced frames on the prepared roster links.
    fn flush_warm(&mut self) {
        use crate::transport::HostTransport;
        let now_ms = self.clock.now_ms();
        let mut failed = Vec::new();
        for (&peer, channel) in &mut self.warm {
            loop {
                match channel.poll_send(now_ms) {
                    Ok(Some(wire)) => self.network.send_reliable(peer, wire),
                    Ok(None) => break,
                    Err(_) => {
                        failed.push(peer);
                        break;
                    }
                }
            }
        }
        for peer in failed {
            self.warm.remove(&peer);
            self.network.disconnect(peer);
        }
    }
    /// Close term 0 at the last installed commit and sign `Promote`. Requires
    /// an expired watch or a `Left` original transport, plus the standby's own
    /// current admission. A latched standby cannot promote. Refusals before
    /// the actor is consumed return the standby unchanged. Frames already
    /// queued are classified here; nothing more is drained from the network
    /// (the promoted poll classifies later frames identically).
    ///
    /// The watch time is a fresh sample of the runner clock: no caller time
    /// can expire the watch. [`PromotedStandby::promoted_at_ms`] reports it.
    pub fn promote(mut self) -> std::result::Result<PromotedStandby, PromoteRefused> {
        let now_ms = self.clock.now_ms();
        let checked = (|| {
            if self.failure.is_some() || self.actor.failure().is_some() {
                return Err(Error::Closed);
            }
            if now_ms < self.last_ms {
                return Err(Error::Invalid("backwards standby runtime clock"));
            }
            self.guard()?;
            let left = self.original == OriginalLink::Left;
            if !left && !self.actor.expired(now_ms)? {
                return Err(Error::Stale);
            }
            Ok(left)
        })();
        let left = match checked {
            Ok(left) => left,
            Err(error) => {
                return Err(PromoteRefused {
                    error,
                    standby: Some(Box::new(self)),
                })
            }
        };
        self.last_ms = now_ms;
        let refused = |error| PromoteRefused {
            error,
            standby: None,
        };
        let (recovery, channel) = self
            .actor
            .begin_recovery(&self.keys, now_ms, left)
            .map_err(refused)?;
        own_admission(&self.admission, &self.persona).map_err(refused)?;
        let session = channel.binding().session;
        let mut promoted = PromotedStandby {
            recovery,
            descriptor: self.descriptor,
            channel,
            session,
            network: self.network,
            peer: self.peer,
            ingress: self.ingress,
            pending: self.pending,
            admission: self.admission,
            persona: self.persona,
            obsolete: ObsoleteIngress::default(),
            original: self.original,
            last_ms: now_ms,
            warm: self.warm,
            promoted_at_ms: now_ms,
            clock: self.clock,
        };
        promoted
            .obsolete
            .retain(promoted.session, &mut promoted.ingress)
            .map_err(refused)?;
        Ok(promoted)
    }
}

/// The promoted standby: Fray's owned `Recovery` at the closed frontier plus
/// the warm original link now in term 1. Its poll delivers the signed
/// `Promote` to a still-admitted original and filters term-0 traffic; remaining
/// term-1 frames are retained for the original's retained-client recovery.
/// Recovery state is advanced with the `recover_*` adapters against `recovery`.
pub struct PromotedStandby {
    pub recovery: Recovery,
    descriptor: Descriptor,
    channel: Channel,
    session: SessionId,
    network: crate::net::QuicHost,
    peer: PeerKey,
    ingress: ReceiveQueue,
    pending: super::lobby::BootstrapEvents,
    admission: PersonaCheck,
    persona: crate::PeerPersona,
    obsolete: ObsoleteIngress,
    original: OriginalLink,
    last_ms: u64,
    warm: BTreeMap<PeerKey, Channel>,
    promoted_at_ms: u64,
    clock: RunnerClock,
}
/// The promoted standby's warm link for the retained-client path. `ingress`
/// holds only frames which passed the obsolete filter; use `intake` for more.
/// The original's departure is visible only through `original`
/// ([`OriginalLink::Left`]), never as a game event. Every other listener event
/// (early roster events from before promotion and later ones) stays in
/// arrival order in a bounded queue.
pub struct StandbyRecoveryLink {
    pub recovery: Recovery,
    pub network: crate::net::QuicHost,
    pub peer: PeerKey,
    pub channel: Channel,
    pub ingress: ReceiveQueue,
    pub admission: PersonaCheck,
    pub obsolete: ObsoleteIngress,
    pub original: OriginalLink,
    pending: super::lobby::BootstrapEvents,
    warm: BTreeMap<PeerKey, Channel>,
}
impl StandbyRecoveryLink {
    /// Move later frames from the original into `ingress` through the filter,
    /// record its departure in `original`, and move every other event into
    /// the ordered event queue.
    pub fn intake(&mut self) -> Result<()> {
        use crate::transport::HostTransport;
        let session = self.channel.binding().session;
        for _ in 0..MAX_BATCH {
            let Some(event) = self.network.poll() else {
                break;
            };
            if let Some(bytes) = route(
                event,
                self.peer,
                &mut self.original,
                &mut self.pending,
                &mut self.network,
            )? {
                if self.obsolete.keep(session, &bytes) {
                    self.ingress.enqueue(bytes)?;
                }
            }
        }
        Ok(())
    }
    /// Listener events carried across promotion, oldest first.
    pub fn events(&self) -> impl Iterator<Item = &HostNetEvent> {
        self.pending.events.iter()
    }
    /// Hand the carried events to their consumer, oldest first.
    pub fn take_events(&mut self) -> Vec<HostNetEvent> {
        std::mem::take(&mut self.pending).events.into()
    }
}
impl StandbyRecoveryLink {
    /// For remote-survivor recovery: the owned `Recovery`, the standby's
    /// listener (which carries the roster's prepared control links), the
    /// original's peer, the game's admission check, and the carried listener
    /// events, oldest first. The original's own warm link is dropped here.
    pub fn into_survivor_parts(
        mut self,
    ) -> (
        Recovery,
        crate::net::QuicHost,
        PeerKey,
        PersonaCheck,
        Vec<HostNetEvent>,
        BTreeMap<PeerKey, Channel>,
    ) {
        let events = self.take_events();
        (
            self.recovery,
            self.network,
            self.peer,
            self.admission,
            events,
            self.warm,
        )
    }
}
impl PromotedStandby {
    /// The runner-clock time the promotion used: its watch sample and the
    /// time Fray's recovery began at.
    pub fn promoted_at_ms(&self) -> u64 {
        self.promoted_at_ms
    }
    /// The device's runner clock, for downstream recovery times on the same
    /// timebase as [`Self::promoted_at_ms`].
    pub fn clock(&self) -> RunnerClock {
        self.clock
    }
    pub fn obsolete(&self) -> ObsoleteIngress {
        self.obsolete
    }
    /// Term-1 frames retained, in order, for the retained-client path.
    pub fn retained_bytes(&self) -> usize {
        self.ingress.queued_bytes()
    }
    pub fn original(&self) -> OriginalLink {
        self.original
    }
    pub fn pending_events(&self) -> usize {
        self.pending.events.len()
    }
    /// Traffic from peers other than the original, dropped or closed
    /// without latching (see [`super::lobby::PeerIngress`]).
    pub fn peer_ingress(&self) -> super::lobby::PeerIngress {
        self.pending.peers
    }
    pub fn tls(&self) -> [u8; 32] {
        self.channel.tls()
    }
    /// Hand the warm link to the retained-client recovery owner.
    pub fn into_link(self) -> StandbyRecoveryLink {
        StandbyRecoveryLink {
            recovery: self.recovery,
            network: self.network,
            peer: self.peer,
            channel: self.channel,
            ingress: self.ingress,
            admission: self.admission,
            obsolete: self.obsolete,
            original: self.original,
            pending: self.pending,
            warm: self.warm,
        }
    }
    /// Intake and classify warm-link frames, then release queued term-1 sends
    /// (initially the signed `Promote`) only to an original that is still
    /// `Live` and admitted. A lost or unauthorized original receives nothing.
    pub fn poll(&mut self, now_ms: u64) -> Result<()> {
        use crate::transport::HostTransport;
        if now_ms < self.last_ms {
            return Err(Error::Invalid("backwards promoted standby clock"));
        }
        self.last_ms = now_ms;
        own_link(
            &self.network,
            &self.descriptor,
            &self.admission,
            &self.persona,
        )?;
        for _ in 0..MAX_BATCH {
            let Some(event) = self.network.poll() else {
                break;
            };
            if let Some(bytes) = route(
                event,
                self.peer,
                &mut self.original,
                &mut self.pending,
                &mut self.network,
            )? {
                if self.obsolete.keep(self.session, &bytes) {
                    self.ingress.enqueue(bytes)?;
                }
            }
        }
        if self.original != OriginalLink::Live {
            return Ok(());
        }
        if !original_admitted(&self.network, &self.descriptor, self.peer, &self.admission) {
            self.original = OriginalLink::Unauthorized;
            return Ok(());
        }
        for _ in 0..MAX_BATCH {
            let Some(wire) = self.channel.poll_send(now_ms)? else {
                break;
            };
            self.network.send_reliable(self.peer, wire);
        }
        Ok(())
    }
}

/// The standby device's own human seat as a local recovery survivor. It owns
/// that seat's actual `ClientSession` and its delivery and intent journals,
/// the same journals a `PlayerEndpoint` keeps from arming. Recovery uses
/// them in three steps, all at frozen authority time C:
/// 1. [`Self::retain`] reports the seat's actual cut while collecting.
/// 2. [`Self::replay`] applies the seat's committed replay through
///    `ClientSession::migration_recovery_step`, exactly once per output
///    sequence (the delivery journal skips duplicates and refuses gaps and
///    conflicts), then acknowledges it with `acknowledge_outputs` and
///    `commit_delivery_acks`.
/// 3. [`Self::seal`] seals the seat's whole intent tail and supplies every
///    unhandled intent, so Fray drains each one once.
pub struct OwnSeat {
    player: u64,
    root: decented_net::migration::Root,
    client: crate::client::ClientSession,
    delivery: DeliveryJournal,
    intents: IntentJournal,
    /// The seat's last frame before the freeze, fixed by [`Self::ready`].
    frozen_local: Option<u64>,
    /// [`Self::resumed`] rebased the seat (and its device bot) to C.
    resumed: bool,
    /// A refused `Resume` rebase: the seat stays paused with this diagnostic.
    paused: Option<Error>,
}
/// What one [`OwnSeat::replay`] call changed.
#[derive(Debug, Default)]
pub struct OwnSeatReplay {
    /// Reliable outputs newly applied by the seat's client (duplicates skipped).
    pub applied: usize,
    /// The client's own session events from those outputs.
    pub events: Vec<crate::SessionEvent>,
    /// The committed delivery watermark, when it moved.
    pub receipt: Option<Receipt>,
}
impl OwnSeat {
    /// The seat's journals are exactly those its armed `PlayerEndpoint` kept
    /// since arming. The endpoint is consumed: it must be armed under exactly
    /// the standby's `descriptor` (the pair's signed context, signatures
    /// included) for the standby's own seat, and `client` must already be
    /// bound to it (`ClientSession::migration_bind_endpoint`).
    ///
    /// Contract: `endpoint` must be the endpoint of the seat's own route, the
    /// one that carried its traffic since arming (normally
    /// `ClientPlayerRoute::into_parts`). An identical endpoint built from the
    /// same descriptor and the standby's private shared sender cannot be told
    /// apart here; it starts with empty journals, so passing one would drop
    /// the seat's in-flight intents and delivery state.
    pub fn new(
        descriptor: &Descriptor,
        client: crate::client::ClientSession,
        endpoint: PlayerEndpoint,
    ) -> Result<Self> {
        let root = &descriptor.root;
        let member = root
            .members
            .iter()
            .find(|m| m.key == Some(root.standby))
            .ok_or(Error::Unauthorized)?;
        if endpoint.descriptor() != descriptor
            || endpoint.player() != member.player
            || client.my_slot() != Some(member.seat)
            || !client.migration_bound_to(root)
        {
            return Err(Error::Unauthorized);
        }
        if endpoint.failure().is_some() {
            return Err(Error::Closed);
        }
        let (delivery, intents) = endpoint.journals();
        let delivery = DeliveryJournal::restore(&delivery.checkpoint()?)?;
        let intents = IntentJournal::restore(&intents.checkpoint()?)?;
        Ok(Self {
            player: member.player,
            root: root.clone(),
            client,
            delivery,
            intents,
            frozen_local: None,
            resumed: false,
            paused: None,
        })
    }
    pub fn player(&self) -> u64 {
        self.player
    }
    pub fn client(&self) -> &crate::client::ClientSession {
        &self.client
    }
    pub fn journals(&self) -> (&DeliveryJournal, &IntentJournal) {
        (&self.delivery, &self.intents)
    }
    /// After `Resume`: the seat's player, client and journals, for the
    /// successor's local seat. Refused until [`Self::resumed`] rebased it
    /// (with its diagnostic, if that rebase was refused).
    pub(super) fn into_parts(
        self,
    ) -> Result<(
        u64,
        crate::client::ClientSession,
        DeliveryJournal,
        IntentJournal,
    )> {
        if let Some(error) = self.paused {
            return Err(error);
        }
        if !self.resumed {
            return Err(Error::Gap);
        }
        Ok((self.player, self.client, self.delivery, self.intents))
    }
    /// While collecting: retain this seat's actual applied output and intent
    /// tail, never a watermark assumed on its behalf.
    pub fn retain(&self, recovery: &mut Recovery, now_ms: u64) -> Result<()> {
        recovery.retain_local(
            self.player,
            self.delivery.applied(),
            self.intents.tail(),
            now_ms,
        )
    }
    /// Apply this seat's records from `records` (normally `recovery.replay()`;
    /// other recipients are ignored) and commit the seat's delivery
    /// watermark. Delivering the same records again applies nothing. Lossy
    /// views are not replayed, as for restored bots. `local_ms` is the
    /// device's actual local time for presence; field time stays at C.
    ///
    /// Each chunk of at most `MAX_BATCH` outputs is one client transaction:
    /// its journals change only with the client. A failure leaves the seat at
    /// its last whole chunk and is safe to retry.
    pub fn replay(
        &mut self,
        recovery: &mut Recovery,
        keys: &decented_net::Keys,
        local_ms: u64,
        records: &[CertifiedOutput],
    ) -> Result<OwnSeatReplay> {
        if records.len() > MAX_OUTBOX_RECORDS {
            return Err(Error::Bounds);
        }
        let context = recovery.root().context()?;
        let promotion = recovery.promotion().clone();
        self.hand_off(&promotion)?;
        let receipt = recovery.sequencer().receipt().clone();
        let mut own = Vec::new();
        for record in records {
            if record.output.recipient != self.player {
                continue;
            }
            super::check_recovery_record(&context, &promotion, &receipt, record)?;
            if record.output.delivery == Delivery::Reliable {
                own.push(record);
            }
        }
        let logical_ms = recovery.logical_ms();
        let mut result = OwnSeatReplay::default();
        for chunk in own.chunks(MAX_BATCH) {
            let mut delivery = DeliveryJournal::restore(&self.delivery.checkpoint()?)?;
            let mut intents = IntentJournal::restore(&self.intents.checkpoint()?)?;
            let mut incoming = Vec::new();
            for record in chunk {
                delivery.apply_certified(&context, self.player, record, |bytes| {
                    incoming.push(crate::transport::ClientNetEvent::Reliable(bytes.to_vec()));
                    Ok(())
                })?;
            }
            if incoming.is_empty() {
                continue;
            }
            let batch = self.client.migration_recovery_step(
                &mut intents,
                local_ms,
                logical_ms,
                &incoming,
                None,
            )?;
            self.delivery = delivery;
            self.intents = intents;
            result.applied += incoming.len();
            result.events.extend(batch.events);
        }
        recovery.acknowledge_outputs(self.player, self.delivery.applied())?;
        result.receipt = recovery.commit_delivery_acks(keys)?;
        Ok(result)
    }
    /// At the recovery barrier: confirm this seat's final journals and its
    /// bounded clock correction (its host-time estimate at `frozen_local`,
    /// its last frame before the freeze, minus C), then rebase its client so
    /// host time at `local_ms` reads C. Fray refuses a correction over 250 ms
    /// before the client is touched; the session then stays paused.
    pub fn ready(
        &mut self,
        barrier: &mut decented_net::migration::RecoveryBarrier,
        frozen_local: u64,
        local_ms: u64,
        now_ms: u64,
    ) -> Result<i64> {
        let logical_ms = barrier.promotion().final_receipt.logical_ms;
        let delta = self.client.migration_clock_delta(frozen_local, logical_ms);
        self.ready_with(barrier, frozen_local, delta, local_ms, now_ms)
    }
    /// As [`Self::ready`], with the host time the seat's last stepped frame
    /// (at `frozen_local`) recorded: the correction is `frozen_host` minus C,
    /// whatever a sync round completing since, or the lead bound
    /// ([`super::MAX_LEAD_MS`]) on a frame received since, did to the clock.
    /// The seat keeps running a whole client frame for each output it
    /// receives while frozen, so its clock can move after its last step.
    pub fn ready_at_host(
        &mut self,
        barrier: &mut decented_net::migration::RecoveryBarrier,
        frozen_local: u64,
        frozen_host: u64,
        local_ms: u64,
        now_ms: u64,
    ) -> Result<i64> {
        let logical_ms = barrier.promotion().final_receipt.logical_ms;
        let delta = (frozen_host as i64).saturating_sub(logical_ms as i64);
        self.ready_with(barrier, frozen_local, delta, local_ms, now_ms)
    }
    /// [`Self::ready`] for a seat nobody stepped up to the freeze: its player
    /// left, or its own link dropped while the room committed on. Its last
    /// frame is then no correction point (its host-time estimate there reads
    /// as far behind C as the seat sat idle), so it confirms no correction
    /// and is rebased so host time at `local_ms` reads C, frozen there.
    pub fn ready_unplayed(
        &mut self,
        barrier: &mut decented_net::migration::RecoveryBarrier,
        local_ms: u64,
        now_ms: u64,
    ) -> Result<()> {
        self.ready_with(barrier, local_ms, 0, local_ms, now_ms)
            .map(|_| ())
    }
    fn ready_with(
        &mut self,
        barrier: &mut decented_net::migration::RecoveryBarrier,
        frozen_local: u64,
        delta: i64,
        local_ms: u64,
        now_ms: u64,
    ) -> Result<i64> {
        let logical_ms = barrier.promotion().final_receipt.logical_ms;
        self.hand_off(barrier.promotion())?;
        barrier.retain_local(self.player, &self.delivery, &self.intents, delta, now_ms)?;
        self.client
            .migration_rebase_clock(local_ms, logical_ms, delta)
            .map_err(Error::Invalid)?;
        self.frozen_local = Some(frozen_local);
        Ok(delta)
    }
    /// At `Resume`: re-anchor the seat's clock so host time at `local_ms`
    /// reads C, and rebase the device's bot (`hands`, when a bot drives the
    /// seat) from the frozen point given to [`Self::ready`]. All checks run
    /// before either changes; the session continues from the next tick at
    /// receipt. Exactly once, after `ready`; a refused rebase leaves the
    /// seat paused with its diagnostic.
    pub fn resumed(
        &mut self,
        logical_ms: u64,
        local_ms: u64,
        hands: Option<&mut crate::BotPlayer>,
    ) -> Result<()> {
        if let Some(error) = &self.paused {
            return Err(error.clone());
        }
        if self.resumed {
            return Err(Error::Stale);
        }
        let frozen_local = self.frozen_local.ok_or(Error::Gap)?;
        if let Err(error) = super::players::resume_rebase(
            &mut self.client,
            hands,
            frozen_local,
            local_ms,
            logical_ms,
        ) {
            self.paused = Some(error.clone());
            return Err(error);
        }
        self.resumed = true;
        Ok(())
    }
    /// The diagnostic of a refused `Resume` rebase, while paused by it.
    pub fn paused(&self) -> Option<&Error> {
        self.paused.as_ref()
    }
    /// Move the seat client's host trust to the promoted standby, whose
    /// successor signs the presence epochs this seat verifies, before any
    /// replayed output reaches it. Repeating it under the same promotion
    /// changes nothing.
    fn hand_off(&mut self, promotion: &decented_net::migration::Promotion) -> Result<()> {
        self.client
            .migration_authority_handoff(&self.root, promotion)
    }
    /// For an input round: release intents the committed history already
    /// handled, seal the seat's whole tail and supply every unhandled intent.
    /// Supplying the same tail again is a no-op in Fray.
    pub fn seal(&mut self, recovery: &mut Recovery) -> Result<()> {
        let handled = recovery
            .histories()
            .get(&self.player)
            .ok_or(Error::Unauthorized)?
            .handled();
        if handled > self.intents.acknowledged() {
            self.intents.acknowledge(handled)?;
        }
        recovery.seal_inputs(self.player, self.intents.tail())?;
        for (sequence, bytes) in self.intents.pending() {
            recovery.supply(self.player, sequence, bytes.to_vec())?;
        }
        Ok(())
    }
}
