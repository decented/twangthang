//! The hosted room's QUIC transport, shared: `HostAuthority` drives it as its
//! remote [`HostTransport`] while the lobby screen reads the room code, the
//! LAN token and the relay status through a clone.
//!
//! **One game, two doors.** The room is a LAN/WAN `decented_net` host and,
//! when Bluetooth is on, a second `host_virtual` fed by the BLE radio. Both
//! hosts report into the same `HostAuthority`, so there is one lobby, one seed
//! and one match: this type only merges their peer numbering (Bluetooth peers
//! carry [`BT_BASE`]) and decides each peer's path from *which door it came
//! through*: a joiner's own claim of a path is never believed. (decented-net's
//! UDP host reports the path from the joiner's hello, so a LAN peer claiming
//! "virtual" is read as LAN here; only the BLE host's peers are Bluetooth.)
//!
//! Persona checks are not done here: the transport hands each joiner's proven
//! key and raw attestation to `HostAuthority`, whose `require_persona` check
//! ([`super::persona::admission_check`]) refuses joiners that fail it, unless
//! they are close by and the room lets guests in. Which door a joiner proved
//! it came through decides that too (`nearby`): the LAN token from a local
//! address, or the Bluetooth host. A room code or an invite never does.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use decented_net::HostHandle;
use twang_session::net::QuicHost;
use twang_session::transport::{HostNetEvent, HostTransport, LinkPath, PeerKey};

use crate::platform::ble::{Ble, BleAdvert};

/// The peer-key ranges never overlap: LAN/WAN peers are `1..BT_BASE`,
/// Bluetooth peers `BT_BASE..BT_END`, and the local host seat is `1 << 31` up
/// (`twang_session::transport`'s `LOCAL_BASE`, which is `BT_END`). A key is
/// built from the door and the host instance that issued it, never from a bare
/// OR with something a peer could influence, and an id outside its door's
/// range is refused, not wrapped.
pub const BT_BASE: PeerKey = 1 << 30;
/// One past the last Bluetooth key (the local seat's offset).
pub const BT_END: PeerKey = 1 << 31;
/// A Bluetooth key is `BT_BASE | generation << GEN_SHIFT | the host's own id`.
const GEN_SHIFT: u32 = 20;
/// Ids one Bluetooth host instance may issue (decented-net numbers peers from
/// 1 and counts every admitted hello, not only the seated).
const RAW_END: PeerKey = 1 << GEN_SHIFT;
/// Bluetooth host instances (door openings) one room may make.
const GEN_END: u32 = 1 << (30 - GEN_SHIFT);
/// Why the Bluetooth door will not open while the room arms or is armed.
pub const BT_LOCKED: &str = "Bluetooth stays off while the room has a backup.";
/// How long after `start_advertising` the radio's asynchronous failure is read.
const ADVERT_CHECK_AFTER: Duration = Duration::from_secs(1);

/// Where the Bluetooth door stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BtStatus {
    /// Not hosting over Bluetooth.
    Off,
    /// Advertising; the room as joiners see it ("1A2B").
    On { room: String },
    /// Advertising failed (or stopped); the reason, in the player's words.
    Failed(String),
}

struct BtRoom {
    /// Which opening of the door this is: part of every peer key it issues, so
    /// a door that was closed and opened again never reuses a key.
    gen: u32,
    host: QuicHost,
    ble: Arc<dyn Ble>,
    advert: BleAdvert,
    started: Instant,
    checked: bool,
}

struct Inner {
    lan: QuicHost,
    /// The open Bluetooth door (advertising, taking links).
    bt: Option<BtRoom>,
    /// Doors the host closed while players were still seated through them:
    /// no longer advertising or admitting, kept until those players leave.
    draining: Vec<BtRoom>,
    /// The next [`BtRoom::gen`].
    next_gen: u32,
    bt_error: Option<String>,
    /// Peers connected through any Bluetooth door (keys as the room sees
    /// them): shutting the link down reports each as left, so the room never
    /// keeps a ghost.
    bt_peers: HashSet<PeerKey>,
    /// Events made here (a closed door's `Left`s), delivered first.
    queue: VecDeque<HostNetEvent>,
    /// Host migration: while the room arms or is armed, the Bluetooth door
    /// stays shut to new peers ([`HostLink::lock_bluetooth`]).
    bt_locked: bool,
}

#[derive(Clone)]
pub struct HostLink(Arc<Mutex<Inner>>);

impl HostLink {
    pub fn new(handle: HostHandle) -> HostLink {
        HostLink(Arc::new(Mutex::new(Inner {
            lan: QuicHost::new(handle),
            bt: None,
            draining: Vec::new(),
            next_gen: 0,
            bt_error: None,
            bt_peers: HashSet::new(),
            queue: VecDeque::new(),
            bt_locked: false,
        })))
    }

    /// The room's LAN/WAN listener itself, for host migration: the arming
    /// coordinator, the switch and the armed room read and pin it directly.
    /// Once it is pinned nothing reads it through [`HostTransport::poll`].
    pub fn with_lan<R>(&self, f: impl FnOnce(&mut QuicHost) -> R) -> R {
        f(&mut self.lock().lan)
    }

    /// Host migration: shut the Bluetooth door to new peers and keep it shut
    /// ([`HostLink::start_bluetooth`] refuses) while `locked`. An open door is
    /// closed at once; players already seated through it are untouched
    /// (arming is refused while any are present).
    pub fn lock_bluetooth(&self, locked: bool) {
        let mut g = self.lock();
        g.bt_locked = locked;
        if locked {
            g.close_bt_door(true);
        }
    }

    /// The Bluetooth door is locked shut by host migration.
    pub fn bluetooth_locked(&self) -> bool {
        self.lock().bt_locked
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn code(&self) -> Option<String> {
        self.lock().lan.code().map(str::to_string)
    }

    pub fn lan_token(&self) -> Option<String> {
        self.lock().lan.handle().map(|h| h.lan_token())
    }

    pub fn local_addr(&self) -> Option<std::net::SocketAddr> {
        self.lock().lan.handle().and_then(|h| h.local_addr())
    }

    /// `(connected, configured)` relays.
    pub fn relays(&self) -> (usize, usize) {
        self.lock().lan.handle().map(|h| h.relays_connected()).unwrap_or((0, 0))
    }

    pub fn is_ready(&self) -> bool {
        self.lock().lan.is_ready()
    }

    pub fn failure(&self) -> Option<String> {
        self.lock().lan.failure().map(str::to_string)
    }

    // ── Bluetooth ──

    /// Open the Bluetooth door: `handle` is a `host_virtual` fed by `ble`'s
    /// advertising, `advert` what it advertises. Closes an earlier door first
    /// (its seated players keep playing). Fails, with the radio left as it
    /// was, if this room has opened the door too many times to number the
    /// peers uniquely.
    pub fn start_bluetooth(&self, handle: HostHandle, ble: Arc<dyn Ble>, advert: BleAdvert) -> Result<(), String> {
        let mut g = self.lock();
        if g.bt_locked {
            return Err(BT_LOCKED.into());
        }
        if g.next_gen >= GEN_END {
            return Err("Bluetooth has been switched on too many times in this game.".into());
        }
        // The caller has just started the new advertising: don't stop it.
        g.close_bt_door(false);
        g.bt_error = None;
        let gen = g.next_gen;
        g.next_gen += 1;
        g.bt = Some(BtRoom { gen, host: QuicHost::new(handle), ble, advert, started: Instant::now(), checked: false });
        Ok(())
    }

    /// Whether another Bluetooth door can be opened (see [`Self::start_bluetooth`]).
    pub fn can_start_bluetooth(&self) -> bool {
        self.lock().next_gen < GEN_END
    }

    /// Close the Bluetooth door: advertising stops and no new link is taken.
    /// Players already seated through it keep playing; waiting joiners are the
    /// session's to drop first (`drop_waiting_bluetooth`).
    pub fn stop_bluetooth(&self) {
        let mut g = self.lock();
        g.bt_error = None;
        g.close_bt_door(true);
    }

    pub fn bluetooth(&self) -> BtStatus {
        let g = self.lock();
        match (&g.bt, &g.bt_error) {
            (Some(b), _) => BtStatus::On { room: b.advert.room_label() },
            (None, Some(e)) => BtStatus::Failed(e.clone()),
            (None, None) => BtStatus::Off,
        }
    }
}

impl BtRoom {
    fn shut(mut self, stop_radio: bool) {
        if stop_radio {
            self.ble.stop_advertising();
        }
        self.host.shutdown();
    }
}

impl Inner {
    /// Close the open door. With players still connected through it, its host
    /// stays (closed to new links) until they leave; otherwise it is shut.
    fn close_bt_door(&mut self, stop_radio: bool) {
        let Some(mut old) = self.bt.take() else { return };
        if stop_radio {
            old.ble.stop_advertising();
        }
        if self.bt_peers.iter().any(|&k| bt_split(k).0 == old.gen) {
            old.host.set_open(false);
            self.draining.push(old);
        } else {
            old.shut(false);
        }
    }

    /// Shut every Bluetooth door and report everyone connected through one as
    /// left.
    fn retire_bt(&mut self) {
        if let Some(old) = self.bt.take() {
            old.shut(true);
        }
        for old in self.draining.drain(..) {
            old.shut(false);
        }
        for peer in self.bt_peers.drain() {
            self.queue.push_back(HostNetEvent::Left { peer });
        }
    }

    /// Shut a closed door whose last player has left.
    fn reap_draining(&mut self) {
        let peers = &self.bt_peers;
        let (keep, done): (Vec<BtRoom>, Vec<BtRoom>) = std::mem::take(&mut self.draining).into_iter().partition(|r| peers.iter().any(|&k| bt_split(k).0 == r.gen));
        self.draining = keep;
        for r in done {
            r.shut(false);
        }
    }

    /// The Bluetooth host (open or closed) that issued `key`, with the id it
    /// knows the peer by.
    fn bt_room_mut(&mut self, key: PeerKey) -> Option<(&mut BtRoom, PeerKey)> {
        if !is_bt(key) {
            return None;
        }
        let (gen, raw) = bt_split(key);
        self.bt.iter_mut().chain(self.draining.iter_mut()).find(|r| r.gen == gen).map(|r| (r, raw))
    }

    /// The radio reports an advertising failure asynchronously: read it about
    /// a second after starting, and close the door if it did fail.
    fn check_advertising(&mut self) {
        let Some(b) = self.bt.as_mut() else { return };
        if b.checked || b.started.elapsed() < ADVERT_CHECK_AFTER {
            return;
        }
        b.checked = true;
        if let Some(why) = b.ble.advertising_error() {
            log::warn!("[bt] advertising failed: {why}");
            self.bt_error = Some(why);
            self.close_bt_door(true);
        }
    }
}

/// An event from the LAN/WAN host, or `None` for a peer number outside the LAN
/// range (it would alias a Bluetooth or local peer: refused, never wrapped).
/// The path is the joiner's own claim (the hello), so a claim of "Bluetooth"
/// is a lie: the peer is on LAN.
fn from_udp_door(ev: HostNetEvent) -> Option<HostNetEvent> {
    if peer_of(&ev) >= BT_BASE {
        return None;
    }
    Some(match ev {
        // `nearby` is the transport's finding, not the claim: it stays as it is.
        HostNetEvent::Joined { peer, path: LinkPath::Bluetooth, persona, nearby } => HostNetEvent::Joined { peer, path: LinkPath::Lan, persona, nearby },
        other => other,
    })
}

/// An event from a Bluetooth host (door opening `gen`): the peer gets its
/// Bluetooth key, and every joiner is on a Bluetooth link whatever its hello
/// said, and close by (the radio reaches no further). `None` for an id the key cannot hold.
fn from_bluetooth_door(gen: u32, ev: HostNetEvent) -> Option<HostNetEvent> {
    let key = bt_key(gen, peer_of(&ev))?;
    Some(match ev {
        HostNetEvent::Joined { persona, .. } => HostNetEvent::Joined { peer: key, path: LinkPath::Bluetooth, persona, nearby: true },
        HostNetEvent::Left { .. } => HostNetEvent::Left { peer: key },
        HostNetEvent::Reliable { bytes, .. } => HostNetEvent::Reliable { peer: key, bytes },
        HostNetEvent::Lossy { bytes, .. } => HostNetEvent::Lossy { peer: key, bytes },
    })
}

fn peer_of(ev: &HostNetEvent) -> PeerKey {
    match ev {
        HostNetEvent::Joined { peer, .. } | HostNetEvent::Left { peer } | HostNetEvent::Reliable { peer, .. } | HostNetEvent::Lossy { peer, .. } => *peer,
    }
}

/// The key for peer `raw` of the Bluetooth host opened as `gen`; `None` if it
/// does not fit (so it cannot reach another range or another opening's keys).
fn bt_key(gen: u32, raw: PeerKey) -> Option<PeerKey> {
    (gen < GEN_END && raw < RAW_END).then_some(BT_BASE + (gen << GEN_SHIFT) + raw)
}

/// `(opening, the host's own id)` of a Bluetooth key.
fn bt_split(key: PeerKey) -> (u32, PeerKey) {
    let k = key - BT_BASE;
    (k >> GEN_SHIFT, k & (RAW_END - 1))
}

fn is_bt(peer: PeerKey) -> bool {
    (BT_BASE..BT_END).contains(&peer)
}

impl HostTransport for HostLink {
    /// A Bluetooth peer's welcome was signed with its door's one-time key
    /// (that opening's handle); a LAN/WAN welcome with the runtime key.
    fn welcome_key(&self, peer: PeerKey) -> Option<[u8; 32]> {
        if !is_bt(peer) {
            return None;
        }
        let g = self.lock();
        let (gen, raw) = bt_split(peer);
        let room = g.bt.iter().chain(g.draining.iter()).find(|r| r.gen == gen)?;
        room.host.welcome_key(raw)
    }

    fn poll(&mut self) -> Option<HostNetEvent> {
        let mut g = self.lock();
        g.check_advertising();
        g.reap_draining();
        if let Some(ev) = g.queue.pop_front() {
            return Some(ev);
        }
        while let Some(ev) = g.lan.poll() {
            let (peer, joined) = (peer_of(&ev), matches!(ev, HostNetEvent::Joined { .. }));
            match from_udp_door(ev) {
                Some(ev) => return Some(ev),
                None if joined => g.lan.disconnect(peer),
                None => {}
            }
        }
        let Inner { bt, draining, bt_peers, .. } = &mut *g;
        for room in bt.iter_mut().chain(draining.iter_mut()) {
            while let Some(raw) = room.host.poll() {
                let (peer, joined) = (peer_of(&raw), matches!(raw, HostNetEvent::Joined { .. }));
                let Some(ev) = from_bluetooth_door(room.gen, raw) else {
                    if joined {
                        room.host.disconnect(peer);
                    }
                    continue;
                };
                match &ev {
                    HostNetEvent::Joined { peer, .. } => {
                        bt_peers.insert(*peer);
                    }
                    HostNetEvent::Left { peer } => {
                        bt_peers.remove(peer);
                    }
                    _ => {}
                }
                return Some(ev);
            }
        }
        None
    }
    fn send_reliable(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        let mut g = self.lock();
        if peer < BT_BASE {
            g.lan.send_reliable(peer, bytes);
        } else if let Some((b, raw)) = g.bt_room_mut(peer) {
            b.host.send_reliable(raw, bytes);
        }
    }
    fn send_lossy(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        let mut g = self.lock();
        if peer < BT_BASE {
            g.lan.send_lossy(peer, bytes);
        } else if let Some((b, raw)) = g.bt_room_mut(peer) {
            b.host.send_lossy(raw, bytes);
        }
    }
    fn kick(&mut self, peer: PeerKey) {
        let mut g = self.lock();
        if peer < BT_BASE {
            g.lan.kick(peer);
        } else if let Some((b, raw)) = g.bt_room_mut(peer) {
            b.host.kick(raw);
        }
    }
    fn disconnect(&mut self, peer: PeerKey) {
        let mut g = self.lock();
        if peer < BT_BASE {
            g.lan.disconnect(peer);
        } else if let Some((b, raw)) = g.bt_room_mut(peer) {
            b.host.disconnect(raw);
        }
    }
    fn confirm_timeout(&mut self, peer: PeerKey) {
        let mut g = self.lock();
        if peer < BT_BASE {
            g.lan.confirm_timeout(peer);
        } else if let Some((b, raw)) = g.bt_room_mut(peer) {
            b.host.confirm_timeout(raw);
        }
    }
    fn set_open(&mut self, open: bool) {
        let mut g = self.lock();
        g.lan.set_open(open);
        // Only the open door follows the room; a closed one stays closed.
        if let Some(b) = g.bt.as_mut() {
            b.host.set_open(open);
        }
    }
    fn set_open_keeping_token(&mut self, open: bool) {
        let mut g = self.lock();
        g.lan.set_open_keeping_token(open);
        if let Some(b) = g.bt.as_mut() {
            b.host.set_open_keeping_token(open);
        }
    }
    fn rtt_ms(&self, peer: PeerKey) -> Option<u32> {
        let mut g = self.lock();
        if peer < BT_BASE {
            return g.lan.rtt_ms(peer);
        }
        let (b, raw) = g.bt_room_mut(peer)?;
        b.host.rtt_ms(raw)
    }
    fn shutdown(&mut self) {
        let mut g = self.lock();
        g.retire_bt();
        g.queue.clear();
        g.lan.shutdown()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joined(peer: PeerKey, path: LinkPath) -> HostNetEvent {
        HostNetEvent::Joined { peer, path, persona: None, nearby: false }
    }

    /// As the Bluetooth door reports a joiner.
    fn joined_bt(peer: PeerKey) -> HostNetEvent {
        HostNetEvent::Joined { peer, path: LinkPath::Bluetooth, persona: None, nearby: true }
    }

    /// The network door passes on what the transport found, whatever path the
    /// joiner claims; the Bluetooth door's joiners are always close by.
    #[test]
    fn nearby_comes_from_the_door_and_never_from_the_claimed_path() {
        for path in [LinkPath::Lan, LinkPath::Bluetooth, LinkPath::Direct, LinkPath::Relayed] {
            for nearby in [false, true] {
                let ev = HostNetEvent::Joined { peer: 3, path, persona: None, nearby };
                let Some(HostNetEvent::Joined { nearby: out, .. }) = from_udp_door(ev.clone()) else { panic!() };
                assert_eq!(out, nearby, "{path:?}");
                let Some(HostNetEvent::Joined { nearby: out, .. }) = from_bluetooth_door(0, ev) else { panic!() };
                assert!(out, "{path:?}");
            }
        }
    }

    #[test]
    fn a_peer_is_bluetooth_only_through_the_bluetooth_door() {
        // A LAN/WAN joiner that claims to be on a virtual link is still LAN.
        assert_eq!(from_udp_door(joined(3, LinkPath::Bluetooth)), Some(joined(3, LinkPath::Lan)));
        assert_eq!(from_udp_door(joined(3, LinkPath::Direct)), Some(joined(3, LinkPath::Direct)));
        assert_eq!(from_udp_door(joined(3, LinkPath::Lan)), Some(joined(3, LinkPath::Lan)));
        // Through the Bluetooth host it is Bluetooth whatever the hello claimed,
        // and its number can never collide with a UDP peer's.
        assert_eq!(from_udp_door(joined(3, LinkPath::Relayed)), Some(joined(3, LinkPath::Relayed)));
        for claimed in [LinkPath::Lan, LinkPath::Direct, LinkPath::Relayed, LinkPath::Bluetooth] {
            assert_eq!(from_bluetooth_door(0, joined(3, claimed)), Some(joined_bt(3 + BT_BASE)));
        }
        assert_eq!(from_bluetooth_door(0, HostNetEvent::Left { peer: 3 }), Some(HostNetEvent::Left { peer: 3 + BT_BASE }));
        assert!(is_bt(3 + BT_BASE) && !is_bt(3));
    }

    #[test]
    fn a_door_that_is_opened_again_never_reuses_a_peer_key() {
        let a = bt_key(0, 1).unwrap();
        let b = bt_key(1, 1).unwrap();
        assert_ne!(a, b);
        assert_eq!(bt_split(a), (0, 1));
        assert_eq!(bt_split(b), (1, 1));
        assert_eq!(from_bluetooth_door(1, joined(1, LinkPath::Lan)), Some(joined_bt(b)));
    }

    /// The LAN, Bluetooth and local ranges are disjoint, and an id that
    /// would leave its range is refused rather than wrapped into another.
    #[test]
    fn peer_key_ranges_never_overlap() {
        // The most extreme Bluetooth keys stay under the local seat's range.
        let top = bt_key(GEN_END - 1, RAW_END - 1).unwrap();
        assert!(is_bt(top) && top < BT_END);
        assert!(is_bt(bt_key(0, 0).unwrap()));
        assert_eq!(bt_key(GEN_END, 1), None, "too many door openings");
        assert_eq!(bt_key(0, RAW_END), None, "the host's ids ran past the key");
        // The LAN host reaching the Bluetooth range (about a billion
        // handshakes) is refused: its peer would otherwise read as Bluetooth.
        assert_eq!(from_udp_door(joined(BT_BASE, LinkPath::Lan)), None);
        assert_eq!(from_udp_door(HostNetEvent::Reliable { peer: BT_BASE + 5, bytes: Vec::new() }), None);
        assert_eq!(from_udp_door(HostNetEvent::Left { peer: BT_END }), None);
        assert!(from_udp_door(joined(BT_BASE - 1, LinkPath::Lan)).is_some());
        // The Bluetooth host's ids past its range are refused too.
        assert_eq!(from_bluetooth_door(0, joined(RAW_END, LinkPath::Bluetooth)), None);
        assert_eq!(from_bluetooth_door(0, HostNetEvent::Left { peer: BT_BASE }), None);
        assert_eq!(from_bluetooth_door(GEN_END, joined(1, LinkPath::Bluetooth)), None);
    }
}
