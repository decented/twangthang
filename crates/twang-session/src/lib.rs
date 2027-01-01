//! `twang-session`: the Twang Thang match protocol.
//!
//! - [`HostAuthority`] — lobby, seed and start time, ball ids and spawns, the
//!   ball ledger, hand-off routing ([`routing::opponents`] decides who can send to whom), dimension-hole copies, lives/scores/elimination,
//!   respawns, rematch, results.
//! - [`ClientSession`] — one player's field: sim events → messages, messages →
//!   sim calls, host clock sync, 10 Hz snapshots, incoming-lane warnings, ghost
//!   mode.
//! - [`BotCrew`] — the host's bots in a multiplayer lobby: `BotPlayer` clients on loopback
//!   links to the same `HostAuthority`, seated as bots (no persona, always ready, never recorded).
//! - [`transport`] — the `HostTransport` / `ClientTransport` traits, the
//!   in-process loopback (latency/loss injection; practice and tests) and the
//!   mux that puts the host's own player next to remote peers.
//! - [`net`] — the QUIC transports over `decented-net`.
//! - [`invite`] — the Keep invite link (`twangthang://keep/<host>/<secret>`): format and parse.
//!
//! Every update takes the time explicitly (`now`, ms), so the whole match runs
//! on a virtual clock in tests.

#[cfg(all(test, feature = "native"))]
extern crate self as twang_session;

#[cfg(feature = "native")]
pub mod bot;
#[cfg(feature = "native")]
pub mod bots;
#[cfg(feature = "native")]
pub mod client;
pub mod host;
#[cfg(feature = "native")]
pub mod invite;
#[cfg(feature = "native")]
pub mod net;
pub mod presence;
pub mod proto;
pub mod routing;
pub mod sanity;
pub mod style;
pub mod transport;

#[cfg(feature = "native")]
pub use bot::BotPlayer;
#[cfg(feature = "native")]
pub use bots::BotCrew;
#[cfg(feature = "native")]
pub use client::{
    ClientPhase, ClientSession, IncomingWarning, MigrationClientBatch, RockHold, SeatPersona,
    SessionEvent, SnapshotPair,
};
pub use host::{
    BallState, HostAuthority, HostConfig, HostPhase, JoinRequest, MatchSummary, PersonaCheck,
    ACCEPT_TIMEOUT_MS,
};
#[cfg(feature = "native")]
pub use invite::{format_invite_link, parse_invite_link};
#[cfg(feature = "native")]
pub use presence::{PresenceSigner, SeatPresenceState};
pub use proto::{ArrivalLane, FieldStats, LobbyView, MatchStateView, ResultsView};
pub use routing::{arrival_lane, display_order, opponents, opponents_in_display_order};
pub use style::Style;
#[cfg(feature = "native")]
pub use transport::{
    ClientTransport, HostIdentity, HostTransport, LoopClock, LoopbackConfig, LoopbackHub,
    MuxHostTransport, PeerPersona,
};

/// Complete authority and bot checkpoints used by Fray migration.
#[cfg(feature = "native")]
pub use host::migration;
#[cfg(not(feature = "native"))]
pub use transport::{ClientTransport, HostIdentity, HostTransport, PeerPersona};
