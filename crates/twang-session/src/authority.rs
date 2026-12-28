//! Keyless dedicated-room authority. The host shell admits peers, samples
//! security time and owns bot clients; only public facts enter this adapter.
use super::{
    checkpoint, HostAuthority, HostConfig, HostPresence, Pending, PersonaCheck, MAX_PLAYERS,
};
use crate::transport::{HostNetEvent, HostTransport, LinkPath, PeerKey, PeerPersona};
use bincode::Options;
use fray_session::authority::{
    checkpoint_hash, validate_command_batch, Authority, AuthorityError, Command, CommandLimits,
    Delivery, ErrorCode, Event, PlayerId, StepOrder, Target, Time, MAX_CHECKPOINT_BYTES,
    MAX_COMMANDS,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use twang_core::Tunables;

const MAGIC: &[u8] = b"twang/fray-authority/v1\0";
// The dedicated transport admits eight remote links, alongside eight local
// bot links. A kicked bot stays mapped until its ordered Left arrives.
const MAX_CONNECTIONS: usize = 2 * MAX_PLAYERS;
const CONFIG_BYTES: usize = 32 * 1024;
const INFO_BYTES: usize = 16 * 1024;
const MESSAGE_BYTES: usize = crate::proto::MAX_MSG;
const BATCH_BYTES: usize = MAX_COMMANDS * MESSAGE_BYTES;
fn options(limit: usize) -> impl Options {
    bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .with_big_endian()
        .with_limit(limit as u64)
        .reject_trailing_bytes()
}
fn bad(code: ErrorCode, message: &str) -> AuthorityError {
    AuthorityError {
        code,
        message: message.into(),
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AuthorityConfig {
    pub room_name: String,
    pub tunables: Tunables,
    pub initial_balls: Option<u8>,
    pub first_ball_to: Option<u8>,
    pub auto_rematch: bool,
    /// Public runtime key of the seatless host, never a signing capability.
    pub presence_key: Option<[u8; 32]>,
    pub require_persona: bool,
    pub tick_hz: u32,
}
impl AuthorityConfig {
    pub fn to_bytes(&self) -> Result<Vec<u8>, AuthorityError> {
        options(CONFIG_BYTES)
            .serialize(self)
            .map_err(|_| bad(ErrorCode::InvalidConfig, "config bounds"))
    }
    fn parse(bytes: &[u8]) -> Result<Self, AuthorityError> {
        if bytes.len() > CONFIG_BYTES {
            return Err(bad(ErrorCode::InvalidConfig, "config bounds"));
        }
        let cfg: Self = options(CONFIG_BYTES)
            .deserialize(bytes)
            .map_err(|_| bad(ErrorCode::InvalidConfig, "config encoding"))?;
        if cfg.room_name.len() > 128
            || cfg.tick_hz == 0
            || cfg.tick_hz > 1000
            || crate::sanity::tunables_ok(&cfg.tunables).is_err()
            || cfg.first_ball_to.is_some_and(|s| s >= MAX_PLAYERS as u8)
        {
            return Err(bad(ErrorCode::InvalidConfig, "config values"));
        }
        Ok(cfg)
    }
    fn host(&self, seed: u64, transport: Box<dyn HostTransport>) -> HostAuthority {
        let mut host = HostAuthority::new(
            transport,
            HostConfig {
                room_name: self.room_name.clone(),
                tunables: self.tunables.clone(),
                seed: Some(seed),
                require_persona: self.require_persona.then(PersonaCheck::verified_by_shell),
                host_pubkey: None,
                initial_balls: self.initial_balls,
                first_ball_to: self.first_ball_to,
                auto_rematch: self.auto_rematch,
                // A dedicated host is reached online: everyone needs their attestation.
                nearby_guests: false,
            },
        );
        host.presence = public_presence(self.presence_key);
        host.controller_pubkey = self.presence_key;
        host.epoch_dirty = self.presence_key.is_some();
        host
    }
}
fn public_presence(key: Option<[u8; 32]>) -> Option<HostPresence> {
    key.map(|pubkey| HostPresence {
        pubkey,
        #[cfg(feature = "native")]
        signer: None,
    })
}
/// Facts supplied only after the shell's existing admission and transport checks.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PeerInfo {
    pub path: LinkPath,
    pub rtt_ms: Option<u32>,
    #[serde(deserialize_with = "fray_session::checkpoint::bounded_vec::<_,u8,8192>")]
    pub attestation: Vec<u8>,
    #[serde(deserialize_with = "fray_session::checkpoint::bounded_vec::<_,String,3>")]
    pub inbox_relays: Vec<String>,
}
impl PeerInfo {
    pub fn to_bytes(&self) -> Result<Vec<u8>, AuthorityError> {
        options(INFO_BYTES)
            .serialize(self)
            .map_err(|_| AuthorityError::fault("peer metadata bounds"))
    }
    fn persona(&self, identity: Option<[u8; 32]>) -> Result<Option<PeerPersona>, AuthorityError> {
        if self.attestation.len() > crate::proto::MAX_ATTESTATION
            || !crate::proto::inbox_relays_ok(&self.inbox_relays)
            || (self.path == LinkPath::Bot
                && (identity.is_some()
                    || !self.attestation.is_empty()
                    || !self.inbox_relays.is_empty()))
            || (identity.is_none()
                && (!self.attestation.is_empty() || !self.inbox_relays.is_empty()))
        {
            return Err(AuthorityError::fault("invalid verified peer metadata"));
        }
        let attestation = if self.attestation.is_empty() {
            None
        } else {
            Some(
                String::from_utf8(self.attestation.clone())
                    .map_err(|_| AuthorityError::fault("attestation encoding"))?,
            )
        };
        Ok(identity.map(|pubkey| PeerPersona {
            pubkey,
            attestation,
            inbox_relays: self.inbox_relays.clone(),
        }))
    }
}
fn verified_persona(
    config: &AuthorityConfig,
    identity: Option<[u8; 32]>,
    info: &PeerInfo,
) -> Result<Option<PeerPersona>, AuthorityError> {
    let persona = info.persona(identity)?;
    if identity.is_some() && identity == config.presence_key {
        return Err(AuthorityError::fault("dedicated host has no seat"));
    }
    if config.require_persona
        && info.path != LinkPath::Bot
        && persona.as_ref().is_none_or(|p| p.attestation.is_none())
    {
        return Err(AuthorityError::fault("shell admission missing"));
    }
    Ok(persona)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Control {
    /// Must be the first event of each step. The trusted shell supplies an
    /// actual monotonic sample, even when simulation has paused. Revalidation
    /// is supplied only after the existing migration shell verified its fence.
    SecurityTime {
        now_ms: u64,
        revalidate_fence: Option<[u8; 32]>,
    },
    Start,
    ToLobby,
    EndEarly,
    Kick(u64),
    Accept(u64),
    PeerRtt {
        player: u64,
        rtt_ms: Option<u32>,
    },
}
impl Control {
    pub fn to_bytes(&self) -> Result<Vec<u8>, AuthorityError> {
        options(CONFIG_BYTES)
            .serialize(self)
            .map_err(|_| AuthorityError::fault("control bounds"))
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Member {
    player: u64,
    logical: PeerKey,
    identity: Option<[u8; 32]>,
    info: PeerInfo,
}
#[derive(Serialize, Deserialize)]
struct Image {
    schema: u32,
    seed: u64,
    completed_tick: u64,
    next_peer: u32,
    #[serde(deserialize_with = "fray_session::checkpoint::bounded_vec::<_,u8,CONFIG_BYTES>")]
    config: Vec<u8>,
    #[serde(
        deserialize_with = "fray_session::checkpoint::bounded_vec::<_,Member,MAX_CONNECTIONS>"
    )]
    members: Vec<Member>,
    #[serde(
        deserialize_with = "fray_session::checkpoint::bounded_vec::<_,(PeerKey,Pending),MAX_CONNECTIONS>"
    )]
    pending: Vec<(PeerKey, Pending)>,
    binding: checkpoint::Binding,
    #[serde(
        deserialize_with = "fray_session::checkpoint::bounded_vec::<_,u8,MAX_CHECKPOINT_BYTES>"
    )]
    game: Vec<u8>,
}
enum Effect {
    Send(PeerKey, Delivery, Vec<u8>),
    Disconnect(PeerKey, &'static str),
    Open(bool),
    Shutdown,
}
#[derive(Default)]
struct Capture {
    effects: Vec<Effect>,
    rtts: BTreeMap<PeerKey, Option<u32>>,
    bytes: usize,
    overflow: bool,
}
impl Capture {
    fn push(&mut self, effect: Effect) {
        let size = match &effect {
            Effect::Send(_, _, b) => b.len(),
            _ => 0,
        };
        if self.overflow
            || self.effects.len() >= MAX_COMMANDS
            || size > MESSAGE_BYTES
            || self.bytes.checked_add(size).is_none_or(|n| n > BATCH_BYTES)
        {
            self.overflow = true;
            return;
        }
        self.bytes += size;
        self.effects.push(effect);
    }
}
struct CaptureLink(Arc<Mutex<Capture>>);
impl HostTransport for CaptureLink {
    fn poll(&mut self) -> Option<HostNetEvent> {
        None
    }
    fn send_reliable(&mut self, p: PeerKey, b: Vec<u8>) {
        self.0
            .lock()
            .unwrap()
            .push(Effect::Send(p, Delivery::Reliable, b));
    }
    fn send_lossy(&mut self, p: PeerKey, b: Vec<u8>) {
        self.0
            .lock()
            .unwrap()
            .push(Effect::Send(p, Delivery::Lossy, b));
    }
    fn kick(&mut self, p: PeerKey) {
        self.0.lock().unwrap().push(Effect::Disconnect(p, "kicked"));
    }
    fn disconnect(&mut self, p: PeerKey) {
        self.0
            .lock()
            .unwrap()
            .push(Effect::Disconnect(p, "disconnected"));
    }
    fn confirm_timeout(&mut self, p: PeerKey) {
        self.0
            .lock()
            .unwrap()
            .push(Effect::Disconnect(p, "confirmation timeout"));
    }
    fn set_open(&mut self, b: bool) {
        self.0.lock().unwrap().push(Effect::Open(b));
    }
    fn set_open_keeping_token(&mut self, b: bool) {
        self.set_open(b);
    }
    fn rtt_ms(&self, p: PeerKey) -> Option<u32> {
        self.0.lock().unwrap().rtts.get(&p).copied().flatten()
    }
    fn shutdown(&mut self) {
        self.0.lock().unwrap().push(Effect::Shutdown);
    }
}
/// One seatless host. It contains public presence state and a preverified
/// admission marker; it never contains a key or a signing/verifier callback.
pub struct TwangAuthority {
    host: HostAuthority,
    capture: Arc<Mutex<Capture>>,
    order: StepOrder,
    config: Vec<u8>,
    seed: u64,
    members: BTreeMap<u64, Member>,
    next_peer: u32,
    in_frame: bool,
    security_tick: Option<u64>,
    frame_commands: usize,
    frame_bytes: usize,
}
impl TwangAuthority {
    fn begin(&mut self, time: Time) -> Result<(), AuthorityError> {
        self.order.on_event(time)?;
        if self.security_tick != Some(time.tick) {
            return Err(AuthorityError::fault("missing security sample"));
        }
        if !self.in_frame {
            if !self.host.begin_update(time.elapsed_us / 1000) {
                return Err(AuthorityError::fault("frozen authority"));
            }
            self.in_frame = true;
        }
        Ok(())
    }
    fn logical(&self, id: u64) -> Result<PeerKey, AuthorityError> {
        self.members
            .get(&id)
            .map(|m| m.logical)
            .ok_or_else(|| AuthorityError::fault("unknown player"))
    }
    fn drain(&mut self) -> Result<Vec<Command>, AuthorityError> {
        let effects = {
            let mut c = self.capture.lock().unwrap();
            if c.overflow {
                return Err(AuthorityError::fault("native output bounds"));
            }
            c.bytes = 0;
            std::mem::take(&mut c.effects)
        };
        let player = |p| {
            self.members
                .values()
                .find(|m| m.logical == p)
                .map(|m| PlayerId(m.player))
                .ok_or_else(|| AuthorityError::fault("unknown output target"))
        };
        let mut commands = Vec::with_capacity(effects.len());
        for e in effects {
            commands.push(match e {
                Effect::Send(p, delivery, bytes) => Command::Send {
                    target: Target::Player(player(p)?),
                    delivery,
                    bytes,
                },
                Effect::Disconnect(p, reason) => Command::Disconnect {
                    player: player(p)?,
                    reason: reason.into(),
                },
                Effect::Open(open) => Command::SetOpen(open),
                Effect::Shutdown => return Err(AuthorityError::fault("shutdown belongs to shell")),
            });
        }
        validate_command_batch(
            &commands,
            |id| self.members.contains_key(&id.0),
            CommandLimits {
                commands: MAX_COMMANDS,
                message_bytes: MESSAGE_BYTES,
                batch_bytes: BATCH_BYTES,
                reason_bytes: 200,
            },
        )?;
        self.frame_commands = self
            .frame_commands
            .checked_add(commands.len())
            .filter(|n| *n <= MAX_COMMANDS)
            .ok_or_else(|| AuthorityError::fault("step command count"))?;
        for c in &commands {
            let size = match c {
                Command::Send { bytes, .. } => bytes.len(),
                Command::Disconnect { reason, .. } => reason.len(),
                _ => 0,
            };
            self.frame_bytes = self
                .frame_bytes
                .checked_add(size)
                .filter(|n| *n <= BATCH_BYTES)
                .ok_or_else(|| AuthorityError::fault("step command bytes"))?;
        }
        Ok(commands)
    }
    fn event(&mut self, time: Time, event: Event) -> Result<Vec<Command>, AuthorityError> {
        let control = if let Event::Control(bytes) = &event {
            if bytes.len() > CONFIG_BYTES {
                return Err(AuthorityError::fault("control bounds"));
            }
            Some(
                options(CONFIG_BYTES)
                    .deserialize::<Control>(bytes)
                    .map_err(|_| AuthorityError::fault("control encoding"))?,
            )
        } else {
            None
        };
        if let Some(Control::SecurityTime {
            now_ms,
            revalidate_fence,
        }) = &control
        {
            self.order.on_event(time)?;
            if self.in_frame || self.security_tick == Some(time.tick) {
                return Err(AuthorityError::fault("security sample order"));
            }
            if let Some(fence) = revalidate_fence {
                self.host.migration_revalidate_security(*fence, *now_ms)
            } else if self.host.migration_security_ms.is_none()
                && *now_ms == time.elapsed_us / 1000
                && *now_ms >= self.host.security_now()
                && now_ms.checked_add(crate::presence::FREEZE_MAX_MS).is_some()
            {
                // Preserve the native encoding when both clocks coincide.
                Ok(())
            } else {
                self.host.migration_set_security_time(*now_ms)
            }
            .map_err(|_| AuthorityError::fault("security sample"))?;
            self.security_tick = Some(time.tick);
        }
        self.order.on_event(time)?;
        if self.security_tick != Some(time.tick) {
            return Err(AuthorityError::fault("missing security sample"));
        }
        // Native owner controls run between frames; queued network inputs
        // follow the early-countdown check in begin_update.
        if !matches!(&event, Event::Control(_)) {
            self.begin(time)?;
        }
        let mut leaving = None;
        match event {
            Event::Joined(p) => {
                if self.members.len() >= MAX_CONNECTIONS
                    || self.members.contains_key(&p.id.0)
                    || self.next_peer == u32::MAX
                    || p.metadata.len() > INFO_BYTES
                {
                    return Err(AuthorityError::fault("admitted membership bounds"));
                }
                let info: PeerInfo = options(INFO_BYTES)
                    .deserialize(&p.metadata)
                    .map_err(|_| AuthorityError::fault("peer metadata"))?;
                let persona =
                    verified_persona(&AuthorityConfig::parse(&self.config)?, p.identity, &info)?;
                let logical = self.next_peer;
                self.next_peer += 1;
                self.capture
                    .lock()
                    .unwrap()
                    .rtts
                    .insert(logical, info.rtt_ms);
                self.members.insert(
                    p.id.0,
                    Member {
                        player: p.id.0,
                        logical,
                        identity: p.identity,
                        info: info.clone(),
                    },
                );
                self.host.on_net(HostNetEvent::Joined {
                    peer: logical,
                    path: info.path,
                    persona,
                    // `path` is what the peer said; nothing here proves it is close by.
                    nearby: false,
                });
            }
            Event::Left { player, .. } => {
                let peer = self.logical(player.0)?;
                self.host.on_net(HostNetEvent::Left { peer });
                leaving = Some((player.0, peer));
            }
            Event::Message {
                player,
                delivery,
                bytes,
            } => {
                if bytes.len() > MESSAGE_BYTES {
                    return Err(AuthorityError::fault("input transport bounds"));
                }
                let peer = self.logical(player.0)?;
                self.host.on_net(match delivery {
                    Delivery::Reliable => HostNetEvent::Reliable { peer, bytes },
                    Delivery::Lossy => HostNetEvent::Lossy { peer, bytes },
                });
            }
            Event::Control(_) => match control.unwrap() {
                Control::SecurityTime { .. } => {}
                Control::Start => {
                    let _ = self.host.start(time.elapsed_us / 1000);
                }
                Control::ToLobby => {
                    self.host.to_lobby();
                }
                Control::EndEarly => {
                    self.host.end_early(time.elapsed_us / 1000);
                }
                Control::Kick(id) => {
                    if let Some(peer) = self.members.get(&id).map(|m| m.logical) {
                        if let Some(slot) = self.host.peer_slot.get(&peer).copied() {
                            self.host.kick(slot);
                        }
                    }
                }
                Control::Accept(id) => {
                    if let Some(peer) = self.members.get(&id).map(|m| m.logical) {
                        self.host.accept_pending(peer);
                    }
                }
                Control::PeerRtt { player, rtt_ms } => {
                    if let Some(m) = self.members.get_mut(&player) {
                        m.info.rtt_ms = rtt_ms;
                        self.capture.lock().unwrap().rtts.insert(m.logical, rtt_ms);
                    }
                }
            },
        }
        let commands = self.drain()?;
        if let Some((id, p)) = leaving {
            self.members.remove(&id);
            self.capture.lock().unwrap().rtts.remove(&p);
        }
        Ok(commands)
    }
    fn failed(&self) {
        self.order.fault();
        self.capture.lock().unwrap().effects.clear();
    }
    fn encode_checkpoint(&self) -> Result<Vec<u8>, AuthorityError> {
        let completed_tick = self.order.checkpoint_tick()?;
        if !self.capture.lock().unwrap().effects.is_empty() {
            return Err(AuthorityError::fault("unpublished initial effects"));
        }
        let (binding, game) = checkpoint::checkpoint(&self.host)
            .map_err(|_| AuthorityError::fault("game checkpoint"))?;
        let image = Image {
            schema: 1,
            seed: self.seed,
            completed_tick,
            next_peer: self.next_peer,
            config: self.config.clone(),
            members: self.members.values().cloned().collect(),
            pending: self
                .host
                .pending
                .iter()
                .map(|(k, v)| (*k, v.clone()))
                .collect(),
            binding,
            game,
        };
        if options(MAX_CHECKPOINT_BYTES)
            .serialized_size(&image)
            .map_err(|_| AuthorityError::fault("checkpoint size"))?
            .checked_add(MAGIC.len() as u64)
            .is_none_or(|n| n > MAX_CHECKPOINT_BYTES as u64)
        {
            return Err(AuthorityError::fault("checkpoint bounds"));
        }
        let mut bytes = MAGIC.to_vec();
        bytes.extend(
            options(MAX_CHECKPOINT_BYTES)
                .serialize(&image)
                .map_err(|_| AuthorityError::fault("checkpoint encoding"))?,
        );
        Ok(bytes)
    }
}
impl Authority for TwangAuthority {
    fn init(config: &[u8], seed: u64) -> Result<Self, AuthorityError> {
        let parsed = AuthorityConfig::parse(config)?;
        let capture = Arc::new(Mutex::new(Capture::default()));
        Ok(Self {
            host: parsed.host(seed, Box::new(CaptureLink(capture.clone()))),
            capture,
            order: StepOrder::new(parsed.tick_hz)?,
            config: config.to_vec(),
            seed,
            members: BTreeMap::new(),
            next_peer: 1,
            in_frame: false,
            security_tick: None,
            frame_commands: 0,
            frame_bytes: 0,
        })
    }
    fn on_event(&mut self, time: Time, event: Event) -> Result<Vec<Command>, AuthorityError> {
        let r = self.event(time, event);
        if r.is_err() {
            self.failed();
        }
        r
    }
    fn tick(&mut self, time: Time) -> Result<Vec<Command>, AuthorityError> {
        let r = (|| {
            self.begin(time)?;
            self.host.finish_update();
            let commands = self.drain()?;
            self.order.finish_tick(time)?;
            self.in_frame = false;
            self.frame_commands = 0;
            self.frame_bytes = 0;
            Ok(commands)
        })();
        if r.is_err() {
            self.failed();
        }
        r
    }
    fn checkpoint(&self) -> Result<Vec<u8>, AuthorityError> {
        let r = self.encode_checkpoint();
        if r.is_err() {
            self.failed();
        }
        r
    }
    fn restore(config: &[u8], bytes: &[u8]) -> Result<Self, AuthorityError> {
        let parsed = AuthorityConfig::parse(config)?;
        if bytes.len() > MAX_CHECKPOINT_BYTES || !bytes.starts_with(MAGIC) {
            return Err(bad(ErrorCode::InvalidCheckpoint, "checkpoint bounds/magic"));
        }
        let image: Image = options(MAX_CHECKPOINT_BYTES)
            .deserialize(&bytes[MAGIC.len()..])
            .map_err(|_| bad(ErrorCode::InvalidCheckpoint, "checkpoint encoding"))?;
        if image.schema != 1 {
            return Err(bad(ErrorCode::UnsupportedVersion, "checkpoint schema"));
        }
        if image.config != config || image.next_peer == 0 {
            return Err(bad(ErrorCode::InvalidCheckpoint, "config/counter binding"));
        }
        let capture = Arc::new(Mutex::new(Capture::default()));
        let mut host = checkpoint::restore_with_services(
            &image.game,
            &image.binding,
            Box::new(CaptureLink(capture.clone())),
            parsed.require_persona.then(PersonaCheck::verified_by_shell),
            public_presence(parsed.presence_key),
        )
        .map_err(|_| bad(ErrorCode::InvalidCheckpoint, "game checkpoint"))?;
        let expected_time = Time::at_tick(image.completed_tick, parsed.tick_hz)
            .map_err(|_| bad(ErrorCode::InvalidCheckpoint, "checkpoint time"))?;
        let expected = parsed.host(image.seed, checkpoint::null_host());
        if host.cfg.seed != Some(image.seed)
            || host.cfg.host_pubkey.is_some()
            || host.controller_pubkey != parsed.presence_key
            || host.authority_pubkey.is_some()
            || host.now != expected_time.elapsed_us / 1000
            || checkpoint::binding(&expected)
                .map_err(|_| bad(ErrorCode::InvalidCheckpoint, "config binding"))?
                != image.binding
        {
            return Err(bad(
                ErrorCode::InvalidCheckpoint,
                "seed/config/time binding",
            ));
        }
        host.cfg.auto_rematch = parsed.auto_rematch;
        let mut members = BTreeMap::new();
        let mut peers = BTreeSet::new();
        for m in image.members {
            if m.logical == 0
                || m.logical >= image.next_peer
                || !peers.insert(m.logical)
                || members.contains_key(&m.player)
            {
                return Err(bad(ErrorCode::InvalidCheckpoint, "membership map"));
            }
            verified_persona(&parsed, m.identity, &m.info)
                .map_err(|_| bad(ErrorCode::InvalidCheckpoint, "verified member metadata"))?;
            capture
                .lock()
                .unwrap()
                .rtts
                .insert(m.logical, m.info.rtt_ms);
            members.insert(m.player, m);
        }
        for (peer, pending) in image.pending {
            let member = members
                .values()
                .find(|m| m.logical == peer)
                .ok_or_else(|| bad(ErrorCode::InvalidCheckpoint, "pending member"))?;
            if pending.path != member.info.path
                || pending.needs_accept != (pending.path == LinkPath::Bluetooth)
                || (pending.accepted && !pending.needs_accept)
                || pending.since > host.security_now()
                || pending
                    .hello
                    .as_ref()
                    .is_some_and(|h| h.at > host.security_now() || h.nonce_at > host.security_now())
                || host.peer_slot.contains_key(&peer)
                || host.pending.insert(peer, pending).is_some()
            {
                return Err(bad(ErrorCode::InvalidCheckpoint, "pending binding"));
            }
        }
        for p in host.players.values() {
            let peer = p
                .peer
                .ok_or_else(|| bad(ErrorCode::InvalidCheckpoint, "dedicated seat route"))?;
            let member = members
                .values()
                .find(|m| m.logical == peer)
                .ok_or_else(|| bad(ErrorCode::InvalidCheckpoint, "game member"))?;
            if p.persona
                != verified_persona(&parsed, member.identity, &member.info)
                    .map_err(|_| bad(ErrorCode::InvalidCheckpoint, "member persona"))?
                || p.bot != (member.info.path == LinkPath::Bot)
                || p.link != super::link_kind(member.info.path)
            {
                return Err(bad(ErrorCode::InvalidCheckpoint, "seat metadata binding"));
            }
        }
        for (peer, p) in &host.pending {
            let member = members
                .values()
                .find(|m| m.logical == *peer)
                .expect("validated pending member");
            if p.persona
                != verified_persona(&parsed, member.identity, &member.info)
                    .map_err(|_| bad(ErrorCode::InvalidCheckpoint, "pending persona"))?
            {
                return Err(bad(ErrorCode::InvalidCheckpoint, "pending persona binding"));
            }
        }
        let authority = Self {
            host,
            capture,
            order: StepOrder::after_tick(parsed.tick_hz, image.completed_tick)?,
            config: config.to_vec(),
            seed: image.seed,
            members,
            next_peer: image.next_peer,
            in_frame: false,
            security_tick: None,
            frame_commands: 0,
            frame_bytes: 0,
        };
        if authority.checkpoint()?.as_slice() != bytes {
            return Err(bad(ErrorCode::InvalidCheckpoint, "noncanonical checkpoint"));
        }
        Ok(authority)
    }
    fn state_hash(&self) -> Result<[u8; 32], AuthorityError> {
        checkpoint_hash(&self.checkpoint()?)
    }
}

#[cfg(all(test, feature = "native"))]
#[allow(dead_code)]
#[path = "../examples/authority_baseline.rs"]
mod baseline;

#[cfg(all(test, feature = "native"))]
mod tests {
    use super::*;
    use baseline::legacy::{self, Effect};
    use fray_session::authority::Player;
    fn config() -> Vec<u8> {
        let native = legacy::config();
        AuthorityConfig {
            room_name: native.room_name,
            tunables: native.tunables,
            initial_balls: native.initial_balls,
            first_ball_to: native.first_ball_to,
            auto_rematch: native.auto_rematch,
            presence_key: Some(legacy::public_key(3)),
            require_persona: true,
            tick_hz: 100,
        }
        .to_bytes()
        .unwrap()
    }
    fn event(native: &HostNetEvent) -> Event {
        match native {
            HostNetEvent::Joined {
                peer,
                path,
                persona,
                ..
            } => Event::Joined(Player {
                id: PlayerId(*peer as u64),
                identity: persona.as_ref().map(|p| p.pubkey),
                metadata: PeerInfo {
                    path: *path,
                    rtt_ms: Some(12),
                    attestation: persona
                        .as_ref()
                        .and_then(|p| p.attestation.as_ref())
                        .map(|s| s.as_bytes().to_vec())
                        .unwrap_or_default(),
                    inbox_relays: persona
                        .as_ref()
                        .map(|p| p.inbox_relays.clone())
                        .unwrap_or_default(),
                }
                .to_bytes()
                .unwrap(),
            }),
            HostNetEvent::Left { peer } => Event::Left {
                player: PlayerId(*peer as u64),
                reason: "left".into(),
            },
            HostNetEvent::Reliable { peer, bytes } => Event::Message {
                player: PlayerId(*peer as u64),
                delivery: Delivery::Reliable,
                bytes: bytes.clone(),
            },
            HostNetEvent::Lossy { peer, bytes } => Event::Message {
                player: PlayerId(*peer as u64),
                delivery: Delivery::Lossy,
                bytes: bytes.clone(),
            },
        }
    }
    fn effects(commands: Vec<Command>) -> Vec<Effect> {
        commands
            .into_iter()
            .map(|c| match c {
                Command::Send {
                    target: Target::Player(id),
                    delivery: Delivery::Reliable,
                    bytes,
                } => Effect::Reliable(id.0 as u32, bytes),
                Command::Send {
                    target: Target::Player(id),
                    delivery: Delivery::Lossy,
                    bytes,
                } => Effect::Lossy(id.0 as u32, bytes),
                Command::Disconnect { player, reason } => {
                    Effect::Disconnect(player.0 as u32, reason)
                }
                Command::SetOpen(open) => Effect::Open(open),
                _ => panic!("unexpected native effect"),
            })
            .collect()
    }
    fn step(authority: &mut TwangAuthority, step: &legacy::Step) -> Vec<Command> {
        let t = Time::at_tick(step.tick, 100).unwrap();
        let mut commands = authority
            .on_event(
                t,
                Event::Control(
                    Control::SecurityTime {
                        now_ms: step.tick * 10,
                        revalidate_fence: None,
                    }
                    .to_bytes()
                    .unwrap(),
                ),
            )
            .unwrap();
        if step.to_lobby {
            commands.extend(
                authority
                    .on_event(t, Event::Control(Control::ToLobby.to_bytes().unwrap()))
                    .unwrap(),
            );
        }
        for ev in &step.events {
            // The fixture records raw transport packets. The trusted runner
            // stops routing a connection after its ordered Left; native host
            // code also ignores these delayed packets for a departed peer.
            if matches!(ev, HostNetEvent::Reliable {peer,..} | HostNetEvent::Lossy {peer,..}
                if !authority.members.contains_key(&(*peer as u64)))
            {
                continue;
            }
            commands.extend(authority.on_event(t, event(ev)).unwrap());
        }
        commands.extend(authority.tick(t).unwrap());
        commands
    }
    #[test]
    fn native_fixture_and_fresh_restores_match_every_effect_and_complete_game_image() {
        let config = config();
        let mut live = TwangAuthority::init(&config, 41).unwrap();
        let mut restored = Vec::new();
        legacy::run(
            |row, _| {
                let commands = step(&mut live, row);
                assert_eq!(
                    effects(commands.clone()),
                    row.effects,
                    "effects at {}",
                    row.tick
                );
                assert_eq!(
                    checkpoint::checkpoint(&live.host).unwrap().1,
                    row.image,
                    "native image at {}",
                    row.tick
                );
                let bytes = live.checkpoint().unwrap();
                let hash = live.state_hash().unwrap();
                for copy in &mut restored {
                    assert_eq!(
                        step(copy, row),
                        commands,
                        "restored effects at {}",
                        row.tick
                    );
                    assert_eq!(
                        copy.checkpoint().unwrap(),
                        bytes,
                        "restored image at {}",
                        row.tick
                    );
                    assert_eq!(copy.state_hash().unwrap(), hash);
                }
                if [1, 2, 350, 450, 600, 1000, 1800, 2300].contains(&row.tick) {
                    restored.push(TwangAuthority::restore(&config, &bytes).unwrap());
                }
            },
            false,
        );
        assert_eq!(restored.len(), 8);
    }
    #[test]
    fn paused_security_expiry_matches_native_without_advancing_game_time() {
        let config = config();
        let mut a = TwangAuthority::init(&config, 41).unwrap();
        let t = Time::at_tick(1, 100).unwrap();
        a.on_event(
            t,
            Event::Control(
                Control::SecurityTime {
                    now_ms: 10,
                    revalidate_fence: None,
                }
                .to_bytes()
                .unwrap(),
            ),
        )
        .unwrap();
        a.on_event(
            t,
            event(&HostNetEvent::Joined {
                peer: 1,
                path: LinkPath::Direct,
                persona: Some(PeerPersona {
                    pubkey: legacy::public_key(1),
                    attestation: Some("synthetic fixture".into()),
                    inbox_relays: vec![],
                }),
                nearby: false,
            }),
        )
        .unwrap();
        a.tick(t).unwrap();
        let wire = Arc::new(Mutex::new(Capture::default()));
        let mut native = checkpoint::restore_with_services(
            &checkpoint::checkpoint(&a.host).unwrap().1,
            &checkpoint::binding(&a.host).unwrap(),
            Box::new(CaptureLink(wire.clone())),
            Some(PersonaCheck::verified_by_shell()),
            public_presence(Some(legacy::public_key(3))),
        )
        .unwrap();
        native.pending = a.host.pending.clone();
        native.migration_set_security_time(60_010).unwrap();
        native.update(20);
        let t = Time::at_tick(2, 100).unwrap();
        let mut commands = a
            .on_event(
                t,
                Event::Control(
                    Control::SecurityTime {
                        now_ms: 60_010,
                        revalidate_fence: None,
                    }
                    .to_bytes()
                    .unwrap(),
                ),
            )
            .unwrap();
        commands.extend(a.tick(t).unwrap());
        assert!(commands
            .iter()
            .any(|c| matches!(c, Command::Disconnect { .. })));
        assert_eq!(
            checkpoint::checkpoint(&a.host).unwrap().1,
            checkpoint::checkpoint(&native).unwrap().1
        );
        assert_eq!(a.host.now, 20);
        assert!(a.host.pending.is_empty());
        assert_eq!(
            TwangAuthority::restore(&config, &a.checkpoint().unwrap())
                .unwrap()
                .checkpoint()
                .unwrap(),
            a.checkpoint().unwrap()
        );
    }
    #[test]
    fn frozen_security_revalidation_expires_old_proofs_and_restores_fresh_presence() {
        let c = config();
        let mut a = TwangAuthority::init(&c, 41).unwrap();
        for tick in 1..=2 {
            let t = Time::at_tick(tick, 100).unwrap();
            a.on_event(
                t,
                Event::Control(
                    Control::SecurityTime {
                        now_ms: tick * 10,
                        revalidate_fence: None,
                    }
                    .to_bytes()
                    .unwrap(),
                ),
            )
            .unwrap();
            for peer in 1..=2 {
                if tick == 1 {
                    a.on_event(
                        t,
                        event(&HostNetEvent::Joined {
                            peer,
                            path: LinkPath::Direct,
                            persona: Some(PeerPersona {
                                pubkey: legacy::public_key(peer as u8),
                                attestation: Some("synthetic fixture".into()),
                                inbox_relays: vec![],
                            }),
                            nearby: false,
                        }),
                    )
                    .unwrap();
                    a.on_event(
                        t,
                        event(&HostNetEvent::Reliable {
                            peer,
                            bytes: crate::proto::encode(&crate::proto::ToHost::Hello {
                                name: format!("Seat {peer}"),
                                style: crate::Style::palette(peer as u8),
                                nonce: [peer as u8; 32],
                            })
                            .unwrap(),
                        }),
                    )
                    .unwrap();
                } else {
                    let ep = a.host.epoch.as_ref().unwrap();
                    let bytes = crate::proto::encode(&crate::proto::ToHost::Presence {
                        epoch_id: ep.id,
                        sig: legacy::sign(peer as u8, &ep.digest),
                    })
                    .unwrap();
                    a.on_event(t, event(&HostNetEvent::Reliable { peer, bytes }))
                        .unwrap();
                }
            }
            a.tick(t).unwrap();
        }
        assert_eq!(a.host.epoch.as_ref().unwrap().sigs.len(), 2);
        assert!(a.host.presence.as_ref().unwrap().signer.is_none());
        assert!(a
            .host
            .cfg
            .require_persona
            .as_ref()
            .unwrap()
            .verifier
            .is_none());
        let old_epoch = a.host.epoch.as_ref().unwrap().id;
        let old_digest = a.host.epoch.as_ref().unwrap().digest;
        let wire = Arc::new(Mutex::new(Capture {
            rtts: a.capture.lock().unwrap().rtts.clone(),
            ..Capture::default()
        }));
        let mut native = checkpoint::restore_with_services(
            &checkpoint::checkpoint(&a.host).unwrap().1,
            &checkpoint::binding(&a.host).unwrap(),
            Box::new(CaptureLink(wire.clone())),
            legacy::config().require_persona,
            Some(HostPresence {
                pubkey: legacy::public_key(3),
                signer: Some(legacy::signer()),
            }),
        )
        .unwrap();
        let mut restored: Option<TwangAuthority> = None;
        for tick in 3..=6 {
            let t = Time::at_tick(tick, 100).unwrap();
            let now_ms = 60_020 + (tick - 3) * 500;
            let fence = (tick == 3).then_some([9; 32]);
            if let Some(fence) = fence {
                native.migration_revalidate_security(fence, now_ms).unwrap();
            } else {
                native.migration_set_security_time(now_ms).unwrap();
            }
            let control = Event::Control(
                Control::SecurityTime {
                    now_ms,
                    revalidate_fence: fence,
                }
                .to_bytes()
                .unwrap(),
            );
            let mut commands = a.on_event(t, control.clone()).unwrap();
            let mut copied = restored
                .as_mut()
                .map(|r| r.on_event(t, control).unwrap())
                .unwrap_or_default();
            native.begin_update(t.elapsed_us / 1000);
            for peer in 1..=2 {
                let message = match tick {
                    4 => Some(crate::proto::ToHost::Presence {
                        epoch_id: old_epoch,
                        sig: legacy::sign(peer as u8, &old_digest),
                    }),
                    5 => Some(crate::proto::ToHost::Fresh {
                        nonce: [peer as u8 + 10; 32],
                    }),
                    6 => {
                        let ep = a.host.epoch.as_ref().unwrap();
                        Some(crate::proto::ToHost::Presence {
                            epoch_id: ep.id,
                            sig: legacy::sign(peer as u8, &ep.digest),
                        })
                    }
                    _ => None,
                };
                if let Some(message) = message {
                    let raw = HostNetEvent::Reliable {
                        peer,
                        bytes: crate::proto::encode(&message).unwrap(),
                    };
                    native.on_net(raw.clone());
                    commands.extend(a.on_event(t, event(&raw)).unwrap());
                    if let Some(r) = &mut restored {
                        copied.extend(r.on_event(t, event(&raw)).unwrap());
                    }
                }
            }
            native.finish_update();
            commands.extend(a.tick(t).unwrap());
            if let Some(r) = &mut restored {
                copied.extend(r.tick(t).unwrap());
                assert_eq!(copied, commands);
                assert_eq!(r.checkpoint().unwrap(), a.checkpoint().unwrap());
            }
            let native_effects = std::mem::take(&mut wire.lock().unwrap().effects)
                .into_iter()
                .map(|e| match e {
                    super::Effect::Send(p, Delivery::Reliable, b) => Effect::Reliable(p, b),
                    super::Effect::Send(p, Delivery::Lossy, b) => Effect::Lossy(p, b),
                    super::Effect::Disconnect(p, r) => Effect::Disconnect(p, r.into()),
                    super::Effect::Open(v) => Effect::Open(v),
                    super::Effect::Shutdown => Effect::Shutdown,
                })
                .collect::<Vec<_>>();
            assert_eq!(effects(commands), native_effects);
            assert_eq!(
                checkpoint::checkpoint(&a.host).unwrap().1,
                checkpoint::checkpoint(&native).unwrap().1
            );
            assert_eq!(a.host.now, tick * 10);
            assert_eq!(a.host.counters.bad_input, 0);
            if tick == 3 || tick == 4 {
                assert!(a.host.epoch.is_none());
                assert_eq!(a.host.migration_fresh_required.len(), 2);
            }
            if tick == 6 {
                assert!(a.host.migration_fresh_required.is_empty());
                assert_eq!(a.host.epoch.as_ref().unwrap().sigs.len(), 2);
                assert!(a.host.epoch.as_ref().unwrap().id > old_epoch);
            }
            restored = Some(TwangAuthority::restore(&c, &a.checkpoint().unwrap()).unwrap());
        }
    }
}

#[cfg(all(test, feature = "native"))]
mod review_regressions {
    use super::baseline::legacy;
    use super::*;
    use fray_session::authority::Player;
    fn config() -> Vec<u8> {
        let n = legacy::config();
        AuthorityConfig {
            room_name: n.room_name,
            tunables: n.tunables,
            initial_balls: n.initial_balls,
            first_ball_to: n.first_ball_to,
            auto_rematch: n.auto_rematch,
            presence_key: Some(legacy::public_key(3)),
            require_persona: true,
            tick_hz: 100,
        }
        .to_bytes()
        .unwrap()
    }
    fn clock(a: &mut TwangAuthority, tick: u64) -> Vec<Command> {
        a.on_event(
            Time::at_tick(tick, 100).unwrap(),
            Event::Control(
                Control::SecurityTime {
                    now_ms: tick * 10,
                    revalidate_fence: None,
                }
                .to_bytes()
                .unwrap(),
            ),
        )
        .unwrap()
    }
    fn joined(id: u64) -> Event {
        joined_via(id, LinkPath::Direct)
    }
    fn joined_via(id: u64, path: LinkPath) -> Event {
        Event::Joined(Player {
            id: PlayerId(id),
            identity: Some(legacy::public_key(id as u8)),
            metadata: PeerInfo {
                path,
                rtt_ms: Some(12),
                attestation: b"synthetic fixture".to_vec(),
                inbox_relays: vec![],
            }
            .to_bytes()
            .unwrap(),
        })
    }
    fn send(a: &mut TwangAuthority, tick: u64, id: u64, msg: crate::proto::ToHost) {
        a.on_event(
            Time::at_tick(tick, 100).unwrap(),
            Event::Message {
                player: PlayerId(id),
                delivery: Delivery::Reliable,
                bytes: crate::proto::encode(&msg).unwrap(),
            },
        )
        .unwrap();
    }
    #[test]
    fn kick_at_the_countdown_deadline_runs_before_native_frame_housekeeping() {
        let c = config();
        let mut a = TwangAuthority::init(&c, 41).unwrap();
        for tick in 1..=300 {
            clock(&mut a, tick);
            for id in 1..=2 {
                if tick == 1 {
                    a.on_event(Time::at_tick(tick, 100).unwrap(), joined(id))
                        .unwrap();
                    send(
                        &mut a,
                        tick,
                        id,
                        crate::proto::ToHost::Hello {
                            name: format!("Seat {id}"),
                            style: crate::Style::palette(id as u8),
                            nonce: [id as u8; 32],
                        },
                    );
                    send(&mut a, tick, id, crate::proto::ToHost::Ready(true));
                }
                if tick % 50 == 0 {
                    send(&mut a, tick, id, crate::proto::ToHost::StillReady);
                }
            }
            a.tick(Time::at_tick(tick, 100).unwrap()).unwrap();
        }
        assert_eq!(a.host.rematch_at, Some(3010));
        let wire = Arc::new(Mutex::new(Capture {
            rtts: a.capture.lock().unwrap().rtts.clone(),
            ..Capture::default()
        }));
        let native_cfg = legacy::config();
        let mut native = checkpoint::restore_with_services(
            &checkpoint::checkpoint(&a.host).unwrap().1,
            &checkpoint::binding(&a.host).unwrap(),
            Box::new(CaptureLink(wire.clone())),
            native_cfg.require_persona,
            Some(HostPresence {
                pubkey: legacy::public_key(3),
                signer: Some(legacy::signer()),
            }),
        )
        .unwrap();
        let victim = native.peer_slot[&1];
        assert!(native.kick(victim));
        native.update(3010);
        let mut commands = clock(&mut a, 301);
        commands.extend(
            a.on_event(
                Time::at_tick(301, 100).unwrap(),
                Event::Control(Control::Kick(1).to_bytes().unwrap()),
            )
            .unwrap(),
        );
        commands.extend(a.tick(Time::at_tick(301, 100).unwrap()).unwrap());
        let native_effects = std::mem::take(&mut wire.lock().unwrap().effects)
            .into_iter()
            .map(|e| match e {
                Effect::Send(p, Delivery::Reliable, b) => legacy::Effect::Reliable(p, b),
                Effect::Send(p, Delivery::Lossy, b) => legacy::Effect::Lossy(p, b),
                Effect::Disconnect(p, r) => legacy::Effect::Disconnect(p, r.into()),
                Effect::Open(v) => legacy::Effect::Open(v),
                Effect::Shutdown => legacy::Effect::Shutdown,
            })
            .collect::<Vec<_>>();
        let actual = commands
            .into_iter()
            .map(|c| match c {
                Command::Send {
                    target: Target::Player(p),
                    delivery: Delivery::Reliable,
                    bytes,
                } => legacy::Effect::Reliable(p.0 as u32, bytes),
                Command::Send {
                    target: Target::Player(p),
                    delivery: Delivery::Lossy,
                    bytes,
                } => legacy::Effect::Lossy(p.0 as u32, bytes),
                Command::Disconnect { player, reason } => {
                    legacy::Effect::Disconnect(player.0 as u32, reason)
                }
                Command::SetOpen(v) => legacy::Effect::Open(v),
                _ => panic!("unexpected output"),
            })
            .collect::<Vec<_>>();
        assert_eq!(actual, native_effects);
        assert_eq!(a.host.phase, super::super::HostPhase::Lobby);
        assert_eq!(
            checkpoint::checkpoint(&a.host).unwrap().1,
            checkpoint::checkpoint(&native).unwrap().1
        );
    }
    fn hello(id: u64) -> crate::proto::ToHost {
        crate::proto::ToHost::Hello {
            name: format!("Guest {id}"),
            style: crate::Style::palette(id as u8),
            nonce: [id as u8; 32],
        }
    }

    #[test]
    fn a_relayed_seat_and_a_held_bluetooth_hello_survive_a_restore() {
        use crate::proto::LinkKind;
        let c = config();
        let t = Time::at_tick(1, 100).unwrap();
        for held in [false, true] {
            let mut a = TwangAuthority::init(&c, 41).unwrap();
            clock(&mut a, 1);
            if held {
                a.on_event(t, joined_via(2, LinkPath::Bluetooth)).unwrap();
                send(&mut a, 1, 2, hello(2));
            }
            a.on_event(t, joined_via(1, LinkPath::Relayed)).unwrap();
            send(&mut a, 1, 1, hello(1));
            a.tick(t).unwrap();
            let bytes = a.checkpoint().unwrap();
            let mut restored = TwangAuthority::restore(&c, &bytes).unwrap();
            assert_eq!(restored.checkpoint().unwrap(), bytes, "the same image again");
            let links = |a: &TwangAuthority| a.host.lobby().players.iter().map(|p| p.link).collect::<Vec<_>>();
            assert_eq!(links(&restored), [LinkKind::Relayed]);
            assert_eq!(restored.host.pending.len(), usize::from(held));
            if held {
                // The held Hello is still good: the host's Accept seats the joiner.
                let pending = &restored.host.lobby().pending[0];
                assert!(pending.link == LinkKind::Bluetooth && pending.awaiting_accept);
                clock(&mut restored, 2);
                let t = Time::at_tick(2, 100).unwrap();
                restored.on_event(t, Event::Control(Control::Accept(2).to_bytes().unwrap())).unwrap();
                restored.tick(t).unwrap();
                assert!(restored.host.pending.is_empty());
                assert_eq!(links(&restored), [LinkKind::Relayed, LinkKind::Bluetooth]);
            }
        }
    }

    /// A match saved by an app on an older protocol is refused, not misread.
    #[test]
    fn a_checkpoint_from_an_older_protocol_is_refused() {
        let c = config();
        let mut a = TwangAuthority::init(&c, 41).unwrap();
        let t = Time::at_tick(1, 100).unwrap();
        clock(&mut a, 1);
        a.on_event(t, joined(1)).unwrap();
        send(&mut a, 1, 1, hello(1));
        a.tick(t).unwrap();
        let bytes = a.checkpoint().unwrap();
        let with_protocol = |v: u8| {
            let mut image: Image = options(MAX_CHECKPOINT_BYTES).deserialize(&bytes[MAGIC.len()..]).unwrap();
            // The game image is its magic, a four-byte schema, then the protocol.
            let at = checkpoint::MAGIC.len() + 4;
            assert_eq!(image.game[at], crate::proto::PROTO_VERSION);
            image.game[at] = v;
            let mut out = MAGIC.to_vec();
            out.extend(options(MAX_CHECKPOINT_BYTES).serialize(&image).unwrap());
            out
        };
        assert!(TwangAuthority::restore(&c, &with_protocol(crate::proto::PROTO_VERSION)).is_ok());
        let Err(refused) = TwangAuthority::restore(&c, &with_protocol(14)) else { panic!("a v14 checkpoint was restored") };
        assert_eq!(refused.code, ErrorCode::InvalidCheckpoint);
    }

    #[test]
    fn canonical_pending_metadata_cannot_bypass_join_invariants() {
        let c = config();
        let mut a = TwangAuthority::init(&c, 41).unwrap();
        clock(&mut a, 1);
        a.on_event(Time::at_tick(1, 100).unwrap(), joined(1))
            .unwrap();
        a.tick(Time::at_tick(1, 100).unwrap()).unwrap();
        let bytes = a.checkpoint().unwrap();
        for defect in 0..5 {
            let mut image: Image = options(MAX_CHECKPOINT_BYTES)
                .deserialize(&bytes[MAGIC.len()..])
                .unwrap();
            match defect {
                0 => {
                    image.members[0].identity = None;
                    image.members[0].info.attestation.clear();
                    image.pending[0].1.persona = None;
                }
                1 => {
                    image.members[0].identity = Some(legacy::public_key(3));
                    image.pending[0].1.persona.as_mut().unwrap().pubkey = legacy::public_key(3);
                }
                2 => {
                    image.pending[0].1.path = LinkPath::Bluetooth;
                    image.pending[0].1.needs_accept = true;
                }
                3 => {
                    image.pending[0].1.since = 11;
                }
                4 => {
                    image.pending[0].1.accepted = true;
                }
                _ => unreachable!(),
            }
            let mut changed = MAGIC.to_vec();
            changed.extend(options(MAX_CHECKPOINT_BYTES).serialize(&image).unwrap());
            assert!(
                TwangAuthority::restore(&c, &changed).is_err(),
                "defect {defect}"
            );
        }
    }
}
