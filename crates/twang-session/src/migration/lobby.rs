//! Explicit consent and admitted initial-state transport for real Twang rooms.
//! App callers own the frozen lobby boundary; no private state reaches a backup
//! before it signs the exact descriptor. Runtime services stay local.

use super::*;
use decented_net::migration::{
    Descriptor, Member, ResourceLimits, Root, SessionImage, SessionMember,
};

pub struct LobbyOffer {
    descriptor: Descriptor,
    image: SessionImage,
    admission: PersonaCheck,
}
pub struct ConsentedLobby {
    descriptor: Descriptor,
    image: SessionImage,
    admission: PersonaCheck,
}
fn builtin_content() -> Result<Hash> {
    let mut bytes = b"twang/builtin-content/v1".to_vec();
    bytes.push(0);
    bytes.push(crate::proto::PROTO_VERSION);
    bytes.extend(SCHEMA.to_be_bytes());
    state_hash(&bytes)
}
impl LobbyOffer {
    /// The caller freezes ordinary output first. Bot arming checks that all
    /// ordered local traffic has drained. Failure leaves the room paused.
    pub fn prepare(
        host: &mut HostAuthority,
        bots: &mut crate::BotCrew,
        network: &crate::net::QuicHost,
        keys: &decented_net::Keys,
        selected_peer: PeerKey,
        security_ms: u64,
    ) -> Result<Self> {
        let handle = network.handle().ok_or(Error::Closed)?;
        let original = keys.public_key().to_bytes();
        if handle.runtime_key().to_bytes() != original {
            return Err(Error::Unauthorized);
        }
        if host.phase != super::super::HostPhase::Lobby
            || host.lobby_dirty
            || !host.pending.is_empty()
            || host.migration_clock_anchor.is_some()
            || bots.migration_is_armed()
        {
            return Err(Error::Closed);
        }
        let admission = host
            .cfg
            .require_persona
            .clone()
            .ok_or(Error::Unauthorized)?;
        let standby = network.migration_peer_key(selected_peer, &admission)?;
        if standby == original
            || host.cfg.host_pubkey.is_some_and(|k| k != original)
            || host.controller_pubkey.is_some_and(|k| k != original)
            || host.authority_pubkey.is_some_and(|k| k != original)
            || host.presence.as_ref().is_some_and(|p| p.pubkey != original)
        {
            return Err(Error::Unauthorized);
        }
        let binding = checkpoint(host)?.0;
        let mut members = Vec::with_capacity(host.players.len());
        let mut routes = Vec::with_capacity(host.players.len());
        let mut session_members = Vec::with_capacity(host.players.len());
        let mut local_humans = 0;
        for player in host.players.values() {
            let peer = player.peer.ok_or(Error::Invalid("inactive lobby seat"))?;
            let key = if player.bot {
                None
            } else {
                let persona = player.persona.as_ref().ok_or(Error::Unauthorized)?;
                admission
                    .check(Some(persona))
                    .map_err(|_| Error::Unauthorized)?;
                let proven = if peer >= crate::transport::LOCAL_BASE {
                    local_humans += 1;
                    original
                } else {
                    network.migration_peer_key(peer, &admission)?
                };
                if persona.pubkey != proven {
                    return Err(Error::Unauthorized);
                }
                Some(proven)
            };
            let id = u64::from(player.slot) + 1;
            members.push(Member {
                player: id,
                seat: player.slot,
                key,
            });
            routes.push((id, peer));
            session_members.push(SessionMember {
                player: id,
                seat: player.slot,
                key,
                logical_peer: peer,
            });
        }
        if local_humans > 1 {
            return Err(Error::Invalid("migration local player mapping"));
        }
        members.sort_by_key(|m| m.player);
        session_members.sort_by_key(|m| m.player);
        let created_day = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| Error::Invalid("UTC before epoch"))?
            .as_secs()
            / 86400;
        let root = Root {
            session: decented_net::migration::fresh_session()?,
            app: crate::net::APP_TAG.into(),
            transport_version: 7,
            game_version: u32::from(crate::proto::PROTO_VERSION),
            checkpoint_version: SCHEMA,
            host: original,
            standby,
            controller: original,
            code: decented_net::migration::room_code_hash(handle.code())?,
            created_day,
            roster_revision: 1,
            members,
            config: binding.config,
            content: builtin_content()?,
            limits: ResourceLimits::default(),
        };
        root.validate()?;
        host.migration_arm_clock(security_ms)?;
        host.controller_pubkey = Some(original);
        host.authority_pubkey = Some(original);
        bots.migration_arm(&root.context()?, &session_members, true)?;
        let (after_binding, game) = checkpoint_batch(host, bots, RunnerLayout::Mux)?;
        if after_binding != binding {
            return Err(Error::Conflict);
        }
        let image =
            SessionImage::initial(&root, &routes, game, u64::from(host.match_count), host.now)?;
        super::validate_initial(
            &root,
            &image,
            Services {
                admission: host.cfg.require_persona.clone(),
                presence: host
                    .presence
                    .as_ref()
                    .map(|_| crate::presence::signer_from_keys(keys)),
            },
        )?;
        Ok(Self {
            descriptor: Descriptor::offer(root, keys)?,
            image,
            admission,
        })
    }
    pub fn descriptor(&self) -> &Descriptor {
        &self.descriptor
    }
    pub fn initial_hash(&self) -> Result<Hash> {
        state_hash(&self.image.encode(&self.descriptor.root)?)
    }
    pub fn accept(
        self,
        host: &HostAuthority,
        bots: &crate::BotCrew,
        network: &crate::net::QuicHost,
        peer: PeerKey,
        consent: Descriptor,
    ) -> Result<ConsentedLobby> {
        let handle = network.handle().ok_or(Error::Closed)?;
        if handle.runtime_key().to_bytes() != self.descriptor.root.host
            || decented_net::migration::room_code_hash(handle.code())? != self.descriptor.root.code
            || network.migration_peer_key(peer, &self.admission)? != self.descriptor.root.standby
            || consent.root != self.descriptor.root
            || consent.host_signature != self.descriptor.host_signature
        {
            return Err(Error::Unauthorized);
        }
        consent.verify()?;
        let (binding, game) = checkpoint_batch(host, bots, RunnerLayout::Mux)?;
        if host.phase != super::super::HostPhase::Lobby
            || !host.pending.is_empty()
            || binding.config != self.image.config
            || game != self.image.game
            || host.now != self.image.logical_ms
            || u64::from(host.match_count) != self.image.match_id
        {
            return Err(Error::Conflict);
        }
        for member in &self.image.members {
            if member.key.is_some()
                && member.logical_peer < crate::transport::LOCAL_BASE
                && Some(network.migration_peer_key(member.logical_peer, &self.admission)?)
                    != member.key
            {
                return Err(Error::Unauthorized);
            }
        }
        Ok(ConsentedLobby {
            descriptor: consent,
            image: self.image,
            admission: self.admission,
        })
    }
}

impl ConsentedLobby {
    pub fn descriptor(&self) -> &decented_net::migration::Descriptor {
        &self.descriptor
    }
    pub fn initial_hash(&self) -> Result<Hash> {
        state_hash(&self.image.encode(&self.descriptor.root)?)
    }
    pub fn logical_ms(&self) -> u64 {
        self.image.logical_ms
    }

    pub fn into_activation(
        self,
        network: crate::net::QuicClient,
        now_ms: u64,
    ) -> Result<LobbyActivation> {
        let (local, remote) = network.migration_keys(&self.admission)?;
        if local != self.descriptor.root.host || remote != self.descriptor.root.standby {
            return Err(Error::Unauthorized);
        }
        let policy = decented_net::migration::EndpointPolicy {
            descriptor: self.descriptor.clone(),
            role: decented_net::migration::LinkRole::Standby,
            promotion: None,
            membership: None,
        };
        let channel = network.migration_channel(&policy, &self.admission)?;
        let source = decented_net::migration::ActivationSource::new(
            self.descriptor,
            self.image,
            channel,
            now_ms,
        )?;
        Ok(LobbyActivation {
            source,
            network,
            ingress: Default::default(),
            local,
            remote,
            admission: self.admission,
            ready: false,
            failed: false,
        })
    }
}

/// Owns the admitted pair link during initial disclosure. No queued frame or
/// raw source escapes before admission is rechecked. Expiry/disconnect latches
/// failure, so a later UI call cannot resume an expired activation.
pub struct LobbyActivation {
    source: decented_net::migration::ActivationSource,
    network: crate::net::QuicClient,
    ingress: decented_net::migration::ReceiveQueue,
    local: [u8; 32],
    remote: [u8; 32],
    ready: bool,
    admission: PersonaCheck,
    failed: bool,
}
pub struct PrimaryBootstrap {
    pub admission: PersonaCheck,
    pub primary: decented_net::migration::Primary,
    pub armed: decented_net::migration::Armed,
    pub channel: decented_net::migration::Channel,
    pub network: crate::net::QuicClient,
    pub ingress: decented_net::migration::ReceiveQueue,
}
impl LobbyActivation {
    /// `Armed` and the standby's index-0 membership certificate, which Fray
    /// sends directly after it: the original's routes need that certificate
    /// from the start, so activation is not complete without it.
    fn complete(&self) -> bool {
        self.ready && self.source.membership_certificate().is_some()
    }
    fn check_admission(&self) -> Result<()> {
        if self.failed {
            return Err(Error::Closed);
        }
        if self.network.migration_keys(&self.admission)? != (self.local, self.remote) {
            return Err(Error::Unauthorized);
        }
        Ok(())
    }
    pub fn initial_hash(&self) -> Result<Hash> {
        self.source.initial_hash()
    }
    pub fn acknowledge(
        &mut self,
        ack: decented_net::migration::CapabilityAck,
        now_ms: u64,
    ) -> Result<()> {
        let result = self
            .check_admission()
            .and_then(|()| self.source.acknowledge(ack, now_ms));
        if result.is_err() {
            self.failed = true;
        }
        result
    }
    pub fn poll(&mut self, now_ms: u64) -> Result<bool> {
        use crate::transport::{ClientNetEvent, ClientTransport};
        let result = (|| {
            self.check_admission()?;
            for _ in 0..decented_net::migration::MAX_BATCH {
                let Some(event) = self.network.poll() else {
                    break;
                };
                match event {
                    ClientNetEvent::Reliable(bytes) => self.ingress.enqueue(bytes)?,
                    ClientNetEvent::Progress(_) => {}
                    _ => return Err(Error::Closed),
                }
            }
            for _ in 0..decented_net::migration::MAX_BATCH {
                let Some(ready) = self
                    .ingress
                    .poll(|bytes| self.source.receive(bytes, now_ms))?
                else {
                    break;
                };
                self.ready |= ready;
            }
            for _ in 0..decented_net::migration::MAX_BATCH {
                // Actual UTC is re-read before every release, including after
                // parsing/validation. No caller-supplied UTC authorizes data.
                self.check_admission()?;
                let Some(bytes) = self.source.poll_send(now_ms)? else {
                    break;
                };
                self.network.send_reliable(bytes);
            }
            Ok(self.complete())
        })();
        if result.is_err() {
            self.failed = true;
        }
        result
    }
    pub fn finish(self, now_ms: u64) -> Result<PrimaryBootstrap> {
        self.check_admission()?;
        if !self.complete() {
            return Err(Error::Gap);
        }
        let armed = self.source.armed().ok_or(Error::Gap)?.clone();
        let (primary, channel) = self.source.finish(now_ms)?;
        Ok(PrimaryBootstrap {
            admission: self.admission,
            primary,
            armed,
            channel,
            network: self.network,
            ingress: self.ingress,
        })
    }
}

pub(super) fn check_standby_admission(
    network: &crate::net::QuicHost,
    descriptor: &decented_net::migration::Descriptor,
    peer: PeerKey,
    admission: &PersonaCheck,
    failed: bool,
) -> Result<()> {
    if failed {
        return Err(Error::Closed);
    }
    if network
        .handle()
        .ok_or(Error::Closed)?
        .runtime_key()
        .to_bytes()
        != descriptor.root.standby
        || network.migration_peer_key(peer, admission)? != descriptor.root.host
    {
        return Err(Error::Unauthorized);
    }
    Ok(())
}

/// Live events one peer other than the original may hold in the standby's
/// carried event queue: its `Joined` plus any frames. A prepared roster link
/// carries nothing until the standby promotes (`ClientPlayerRoute::
/// prepare_standby`), so a peer over this budget is misbehaving. Nine control
/// links (the listener's cap) at this budget stay inside the queue's overall
/// bound of 512 records and 256 KiB.
pub const PEER_EVENT_RECORDS: usize = 32;
/// Frame bytes one such peer may hold in the carried event queue.
pub const PEER_EVENT_BYTES: usize = 16 * 1024;
/// Peers whose link was closed for overflow, remembered until their `Left`.
const CLOSED_PEERS: usize = 64;
/// Lossy datagrams one such peer may send before its link is closed (no
/// ban). A prepared roster link sends none, so this is slack only.
pub const PEER_LOSSY_DROPS: usize = 16;

/// Listener traffic from peers other than the original, handled without
/// latching the standby. Counted only; nothing here is a standby fault.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeerIngress {
    /// Lossy datagrams dropped (a prepared link sends none).
    pub lossy_dropped: usize,
    /// A peer's `Left` that removed its still-queued `Joined` and frames.
    pub churn_collapsed: usize,
    /// Links closed (no ban) because the peer exceeded its budget.
    pub links_closed: usize,
    /// Trailing frames from a link already closed for overflow.
    pub closed_dropped: usize,
}

/// What [`BootstrapEvents::admit_peer`] decided for one live event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PeerAdmit {
    Kept,
    Dropped,
    /// The peer exceeded its budget: close its link. Its events are purged.
    Close,
}

pub(super) fn event_peer(event: &crate::transport::HostNetEvent) -> PeerKey {
    use crate::transport::HostNetEvent;
    match event {
        HostNetEvent::Joined { peer, .. }
        | HostNetEvent::Left { peer }
        | HostNetEvent::Reliable { peer, .. }
        | HostNetEvent::Lossy { peer, .. } => *peer,
    }
}
fn event_bytes(event: &crate::transport::HostNetEvent) -> usize {
    use crate::transport::HostNetEvent;
    match event {
        HostNetEvent::Reliable { bytes, .. } | HostNetEvent::Lossy { bytes, .. } => bytes.len(),
        _ => 0,
    }
}

#[derive(Default)]
pub(super) struct BootstrapEvents {
    pub(super) events: std::collections::VecDeque<crate::transport::HostNetEvent>,
    bytes: usize,
    pub(super) peers: PeerIngress,
    closed: std::collections::BTreeSet<PeerKey>,
    /// Lossy datagrams dropped per live peer, forgotten at its `Left`.
    lossy: BTreeMap<PeerKey, usize>,
}
impl BootstrapEvents {
    /// Remove every queued event of `peer`, keeping the others in order.
    fn purge(&mut self, peer: PeerKey) {
        let mut freed = 0;
        self.events.retain(|event| {
            let keep = event_peer(event) != peer;
            if !keep {
                freed += event_bytes(event);
            }
            keep
        });
        self.bytes -= freed;
    }
    /// One live listener event from a peer other than the original. It never
    /// fails: lossy datagrams are dropped, a `Left` whose `Joined` is still
    /// queued removes both (connection churn collapses to nothing), and a
    /// peer over its own budget (or one whose event would overflow the shared
    /// queue) has its queued events purged and is returned as
    /// [`PeerAdmit::Close`], so the caller closes only that link.
    pub(super) fn admit_peer(&mut self, event: crate::transport::HostNetEvent) -> PeerAdmit {
        use crate::transport::HostNetEvent;
        let peer = event_peer(&event);
        match &event {
            HostNetEvent::Lossy { .. } if self.closed.contains(&peer) => {
                self.peers.closed_dropped += 1;
                return PeerAdmit::Dropped;
            }
            HostNetEvent::Lossy { .. } => {
                self.peers.lossy_dropped += 1;
                let tracked = self.lossy.len() < CLOSED_PEERS || self.lossy.contains_key(&peer);
                let drops = self.lossy.entry(peer).or_default();
                *drops += 1;
                // A peer that keeps sending datagrams (or one that cannot be
                // tracked) is closed like an over-budget peer.
                if !tracked || *drops > PEER_LOSSY_DROPS {
                    return self.close(peer);
                }
                return PeerAdmit::Dropped;
            }
            HostNetEvent::Left { .. } if self.closed.remove(&peer) => {
                self.lossy.remove(&peer);
                return PeerAdmit::Dropped;
            }
            HostNetEvent::Left { .. } => {
                self.lossy.remove(&peer);
                if self.events.iter().any(|e| event_peer(e) == peer) {
                    self.purge(peer);
                    self.peers.churn_collapsed += 1;
                    return PeerAdmit::Dropped;
                }
                // One per connection; its `Joined` was handed on already.
                return match self.push(event) {
                    Ok(()) => PeerAdmit::Kept,
                    Err(_) => PeerAdmit::Dropped,
                };
            }
            _ if self.closed.contains(&peer) => {
                self.peers.closed_dropped += 1;
                return PeerAdmit::Dropped;
            }
            _ => {}
        }
        let (records, bytes) = self
            .events
            .iter()
            .filter(|e| event_peer(e) == peer)
            .fold((0, 0), |(n, b), e| (n + 1, b + event_bytes(e)));
        if records < PEER_EVENT_RECORDS
            && bytes + event_bytes(&event) <= PEER_EVENT_BYTES
            && self.push(event).is_ok()
        {
            return PeerAdmit::Kept;
        }
        self.close(peer)
    }
    /// Purge `peer`'s queued events and ask the caller to close its link.
    fn close(&mut self, peer: PeerKey) -> PeerAdmit {
        self.purge(peer);
        self.lossy.remove(&peer);
        if self.closed.len() < CLOSED_PEERS {
            self.closed.insert(peer);
        }
        self.peers.links_closed += 1;
        PeerAdmit::Close
    }
    pub(super) fn push(&mut self, event: crate::transport::HostNetEvent) -> Result<()> {
        let bytes = event_bytes(&event);
        let next = self.bytes.checked_add(bytes).ok_or(Error::Bounds)?;
        if self.events.len() >= decented_net::migration::MAX_JOURNAL_RECORDS
            || next > decented_net::migration::MAX_JOURNAL_BYTES
        {
            return Err(Error::Bounds);
        }
        self.events.push_back(event);
        self.bytes = next;
        Ok(())
    }
}

/// Receiving half of the same explicit consent handoff. It owns the admitted
/// listener, so expired or lost pair admission cannot enter native restore.
/// Early roster-control events stay bounded and ordered for the armed runner.
pub struct LobbyStandby {
    descriptor: decented_net::migration::Descriptor,
    network: crate::net::QuicHost,
    peer: PeerKey,
    sink: decented_net::migration::ActivationSink,
    ingress: decented_net::migration::ReceiveQueue,
    pending: BootstrapEvents,
    started_ms: u64,
    admission: PersonaCheck,
    failed: bool,
}
impl LobbyStandby {
    /// Retained physical bytes, useful for local setup diagnostics.
    pub fn buffered_bytes(&self) -> usize {
        self.ingress.queued_bytes()
    }
    pub fn new(
        descriptor: decented_net::migration::Descriptor,
        network: crate::net::QuicHost,
        peer: PeerKey,
        now_ms: u64,
        admission: PersonaCheck,
    ) -> Result<Self> {
        descriptor.verify()?;
        check_standby_admission(&network, &descriptor, peer, &admission, false)?;
        let channel = network.migration_channel(peer, &admission)?;
        let sink =
            decented_net::migration::ActivationSink::new(descriptor.clone(), channel, now_ms)?;
        Ok(Self {
            admission,
            descriptor,
            network,
            peer,
            sink,
            ingress: Default::default(),
            pending: Default::default(),
            started_ms: now_ms,
            failed: false,
        })
    }
    pub fn poll(&mut self, now_ms: u64) -> Result<bool> {
        use crate::transport::{HostNetEvent, HostTransport};
        let result = (|| {
            check_standby_admission(
                &self.network,
                &self.descriptor,
                self.peer,
                &self.admission,
                self.failed,
            )?;
            self.sink.poll(now_ms)?;
            for _ in 0..decented_net::migration::MAX_BATCH {
                let Some(event) = self.network.poll() else {
                    break;
                };
                match event {
                    HostNetEvent::Reliable { peer, bytes } if peer == self.peer => {
                        self.ingress.enqueue(bytes)?
                    }
                    HostNetEvent::Left { peer } if peer == self.peer => return Err(Error::Closed),
                    HostNetEvent::Lossy { peer, .. } if peer == self.peer => {
                        return Err(Error::Unauthorized)
                    }
                    event => {
                        let peer = event_peer(&event);
                        if self.pending.admit_peer(event) == PeerAdmit::Close {
                            self.network.disconnect(peer);
                        }
                    }
                }
            }
            for _ in 0..decented_net::migration::MAX_BATCH {
                check_standby_admission(
                    &self.network,
                    &self.descriptor,
                    self.peer,
                    &self.admission,
                    false,
                )?;
                let Some(_) = self
                    .ingress
                    .poll(|bytes| self.sink.receive(bytes, now_ms))?
                else {
                    break;
                };
            }
            Ok(self.sink.ready())
        })();
        if result.is_err() {
            self.failed = true;
        }
        result
    }
    pub fn arm(
        self,
        keys: &decented_net::Keys,
        now_ms: u64,
        mut services: impl FnMut() -> Services,
    ) -> Result<ArmedLobbyStandby> {
        check_standby_admission(
            &self.network,
            &self.descriptor,
            self.peer,
            &self.admission,
            self.failed,
        )?;
        let root = &self.descriptor.root;
        let (sequencer, armed, channel) = self.sink.arm(keys, now_ms, |bytes| {
            check_standby_admission(
                &self.network,
                &self.descriptor,
                self.peer,
                &self.admission,
                false,
            )?;
            let image = decented_net::migration::SessionImage::decode(root, bytes)?;
            let mut supplied = services();
            supplied.admission = Some(self.admission.clone());
            if supplied
                .presence
                .as_ref()
                .is_some_and(|(key, _)| *key != root.standby)
            {
                return Err(Error::Unauthorized);
            }
            let validated = super::validate_initial(root, &image, supplied)?;
            check_standby_admission(
                &self.network,
                &self.descriptor,
                self.peer,
                &self.admission,
                false,
            )?;
            Ok(validated)
        })?;
        // Native validation may take time. A private signature produced during
        // it is discarded if the existing actual-UTC admission has expired.
        check_standby_admission(
            &self.network,
            &self.descriptor,
            self.peer,
            &self.admission,
            false,
        )?;
        Ok(ArmedLobbyStandby {
            admission: self.admission,
            descriptor: self.descriptor,
            network: self.network,
            peer: self.peer,
            sequencer,
            armed,
            channel,
            ingress: self.ingress,
            pending: self.pending,
            started_ms: self.started_ms,
            last_ms: now_ms,
            failed: false,
        })
    }
}

/// The initial certificate stays behind the same admission gate until its
/// framed bytes have been released. Handoff preserves the listener, channel
/// counters and any earlier roster-control traffic.
pub struct ArmedLobbyStandby {
    descriptor: decented_net::migration::Descriptor,
    network: crate::net::QuicHost,
    peer: PeerKey,
    sequencer: decented_net::migration::Sequencer,
    armed: decented_net::migration::Armed,
    channel: decented_net::migration::Channel,
    ingress: decented_net::migration::ReceiveQueue,
    pending: BootstrapEvents,
    started_ms: u64,
    last_ms: u64,
    admission: PersonaCheck,
    failed: bool,
}
pub struct StandbyBootstrap {
    pub original_peer: PeerKey,
    pub admission: PersonaCheck,
    pub sequencer: decented_net::migration::Sequencer,
    pub armed: decented_net::migration::Armed,
    pub channel: decented_net::migration::Channel,
    pub network: crate::net::QuicHost,
    pub ingress: decented_net::migration::ReceiveQueue,
    pub pending: std::collections::VecDeque<crate::transport::HostNetEvent>,
}
impl ArmedLobbyStandby {
    pub fn poll(&mut self, now_ms: u64) -> Result<bool> {
        use crate::transport::{HostNetEvent, HostTransport};
        let result = (|| {
            check_standby_admission(
                &self.network,
                &self.descriptor,
                self.peer,
                &self.admission,
                self.failed,
            )?;
            self.check_clock(now_ms)?;
            self.last_ms = now_ms;
            self.channel.expire(now_ms)?;
            for _ in 0..decented_net::migration::MAX_BATCH {
                let Some(event) = self.network.poll() else {
                    break;
                };
                match event {
                    HostNetEvent::Reliable { peer, bytes } if peer == self.peer => {
                        self.ingress.enqueue(bytes)?
                    }
                    event => {
                        let peer = event_peer(&event);
                        if self.pending.admit_peer(event) == PeerAdmit::Close {
                            self.network.disconnect(peer);
                        }
                    }
                }
            }
            for _ in 0..decented_net::migration::MAX_BATCH {
                check_standby_admission(
                    &self.network,
                    &self.descriptor,
                    self.peer,
                    &self.admission,
                    false,
                )?;
                let Some(bytes) = self.channel.poll_send(now_ms)? else {
                    break;
                };
                self.network.send_reliable(self.peer, bytes);
            }
            Ok(self.channel.queued_bytes() == 0)
        })();
        if result.is_err() {
            self.failed = true;
        }
        result
    }
    /// The pair link drops ([`ClientArming::drop_pair_link_for_test`]).
    fn drop_pair_link(&mut self) {
        use crate::transport::HostTransport;
        self.network.disconnect(self.peer);
        self.failed = true;
    }
    fn check_clock(&self, now_ms: u64) -> Result<()> {
        if now_ms < self.last_ms || now_ms - self.started_ms >= 5000 {
            return Err(Error::Closed);
        }
        Ok(())
    }
    pub fn finish(mut self, now_ms: u64) -> Result<StandbyBootstrap> {
        check_standby_admission(
            &self.network,
            &self.descriptor,
            self.peer,
            &self.admission,
            self.failed,
        )?;
        self.check_clock(now_ms)?;
        self.channel.expire(now_ms)?;
        if self.channel.queued_bytes() != 0 {
            return Err(Error::Gap);
        }
        Ok(StandbyBootstrap {
            original_peer: self.peer,
            admission: self.admission,
            sequencer: self.sequencer,
            armed: self.armed,
            channel: self.channel,
            network: self.network,
            ingress: self.ingress,
            pending: self.pending.events,
        })
    }
}

/// Called only after the selected device's explicit UI consent. This checks
/// the admitted live link as well as the host signature and current game/code.
/// It grants access to this checkpoint profile, never persona/private keys.
pub fn consent_lobby_offer(
    network: &crate::net::QuicClient,
    identity: &decented_net::Identity,
    code: &str,
    bytes: &[u8],
    admission: &PersonaCheck,
) -> Result<decented_net::migration::Descriptor> {
    let (local, original) = network.migration_keys(admission)?;
    let mut descriptor = decented_net::migration::Descriptor::decode(bytes)?;
    let root = &descriptor.root;
    if identity.pubkey().to_bytes() != local
        || root.standby != local
        || root.host != original
        || root.controller != original
        || root.app != crate::net::APP_TAG
        || root.game_version != u32::from(crate::proto::PROTO_VERSION)
        || root.checkpoint_version != SCHEMA
        || root.content != builtin_content()?
        || root.code != decented_net::migration::room_code_hash(code)?
        || descriptor.standby_signature != [0; 64]
    {
        return Err(Error::Unauthorized);
    }
    descriptor.consent(identity.keys())?;
    Ok(descriptor)
}

// ─── Arming over the room's own links (slices 6.5 and 6.6) ─────────────────
//
// From the host's choice of standby to an armed room, with the two-phase
// consent, the pair link, activation and the capability ACKs carried as real
// `ToClient::Migration` / `ToHost::Migration` messages.
//
// - [`HostArming`] runs on the host. Phase 1 (`Ask` → `Willing`/`Decline`)
//   reads the answer through the ordinary [`HostAuthority::update`] path
//   ([`HostAuthority::take_migration`]). Phase 2 freezes the authority (its
//   `update` then reads, ticks and sends nothing), runs
//   [`LobbyOffer::prepare`] and reads `ToHost::Migration` straight from the
//   room's [`crate::net::QuicHost`], beside the frozen authority. Every other
//   event is held, in order, for the authority until the boundary ends.
// - [`ClientArming`] runs on every joined client. The selected device asks its
//   person once (phase 1), then consents to the offer automatically (phase 2).
//   Every client signs its capability ACK automatically.

use super::switch::{verify_bundle, ClientSwitch, VerifiedSwitch};
use super::wire::{split, Reassembler, Received};
use crate::net::{QuicClient, QuicHost};
use crate::proto::{
    ToClient, ToClientMigration, ToHost, ToHostMigration, MAX_MIGRATION_REASON, MAX_MSG,
    MIGRATION_CODE_LEN,
};
use crate::transport::{LinkPath, LOCAL_BASE};
use crate::{BotCrew, SessionEvent};
use decented_net::migration::{
    room_code_hash, CapabilityAck, ConnectionBinding, LinkRole, MAX_JOURNAL_BYTES,
    MAX_JOURNAL_RECORDS,
};
use decented_net::{Identity, NetConfig};
use std::collections::{BTreeSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use twang_core::Slot;

/// How long phase 2 may wait for the selected device's consent and the pair
/// link, from the freeze. Activation then has Fray's own 5 s window.
pub const CONSENT_WINDOW_MS: u64 = 5000;
/// The activation window (Fray's `ActivationSource` clock).
pub const ACTIVATION_WINDOW_MS: u64 = 5000;
/// How long phase 1 may wait for the selected person's answer and for the
/// lobby to settle (host), or for the person's answer and then the offer
/// (client).
pub const ANSWER_WINDOW_MS: u64 = 60_000;
/// Per-peer budget at the frozen boundary: the events held for the authority
/// plus the migration parts the peer sends meanwhile. A peer over it is
/// disconnected (no ban); its `Left` is still held for the authority.
pub const HELD_PER_PEER_RECORDS: usize = 64;
/// Bytes of the same per-peer budget.
pub const HELD_PER_PEER_BYTES: usize = 32 * 1024;

/// Where an arming attempt stands, on the host or on a client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArmingState {
    /// Nothing in progress.
    Idle,
    /// Phase 1. Host: `Ask` sent, waiting for the person's answer (and then
    /// for the lobby to settle). Client: the consent request is up; answer
    /// with [`ClientArming::answer`].
    Asking,
    /// Host: frozen, `Offer` sent, waiting for the signed consent. Client:
    /// said yes, waiting for the offer.
    AwaitingConsent,
    /// The pair link, activation and the capability ACKs.
    Activating,
    /// Host: activation finished with the standby's signed Armed. Standby:
    /// its bootstrap is ready. (Ordinary clients learn it from the bundle.)
    Armed,
    /// Client: the host's `Switch` arrived and the armed bundle verified;
    /// the ordinary link is closed. Take the switch with
    /// [`ClientArming::take_switch`] and drive it.
    Switching,
    /// Activation began and failed: the room plays unprotected.
    Unprotected { reason: String },
    /// Arming never began, or the consent or pair link failed before
    /// activation: the room stays unarmed.
    Refused { reason: String },
}

impl ArmingState {
    /// Armed, Switching, Unprotected or Refused: nothing more happens in
    /// this attempt's handshake.
    pub fn is_finished(&self) -> bool {
        matches!(
            self,
            ArmingState::Armed
                | ArmingState::Switching
                | ArmingState::Unprotected { .. }
                | ArmingState::Refused { .. }
        )
    }
}

enum Fail {
    Refused(String),
    Unprotected(String),
}

/// The activation window closed with these ACKs still due.
fn ack_timeout(pending: &BTreeMap<PeerKey, (u64, String)>) -> Fail {
    let missing: Vec<&str> = pending.values().map(|(_, n)| n.as_str()).collect();
    Fail::Unprotected(format!(
        "No capability ACK from {} within 5 s.",
        missing.join(", ")
    ))
}

/// A reason as the wire carries it: at most [`MAX_MIGRATION_REASON`] bytes,
/// cut at a character boundary.
pub(super) fn wire_reason(reason: &str) -> String {
    let mut end = reason.len().min(MAX_MIGRATION_REASON);
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    reason[..end].to_owned()
}

pub(super) fn send_to_client(network: &mut QuicHost, peer: PeerKey, payload: &ToClientMigration) {
    match split(payload) {
        Ok(parts) => {
            for part in parts {
                match crate::proto::encode(&ToClient::Migration(part)) {
                    Ok(bytes) => network.send_reliable(peer, bytes),
                    Err(e) => log::error!("[arming] setup message not sent: {e:?}"),
                }
            }
        }
        Err(e) => log::error!("[arming] setup message not sent: {e:?}"),
    }
}

fn send_to_host(network: &mut QuicClient, payload: &ToHostMigration) {
    match split(payload) {
        Ok(parts) => {
            for part in parts {
                match crate::proto::encode(&ToHost::Migration(part)) {
                    Ok(bytes) => network.send_reliable(bytes),
                    Err(e) => log::error!("[arming] setup message not sent: {e:?}"),
                }
            }
        }
        Err(e) => log::error!("[arming] setup message not sent: {e:?}"),
    }
}

pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(super) fn unhex32(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

/// A private-network address: v0.1 arming is LAN-only, so the host never
/// dials a standby listener anywhere else.
pub(super) fn is_lan_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_link_local() || v4.is_loopback(),
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            v6.is_loopback() || first & 0xfe00 == 0xfc00 || first & 0xffc0 == 0xfe80
        }
    }
}

/// A seated person (not a bot): its slot and name.
fn seated_name(host: &HostAuthority, peer: PeerKey) -> Option<(Slot, String)> {
    let slot = *host.peer_slot.get(&peer)?;
    let player = host.players.get(&slot).filter(|p| !p.bot)?;
    Some((slot, player.name.clone()))
}

/// Seated people on remote links (not the host's own player, not bots).
pub(super) fn remote_humans(
    host: &HostAuthority,
) -> Vec<(PeerKey, Slot, String, crate::proto::LinkKind)> {
    host.players
        .values()
        .filter(|p| !p.bot)
        .filter_map(|p| {
            let peer = p.peer.filter(|&k| k < LOCAL_BASE)?;
            Some((peer, p.slot, p.name.clone(), p.link))
        })
        .collect()
}

/// A person in the room (the host's own player and anyone still on the
/// confirm screen included) who has no valid attestation, by name.
fn not_signed_in(host: &HostAuthority) -> Option<String> {
    let check = host.cfg.require_persona.as_ref()?;
    let seated = host
        .players
        .values()
        .filter(|p| !p.bot)
        .find(|p| check.check(p.persona.as_ref()).is_err())
        .map(|p| p.name.clone());
    seated.or_else(|| {
        host.pending
            .values()
            .any(|p| p.path != LinkPath::Bot && check.check(p.persona.as_ref()).is_err())
            .then(|| "a joiner".to_owned())
    })
}

/// Why the host may not arm this room now, if it may not.
fn arming_refusal(
    host: &HostAuthority,
    bots: &BotCrew,
    network: &QuicHost,
    selected: PeerKey,
) -> Option<String> {
    use crate::proto::LinkKind;
    if host.phase != super::super::HostPhase::Lobby {
        return Some("Arming is only possible in the lobby.".into());
    }
    if host.migration_frozen {
        return Some("Arming is already in progress.".into());
    }
    if host.migration_clock_anchor.is_some() || bots.migration_is_armed() {
        return Some("This room is already armed.".into());
    }
    if host.rematch_at.is_some() {
        return Some("A match is about to start.".into());
    }
    if host.cfg.require_persona.is_none() {
        return Some("Arming needs a room that checks every player's persona.".into());
    }
    let Some(handle) = network.handle().filter(|_| network.is_ready()) else {
        return Some("The room is not open.".into());
    };
    if handle.relays_connected().1 > 0 {
        return Some("Arming is LAN-only: this room was opened with an online code.".into());
    }
    let remote = remote_humans(host);
    let bluetooth = remote
        .iter()
        .find(|h| h.3 == LinkKind::Bluetooth)
        .map(|h| h.2.clone())
        .or_else(|| {
            host.pending
                .values()
                .any(|p| p.path == LinkPath::Bluetooth)
                .then(|| "a joiner".to_owned())
        });
    if let Some(name) = bluetooth {
        return Some(format!(
            "Arming is refused while Bluetooth players are in the room ({name})."
        ));
    }
    if let Some(h) = remote.iter().find(|h| h.3 != LinkKind::Lan) {
        return Some(format!(
            "Arming is LAN-only: {} did not join over the local network.",
            h.2
        ));
    }
    // The switch checks every person again, so a guest could never cross it.
    if let Some(name) = not_signed_in(host) {
        return Some(format!("Arming needs everyone signed in: {name} is not."));
    }
    if !remote.iter().any(|h| h.0 == selected) {
        return Some("The chosen backup is not a player in this room.".into());
    }
    None
}

/// Why the selected device may not consent over the link it joined by, if it
/// may not.
fn consent_link_refusal(path: Option<LinkPath>) -> Option<&'static str> {
    match path {
        Some(LinkPath::Lan) => None,
        Some(LinkPath::Bluetooth) => Some("Arming is refused over a Bluetooth link."),
        _ => Some("Arming is LAN-only: this device did not join over the local network."),
    }
}

/// What [`LobbyOffer::prepare`] changes in the host, to undo when the attempt
/// fails before the room is armed, or when the armed switch fails before its
/// pin ([`ArmedHost`] carries it). (It also arms the bots, undone with
/// them.) Without this the room would stay paused: its security clock pinned
/// at the prepare time, and every later `prepare` refused.
pub(super) struct ArmSave {
    security_ms: Option<u64>,
    clock_anchor: Option<(u64, u64)>,
    controller: Option<[u8; 32]>,
    authority: Option<[u8; 32]>,
}

impl ArmSave {
    fn take(host: &HostAuthority) -> Self {
        Self {
            security_ms: host.migration_security_ms,
            clock_anchor: host.migration_clock_anchor,
            controller: host.controller_pubkey,
            authority: host.authority_pubkey,
        }
    }
    pub(super) fn restore(self, host: &mut HostAuthority, bots: &mut BotCrew) {
        host.migration_security_ms = self.security_ms;
        host.migration_clock_anchor = self.clock_anchor;
        host.controller_pubkey = self.controller;
        host.authority_pubkey = self.authority;
        bots.migration_disarm();
    }
}

/// What the frozen boundary holds for the authority, in arrival order.
struct Frozen {
    started_ms: u64,
    /// The prepared lobby image (authority and bots, as
    /// [`LobbyOffer::accept`] compares it); it must be unchanged at Armed.
    image: Vec<u8>,
    held: VecDeque<HostNetEvent>,
    held_bytes: usize,
    /// Records and bytes charged to each peer since the freeze: its held
    /// events and its migration parts.
    used: HashMap<PeerKey, (usize, usize)>,
    /// Peers disconnected for overflowing their budget: later events other
    /// than `Left` are dropped.
    closed: BTreeSet<PeerKey>,
    rx: HashMap<PeerKey, Reassembler>,
}

impl Frozen {
    fn new(started_ms: u64) -> Self {
        Self {
            started_ms,
            image: Vec::new(),
            held: VecDeque::new(),
            held_bytes: 0,
            used: HashMap::new(),
            closed: BTreeSet::new(),
            rx: HashMap::new(),
        }
    }

    /// Charge one record of `bytes` to `peer`'s budget. `Some(peer)` when
    /// this puts it over: its held events (but a `Left`) are dropped, it is
    /// closed, and the caller disconnects it.
    fn charge(&mut self, peer: PeerKey, bytes: usize) -> Option<PeerKey> {
        let used = self.used.entry(peer).or_default();
        used.0 += 1;
        used.1 += bytes;
        if used.0 <= HELD_PER_PEER_RECORDS && used.1 <= HELD_PER_PEER_BYTES {
            return None;
        }
        log::warn!("[arming] peer {peer} overflowed the frozen lobby; disconnecting");
        let mut freed = 0;
        self.held.retain(|e| {
            let keep = event_peer(e) != peer || matches!(e, HostNetEvent::Left { .. });
            if !keep {
                freed += event_bytes(e);
            }
            keep
        });
        self.held_bytes -= freed;
        self.used.remove(&peer);
        self.closed.insert(peer);
        Some(peer)
    }

    /// Hold `event` for the authority. A `Left` is always held, outside
    /// every bound, so a departure is never lost. `Ok(Some(peer))`: `peer`
    /// went over its budget; disconnect it. `Err`: the boundary as a whole
    /// is over its bounds. The event is still held, so nothing is lost when
    /// the caller ends arming and hands the held events back.
    fn hold(&mut self, event: HostNetEvent) -> std::result::Result<Option<PeerKey>, Fail> {
        let peer = event_peer(&event);
        if matches!(event, HostNetEvent::Left { .. }) {
            self.closed.remove(&peer);
            self.used.remove(&peer);
            self.held.push_back(event);
            return Ok(None);
        }
        if self.closed.contains(&peer) {
            return Ok(None);
        }
        let size = event_bytes(&event);
        if let Some(over) = self.charge(peer, size) {
            return Ok(Some(over));
        }
        let full =
            self.held.len() >= MAX_JOURNAL_RECORDS || self.held_bytes + size > MAX_JOURNAL_BYTES;
        self.held_bytes += size;
        self.held.push_back(event);
        if full {
            return Err(Fail::Unprotected(
                "Too much traffic while the lobby was held for arming.".into(),
            ));
        }
        Ok(None)
    }

    /// Someone joined while the lobby was held: the armed roster no longer
    /// describes the room.
    fn joined(&self) -> bool {
        self.held
            .iter()
            .any(|e| matches!(e, HostNetEvent::Joined { .. }))
    }
}

/// What the frozen boundary read in one poll.
#[derive(Default)]
struct FrozenRead {
    messages: Vec<(PeerKey, ToHostMigration)>,
    left: Vec<PeerKey>,
}

/// The finished host side, handed to the switch ([`super::HostSwitch`]). The
/// authority is still frozen and its bots armed: the image equals the armed
/// initial image, and `held` are the events that arrived meanwhile, in order.
/// [`thaw_lobby`] gives them to the authority natively; the switch does so
/// itself when it fails before its pin, after undoing arming.
pub struct ArmedHost {
    pub bootstrap: PrimaryBootstrap,
    pub descriptor: Descriptor,
    /// The exact capability ACK bytes the host signed for its own seat (a
    /// playing host), kept for its own endpoint.
    pub own_ack: Option<Vec<u8>>,
    pub held: VecDeque<HostNetEvent>,
    /// The standby's listener, as its signed `Consent` named it. The pair
    /// listener is also the passive control listener the roster's
    /// `ControlPlayer` links reach (one `QuicHost`, kept by `LiveStandby`),
    /// so the switch forwards this address and token unchanged in `Standby`.
    pub standby: SocketAddr,
    pub standby_token: [u8; 32],
    /// What `prepare` changed: a switch that fails before its pin undoes it
    /// (the security clock, the keys and the armed bots).
    pub(super) undo: ArmSave,
}

/// End the frozen boundary natively: `held` reach the authority at its next
/// [`HostAuthority::update`], in order, before anything newer and stamped with
/// that frame's time.
pub fn thaw_lobby(host: &mut HostAuthority, held: impl IntoIterator<Item = HostNetEvent>) {
    host.migration_thaw(held);
}

struct Activating {
    activation: LobbyActivation,
    descriptor: Descriptor,
    started_ms: u64,
    /// Remote humans whose ACK is still due: peer -> (player, name).
    pending: BTreeMap<PeerKey, (u64, String)>,
    own_ack: Option<Vec<u8>>,
}

enum HostStage {
    Asking {
        willing: bool,
    },
    Consent {
        offer: LobbyOffer,
    },
    Pairing {
        consented: ConsentedLobby,
        link: QuicClient,
    },
    Activating(Box<Activating>),
    /// `finish` is running its last fallible step; for `fail` this is still
    /// activation (every client was sent `Setup`).
    Finishing,
    Armed(Box<ArmedHost>),
    Done,
}

/// The host side of arming, one attempt for one selected device.
///
/// Drive it every frame with [`HostArming::poll`], after the frame's native
/// updates: `host.update(now)`, `bots.update(now)` and the host's own
/// player's update. From phase 2 the bots are armed, and they stay armed
/// once the room is: [`BotCrew::update`] is then a no-op, as `host.update`
/// is while frozen, so the app may keep calling both every frame. `poll`
/// reads the room's transport itself.
/// `network` is the room's own [`QuicHost`] (the one inside the authority's
/// transport); never call `poll` while that transport is borrowed elsewhere.
pub struct HostArming {
    cfg: NetConfig,
    identity: Identity,
    selected: PeerKey,
    /// The selected device's seat when asked; it must stay that device's.
    slot: Option<Slot>,
    name: String,
    state: ArmingState,
    stage: HostStage,
    frozen: Option<Frozen>,
    /// What `prepare` changed, undone if the attempt fails before Armed
    /// (after Armed, [`ArmedHost`] carries it to the switch).
    prepared: Option<ArmSave>,
    /// The standby listener the consent named (address, LAN token).
    standby_at: Option<(SocketAddr, [u8; 32])>,
    /// When phase 1 began (the first `poll`), for [`ANSWER_WINDOW_MS`].
    asked_ms: Option<u64>,
    ignored: u64,
}

impl HostArming {
    /// The explicit app action "make this player the backup". Refuses with a
    /// reason (and sends nothing) when the room is not a LAN-only lobby, has
    /// Bluetooth players, runs a ready 3-2-1, or `selected` is not a seated
    /// remote player. Otherwise sends `Ask` to `selected`.
    ///
    /// Attempt identity: the phase-1 messages carry no attempt id, so an
    /// answer is bound to this attempt by ordering. Migration messages the
    /// authority queued before this `Ask` are discarded (counted as ignored):
    /// only a `Willing` that arrives after this attempt's `Ask` counts.
    pub fn start(
        host: &mut HostAuthority,
        bots: &BotCrew,
        network: &mut QuicHost,
        cfg: &NetConfig,
        identity: &Identity,
        selected: PeerKey,
    ) -> Self {
        let seat = seated_name(host, selected);
        let mut arming = Self {
            cfg: cfg.clone(),
            identity: identity.clone(),
            selected,
            slot: seat.as_ref().map(|(slot, _)| *slot),
            name: seat.map_or_else(|| "The chosen backup".into(), |(_, name)| name),
            state: ArmingState::Asking,
            stage: HostStage::Asking { willing: false },
            frozen: None,
            prepared: None,
            standby_at: None,
            asked_ms: None,
            ignored: 0,
        };
        // Anything already queued predates this attempt's Ask.
        arming.ignored += host.take_migration().len() as u64;
        if let Some(reason) = arming_refusal(host, bots, network, selected) {
            arming.state = ArmingState::Refused { reason };
            arming.stage = HostStage::Done;
        } else {
            send_to_client(network, selected, &ToClientMigration::Ask);
        }
        arming
    }

    pub fn state(&self) -> &ArmingState {
        &self.state
    }

    pub fn selected(&self) -> PeerKey {
        self.selected
    }

    /// Migration messages ignored so far: from a peer other than the one each
    /// step expects, malformed, or out of turn. None of them fails arming.
    pub fn ignored(&self) -> u64 {
        self.ignored
    }

    /// The armed result, once [`ArmingState::Armed`]. The authority stays
    /// frozen until the caller ends the boundary.
    pub fn take_armed(&mut self) -> Option<ArmedHost> {
        match std::mem::replace(&mut self.stage, HostStage::Done) {
            HostStage::Armed(armed) => {
                self.frozen = None;
                Some(*armed)
            }
            stage => {
                self.stage = stage;
                None
            }
        }
    }

    /// Abandon the attempt (the app's cancel): the room stays unarmed with
    /// `reason`, what `prepare` changed is undone, a frozen lobby is released,
    /// and every client that was sent `Setup` is sent `Withdrawn` (otherwise
    /// only the selected device).
    ///
    /// Once the attempt is finished this does nothing. In particular, after
    /// [`ArmingState::Armed`] the frozen, armed room belongs to the caller:
    /// [`HostArming::take_armed`], then [`super::HostSwitch::start`].
    pub fn cancel(
        &mut self,
        host: &mut HostAuthority,
        bots: &mut BotCrew,
        network: &mut QuicHost,
        reason: &str,
    ) {
        if !self.state.is_finished() {
            self.fail(host, bots, network, Fail::Refused(reason.into()));
        }
    }

    pub fn poll(
        &mut self,
        host: &mut HostAuthority,
        bots: &mut BotCrew,
        network: &mut QuicHost,
        now_ms: u64,
    ) -> &ArmingState {
        if let Err(fail) = self.step(host, bots, network, now_ms) {
            self.fail(host, bots, network, fail);
        }
        &self.state
    }

    /// End the attempt: undo `prepare`, release the frozen lobby and tell the
    /// clients. Once `Setup` went to every remote human (activation,
    /// including a failing `finish`), every one of them is told, so each
    /// resets its coordinator and a later attempt starts clean; before that
    /// only the selected device has any state.
    fn fail(
        &mut self,
        host: &mut HostAuthority,
        bots: &mut BotCrew,
        network: &mut QuicHost,
        fail: Fail,
    ) {
        let activating = matches!(self.stage, HostStage::Activating(_) | HostStage::Finishing);
        self.stage = HostStage::Done;
        if let Some(save) = self.prepared.take() {
            save.restore(host, bots);
        }
        if let Some(frozen) = self.frozen.take() {
            host.migration_thaw(frozen.held);
        }
        let peers: Vec<PeerKey> = if activating {
            remote_humans(host).into_iter().map(|h| h.0).collect()
        } else {
            vec![self.selected]
        };
        let (message, state) = match fail {
            Fail::Refused(reason) => {
                log::info!("[arming] refused: {reason}");
                (
                    ToClientMigration::Withdrawn {
                        reason: wire_reason(&reason),
                    },
                    ArmingState::Refused { reason },
                )
            }
            Fail::Unprotected(reason) => {
                log::info!("[arming] unprotected: {reason}");
                (
                    ToClientMigration::Unprotected {
                        reason: wire_reason(&reason),
                    },
                    ArmingState::Unprotected { reason },
                )
            }
        };
        for peer in peers {
            send_to_client(network, peer, &message);
        }
        self.state = state;
    }

    fn step(
        &mut self,
        host: &mut HostAuthority,
        bots: &mut BotCrew,
        network: &mut QuicHost,
        now_ms: u64,
    ) -> std::result::Result<(), Fail> {
        match &mut self.stage {
            HostStage::Asking { willing } => {
                let mut said_yes = *willing;
                if self.slot.is_none() || seated_name(host, self.selected).map(|s| s.0) != self.slot
                {
                    return Err(Fail::Refused(format!("{} left the room.", self.name)));
                }
                for (slot, received) in host.take_migration() {
                    match received {
                        Received::Payload(ToHostMigration::Willing) if Some(slot) == self.slot => {
                            said_yes = true
                        }
                        Received::Payload(ToHostMigration::Decline) if Some(slot) == self.slot => {
                            return Err(Fail::Refused(format!(
                                "{} declined to be the backup.",
                                self.name
                            )));
                        }
                        _ => self.ignored += 1,
                    }
                }
                self.stage = HostStage::Asking { willing: said_yes };
                let asked = *self.asked_ms.get_or_insert(now_ms);
                if said_yes && settled(host, bots) {
                    self.enter_phase_two(host, bots, network, now_ms)?;
                } else if now_ms.saturating_sub(asked) >= ANSWER_WINDOW_MS {
                    return Err(Fail::Refused(if said_yes {
                        "The lobby did not settle for arming within 60 s.".into()
                    } else {
                        format!("The backup did not answer within 60 s ({}).", self.name)
                    }));
                }
                Ok(())
            }
            HostStage::Consent { .. } => {
                if now_ms.saturating_sub(self.frozen_started()) >= CONSENT_WINDOW_MS {
                    return Err(Fail::Refused(format!(
                        "{} did not consent within 5 s.",
                        self.name
                    )));
                }
                let read = self.read_frozen(host, network)?;
                self.check_left(host, &read.left, false)?;
                self.check_joined(false)?;
                for (peer, message) in read.messages {
                    if peer != self.selected {
                        log::warn!("[arming] {message:?} from unselected peer {peer} ignored");
                        self.ignored += 1;
                        continue;
                    }
                    match message {
                        ToHostMigration::Consent {
                            descriptor,
                            addr,
                            token,
                        } => {
                            return self.on_consent(
                                host,
                                bots,
                                network,
                                peer,
                                &descriptor,
                                &addr,
                                token,
                            )
                        }
                        ToHostMigration::Decline => {
                            return Err(Fail::Refused(format!(
                                "{}'s device could not prepare as the backup.",
                                self.name
                            )))
                        }
                        _ => self.ignored += 1,
                    }
                }
                Ok(())
            }
            HostStage::Pairing { .. } => {
                if now_ms.saturating_sub(self.frozen_started()) >= CONSENT_WINDOW_MS {
                    return Err(Fail::Refused(format!(
                        "The pair link to {} did not connect within 5 s.",
                        self.name
                    )));
                }
                let read = self.read_frozen(host, network)?;
                self.check_left(host, &read.left, false)?;
                self.check_joined(false)?;
                self.ignored += read.messages.len() as u64;
                self.poll_pair_link(host, network, now_ms)
            }
            HostStage::Activating(_) => {
                let read = self.read_frozen(host, network)?;
                self.check_left(host, &read.left, true)?;
                self.check_joined(true)?;
                let HostStage::Activating(act) = &mut self.stage else {
                    unreachable!()
                };
                for (peer, message) in read.messages {
                    let ToHostMigration::Ack { ack } = message else {
                        self.ignored += 1;
                        continue;
                    };
                    let Some((player, name)) = act.pending.get(&peer).cloned() else {
                        self.ignored += 1;
                        continue;
                    };
                    if now_ms.saturating_sub(act.started_ms) >= ACTIVATION_WINDOW_MS {
                        // Too late: a timeout naming who was late, never "invalid".
                        return Err(ack_timeout(&act.pending));
                    }
                    let root = &act.descriptor.root;
                    let ack = CapabilityAck::decode(root, &ack).map_err(|e| {
                        Fail::Unprotected(format!("{name}'s capability ACK was invalid ({e})."))
                    })?;
                    if ack.player != player {
                        return Err(Fail::Unprotected(format!(
                            "{name} sent a capability ACK for another player."
                        )));
                    }
                    act.activation.acknowledge(ack, now_ms).map_err(|e| {
                        Fail::Unprotected(format!("{name}'s capability ACK was invalid ({e})."))
                    })?;
                    act.pending.remove(&peer);
                }
                match act.activation.poll(now_ms) {
                    Ok(false) => Ok(()),
                    Ok(true) => self.finish(host, bots, now_ms),
                    Err(e) => {
                        if now_ms.saturating_sub(act.started_ms) >= ACTIVATION_WINDOW_MS {
                            Err(if act.pending.is_empty() {
                                Fail::Unprotected(format!("{} did not arm within 5 s.", self.name))
                            } else {
                                ack_timeout(&act.pending)
                            })
                        } else {
                            Err(Fail::Unprotected(format!(
                                "The pair link to {} failed ({e}).",
                                self.name
                            )))
                        }
                    }
                }
            }
            HostStage::Armed(_) | HostStage::Finishing | HostStage::Done => Ok(()),
        }
    }

    fn frozen_started(&self) -> u64 {
        self.frozen.as_ref().map_or(0, |f| f.started_ms)
    }

    /// Phase 2: freeze, prepare and send the offer.
    fn enter_phase_two(
        &mut self,
        host: &mut HostAuthority,
        bots: &mut BotCrew,
        network: &mut QuicHost,
        now_ms: u64,
    ) -> std::result::Result<(), Fail> {
        if let Some(reason) = arming_refusal(host, bots, network, self.selected) {
            return Err(Fail::Refused(reason));
        }
        let code = network.code().unwrap_or_default().to_owned();
        if code.len() != MIGRATION_CODE_LEN {
            return Err(Fail::Refused(
                "This room's code cannot be named in a backup offer.".into(),
            ));
        }
        host.migration_freeze();
        self.frozen = Some(Frozen::new(now_ms));
        self.prepared = Some(ArmSave::take(host));
        let security_ms = host.security_now();
        let offer = LobbyOffer::prepare(
            host,
            bots,
            network,
            self.identity.keys(),
            self.selected,
            security_ms,
        )
        .map_err(|e| Fail::Refused(format!("The backup offer could not be prepared ({e}).")))?;
        let image = checkpoint_batch(host, bots, RunnerLayout::Mux)
            .map_err(|e| Fail::Refused(format!("The lobby could not be checkpointed ({e}).")))?
            .1;
        self.frozen.as_mut().expect("just frozen").image = image;
        let descriptor = offer
            .descriptor()
            .encode()
            .map_err(|e| Fail::Refused(format!("The backup offer could not be encoded ({e}).")))?;
        send_to_client(
            network,
            self.selected,
            &ToClientMigration::Offer { code, descriptor },
        );
        self.stage = HostStage::Consent { offer };
        self.state = ArmingState::AwaitingConsent;
        Ok(())
    }

    /// Read the room's transport beside the frozen authority: seated players'
    /// `ToHost::Migration` parts come here, charged to the sender's budget;
    /// every other event is held.
    fn read_frozen(
        &mut self,
        host: &HostAuthority,
        network: &mut QuicHost,
    ) -> std::result::Result<FrozenRead, Fail> {
        let frozen = self.frozen.as_mut().expect("phase 2 is frozen");
        let mut read = FrozenRead::default();
        for _ in 0..decented_net::migration::MAX_BATCH {
            let Some(event) = network.poll() else { break };
            match &event {
                HostNetEvent::Reliable { peer, bytes }
                    if bytes.len() <= MAX_MSG && seated_name(host, *peer).is_some() =>
                {
                    if let Ok(ToHost::Migration(part)) = crate::proto::decode::<ToHost>(bytes) {
                        if frozen.closed.contains(peer) {
                            continue;
                        }
                        if let Some(over) = frozen.charge(*peer, bytes.len()) {
                            frozen.rx.remove(&over);
                            network.disconnect(over);
                            continue;
                        }
                        match frozen
                            .rx
                            .entry(*peer)
                            .or_default()
                            .receive::<ToHostMigration>(part)
                        {
                            Ok(Some(message)) => read.messages.push((*peer, message)),
                            Ok(None) => {}
                            Err(e) => {
                                log::debug!("[arming] record from {peer} dropped: {e:?}");
                                self.ignored += 1;
                            }
                        }
                        continue;
                    }
                }
                HostNetEvent::Left { peer } => {
                    frozen.rx.remove(peer);
                    read.left.push(*peer);
                }
                _ => {}
            }
            if let Some(over) = frozen.hold(event)? {
                frozen.rx.remove(&over);
                network.disconnect(over);
            }
        }
        Ok(read)
    }

    /// A roster player leaving ends the attempt: the frozen roster no longer
    /// matches the room.
    fn check_left(
        &self,
        host: &HostAuthority,
        left: &[PeerKey],
        activating: bool,
    ) -> std::result::Result<(), Fail> {
        for peer in left {
            if let Some((_, name)) = seated_name(host, *peer) {
                let reason = format!("{name} left during arming.");
                return Err(if activating {
                    Fail::Unprotected(reason)
                } else {
                    Fail::Refused(reason)
                });
            }
        }
        Ok(())
    }

    /// Someone joined the held lobby: the armed roster would no longer
    /// describe the room. Checked on every phase-2 poll, so arming ends
    /// before `Setup` discloses more (or, once `Setup` went out, before
    /// another ACK counts); [`HostArming::finish`] checks again as a
    /// backstop. The newcomer is seated natively once the lobby is released.
    fn check_joined(&self, activating: bool) -> std::result::Result<(), Fail> {
        if !self.frozen.as_ref().is_some_and(Frozen::joined) {
            return Ok(());
        }
        let reason = "A player joined while arming.".to_owned();
        Err(if activating {
            Fail::Unprotected(reason)
        } else {
            Fail::Refused(reason)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn on_consent(
        &mut self,
        host: &HostAuthority,
        bots: &BotCrew,
        network: &mut QuicHost,
        peer: PeerKey,
        descriptor: &[u8],
        addr: &str,
        token: [u8; 32],
    ) -> std::result::Result<(), Fail> {
        let name = self.name.clone();
        let HostStage::Consent { offer } = std::mem::replace(&mut self.stage, HostStage::Done)
        else {
            unreachable!()
        };
        let consent = Descriptor::decode(descriptor)
            .map_err(|e| Fail::Refused(format!("{name} sent an unreadable consent ({e}).")))?;
        let addr: SocketAddr = addr
            .parse()
            .ok()
            .filter(|a: &SocketAddr| is_lan_ip(a.ip()) && a.port() != 0)
            .ok_or_else(|| {
                Fail::Refused(format!(
                    "{name} offered a standby address outside the local network."
                ))
            })?;
        let consented = offer
            .accept(host, bots, network, peer, consent)
            .map_err(|e| {
                Fail::Refused(format!("{name}'s consent did not match the offer ({e})."))
            })?;
        let root = &consented.descriptor().root;
        let pair_refused =
            |e: String| Fail::Refused(format!("The pair link to {name} could not start ({e})."));
        let binding = ConnectionBinding {
            session: root.session,
            descriptor: root.digest().map_err(|e| pair_refused(e.to_string()))?,
            term: 0,
            client: LinkRole::Original,
            server: LinkRole::Standby,
        };
        let standby = decented_net::PublicKey::from_slice(&root.standby)
            .map_err(|e| pair_refused(e.to_string()))?;
        let handle = decented_net::join_session_addr(
            &self.cfg,
            &self.identity,
            addr,
            &hex(&token),
            binding,
            standby,
        )
        .map_err(pair_refused)?;
        self.standby_at = Some((addr, token));
        self.stage = HostStage::Pairing {
            consented,
            link: QuicClient::new(handle),
        };
        self.state = ArmingState::Activating;
        Ok(())
    }

    /// Connect the pair link; only once it is admitted is the activation
    /// source created (consent precedes activation). Then `Setup` goes to
    /// every remote human, and a playing host signs its own ACK.
    fn poll_pair_link(
        &mut self,
        host: &HostAuthority,
        network: &mut QuicHost,
        now_ms: u64,
    ) -> std::result::Result<(), Fail> {
        let name = self.name.clone();
        let HostStage::Pairing { consented, link } = &mut self.stage else {
            unreachable!()
        };
        for _ in 0..decented_net::migration::MAX_BATCH {
            match link.poll() {
                None => break,
                Some(ClientNetEvent::Progress(_)) | Some(ClientNetEvent::Connected { .. }) => {}
                Some(ClientNetEvent::Failed(reason))
                | Some(ClientNetEvent::Disconnected { reason, .. }) => {
                    return Err(Fail::Refused(format!(
                        "The pair link to {name} failed ({reason})."
                    )))
                }
                Some(_) => {
                    return Err(Fail::Refused(format!(
                        "The pair link to {name} sent data before activation."
                    )))
                }
            }
            if link.migration_keys(&consented.admission).is_ok() {
                break;
            }
        }
        if link.migration_keys(&consented.admission).is_err() {
            return Ok(());
        }
        let HostStage::Pairing { consented, link } =
            std::mem::replace(&mut self.stage, HostStage::Done)
        else {
            unreachable!()
        };
        let descriptor = consented.descriptor().clone();
        let initial = consented
            .initial_hash()
            .map_err(|e| Fail::Refused(format!("The armed image could not be hashed ({e}).")))?;
        let encoded = descriptor.encode().map_err(|e| {
            Fail::Refused(format!("The armed descriptor could not be encoded ({e})."))
        })?;
        let mut activation = consented.into_activation(link, now_ms).map_err(|e| {
            Fail::Refused(format!("The pair link to {name} was not admitted ({e})."))
        })?;
        let mut pending = BTreeMap::new();
        let mut own_ack = None;
        let root = &descriptor.root;
        let own_key = self.identity.pubkey().to_bytes();
        for player in host.players.values().filter(|p| !p.bot) {
            let id = u64::from(player.slot) + 1;
            match player.peer {
                Some(peer) if peer < LOCAL_BASE => {
                    pending.insert(peer, (id, player.name.clone()));
                }
                _ => {
                    // The playing host's own seat: the original signs for itself.
                    let own_failed =
                        |e: Error| Fail::Unprotected(format!("The host's own ACK failed ({e})."));
                    if root.member(id).map_err(own_failed)?.key != Some(own_key) {
                        return Err(own_failed(Error::Unauthorized));
                    }
                    let ack = CapabilityAck::sign(root, id, initial, 1, self.identity.keys())
                        .map_err(own_failed)?;
                    let bytes = ack.encode(root).map_err(own_failed)?;
                    activation.acknowledge(ack, now_ms).map_err(own_failed)?;
                    own_ack = Some(bytes);
                }
            }
        }
        for peer in pending.keys() {
            send_to_client(
                network,
                *peer,
                &ToClientMigration::Setup {
                    descriptor: encoded.clone(),
                    initial,
                },
            );
        }
        self.stage = HostStage::Activating(Box::new(Activating {
            activation,
            descriptor,
            started_ms: now_ms,
            pending,
            own_ack,
        }));
        Ok(())
    }

    /// The stage stays activation until every fallible step has passed, so
    /// a failure here tells every client (see [`HostArming::fail`]).
    fn finish(
        &mut self,
        host: &HostAuthority,
        bots: &BotCrew,
        now_ms: u64,
    ) -> std::result::Result<(), Fail> {
        let frozen = self.frozen.as_ref().expect("phase 2 is frozen");
        let image = checkpoint_batch(host, bots, RunnerLayout::Mux)
            .map(|(_, image)| image)
            .ok();
        if image.as_ref() != Some(&frozen.image) {
            return Err(Fail::Unprotected(
                "The lobby changed while it was held for arming.".into(),
            ));
        }
        if frozen.joined() {
            // The newcomer is seated natively once the lobby is released.
            return Err(Fail::Unprotected("A player joined while arming.".into()));
        }
        let HostStage::Activating(act) = std::mem::replace(&mut self.stage, HostStage::Finishing)
        else {
            unreachable!()
        };
        let act = *act;
        let bootstrap = act
            .activation
            .finish(now_ms)
            .map_err(|e| Fail::Unprotected(format!("Activation could not finish ({e}).")))?;
        let (standby, standby_token) = self.standby_at.ok_or(Fail::Unprotected(
            "The standby's listener is unknown.".into(),
        ))?;
        let undo = self.prepared.take().ok_or(Fail::Unprotected(
            "The armed lobby has nothing to undo.".into(),
        ))?;
        let frozen = self.frozen.as_mut().expect("phase 2 is frozen");
        let held = std::mem::take(&mut frozen.held);
        // The room is armed: the switch undoes `prepare` only if it fails
        // before its pin.
        self.stage = HostStage::Armed(Box::new(ArmedHost {
            bootstrap,
            descriptor: act.descriptor,
            own_ack: act.own_ack,
            held,
            standby,
            standby_token,
            undo,
        }));
        self.state = ArmingState::Armed;
        Ok(())
    }
}

/// Phase 2 may begin now: no lobby change is waiting to go out, nobody is on
/// the join confirm screen, and both directions of the loopback (bots and
/// the host's own player) are drained, which [`BotCrew::migration_arm`]
/// requires. Otherwise phase 2 waits for a later frame.
fn settled(host: &HostAuthority, bots: &BotCrew) -> bool {
    !host.lobby_dirty && host.pending.is_empty() && bots.migration_loopback_quiet()
}

enum ClientStage {
    Idle,
    /// The consent request is up.
    Asked,
    /// The person said yes; waiting for the offer.
    Willing,
    /// Consented; the standby pair listener is starting.
    Listening {
        descriptor: Descriptor,
        listener: QuicHost,
        since_ms: u64,
    },
    /// `Consent` sent; waiting for the original's pair link.
    Pairing {
        descriptor: Descriptor,
        listener: QuicHost,
        since_ms: u64,
    },
    Sink(Box<LobbyStandby>, Descriptor),
    ArmedSink(Box<ArmedLobbyStandby>, Descriptor),
    Standby(Box<StandbyBootstrap>),
}

/// The client side of arming. Every joined client runs one: the selected
/// device answers `Ask` (its person decides, once) and consents to the offer
/// automatically; every client signs its capability ACK automatically.
///
/// Drive it every frame with [`ClientArming::poll`], passing the events that
/// frame's `ClientSession::update` returned. `network` is the session's own
/// [`QuicClient`]; never call `poll` while that transport is borrowed
/// elsewhere.
pub struct ClientArming {
    cfg: NetConfig,
    identity: Identity,
    /// The room code this device dialled; `None` for a join by LAN address
    /// and token, which takes it from the host's `Offer`.
    code: Option<String>,
    admission: PersonaCheck,
    advertise: Option<IpAddr>,
    state: ArmingState,
    stage: ClientStage,
    /// When the current `Ask` arrived, for [`ANSWER_WINDOW_MS`].
    asked_ms: u64,
    /// The Setup this device acknowledged and the exact ACK bytes it sent.
    acked: Option<(Vec<u8>, [u8; 32], Vec<u8>)>,
    /// The original's LAN address and token this device joined with. The
    /// switch re-dials (and, after a failed re-dial, rejoins) that address
    /// with the token from `Switch`.
    rejoin: Option<(SocketAddr, String)>,
    /// The armed bundle as received: `Armed{armed, cert0}`, then `Standby`.
    bundle: Option<(Vec<u8>, Vec<u8>)>,
    bundle_standby: Option<(String, [u8; 32])>,
    /// `Switch` (with its LAN token) arrived on the standby device before
    /// its bootstrap was ready: it is verified once the bootstrap is (see
    /// [`Self::poll`]).
    switch_due: Option<[u8; 32]>,
    /// The verified switch, until [`ClientArming::take_switch`].
    switch: Option<Box<VerifiedSwitch>>,
    ignored: u64,
    /// Test hook: the armed bootstrap keeps flushing but does not finish.
    hold_bootstrap: bool,
}

impl ClientArming {
    /// `code` is the room code this device joined (the beacon's or the typed
    /// one); the offer must name the same room. `admission` is the game's
    /// persona check, the one this device verified the host with.
    pub fn new(cfg: &NetConfig, identity: &Identity, code: &str, admission: &PersonaCheck) -> Self {
        Self::with_code(cfg, identity, Some(code.to_owned()), admission)
    }

    /// A device that joined by LAN address and token, with no room code. It
    /// takes the room code from the host's `Offer`, which arrives over its
    /// admitted link to the host: the offered descriptor is host-signed and
    /// bound to that code, and its host must be the key the link proved
    /// (`consent_lobby_offer`). A `Setup` before any `Offer` is checked the
    /// same way without the code. Bluetooth joins still refuse arming.
    pub fn by_address(cfg: &NetConfig, identity: &Identity, admission: &PersonaCheck) -> Self {
        Self::with_code(cfg, identity, None, admission)
    }

    fn with_code(
        cfg: &NetConfig,
        identity: &Identity,
        code: Option<String>,
        admission: &PersonaCheck,
    ) -> Self {
        Self {
            cfg: cfg.clone(),
            identity: identity.clone(),
            code,
            admission: admission.clone(),
            advertise: None,
            state: ArmingState::Idle,
            stage: ClientStage::Idle,
            asked_ms: 0,
            acked: None,
            rejoin: None,
            bundle: None,
            bundle_standby: None,
            switch_due: None,
            switch: None,
            ignored: 0,
            hold_bootstrap: false,
        }
    }

    /// The original's LAN address and admission token this device joined
    /// with (the beacon's, or `join_addr`'s). The switch re-dials that
    /// address session-bound, with the LAN token the host's `Switch` carries
    /// (the listener's current one); after a failed re-dial the ordinary
    /// rejoin tries that token and then this one. Without them this device
    /// cannot switch.
    pub fn rejoin(mut self, addr: SocketAddr, token: &str) -> Self {
        self.rejoin = Some((addr, token.to_owned()));
        self
    }

    /// The verified switch, once [`ArmingState::Switching`]. The app keeps
    /// its session and passes it to [`ClientSwitch::poll`]. The standby
    /// device passes its running [`LiveStandby`]: its own seat shares the
    /// standby runtime's sender (take its bootstrap with
    /// [`ClientArming::take_standby`] first). Without it the standby device
    /// cannot take its seat, and its switch rejoins the ordinary lobby at the
    /// device's own join address, as a failed re-dial does (its ordinary link
    /// is already closed). `None` without a verified switch.
    pub fn take_switch(&mut self, standby: Option<&LiveStandby>) -> Option<ClientSwitch> {
        let verified = self.switch.take()?;
        // `on_switch` verified a switch only with a rejoin address.
        let original = self.rejoin.clone()?;
        Some(ClientSwitch::start(
            &self.cfg,
            &self.identity,
            &self.admission,
            *verified,
            original,
            standby,
        ))
    }

    /// The room code: the one dialled, or (after a join by address) the one
    /// the host's verified `Offer` named. The promoted standby resumes the
    /// room on it.
    pub fn room_code(&self) -> Option<&str> {
        self.code.as_deref()
    }

    /// The armed descriptor this device verified and acknowledged (the
    /// standby device builds its `LiveStandby` with it).
    pub fn descriptor(&self) -> Option<Descriptor> {
        let (bytes, _, _) = self.acked.as_ref()?;
        Descriptor::decode(bytes).ok()
    }

    /// Advertise the standby listener on `ip` instead of this device's LAN
    /// address (a device on several LANs). The port is always the listener's.
    pub fn advertise(mut self, ip: IpAddr) -> Self {
        self.advertise = Some(ip);
        self
    }

    pub fn state(&self) -> &ArmingState {
        &self.state
    }

    /// The host asked this device to be the backup; show the consent screen
    /// and pass the person's answer to [`ClientArming::answer`].
    pub fn consent_requested(&self) -> bool {
        matches!(self.stage, ClientStage::Asked)
    }

    /// The exact capability ACK bytes this device signed, kept for its later
    /// endpoint.
    pub fn capability_ack(&self) -> Option<&[u8]> {
        self.acked.as_ref().map(|(_, _, ack)| ack.as_slice())
    }

    /// Messages ignored so far (out of turn, malformed, or unverified).
    pub fn ignored(&self) -> u64 {
        self.ignored
    }

    /// Test hook: while held, the standby device's armed bootstrap keeps
    /// sending its Armed reply but does not finish, as when that reply is
    /// still flushing, so the host's `Switch` can arrive before it is ready.
    #[doc(hidden)]
    pub fn hold_bootstrap_for_test(&mut self, hold: bool) {
        self.hold_bootstrap = hold;
    }

    /// Test hook: the pair link of a bootstrap that is not finished drops
    /// (the original's peer is disconnected), so its next poll fails as a
    /// lost pair link does. Returns whether there was such a bootstrap.
    #[doc(hidden)]
    pub fn drop_pair_link_for_test(&mut self) -> bool {
        match &mut self.stage {
            ClientStage::ArmedSink(armed, _) => {
                armed.drop_pair_link();
                true
            }
            _ => false,
        }
    }

    /// The standby's finished bootstrap, once [`ArmingState::Armed`] (or
    /// [`ArmingState::Switching`], when the host's `Switch` arrived before the
    /// bootstrap was ready and verified in the same poll). Take it before
    /// [`ClientArming::take_switch`].
    pub fn take_standby(&mut self) -> Option<StandbyBootstrap> {
        match std::mem::replace(&mut self.stage, ClientStage::Idle) {
            ClientStage::Standby(bootstrap) => Some(*bootstrap),
            stage => {
                self.stage = stage;
                None
            }
        }
    }

    /// The person's answer to the consent request (phase 1). Only after a
    /// yes will this device consent to an offer.
    pub fn answer(&mut self, network: &mut QuicClient, yes: bool) {
        if !matches!(self.stage, ClientStage::Asked) {
            return;
        }
        if yes {
            send_to_host(network, &ToHostMigration::Willing);
            self.stage = ClientStage::Willing;
            self.state = ArmingState::AwaitingConsent;
        } else {
            send_to_host(network, &ToHostMigration::Decline);
            self.stage = ClientStage::Idle;
            self.state = ArmingState::Refused {
                reason: "You declined to be the backup.".into(),
            };
        }
    }

    /// One frame: `events` are what `ClientSession::update` returned this
    /// frame (only its migration events are read).
    pub fn poll(
        &mut self,
        network: &mut QuicClient,
        events: &[SessionEvent],
        now_ms: u64,
    ) -> &ArmingState {
        for event in events {
            match event {
                SessionEvent::Migration(Received::Payload(message)) => {
                    self.on_message(network, message.clone(), now_ms)
                }
                SessionEvent::Migration(Received::Rejected(_)) => self.ignored += 1,
                _ => {}
            }
        }
        if let Err(fail) = self.step(network, now_ms) {
            self.fail(network, fail);
        }
        if self.switch_due.is_some() && self.bootstrap_settled() {
            if let Some(token) = self.switch_due.take() {
                self.on_switch(network, token);
            }
        }
        &self.state
    }

    /// The standby device verifies `Switch` only once its own bootstrap is
    /// ready (its Armed reply may still be flushing when `Switch` arrives);
    /// any other device at once.
    fn bootstrap_settled(&self) -> bool {
        !matches!(
            self.stage,
            ClientStage::Listening { .. }
                | ClientStage::Pairing { .. }
                | ClientStage::Sink(..)
                | ClientStage::ArmedSink(..)
        )
    }

    fn fail(&mut self, network: &mut QuicClient, fail: Fail) {
        if matches!(
            self.stage,
            ClientStage::Asked
                | ClientStage::Willing
                | ClientStage::Listening { .. }
                | ClientStage::Pairing { .. }
        ) {
            // Tell the host at once rather than leave it to its timeout.
            send_to_host(network, &ToHostMigration::Decline);
        }
        self.stage = ClientStage::Idle;
        // A device whose arming failed never switches: a `Switch` that
        // arrived while its bootstrap was not ready is dropped with the
        // bundle (`Idle` counts as settled, so it would fire in this poll).
        self.forget_bundle();
        self.state = match fail {
            Fail::Refused(reason) => ArmingState::Refused { reason },
            Fail::Unprotected(reason) => ArmingState::Unprotected { reason },
        };
    }

    fn on_message(&mut self, network: &mut QuicClient, message: ToClientMigration, now_ms: u64) {
        match message {
            ToClientMigration::Ask => {
                // A new Ask begins a new attempt: a yes given to an earlier
                // one does not carry over (attempts are bound by ordering on
                // this link, as the payloads carry no attempt id).
                let fresh = match self.stage {
                    ClientStage::Idle => !self.busy(),
                    ClientStage::Asked | ClientStage::Willing => true,
                    _ => false,
                };
                if fresh {
                    self.stage = ClientStage::Asked;
                    self.state = ArmingState::Asking;
                    self.asked_ms = now_ms;
                } else {
                    self.ignored += 1;
                }
            }
            ToClientMigration::Offer { code, descriptor } => {
                if !matches!(self.stage, ClientStage::Willing) {
                    // Never consent without this person's yes.
                    self.ignored += 1;
                    return;
                }
                if let Err(Fail::Refused(reason) | Fail::Unprotected(reason)) =
                    self.consent(network, &code, &descriptor, now_ms)
                {
                    send_to_host(network, &ToHostMigration::Decline);
                    self.stage = ClientStage::Idle;
                    self.state = ArmingState::Refused { reason };
                }
            }
            ToClientMigration::Setup {
                descriptor,
                initial,
            } => {
                if let Err(reason) = self.on_setup(network, descriptor, initial) {
                    log::warn!("[arming] setup refused: {reason}");
                    self.ignored += 1;
                    self.stage = ClientStage::Idle;
                    self.state = ArmingState::Refused { reason };
                }
            }
            ToClientMigration::Withdrawn { reason } => {
                self.stage = ClientStage::Idle;
                self.acked = None;
                self.forget_bundle();
                self.state = ArmingState::Refused { reason };
            }
            ToClientMigration::Unprotected { reason } => {
                self.stage = ClientStage::Idle;
                self.acked = None;
                self.forget_bundle();
                self.state = ArmingState::Unprotected { reason };
            }
            // The armed bundle (C2, C6): kept until `Switch`, and only by a
            // device that acknowledged a setup.
            ToClientMigration::Armed { armed, certificate }
                if self.acked.is_some() && self.bundle.is_none() =>
            {
                self.bundle = Some((armed, certificate));
            }
            ToClientMigration::Standby { addr, token }
                if self.bundle.is_some() && self.bundle_standby.is_none() =>
            {
                self.bundle_standby = Some((addr, token));
            }
            ToClientMigration::Switch { token }
                if self.bundle.is_some() && self.switch.is_none() && self.switch_due.is_none() =>
            {
                if self.bootstrap_settled() {
                    self.on_switch(network, token)
                } else {
                    self.switch_due = Some(token);
                }
            }
            _ => self.ignored += 1,
        }
    }

    fn forget_bundle(&mut self) {
        self.bundle = None;
        self.bundle_standby = None;
        self.switch_due = None;
        self.switch = None;
    }

    /// C7: verify the bundle against the acknowledged setup, and only then
    /// close the ordinary link. A refused bundle leaves the link open: the
    /// host closes it as a straggler and reports this device unprotected.
    fn on_switch(&mut self, network: &mut QuicClient, token: [u8; 32]) {
        let verified = match (
            &self.acked,
            &self.bundle,
            network.migration_keys(&self.admission),
        ) {
            (Some(acked), Some((armed, certificate)), Ok((local, _))) => verify_bundle(
                acked,
                local,
                armed,
                certificate,
                self.bundle_standby.as_ref(),
                token,
            ),
            (_, _, Err(e)) => Err(format!("The host link is not admitted ({e}).")),
            _ => Err("The switch came without the armed bundle.".into()),
        };
        // Without the room's address this device could not re-dial: it stays
        // on its ordinary link rather than close it for nothing.
        let verified = verified.and_then(|v| match self.rejoin {
            Some(_) => Ok(v),
            None => Err("This device does not know the room's address to rejoin.".into()),
        });
        match verified {
            Ok(verified) => {
                network.close();
                self.switch = Some(Box::new(verified));
                self.state = ArmingState::Switching;
            }
            Err(reason) => {
                log::warn!("[arming] switch refused: {reason}");
                self.ignored += 1;
                self.forget_bundle();
                self.state = ArmingState::Unprotected { reason };
            }
        }
    }

    fn busy(&self) -> bool {
        matches!(
            self.state,
            ArmingState::AwaitingConsent | ArmingState::Activating
        )
    }

    /// Phase 2 on the selected device, without asking the person again.
    fn consent(
        &mut self,
        network: &mut QuicClient,
        code: &str,
        descriptor: &[u8],
        now_ms: u64,
    ) -> std::result::Result<(), Fail> {
        if let Some(reason) = consent_link_refusal(network.link_path()) {
            return Err(Fail::Refused(reason.into()));
        }
        if self.code.as_deref().is_some_and(|dialled| dialled != code) {
            return Err(Fail::Refused("The offer names a different room.".into()));
        }
        // A join by address takes the code from this offer: it came over the
        // admitted link, and `consent_lobby_offer` binds the host-signed
        // descriptor to it and to the link's host key.
        let consented =
            consent_lobby_offer(network, &self.identity, code, descriptor, &self.admission)
                .map_err(|e| Fail::Refused(format!("The offer did not verify ({e}).")))?;
        let handle = decented_net::host_standby(&self.cfg, &self.identity, code, consented.clone())
            .map_err(|e| Fail::Refused(format!("The standby could not listen ({e}).")))?;
        self.code = Some(code.to_owned());
        self.stage = ClientStage::Listening {
            descriptor: consented,
            listener: QuicHost::new(handle),
            since_ms: now_ms,
        };
        self.state = ArmingState::Activating;
        Ok(())
    }

    /// Every client: verify the host's setup and sign the capability ACK once.
    fn on_setup(
        &mut self,
        network: &mut QuicClient,
        descriptor: Vec<u8>,
        initial: [u8; 32],
    ) -> std::result::Result<(), String> {
        if let Some((seen, seen_initial, ack)) = &self.acked {
            if *seen == descriptor && *seen_initial == initial {
                // A repeated Setup gets the same bytes, never a new signature.
                send_to_host(network, &ToHostMigration::Ack { ack: ack.clone() });
                return Ok(());
            }
            return Err("A second, different arming setup was refused.".into());
        }
        let decoded = Descriptor::decode(&descriptor)
            .map_err(|e| format!("The arming setup was unreadable ({e})."))?;
        decoded
            .verify()
            .map_err(|e| format!("The arming setup did not verify ({e})."))?;
        let (local, host_key) = network
            .migration_keys(&self.admission)
            .map_err(|e| format!("The host link is not admitted ({e})."))?;
        let root = &decoded.root;
        // A join by address that was never offered has no code to compare:
        // the descriptor's host must still be the key its link proved.
        let code = match &self.code {
            Some(code) => room_code_hash(code).map_err(|e| e.to_string())?,
            None => root.code,
        };
        let content = builtin_content().map_err(|e| e.to_string())?;
        if self.identity.pubkey().to_bytes() != local
            || root.host != host_key
            || root.controller != host_key
            || root.app != crate::net::APP_TAG
            || root.game_version != u32::from(crate::proto::PROTO_VERSION)
            || root.checkpoint_version != SCHEMA
            || root.content != content
            || root.code != code
        {
            return Err("The arming setup is not for this room and host.".into());
        }
        if root.standby == local {
            let consented = match &self.stage {
                ClientStage::Pairing { descriptor, .. }
                | ClientStage::Sink(_, descriptor)
                | ClientStage::ArmedSink(_, descriptor) => Some(descriptor),
                _ => None,
            };
            if consented != Some(&decoded) {
                return Err(
                    "The arming setup names this device as a backup it did not consent to be."
                        .into(),
                );
            }
        }
        let player = root
            .members
            .iter()
            .find(|m| m.key == Some(local))
            .map(|m| m.player)
            .ok_or("This device is not in the arming roster.")?;
        let ack = CapabilityAck::sign(root, player, initial, 1, self.identity.keys())
            .and_then(|ack| ack.encode(root))
            .map_err(|e| format!("The capability ACK could not be signed ({e})."))?;
        send_to_host(network, &ToHostMigration::Ack { ack: ack.clone() });
        self.acked = Some((descriptor, initial, ack));
        if matches!(self.state, ArmingState::Idle) || self.state.is_finished() {
            self.state = ArmingState::Activating;
        }
        Ok(())
    }

    fn services(&self) -> impl FnMut() -> Services {
        let admission = self.admission.clone();
        let keys = self.identity.keys().clone();
        move || Services {
            admission: Some(admission.clone()),
            presence: Some(crate::presence::signer_from_keys(&keys)),
        }
    }

    fn step(&mut self, network: &mut QuicClient, now_ms: u64) -> std::result::Result<(), Fail> {
        match &mut self.stage {
            ClientStage::Listening {
                listener, since_ms, ..
            } => {
                if now_ms.saturating_sub(*since_ms) >= CONSENT_WINDOW_MS {
                    return Err(Fail::Refused("The standby listener did not start.".into()));
                }
                if listener.poll().is_some() {
                    return Err(Fail::Refused(
                        "The standby listener had a peer before consent.".into(),
                    ));
                }
                if let Some(reason) = listener.failure() {
                    return Err(Fail::Refused(format!(
                        "The standby could not listen ({reason})."
                    )));
                }
                if !listener.is_ready() {
                    return Ok(());
                }
                let handle = listener
                    .handle()
                    .ok_or(Fail::Refused("The standby listener closed.".into()))?;
                let addr = standby_addr(handle, self.advertise).ok_or(Fail::Refused(
                    "This device has no local network address for the standby.".into(),
                ))?;
                let token = unhex32(&handle.lan_token()).ok_or(Fail::Refused(
                    "The standby listener has no admission token.".into(),
                ))?;
                let ClientStage::Listening {
                    descriptor,
                    listener,
                    ..
                } = std::mem::replace(&mut self.stage, ClientStage::Idle)
                else {
                    unreachable!()
                };
                let encoded = descriptor.encode().map_err(|e| {
                    Fail::Refused(format!("The consent could not be encoded ({e})."))
                })?;
                send_to_host(
                    network,
                    &ToHostMigration::Consent {
                        descriptor: encoded,
                        addr: addr.to_string(),
                        token,
                    },
                );
                self.stage = ClientStage::Pairing {
                    descriptor,
                    listener,
                    since_ms: now_ms,
                };
                Ok(())
            }
            ClientStage::Pairing {
                listener, since_ms, ..
            } => {
                if now_ms.saturating_sub(*since_ms) >= CONSENT_WINDOW_MS {
                    return Err(Fail::Refused(
                        "The host did not connect the pair link within 5 s.".into(),
                    ));
                }
                let peer = match listener.poll() {
                    None => return Ok(()),
                    Some(HostNetEvent::Joined { peer, .. }) => peer,
                    Some(_) => {
                        return Err(Fail::Refused(
                            "The pair link sent data before it was admitted.".into(),
                        ))
                    }
                };
                let ClientStage::Pairing {
                    descriptor,
                    listener,
                    ..
                } = std::mem::replace(&mut self.stage, ClientStage::Idle)
                else {
                    unreachable!()
                };
                let sink = LobbyStandby::new(
                    descriptor.clone(),
                    listener,
                    peer,
                    now_ms,
                    self.admission.clone(),
                )
                .map_err(|e| Fail::Refused(format!("The pair link was not admitted ({e}).")))?;
                self.stage = ClientStage::Sink(Box::new(sink), descriptor);
                Ok(())
            }
            ClientStage::Sink(sink, _) => {
                let ready = sink
                    .poll(now_ms)
                    .map_err(|e| Fail::Unprotected(format!("Arming failed ({e}).")))?;
                if ready {
                    let services = self.services();
                    let ClientStage::Sink(sink, descriptor) =
                        std::mem::replace(&mut self.stage, ClientStage::Idle)
                    else {
                        unreachable!()
                    };
                    let armed = sink
                        .arm(self.identity.keys(), now_ms, services)
                        .map_err(|e| Fail::Unprotected(format!("Arming failed ({e}).")))?;
                    self.stage = ClientStage::ArmedSink(Box::new(armed), descriptor);
                }
                Ok(())
            }
            ClientStage::ArmedSink(armed, _) => {
                let sent = armed
                    .poll(now_ms)
                    .map_err(|e| Fail::Unprotected(format!("Arming failed ({e}).")))?;
                if sent && !self.hold_bootstrap {
                    let ClientStage::ArmedSink(armed, _) =
                        std::mem::replace(&mut self.stage, ClientStage::Idle)
                    else {
                        unreachable!()
                    };
                    let bootstrap = armed
                        .finish(now_ms)
                        .map_err(|e| Fail::Unprotected(format!("Arming failed ({e}).")))?;
                    self.stage = ClientStage::Standby(Box::new(bootstrap));
                    self.state = ArmingState::Armed;
                }
                Ok(())
            }
            ClientStage::Asked if now_ms.saturating_sub(self.asked_ms) >= ANSWER_WINDOW_MS => Err(
                Fail::Refused("The backup did not answer within 60 s.".into()),
            ),
            ClientStage::Willing if now_ms.saturating_sub(self.asked_ms) >= ANSWER_WINDOW_MS => {
                Err(Fail::Refused(
                    "The host did not send the backup offer within 60 s.".into(),
                ))
            }
            ClientStage::Idle
            | ClientStage::Asked
            | ClientStage::Willing
            | ClientStage::Standby(_) => Ok(()),
        }
    }
}

/// The standby listener's LAN address, composed as Fray's LAN beacon does:
/// the listener's own address when it is bound to one, else this device's
/// LAN IPv4 with the listener's port.
fn standby_addr(
    handle: &decented_net::HostHandle,
    advertise: Option<IpAddr>,
) -> Option<SocketAddr> {
    let local = handle.local_addr()?;
    let ip = match advertise {
        Some(ip) => ip,
        None if !local.ip().is_unspecified() => local.ip(),
        None => IpAddr::V4(decented_net::nat::candidates::local_outbound_v4()?),
    };
    Some(SocketAddr::new(ip, local.port()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{HostNetEvent, LinkPath};

    fn joined(peer: PeerKey) -> HostNetEvent {
        HostNetEvent::Joined {
            peer,
            path: LinkPath::Lan,
            persona: None,
            nearby: false,
        }
    }
    fn frame(peer: PeerKey, len: usize) -> HostNetEvent {
        HostNetEvent::Reliable {
            peer,
            bytes: vec![7; len],
        }
    }

    #[test]
    fn a_left_whose_joined_is_queued_collapses_the_churn() {
        let mut events = BootstrapEvents::default();
        assert_eq!(events.admit_peer(joined(1)), PeerAdmit::Kept);
        assert_eq!(events.admit_peer(frame(1, 10)), PeerAdmit::Kept);
        assert_eq!(events.admit_peer(joined(2)), PeerAdmit::Kept);
        for _ in 0..3 {
            assert_eq!(
                events.admit_peer(HostNetEvent::Left { peer: 1 }),
                PeerAdmit::Dropped
            );
            assert_eq!(events.admit_peer(joined(1)), PeerAdmit::Kept);
        }
        assert_eq!(
            events.admit_peer(HostNetEvent::Left { peer: 1 }),
            PeerAdmit::Dropped
        );
        assert_eq!(events.peers.churn_collapsed, 4);
        // Only the other peer's `Joined` is left, and no bytes are held.
        assert_eq!(events.events.len(), 1);
        assert!(matches!(
            events.events[0],
            HostNetEvent::Joined { peer: 2, .. }
        ));
        assert_eq!(events.bytes, 0);
        // A `Left` whose `Joined` was already handed on is kept, once.
        events.events.clear();
        assert_eq!(
            events.admit_peer(HostNetEvent::Left { peer: 2 }),
            PeerAdmit::Kept
        );
        assert_eq!(events.events.len(), 1);
    }

    #[test]
    fn a_peer_that_would_overflow_the_shared_queue_closes_only_its_link() {
        let mut events = BootstrapEvents::default();
        // The shared queue is nearly full of other (bootstrap) events.
        let max = decented_net::migration::MAX_JOURNAL_RECORDS;
        for _ in 0..max - 1 {
            events.push(HostNetEvent::Left { peer: 99 }).unwrap();
        }
        assert_eq!(events.admit_peer(joined(5)), PeerAdmit::Kept);
        assert_eq!(events.events.len(), max);
        // The next event of peer 5 would overflow the shared queue: peer 5 is
        // purged and closed, nothing else changes, and nothing fails.
        assert_eq!(events.admit_peer(frame(5, 8)), PeerAdmit::Close);
        assert_eq!(events.peers.links_closed, 1);
        assert_eq!(events.events.len(), max - 1);
        assert!(events.events.iter().all(|e| event_peer(e) == 99));
        // Its trailing frames are dropped until its `Left`, then forgotten.
        assert_eq!(events.admit_peer(frame(5, 8)), PeerAdmit::Dropped);
        assert_eq!(events.peers.closed_dropped, 1);
        assert_eq!(
            events.admit_peer(HostNetEvent::Left { peer: 5 }),
            PeerAdmit::Dropped
        );
        assert!(!events.closed.contains(&5));
        // Byte overflow of the shared queue closes the same way.
        let mut events = BootstrapEvents::default();
        let half = decented_net::migration::MAX_JOURNAL_BYTES / 2;
        events.push(frame(98, half)).unwrap();
        events.push(frame(98, half - 4)).unwrap();
        assert_eq!(events.admit_peer(frame(6, 8)), PeerAdmit::Close);
        assert_eq!(events.events.len(), 2);
    }

    #[test]
    fn a_peer_that_sends_only_lossy_datagrams_is_eventually_closed() {
        let mut events = BootstrapEvents::default();
        assert_eq!(events.admit_peer(joined(3)), PeerAdmit::Kept);
        let lossy = |peer| HostNetEvent::Lossy {
            peer,
            bytes: vec![1],
        };
        for _ in 0..PEER_LOSSY_DROPS {
            assert_eq!(events.admit_peer(lossy(3)), PeerAdmit::Dropped);
        }
        assert_eq!(events.admit_peer(lossy(3)), PeerAdmit::Close);
        assert_eq!(events.peers.links_closed, 1);
        assert!(events.events.is_empty(), "its queued Joined is purged");
        assert_eq!(events.admit_peer(lossy(3)), PeerAdmit::Dropped);
        assert_eq!(events.peers.closed_dropped, 1);
        assert_eq!(events.peers.lossy_dropped, PEER_LOSSY_DROPS + 1);
    }

    #[test]
    fn tokens_round_trip_through_hex_and_bad_text_is_refused() {
        let token = [0xA7u8; 32];
        assert_eq!(unhex32(&hex(&token)), Some(token));
        assert_eq!(unhex32("00"), None);
        assert_eq!(unhex32(&"zz".repeat(32)), None);
    }

    #[test]
    fn only_private_network_addresses_are_dialled() {
        for ok in [
            "192.168.1.20",
            "10.0.0.2",
            "172.16.4.4",
            "127.0.0.1",
            "fe80::1",
            "fd00::2",
        ] {
            assert!(is_lan_ip(ok.parse().unwrap()), "{ok}");
        }
        for bad in ["8.8.8.8", "100.64.0.1", "2001:db8::1", "0.0.0.0"] {
            assert!(!is_lan_ip(bad.parse().unwrap()), "{bad}");
        }
    }

    #[test]
    fn a_wire_reason_is_cut_to_its_bound_on_a_character_boundary() {
        let long = "é".repeat(150);
        let cut = wire_reason(&long);
        assert!(cut.len() <= MAX_MIGRATION_REASON);
        assert_eq!(cut.len(), MAX_MIGRATION_REASON);
        assert_eq!(wire_reason("short"), "short");
    }

    fn lossy(peer: PeerKey) -> HostNetEvent {
        HostNetEvent::Lossy {
            peer,
            bytes: vec![0xEE],
        }
    }

    /// A host with one seated loopback player, for replaying held events.
    fn seated_host() -> (HostAuthority, crate::ClientSession, PeerKey) {
        use crate::transport::{LoopClock, LoopbackConfig, LoopbackHub};
        let hub = LoopbackHub::new(LoopClock::manual().0, 7);
        let mut host = HostAuthority::new(Box::new(hub.host()), crate::HostConfig::default());
        let mut client =
            crate::ClientSession::new(Box::new(hub.connect(LoopbackConfig::PERFECT)), "A", 0u8);
        for now in 0..2000 {
            host.update(now);
            client.update(now);
            if host.human_count() == 1 {
                let peer = *host.peer_slot.keys().next().unwrap();
                return (host, client, peer);
            }
        }
        panic!("the loopback player never sat down");
    }

    /// With the boundary's global cap full, a `Left` is still held (once),
    /// and replays exactly once when the boundary ends; an ordinary event over
    /// the cap fails arming but is held, not dropped.
    #[test]
    fn a_left_is_held_outside_the_full_cap_and_replays_once_at_the_thaw() {
        let (mut host, _client, seated) = seated_host();
        host.migration_freeze();
        let mut frozen = Frozen::new(0);
        // Fill the cap from many peers, each within its own budget.
        let mut peer = 10_000;
        while frozen.held.len() < MAX_JOURNAL_RECORDS {
            for _ in 0..HELD_PER_PEER_RECORDS {
                if frozen.held.len() == MAX_JOURNAL_RECORDS {
                    break;
                }
                assert!(matches!(frozen.hold(lossy(peer)), Ok(None)));
            }
            peer += 1;
        }
        assert!(matches!(
            frozen.hold(HostNetEvent::Left { peer: seated }),
            Ok(None)
        ));
        let lefts = |f: &Frozen| {
            f.held
                .iter()
                .filter(|e| matches!(e, HostNetEvent::Left { peer } if *peer == seated))
                .count()
        };
        assert_eq!(lefts(&frozen), 1);
        // An ordinary event over the cap: arming fails, nothing is dropped.
        let before = frozen.held.len();
        assert!(matches!(
            frozen.hold(lossy(peer + 1)),
            Err(Fail::Unprotected(reason)) if reason.contains("Too much traffic")
        ));
        assert_eq!(frozen.held.len(), before + 1);
        assert_eq!(lefts(&frozen), 1);
        // Frozen: nothing is read, and the clock does not move.
        let at_freeze = host.now;
        host.update(4000);
        assert_eq!(host.human_count(), 1);
        assert_eq!(host.now, at_freeze);
        host.migration_thaw(frozen.held);
        assert_eq!(host.human_count(), 1, "nothing is read before the update");
        host.update(5000);
        assert_eq!(host.human_count(), 0, "the held Left replayed");
        assert!(host.migration_held.is_empty());
    }

    /// Migration parts count against the sender's own budget; one peer over
    /// it is closed (its held events dropped, never its `Left`) without
    /// touching another peer's.
    #[test]
    fn a_peer_over_its_budget_is_closed_without_touching_another() {
        let mut frozen = Frozen::new(0);
        assert!(matches!(frozen.hold(lossy(1)), Ok(None)));
        assert!(matches!(frozen.hold(lossy(2)), Ok(None)));
        for _ in 1..HELD_PER_PEER_RECORDS {
            assert_eq!(frozen.charge(2, 10), None);
        }
        assert_eq!(frozen.charge(2, 10), Some(2));
        assert!(frozen.closed.contains(&2));
        assert!(matches!(frozen.hold(lossy(2)), Ok(None)));
        assert!(frozen.held.iter().all(|e| event_peer(e) == 1));
        assert!(matches!(
            frozen.hold(HostNetEvent::Left { peer: 2 }),
            Ok(None)
        ));
        assert_eq!(frozen.held.len(), 2);
        // Peer 1 still has its whole budget.
        for _ in 1..HELD_PER_PEER_RECORDS {
            assert_eq!(frozen.charge(1, 10), None);
        }
    }

    #[test]
    fn a_relayed_player_refuses_arming_as_not_on_the_lan() {
        use crate::proto::LinkKind;
        let (mut host, _client, seated) = seated_host();
        host.cfg.require_persona = Some(crate::PersonaCheck::new(|_| Ok(())));
        let cfg = NetConfig::new(
            std::env::temp_dir().join("twang-migration-unused"),
            crate::net::APP_TAG,
        )
        .lan_only();
        let room = decented_net::RoomInfo {
            name: "Arming test".into(),
            max_players: 8,
        };
        let mut network = QuicHost::new(decented_net::host(&cfg, &Identity::ephemeral(), room));
        let started = std::time::Instant::now();
        while !network.is_ready() {
            assert!(crate::transport::HostTransport::poll(&mut network).is_none());
            assert!(network.failure().is_none(), "{:?}", network.failure());
            assert!(started.elapsed() < std::time::Duration::from_secs(15));
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let bots = BotCrew::new(
            crate::transport::LoopbackHub::new(crate::transport::LoopClock::manual().0, 8),
            twang_core::Difficulty::Normal,
            8,
        );
        let slot = host.peer_slot[&seated];
        let name = host.players[&slot].name.clone();
        host.players.get_mut(&slot).unwrap().link = LinkKind::Lan;
        host.players.get_mut(&slot).unwrap().persona = Some(crate::PeerPersona {
            pubkey: [7; 32],
            attestation: Some("signed in".into()),
            inbox_relays: Vec::new(),
        });
        assert_eq!(arming_refusal(&host, &bots, &network, seated), None);
        // A guest anywhere in the room (seated, or still on the confirm
        // screen) refuses it: the switch could never seat them again.
        host.cfg.require_persona = Some(crate::PersonaCheck::new(|_| Err("not signed in".into())));
        assert_eq!(
            arming_refusal(&host, &bots, &network, seated),
            Some(format!("Arming needs everyone signed in: {name} is not."))
        );
        host.cfg.require_persona = Some(crate::PersonaCheck::new(|_| Ok(())));
        assert_eq!(arming_refusal(&host, &bots, &network, seated), None);
        host.pending.insert(99, super::super::super::Pending { path: LinkPath::Lan, since: 0, persona: None, needs_accept: false, accepted: false, hello: None });
        assert_eq!(
            arming_refusal(&host, &bots, &network, seated),
            Some("Arming needs everyone signed in: a joiner is not.".into())
        );
        host.pending.clear();
        host.players.get_mut(&slot).unwrap().link = LinkKind::Relayed;
        assert_eq!(
            arming_refusal(&host, &bots, &network, seated),
            Some(format!(
                "Arming is LAN-only: {name} did not join over the local network."
            ))
        );
    }

    #[test]
    fn a_relayed_device_may_not_consent_as_not_on_the_lan() {
        assert_eq!(consent_link_refusal(Some(LinkPath::Lan)), None);
        assert_eq!(
            consent_link_refusal(Some(LinkPath::Relayed)),
            Some("Arming is LAN-only: this device did not join over the local network.")
        );
    }

    /// A peer joining while held (here over Bluetooth) is seen at the next
    /// phase-2 poll (and at `finish`), whatever its path.
    #[test]
    fn a_held_join_on_any_path_is_seen() {
        let mut frozen = Frozen::new(0);
        assert!(!frozen.joined());
        assert!(matches!(
            frozen.hold(HostNetEvent::Joined {
                peer: 9,
                path: LinkPath::Bluetooth,
                persona: None,
                nearby: false,
            }),
            Ok(None)
        ));
        assert!(frozen.joined());
    }
}
