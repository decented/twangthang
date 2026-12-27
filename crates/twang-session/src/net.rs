//! [`HostTransport`] / [`ClientTransport`] over `decented-net` (QUIC).

pub use decented_net::{Admission, InviteId};
use decented_net::{
    Bytes, ClientEvent, ClientHandle, DisconnectReason, FailReason, HostEvent, HostHandle,
    Identity, JoinStage, Listener, NetConfig, PathKind, PeerId, RoomInfo,
};

use crate::transport::{
    ClientNetEvent, ClientTransport, HostIdentity, HostNetEvent, HostTransport, LinkPath, PeerKey, PeerPersona,
};

/// Existing online-game namespace, also pinned by migration descriptors.
pub const APP_TAG: &str = "twangthang";

/// How many bytes of lossy messages (field snapshots) may wait in an end's send
/// queue. A newer snapshot of a field supersedes a queued one, so when a link
/// falls behind it is better to drop the oldest than to deliver them late.
/// Room for two full-size messages ([`crate::proto::MAX_MSG`]) with Fray's
/// accounting, and for more than two rounds of ordinary snapshots from a full
/// room. Reliable traffic keeps its own budget.
pub const LOSSY_SEND_QUEUE_BYTES: usize = 3072;

const _: () = assert!(LOSSY_SEND_QUEUE_BYTES >= 2 * (crate::proto::MAX_MSG + 32));

/// Network settings for Twang Thang with the data dir where the identity key lives.
pub fn net_config(data_dir: impl AsRef<std::path::Path>) -> NetConfig {
    let mut cfg = NetConfig::new(data_dir.as_ref(), APP_TAG);
    cfg.lossy_send_queue_bytes = LOSSY_SEND_QUEUE_BYTES;
    cfg
}

/// A room of a Keep: a room on a Fray [`Listener`] (one UDP port, many rooms),
/// for a host with no seat. `cfg` is the room's net config; its
/// `host_has_player` is cleared (every one of Fray's seats is a remote
/// person's) and its `app_tag` must be [`APP_TAG`]. Read the code from
/// [`QuicHost::code`] once `is_ready()`. Put an admission gate on it with
/// [`QuicHost::set_admission_gate`], and run it with
/// [`crate::HostAuthority::new_dedicated`].
pub fn host_room_on(listener: &Listener, cfg: &NetConfig, id: &Identity, room_name: &str) -> QuicHost {
    let mut cfg = cfg.clone();
    cfg.host_has_player = false;
    let room = RoomInfo {
        name: room_name.chars().take(24).collect(),
        max_players: crate::host::MAX_PLAYERS as u8,
    };
    QuicHost::new(listener.host(&cfg, id, room))
}

/// Join by invite (online, through the relays): the Keep's runtime public key
/// and the invite's secret are the two halves of an invite link. Only a host
/// whose key is `host_key` is joined. A failure is worded for a Keep, not a
/// room code: see [`join_failure_text`].
pub fn join_invite(cfg: &NetConfig, id: &Identity, secret: &[u8; 32], host_key: [u8; 32]) -> QuicClient {
    QuicClient { invite: true, ..QuicClient::new(decented_net::join_invite(cfg, id, secret, host_key)) }
}

/// [`join_invite`] over a caller-supplied relay (tests, with Fray's `FakeRelayHub`).
pub fn join_invite_with_relay(
    cfg: &NetConfig,
    id: &Identity,
    secret: &[u8; 32],
    host_key: [u8; 32],
    relay: Box<dyn decented_net::relay::RendezvousRelay>,
) -> QuicClient {
    QuicClient {
        invite: true,
        ..QuicClient::new(decented_net::join_invite_with_relay(cfg, id, secret, host_key, relay))
    }
}

/// What a Keep that does not answer an invite join, or turns it away, means
/// to the player. An invite has no code, and a revoked invite gets no answer
/// at all, so these never speak of one.
pub const INVITE_NO_ANSWER: &str = "The Keep didn't answer. The invite may have been revoked, or the Keep is offline.";
pub const INVITE_NOT_ADMITTED: &str = "The Keep didn't let us in. The invite may have been revoked.";
/// What a room code nobody answers means to the player.
pub const CODE_NO_ANSWER: &str = "No game answered that code. Check the code and that the room is still open.";

/// Whether a join by code or invite failed because no host answered it,
/// a relay's refusal to carry the offer included. Fray reports that refusal
/// only as `Network` text, so the one match on its words is here.
fn nobody_answered(reason: &FailReason, stage: JoinStage) -> bool {
    match reason {
        FailReason::NoAnswer => true,
        FailReason::Network(detail) => {
            matches!(stage, JoinStage::FindingHost) && detail.starts_with("A relay rejected a join offer and no host answered.")
        }
        _ => false,
    }
}

/// A failed join's text: the reason, then the stage in brackets. A join nobody
/// answered is worded for what was dialled: a Keep (`invite`) or a room code.
/// A Keep that turns an invite away is worded for a Keep too; every other
/// reason keeps Fray's words.
pub fn join_failure_text(reason: &FailReason, stage: JoinStage, invite: bool) -> String {
    match reason {
        _ if nobody_answered(reason, stage) => format!("{} [{stage:?}]", if invite { INVITE_NO_ANSWER } else { CODE_NO_ANSWER }),
        FailReason::NotAdmitted if invite => format!("{INVITE_NOT_ADMITTED} [{stage:?}]"),
        _ => format!("{reason} [{stage:?}]"),
    }
}

/// A joiner as an [`AdmissionGate`] sees it. `persona` means what it does in
/// Stampede's `JoinInfo`: the **verified** persona key, or `None` when the
/// joiner's attestation did not verify (missing, expired, for another app or
/// for another runtime key). Twang's own persona check still runs in
/// [`crate::HostAuthority`] after the gate, so an unverified joiner is not
/// refused here; a gate that binds a personal invite to a person must treat
/// `None` as "not this person" and refuse. Bind only to `persona`, never to
/// `link`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinInfo {
    pub peer: PeerKey,
    /// Which admission token the joiner proved: the room code, the LAN token
    /// or an invite ([`InviteId`]).
    pub admitted_by: Admission,
    /// The persona key from the joiner's attestation, verified for
    /// [`APP_TAG`] and the runtime key its link proved. `None`: unverified.
    pub persona: Option<[u8; 32]>,
    /// What the link itself proved, **unverified**: the joiner's runtime key
    /// (QUIC-authenticated, not the persona key), its raw attestation and its
    /// inbox relays. For logs and diagnostics; not an identity to bind to.
    pub link: PeerPersona,
    pub path: LinkPath,
}

/// The persona key an attestation verifies to, for [`APP_TAG`] and the runtime
/// key the link proved, at unix time `now`; `None` if it does not verify.
fn verified_persona_key(link: &PeerPersona, now: u64) -> Option<[u8; 32]> {
    let json = link.attestation.as_deref()?;
    let runtime = nostr::PublicKey::from_byte_array(link.pubkey);
    let info = decented_signet::verify_attestation(APP_TAG, json.as_bytes(), &runtime, now).ok()?;
    Some(info.persona.to_bytes())
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t| t.as_secs()).unwrap_or(0)
}

/// Decides whether a joiner is let in (`Err` carries why, for logs). A refused
/// peer is disconnected (not banned: it may come back with a valid invite) and
/// never reaches the host as `Joined`, and nothing it had already queued does
/// either. A host with no gate (the phone app) admits as before.
pub type AdmissionGate = Box<dyn FnMut(&JoinInfo) -> Result<(), String> + Send>;

/// A hosted room as a [`HostTransport`]. Room-level events (`Ready`, `Failed`)
/// are kept for the app to read via [`QuicHost::code`] / [`QuicHost::failure`].
pub struct QuicHost {
    handle: Option<HostHandle>,
    ready: bool,
    failure: Option<String>,
    migration_peers: std::collections::BTreeMap<PeerKey, PeerPersona>,
    /// Which admission token each peer that was let in proved.
    admitted: std::collections::HashMap<PeerKey, Admission>,
    gate: Option<AdmissionGate>,
}

impl QuicHost {
    pub fn new(handle: HostHandle) -> Self {
        QuicHost { handle: Some(handle), ready: false, failure: None ,
            migration_peers: Default::default(),
            admitted: Default::default(),
            gate: None,}
    }

    /// Put a gate in front of admission (see [`AdmissionGate`]). The Keep uses
    /// it to apply its invite rules; the app does not set one, and then every
    /// peer is let in. Gate or not, frames and leaves of a peer the game never
    /// saw join (one the gate refused, say) are dropped here.
    pub fn set_admission_gate(&mut self, gate: AdmissionGate) {
        self.gate = Some(gate);
    }

    /// The connected peers that were let in by this invite, in peer order.
    pub fn peers_admitted_by(&self, invite: InviteId) -> Vec<PeerKey> {
        let mut peers: Vec<PeerKey> = self
            .admitted
            .iter()
            .filter(|(_, by)| **by == Admission::Invite(invite))
            .map(|(&peer, _)| peer)
            .collect();
        peers.sort_unstable();
        peers
    }

    /// Which admission token a connected peer proved.
    pub fn peer_admission(&self, peer: PeerKey) -> Option<Admission> {
        self.admitted.get(&peer).copied()
    }

    /// The listener handle, for calls that need `&mut` (a Keep rotating the
    /// room's code with [`HostHandle::rotate_code`] while its players stay).
    pub fn handle_mut(&mut self) -> Option<&mut HostHandle> {
        self.handle.as_mut()
    }

    pub fn code(&self) -> Option<&str> {
        self.handle.as_ref().map(|h| h.code())
    }

    pub fn is_ready(&self) -> bool {
        self.ready
    }

    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    pub fn handle(&self) -> Option<&HostHandle> {
        self.handle.as_ref()
    }

    /// Migration reuses the caller's existing game verifier on the actual
    /// Identify metadata. Retaining that metadata does not approve a peer.
    pub fn migration_peer_key(
        &self,
        peer: PeerKey,
        admission: &crate::PersonaCheck,
    ) -> decented_net::migration::Result<[u8; 32]> {
        use decented_net::migration::Error;
        let persona = self.migration_peers.get(&peer).ok_or(Error::Unauthorized)?;
        let key = self
            .handle
            .as_ref()
            .and_then(|h| h.peer_key(PeerId(peer)))
            .ok_or(Error::Unauthorized)?
            .to_bytes();
        if persona.pubkey != key {
            return Err(Error::Unauthorized);
        }
        admission
            .check(Some(persona))
            .map_err(|_| Error::Unauthorized)?;
        Ok(key)
    }

    pub fn migration_channel(
        &self,
        peer: PeerKey,
        admission: &crate::PersonaCheck,
    ) -> decented_net::migration::Result<decented_net::migration::Channel> {
        self.migration_peer_key(peer, admission)?;
        self.handle
            .as_ref()
            .ok_or(decented_net::migration::Error::Closed)?
            .migration_channel(PeerId(peer))
            .map_err(|_| decented_net::migration::Error::Unauthorized)
    }

    /// Pin this room to the armed descriptor and install the committed
    /// membership, so every later link must prove its root, role and seat.
    /// Fray refuses while any ordinary peer or handshake remains, and closes
    /// the room to ordinary joins.
    pub fn pin_player_routes(
        &self,
        descriptor: &decented_net::migration::Descriptor,
        membership: decented_net::migration::MembershipCertificate,
    ) -> decented_net::migration::Result<()> {
        use decented_net::migration::Error;
        let handle = self.handle.as_ref().ok_or(Error::Closed)?;
        handle
            .pin_session(descriptor.clone())
            .map_err(|_| Error::Unauthorized)?;
        handle
            .update_session_membership(membership)
            .map_err(|_| Error::Unauthorized)
    }

    /// Install a later certified membership on the pinned listener. Fray
    /// checks that it follows the installed one, detaches every link whose
    /// key it no longer lists (reported as that peer's `Left`) and refuses
    /// the key's later connections.
    pub fn update_player_routes(
        &self,
        membership: decented_net::migration::MembershipCertificate,
    ) -> decented_net::migration::Result<()> {
        use decented_net::migration::Error;
        self.handle
            .as_ref()
            .ok_or(Error::Closed)?
            .update_session_membership(membership)
            .map_err(|_| Error::Unauthorized)
    }

    /// The persona a pinned peer identified with, until the listener reports
    /// its `Left`.
    pub fn migration_persona(&self, peer: PeerKey) -> Option<PeerPersona> {
        self.migration_peers.get(&peer).cloned()
    }

    /// Whether `peer`'s connection is already gone while its `Left` is still
    /// waiting to be polled: the handle no longer knows its key.
    pub fn migration_peer_closing(&self, peer: PeerKey) -> bool {
        self.migration_peers.contains_key(&peer)
            && self
                .handle
                .as_ref()
                .and_then(|h| h.peer_key(PeerId(peer)))
                .is_none()
    }
}

/// Join an armed room as a human player on its term-0 Fray player route.
/// The original host's key (`root.host`) is pinned before Identify is sent.
pub fn join_player_route(
    cfg: &decented_net::NetConfig,
    id: &decented_net::Identity,
    addr: std::net::SocketAddr,
    token: &str,
    descriptor: &decented_net::migration::Descriptor,
) -> Result<QuicClient, String> {
    use decented_net::migration::LinkRole;
    session_join(
        cfg,
        id,
        addr,
        token,
        descriptor,
        (LinkRole::Player, LinkRole::Original),
        descriptor.root.host,
    )
}

/// Prepare a roster player's `ControlPlayer` link to the armed standby's
/// passive listener. The standby's key (`root.standby`) is pinned before
/// Identify is sent.
pub fn join_standby_route(
    cfg: &decented_net::NetConfig,
    id: &decented_net::Identity,
    addr: std::net::SocketAddr,
    token: &str,
    descriptor: &decented_net::migration::Descriptor,
) -> Result<QuicClient, String> {
    use decented_net::migration::LinkRole;
    session_join(
        cfg,
        id,
        addr,
        token,
        descriptor,
        (LinkRole::ControlPlayer, LinkRole::Standby),
        descriptor.root.standby,
    )
}

/// One term-0 session-bound join: `roles` are (client, server), and `key`
/// is the server's runtime key, pinned before Identify is sent.
fn session_join(
    cfg: &decented_net::NetConfig,
    id: &decented_net::Identity,
    addr: std::net::SocketAddr,
    token: &str,
    descriptor: &decented_net::migration::Descriptor,
    roles: (
        decented_net::migration::LinkRole,
        decented_net::migration::LinkRole,
    ),
    key: [u8; 32],
) -> Result<QuicClient, String> {
    let root = &descriptor.root;
    let binding = decented_net::migration::ConnectionBinding {
        session: root.session,
        descriptor: root.digest().map_err(|e| e.to_string())?,
        term: 0,
        client: roles.0,
        server: roles.1,
    };
    let key = decented_net::PublicKey::from_slice(&key).map_err(|e| e.to_string())?;
    decented_net::join_session_addr(cfg, id, addr, token, binding, key).map(QuicClient::new)
}

/// What one [`PinnedJoin::poll`] produced.
pub enum PinnedJoinPoll {
    /// Still connecting, or waiting to retry.
    Pending,
    /// The transport is up (its `Connected` event was consumed here).
    Connected(QuicClient),
    /// Refused after the transport was up, or out of attempts. Final.
    Failed(String),
}

/// A session-bound join to a pinned listener (a player route to the original,
/// or a prepared control link to the standby), retried with a bounded,
/// doubling backoff. A pinned Fray listener runs at most two unauthenticated
/// handshakes at once and refuses the rest at the QUIC layer, so concurrent
/// rejoins can be refused for concurrency alone. A failure while still
/// connecting, or an attempt that has not connected by its deadline, is retried
/// on a fresh connection. A refusal once the transport is up (admission, host
/// identity, a closed room) is final, and so is running out of attempts.
///
/// [`PinnedJoin::until`] is the armed switch's variant: the client re-dials
/// as soon as it closed its ordinary link, while the original may not have
/// pinned its listener yet (it waits for every ordinary link to leave). An
/// unpinned listener refuses a session-bound join with `BAD_HELLO` (a session
/// binding it does not expect), which the joiner sees as a handshake-stage
/// `FailReason::Network`, not `RoomClosed`. So that refusal is retried too, as
/// is `RoomClosed` (`CLOSED`: the pin closing a handshake still pending on the
/// unpinned listener), and the join is bounded by one overall deadline
/// instead of an attempt count.
pub struct PinnedJoin {
    dial: Box<dyn FnMut() -> Result<QuicClient, String>>,
    link: Option<QuicClient>,
    attempt_started: std::time::Instant,
    attempt_deadline: std::time::Duration,
    retry_at: Option<std::time::Instant>,
    attempts: u32,
    failed: Option<String>,
    /// [`PinnedJoin::until`]: the overall deadline.
    until: Option<std::time::Instant>,
}

impl PinnedJoin {
    /// Attempts, the first one included ([`PinnedJoin::new`]).
    pub const MAX_ATTEMPTS: u32 = 6;
    /// The wait before the second attempt; it doubles for each later one
    /// (plus up to 15 ms of jitter), so six attempts back off for under 1 s.
    pub const FIRST_BACKOFF: std::time::Duration = std::time::Duration::from_millis(25);
    /// The longest wait between two attempts of [`PinnedJoin::until`].
    pub const MAX_BACKOFF: std::time::Duration = std::time::Duration::from_millis(400);

    /// `dial` opens one fresh connection (for example
    /// [`join_player_route`]). The first attempt starts on the first poll.
    /// `attempt_deadline` must be finite (a few seconds at most): it is the
    /// only bound on an attempt whose handshake hangs with no event, so the
    /// whole join is bounded by six deadlines plus the backoff.
    pub fn new(
        attempt_deadline: std::time::Duration,
        dial: impl FnMut() -> Result<QuicClient, String> + 'static,
    ) -> Self {
        PinnedJoin {
            dial: Box::new(dial),
            link: None,
            attempt_started: std::time::Instant::now(),
            attempt_deadline,
            retry_at: None,
            attempts: 0,
            failed: None,
            until: None,
        }
    }

    /// As [`PinnedJoin::new`], retried (a closed-room refusal and a transient
    /// handshake failure included) until `deadline`, with the backoff capped
    /// at [`PinnedJoin::MAX_BACKOFF`]. An identity, admission or version
    /// refusal stays final.
    pub fn until(
        deadline: std::time::Instant,
        attempt_deadline: std::time::Duration,
        dial: impl FnMut() -> Result<QuicClient, String> + 'static,
    ) -> Self {
        PinnedJoin {
            until: Some(deadline),
            ..Self::new(attempt_deadline, dial)
        }
    }

    /// Connections opened so far.
    pub fn attempts(&self) -> u32 {
        self.attempts
    }

    pub fn poll(&mut self) -> PinnedJoinPoll {
        if let Some(why) = &self.failed {
            return PinnedJoinPoll::Failed(why.clone());
        }
        let now = std::time::Instant::now();
        if self.link.is_none() {
            if self.retry_at.is_some_and(|at| now < at) {
                return PinnedJoinPoll::Pending;
            }
            if self.until.is_some_and(|until| now >= until) {
                let why = format!(
                    "no connection before the deadline (after {} attempts)",
                    self.attempts
                );
                self.failed = Some(why.clone());
                return PinnedJoinPoll::Failed(why);
            }
            self.attempts += 1;
            self.attempt_started = now;
            self.retry_at = None;
            match (self.dial)() {
                Ok(link) => self.link = Some(link),
                Err(why) => return self.retry(why),
            }
        }
        let Some(link) = self.link.as_mut() else {
            return PinnedJoinPoll::Pending;
        };
        while let Some(event) = link.poll() {
            match event {
                ClientNetEvent::Connected { .. } => {
                    return self
                        .link
                        .take()
                        .map_or(PinnedJoinPoll::Pending, PinnedJoinPoll::Connected)
                }
                ClientNetEvent::Failed(why)
                    if Self::retryable(link.failed_join(), self.until.is_some()) =>
                {
                    return self.retry(why)
                }
                ClientNetEvent::Failed(why) | ClientNetEvent::Disconnected { reason: why, .. } => {
                    if let Some(mut link) = self.link.take() {
                        link.close();
                    }
                    self.failed = Some(why.clone());
                    return PinnedJoinPoll::Failed(why);
                }
                _ => {}
            }
        }
        if now.duration_since(self.attempt_started) >= self.attempt_deadline {
            return self.retry("no connection before the attempt deadline".into());
        }
        PinnedJoinPoll::Pending
    }

    /// While switching, a handshake-stage `Network` is what an unpinned
    /// listener's `BAD_HELLO` looks like, and `RoomClosed` what the pin gives
    /// a handshake it preempts: both mean "not pinned yet", so both retry.
    fn retryable(failed: Option<&(JoinStage, FailReason)>, switching: bool) -> bool {
        match failed {
            Some((JoinStage::Connecting, _)) => true,
            Some((JoinStage::Handshake, FailReason::RoomClosed | FailReason::Network(_))) => {
                switching
            }
            _ => false,
        }
    }

    fn retry(&mut self, why: String) -> PinnedJoinPoll {
        if let Some(mut link) = self.link.take() {
            link.close();
        }
        let now = std::time::Instant::now();
        let out = match self.until {
            Some(until) => now >= until,
            None => self.attempts >= Self::MAX_ATTEMPTS,
        };
        if out {
            let why = format!("{why} (after {} attempts)", self.attempts);
            self.failed = Some(why.clone());
            return PinnedJoinPoll::Failed(why);
        }
        let jitter = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos() as u64 % 16);
        let mut backoff = Self::FIRST_BACKOFF * (1u32 << (self.attempts - 1).min(8));
        if self.until.is_some() {
            backoff = backoff.min(Self::MAX_BACKOFF);
        }
        self.retry_at = Some(now + backoff + std::time::Duration::from_millis(jitter));
        PinnedJoinPoll::Pending
    }
}

fn link_path(path: PathKind) -> LinkPath {
    match path {
        PathKind::Lan => LinkPath::Lan,
        PathKind::Direct => LinkPath::Direct,
        PathKind::Virtual => LinkPath::Bluetooth,
        PathKind::Relayed => LinkPath::Relayed,
    }
}

/// Whether an admission proves the peer is on this network
/// ([`HostNetEvent::Joined`]'s `nearby`). Only the LAN door does: decented-net
/// reports it when the joiner proved the LAN token from a local source
/// address. A code or an invite works from anywhere, so those say nothing,
/// whatever path the joiner claims. A Bluetooth host's peers are admitted as
/// `Other` too: the owner of that host, which knows what it is, marks them.
fn admitted_nearby(by: Admission) -> bool {
    by == Admission::Lan
}

impl HostTransport for QuicHost {
    /// A virtual (Bluetooth) host with Fray's door key on signs every
    /// non-session welcome with its handle's one-time door key.
    fn welcome_key(&self, _peer: PeerKey) -> Option<[u8; 32]> {
        self.handle.as_ref()?.door_key()
    }

    fn poll(&mut self) -> Option<HostNetEvent> {
        let h = self.handle.as_ref()?;
        loop {
            match h.poll()? {
                HostEvent::Ready { .. } => self.ready = true,
                HostEvent::Failed { reason } => self.failure = Some(reason),
                HostEvent::PeerJoined { peer, path, pubkey, attestation, inbox_relays, admitted_by, .. } => {
                    let path = link_path(path);
                    let persona = PeerPersona { pubkey: pubkey.to_bytes(), attestation, inbox_relays };
                    if let Some(gate) = self.gate.as_mut() {
                        let join = JoinInfo {
                            peer: peer.0,
                            admitted_by,
                            persona: verified_persona_key(&persona, unix_now()),
                            link: persona.clone(),
                            path,
                        };
                        if let Err(why) = gate(&join) {
                            log::info!("[net] {peer} refused: {why}");
                            // Not a ban: the person may come back with the right invite.
                            h.disconnect(peer);
                            continue;
                        }
                    }
                    self.admitted.insert(peer.0, admitted_by);
                    self.migration_peers.insert(peer.0, persona.clone());
                    return Some(HostNetEvent::Joined { peer: peer.0, path, persona: Some(persona), nearby: admitted_nearby(admitted_by) });
                }
                HostEvent::PeerLeft { peer, reason } => {
                    let was_admitted = self.admitted.remove(&peer.0).is_some();
                    self.migration_peers.remove(&peer.0);
                    if !was_admitted {
                        continue; // the game never saw it join
                    }
                    log::info!("[session] {peer} left: {reason:?}");
                    return Some(HostNetEvent::Left { peer: peer.0 });
                }
                HostEvent::Reliable { peer, bytes } => {
                    if !self.admitted.contains_key(&peer.0) {
                        continue;
                    }
                    return Some(HostNetEvent::Reliable { peer: peer.0, bytes: bytes.to_vec() })
                }
                HostEvent::Lossy { peer, bytes } => {
                    if !self.admitted.contains_key(&peer.0) {
                        continue;
                    }
                    return Some(HostNetEvent::Lossy { peer: peer.0, bytes: bytes.to_vec() })
                }
            }
        }
    }

    fn send_reliable(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        if let Some(h) = &self.handle {
            h.send_reliable(PeerId(peer), Bytes::from(bytes));
        }
    }

    fn send_lossy(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        if let Some(h) = &self.handle {
            h.send_lossy(PeerId(peer), Bytes::from(bytes));
        }
    }

    fn kick(&mut self, peer: PeerKey) {
        if let Some(h) = &self.handle {
            h.kick(PeerId(peer));
        }
    }

    fn disconnect(&mut self, peer: PeerKey) {
        if let Some(h) = &self.handle {
            h.disconnect(PeerId(peer));
        }
    }

    fn confirm_timeout(&mut self, peer: PeerKey) {
        if let Some(h) = &self.handle {
            h.confirm_timeout(PeerId(peer));
        }
    }

    fn set_open(&mut self, open: bool) {
        if let Some(h) = &self.handle {
            if h.is_open() != open {
                h.set_open(open);
            }
        }
    }

    fn set_open_keeping_token(&mut self, open: bool) {
        if let Some(h) = &self.handle {
            if h.is_open() != open {
                h.set_open_keeping_token(open);
            }
        }
    }

    fn rtt_ms(&self, peer: PeerKey) -> Option<u32> {
        self.handle.as_ref()?.rtt_ms(PeerId(peer))
    }

    fn shutdown(&mut self) {
        if let Some(h) = self.handle.take() {
            h.shutdown();
        }
    }
}

/// A join (by code or LAN) as a [`ClientTransport`].
pub struct QuicClient {
    handle: Option<ClientHandle>,
    /// Joined by invite, so a failure is worded for a Keep, not a code.
    invite: bool,
migration_host: Option<PeerPersona>,
    /// Where and why the join failed, once its `Failed` event was polled.
    failed: Option<(JoinStage, FailReason)>,
    /// How this join reached the host, once connected.
    path: Option<LinkPath>,
}

impl QuicClient {
    pub fn new(handle: ClientHandle) -> Self {
        QuicClient { handle: Some(handle) ,
            invite: false,
            migration_host: None,
            failed: None,
            path: None,
        }
    }

    /// How this join reached the host (Fray's join path), once connected.
    pub fn link_path(&self) -> Option<LinkPath> {
        self.path
    }

    /// The join stage named by this connection's `Failed` event, once seen.
    pub fn failed_stage(&self) -> Option<JoinStage> {
        self.failed.as_ref().map(|(stage, _)| *stage)
    }

    /// Where and why the join failed, once its `Failed` event was polled.
    pub fn failed_join(&self) -> Option<&(JoinStage, FailReason)> {
        self.failed.as_ref()
    }

    pub fn migration_keys(
        &self,
        admission: &crate::PersonaCheck,
    ) -> decented_net::migration::Result<([u8; 32], [u8; 32])> {
        use decented_net::migration::Error;
        let handle = self.handle.as_ref().ok_or(Error::Closed)?;
        let persona = self.migration_host.as_ref().ok_or(Error::Unauthorized)?;
        let remote = handle.host_key().ok_or(Error::Unauthorized)?;
        if persona.pubkey != remote {
            return Err(Error::Unauthorized);
        }
        admission
            .check(Some(persona))
            .map_err(|_| Error::Unauthorized)?;
        Ok((handle.runtime_key(), remote))
    }

    pub fn migration_channel(
        &self,
        policy: &decented_net::migration::EndpointPolicy,
        admission: &crate::PersonaCheck,
    ) -> decented_net::migration::Result<decented_net::migration::Channel> {
        self.migration_keys(admission)?;
        self.handle
            .as_ref()
            .ok_or(decented_net::migration::Error::Closed)?
            .migration_channel(policy)
            .map_err(|_| decented_net::migration::Error::Unauthorized)}
}

fn stage_text(stage: JoinStage) -> &'static str {
    match stage {
        JoinStage::Preparing => "Getting ready…",
        JoinStage::FindingHost => "Finding host…",
        JoinStage::Connecting => "Connecting…",
        JoinStage::Handshake => "Joining…",
    }
}

impl ClientTransport for QuicClient {
    fn poll(&mut self) -> Option<ClientNetEvent> {
        let h = self.handle.as_ref()?;
        Some(match h.poll()? {
            ClientEvent::Progress { stage } => ClientNetEvent::Progress(stage_text(stage).into()),
            ClientEvent::Connected {
                path,
                host_name,
                host_pubkey,
                attestation,
                inbox_relays,
            } => {
                self.path = Some(link_path(path));
                self.migration_host = Some(PeerPersona {
                    pubkey: host_pubkey.to_bytes(),
                    attestation: attestation.clone(),
                    inbox_relays: inbox_relays.clone(),
                });ClientNetEvent::Connected {
                host: Some(HostIdentity {
                    name: host_name,
                    pubkey: host_pubkey.to_hex(),
                    npub: decented_net::npub_of(&host_pubkey),
                    attestation,
                    inbox_relays,
                }),
            }}
            ClientEvent::Failed { stage, reason } => {
                log::info!("[session] join failed at {stage:?}: {reason:?}");
                let text = join_failure_text(&reason, stage, self.invite);
                self.failed = Some((stage, reason));
                ClientNetEvent::Failed(text)
            }
            ClientEvent::Reliable(b) => ClientNetEvent::Reliable(b.to_vec()),
            ClientEvent::Lossy(b) => ClientNetEvent::Lossy(b.to_vec()),
            ClientEvent::Disconnected { reason } => ClientNetEvent::Disconnected {
                host_left: reason == DisconnectReason::HostLeft,
                reason: format!("{reason:?}"),
            },
        })
    }

    fn send_reliable(&mut self, bytes: Vec<u8>) {
        if let Some(h) = &self.handle {
            h.send_reliable(Bytes::from(bytes));
        }
    }

    fn send_lossy(&mut self, bytes: Vec<u8>) {
        if let Some(h) = &self.handle {
            h.send_lossy(Bytes::from(bytes));
        }
    }

    fn rtt_ms(&self) -> Option<u32> {
        self.handle.as_ref()?.rtt_ms()
    }

    fn close(&mut self) {
        if let Some(h) = self.handle.take() {
            h.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_join_nobody_answered_is_worded_for_a_code_or_an_invite() {
        // Fray builds this text only inside a join, so it is repeated here.
        let detail = "A relay rejected a join offer and no host answered. Check that both peers use a relay that accepts Fray room-code events.";
        for reason in [FailReason::NoAnswer, FailReason::Network(detail.into())] {
            assert_eq!(join_failure_text(&reason, JoinStage::FindingHost, true), format!("{INVITE_NO_ANSWER} [FindingHost]"));
            assert_eq!(join_failure_text(&reason, JoinStage::FindingHost, false), format!("{CODE_NO_ANSWER} [FindingHost]"));
        }
        // Any other network trouble, and the same words from a later stage, keep Fray's text.
        for (reason, stage) in [(FailReason::Network("offline".into()), JoinStage::FindingHost), (FailReason::Network(detail.into()), JoinStage::Handshake)] {
            for invite in [true, false] {
                assert_eq!(join_failure_text(&reason, stage, invite), format!("{reason} [{stage:?}]"));
            }
        }
    }

    #[test]
    fn every_join_path_keeps_its_own_label() {
        assert_eq!(link_path(PathKind::Lan), LinkPath::Lan);
        assert_eq!(link_path(PathKind::Direct), LinkPath::Direct);
        assert_eq!(link_path(PathKind::Virtual), LinkPath::Bluetooth);
        assert_eq!(link_path(PathKind::Relayed), LinkPath::Relayed);
    }

    /// The game's config bounds the lossy send queue, keeps the namespace and
    /// leaves the reliable budget at Fray's default; nearby-only keeps the bound.
    #[test]
    fn the_game_config_bounds_only_the_lossy_send_queue() {
        let dir = std::env::temp_dir();
        let plain = NetConfig::new(&dir, APP_TAG);
        let cfg = net_config(&dir);
        assert_eq!(cfg.lossy_send_queue_bytes, LOSSY_SEND_QUEUE_BYTES);
        assert!(cfg.lossy_send_queue_bytes < plain.lossy_send_queue_bytes);
        assert_eq!(cfg.app_tag, APP_TAG);
        assert_eq!(cfg.outbound_queue_bytes, plain.outbound_queue_bytes);
        assert_eq!(cfg.lan_only().lossy_send_queue_bytes, LOSSY_SEND_QUEUE_BYTES);
    }

    /// Only the LAN door proves a peer is close by: a code or an invite works
    /// from anywhere, and `Other` is every way in that proved neither.
    #[test]
    fn only_a_lan_admission_is_nearby() {
        assert!(admitted_nearby(Admission::Lan));
        assert!(!admitted_nearby(Admission::Code));
        assert!(!admitted_nearby(Admission::Invite(InviteId::of(&[7; 32]))));
        assert!(!admitted_nearby(Admission::Other));
    }

    /// Only the switch's join retries a handshake-stage `RoomClosed` or
    /// `Network` (the pin racing it); an admission, identity or version
    /// refusal is final for both, and a connecting failure retries for both.
    #[test]
    fn only_the_switch_join_retries_a_closed_or_unpinned_handshake() {
        let net = FailReason::Network("BAD_HELLO".into());
        let cases = [
            (JoinStage::Connecting, FailReason::PunchFailed, true, true),
            (JoinStage::Handshake, FailReason::RoomClosed, false, true),
            (JoinStage::Handshake, net, false, true),
            (JoinStage::Handshake, FailReason::HostUnverified, false, false),
            (JoinStage::Handshake, FailReason::VersionMismatch, false, false),
            (JoinStage::Handshake, FailReason::RoomFull, false, false),
        ];
        for (stage, reason, plain, switching) in cases {
            let failed = (stage, reason);
            assert_eq!(PinnedJoin::retryable(Some(&failed), false), plain, "{failed:?}");
            assert_eq!(PinnedJoin::retryable(Some(&failed), true), switching, "{failed:?}");
        }
        assert!(!PinnedJoin::retryable(None, true));
    }
}
