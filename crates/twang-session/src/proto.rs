//! The match wire protocol: serde enums, bincode, a leading protocol-version
//! byte, and a hard 1 KiB cap on every message (reliable and lossy).

use serde::{Deserialize, Serialize};
use crate::style::Style;
use twang_core::{BallEntry, BallId, Exit, FieldSnapshot, Mode, Slot, Tunables, Vec2};

/// First byte of every message. v2: `LobbyView::pending`. v3: per-seat
/// personas (`ToClient::Persona`, `LobbyView::host_slot`), the `Unverified`
/// refusal and `ToClient::ToLobby`. v4: seat presence (`ToHost::Hello::nonce`,
/// `ToHost::Presence`, `ToClient::Epoch`, `ToClient::SeatPresence`).
/// v5: `LinkKind::Bluetooth` and `PendingPlayer::awaiting_accept` (the host
/// accepts each Bluetooth joiner). v6: ball splits and fuses
/// (`ToHost::BallSplit`, `ToHost::BallFused`, `BallExit::family`).
/// v7: per-player handicap (`ToHost::SetHandicap`, `LobbyPlayer::handicap`,
/// `StartInfo::handicaps`, `PlayerResult::handicap`). v8: top-edge
/// lanes and wormholes (`Exit::Lane` / `Exit::Wormhole`, `BallExit` without
/// `entry_hint`, `BallEnter::lane`) and `Tunables` with the lane,
/// wormhole and split-spread settings. v9: `Exit::Lane` carries the sender's lane
/// `index` and `count` (so the host places the ball in the lane the sender cut,
/// not the one it would have cut itself). v10: `ToClient::Persona` carries the
/// seat's inbox relays (0-3 `wss://` URLs), on its first part, so every client
/// knows every seat's relays.
/// `EpochMember::info` carries a digest of the seat's name and relays, signed with the epoch.
/// v11: the rematch countdown (`ToClient::RematchCountdown` / `ToClient::RematchCancelled`);
/// the dimension hole replaces the
/// wildcard wormholes (`Exit::Dimension { window }` replaces `Exit::Wormhole`,
/// `BallEntry::hole` carries a copy's hole window and y, `Tunables` swaps its
/// `wormhole_*` settings for `well_*` and `hole_*` ones); bot seats
/// (`LobbyPlayer::bot`).
/// v12: the same countdown runs in the lobby (the match starts when everyone is ready,
/// or the host holds to force it):
/// clients take `RematchCountdown` / `RematchCancelled` and send `StillReady` there too.
/// Also v12: a player's look is a [`Style`] (two sRGB colours) in `ToHost::Hello`,
/// `LobbyPlayer` and `PlayerResult`, in place of a palette index.
/// v13: armed rooms carry player traffic on Fray player routes.
/// Also v13: the migration setup envelope, appended last in each direction
/// (`ToHost::Migration` / `ToClient::Migration`, a [`MigrationPart`] each).
/// Also v13, appended last without a bump: `ToClient::KeepPass` and `ToClient::Removed`
/// (a Keep's return pass and a polite remove); an older v13 app drops both as undecodable.
/// v14: a Bluetooth joiner gets the host's runtime key only in HostKey, after Accept
/// (`ToClient::HostKey`, appended last).
/// v15: `LinkKind::Relayed`, appended last (a player who came in through the host's relay).
/// v16: ordered ghost placement and destructible rock frames. No v15 fallback.
/// v17: asteroid chunks fly on from whatever broke the rock, each at its own slower speed
/// (at most half that of the fastest shot), and a rock frame gives each one's breaker
/// heading. No v16 fallback.
/// v18: a placed rock stands until it is broken. Its field tells the host when that happens
/// (`ToHost::RockBroken`), `PlayerState::rocks` counts a player's, and a rock frame carries
/// up to three from each. Rocks and splits keep a ball's speed, so `Tunables` loses
/// `bumper_gain`, `bumper_lifetime` and the `split_speed_jitter_*` pair.
pub const PROTO_VERSION: u8 = 18;
/// Largest encoded message, version byte included.
pub const MAX_MSG: usize = 1024;
/// Longest player name (characters).
pub const MAX_NAME_CHARS: usize = 12;
/// Longest persona attestation relayed per seat (bytes; decented-net's cap).
pub const MAX_ATTESTATION: usize = 2048;
/// Attestation bytes per `ToClient::Persona` message after the first (keeps it
/// under 1 KiB).
pub const PERSONA_CHUNK: usize = 900;
/// Attestation bytes in the first `ToClient::Persona` part when it also carries
/// the seat's inbox relays (up to 3 x 256 bytes), so it holds fewer. Without
/// relays the first part holds [`PERSONA_CHUNK`] like the rest.
pub const PERSONA_FIRST_CHUNK: usize = 160;
/// Most inbox relays per seat (decented-net's cap).
pub const MAX_INBOX_RELAYS: usize = 3;
/// Longest inbox relay URL (bytes; decented-net's cap).
pub const MAX_INBOX_RELAY_LEN: usize = 256;
/// Most `ToClient::Persona` parts per attestation.
pub const MAX_PERSONA_PARTS: u8 = (1 + (MAX_ATTESTATION - PERSONA_FIRST_CHUNK).div_ceil(PERSONA_CHUNK)) as u8;
/// Payload bytes per [`MigrationPart`] (keeps the message under 1 KiB).
pub const MIGRATION_CHUNK: usize = 900;
/// Most [`MigrationPart`]s per migration payload.
pub const MAX_MIGRATION_PARTS: u8 = 4;
/// Largest serialized migration payload: [`MAX_MIGRATION_PARTS`] full parts.
pub const MAX_MIGRATION_PAYLOAD: usize = MIGRATION_CHUNK * MAX_MIGRATION_PARTS as usize;
/// Pings a client sends per clock-sync round. Kept here, not in the native
/// client, so the host bounds its Pongs by it in every build.
pub const SYNC_PINGS: u32 = 5;
/// The pairing code in [`ToClientMigration::Offer`] (bytes, exactly).
pub const MIGRATION_CODE_LEN: usize = 6;
/// Longest listener address in a migration payload (bytes).
pub const MAX_MIGRATION_ADDR: usize = 64;
/// Longest reason in a migration payload (bytes).
pub const MAX_MIGRATION_REASON: usize = 200;

/// The inbox relays a host forwards for a seat in `ToClient::Persona` (and the
/// seat's `EpochMember::info` covers): the seat's own list, but only with
/// an attestation that fits ([`MAX_ATTESTATION`]) and only if it passes
/// [`inbox_relays_ok`]; otherwise none. A seat uses the same function on what
/// its own link sent.
pub fn forwarded_relays(attestation: Option<&str>, relays: &[String]) -> Vec<String> {
    let has_attestation = attestation.is_some_and(|a| !a.is_empty() && a.len() <= MAX_ATTESTATION);
    if has_attestation && inbox_relays_ok(relays) {
        relays.to_vec()
    } else {
        Vec::new()
    }
}

/// Whether a list of inbox relays may travel in a `ToClient::Persona`: at most
/// [`MAX_INBOX_RELAYS`], each a `wss://` URL with a host, no longer than
/// [`MAX_INBOX_RELAY_LEN`], with no whitespace, control characters or
/// credentials. A simpler check than decented-net's (no host-after-port or
/// IPv6 rules): the host sends only lists decented-net already validated, and
/// the app's book runs signet's own stricter `clean_inbox_relays` before it
/// stores anything. A client refuses anything this rejects.
pub fn inbox_relays_ok(list: &[String]) -> bool {
    list.len() <= MAX_INBOX_RELAYS
        && list.iter().all(|u| {
            u.len() <= MAX_INBOX_RELAY_LEN
                && !u.chars().any(|c| c.is_whitespace() || c.is_control())
                && u.strip_prefix("wss://").is_some_and(|rest| {
                    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
                    !authority.is_empty() && !authority.contains('@')
                })
        })
}

/// Client → host.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ToHost {
    /// First message after connecting. `nonce`: 32 fresh bytes from the OS
    /// RNG, new on every connection and kept for its life (seat presence).
    Hello { name: String, style: Style, nonce: [u8; 32] },
    /// Lobby / results "Ready" toggle.
    Ready(bool),
    /// The ball from a `BallEnter` is now on my field.
    BallArrived { ball: BallId },
    /// A ball left my field: through the lane of an opponent (`via` carries the exit
    /// x), or into the dimension hole (`via` names the hole's window; the host
    /// checks it was open and sends every living opponent a copy).
    BallExit {
        ball: BallId,
        via: Exit,
        velocity: Vec2,
        power: bool,
        last_hitter: Option<Slot>,
        /// The ball's family (the host checks it against its ledger).
        family: BallId,
        /// Host time (ms) when it left, from my synced clock.
        sent_at: u64,
    },
    /// A ball crossed my goal line.
    GoalConceded { ball: BallId, last_hitter: Option<Slot> },
    /// Ghost: drop a bumper on `target`'s field.
    PlaceBumper { epoch: u64, target: Slot, pos: Vec2 },
    /// Clock sync.
    Ping { id: u32, client_t: u64 },
    /// My field's counters (periodically and on match end).
    Stats(FieldStats),
    /// Lossy, 10 Hz.
    Snapshot(FieldSnapshot),
    /// My signature (BIP-340, runtime key) over the presence digest of lobby
    /// epoch `epoch_id`. Sent only when that epoch seats me correctly.
    Presence {
        epoch_id: u32,
        #[serde(with = "sig64")]
        sig: [u8; 64],
    },
    /// A new freshness nonce: 32 fresh bytes from the OS RNG,
    /// sent every few seconds in Lobby/Results. The host puts the latest one
    /// in every epoch; the sender signs and trusts an epoch only while the
    /// nonce in it is young.
    Fresh { nonce: [u8; 32] },
    /// A ball on my field split: `child` is a split id I minted
    /// ([`twang_core::split_id`]). Reliable. Appended last (v6).
    BallSplit { parent: BallId, child: BallId },
    /// Two balls of one family on my field fused; `gone` is removed. Reliable.
    /// Appended last (v6).
    BallFused { kept: BallId, gone: BallId },
    /// My handicap in tenths (5..=15; the host clamps). Lobby only: ignored
    /// once a match starts. Reliable. Appended last (v7).
    SetHandicap(u8),
    /// "Still here and ready": a keepalive from a ready player in the lobby or on the results
    /// screen (every 500 ms during the rematch 3-2-1, at least once a second
    /// otherwise). The host cancels the countdown for a ready player it has not
    /// heard from for 1.5 s. Carries no state: it never readies anyone.
    /// Reliable. Appended last (v11).
    StillReady,
    /// One part of a [`ToHostMigration`] (migration setup). Reliable. Appended
    /// last (v13).
    Migration(MigrationPart),
    /// Ordered top-edge crossings, at most one fan per message.
    Shards(#[serde(deserialize_with = "fray_session::checkpoint::bounded_vec::<_,_,5>")] Vec<twang_core::ShardExit>),
    /// The placed rock `serial` on my field has been broken. Reliable, and sent before any
    /// chunk of it crosses. Appended last (v18).
    RockBroken { epoch: u64, serial: u32 },
}

/// Where a ball comes in on the receiver's top edge: the sender's lane there
/// (`index` of `count` equal lanes, left to right) and how far across it, 0..=1
/// (already mirrored: a ball that left near the left of its lane on the sender's
/// screen arrives near the right of this one).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArrivalLane {
    pub index: u8,
    pub count: u8,
    pub frac: f32,
}

impl ArrivalLane {
    /// True when `index < count` and `frac` is a finite number.
    pub fn is_sane(&self) -> bool {
        self.index < self.count && self.frac.is_finite()
    }

    /// The entry x across a field `field_w` wide.
    pub fn x(&self, field_w: f32) -> f32 {
        let (lo, hi) = twang_core::lane_span(self.index as usize, self.count as usize, field_w);
        lo + self.frac.clamp(0.0, 1.0) * (hi - lo)
    }
}

/// One seated player with a proven key in a lobby epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpochMember {
    pub slot: Slot,
    /// The runtime key the host's link proved for this seat.
    pub pubkey: [u8; 32],
    /// That player's `Hello` nonce.
    pub nonce: [u8; 32],
    /// [`crate::presence::info_hash`] of that player's name and inbox relays,
    /// as the host seated them from the player's hello. It is in the
    /// signed digest, so a seat signs for exactly the name and relays it sent.
    pub info: [u8; 32],
}

/// `[u8; 64]` on the wire as exactly 64 bytes (serde derives stop at 32).
pub mod sig64 {
    use serde::de::{Error, SeqAccess, Visitor};
    use serde::ser::SerializeTuple;
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(sig: &[u8; 64], s: S) -> Result<S::Ok, S::Error> {
        let mut t = s.serialize_tuple(64)?;
        for b in sig {
            t.serialize_element(b)?;
        }
        t.end()
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 64], D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = [u8; 64];
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("64 bytes")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<[u8; 64], A::Error> {
                let mut out = [0u8; 64];
                for (i, o) in out.iter_mut().enumerate() {
                    *o = seq.next_element()?.ok_or_else(|| A::Error::invalid_length(i, &self))?;
                }
                Ok(out)
            }
        }
        d.deserialize_tuple(64, V)
    }
}

/// Host → client.
// `Start` has always been the big one; `Persona` grew past clippy's gap with its relays. A message is built, sent
// and dropped at once, so boxing either would only add an allocation.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ToClient {
    Welcome { slot: Slot },
    Reject { reason: RejectReason },
    Lobby(LobbyView),
    Start(StartInfo),
    /// A ball is coming to your field; spawn it at `arrive_at` (host time).
    /// `lane`: the lane it comes in through (the sender's lane on your top edge,
    /// the ball mirrored within it); `entry.x` is that position. `None` for a
    /// fresh drop-in and for a dimension-hole copy, which has `entry.hole` set and
    /// comes out at the hole's `(entry.x, hole.y)` instead.
    BallEnter { entry: BallEntry, from: Option<Slot>, arrive_at: u64, lane: Option<ArrivalLane> },
    /// Remove this ball from your field (the host moved it elsewhere).
    RemoveBall { ball: BallId },
    /// A ghost dropped a bumper on your field.
    BumperPlaced { epoch: u64, serial: u32, by: Slot, pos: Vec2 },
    State(MatchStateView),
    MatchOver { winner: Option<Slot> },
    Results(ResultsView),
    Pong { id: u32, client_t: u64, host_t: u64 },
    /// Lossy relay of another player's field.
    Snapshot(FieldSnapshot),
    /// Who sits in `slot`, as the host's link to that player proved it: the
    /// runtime key, and the raw persona attestation in `parts` pieces
    /// (`part` 0, 1, ... in order; `parts == 0`: no attestation). `pubkey ==
    /// None`: nothing proven for this seat. Sent to a joiner for every seated
    /// player after its `Welcome`, and to everyone when a player is seated.
    /// **Untrusted:** the client verifies each attestation against `pubkey`
    /// itself (the app, with decented-signet from signet-play).
    ///
    /// `inbox_relays`: the seat's inbox relays, from the same proof (0-3
    /// `wss://` URLs, [`inbox_relays_ok`]); on part 0 only, empty otherwise.
    /// Part 0 holds at most [`PERSONA_FIRST_CHUNK`] attestation bytes when it
    /// carries relays, otherwise [`PERSONA_CHUNK`] like the others.
    Persona { slot: Slot, pubkey: Option<[u8; 32]>, part: u8, parts: u8, bytes: Vec<u8>, inbox_relays: Vec<String> },
    /// The host went back to the lobby (from results): leave the results
    /// screen; the next `Lobby` follows.
    ToLobby,
    /// The lobby epoch: the seated players that have a proven key, with their
    /// `Hello` nonces, sorted by slot. `epoch_id` rises on every change to the
    /// seated set. Sent to every seated client; each signs the digest if (and
    /// only if) the list seats it correctly. **Untrusted:** see
    /// [`crate::ClientSession::seat_presence`].
    Epoch { epoch_id: u32, members: Vec<EpochMember> },
    /// The host's relay of a verified [`ToHost::Presence`] (and its own seat's
    /// signature). **Untrusted:** the client verifies it itself.
    SeatPresence {
        slot: Slot,
        epoch_id: u32,
        #[serde(with = "sig64")]
        sig: [u8; 64],
    },
    /// Lobby or results: every seated player is ready (and there are at least 2), so
    /// the host started the 3-2-1. `ends_at` is the host-clock time of
    /// its 0; the host sends `Start` then, unless it cancels first. Appended
    /// last (v11).
    RematchCountdown { ends_at: u64 },
    /// The 3-2-1 stopped (someone is no longer ready, or the roster
    /// changed). A new `RematchCountdown` follows when everyone is ready again.
    /// Appended last (v11).
    RematchCancelled,
    /// One part of a [`ToClientMigration`] (migration setup). Appended last
    /// (v13).
    Migration(MigrationPart),
    /// A Keep (a dedicated host that stays up between matches) hands the player
    /// a way back: its own key and an invite secret bound to this player. Sent
    /// once after the player is seated. The client only surfaces it
    /// ([`crate::SessionEvent::KeepPass`]); saving it is the app's business.
    ///
    /// **Appended last without a version bump.** An app that predates it
    /// decodes an unknown variant as [`WireError::Decode`], which the client
    /// logs and drops with the link intact; a bump would make every such app
    /// refuse the host with `RejectReason::Version`.
    KeepPass { host_key: [u8; 32], secret: [u8; 32] },
    /// The host removed you from the room, and why (a Keep whose invite was
    /// revoked, for instance). Sent just before the link is closed with
    /// Fray's "kicked" code, which an app that predates this message already
    /// shows as "removed"; the reason is the refinement. Not a ban: the player
    /// may join again. Appended last without a version bump, like
    /// [`ToClient::KeepPass`].
    Removed { reason: String },
    /// The host's runtime key, bound to the key that signed this link's
    /// welcome: `sig` is a BIP-340 signature by `runtime` over
    /// [`crate::presence::host_key_digest`] (`"twang-host-key-v1"` ‖ welcome
    /// key ‖ `runtime`). Sent only to a Bluetooth joiner, once the host has
    /// accepted it, just before its `Welcome`: before that the joiner knows the
    /// host only by the one-time door key that signed the welcome.
    /// **Untrusted:** a client takes it only when it dialed over Bluetooth
    /// itself ([`crate::ClientSession::expect_host_binding`]). Appended last (v14).
    HostKey {
        runtime: [u8; 32],
        #[serde(with = "sig64")]
        sig: [u8; 64],
    },
    /// Reliable host grant. Sequence is independent of lossy field views.
    Shards {
        delivery: u64,
        #[serde(deserialize_with = "fray_session::checkpoint::bounded_vec::<_,_,5>")]
        chips: Vec<twang_core::ShardExit>,
    },
}

/// Longest `reason` of a [`ToClient::Removed`] the host sends (characters).
pub const MAX_REMOVED_REASON_CHARS: usize = 120;

/// One piece of a serialized migration payload ([`ToClientMigration`] or
/// [`ToHostMigration`], bincode like the rest): `part` 0, 1, ... of `parts`, in
/// order. `1 <= parts <= MAX_MIGRATION_PARTS`, `part < parts`, and
/// `bytes.len() <= MIGRATION_CHUNK`. Built by
/// [`crate::migration::wire::split`], reassembled per link by
/// [`crate::migration::wire::Reassembler`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationPart {
    pub part: u8,
    pub parts: u8,
    pub bytes: Vec<u8>,
}

/// Host → client migration setup. The client only reassembles
/// and surfaces it ([`crate::SessionEvent::Migration`]); it acts on nothing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToClientMigration {
    /// Phase 1, to the selected device: an unsigned "will you be the backup?".
    Ask,
    /// To the selected device only: the pairing code
    /// ([`MIGRATION_CODE_LEN`] bytes) and the room descriptor.
    Offer { code: String, descriptor: Vec<u8> },
    /// To every roster human: the client signs its capability ACK.
    Setup {
        descriptor: Vec<u8>,
        initial: [u8; 32],
    },
    /// The armed record and cert0.
    Armed {
        armed: Vec<u8>,
        certificate: Vec<u8>,
    },
    /// The standby's control listener (`addr` at most
    /// [`MAX_MIGRATION_ADDR`] bytes).
    Standby { addr: String, token: [u8; 32] },
    /// Close the ordinary link now and re-dial session-bound: the client's
    /// own join address, with the host listener's LAN token at the time it
    /// sent this (which may have rotated since the client joined).
    Switch { token: [u8; 32] },
    /// The host tells this client it is unprotected (`reason` at most
    /// [`MAX_MIGRATION_REASON`] bytes).
    Unprotected { reason: String },
    /// The offer was cancelled or arming was abandoned (`reason` at most
    /// [`MAX_MIGRATION_REASON`] bytes).
    Withdrawn { reason: String },
}

/// Client → host migration setup. The host only reassembles and
/// surfaces it ([`crate::HostAuthority::take_migration`]); it acts on nothing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToHostMigration {
    /// Phase 1: the human said yes (unsigned).
    Willing,
    /// The standby's pair listener (`addr` at most [`MAX_MIGRATION_ADDR`]
    /// bytes).
    Consent {
        descriptor: Vec<u8>,
        addr: String,
        token: [u8; 32],
    },
    Decline,
    /// This client's signed capability ACK.
    Ack {
        ack: Vec<u8>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RejectReason {
    Full,
    InProgress,
    Version,
    /// The host requires a valid My Signet persona attestation and yours was
    /// missing, expired or not for your key.
    Unverified,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LobbyPlayer {
    pub slot: Slot,
    pub name: String,
    pub style: Style,
    pub ready: bool,
    /// How the player reached the host.
    pub link: LinkKind,
    pub rtt_ms: Option<u32>,
    /// The seat's handicap in tenths (5..=15, default 10).
    pub handicap: u8,
    /// A bot seat: the host's own player, always ready, no persona.
    /// Only the host says so, and the claim shows no identity.
    pub bot: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LinkKind {
    Local,
    Lan,
    Direct,
    /// A Bluetooth LE link (off-grid play). Appended last: the wire index of
    /// the older variants is unchanged.
    Bluetooth,
    /// Through a relay the host advertises. Appended last (v15).
    Relayed,
}

/// A joiner still on the "Join X's game?" screen: shown as "joining…", and
/// the host can kick it ([`crate::HostAuthority::kick_pending`]). Dropped
/// after 30 s without confirming.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingPlayer {
    pub peer: u32,
    pub link: LinkKind,
    /// A Bluetooth joiner that has confirmed (said Hello) and waits for the
    /// host's Accept ([`crate::HostAuthority::accept_pending`]).
    pub awaiting_accept: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LobbyView {
    pub room_name: String,
    pub players: Vec<LobbyPlayer>,
    pub pending: Vec<PendingPlayer>,
    /// The host player's own seat (its persona must be the key that signed
    /// the QUIC welcome), when the host has one.
    pub host_slot: Option<Slot>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StartInfo {
    pub seed: u64,
    pub mode: Mode,
    /// Everyone in this match, ascending.
    pub slots: Vec<Slot>,
    /// Host time (ms) when play begins (end of the 3-2-1).
    pub start_at: u64,
    pub tunables: Tunables,
    /// Each slot's handicap in tenths, in the order of `slots` (same length).
    /// A phone applies only its own.
    pub handicaps: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MatchPhase {
    Countdown,
    Playing,
    Over,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerState {
    pub slot: Slot,
    pub lives: u8,
    pub score: u32,
    pub alive: bool,
    pub connected: bool,
    /// Rocks this player has placed that are still standing, on any field.
    pub rocks: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchStateView {
    pub phase: MatchPhase,
    /// Host time (ms) when play began.
    pub start_at: u64,
    /// Milliseconds of play so far (host time).
    pub elapsed_ms: u64,
    pub players: Vec<PlayerState>,
    pub balls_in_play: u8,
}

/// Counters a field keeps about its own play.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldStats {
    pub power_shots: u32,
    pub catches: u32,
    pub snaps: u32,
    /// Most consecutive band touches (bounces + catches) without conceding.
    pub longest_rally: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerResult {
    pub slot: Slot,
    pub name: String,
    pub style: Style,
    /// Goals scored (= points).
    pub goals: u32,
    pub lives_left: u8,
    pub stats: FieldStats,
    /// The handicap this player played at, in tenths.
    pub handicap: u8,
    /// The player whose shot took this player's last life; `None` for an own
    /// goal or still alive. A player who left (disconnected) while still in the
    /// match names itself, which no shot ever does: see [`PlayerResult::left`].
    /// (The wire layout is unchanged, so builds that do not know this read it as a
    /// mark that fits no other row.)
    pub out_by: Option<Slot>,
}

impl PlayerResult {
    /// This player left the match (disconnected) while still in it, rather than
    /// being knocked out or still standing. A player who was already out and then
    /// left is not counted: they were outplayed first.
    pub fn left(&self) -> bool {
        self.out_by == Some(self.slot)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResultsView {
    pub winner: Option<Slot>,
    /// 1st, 2nd, ... (winner first, then by elimination order, latest first).
    pub standings: Vec<PlayerResult>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum WireError {
    TooLarge(usize),
    Version(u8),
    Empty,
    Decode(String),
}

/// Encode with the version byte; `Err` if over [`MAX_MSG`].
pub fn encode<T: Serialize>(msg: &T) -> Result<Vec<u8>, WireError> {
    let mut out = vec![PROTO_VERSION];
    bincode::serialize_into(&mut out, msg).map_err(|e| WireError::Decode(e.to_string()))?;
    if out.len() > MAX_MSG {
        return Err(WireError::TooLarge(out.len()));
    }
    Ok(out)
}

/// Decode, checking the version byte and the size cap.
pub fn decode<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, WireError> {
    if bytes.len() > MAX_MSG {
        return Err(WireError::TooLarge(bytes.len()));
    }
    let (&v, body) = bytes.split_first().ok_or(WireError::Empty)?;
    if v != PROTO_VERSION {
        return Err(WireError::Version(v));
    }
    use bincode::Options;
    bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .allow_trailing_bytes()
        .with_limit(MAX_MSG as u64)
        .deserialize(body)
        .map_err(|e| WireError::Decode(e.to_string()))
}

/// Drop balls from `snap` until it encodes (as a [`ToHost::Snapshot`], which is
/// the same size relayed as a [`ToClient::Snapshot`]) within [`MAX_MSG`]: keep
/// the lowest ids, always keep the band and rocks. The one place that
/// enforces the snapshot cap; call it before sending.
pub fn fit_snapshot(snap: &mut FieldSnapshot) {
    snap.balls.sort_by_key(|b| b.id);
    // Bincode (fixint) sizes are linear in the ball count: measure once.
    let base = {
        let kept = std::mem::take(&mut snap.balls);
        let n = bincode::serialized_size(&ToHost::Snapshot(snap.clone())).unwrap_or(u64::MAX) as usize + 1;
        snap.balls = kept;
        n
    };
    let per_ball = snap
        .balls
        .first()
        .map(|b| bincode::serialized_size(b).unwrap_or(u64::MAX) as usize)
        .unwrap_or(0);
    if per_ball == 0 {
        return;
    }
    let room = MAX_MSG.saturating_sub(base) / per_ball;
    snap.balls.truncate(room);
    // Belt and braces: the arithmetic above must agree with the real encoder.
    while !snap.balls.is_empty() && encode(&ToHost::Snapshot(snap.clone())).is_err() {
        snap.balls.pop();
    }
}

/// Trim a name to the cap and strip control characters.
pub fn clean_name(name: &str) -> String {
    let n: String = name
        .trim()
        .chars()
        .filter(|c| !c.is_control() && !matches!(*c as u32, 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2069 | 0xFEFF))
        .take(MAX_NAME_CHARS)
        .collect();
    let n = n.trim().to_string();
    if n.is_empty() {
        "Player".to_string()
    } else {
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use twang_core::{BallSnap, BandSnap, BandState, Bumper};

    #[test]
    fn round_trip_and_version_byte() {
        let m = ToHost::BallExit {
            ball: 7,
            via: Exit::Dimension { window: 4 },
            velocity: Vec2::new(0.1, 2.0),
            power: true,
            last_hitter: Some(3),
            family: 5,
            sent_at: 123_456,
        };
        let b = encode(&m).unwrap();
        assert_eq!(b[0], PROTO_VERSION);
        assert_eq!(decode::<ToHost>(&b).unwrap(), m);
        let mut wrong = b.clone();
        wrong[0] = 99;
        assert_eq!(decode::<ToHost>(&wrong), Err(WireError::Version(99)));
        assert_eq!(decode::<ToHost>(&[]), Err(WireError::Empty));
        assert!(decode::<ToHost>(&[PROTO_VERSION, 200, 1]).is_err());
    }

    #[test]
    fn link_kind_wire_indices_are_fixed_and_relayed_is_last() {
        for (i, k) in [LinkKind::Local, LinkKind::Lan, LinkKind::Direct, LinkKind::Bluetooth, LinkKind::Relayed].iter().enumerate() {
            assert_eq!(variant_index(k), i as u32, "{k:?}");
        }
    }

    #[test]
    fn link_kind_bluetooth_round_trips_in_a_full_lobby_under_the_cap() {
        for k in [LinkKind::Local, LinkKind::Lan, LinkKind::Direct, LinkKind::Bluetooth, LinkKind::Relayed] {
            let m = ToClient::Lobby(LobbyView {
                room_name: "R".into(),
                players: vec![LobbyPlayer { slot: 1, name: "A".into(), style: Style::two([255, 0, 128], [0, 255, 200]), ready: false, link: k, rtt_ms: None, handicap: 10, bot: false }],
                pending: vec![PendingPlayer { peer: 3, link: k, awaiting_accept: true }],
                host_slot: None,
            });
            assert_eq!(decode::<ToClient>(&encode(&m).unwrap()).unwrap(), m);
        }
        // Eight Bluetooth seats with the longest names and seven waiting joiners still fit.
        let lobby = ToClient::Lobby(LobbyView {
            room_name: "W".repeat(MAX_NAME_CHARS * 4),
            players: (0..8)
                .map(|s| LobbyPlayer {
                    slot: s,
                    name: "\u{1F600}".repeat(MAX_NAME_CHARS),
                    style: Style::two([s * 30, 255, 255 - s], [255, s * 30, 7]),
                    ready: true,
                    link: LinkKind::Bluetooth,
                    rtt_ms: Some(u32::MAX),
                    handicap: 15,
                    bot: false,
                })
                .collect(),
            pending: (0..7).map(|p| PendingPlayer { peer: u32::MAX - p, link: LinkKind::Bluetooth, awaiting_accept: true }).collect(),
            host_slot: Some(7),
        });
        assert!(encode(&lobby).unwrap().len() <= MAX_MSG);
    }

    #[test]
    fn a_lane_exit_carries_the_senders_lane_geometry_in_a_small_message() {
        let lane = |index, count| ToHost::BallExit {
            ball: u32::MAX,
            via: Exit::Lane { slot: 7, x: 0.4, index, count },
            velocity: Vec2::new(0.1, 2.0),
            power: true,
            last_hitter: Some(7),
            family: u32::MAX,
            sent_at: u64::MAX,
        };
        for (i, c) in [(0u8, 1u8), (3, 7), (255, 255)] {
            let m = lane(i, c);
            let b = encode(&m).unwrap();
            assert_eq!(decode::<ToHost>(&b).unwrap(), m);
            assert!(b.len() <= 64, "{} bytes", b.len());
        }
        // A lane exit carries the slot, index and count; a hole exit just its window.
        let worm = ToHost::BallExit {
            ball: u32::MAX,
            via: Exit::Dimension { window: u32::MAX },
            velocity: Vec2::new(0.1, 2.0),
            power: true,
            last_hitter: Some(7),
            family: u32::MAX,
            sent_at: u64::MAX,
        };
        assert!(encode(&worm).unwrap().len() <= 64);
        assert_eq!(decode::<ToHost>(&encode(&worm).unwrap()).unwrap(), worm);
    }

    #[test]
    fn a_dimension_hole_copy_round_trips_in_a_small_message() {
        let t = Tunables::default();
        let entry = BallEntry::from_hole(twang_core::hole_id(u32::MAX), u32::MAX, Vec2::new(0.4, 1.5), Vec2::new(0.3, 1.2), true, Some(7), &t);
        let m = ToClient::BallEnter { entry, from: Some(7), arrive_at: u64::MAX, lane: None };
        let b = encode(&m).unwrap();
        assert_eq!(decode::<ToClient>(&b).unwrap(), m);
        assert!(b.len() <= 96, "{} bytes", b.len());
        assert!(twang_core::is_hole_id(entry.id) && entry.hole.is_some());
    }

    #[test]
    fn forwarded_relays_need_an_attestation_and_a_valid_list() {
        let list = vec!["wss://relay.example".to_string()];
        assert_eq!(forwarded_relays(Some("{}"), &list), list);
        assert!(forwarded_relays(None, &list).is_empty(), "no attestation, no relays");
        assert!(forwarded_relays(Some(""), &list).is_empty());
        assert!(forwarded_relays(Some(&"x".repeat(MAX_ATTESTATION + 1)), &list).is_empty(), "attestation too long to forward");
        assert!(forwarded_relays(Some("{}"), &["ws://plain".to_string()]).is_empty(), "invalid list");
    }

    #[test]
    fn inbox_relays_pass_only_when_they_are_short_wss_lists() {
        let ok = |v: &[&str]| inbox_relays_ok(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert!(ok(&[]));
        assert!(ok(&["wss://a.example", "wss://b.example/x", "wss://c.example:7777"]));
        assert!(!ok(&["wss://a.example", "wss://b.example", "wss://c.example", "wss://d.example"]), "four");
        assert!(!ok(&["ws://a.example"]), "plain ws");
        assert!(!ok(&["https://a.example"]));
        assert!(!ok(&["wss://"]), "no host");
        assert!(!ok(&["wss://user:pw@a.example"]), "credentials");
        assert!(!ok(&["wss://a.example/with space"]));
        assert!(!ok(&["wss://a.example/\n"]));
        assert!(!inbox_relays_ok(&[format!("wss://{}", "a".repeat(MAX_INBOX_RELAY_LEN))]), "too long");
    }

    #[test]
    fn an_older_protocol_version_is_refused_at_the_version_byte() {
        // `LinkKind::Bluetooth` and split/fuse travel on the wire: old peers must be told "update", not misparse.
        assert_eq!(PROTO_VERSION, 18);
        let b = encode(&ToHost::Ready(true)).unwrap();
        assert_eq!(b[0], 18);
        for old in [4u8, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17] {
            let mut v = b.clone();
            v[0] = old;
            assert_eq!(decode::<ToHost>(&v), Err(WireError::Version(old)));
        }
    }

    #[test]
    fn still_ready_is_a_bare_keepalive_appended_after_set_handicap() {
        let b = encode(&ToHost::StillReady).unwrap();
        assert_eq!(b.len(), 1 + 4, "version and variant only");
        assert_eq!(decode::<ToHost>(&b).unwrap(), ToHost::StillReady);
        let idx = |v: &[u8]| u32::from_le_bytes(v[1..5].try_into().unwrap());
        assert_eq!(idx(&b), idx(&encode(&ToHost::SetHandicap(10)).unwrap()) + 1);
    }

    #[test]
    fn the_rematch_countdown_messages_round_trip_and_are_appended_last() {
        let start = ToClient::RematchCountdown { ends_at: 123_456 };
        let b = encode(&start).unwrap();
        assert_eq!(b.len(), 1 + 4 + 8, "version, variant, end time");
        assert_eq!(decode::<ToClient>(&b).unwrap(), start);
        let c = encode(&ToClient::RematchCancelled).unwrap();
        assert_eq!(c.len(), 1 + 4);
        assert_eq!(decode::<ToClient>(&c).unwrap(), ToClient::RematchCancelled);
        // Appended after SeatPresence: its wire index is unchanged and the new ones follow it.
        let seat = encode(&ToClient::SeatPresence { slot: 0, epoch_id: 0, sig: [0; 64] }).unwrap();
        let idx = |v: &[u8]| u32::from_le_bytes(v[1..5].try_into().unwrap());
        assert_eq!(idx(&b), idx(&seat) + 1);
        assert_eq!(idx(&c), idx(&seat) + 2);
        // A v10 host's version byte is refused.
        let mut v10 = b.clone();
        v10[0] = 10;
        assert_eq!(decode::<ToClient>(&v10), Err(WireError::Version(10)));
    }

    #[test]
    fn the_migration_envelopes_round_trip_and_are_appended_last() {
        let idx = |v: &[u8]| u32::from_le_bytes(v[1..5].try_into().unwrap());
        let part = MigrationPart {
            part: 1,
            parts: 2,
            bytes: vec![7; 33],
        };
        let h = encode(&ToHost::Migration(part.clone())).unwrap();
        assert_eq!(
            h.len(),
            1 + 4 + 1 + 1 + 8 + 33,
            "version, variant, part, parts, length, bytes"
        );
        assert_eq!(
            decode::<ToHost>(&h).unwrap(),
            ToHost::Migration(part.clone())
        );
        assert_eq!(
            idx(&h),
            idx(&encode(&ToHost::StillReady).unwrap()) + 1,
            "after StillReady"
        );
        let c = encode(&ToClient::Migration(part.clone())).unwrap();
        assert_eq!(decode::<ToClient>(&c).unwrap(), ToClient::Migration(part));
        assert_eq!(
            idx(&c),
            idx(&encode(&ToClient::RematchCancelled).unwrap()) + 1,
            "after RematchCancelled"
        );
        let mut v12 = c.clone();
        v12[0] = 12;
        assert_eq!(decode::<ToClient>(&v12), Err(WireError::Version(12)));

        // The payloads' own variant indices are wire format too; each round-trips.
        use crate::migration::wire::decode_payload;
        let to_client = [
            ToClientMigration::Ask,
            ToClientMigration::Offer {
                code: "123456".into(),
                descriptor: vec![1, 2],
            },
            ToClientMigration::Setup {
                descriptor: vec![3],
                initial: [4; 32],
            },
            ToClientMigration::Armed {
                armed: vec![5],
                certificate: vec![6; 1004],
            },
            ToClientMigration::Standby {
                addr: "10.0.0.2:4433".into(),
                token: [7; 32],
            },
            ToClientMigration::Switch { token: [8; 32] },
            ToClientMigration::Unprotected {
                reason: "no ack from Ava".into(),
            },
            ToClientMigration::Withdrawn {
                reason: "cancelled".into(),
            },
        ];
        for (i, m) in to_client.iter().enumerate() {
            let b = bincode::serialize(m).unwrap();
            assert_eq!(u32::from_le_bytes(b[..4].try_into().unwrap()), i as u32);
            assert_eq!(&decode_payload::<ToClientMigration>(&b).unwrap(), m);
        }
        let to_host = [
            ToHostMigration::Willing,
            ToHostMigration::Consent {
                descriptor: vec![8],
                addr: "10.0.0.3:4434".into(),
                token: [9; 32],
            },
            ToHostMigration::Decline,
            ToHostMigration::Ack { ack: vec![10; 140] },
        ];
        for (i, m) in to_host.iter().enumerate() {
            let b = bincode::serialize(m).unwrap();
            assert_eq!(u32::from_le_bytes(b[..4].try_into().unwrap()), i as u32);
            assert_eq!(&decode_payload::<ToHostMigration>(&b).unwrap(), m);
        }
    }

    #[test]
    fn set_handicap_round_trips_is_appended_last_and_v6_is_refused() {
        let m = ToHost::SetHandicap(12);
        let b = encode(&m).unwrap();
        assert_eq!(b[0], PROTO_VERSION);
        assert_eq!(decode::<ToHost>(&b).unwrap(), m);
        let split = encode(&ToHost::BallFused { kept: 1, gone: 2 }).unwrap();
        assert_eq!(u32::from_le_bytes(b[1..5].try_into().unwrap()), u32::from_le_bytes(split[1..5].try_into().unwrap()) + 1);
        let mut v6 = b.clone();
        v6[0] = 6;
        assert_eq!(decode::<ToHost>(&v6), Err(WireError::Version(6)));
        // StartInfo and the lobby seat carry it.
        let start = ToClient::Start(StartInfo {
            seed: 1,
            mode: Mode::Duel,
            slots: vec![0, 1],
            start_at: 5,
            tunables: Tunables::default(),
            handicaps: vec![8, 12],
        });
        assert_eq!(decode::<ToClient>(&encode(&start).unwrap()).unwrap(), start);
    }

    #[test]
    fn split_and_fuse_messages_round_trip_and_exit_carries_its_family() {
        let split = ToHost::BallSplit { parent: 3, child: twang_core::split_id(2, 9) };
        let fuse = ToHost::BallFused { kept: 3, gone: twang_core::split_id(2, 9) };
        let exit = ToHost::BallExit {
            ball: twang_core::split_id(2, 9),
            via: Exit::Lane { slot: 3, x: 0.4, index: 0, count: 1 },
            velocity: Vec2::new(0.1, 2.0),
            power: false,
            last_hitter: None,
            family: 3,
            sent_at: 1,
        };
        for m in [split, fuse, exit] {
            let b = encode(&m).unwrap();
            assert_eq!(b[0], PROTO_VERSION);
            assert_eq!(decode::<ToHost>(&b).unwrap(), m);
        }
        // Appended last: the older variants keep their wire index.
        let fresh = encode(&ToHost::Fresh { nonce: [1; 32] }).unwrap();
        let split_b = encode(&ToHost::BallSplit { parent: 1, child: 2 }).unwrap();
        assert_eq!(u32::from_le_bytes(split_b[1..5].try_into().unwrap()), u32::from_le_bytes(fresh[1..5].try_into().unwrap()) + 1);
        // A v5 message is refused at the version byte.
        let mut v5 = encode(&ToHost::BallSplit { parent: 1, child: 2 }).unwrap();
        v5[0] = 5;
        assert_eq!(decode::<ToHost>(&v5), Err(WireError::Version(5)));
    }

    /// Every player but the field's own out, each with all the rocks allowed.
    fn full_of_rocks() -> twang_core::RockFrame {
        let rocks: Vec<_> = (1..=twang_core::MAX_FIELD_ROCKS as u32)
            .map(|serial| (Bumper { by: (serial % 7) as u8, serial, pos: Vec2::ONE }, 5)).collect();
        twang_core::RockFrame::new(7, &rocks)
    }

    fn many_balls(n: u32) -> FieldSnapshot {
        FieldSnapshot {
            owner: 7,
            time_ms: u32::MAX,
            // Deliberately unsorted.
            balls: (0..n).rev().map(|i| BallSnap { id: i, pos: Vec2::ONE, vel: Vec2::ONE, power: true, held: true }).collect(),
            band: Some(BandSnap { a: Vec2::ONE, b: Vec2::ONE, state: BandState::Overcharged, sag: 0.3 }),
            rocks: full_of_rocks(),
        }
    }

    #[test]
    fn asteroid_maximum_party_frame_preserves_twelve_balls_both_directions() {
        let t = twang_core::Tunables::default();
        let mut field = twang_core::FieldSim::new(
            twang_core::layout_for(twang_core::Mode::Party, 7, &[0,1,2,3,4,5,6], 23), t.clone(), 7);
        field.enable_local_asteroids(23);
        for by in 0..7u8 {
            let at = Vec2::new(0.08 + 0.14 * by as f32, 1.25);
            assert!(field.place_ordered(23, 1 + u32::from(by), by, at));
            field.spawn_ball_at(1 + u32::from(by), at - Vec2::Y * 0.09, Vec2::Y * 4.8, None);
        }
        field.step(t.sim_step);
        for n in 0..21u32 {
            assert!(field.place_ordered(23, 8 + n, (n % 7) as u8, Vec2::new(0.5, 0.9)));
        }
        let mut snap = field.snapshot();
        assert_eq!(snap.rocks.chips().count(), 35);
        assert_eq!(snap.rocks.bursts().count(), 7);
        assert_eq!(snap.rocks.rocks().count(), 21);
        let crowded = many_balls(60);
        snap.band = crowded.band;
        snap.balls = crowded.balls;
        fit_snapshot(&mut snap);
        assert!(snap.balls.len() >= 12);
        assert!(crate::sanity::snapshot_ok(&snap, &t, 100));
        let up = ToHost::Snapshot(snap.clone());
        let down = ToClient::Snapshot(snap);
        assert_eq!(decode::<ToHost>(&encode(&up).unwrap()).unwrap(), up);
        assert_eq!(decode::<ToClient>(&encode(&down).unwrap()).unwrap(), down);
    }

    #[test]
    fn fit_snapshot_keeps_the_lowest_ids_and_the_band_and_bumpers_within_the_cap() {
        let mut s = many_balls(60);
        assert!(encode(&ToHost::Snapshot(s.clone())).is_err(), "60 balls do not fit as is");
        fit_snapshot(&mut s);
        let n = s.balls.len();
        assert!((12..60).contains(&n), "{n} balls kept");
        assert!(s.balls.iter().enumerate().all(|(i, b)| b.id == i as u32), "lowest ids, ascending");
        assert!(s.band.is_some());
        assert_eq!(s.rocks.rocks().count(), 21);
        assert!(encode(&ToHost::Snapshot(s.clone())).unwrap().len() <= MAX_MSG);
        assert!(encode(&ToClient::Snapshot(s.clone())).unwrap().len() <= MAX_MSG);
        // One more ball would not have fit.
        let mut more = s.clone();
        more.balls.push(BallSnap { id: 99, pos: Vec2::ONE, vel: Vec2::ONE, power: true, held: true });
        assert!(encode(&ToHost::Snapshot(more)).is_err());
        // A small field is untouched (only sorted).
        let mut small = many_balls(3);
        fit_snapshot(&mut small);
        assert_eq!(small.balls.iter().map(|b| b.id).collect::<Vec<_>>(), vec![0, 1, 2]);
    }

    #[test]
    fn presence_messages_round_trip_with_their_64_byte_signatures() {
        let sig: [u8; 64] = std::array::from_fn(|i| i as u8);
        let hello = ToHost::Hello { name: "Ava".into(), style: Style::two([1, 2, 3], [4, 5, 6]), nonce: [7; 32] };
        assert_eq!(decode::<ToHost>(&encode(&hello).unwrap()).unwrap(), hello);
        let p = ToHost::Presence { epoch_id: 9, sig };
        let b = encode(&p).unwrap();
        assert_eq!(b.len(), 1 + 4 + 4 + 64, "version, variant, epoch id, exactly 64 signature bytes");
        assert_eq!(decode::<ToHost>(&b).unwrap(), p);
        let members = vec![EpochMember { slot: 3, pubkey: [1; 32], nonce: [2; 32], info: [3; 32] }];
        let e = ToClient::Epoch { epoch_id: 4, members };
        assert_eq!(decode::<ToClient>(&encode(&e).unwrap()).unwrap(), e);
        let sp = ToClient::SeatPresence { slot: 3, epoch_id: 4, sig };
        assert_eq!(decode::<ToClient>(&encode(&sp).unwrap()).unwrap(), sp);
        // Truncated signatures do not decode.
        assert!(decode::<ToHost>(&b[..b.len() - 1]).is_err());
    }

    #[test]
    fn oversized_input_is_rejected_before_decoding() {
        assert_eq!(decode::<ToHost>(&vec![PROTO_VERSION; MAX_MSG + 1]), Err(WireError::TooLarge(MAX_MSG + 1)));
    }

    /// Worst cases must fit the 1 KiB cap.
    #[test]
    fn worst_case_messages_fit_one_kib() {
        let start = ToClient::Start(StartInfo {
            seed: u64::MAX,
            mode: Mode::Party,
            slots: (0..8).collect(),
            start_at: u64::MAX,
            tunables: Tunables::default(),
            handicaps: vec![15; 8],
        });
        let n = encode(&start).unwrap().len();
        assert!(n <= MAX_MSG, "Start is {n} bytes");

        let lobby = ToClient::Lobby(LobbyView {
            room_name: "W".repeat(MAX_NAME_CHARS * 4),
            players: (0..8)
                .map(|s| LobbyPlayer {
                    slot: s,
                    // 12 four-byte characters.
                    name: "\u{1F600}".repeat(MAX_NAME_CHARS),
                    style: Style::two([s * 30, 255, 255 - s], [255, s * 30, 7]),
                    ready: true,
                    link: LinkKind::Direct,
                    rtt_ms: Some(u32::MAX),
                    handicap: 15,
                    bot: false,
                })
                .collect(),
            // More than can ever coexist with 8 players: still fits.
            pending: (0..7).map(|p| PendingPlayer { peer: u32::MAX - p, link: LinkKind::Bluetooth, awaiting_accept: true }).collect(),
            host_slot: Some(7),
        });
        let n = encode(&lobby).unwrap().len();
        assert!(n <= MAX_MSG, "Lobby is {n} bytes");

        let epoch = ToClient::Epoch {
            epoch_id: u32::MAX,
            members: (0..8).map(|s| EpochMember { slot: s, pubkey: [0xff; 32], nonce: [0xff; 32], info: [0xff; 32] }).collect(),
        };
        let n = encode(&epoch).unwrap().len();
        assert!(n <= MAX_MSG, "Epoch is {n} bytes");
        let seat = ToClient::SeatPresence { slot: 7, epoch_id: u32::MAX, sig: [0xff; 64] };
        let n = encode(&seat).unwrap().len();
        assert!(n <= MAX_MSG, "SeatPresence is {n} bytes");
        let presence = ToHost::Presence { epoch_id: u32::MAX, sig: [0xff; 64] };
        let n = encode(&presence).unwrap().len();
        assert!(n <= MAX_MSG, "Presence is {n} bytes");
        let n = encode(&ToHost::SetHandicap(u8::MAX)).unwrap().len();
        assert!(n <= MAX_MSG, "SetHandicap is {n} bytes");
        let fresh = ToHost::Fresh { nonce: [0xff; 32] };
        let n = encode(&fresh).unwrap().len();
        assert!(n <= MAX_MSG, "Fresh is {n} bytes");
        assert_eq!(decode::<ToHost>(&encode(&fresh).unwrap()).unwrap(), fresh);
        let hello = ToHost::Hello { name: "\u{1F600}".repeat(MAX_NAME_CHARS * 4), style: Style::two([255; 3], [255; 3]), nonce: [0xff; 32] };
        let n = encode(&hello).unwrap().len();
        assert!(n <= MAX_MSG, "Hello is {n} bytes");

        let persona = ToClient::Persona {
            slot: 7,
            pubkey: Some([0xff; 32]),
            part: MAX_PERSONA_PARTS - 1,
            parts: MAX_PERSONA_PARTS,
            bytes: vec![0xff; PERSONA_CHUNK],
            inbox_relays: Vec::new(),
        };
        let n = encode(&persona).unwrap().len();
        assert!(n <= MAX_MSG, "Persona is {n} bytes");
        let first = ToClient::Persona {
            slot: 7,
            pubkey: Some([0xff; 32]),
            part: 0,
            parts: MAX_PERSONA_PARTS,
            bytes: vec![0xff; PERSONA_FIRST_CHUNK],
            inbox_relays: vec![format!("wss://{}", "a".repeat(MAX_INBOX_RELAY_LEN - 6)); MAX_INBOX_RELAYS],
        };
        let n = encode(&first).unwrap().len();
        assert!(n <= MAX_MSG, "the first Persona part is {n} bytes");

        let part = MigrationPart {
            part: MAX_MIGRATION_PARTS - 1,
            parts: MAX_MIGRATION_PARTS,
            bytes: vec![0xff; MIGRATION_CHUNK],
        };
        let n = encode(&ToClient::Migration(part.clone())).unwrap().len();
        assert!(n <= MAX_MSG, "a full ToClient::Migration part is {n} bytes");
        let n = encode(&ToHost::Migration(part)).unwrap().len();
        assert!(n <= MAX_MSG, "a full ToHost::Migration part is {n} bytes");

        // Sudden death in an 8-player match can add a ball every 30 s; a field
        // realistically holds far fewer, but 12 balls + 21 rocks must fit.
        let snap = ToHost::Snapshot(FieldSnapshot {
            owner: 7,
            time_ms: u32::MAX,
            balls: (0..12)
                .map(|i| BallSnap { id: i, pos: Vec2::ONE, vel: Vec2::ONE, power: true, held: true })
                .collect(),
            band: Some(BandSnap { a: Vec2::ONE, b: Vec2::ONE, state: BandState::Holding, sag: 0.3 }),
            rocks: full_of_rocks(),
        });
        let n = encode(&snap).unwrap().len();
        assert!(n <= MAX_MSG, "Snapshot is {n} bytes");

        let results = ToClient::Results(ResultsView {
            winner: Some(0),
            standings: (0..8)
                .map(|s| PlayerResult {
                    slot: s,
                    name: "\u{1F600}".repeat(MAX_NAME_CHARS),
                    style: Style::two([s * 30, 255, 255 - s], [255, s * 30, 7]),
                    goals: u32::MAX,
                    lives_left: 3,
                    stats: FieldStats { power_shots: u32::MAX, catches: u32::MAX, snaps: u32::MAX, longest_rally: u32::MAX },
                    handicap: 15,
                    out_by: Some(u8::MAX),
                })
                .collect(),
        });
        let n = encode(&results).unwrap().len();
        assert!(n <= MAX_MSG, "Results is {n} bytes");

        let state = ToClient::State(MatchStateView {
            phase: MatchPhase::Playing,
            start_at: u64::MAX,
            elapsed_ms: u64::MAX,
            players: (0..8)
                .map(|s| PlayerState { slot: s, lives: 3, score: u32::MAX, alive: true, connected: true, rocks: 3 })
                .collect(),
            balls_in_play: 20,
        });
        assert!(encode(&state).unwrap().len() <= MAX_MSG);
    }

    /// The index bincode gives an enum variant (the four bytes after the version byte).
    fn variant_index(m: &impl Serialize) -> u32 {
        let b = encode(m).unwrap();
        u32::from_le_bytes(b[1..5].try_into().unwrap())
    }

    #[test]
    fn the_host_key_binding_is_appended_last_and_round_trips() {
        let removed = ToClient::Removed { reason: String::new() };
        let bind = ToClient::HostKey { runtime: [3; 32], sig: [0xff; 64] };
        assert_eq!(variant_index(&bind), variant_index(&removed) + 1);
        let b = encode(&bind).unwrap();
        assert_eq!(b.len(), 1 + 4 + 32 + 64, "version, variant, key, signature");
        assert_eq!(decode::<ToClient>(&b).unwrap(), bind);
        let mut v13 = b.clone();
        v13[0] = 13;
        assert_eq!(decode::<ToClient>(&v13), Err(WireError::Version(13)));
    }

    #[test]
    fn keep_messages_are_appended_last_and_an_older_app_drops_them_without_a_version_error() {
        let migration = ToClient::Migration(MigrationPart { part: 0, parts: 1, bytes: vec![1] });
        let pass = ToClient::KeepPass { host_key: [7; 32], secret: [9; 32] };
        let removed = ToClient::Removed { reason: "invite revoked".into() };
        // Appended after the last variant an app of this version already has, so no index moved.
        assert_eq!(variant_index(&migration), 18);
        assert_eq!(variant_index(&pass), 19);
        assert_eq!(variant_index(&removed), 20);
        // (v14 and v15 later bumped the version for `ToClient::HostKey` and `LinkKind::Relayed`; these two kept their indices.)
        assert_eq!(PROTO_VERSION, 18);
        // Both fit, with the name-length reason at its cap.
        assert!(encode(&pass).unwrap().len() < MAX_MSG);
        let long = ToClient::Removed { reason: "\u{1F600}".repeat(MAX_REMOVED_REASON_CHARS) };
        assert!(encode(&long).unwrap().len() <= MAX_MSG);
        // They round-trip here.
        assert_eq!(decode::<ToClient>(&encode(&pass).unwrap()), Ok(pass.clone()));
        assert_eq!(decode::<ToClient>(&encode(&removed).unwrap()), Ok(removed.clone()));
        // An app that predates them has 19 variants (0..=18): the same decoder options meet an unknown
        // index, which is a decode error (logged and dropped by the client), never `WireError::Version`.
        #[derive(Debug, Deserialize)]
        #[allow(dead_code)]
        enum Older { V0, V1, V2, V3, V4, V5, V6, V7, V8, V9, V10, V11, V12, V13, V14, V15, V16, V17, V18 }
        let older = |bytes: &[u8]| {
            use bincode::Options;
            bincode::DefaultOptions::new()
                .with_fixint_encoding()
                .allow_trailing_bytes()
                .with_limit(MAX_MSG as u64)
                .deserialize::<Older>(&bytes[1..])
        };
        assert!(older(&encode(&migration).unwrap()).is_ok(), "control: its last variant still decodes");
        assert!(older(&encode(&pass).unwrap()).is_err());
        assert!(older(&encode(&removed).unwrap()).is_err());
    }

    #[test]
    fn names_are_cleaned_and_capped() {
        assert_eq!(clean_name("  Harriet Otter the Third "), "Harriet Otte");
        assert_eq!(clean_name("a\u{202E}b"), "ab");
        assert_eq!(clean_name("   "), "Player");
    }
}
