//! Term-0 human player routes on actual QUIC connections once a room is armed.
//!
//! Host side, [`HostPlayerRoute`]: an admitted remote human's pinned player
//! connection feeds Fray's `PlayerInbox`/`PlayerQueue` for [`LivePrimary`].
//! Admission (persona and attestation), duplicate-host protection, the
//! 1024-byte frame cap and game input sanity all run before a frame reaches
//! the queue. Game outputs leave only as committed `CertifiedOutput`s of the
//! just-adopted receipt; `HostAuthority` never sends on these connections.
//!
//! Client side, [`ClientPlayerRoute`]: the player's retained `ClientSession`
//! with a Fray `PlayerEndpoint` on its actual `QuicClient`. Reliable intents
//! are journaled through the client's atomic transaction, certified outputs
//! are applied once (duplicates are no-ops) and each applied output is
//! acknowledged with `Applied`.
//!
//! Neither side drops a frame it could not take yet. A frame the channel's
//! ingress rate refuses, or a control the player queue refuses for capacity,
//! stays in the route, in order, and is offered again on a later `poll`. An
//! output the send path cannot frame yet stays in the host route's ordered
//! tail and leaves on a later `flush`.
use super::*;
use crate::client::{ClientSession, MigrationClientBatch};
use crate::net::{QuicClient, QuicHost};
use crate::SessionEvent;
use decented_net::migration::{
    Armed, CapabilityAck, CertifiedOutput, Channel, ChannelSide, ConnectionBinding, Delivery,
    Descriptor, EndpointPolicy, LinkRole, MembershipCertificate, PacketKind, PlayerAction,
    PlayerControl, PlayerEndpoint, PlayerEvent, PlayerQueue, PlayerRecovery, Primary, Promotion,
    ReceiveQueue, ReconnectChallenge, RecoveryPlayerEvent, Root, SenderSequence, MAX_BATCH,
    MAX_OUTBOX_BYTES,
};
use std::collections::VecDeque;

/// Client loss detection: a protected client in a match
/// (countdown or play) that sees no fresh committed progress for this long
/// freezes simulation, prediction, input generation and game timers. The
/// value is 100 ms, deliberately shorter than the
/// standby's 200 ms term-close timeout so that a survivor's lead past C
/// stays inside the 250 ms clock-correction cap.
pub const FREEZE_AFTER_MS: u64 = 100;
/// The clients' bound on their own lead over the commits. Under term 0 an
/// armed client keeps its host-time estimate, before every frame it runs
/// (lobby, match and results alike: a step, or a received output), within
/// this much past the game time of the newest progress it saw, and never
/// below it, by moving its clock offset ([`ClientPlayerRoute`]'s bound). The
/// armed original holds its game clock at the skew budget while commits are
/// late (`LivePrimary::pace`), and nothing else moves a client's offset
/// before its next sync round (every 5 s), so without the bound a client
/// would read ahead of the held host. The first pull-down of an episode asks
/// a fresh sync round, which runs in the background; the client never
/// freezes for it. A takeover cuts a remote survivor at its last frame, and
/// the standby's own seat at the host time its last stepped frame recorded;
/// C is at least the newest progress either saw, so each correction is at
/// most this, whatever the host's clock did, and while commits flow the cut
/// moves on with them. Below the 250 ms correction cap with a margin; above
/// the lead of normal play (the commit round trip plus one way).
pub const MAX_LEAD_MS: u64 = 200;
/// After the one takeover the room is unprotected. A client frozen this long
/// under the successor ends the session ("a second host failure ends the
/// session"), bounded by the overall recovery timeout.
pub const SESSION_LOST_AFTER_MS: u64 = 5000;
/// Driver contract for idle states (lobby, results): commit at least every
/// this much game time, so a watching client keeps seeing fresh committed
/// progress. It equals [`super::MAX_BATCH_LOGICAL_MS`]: staging refuses
/// (`Bounds`, without latching) any batch, idle or not, that advances game
/// time further, so an idle commit can never carry more; a driver behind
/// after a hitch catches up in back-to-back batches
/// ([`super::BatchTime::toward`]). Half of [`FREEZE_AFTER_MS`] (50 against
/// 100 ms), so a healthy idle driver never lets a client freeze.
pub const IDLE_COMMIT_EVERY_MS: u64 = super::MAX_BATCH_LOGICAL_MS;
/// Why a resumed player refuses a new standby link.
pub const SECOND_TAKEOVER_REFUSED: &str = "unprotected: one takeover per session";

/// Largest physical player frame accepted from or sent to a player route.
/// Matches the transport's reliable cap and the game's `proto::MAX_MSG`.
pub const MAX_PLAYER_FRAME: usize = decented_net::MAX_RELIABLE_LEN;
/// Default bytes a host route lets wait in Fray's paced send queue before it
/// holds later outputs in its own ordered tail.
pub const DEFAULT_SEND_WINDOW: usize = MAX_OUTBOX_BYTES;
/// Most encoded output bytes a host route holds in its tail. Past this the
/// route latches with `Bounds` rather than drop an output.
pub const MAX_HELD_OUTPUT_BYTES: usize = 2 * MAX_IMAGE;

/// One admitted remote human's term-0 route into the owned original.
///
/// A refused frame latches this route only; it never latches `LivePrimary`.
/// Two things still reach the room, by design:
/// - a validly signed control that conflicts with one already accepted under
///   the same sequence or intent number (equivocation) faults the session in
///   Fray's `PlayerQueue`, and `LivePrimary`
///   pauses at its next stage or poll;
/// - a latched route no longer carries `Applied` ACKs, so this player's
///   committed reliable outputs stay in the room-wide outbox until a
///   committed departure retires the player. A dropped link is not a
///   departure: on the listener's `Left` the app calls
///   [`Self::link_dropped`], which reads what the link delivered into the
///   queue and then parks the route. The player stays a member and keeps
///   its native seat; the game is not fed the transport `Left`, and only a
///   native removal retires it: a host kick, or the host's departure of a
///   player parked for longer than [`super::PARKED_DEPARTURE_MS`], meant to
///   retire it and its outbox records before the outbox bound
///   (`MAX_OUTBOX_RECORDS` / `MAX_OUTBOX_BYTES`) can pause the room.
pub struct HostPlayerRoute {
    root: Root,
    peer: PeerKey,
    key: [u8; 32],
    admission: PersonaCheck,
    /// The persona the peer identified with at attach, for the admission
    /// check of frames read once its connection is gone.
    persona: crate::transport::PeerPersona,
    channel: Channel,
    queue: PlayerQueue,
    /// Physical frames waiting for the channel's ingress rate, in order.
    ingress: ReceiveQueue,
    /// A framed control the queue refused for capacity, offered again first.
    held: Option<Vec<u8>>,
    /// Encoded committed outputs not yet framed on the channel, in order.
    tail: VecDeque<Vec<u8>>,
    tail_bytes: usize,
    window: usize,
    /// Receipt index of the latest commit `publish` accepted.
    published_through: Option<u64>,
    /// The listener reported `Left` ([`Self::link_dropped`]): no frame
    /// arrives any more, and what the link delivered is still drained.
    dropped: bool,
    failure: Option<Error>,
}
impl HostPlayerRoute {
    /// Claim the human's one initial route on its pinned player connection.
    /// The peer must pass the game's admission on its actual Identify
    /// metadata, must not be the original host's key, and must present the
    /// exact term-0 `Player -> Original` binding for this session. The route's
    /// certificate is the one `live` learned for its current committed
    /// receipt over the pair link (`Gap` while it trails).
    pub fn attach(
        live: &mut LivePrimary,
        network: &QuicHost,
        peer: PeerKey,
        admission: &PersonaCheck,
    ) -> Result<Self> {
        let root = live.root().clone();
        let key = network.migration_peer_key(peer, admission)?;
        let persona = network.migration_persona(peer).ok_or(Error::Unauthorized)?;
        // Duplicate-host protection: the original's own seat is local. The
        // standby device's seat (root.standby) is a legitimate remote human.
        if key == root.host || !root.members.iter().any(|m| m.key == Some(key)) {
            return Err(Error::Unauthorized);
        }
        // Framing is one-shot per connection: every check above runs first.
        let channel = network.migration_channel(peer, admission)?;
        let binding = channel.binding();
        if binding.session != root.session
            || binding.descriptor != root.digest()?
            || binding.term != 0
            || binding.client != LinkRole::Player
            || binding.server != LinkRole::Original
            || channel.remote_key() != key
            || channel.local_key() != Some(root.host)
        {
            return Err(Error::Unauthorized);
        }
        let queue = live.attach_player(&channel)?;
        Ok(Self {
            root,
            peer,
            key,
            admission: admission.clone(),
            persona,
            channel,
            queue,
            ingress: ReceiveQueue::default(),
            held: None,
            tail: VecDeque::new(),
            tail_bytes: 0,
            window: DEFAULT_SEND_WINDOW,
            published_through: None,
            dropped: false,
            failure: None,
        })
    }
    pub fn queue(&self) -> &PlayerQueue {
        &self.queue
    }
    pub fn player(&self) -> u64 {
        self.queue.player()
    }
    pub fn peer(&self) -> PeerKey {
        self.peer
    }
    pub fn failure(&self) -> Option<&Error> {
        self.failure.as_ref()
    }
    /// Ingress bytes this route still holds for a later `poll`.
    pub fn held_ingress_bytes(&self) -> usize {
        self.ingress.queued_bytes() + self.held.as_ref().map_or(0, Vec::len)
    }
    /// Committed outputs held in this route's tail, not yet framed.
    pub fn held_outputs(&self) -> usize {
        self.tail.len()
    }
    /// Framed output bytes waiting for the channel's send pacing.
    pub fn queued_output_bytes(&self) -> usize {
        self.channel.queued_bytes()
    }
    /// Bytes this route lets wait in the channel's paced send queue before it
    /// holds further outputs in its own tail (at least one output is always
    /// let through when the queue is empty).
    pub fn set_send_window(&mut self, bytes: usize) {
        self.window = bytes;
    }
    fn live(&self) -> Result<()> {
        if self.failure.is_some() {
            return Err(Error::Closed);
        }
        Ok(())
    }
    fn latch<T>(&mut self, result: Result<T>) -> Result<T> {
        if let Err(error) = &result {
            if *error != Error::RateLimited && self.failure.is_none() {
                self.failure = Some(error.clone());
            }
        }
        result
    }
    /// The game's admission still accepts this peer. On a live connection
    /// the listener's current identity must still be this route's key. Once
    /// the connection is gone (`network` is `None` after
    /// [`Self::link_dropped`], or its `Left` is not polled yet) the frames
    /// still held came over it while it was admitted: only the persona it
    /// attached with is checked again, so a revocation still refuses them.
    fn admitted(&self, network: Option<&QuicHost>) -> Result<()> {
        match network {
            Some(network) if !network.migration_peer_closing(self.peer) => {
                if network.migration_peer_key(self.peer, &self.admission)? != self.key {
                    return Err(Error::Unauthorized);
                }
                Ok(())
            }
            _ => self
                .admission
                .check(Some(&self.persona))
                .map_err(|_| Error::Unauthorized),
        }
    }
    /// One physical frame from this route's peer, then everything the route
    /// can take now (see [`Self::poll`]). Returns whether the queue changed.
    /// An oversized frame or a full ingress latches the route. A latched
    /// route refuses every later frame, and so does a dropped link.
    pub fn receive(
        &mut self,
        network: &QuicHost,
        bytes: &[u8],
        now_ms: u64,
        primary: &Primary,
    ) -> Result<bool> {
        self.live()?;
        if self.dropped {
            return Err(Error::Closed);
        }
        let offered = if bytes.len() > MAX_PLAYER_FRAME {
            Err(Error::Bounds)
        } else {
            self.ingress.enqueue(bytes.to_vec())
        };
        self.latch(offered)?;
        self.poll(network, now_ms, primary)
    }
    /// Offer held ingress to the queue again, oldest first: a control the
    /// queue refused for capacity, then frames the ingress rate deferred. It
    /// stops at the first frame that still cannot be taken, so order and
    /// intent numbering are kept. Call it every frame, after `refresh`.
    /// After [`Self::link_dropped`] it keeps draining what the link
    /// delivered, and latches `Closed` once nothing is held.
    pub fn poll(&mut self, network: &QuicHost, now_ms: u64, primary: &Primary) -> Result<bool> {
        self.live()?;
        let network = (!self.dropped).then_some(network);
        let result = self.drain(network, now_ms, primary);
        let changed = self.latch(result)?;
        self.close_drained();
        Ok(changed)
    }
    /// `network` is `None` once the link dropped (the listener has forgotten
    /// the peer; see [`Self::admitted`]).
    fn drain(
        &mut self,
        network: Option<&QuicHost>,
        now_ms: u64,
        primary: &Primary,
    ) -> Result<bool> {
        let mut changed = false;
        if let Some(payload) = self.held.take() {
            match self.queue.receive(&payload, primary) {
                Err(Error::Bounds) => {
                    self.held = Some(payload);
                    return Ok(false);
                }
                result => changed |= result?,
            }
        }
        let mut ingress = std::mem::take(&mut self.ingress);
        let mut result = Ok(());
        while self.held.is_none() {
            match ingress.poll(|wire| self.receive_frame(network, wire, now_ms, primary)) {
                Ok(Some(queued)) => changed |= queued,
                Ok(None) => break,
                Err(error) => {
                    result = Err(error);
                    break;
                }
            }
        }
        self.ingress = ingress;
        result.map(|()| changed)
    }
    /// `RateLimited` from the channel leaves the frame in the ingress queue.
    fn receive_frame(
        &mut self,
        network: Option<&QuicHost>,
        wire: &[u8],
        now_ms: u64,
        primary: &Primary,
    ) -> Result<bool> {
        self.admitted(network)?;
        let Some((kind, _, payload)) = self.channel.receive(wire, now_ms)? else {
            return Ok(false);
        };
        if kind != PacketKind::Control {
            return Err(Error::Unauthorized);
        }
        check_player_input(&self.root, &payload)?;
        match self.queue.receive(&payload, primary) {
            // Capacity: the queue left the action and replay cursor
            // unconsumed. Keep the framed control and offer it again.
            Err(Error::Bounds) => {
                self.held = Some(payload);
                Ok(false)
            }
            result => result,
        }
    }
    /// Re-anchor the queue after every adopted receipt (before staging).
    /// A commit that retired this player closes the queue: `Closed`, latched.
    pub fn refresh(&mut self, primary: &Primary) -> Result<()> {
        match self.queue.refresh(primary) {
            Err(Error::Closed) => self.latch(Err(Error::Closed)),
            result => result,
        }
    }
    /// The listener reported `Left` for this route's peer: the link is gone
    /// and no later frame is taken. The drop itself retires no one: the route
    /// parks, the player stays a member with its native seat, and the game
    /// is not fed the transport `Left`. Intents the link already delivered
    /// are not lost: first the route reads every frame it still holds (one the
    /// ingress rate deferred, a control the queue refused for capacity) into
    /// the queue, checking admission on the persona it attached with (the
    /// listener has forgotten the peer). Then it latches `Closed`.
    ///
    /// What the rate or the queue's capacity still holds back stays on the
    /// route, and each later [`Self::poll`] reads on until nothing is left.
    /// Returns [`Self::drained`]: once true, the route is parked. The output
    /// paths send nothing meanwhile.
    ///
    /// The park is reported to `live` ([`LivePrimary::park`]), which stamps
    /// it on its own runner clock: a player parked for longer than
    /// [`super::PARKED_DEPARTURE_MS`] is departed by the host.
    pub fn link_dropped(&mut self, now_ms: u64, live: &mut LivePrimary) -> bool {
        live.park(self.player());
        if self.failure.is_none() && !self.dropped {
            self.dropped = true;
            let result = self.drain(None, now_ms, live.primary());
            if self.latch(result).is_ok() {
                self.close_drained();
            }
        }
        self.dropped = true;
        self.drained()
    }
    /// Whether the link dropped ([`Self::link_dropped`]).
    pub fn link_gone(&self) -> bool {
        self.dropped
    }
    /// The link dropped and the route is done with it (parked): every frame
    /// it delivered is in the queue, or a refused one latched the route.
    pub fn drained(&self) -> bool {
        self.dropped && self.failure.is_some()
    }
    /// A dropped link's route latches `Closed` once it holds nothing more.
    fn close_drained(&mut self) {
        if self.dropped && self.held.is_none() && self.ingress.queued_bytes() == 0 {
            let _ = self.latch::<()>(Err(Error::Closed));
        }
    }
    /// The route-side counterpart of Fray's `PlayerInbox::update_membership`,
    /// which `PlayerQueue` does not expose: a verified certificate that no
    /// longer lists this player under its key closes the route (`Closed`,
    /// latched), so no later frame of the retired member is taken. The queue
    /// itself closed at the retiring commit's `refresh`.
    pub fn update_membership(&mut self, certificate: &MembershipCertificate) -> Result<()> {
        self.live()?;
        certificate.verify(&self.root)?;
        let player = self.player();
        if !certificate
            .members
            .iter()
            .any(|m| m.player == player && m.key == Some(self.key))
        {
            return self.latch(Err(Error::Closed));
        }
        Ok(())
    }
    /// Discard this player's replaceable views used by the adopted batch.
    pub fn discard_views(&mut self, selected: &[(u64, u64)]) {
        let player = self.player();
        for (p, number) in selected {
            if *p == player {
                self.queue.discard_lossy(*number);
            }
        }
    }
    /// The only output path to a remote human: this player's records of the
    /// just-adopted commit, each verified and carrying exactly that receipt.
    /// A stale or forged record is refused before anything is held or sent,
    /// and the route stays as it was; the caller must then publish this
    /// commit's correct records or treat the route as failed, because a
    /// later publish would leave a gap. Accepted records join the route's
    /// ordered tail, which `flush` frames as the send window allows. Returns
    /// the wires sent now.
    pub fn publish(
        &mut self,
        network: &mut QuicHost,
        primary: &Primary,
        outputs: &[CertifiedOutput],
        now_ms: u64,
    ) -> Result<Vec<Vec<u8>>> {
        self.live()?;
        if self.dropped {
            return Ok(Vec::new());
        }
        let context = self.root.context()?;
        let player = self.player();
        let mut encoded = Vec::new();
        for record in outputs.iter().filter(|r| r.output.recipient == player) {
            record.verify(&context)?;
            if record.receipt != *primary.receipt() {
                return Err(Error::Stale);
            }
            encoded.push(record.encode(&context)?);
        }
        let admitted = self.admitted(Some(network));
        self.latch(admitted)?;
        let held = self.hold(encoded);
        self.latch(held)?;
        self.published_through = Some(primary.receipt().index);
        self.flush(network, now_ms)
    }
    /// Re-send this player's committed reliable outputs which `primary` still
    /// retains (their delivery ACK is not committed yet) and which `publish`
    /// already released, behind anything the tail already holds. A record of
    /// a commit not yet published never leaves here first. Only verified
    /// records; the client's delivery journal skips duplicates. A retransmit
    /// for a later reconnect; the in-connection retry is the tail itself.
    pub fn resend_retained(
        &mut self,
        network: &mut QuicHost,
        primary: &Primary,
        now_ms: u64,
    ) -> Result<Vec<Vec<u8>>> {
        self.live()?;
        if self.dropped {
            return Ok(Vec::new());
        }
        let context = self.root.context()?;
        let player = self.player();
        let Some(through) = self.published_through else {
            return Ok(Vec::new());
        };
        let mut encoded = Vec::new();
        for record in primary.outbox().filter(|r| {
            r.output.recipient == player
                && r.output.delivery == Delivery::Reliable
                && r.receipt.index <= through
        }) {
            record.verify(&context)?;
            encoded.push(record.encode(&context)?);
        }
        let admitted = self.admitted(Some(network));
        self.latch(admitted)?;
        let held = self.hold(encoded);
        self.latch(held)?;
        self.flush(network, now_ms)
    }
    fn hold(&mut self, encoded: Vec<Vec<u8>>) -> Result<()> {
        let bytes = encoded
            .iter()
            .try_fold(self.tail_bytes, |n, b| n.checked_add(b.len()))
            .ok_or(Error::Bounds)?;
        if bytes > MAX_HELD_OUTPUT_BYTES {
            return Err(Error::Bounds);
        }
        self.tail.extend(encoded);
        self.tail_bytes = bytes;
        Ok(())
    }
    /// Release paced output, then frame held outputs in order while the send
    /// window allows. A full Fray send queue keeps the rest for a later
    /// flush; any other framing or pacing error latches this route. Call it
    /// every frame. Returns the wires handed to the connection.
    pub fn flush(&mut self, network: &mut QuicHost, now_ms: u64) -> Result<Vec<Vec<u8>>> {
        self.live()?;
        if self.dropped {
            return Ok(Vec::new());
        }
        let mut sent = Vec::new();
        let result = self.release(network, now_ms, &mut sent);
        self.latch(result)?;
        Ok(sent)
    }
    fn release(
        &mut self,
        network: &mut QuicHost,
        now_ms: u64,
        sent: &mut Vec<Vec<u8>>,
    ) -> Result<()> {
        loop {
            while let Some(wire) = self.channel.poll_send(now_ms)? {
                network.send_reliable(self.peer, wire.clone());
                sent.push(wire);
            }
            let Some(next) = self.tail.front() else {
                return Ok(());
            };
            let queued = self.channel.queued_bytes();
            if queued > 0 && queued.saturating_add(next.len()) > self.window {
                return Ok(());
            }
            match self.channel.enqueue(PacketKind::Output, next) {
                Ok(_) => {
                    let framed = self.tail.pop_front().ok_or(Error::Closed)?;
                    self.tail_bytes -= framed.len();
                }
                // Fray's send queue is full: it stays intact, and so does the
                // tail. An output that cannot fit an empty queue never will.
                Err(Error::Bounds) if queued > 0 => return Ok(()),
                Err(error) => return Err(error),
            }
        }
    }
}

/// Existing input sanity at the boundary: game bytes must carry this
/// protocol version, decode as a ToHost and fit MAX_MSG.
fn check_player_input(root: &Root, payload: &[u8]) -> Result<()> {
    let record = PlayerControl::decode(root, payload)?;
    match &record.action {
        PlayerAction::Intent { bytes, .. } | PlayerAction::Lossy { bytes, .. } => {
            crate::proto::decode::<crate::proto::ToHost>(bytes)
                .map_err(|_| Error::Invalid("player game input"))?;
        }
        PlayerAction::Applied { .. } => {}
    }
    Ok(())
}

/// What one client route call did.
#[derive(Default)]
pub struct ClientRouteReceive {
    pub event: Option<PlayerEvent>,
    /// The client's own session events from applied outputs.
    pub events: Vec<SessionEvent>,
    /// Reliable followups journaled by those applications.
    pub reliable: Vec<(u64, Vec<u8>)>,
    /// Whether a new reliable output was applied (and acknowledged).
    pub applied: bool,
    /// Wires sent on the route in this call.
    pub sent: Vec<Vec<u8>>,
}
pub struct ClientRouteStep {
    pub batch: MigrationClientBatch,
    pub sent: Vec<Vec<u8>>,
    /// Loss detection froze this frame: no client step ran (no simulation,
    /// prediction, input or timers); network work continued.
    pub frozen: bool,
}
/// What one [`ClientPlayerRoute::poll`] did. Results already collected are
/// kept when a later frame or the connection fails.
#[derive(Default)]
pub struct ClientRoutePoll {
    pub received: Vec<ClientRouteReceive>,
    /// The first refusal or connection loss; frames after it wait.
    pub error: Option<Error>,
}

/// A remote human's retained `ClientSession` on its actual player route.
/// The session is supplied to each call, so the app keeps owning it.
pub struct ClientPlayerRoute {
    network: QuicClient,
    endpoint: PlayerEndpoint,
    admission: PersonaCheck,
    local: [u8; 32],
    host: [u8; 32],
    applied: u64,
    /// Physical frames waiting for the channel's ingress rate, in order.
    ingress: ReceiveQueue,
    policy: EndpointPolicy,
    /// The prepared control path to the standby, idle until a takeover.
    warm: Option<WarmLink>,
    /// Local time of the last fresh committed progress: a certified output
    /// or signed membership certificate whose receipt is newer than any seen
    /// (term, index) AND whose logical time advanced. A replay or a commit
    /// that did not advance game time refreshes nothing.
    last_progress: Option<u64>,
    newest: Option<(u64, u64)>,
    newest_logical: Option<u64>,
    /// The standby's signed `Promote`, read off the prepared link ahead of
    /// `watch_standby` (later frames stay queued for recovery).
    promoted: Option<Promotion>,
    /// The latest client time a step or receive ran at.
    last_now: u64,
    /// Local time loss detection froze this client, while frozen.
    frozen_at: Option<u64>,
    /// Resumed under the takeover's successor: unprotected.
    successor: bool,
    /// The lead bound ([`MAX_LEAD_MS`]) pulled the clock down in this
    /// episode and asked a clock resync ([`Self::bound_lead`]).
    lead_resync: bool,
    /// The standby device's own seat (built on the standby's shared sender).
    /// Its committed progress in term 0 is the standby's own installs, fed
    /// locally through [`Self::note_standby_install`]: the same receipts a
    /// remote survivor gets as certificates on its prepared link.
    own: bool,
    /// A replacement connection to the successor, waiting for its signed
    /// reconnect challenge (see [`Self::reconnect`]).
    resuming: Option<Channel>,
    /// The link closed with the host's own leave (an orderly shutdown).
    host_left: bool,
}
/// A prepared `ControlPlayer` to `Standby` link: its channel, transport and
/// ordered ingress. The standby's signed `Promote` is its first frame.
struct WarmLink {
    channel: Channel,
    network: QuicClient,
    ingress: ReceiveQueue,
}
/// Move the link's reliable frames into its ordered ingress. A lost link or
/// a full ingress fails this client's recovery path, never the room.
fn read_link(network: &mut QuicClient, ingress: &mut ReceiveQueue) -> Result<()> {
    for _ in 0..MAX_BATCH {
        match network.poll() {
            None => break,
            Some(ClientNetEvent::Reliable(bytes)) => ingress.enqueue(bytes)?,
            Some(ClientNetEvent::Failed(_)) | Some(ClientNetEvent::Disconnected { .. }) => {
                return Err(Error::Closed)
            }
            Some(_) => {}
        }
    }
    Ok(())
}
impl ClientPlayerRoute {
    /// `sender` is `Some` only for the standby device's own seat, which signs
    /// from the standby runtime's shared counter: it must be that standby's
    /// [`super::LiveStandby::sender_sequence`] and nothing else. `Some` also
    /// marks the route as that own seat, whose term-0 loss detection needs
    /// every standby install fed through [`Self::note_standby_install`].
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        client: &mut ClientSession,
        network: QuicClient,
        admission: &PersonaCheck,
        descriptor: Descriptor,
        armed: &Armed,
        capability: &CapabilityAck,
        membership: MembershipCertificate,
        keys: decented_net::Keys,
        sender: Option<SenderSequence>,
    ) -> Result<Self> {
        let host = descriptor.root.host;
        let local = keys.public_key().to_bytes();
        if network.migration_keys(admission)? != (local, host) {
            return Err(Error::Unauthorized);
        }
        let policy = EndpointPolicy {
            descriptor: descriptor.clone(),
            role: LinkRole::Original,
            promotion: None,
            membership: Some(membership.clone()),
        };
        let channel = network.migration_channel(&policy, admission)?;
        let route_policy = policy.clone();
        let own = sender.is_some();
        let endpoint = match sender {
            None => PlayerEndpoint::new(descriptor, armed, capability, membership, channel, keys)?,
            Some(sender) => PlayerEndpoint::new_with_sender(
                descriptor, armed, capability, membership, channel, keys, sender,
            )?,
        };
        client.migration_bind_endpoint(&endpoint)?;
        Ok(Self {
            network,
            endpoint,
            admission: admission.clone(),
            local,
            host,
            applied: 0,
            ingress: ReceiveQueue::default(),
            policy: route_policy,
            warm: None,
            last_progress: None,
            newest: None,
            newest_logical: None,
            promoted: None,
            last_now: 0,
            frozen_at: None,
            successor: false,
            lead_resync: false,
            own,
            resuming: None,
            host_left: false,
        })
    }
    /// Prepare this player's control path to the standby on `network`, an
    /// admitted session-bound `ControlPlayer` connection to the standby's
    /// passive listener. It carries nothing until the standby promotes.
    /// After the one takeover a resumed player refuses: the room is
    /// unprotected and there is no second takeover.
    pub fn prepare_standby(&mut self, network: QuicClient) -> Result<()> {
        if self.successor {
            return Err(Error::Invalid(SECOND_TAKEOVER_REFUSED));
        }
        let standby = self.policy.descriptor.root.standby;
        if network.migration_keys(&self.admission)? != (self.local, standby) {
            return Err(Error::Unauthorized);
        }
        let policy = EndpointPolicy {
            role: LinkRole::Standby,
            ..self.policy.clone()
        };
        let channel = network.migration_channel(&policy, &self.admission)?;
        if channel.remote_key() != standby {
            return Err(Error::Unauthorized);
        }
        self.warm = Some(WarmLink {
            channel,
            network,
            ingress: ReceiveQueue::default(),
        });
        Ok(())
    }
    /// Read the prepared standby link for the standby's signed `Promote`
    /// (verified against the pinned root). Later frames stay queued, in
    /// order, for recovery. Before it, the standby sends its signed
    /// membership certificate at each install: committed progress evidence
    /// (see [`Self::read_standby`]). Any other frame is refused.
    pub fn watch_standby(&mut self, wall: u64) -> Result<Option<Promotion>> {
        self.read_standby(self.last_now, wall)?;
        Ok(self.promoted.clone())
    }
    /// Read the prepared standby link up to the `Promote`. A term-0
    /// membership certificate signed by the pinned standby is the receipt it
    /// installed: fresh committed progress at client time `now` only when
    /// newer than any receipt seen and its logical time advanced. Without a
    /// prepared link (or once promoted) this does nothing.
    fn read_standby(&mut self, now: u64, wall: u64) -> Result<()> {
        if self.promoted.is_some() {
            return Ok(());
        }
        let Some(warm) = self.warm.as_mut() else {
            return Ok(());
        };
        read_link(&mut warm.network, &mut warm.ingress)?;
        let root = self.policy.descriptor.root.clone();
        let context = root.context()?;
        let mut certified = Vec::new();
        loop {
            let channel = &mut warm.channel;
            let Some(received) = warm.ingress.poll(|wire| channel.receive(wire, wall))? else {
                break;
            };
            match received {
                None => continue,
                Some((PacketKind::Control, _, bytes)) => {
                    if let Ok(certificate) = MembershipCertificate::decode(&root, &bytes) {
                        if certificate.receipt.term != 0 {
                            return Err(Error::Unauthorized);
                        }
                        certified.push(certificate.receipt);
                        continue;
                    }
                    self.promoted = Some(Promotion::decode(&context, &bytes)?);
                    break;
                }
                Some(_) => return Err(Error::Unauthorized),
            }
        }
        for receipt in certified {
            self.note_commit(&receipt, now);
        }
        Ok(())
    }
    /// The standby device's own seat: the standby on this device installed
    /// `receipt` (as [`super::LiveStandby::poll`] returned it), seen at
    /// client time `now`. It is the evidence a remote survivor reads as the
    /// standby's certificate on its prepared link, without the hop: fresh
    /// committed progress only when newer than any receipt seen and its
    /// logical time advanced. Term 0 only; any other route refuses.
    ///
    /// Contract: the standby device feeds its own seat every receipt each
    /// [`super::LiveStandby::poll`] returns, in order. `now` is the seat's
    /// client game time (the time its [`Self::step`] runs at), not the
    /// standby's wall clock. Unfed, the seat's progress comes only from its
    /// player-route outputs, so any output gap over [`FREEZE_AFTER_MS`] while
    /// a match counts down or plays freezes it (a stutter, fail-safe: the
    /// next fresh output unfreezes it).
    pub fn note_standby_install(
        &mut self,
        receipt: &decented_net::migration::Receipt,
        now: u64,
    ) -> Result<bool> {
        if !self.own || self.successor {
            return Err(Error::Invalid(
                "standby installs feed its own seat in term 0",
            ));
        }
        if receipt.term != 0 {
            return Err(Error::Unauthorized);
        }
        self.last_now = self.last_now.max(now);
        Ok(self.note_commit(receipt, now))
    }
    /// Read the prepared link during play. A lost or refused link fails
    /// only this client's recovery path (it is dropped, so the client is no
    /// longer protected), never its play.
    fn watch_link(&mut self, now: u64, wall: u64) {
        if self.read_standby(now, wall).is_err() {
            self.warm = None;
        }
    }
    /// Record a committed receipt seen at client time `now`. Fresh progress
    /// only if its (term, index) is newer than any seen and its logical time
    /// advanced past the newest progress.
    fn note_commit(&mut self, receipt: &decented_net::migration::Receipt, now: u64) -> bool {
        let id = (receipt.term, receipt.index);
        if self.newest.is_some_and(|n| id <= n) {
            return false;
        }
        self.newest = Some(id);
        if self.newest_logical.is_some_and(|l| receipt.logical_ms <= l) {
            return false;
        }
        self.newest_logical = Some(receipt.logical_ms);
        self.last_progress = Some(now);
        self.frozen_at = None;
        true
    }
    /// Freeze this client and move its same endpoint (journals, sender
    /// namespace) and its prepared standby link into Fray's player recovery
    /// at the promotion's frozen time C. The link to the original is closed.
    /// The clock correction is fixed here, from the client's last frame,
    /// before any replayed output (a `Pong` among them) can reach its clock.
    pub fn recover(
        mut self,
        client: &ClientSession,
        promotion: Promotion,
        wall: u64,
    ) -> Result<RecoveringPlayer> {
        let warm = self.warm.take().ok_or(Error::Closed)?;
        let logical_ms = promotion.final_receipt.logical_ms;
        // After `Resume` a dropped link reconnects to the successor (term 1,
        // the promotion pinned); the roster comes from the descriptor until
        // the successor's challenge carries its membership certificate.
        let policy = EndpointPolicy {
            descriptor: self.policy.descriptor.clone(),
            role: LinkRole::Successor,
            promotion: Some(promotion.clone()),
            membership: None,
        };
        let frozen_local = client.migration_last_now().unwrap_or(0);
        let delta = client.migration_clock_delta(frozen_local, logical_ms);
        let recovery = self.endpoint.into_recovery(warm.channel, promotion, wall)?;
        self.network.close();
        Ok(RecoveringPlayer {
            recovery,
            network: warm.network,
            ingress: warm.ingress,
            admission: self.admission,
            local: self.local,
            policy,
            applied: self.applied,
            logical_ms,
            frozen_local,
            delta,
            clock_delta: None,
            resumed: false,
            resumed_local: None,
            paused: None,
            handed_off: false,
        })
    }
    /// After `Resume`, resume on a new admitted connection to the resume
    /// host (session-bound `Player` role) after the previous link dropped.
    /// The successor challenges it; the endpoint proves the journals it
    /// retained (Fray `PlayerEndpoint::reconnect`). Nothing is sent on the
    /// new connection before that proof; the retained intents follow it.
    pub fn reconnect(&mut self, network: QuicClient) -> Result<()> {
        if !self.successor {
            return Err(Error::Invalid("reconnect is wired after Resume only"));
        }
        if let Some(error) = self.endpoint.failure() {
            return Err(error.clone());
        }
        if network.migration_keys(&self.admission)? != (self.local, self.host) {
            return Err(Error::Unauthorized);
        }
        let channel = network.migration_channel(&self.policy, &self.admission)?;
        self.network.close();
        self.network = network;
        self.ingress = ReceiveQueue::default();
        self.resuming = Some(channel);
        Ok(())
    }
    /// Whether a replacement connection still waits for its challenge.
    pub fn resuming(&self) -> bool {
        self.resuming.is_some()
    }
    /// Read the successor's challenge on the replacement connection and
    /// switch the endpoint to it. False while it has not arrived.
    fn resume(&mut self, wall: u64) -> Result<bool> {
        for _ in 0..MAX_BATCH {
            let Some(channel) = self.resuming.as_mut() else {
                return Ok(true);
            };
            let Some(received) = self.ingress.poll(|wire| channel.receive(wire, wall))? else {
                return Ok(false);
            };
            let Some((kind, _, bytes)) = received else {
                continue;
            };
            if kind != PacketKind::Control {
                return Err(Error::Unauthorized);
            }
            let request = ReconnectChallenge::decode(&self.policy.descriptor.root, &bytes)?;
            let channel = self.resuming.take().ok_or(Error::Closed)?;
            self.endpoint.reconnect(channel, &request)?;
            self.policy.membership = Some(request.membership);
            return Ok(true);
        }
        Ok(false)
    }
    pub fn endpoint(&self) -> &PlayerEndpoint {
        &self.endpoint
    }
    /// Whether a prepared standby link protects this player (term 0 only).
    pub fn protected(&self) -> bool {
        self.warm.is_some()
    }
    /// Whether this player resumed under the takeover's successor.
    pub fn under_successor(&self) -> bool {
        self.successor
    }
    /// Whether the link closed because its host left on purpose (an orderly
    /// shutdown, as a native host's leave), not because it failed. The poll
    /// still reports `Closed`.
    pub fn host_left(&self) -> bool {
        self.host_left
    }
    /// Local time loss detection froze this client, while it is frozen.
    pub fn frozen_at(&self) -> Option<u64> {
        self.frozen_at
    }
    /// Local time of the last fresh committed progress.
    pub fn last_progress(&self) -> Option<u64> {
        self.last_progress
    }
    /// The newest committed receipt (term, index) this client has seen, by
    /// an output or a signed membership certificate.
    pub fn newest_receipt(&self) -> Option<(u64, u64)> {
        self.newest
    }
    /// Under term 0, right before a frame at `now`: keep the client's
    /// host-time estimate within `[newest, newest + MAX_LEAD_MS]` of the
    /// newest progress it saw (`newest`), by moving its clock offset
    /// ([`MAX_LEAD_MS`]). The first time in an episode that the estimate is
    /// pulled down (the host held its game clock), a fresh clock-sync round
    /// is asked, which runs in the background; the episode ends on a frame
    /// inside the bound with no round open, so a flapping bound never aborts
    /// the round it asked for. Nothing before the first progress.
    fn bound_lead(client: &mut ClientSession, newest: Option<u64>, lead_resync: &mut bool, now: u64) {
        let Some(newest) = newest else {
            return;
        };
        let high = newest.saturating_add(MAX_LEAD_MS);
        let pulled = client.migration_bound_clock(now, newest, high) < 0;
        if pulled && !*lead_resync {
            client.migration_resync_clock();
            *lead_resync = true;
        } else if !pulled && !client.clock().round_open() {
            *lead_resync = false;
        }
    }
    /// Loss detection is armed once the client has seen committed progress:
    /// under term 0 for a client with a prepared standby link, or the
    /// standby device's own seat (fed the standby's installs), while a match
    /// counts down or plays (the standby's `Promote` covers idle states);
    /// under the successor in every state, idle ones through its certified
    /// idle commits (see [`IDLE_COMMIT_EVERY_MS`]).
    fn stale(&self, client: &ClientSession, now: u64) -> bool {
        (self.successor
            || ((self.warm.is_some() || self.own)
                && matches!(
                    client.phase(),
                    crate::client::ClientPhase::Countdown | crate::client::ClientPhase::Playing
                )))
            && self
                .last_progress
                .is_some_and(|p| now.saturating_sub(p) >= FREEZE_AFTER_MS)
    }
    pub fn network(&self) -> &QuicClient {
        &self.network
    }
    /// Raw access for the app's connection lifecycle (and hostile tests).
    pub fn network_mut(&mut self) -> &mut QuicClient {
        &mut self.network
    }
    /// Reliable outputs newly applied through this route.
    pub fn applied(&self) -> u64 {
        self.applied
    }
    pub fn failure(&self) -> Option<&Error> {
        self.endpoint.failure()
    }
    /// Ingress bytes this route still holds for a later `poll`.
    pub fn held_ingress_bytes(&self) -> usize {
        self.ingress.queued_bytes()
    }
    /// The endpoint keeps its journals; recovery takes it over by value.
    pub fn into_parts(self) -> (QuicClient, PlayerEndpoint) {
        (self.network, self.endpoint)
    }
    fn admitted(&self) -> Result<()> {
        if self.network.migration_keys(&self.admission)? != (self.local, self.host) {
            return Err(Error::Unauthorized);
        }
        Ok(())
    }
    /// One local client transaction (`now` is the client's game time).
    /// Generated reliable intents are journaled first; then the journal's
    /// unsent prefix and any lossy views go out (`net_ms` is framing time).
    pub fn step(
        &mut self,
        client: &mut ClientSession,
        now: u64,
        net_ms: u64,
        operation: impl FnOnce(&mut ClientSession) -> Result<()>,
    ) -> Result<ClientRouteStep> {
        self.admitted()?;
        self.last_now = self.last_now.max(now);
        self.watch_link(now, net_ms);
        if self.stale(client, now) {
            let at = *self.frozen_at.get_or_insert(now);
            if self.successor && now.saturating_sub(at) >= SESSION_LOST_AFTER_MS {
                let error = Error::Invalid("session lost: the successor stopped");
                self.endpoint.pause(error.clone());
                return Err(error);
            }
            let sent = self.flush(net_ms)?;
            let batch = MigrationClientBatch {
                reliable: vec![],
                lossy: vec![],
                events: vec![],
                closed: false,
            };
            return Ok(ClientRouteStep {
                batch,
                sent,
                frozen: true,
            });
        }
        if !self.successor {
            Self::bound_lead(client, self.newest_logical, &mut self.lead_resync, now);
        }
        let rtt = self.network.rtt_ms();
        let batch =
            client.migration_step(self.endpoint.intents_mut()?, now, &[], rtt, operation)?;
        for view in &batch.lossy {
            self.endpoint.queue_view(view.clone())?;
        }
        let sent = self.flush(net_ms)?;
        Ok(ClientRouteStep {
            batch,
            sent,
            frozen: false,
        })
    }
    /// Queue the journal's unsent prefix and release framed traffic.
    pub fn flush(&mut self, net_ms: u64) -> Result<Vec<Vec<u8>>> {
        self.admitted()?;
        // A replacement connection carries nothing before its proof.
        if self.resuming.is_some() {
            return Ok(Vec::new());
        }
        while self.endpoint.queue_pending(MAX_BATCH)? > 0 {}
        let mut sent = Vec::new();
        while let Some(wire) = self.endpoint.poll_send(net_ms)? {
            self.network.send_reliable(wire.clone());
            sent.push(wire);
        }
        Ok(sent)
    }
    /// Apply one physical frame from the original. Certified outputs run
    /// through the client's transaction; a duplicate is a no-op.
    /// `RateLimited` leaves the frame unconsumed: offer it again later
    /// (`poll` does this itself).
    pub fn receive(
        &mut self,
        client: &mut ClientSession,
        wire: &[u8],
        now: u64,
        net_ms: u64,
    ) -> Result<ClientRouteReceive> {
        self.admitted()?;
        if wire.len() > MAX_PLAYER_FRAME {
            return Err(Error::Bounds);
        }
        let rtt = self.network.rtt_ms();
        let mut events = Vec::new();
        let mut reliable = Vec::new();
        let mut views = Vec::new();
        let mut applied = false;
        // Every received output runs a whole client frame (its clock ticks
        // and a sync round can complete), so it is bounded like a step:
        // right before the transaction, so the offset only moves when a
        // frame follows.
        let (bounded, newest) = (!self.successor, self.newest_logical);
        let lead_resync = &mut self.lead_resync;
        let event = self
            .endpoint
            .receive(wire, net_ms, |delivery, bytes, intents| {
                let incoming = match delivery {
                    Delivery::Reliable => ClientNetEvent::Reliable(bytes.to_vec()),
                    Delivery::Lossy => ClientNetEvent::Lossy(bytes.to_vec()),
                };
                if bounded {
                    Self::bound_lead(client, newest, lead_resync, now);
                }
                let batch = client.migration_step(intents, now, &[incoming], rtt, |_| Ok(()))?;
                events.extend(batch.events);
                reliable.extend(batch.reliable);
                views.extend(batch.lossy);
                applied |= delivery == Delivery::Reliable;
                Ok(())
            })?;
        self.last_now = self.last_now.max(now);
        match &event {
            Some(PlayerEvent::Output { receipt, .. }) => {
                self.note_commit(receipt, now);
            }
            // Under the successor a commit that sends this player no output
            // carries its signed membership certificate instead (decoded and
            // replay-checked by the endpoint).
            Some(PlayerEvent::Membership(certificate)) if self.successor => {
                self.note_commit(&certificate.receipt, now);
            }
            _ => {}
        }
        for view in views {
            self.endpoint.queue_view(view)?;
        }
        if applied {
            self.applied += 1;
            self.endpoint.queue_applied()?;
        }
        let sent = self.flush(net_ms)?;
        Ok(ClientRouteReceive {
            event,
            events,
            reliable,
            applied,
            sent,
        })
    }
    /// Move up to `MAX_BATCH` physical events into the route's ordered
    /// ingress, then apply up to `MAX_BATCH` held frames. A frame the
    /// ingress rate defers stays held for a later poll; nothing after it is
    /// applied first. A lost connection or a refusal is reported in `error`
    /// alongside the results already applied; the endpoint and its journals
    /// stay with this route.
    pub fn poll(&mut self, client: &mut ClientSession, now: u64, net_ms: u64) -> ClientRoutePoll {
        let mut out = ClientRoutePoll::default();
        for _ in 0..MAX_BATCH {
            let Some(event) = self.network.poll() else {
                break;
            };
            match event {
                ClientNetEvent::Reliable(wire) => {
                    if let Err(error) = self.ingress.enqueue(wire) {
                        out.error = Some(error);
                        break;
                    }
                }
                ClientNetEvent::Progress(_) | ClientNetEvent::Connected { .. } => {}
                ClientNetEvent::Disconnected { host_left, .. } => {
                    self.host_left |= host_left;
                    out.error = Some(Error::Closed);
                    break;
                }
                _ => {
                    out.error = Some(Error::Closed);
                    break;
                }
            }
        }
        if let Err(error) = self.admitted() {
            out.error.get_or_insert(error);
            return out;
        }
        self.last_now = self.last_now.max(now);
        self.watch_link(now, net_ms);
        if self.resuming.is_some() {
            match self.resume(net_ms).and_then(|done| {
                if done {
                    // The proof (and the retained intents) go out now.
                    self.flush(net_ms)?;
                }
                Ok(done)
            }) {
                Ok(true) => {}
                Ok(false) => return out,
                Err(error) => {
                    out.error = Some(error);
                    return out;
                }
            }
        }
        let mut ingress = std::mem::take(&mut self.ingress);
        for _ in 0..MAX_BATCH {
            match ingress.poll(|wire| self.receive(client, wire, now, net_ms)) {
                Ok(Some(received)) => out.received.push(received),
                Ok(None) => break,
                Err(error) => {
                    out.error.get_or_insert(error);
                    break;
                }
            }
        }
        self.ingress = ingress;
        out
    }
}

/// The original phone host's own player under [`LivePrimary`], in process:
/// Fray's real player path with an in-memory link instead of a network.
///
/// The player half is a `PlayerEndpoint` built with `new_with_sender` on the
/// original's own sender counter (`LivePrimary::sender_sequence`), so its
/// signed controls and the original's records never share a sequence number
/// (one issuer, one namespace; the fenced original's recovery path relies on
/// it). Only `PlayerEndpoint::new` refuses the host key: `new_with_sender`
/// would accept another counter, so this route takes the sender itself and
/// the gate test guards it. The authority
/// half is the `PlayerQueue` that `LivePrimary::attach_player` claims for the
/// host member on a server `Channel` bound to the same session and key.
///
/// Its intents and views are journaled by the host's own `ClientSession`
/// transaction, framed, verified and queued exactly like a remote human's;
/// the caller stages [`Self::queue`] with the remote queues. Its outputs
/// leave only as committed `CertifiedOutput`s of the just-adopted receipt
/// ([`Self::publish`]), are applied once through the endpoint's delivery
/// journal ([`Self::poll`]) and acknowledged with `Applied`, which the next
/// commit records, so Fray prunes them from the outbox.
///
/// The authority never watches itself: there is no freeze rule here. A
/// refused frame latches this route only (as for a remote route); a latched
/// route no longer acknowledges, so the app must treat it as a departed
/// player. After a takeover this route is gone with the original; the
/// successor departs the host member by native rules.
pub struct HostSelfRoute {
    root: Root,
    /// Authority half.
    server: Channel,
    queue: PlayerQueue,
    /// Player-to-authority frames waiting for the server channel's ingress
    /// rate, in order.
    up: ReceiveQueue,
    /// A framed control the queue refused for capacity, offered again first.
    held: Option<Vec<u8>>,
    /// Encoded committed outputs not yet framed on the server channel.
    tail: VecDeque<Vec<u8>>,
    tail_bytes: usize,
    /// Player half.
    endpoint: PlayerEndpoint,
    /// Authority-to-player frames waiting for the player channel's ingress
    /// rate, in order.
    down: ReceiveQueue,
    applied: u64,
    failure: Option<Error>,
}
impl HostSelfRoute {
    /// Claim the host member's one initial term-0 route for the original's
    /// own player. `keys` must be the original's runtime keys (`root.host`),
    /// `client` the host's own retained `ClientSession` (its seat and presence
    /// key are checked when it is bound), and `capability` the host member's
    /// exact `CapabilityAck` from activation. The endpoint always signs from
    /// the original's sender counter; no other counter can be supplied. The
    /// player half is built on the armed receipt with the standby's index-0
    /// certificate `live` learned over the pair link; the authority half
    /// takes `live`'s certificate for its current committed receipt.
    pub fn attach(
        live: &mut LivePrimary,
        client: &mut ClientSession,
        armed: &Armed,
        capability: &CapabilityAck,
        keys: decented_net::Keys,
    ) -> Result<Self> {
        // Refuse a trailing certificate (`Gap`, retryable) before the client
        // is bound below: a bound client cannot be bound again.
        live.frontier_membership()?;
        let membership = live.armed_membership().clone();
        let descriptor = live.descriptor().clone();
        let root = descriptor.root.clone();
        let key = keys.public_key().to_bytes();
        if key != root.host || !root.members.iter().any(|m| m.key == Some(key)) {
            return Err(Error::Unauthorized);
        }
        let policy = EndpointPolicy {
            descriptor: descriptor.clone(),
            role: LinkRole::Original,
            promotion: None,
            membership: Some(membership.clone()),
        };
        let binding = ConnectionBinding {
            session: root.session,
            descriptor: root.digest()?,
            term: 0,
            client: LinkRole::Player,
            server: LinkRole::Original,
        };
        // No network adversary inside one process; a fresh exporter still
        // binds this link's controls to it alone.
        let mut tls = [0u8; 32];
        getrandom::fill(&mut tls).map_err(|_| Error::Invalid("self route RNG"))?;
        let channel = Channel::new_bound(
            &policy,
            binding.clone(),
            ChannelSide::Client,
            key,
            root.host,
            tls,
        )?;
        let server =
            Channel::new_bound(&policy, binding, ChannelSide::Server, root.host, key, tls)?;
        let endpoint = PlayerEndpoint::new_with_sender(
            descriptor,
            armed,
            capability,
            membership,
            channel,
            keys,
            live.sender_sequence(),
        )?;
        client.migration_bind_endpoint(&endpoint)?;
        let queue = live.attach_player(&server)?;
        Ok(Self {
            root,
            server,
            queue,
            up: ReceiveQueue::default(),
            held: None,
            tail: VecDeque::new(),
            tail_bytes: 0,
            endpoint,
            down: ReceiveQueue::default(),
            applied: 0,
            failure: None,
        })
    }
    pub fn queue(&self) -> &PlayerQueue {
        &self.queue
    }
    pub fn player(&self) -> u64 {
        self.queue.player()
    }
    pub fn endpoint(&self) -> &PlayerEndpoint {
        &self.endpoint
    }
    /// Reliable outputs newly applied through this route.
    pub fn applied(&self) -> u64 {
        self.applied
    }
    pub fn failure(&self) -> Option<&Error> {
        self.failure.as_ref().or(self.endpoint.failure())
    }
    /// Bytes held in either direction for a later call.
    pub fn held_bytes(&self) -> usize {
        self.up.queued_bytes()
            + self.held.as_ref().map_or(0, Vec::len)
            + self.tail_bytes
            + self.down.queued_bytes()
    }
    fn live(&self) -> Result<()> {
        if self.failure.is_some() {
            return Err(Error::Closed);
        }
        if let Some(error) = self.endpoint.failure() {
            return Err(error.clone());
        }
        Ok(())
    }
    fn latch<T>(&mut self, result: Result<T>) -> Result<T> {
        if let Err(error) = &result {
            if *error != Error::RateLimited && self.failure.is_none() {
                self.failure = Some(error.clone());
            }
        }
        result
    }
    /// Re-anchor the queue after every adopted receipt (before staging).
    pub fn refresh(&mut self, primary: &Primary) -> Result<()> {
        let result = self.queue.refresh(primary);
        self.latch(result)
    }
    /// Discard the host player's replaceable views used by the adopted batch.
    pub fn discard_views(&mut self, selected: &[(u64, u64)]) {
        let player = self.player();
        for (p, number) in selected {
            if *p == player {
                self.queue.discard_lossy(*number);
            }
        }
    }
    /// One local frame of the host's own client (`now` is its game time):
    /// generated reliable intents are journaled first, then the journal's
    /// unsent prefix and any views are framed and handed to the queue
    /// (`net_ms` is framing time). Returns the wires framed.
    pub fn step(
        &mut self,
        client: &mut ClientSession,
        primary: &Primary,
        now: u64,
        net_ms: u64,
        operation: impl FnOnce(&mut ClientSession) -> Result<()>,
    ) -> Result<ClientRouteStep> {
        self.live()?;
        let result = (|| {
            let batch = client.migration_step(
                self.endpoint.intents_mut()?,
                now,
                &[],
                Some(0),
                operation,
            )?;
            for view in &batch.lossy {
                self.endpoint.queue_view(view.clone())?;
            }
            let sent = self.send_up(primary, net_ms)?;
            Ok(ClientRouteStep {
                batch,
                sent,
                frozen: false,
            })
        })();
        self.latch(result)
    }
    /// The only output path to the host's own player: its records of the
    /// just-adopted commit, each verified and carrying exactly that receipt.
    /// A stale or forged record is refused before anything is held. Accepted
    /// records join the ordered tail; [`Self::poll`] applies them.
    pub fn publish(
        &mut self,
        primary: &Primary,
        outputs: &[CertifiedOutput],
        now_ms: u64,
    ) -> Result<()> {
        self.live()?;
        let context = self.root.context()?;
        let player = self.player();
        let mut encoded = Vec::new();
        for record in outputs.iter().filter(|r| r.output.recipient == player) {
            record.verify(&context)?;
            if record.receipt != *primary.receipt() {
                return Err(Error::Stale);
            }
            encoded.push(record.encode(&context)?);
        }
        let held = (|| {
            let bytes = encoded
                .iter()
                .try_fold(self.tail_bytes, |n, b| n.checked_add(b.len()))
                .ok_or(Error::Bounds)?;
            if bytes > MAX_HELD_OUTPUT_BYTES {
                return Err(Error::Bounds);
            }
            self.tail.extend(encoded);
            self.tail_bytes = bytes;
            self.send_down(now_ms)
        })();
        self.latch(held)
    }
    /// Frame held outputs, apply what reached the player (once per
    /// delivery sequence, through the client's transaction), acknowledge
    /// each newly applied reliable output with `Applied`, and hand every
    /// framed control to the queue. Call it every frame, after `refresh`.
    pub fn poll(
        &mut self,
        client: &mut ClientSession,
        primary: &Primary,
        now: u64,
        net_ms: u64,
    ) -> ClientRoutePoll {
        let mut out = ClientRoutePoll::default();
        if let Err(error) = self.live() {
            out.error = Some(error);
            return out;
        }
        if let Err(error) = self.send_down(net_ms) {
            out.error = Some(self.latch::<()>(Err(error)).unwrap_err());
            return out;
        }
        let mut down = std::mem::take(&mut self.down);
        for _ in 0..MAX_BATCH {
            match down.poll(|wire| self.receive_down(client, wire, now, net_ms)) {
                Ok(Some(received)) => out.received.push(received),
                Ok(None) => break,
                Err(error) => {
                    out.error = Some(error);
                    break;
                }
            }
        }
        self.down = down;
        if let Some(error) = out.error.clone() {
            let _ = self.latch::<()>(Err(error));
            return out;
        }
        if let Err(error) = self.send_up(primary, net_ms) {
            out.error = Some(self.latch::<()>(Err(error)).unwrap_err());
        }
        out
    }
    fn receive_down(
        &mut self,
        client: &mut ClientSession,
        wire: &[u8],
        now: u64,
        net_ms: u64,
    ) -> Result<ClientRouteReceive> {
        let mut events = Vec::new();
        let mut reliable = Vec::new();
        let mut views = Vec::new();
        let mut applied = false;
        let event = self
            .endpoint
            .receive(wire, net_ms, |delivery, bytes, intents| {
                let incoming = match delivery {
                    Delivery::Reliable => ClientNetEvent::Reliable(bytes.to_vec()),
                    Delivery::Lossy => ClientNetEvent::Lossy(bytes.to_vec()),
                };
                let batch =
                    client.migration_step(intents, now, &[incoming], Some(0), |_| Ok(()))?;
                events.extend(batch.events);
                reliable.extend(batch.reliable);
                views.extend(batch.lossy);
                applied |= delivery == Delivery::Reliable;
                Ok(())
            })?;
        for view in views {
            self.endpoint.queue_view(view)?;
        }
        if applied {
            self.applied += 1;
            self.endpoint.queue_applied()?;
        }
        Ok(ClientRouteReceive {
            event,
            events,
            reliable,
            applied,
            sent: Vec::new(),
        })
    }
    /// Queue the journal's unsent prefix, frame it into the in-memory link
    /// and hand what the server channel takes now to the queue.
    fn send_up(&mut self, primary: &Primary, net_ms: u64) -> Result<Vec<Vec<u8>>> {
        while self.endpoint.queue_pending(MAX_BATCH)? > 0 {}
        let mut sent = Vec::new();
        while let Some(wire) = self.endpoint.poll_send(net_ms)? {
            self.up.enqueue(wire.clone())?;
            sent.push(wire);
        }
        self.drain_up(primary, net_ms)?;
        Ok(sent)
    }
    /// As [`HostPlayerRoute::poll`]: a control the queue refused for
    /// capacity first, then frames the ingress rate deferred, in order.
    fn drain_up(&mut self, primary: &Primary, now_ms: u64) -> Result<()> {
        if let Some(payload) = self.held.take() {
            match self.queue.receive(&payload, primary) {
                Err(Error::Bounds) => {
                    self.held = Some(payload);
                    return Ok(());
                }
                result => {
                    result?;
                }
            }
        }
        let mut up = std::mem::take(&mut self.up);
        let mut result = Ok(());
        while self.held.is_none() {
            match up.poll(|wire| self.receive_up(wire, now_ms, primary)) {
                Ok(Some(())) => {}
                Ok(None) => break,
                Err(error) => {
                    result = Err(error);
                    break;
                }
            }
        }
        self.up = up;
        result
    }
    fn receive_up(&mut self, wire: &[u8], now_ms: u64, primary: &Primary) -> Result<()> {
        let Some((kind, _, payload)) = self.server.receive(wire, now_ms)? else {
            return Ok(());
        };
        if kind != PacketKind::Control {
            return Err(Error::Unauthorized);
        }
        check_player_input(&self.root, &payload)?;
        match self.queue.receive(&payload, primary) {
            Err(Error::Bounds) => {
                self.held = Some(payload);
                Ok(())
            }
            result => result.map(|_| ()),
        }
    }
    /// Release paced output into the in-memory link, then frame held
    /// outputs in order while the send window allows (as a remote route).
    fn send_down(&mut self, now_ms: u64) -> Result<()> {
        loop {
            while let Some(wire) = self.server.poll_send(now_ms)? {
                self.down.enqueue(wire)?;
            }
            let Some(next) = self.tail.front() else {
                return Ok(());
            };
            let queued = self.server.queued_bytes();
            if queued > 0 && queued.saturating_add(next.len()) > DEFAULT_SEND_WINDOW {
                return Ok(());
            }
            match self.server.enqueue(PacketKind::Output, next) {
                Ok(_) => {
                    let framed = self.tail.pop_front().ok_or(Error::Closed)?;
                    self.tail_bytes -= framed.len();
                }
                Err(Error::Bounds) if queued > 0 => return Ok(()),
                Err(error) => return Err(error),
            }
        }
    }
}

/// What one recovering client step did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecoveryFrame {
    /// Replayed reliable outputs applied for the first time, at C.
    pub applied: usize,
    /// Replayed outputs this client had already applied: no game effect.
    pub duplicates: usize,
    /// Input datagrams produced while frozen. They are dropped, never sent.
    pub views_discarded: usize,
    /// The clock correction confirmed at the final cut, in this step.
    pub clock_delta: Option<i64>,
    /// The signed `Resume` arrived in this step.
    pub resumed: bool,
    /// The client's session events from the replayed outputs applied in this
    /// step (a duplicate raises none).
    pub events: Vec<SessionEvent>,
}

/// A surviving remote client frozen at C during takeover. The app keeps its
/// complete `ClientSession` and supplies it to each step. The client answers
/// the promoted standby over the prepared link: the resume proof bound to
/// that connection, replayed outputs (applied once, through the frozen
/// step), input rounds, the final cut with its clock correction, then
/// `Resume`, where its clock is anchored to C again.
pub struct RecoveringPlayer {
    recovery: PlayerRecovery,
    network: QuicClient,
    ingress: ReceiveQueue,
    admission: PersonaCheck,
    local: [u8; 32],
    policy: EndpointPolicy,
    applied: u64,
    logical_ms: u64,
    frozen_local: u64,
    delta: i64,
    clock_delta: Option<i64>,
    resumed: bool,
    resumed_local: Option<u64>,
    /// A refused clock rebase: the player stays paused with this diagnostic.
    paused: Option<Error>,
    /// The client's host trust moved to the promoted standby
    /// ([`ClientSession::migration_authority_handoff`]).
    handed_off: bool,
}
/// The `Resume` rebase of one surviving device, shared by remote survivors
/// and the standby's own seat: the client's clock is re-anchored so host time
/// at `local_ms` reads C (its correction was applied at the final cut), and
/// the device's bot, if one drives the seat, restarts its frame baseline at
/// `local_ms` keeping the bumper wait it had at `frozen_local`. Every check
/// runs before either is changed.
pub(super) fn resume_rebase(
    client: &mut ClientSession,
    hands: Option<&mut crate::BotPlayer>,
    frozen_local: u64,
    local_ms: u64,
    logical_ms: u64,
) -> Result<()> {
    let next = hands
        .as_ref()
        .map(|bot| bot.migration_rebase_plan(frozen_local, local_ms))
        .transpose()
        .map_err(Error::Invalid)?;
    client
        .migration_rebase_clock(local_ms, logical_ms, 0)
        .map_err(Error::Invalid)?;
    if let (Some(bot), Some(next)) = (hands, next) {
        bot.migration_rebase_apply(next, local_ms);
    }
    Ok(())
}
impl RecoveringPlayer {
    pub fn recovery(&self) -> &PlayerRecovery {
        &self.recovery
    }
    /// The frozen authority time C.
    pub fn logical_ms(&self) -> u64 {
        self.logical_ms
    }
    /// The client's local time at its last frame before the freeze.
    pub fn frozen_local(&self) -> u64 {
        self.frozen_local
    }
    /// The correction fixed at the freeze (host estimate there minus C).
    pub fn frozen_delta(&self) -> i64 {
        self.delta
    }
    /// The confirmed clock correction, once the final cut arrived.
    pub fn clock_delta(&self) -> Option<i64> {
        self.clock_delta
    }
    pub fn resumed(&self) -> bool {
        self.resumed
    }
    /// The diagnostic of a refused clock rebase, while paused by it.
    pub fn paused(&self) -> Option<&Error> {
        self.paused.as_ref()
    }
    /// One step at the client's local time `local_ms` (`wall` drives Fray's
    /// recovery clock and pacing). Replayed outputs go through the client's
    /// frozen `migration_recovery_step`: no frame, no input, no countdown or
    /// field step. At the final cut the client confirms its bounded
    /// correction and rebases (a correction over 250 ms pauses it, refused by
    /// Fray before the client is touched). At `Resume` the clock is anchored
    /// again so host time at `local_ms` reads C, and the device's bot
    /// (`hands`, when a bot drives this client) is rebased from the frozen
    /// point. A refused rebase leaves the player paused with its diagnostic:
    /// every later step and [`Self::into_resumed`] returns it.
    pub fn step(
        &mut self,
        client: &mut ClientSession,
        mut hands: Option<&mut crate::BotPlayer>,
        local_ms: u64,
        wall: u64,
    ) -> Result<RecoveryFrame> {
        if let Some(error) = &self.paused {
            return Err(error.clone());
        }
        // The successor signs presence epochs with the standby key: move the
        // client's host trust to it (as restored bots do at promotion) before
        // any replayed output, so the old host's epochs neither stand as the
        // successor's nor draw signatures for the dead key. A refusal pauses
        // the player with its diagnostic.
        if !self.handed_off {
            let promotion = self.policy.promotion.as_ref().ok_or(Error::Gap)?;
            if let Err(error) =
                client.migration_authority_handoff(&self.policy.descriptor.root, promotion)
            {
                self.paused = Some(error.clone());
                return Err(error);
            }
            self.handed_off = true;
        }
        let mut frame = RecoveryFrame::default();
        read_link(&mut self.network, &mut self.ingress)?;
        let logical_ms = self.logical_ms;
        while !self.resumed {
            let recovery = &mut self.recovery;
            let mut discarded = 0;
            let mut events = Vec::new();
            let received = self.ingress.poll(|wire| {
                recovery.receive(wire, wall, |delivery, bytes, intents| {
                    if delivery != Delivery::Reliable {
                        return Err(Error::Unauthorized);
                    }
                    let event = ClientNetEvent::Reliable(bytes.to_vec());
                    let batch = client.migration_recovery_step(
                        intents,
                        local_ms,
                        logical_ms,
                        &[event],
                        None,
                    )?;
                    discarded += batch.lossy.len();
                    events.extend(batch.events);
                    Ok(())
                })
            })?;
            frame.views_discarded += discarded;
            frame.events.extend(events);
            match received {
                None => break,
                Some(None) => {}
                Some(Some(RecoveryPlayerEvent::Output(PlayerEvent::Output {
                    applied, ..
                }))) => {
                    if applied {
                        frame.applied += 1;
                        self.applied += 1;
                    } else {
                        frame.duplicates += 1;
                    }
                }
                Some(Some(RecoveryPlayerEvent::Output(_))) => {}
                Some(Some(RecoveryPlayerEvent::ClockCut { .. })) => {
                    let delta = self.delta;
                    let confirmed = self.recovery.confirm_clock(delta, wall, |c, d| {
                        client
                            .migration_rebase_clock(local_ms, c, d)
                            .map(|_| ())
                            .map_err(Error::Invalid)
                    });
                    if let Err(error) = confirmed {
                        self.paused = Some(error.clone());
                        return Err(error);
                    }
                    self.clock_delta = Some(delta);
                    frame.clock_delta = Some(delta);
                }
                Some(Some(RecoveryPlayerEvent::Resumed)) => {
                    let rebased = resume_rebase(
                        client,
                        hands.as_deref_mut(),
                        self.frozen_local,
                        local_ms,
                        logical_ms,
                    );
                    if let Err(error) = rebased {
                        self.paused = Some(error.clone());
                        return Err(error);
                    }
                    self.resumed = true;
                    self.resumed_local = Some(local_ms);
                    frame.resumed = true;
                }
            }
        }
        while let Some(wire) = self.recovery.poll_send(wall)? {
            self.network.send_reliable(wire);
        }
        Ok(frame)
    }
    /// After `Resume`: the same endpoint (warm framing, journals, sender IDs)
    /// on the link to the successor, which now commits alone. The player is
    /// unprotected (no standby, no second takeover); loss detection restarts
    /// from the local time `Resume` arrived. Input resumes on the next frame:
    /// Twang's views are whole field snapshots paced on local time (the
    /// rebase leaves that pacing alone), and every unhandled reliable intent
    /// was drained at the cut, so there is no input window to resend.
    pub fn into_resumed(self) -> Result<ClientPlayerRoute> {
        if let Some(error) = self.paused {
            return Err(error);
        }
        let resumed_local = self.resumed_local.ok_or(Error::Gap)?;
        let endpoint = self.recovery.into_endpoint()?;
        Ok(ClientPlayerRoute {
            host: self.policy.descriptor.root.standby,
            network: self.network,
            endpoint,
            admission: self.admission,
            local: self.local,
            applied: self.applied,
            ingress: self.ingress,
            policy: self.policy,
            warm: None,
            last_progress: Some(resumed_local),
            newest: None,
            // Successor commits advance game time from C.
            newest_logical: Some(self.logical_ms),
            promoted: None,
            last_now: resumed_local,
            frozen_at: None,
            successor: true,
            lead_resync: false,
            own: false,
            resuming: None,
            host_left: false,
        })
    }
}
