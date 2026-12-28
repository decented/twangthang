//! Transports: the [`HostTransport`] / [`ClientTransport`] traits, the
//! in-process [`LoopbackHub`] (injectable clock, latency, jitter and lossy
//! loss), and [`MuxHostTransport`], which puts the host player's own
//! zero-latency loopback link next to the network peers.

use serde::{Deserialize, Serialize};

/// A peer as numbered by a host transport.
pub type PeerKey = u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LinkPath {
    /// In-process (the host's own player, practice, tests).
    Local,
    Lan,
    Direct,
    /// Over a decented-net virtual link (Bluetooth LE).
    Bluetooth,
    /// One of the host's own bots, on a loopback made with
    /// [`LoopbackHub::connect_bot`]. No network transport ever reports this.
    Bot,
    /// Encrypted game traffic via a host-advertised UDP relay.
    Relayed,
}

/// A player's runtime key and persona attestation, as its link proved them
/// (QUIC: the key signed the handshake over that connection, and the
/// attestation came inside that signature). The attestation is raw (event
/// JSON) and **unverified**: this crate never checks it; the app does, with
/// `decented_signet::verify_attestation(attestation, pubkey, now)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerPersona {
    /// The runtime (identity) key, x-only.
    pub pubkey: [u8; 32],
    pub attestation: Option<String>,
    /// The player's inbox relays from the same signed proof (0-3 `wss://` URLs;
    /// empty when withheld with the attestation).
    pub inbox_relays: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostNetEvent {
    /// A peer connected. `persona` is `Some` when the link proved a key
    /// (QUIC, or a loopback peer made with [`LoopbackHub::connect_as`]).
    Joined {
        peer: PeerKey,
        path: LinkPath,
        persona: Option<PeerPersona>,
        /// The host's own finding that this peer is close by: it proved the
        /// room's LAN token from an address on the local network, or it came
        /// through the host's Bluetooth door. Never the joiner's word: `path`
        /// can say `Lan` for a joiner that only claims to be there.
        /// [`crate::HostConfig::nearby_guests`] goes by this and nothing else.
        /// `false` whenever the producer does not know. Not serialised, so a
        /// checkpoint keeps its layout and a restored event reads `false`.
        #[serde(skip)]
        nearby: bool,
    },
    Left {
        peer: PeerKey,
    },
    Reliable {
        peer: PeerKey,
        bytes: Vec<u8>,
    },
    Lossy {
        peer: PeerKey,
        bytes: Vec<u8>,
    },
}

/// Who the joiner reached, as proven by the host's signed welcome.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostIdentity {
    /// The host's display name (self-chosen and sanitised: show the npub
    /// prefix next to it).
    pub name: String,
    /// The host's public key, hex.
    pub pubkey: String,
    /// The host's public key, `npub1…`.
    pub npub: String,
    /// The host's persona attestation from the same signed welcome (raw,
    /// unverified: the app checks it against `pubkey`).
    pub attestation: Option<String>,
    /// The host's inbox relays from the same signed welcome (empty if withheld).
    pub inbox_relays: Vec<String>,
}

impl HostIdentity {
    /// The 8 characters of the npub after `npub1` (40 bits), for the confirm
    /// screen: players who know the host's npub can compare it.
    pub fn npub_prefix(&self) -> String {
        self.npub
            .strip_prefix("npub1")
            .unwrap_or(&self.npub)
            .chars()
            .take(8)
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientNetEvent {
    /// Free-text progress for the join screen.
    Progress(String),
    /// Linked to the host. `host` is `Some` when the transport proved who the
    /// host is (QUIC): the session then asks the player to confirm before
    /// entering the lobby. In-process transports pass `None`.
    Connected {
        host: Option<HostIdentity>,
    },
    /// The join failed before connecting (friendly text).
    Failed(String),
    Reliable(Vec<u8>),
    Lossy(Vec<u8>),
    /// The connection to the host ended.
    Disconnected {
        host_left: bool,
        reason: String,
    },
}

/// The host side of a match's links. Non-blocking.
pub trait HostTransport: Send {
    fn poll(&mut self) -> Option<HostNetEvent>;
    fn send_reliable(&mut self, peer: PeerKey, bytes: Vec<u8>);
    fn send_lossy(&mut self, peer: PeerKey, bytes: Vec<u8>);
    fn kick(&mut self, peer: PeerKey);
    /// Drop a peer without banning it (it may come back). Defaults to `kick`.
    fn disconnect(&mut self, peer: PeerKey) {
        self.kick(peer);
    }
    /// Drop a joiner that did not confirm in time (no ban). Its client sees
    /// its own reason, not "kicked". Defaults to `disconnect`.
    fn confirm_timeout(&mut self, peer: PeerKey) {
        self.disconnect(peer);
    }
    /// Advertise the room and admit new peers (lobby) or not (match running).
    fn set_open(&mut self, open: bool);
    /// As [`set_open`](Self::set_open), but a listener that rotates its LAN
    /// admission token on each open and close keeps it. Only for the rejoin
    /// window after a failed host-migration switch, so the players it was
    /// handed to can come back (see `HostAuthority::hold_lan_token_for`).
    /// Required, so a wrapper cannot silently fall back to rotation.
    fn set_open_keeping_token(&mut self, open: bool);
    fn rtt_ms(&self, peer: PeerKey) -> Option<u32>;
    /// Tell every peer the host is leaving.
    fn shutdown(&mut self);
    /// The x-only key that signed `peer`'s welcome, when it is not the host's
    /// runtime key (a Bluetooth door's one-time key). `None`: the runtime key.
    /// The host binds its runtime key to it for a Bluetooth joiner
    /// ([`crate::proto::ToClient::HostKey`]). A wrapper must forward it.
    fn welcome_key(&self, peer: PeerKey) -> Option<[u8; 32]> {
        let _ = peer;
        None
    }
}

/// A client's link to the host. Non-blocking.
pub trait ClientTransport: Send {
    fn poll(&mut self) -> Option<ClientNetEvent>;
    fn send_reliable(&mut self, bytes: Vec<u8>);
    fn send_lossy(&mut self, bytes: Vec<u8>);
    fn rtt_ms(&self) -> Option<u32>;
    /// Leave.
    fn close(&mut self);
}

#[cfg(feature = "native")]
mod native;
#[cfg(feature = "native")]
pub(crate) use native::migration_local_peer;
#[cfg(feature = "native")]
pub use native::*;
