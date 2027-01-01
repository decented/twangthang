//! Seat presence over the loopback hub: honest
//! lobbies, hostile hosts ("ghost seat"), hostile clients, epochs, limits.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use decented_net::Keys;
use twang_core::Difficulty;
use twang_session::presence::{self, signer_from_keys};
use twang_session::proto::{self, EpochMember, LinkKind, LobbyPlayer, LobbyView, RejectReason, ToClient, ToHost};
use twang_session::transport::{ClientNetEvent, ClientTransport, HostNetEvent, HostTransport, LinkPath, LoopbackClient, LoopbackHost};
use twang_session::*;

const STEP_MS: u64 = 10;

fn persona_of(pk: [u8; 32]) -> Option<PeerPersona> {
    Some(PeerPersona { pubkey: pk, attestation: None, inbox_relays: Vec::new() })
}

// ─── An honest lobby: real HostAuthority, real ClientSessions ───────────────

struct Lobby {
    t: Arc<AtomicU64>,
    hub: LoopbackHub,
    host: HostAuthority,
    /// The host player's key.
    hk: [u8; 32],
    sessions: Vec<ClientSession>,
}

impl Lobby {
    /// `host_signs`: the host has a presence signer (and so runs epochs).
    fn new(host_signs: bool) -> Lobby {
        let (clock, t) = LoopClock::manual();
        let hub = LoopbackHub::new(clock, 5);
        let keys = Keys::generate();
        let (hk, signer) = signer_from_keys(&keys);
        let cfg = HostConfig { seed: Some(5), host_pubkey: host_signs.then_some(hk), ..HostConfig::default() };
        let mut host = HostAuthority::new(Box::new(hub.host()), cfg);
        if host_signs {
            host.set_presence_signer(hk, signer);
        }
        Lobby { t, hub, host, hk, sessions: Vec::new() }
    }

    fn now(&self) -> u64 {
        self.t.load(Ordering::Relaxed)
    }

    fn step(&mut self, ms: u64) {
        let now = self.now() + ms;
        self.t.store(now, Ordering::Relaxed);
        self.host.update(now);
        for s in &mut self.sessions {
            s.update(now);
        }
    }

    fn run(&mut self, ms: u64) {
        for _ in 0..ms / STEP_MS {
            self.step(STEP_MS);
        }
    }

    /// The host player's own seat (the key is the host's; the host signs it).
    fn join_host_seat(&mut self) -> usize {
        let mut s = ClientSession::new(Box::new(self.hub.connect_as(LoopbackConfig::PERFECT, persona_of(self.hk))), "Host", 0);
        s.set_host_seat(self.hk);
        self.sessions.push(s);
        self.run(60);
        self.sessions.len() - 1
    }

    /// A guest with its own key; `signer`: it can prove presence.
    fn join(&mut self, name: &str, signer: bool, link: LoopbackConfig) -> usize {
        let keys = Keys::generate();
        let (pk, sign) = signer_from_keys(&keys);
        let mut s = ClientSession::new(Box::new(self.hub.connect_as(link, persona_of(pk))), name, 1);
        s.set_host_pubkey(self.hk);
        if signer {
            s.set_presence_signer(pk, sign);
        }
        self.sessions.push(s);
        self.run(60);
        self.sessions.len() - 1
    }

    /// As `new(true)`, with a Bluetooth door: every welcome was signed with
    /// the door's one-time key `door`, not the host's.
    fn with_door(door: [u8; 32]) -> Lobby {
        let (clock, t) = LoopClock::manual();
        let hub = LoopbackHub::new(clock, 5);
        let (hk, signer) = signer_from_keys(&Keys::generate());
        let cfg = HostConfig { seed: Some(5), host_pubkey: Some(hk), ..HostConfig::default() };
        let mut host = HostAuthority::new(Box::new(DoorHost { inner: hub.host(), door }), cfg);
        host.set_presence_signer(hk, signer);
        Lobby { t, hub, host, hk, sessions: Vec::new() }
    }

    /// A Bluetooth joiner whose link proved only the door key and that
    /// expects the host's binding (the app dialed over Bluetooth). It
    /// confirms the door and waits at the host's Accept.
    fn join_door(&mut self, door: &Keys, bind: Bind) -> usize {
        let bt = LoopbackConfig { latency_ms: 30, jitter_ms: 10, lossy_loss: 0.0 };
        let (pk, sign) = signer_from_keys(&Keys::generate());
        let link = DoorClient::new(self.hub.connect_via(bt, persona_of(pk), LinkPath::Bluetooth), door, bind);
        let mut s = ClientSession::new(Box::new(link), "Throwaway", 1);
        s.expect_host_binding();
        s.set_presence_signer(pk, sign);
        self.sessions.push(s);
        self.run(200);
        let j = self.sessions.len() - 1;
        assert!(matches!(self.sessions[j].phase(), ClientPhase::ConfirmHost(_)), "{:?}", self.sessions[j].phase());
        self.sessions[j].confirm_host();
        j
    }

    /// Let the one joiner waiting at the door in.
    fn accept_the_one_waiting(&mut self) {
        let reqs = self.host.join_requests();
        assert_eq!(reqs.len(), 1);
        assert!(self.host.accept_pending(reqs[0].peer));
    }

    fn state(&self, viewer: usize, slot: u8) -> SeatPresenceState {
        self.sessions[viewer].seat_presence(slot)
    }

    fn all_see(&self, slots: &[u8], want: SeatPresenceState) -> bool {
        self.sessions.iter().all(|s| s.my_slot().is_none() || slots.iter().all(|&sl| s.seat_presence(sl) == want))
    }
}

#[test]
fn honest_lobby_everyone_sees_every_seat_present() {
    let mut l = Lobby::new(true);
    l.join_host_seat();
    l.join("Ava", true, LoopbackConfig::PERFECT);
    l.join("Ben", true, LoopbackConfig::PERFECT);
    // One exchange: epoch out (within the 500 ms coalescing), signatures in, relays out.
    l.run(1_000);
    assert!(l.all_see(&[0, 1, 2], SeatPresenceState::Present), "{:?}", (0..3).map(|v| (0..3).map(|s| l.state(v, s)).collect::<Vec<_>>()).collect::<Vec<_>>());
    assert!(l.sessions.iter().all(|s| !s.host_problem()));
    // A slot nobody holds is never present.
    assert_eq!(l.state(1, 6), SeatPresenceState::Unverified);
}

#[test]
fn quiet_migration_wait_expires_the_viewers_nonce_without_running_a_frame() {
    let mut l = Lobby::new(true);
    l.join_host_seat();
    let viewer = l.join("Guest", true, LoopbackConfig::PERFECT);
    l.run(1_000);
    assert_eq!(l.state(viewer, 0), SeatPresenceState::Present);
    assert!(l.sessions[viewer].verified_persona(0).is_some());
    let now = l.now();
    // No host update, client frame or incoming epoch during the pause. A read
    // refresh alone must stop vouching when the viewer's own nonce expires.
    l.sessions[viewer]
        .migration_refresh_presence(now + presence::EPOCH_TTL_MS)
        .unwrap();
    assert_eq!(l.state(viewer, 0), SeatPresenceState::Unverified);
    assert!(l.sessions[viewer].verified_persona(0).is_none());
    assert!(l.sessions[viewer].migration_refresh_presence(now).is_err());
    assert_eq!(l.state(viewer, 0), SeatPresenceState::Unverified);
    assert_eq!(l.now(), now);
}/// A Bluetooth joiner waits at the host's Accept gate longer
/// than a nonce lives (here 27 s), then is let in. Both sides go Checking ->
/// Present, never Unverified in between: the first epoch after the Accept must
/// carry a nonce of the joiner's that is still fresh on its own clock, and the
/// host must take the joiner's next `Fresh` without calling it too frequent.
#[test]
fn an_accepted_bluetooth_joiner_goes_straight_to_present() {
    use SeatPresenceState::*;
    let mut l = Lobby::new(true);
    l.join_host_seat();
    // A Bluetooth L2CAP link: ~60 ms round trip, like the phones (57-70 ms).
    let bt = LoopbackConfig { latency_ms: 30, jitter_ms: 10, lossy_loss: 0.0 };
    let (pk, sign) = signer_from_keys(&Keys::generate());
    let mut s = ClientSession::new(Box::new(l.hub.connect_via(bt, persona_of(pk), LinkPath::Bluetooth)), "Throwaway", 1);
    s.set_host_pubkey(l.hk);
    s.set_presence_signer(pk, sign);
    l.sessions.push(s);
    // It confirmed at once; the host holder is slow to tap Accept: 28.5 s,
    // which also lands the joiner's next rolling nonce 1.5 s after the Accept.
    l.run(28_500);
    assert_eq!(l.host.player_count(), 1, "not seated before the Accept");
    let reqs = l.host.join_requests();
    assert_eq!(reqs.len(), 1);
    let bad_before = l.host.counters().bad_input;
    assert!(l.host.accept_pending(reqs[0].peer));
    let listed = |s: &ClientSession, slot: u8| s.lobby().is_some_and(|v| v.players.iter().any(|p| p.slot == slot));
    let mut present_at = None;
    for step in 0..(8_000 / STEP_MS) {
        l.step(STEP_MS);
        let (host, joiner) = (&l.sessions[0], &l.sessions[1]);
        if listed(host, 1) {
            assert_ne!(host.seat_presence(1), Unverified, "the host saw the joiner Unverified {} ms after Accept", step * STEP_MS);
        }
        if joiner.my_slot().is_some() && listed(joiner, 0) {
            assert_ne!(joiner.seat_presence(0), Unverified, "the joiner saw the host Unverified {} ms after Accept", step * STEP_MS);
        }
        if present_at.is_none() && l.all_see(&[0, 1], Present) {
            present_at = Some(step * STEP_MS);
        }
    }
    assert!(l.all_see(&[0, 1], Present), "{:?}", [l.state(0, 1), l.state(1, 0)]);
    assert!(present_at.is_some_and(|t| t < 2_000), "Present within a couple of round trips, not a heartbeat later: {present_at:?}");
    assert_eq!(l.host.counters().bad_input, bad_before, "no presence strike for the joiner's nonces");
}

// ─── A Bluetooth door: the host key comes only in the binding ───────────────

/// The host end of the hub behind a Bluetooth door: every welcome was signed
/// with the door's one-time key.
struct DoorHost {
    inner: LoopbackHost,
    door: [u8; 32],
}

impl HostTransport for DoorHost {
    fn poll(&mut self) -> Option<HostNetEvent> {
        self.inner.poll()
    }
    fn send_reliable(&mut self, peer: u32, bytes: Vec<u8>) {
        self.inner.send_reliable(peer, bytes)
    }
    fn send_lossy(&mut self, peer: u32, bytes: Vec<u8>) {
        self.inner.send_lossy(peer, bytes)
    }
    fn kick(&mut self, peer: u32) {
        self.inner.kick(peer)
    }
    fn disconnect(&mut self, peer: u32) {
        self.inner.disconnect(peer)
    }
    fn confirm_timeout(&mut self, peer: u32) {
        self.inner.confirm_timeout(peer)
    }
    fn set_open(&mut self, open: bool) {
        self.inner.set_open(open)
    }
    fn set_open_keeping_token(&mut self, open: bool) {
        self.inner.set_open_keeping_token(open)
    }
    fn rtt_ms(&self, peer: u32) -> Option<u32> {
        self.inner.rtt_ms(peer)
    }
    fn shutdown(&mut self) {
        self.inner.shutdown()
    }
    fn welcome_key(&self, _peer: u32) -> Option<[u8; 32]> {
        Some(self.door)
    }
}

/// What the joiner's link does with the host's `HostKey`.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Bind {
    Pass,
    Drop,
    /// One bit of the signature flipped.
    Forge,
    /// Held back until the first epoch has reached the joiner.
    AfterFirstEpoch,
}

/// A joiner's end of the hub as a Bluetooth link: it proves the door key
/// (as a QUIC welcome would), and handles `HostKey` as `bind` says.
struct DoorClient {
    inner: LoopbackClient,
    door: HostIdentity,
    bind: Bind,
    held: Option<Vec<u8>>,
    release: Option<Vec<u8>>,
}

impl DoorClient {
    fn new(inner: LoopbackClient, door: &Keys, bind: Bind) -> DoorClient {
        let door = HostIdentity {
            name: "Bluetooth game".into(),
            pubkey: door.public_key().to_hex(),
            npub: String::new(),
            attestation: None,
            inbox_relays: Vec::new(),
        };
        DoorClient { inner, door, bind, held: None, release: None }
    }
}

impl ClientTransport for DoorClient {
    fn poll(&mut self) -> Option<ClientNetEvent> {
        if let Some(b) = self.release.take() {
            return Some(ClientNetEvent::Reliable(b));
        }
        loop {
            let ev = self.inner.poll()?;
            let msg = match &ev {
                ClientNetEvent::Reliable(b) => proto::decode::<ToClient>(b).ok(),
                _ => None,
            };
            match (ev, msg) {
                (ClientNetEvent::Connected { host: None }, _) => {
                    return Some(ClientNetEvent::Connected { host: Some(self.door.clone()) });
                }
                (ClientNetEvent::Reliable(b), Some(ToClient::HostKey { runtime, mut sig })) => match self.bind {
                    Bind::Pass => return Some(ClientNetEvent::Reliable(b)),
                    Bind::Drop => continue,
                    Bind::Forge => {
                        sig[0] ^= 1;
                        return Some(ClientNetEvent::Reliable(proto::encode(&ToClient::HostKey { runtime, sig }).unwrap()));
                    }
                    Bind::AfterFirstEpoch => {
                        self.held = Some(b);
                        continue;
                    }
                },
                (ClientNetEvent::Reliable(b), Some(ToClient::Epoch { .. })) if self.held.is_some() => {
                    self.release = self.held.take();
                    return Some(ClientNetEvent::Reliable(b));
                }
                (ev, _) => return Some(ev),
            }
        }
    }
    fn send_reliable(&mut self, bytes: Vec<u8>) {
        self.inner.send_reliable(bytes)
    }
    fn send_lossy(&mut self, bytes: Vec<u8>) {
        self.inner.send_lossy(bytes)
    }
    fn rtt_ms(&self) -> Option<u32> {
        self.inner.rtt_ms()
    }
    fn close(&mut self) {
        self.inner.close()
    }
}

/// The Bluetooth joiner of the test above, with the door: its link proves only
/// the door key, so the host seat cannot be Present until the host's
/// `HostKey` (sent with the seat, after Accept) binds the runtime key to it.
/// Then both sides go Checking -> Present as before.
#[test]
fn an_accepted_bluetooth_joiner_binds_the_host_key_then_goes_straight_to_present() {
    use SeatPresenceState::*;
    let door = Keys::generate();
    let mut l = Lobby::with_door(door.public_key().to_bytes());
    l.join_host_seat();
    let j = l.join_door(&door, Bind::Pass);
    assert_eq!(l.sessions[j].host_identity().unwrap().pubkey, door.public_key().to_hex());
    assert_ne!(door.public_key().to_bytes(), l.hk, "the door key is not the host key");
    l.run(3_000);
    assert_eq!(l.host.player_count(), 1, "not seated before the Accept");
    assert_eq!(l.sessions[j].host_key(), None, "no host key before the Accept");
    l.accept_the_one_waiting();
    let mut present_at = None;
    for step in 0..(4_000 / STEP_MS) {
        l.step(STEP_MS);
        let joiner = &l.sessions[j];
        if joiner.host_key().is_none() {
            assert_ne!(joiner.seat_presence(0), Present, "the host seat was Present before the binding");
        }
        if joiner.my_slot().is_some() {
            assert_eq!(joiner.host_key(), Some(l.hk), "the binding comes before the seat");
            if joiner.lobby().is_some_and(|v| v.players.iter().any(|p| p.slot == 0)) {
                assert_ne!(joiner.seat_presence(0), Unverified, "the joiner saw the host Unverified {} ms after Accept", step * STEP_MS);
            }
        }
        if present_at.is_none() && l.all_see(&[0, 1], Present) {
            present_at = Some(step * STEP_MS);
        }
    }
    assert!(l.all_see(&[0, 1], Present), "{:?}", [l.state(0, 1), l.state(j, 0)]);
    assert!(present_at.is_some_and(|t| t < 2_000), "Present within a couple of round trips: {present_at:?}");
    let h = l.sessions[j].host_identity().unwrap();
    assert_eq!(presence::parse_hex32(&h.pubkey), Some(l.hk), "the host identity is the runtime key once bound");
    assert!(!l.sessions[j].host_problem());
}

/// No binding, or a forged one: the joiner is seated, but it knows no host
/// key, so no seat is ever proven to it (a forgery is also a host problem).
#[test]
fn a_missing_or_forged_host_key_leaves_every_seat_unverified() {
    for bind in [Bind::Drop, Bind::Forge] {
        let door = Keys::generate();
        let mut l = Lobby::with_door(door.public_key().to_bytes());
        l.join_host_seat();
        let j = l.join_door(&door, bind);
        l.run(500);
        l.accept_the_one_waiting();
        l.run(3_000);
        let joiner = &l.sessions[j];
        assert!(joiner.my_slot().is_some(), "{bind:?}: seated all the same");
        assert_eq!(joiner.host_key(), None, "{bind:?}");
        for slot in 0..2 {
            assert_eq!(joiner.seat_presence(slot), SeatPresenceState::Unverified, "{bind:?}: slot {slot}");
        }
        assert_eq!(joiner.host_problem(), bind == Bind::Forge, "{bind:?}");
    }
}

/// The binding lands after the first epoch (held back on the link): that
/// epoch had no digest when it came, and is signed once the host key is
/// known, so the host sees the joiner Present without waiting for the next
/// heartbeat or nonce roll (5 s).
#[test]
fn an_epoch_from_before_the_binding_is_signed_once_it_lands() {
    let door = Keys::generate();
    let mut l = Lobby::with_door(door.public_key().to_bytes());
    l.join_host_seat();
    let j = l.join_door(&door, Bind::AfterFirstEpoch);
    l.run(500);
    l.accept_the_one_waiting();
    let mut present_at = None;
    for step in 0..(3_000 / STEP_MS) {
        l.step(STEP_MS);
        if present_at.is_none() && l.state(0, 1) == SeatPresenceState::Present {
            present_at = Some(step * STEP_MS);
        }
    }
    assert_eq!(l.sessions[j].host_key(), Some(l.hk));
    assert!(present_at.is_some(), "the host never saw the joiner Present: {:?}", l.state(0, 1));
    assert!(!l.sessions[j].host_problem());
}

#[test]
fn eight_seats_fit_the_wire_and_are_all_present() {
    let mut l = Lobby::new(true);
    l.join_host_seat();
    for i in 1..8 {
        l.join(&format!("P{i}"), true, LoopbackConfig::PERFECT);
    }
    l.run(1_500);
    assert_eq!(l.host.player_count(), 8);
    assert!(l.all_see(&(0..8).collect::<Vec<_>>(), SeatPresenceState::Present));
}

// ─── A scripted peer: a hostile host or a hostile client ────────────────────

/// The host end of the hub, driven by hand.
struct RawHost {
    host: LoopbackHost,
}

impl RawHost {
    fn pump(&mut self) -> Vec<(u32, ToHost)> {
        let mut out = Vec::new();
        while let Some(ev) = self.host.poll() {
            match ev {
                HostNetEvent::Joined { peer, .. } => out.push((peer, ToHost::Ready(false))),
                HostNetEvent::Reliable { peer, bytes } => {
                    if let Ok(m) = proto::decode::<ToHost>(&bytes) {
                        out.push((peer, m));
                    }
                }
                _ => {}
            }
        }
        out
    }

    fn send(&mut self, peer: u32, m: &ToClient) {
        self.host.send_reliable(peer, proto::encode(m).unwrap());
    }
}

/// The name a scripted lobby gives the seat in `slot` (Bob sits in slot 1).
fn name_of(slot: u8) -> String {
    if slot == 1 { "Bob".to_string() } else { format!("S{slot}") }
}

struct Viewer {
    t: Arc<AtomicU64>,
    raw: RawHost,
    bob: ClientSession,
    peer: u32,
    /// Bob's latest nonce (his `Hello` one, then each `Fresh`) and when the
    /// host end saw it (a step or so after Bob made it).
    nonce: [u8; 32],
    nonce_at: u64,
    bob_key: [u8; 32],
    /// What Bob has sent the host.
    sent: Vec<ToHost>,
    /// Every event Bob's session has raised.
    events: Vec<SessionEvent>,
}

fn bob_pk_and_signer() -> ([u8; 32], PresenceSigner) {
    signer_from_keys(&Keys::generate())
}

impl Viewer {
    /// Bob connects to a scripted host whose key is `hk` and sends his Hello.
    fn new(hk: [u8; 32], bob_pk: [u8; 32], bob_signer: Option<PresenceSigner>) -> Viewer {
        let (clock, t) = LoopClock::manual();
        let hub = LoopbackHub::new(clock, 9);
        let raw = RawHost { host: hub.host() };
        let mut bob = ClientSession::new(Box::new(hub.connect_as(LoopbackConfig::PERFECT, persona_of(bob_pk))), "Bob", 1);
        bob.set_host_pubkey(hk);
        if let Some(s) = bob_signer {
            bob.set_presence_signer(bob_pk, s);
        }
        let mut v = Viewer { t, raw, bob, peer: 0, nonce: [0; 32], nonce_at: 0, bob_key: bob_pk, sent: Vec::new(), events: Vec::new() };
        for _ in 0..10 {
            v.step(STEP_MS);
            if v.peer != 0 && v.nonce != [0; 32] {
                break;
            }
        }
        assert!(v.peer != 0 && v.nonce != [0; 32], "Bob said hello");
        v
    }

    fn now(&self) -> u64 {
        self.t.load(Ordering::Relaxed)
    }

    fn step(&mut self, ms: u64) {
        let now = self.now() + ms;
        self.t.store(now, Ordering::Relaxed);
        let evs = self.bob.update(now);
        self.events.extend(evs);
        for (peer, m) in self.raw.pump() {
            self.peer = peer;
            if let ToHost::Hello { nonce, .. } | ToHost::Fresh { nonce } = &m {
                self.nonce = *nonce;
                self.nonce_at = self.now();
            }
            self.sent.push(m);
        }
    }

    fn run(&mut self, ms: u64) {
        for _ in 0..ms / STEP_MS {
            self.step(STEP_MS);
        }
    }

    fn send(&mut self, m: ToClient) {
        self.raw.send(self.peer, &m);
    }

    /// Welcome Bob into `bob_slot` and show him a lobby with these seats
    /// (slot, key); `host_slot` is the host's.
    fn seat(&mut self, bob_slot: u8, seats: &[(u8, [u8; 32])], host_slot: Option<u8>) {
        self.send(ToClient::Welcome { slot: bob_slot });
        for &(slot, pk) in seats {
            self.send(ToClient::Persona { slot, pubkey: Some(pk), part: 0, parts: 0, bytes: Vec::new(), inbox_relays: Vec::new() });
        }
        self.send(ToClient::Lobby(LobbyView {
            room_name: "Evil".into(),
            players: seats
                .iter()
                .map(|&(slot, _)| LobbyPlayer { slot, name: name_of(slot), style: twang_session::Style::palette(slot), ready: false, link: LinkKind::Direct, rtt_ms: None, handicap: 10, bot: false })
                .collect(),
            pending: Vec::new(),
            host_slot,
        }));
        self.run(20);
    }

    fn presences_sent(&self) -> usize {
        self.sent.iter().filter(|m| matches!(m, ToHost::Presence { .. })).count()
    }
}

/// A hostile host injects a seat carrying a real friend's key who is not
/// connected: its `Persona` and `Epoch` entry are relayed, plus signatures
/// replayed from earlier. The viewer never shows it present.
#[test]
fn ghost_seat_with_a_real_key_and_replayed_signatures_stays_unverified() {
    let host_keys = Keys::generate();
    let (hk, host_sign) = signer_from_keys(&host_keys);
    let (sam_pk, sam_sign) = bob_pk_and_signer();
    let (bob_pk, bob_sign) = bob_pk_and_signer();
    let mut v = Viewer::new(hk, bob_pk, Some(bob_sign));
    v.seat(1, &[(0, hk), (1, bob_pk), (2, sam_pk)], Some(0));

    // Sam really signed an earlier epoch (of this host, with other nonces).
    let old = vec![
        member(0, hk, [1; 32]),
        member(2, sam_pk, [7; 32]),
    ];
    let old_sig = sam_sign(&presence::digest(&hk, 1, &old));

    let members = vec![
        member(0, hk, [1; 32]),
        member(1, bob_pk, v.nonce),
        member(2, sam_pk, [2; 32]),
    ];
    v.send(ToClient::Epoch { epoch_id: 2, members: members.clone() });
    // The host's own seat is genuinely signed; Sam's signatures are replays:
    // the old epoch's id, the old signature under the new id, and Sam's
    // signature over some other digest.
    let d = presence::digest(&hk, 2, &members);
    v.send(ToClient::SeatPresence { slot: 0, epoch_id: 2, sig: host_sign(&d) });
    v.send(ToClient::SeatPresence { slot: 2, epoch_id: 1, sig: old_sig });
    v.send(ToClient::SeatPresence { slot: 2, epoch_id: 2, sig: old_sig });
    v.send(ToClient::SeatPresence { slot: 2, epoch_id: 2, sig: sam_sign(&[0x55; 32]) });
    v.run(50);

    // Bob signed (his entry is right) and the host relays his signature.
    assert_eq!(v.presences_sent(), 1);
    let bob_sig = v.sent.iter().find_map(|m| if let ToHost::Presence { sig, .. } = m { Some(*sig) } else { None }).unwrap();
    v.send(ToClient::SeatPresence { slot: 1, epoch_id: 2, sig: bob_sig });
    v.run(50);

    assert_eq!(v.bob.seat_presence(0), SeatPresenceState::Present);
    assert_eq!(v.bob.seat_presence(1), SeatPresenceState::Present);
    assert_eq!(v.bob.seat_presence(2), SeatPresenceState::Checking, "never present; still inside the window");
    v.run(5_000);
    assert_eq!(v.bob.seat_presence(2), SeatPresenceState::Unverified, "the ghost stays unverified");
    assert_eq!(v.bob.seat_presence(0), SeatPresenceState::Present);
    assert!(!v.bob.host_problem());
}

/// The epoch does not seat Bob correctly: he refuses to sign, and every seat
/// is unverified to him.
#[test]
fn an_epoch_that_misseats_the_viewer_gets_no_signature_and_no_trust() {
    let (hk, host_sign) = signer_from_keys(&Keys::generate());
    let (sam_pk, _) = bob_pk_and_signer();
    let mk = member;
    type Build = Box<dyn Fn(&[u8; 32], [u8; 32]) -> Vec<EpochMember>>;
    let cases: Vec<(&str, Build)> = vec![
        ("without his nonce", Box::new(move |_n, bob| vec![mk(0, hk, [1; 32]), mk(1, bob, [0xAB; 32])])),
        ("wrong slot", Box::new(move |n, bob| vec![mk(0, hk, [1; 32]), mk(2, bob, *n)])),
        ("wrong pubkey", Box::new(move |n, _bob| vec![mk(0, hk, [1; 32]), mk(1, sam_pk, *n)])),
        ("not seated at all", Box::new(move |_n, _bob| vec![mk(0, hk, [1; 32])])),
        ("seated twice", Box::new(move |n, bob| vec![mk(0, hk, [1; 32]), mk(1, bob, *n), mk(1, bob, *n)])),
        ("unsorted", Box::new(move |n, bob| vec![mk(1, bob, *n), mk(0, hk, [1; 32])])),
    ];
    for (what, build) in cases {
        let (bob_pk, bob_sign) = bob_pk_and_signer();
        let mut v = Viewer::new(hk, bob_pk, Some(bob_sign));
        v.seat(1, &[(0, hk), (1, bob_pk)], Some(0));
        let members = build(&v.nonce, bob_pk);
        let d = presence::digest(&hk, 2, &members);
        v.send(ToClient::Epoch { epoch_id: 2, members });
        v.send(ToClient::SeatPresence { slot: 0, epoch_id: 2, sig: host_sign(&d) });
        v.run(100);
        assert_eq!(v.presences_sent(), 0, "Bob must not sign an epoch {what}");
        assert!(v.bob.host_problem(), "{what}");
        for slot in 0..3 {
            assert_eq!(v.bob.seat_presence(slot), SeatPresenceState::Unverified, "{what}, seat {slot}");
        }
        v.run(6_000);
        assert_eq!(v.bob.seat_presence(0), SeatPresenceState::Unverified, "{what}");
    }
}

#[test]
fn an_epoch_is_only_accepted_once_and_must_be_newer() {
    let (hk, host_sign) = signer_from_keys(&Keys::generate());
    let (bob_pk, bob_sign) = bob_pk_and_signer();
    let mut v = Viewer::new(hk, bob_pk, Some(bob_sign));
    v.seat(1, &[(0, hk), (1, bob_pk)], Some(0));
    let good = vec![member(0, hk, [1; 32]), member(1, bob_pk, v.nonce)];
    v.send(ToClient::Epoch { epoch_id: 5, members: good.clone() });
    v.run(30);
    assert_eq!(v.presences_sent(), 1);
    // The same id again, or an older one, is ignored (no second signature, no reset).
    let other = vec![member(0, hk, [9; 32]), good[1]];
    v.send(ToClient::Epoch { epoch_id: 5, members: other.clone() });
    v.send(ToClient::Epoch { epoch_id: 4, members: other });
    v.run(30);
    assert_eq!(v.presences_sent(), 1);
    assert_eq!(v.bob.presence_epoch(), Some(5));
    let d = presence::digest(&hk, 5, &good);
    v.send(ToClient::SeatPresence { slot: 0, epoch_id: 5, sig: host_sign(&d) });
    v.run(30);
    assert_eq!(v.bob.seat_presence(0), SeatPresenceState::Present);
}

// ─── Hostile clients ────────────────────────────────────────────────────────

/// A forged or garbage signature is dropped by the host and never relayed;
/// the forger is unverified to everyone, and honest seats are unaffected.
#[test]
fn forged_and_garbage_signatures_are_dropped_and_marked_unverified() {
    let mut l = Lobby::new(true);
    l.join_host_seat();
    let ava = l.join("Ava", true, LoopbackConfig::PERFECT);

    // Mallory: a real key, but her "signer" returns garbage.
    let (m_pk, _) = bob_pk_and_signer();
    let mut mal = ClientSession::new(Box::new(l.hub.connect_as(LoopbackConfig::PERFECT, persona_of(m_pk))), "Mal", 2);
    mal.set_host_pubkey(l.hk);
    mal.set_presence_signer(m_pk, Box::new(|_d: &[u8; 32]| [0x42; 64]));
    l.sessions.push(mal);
    let mal_i = l.sessions.len() - 1;
    l.run(1_000);

    // Eve: signs the right digest, but with someone else's key.
    let (e_pk, _) = bob_pk_and_signer();
    let (_, other_sign) = bob_pk_and_signer();
    let mut eve = ClientSession::new(Box::new(l.hub.connect_as(LoopbackConfig::PERFECT, persona_of(e_pk))), "Eve", 3);
    eve.set_host_pubkey(l.hk);
    eve.set_presence_signer(e_pk, other_sign);
    l.sessions.push(eve);
    let eve_i = l.sessions.len() - 1;
    l.run(1_500);

    assert!(l.host.counters().bad_input >= 2, "both forgeries counted: {}", l.host.counters().bad_input);
    assert_eq!(l.host.player_count(), 4, "a bad signature alone is not a kick");
    let (mal_slot, eve_slot) = (l.sessions[mal_i].my_slot().unwrap(), l.sessions[eve_i].my_slot().unwrap());
    let ava_slot = l.sessions[ava].my_slot().unwrap();
    for viewer in 0..4 {
        assert_eq!(l.state(viewer, 0), SeatPresenceState::Present, "host seat, viewer {viewer}");
        assert_eq!(l.state(viewer, ava_slot), SeatPresenceState::Present, "Ava, viewer {viewer}");
        assert_ne!(l.state(viewer, mal_slot), SeatPresenceState::Present, "Mallory, viewer {viewer}");
        assert_ne!(l.state(viewer, eve_slot), SeatPresenceState::Present, "Eve, viewer {viewer}");
    }
    l.run(5_000);
    for viewer in 0..4 {
        assert_eq!(l.state(viewer, mal_slot), SeatPresenceState::Unverified);
        assert_eq!(l.state(viewer, eve_slot), SeatPresenceState::Unverified);
        assert_eq!(l.state(viewer, ava_slot), SeatPresenceState::Present);
    }
}

fn hostile_client(l: &mut Lobby, pk: [u8; 32]) -> LoopbackClient {
    let mut c = l.hub.connect_as(LoopbackConfig::PERFECT, persona_of(pk));
    l.run(30);
    while c.poll().is_some() {}
    c.send_reliable(proto::encode(&ToHost::Hello { name: "Flood".into(), style: twang_session::Style::palette(0), nonce: [3; 32] }).unwrap());
    l.run(60);
    c
}

fn kicked(c: &mut LoopbackClient) -> bool {
    std::iter::from_fn(|| c.poll()).any(|e| matches!(e, ClientNetEvent::Disconnected { .. }))
}

/// Stale is not hostile: an older epoch is ignored silently, a repeat or a
/// future id is a bad message, and 20 bad messages are a kick.
#[test]
fn repeated_or_future_presence_is_a_bad_message_and_a_flood_is_kicked() {
    let mut l = Lobby::new(true);
    l.join_host_seat();
    l.join("Ava", true, LoopbackConfig::PERFECT);
    l.run(1_500);
    let current = l.host.epoch_id();
    assert!(current >= 2);
    let msg = |id: u32| proto::encode(&ToHost::Presence { epoch_id: id, sig: [1; 64] }).unwrap();
    let (pk, _) = bob_pk_and_signer();

    // An old epoch, once, then older still: never counted (the ids must increase).
    let mut c = hostile_client(&mut l, pk);
    let before = l.host.counters().bad_input;
    c.send_reliable(msg(current - 1));
    l.run(50);
    assert_eq!(l.host.counters().bad_input, before, "one stale presence is nothing");
    // The same id again, or a lower one: bad.
    c.send_reliable(msg(current - 1));
    c.send_reliable(msg(1));
    l.run(50);
    assert!(l.host.counters().bad_input >= before + 2);
    assert!(!kicked(&mut c));

    // A flood of repeats is a kick (the existing bad-message limit).
    for _ in 0..25 {
        c.send_reliable(msg(current - 1));
    }
    l.run(50);
    assert!(kicked(&mut c), "disconnected");

    // Future epochs are bad too.
    let mut f = hostile_client(&mut l, pk);
    let before = l.host.counters().bad_input;
    for i in 0..25 {
        f.send_reliable(msg(l.host.epoch_id() + 100 + i));
    }
    l.run(50);
    assert!(l.host.counters().bad_input >= before + 20);
    assert!(kicked(&mut f), "disconnected");
}

// ─── Epochs ─────────────────────────────────────────────────────────────────

#[test]
fn join_leave_kick_and_back_to_lobby_start_a_new_epoch() {
    let mut l = Lobby::new(true);
    l.join_host_seat();
    let link = LoopbackConfig { latency_ms: 30, jitter_ms: 0, lossy_loss: 0.0 };
    let ava = l.join("Ava", true, link);
    l.run(1_500);
    let e1 = l.host.epoch_id();
    assert!(e1 >= 2, "host seat and Ava each changed the set (coalesced to one per 500 ms)");
    assert!(l.all_see(&[0, 1], SeatPresenceState::Present));

    // Ben joins: a new epoch. His seat is new, so it is Checking for the others
    // until its signature comes round; the old seats are not Checking (that
    // window is never renewed) and are present again after the round trip.
    l.join("Ben", true, link);
    let mut saw_new_seat_checking = false;
    for _ in 0..400 {
        l.step(5);
        saw_new_seat_checking |= l.state(ava, 2) == SeatPresenceState::Checking;
        assert_ne!(l.state(ava, 0), SeatPresenceState::Checking, "old seats never go back to checking");
    }
    assert!(saw_new_seat_checking);
    let e2 = l.host.epoch_id();
    assert!(e2 > e1);
    assert!(l.all_see(&[0, 1, 2], SeatPresenceState::Present));

    // Ben leaves: another epoch.
    l.sessions[2].leave();
    l.run(1_500);
    let e3 = l.host.epoch_id();
    assert!(e3 > e2);
    assert_eq!(l.host.player_count(), 2);
    assert_eq!(l.state(ava, 0), SeatPresenceState::Present);
    assert_eq!(l.state(0, 1), SeatPresenceState::Present);

    // Kick Ava: a new epoch for the host seat alone.
    l.host.kick(1);
    l.run(1_500);
    assert!(l.host.epoch_id() > e3);
    assert_eq!(l.state(0, 0), SeatPresenceState::Present);

    // Back to lobby: yet another.
    let e4 = l.host.epoch_id();
    l.host.to_lobby();
    l.run(1_500);
    assert!(l.host.epoch_id() > e4);
    assert_eq!(l.state(0, 0), SeatPresenceState::Present);
}

/// The host's heartbeat keeps seats present in a quiet lobby; membership
/// never changes, yet the epoch id keeps rising and nobody expires.
#[test]
fn the_host_heartbeat_keeps_a_quiet_lobby_present() {
    let mut l = Lobby::new(true);
    l.join_host_seat();
    l.join("Ava", true, LoopbackConfig::PERFECT);
    l.join("Ben", true, LoopbackConfig::PERFECT);
    l.run(1_500);
    let e0 = l.host.epoch_id();
    let (mut samples, mut present) = (0, 0);
    for _ in 0..(45_000 / STEP_MS) {
        l.step(STEP_MS);
        samples += 1;
        present += l.all_see(&[0, 1, 2], SeatPresenceState::Present) as u32;
    }
    assert!(l.host.epoch_id() >= e0 + 8, "A15: a 5 s heartbeat, heartbeat epochs: {} -> {}", e0, l.host.epoch_id());
    // The previous epoch bridges the round trip after each heartbeat.
    assert_eq!(present, samples, "A9: never a blip, present in {present} of {samples} samples");
    assert!(l.all_see(&[0, 1, 2], SeatPresenceState::Present));
}

/// A slow honest player is not kicked by join/leave churn: every one of Bob's
/// signatures arrives after a newer epoch, yet nothing is counted against him.
#[test]
fn a_slow_honest_player_survives_join_leave_churn() {
    let mut l = Lobby::new(true);
    l.join_host_seat();
    let slow = LoopbackConfig { latency_ms: 300, jitter_ms: 0, lossy_loss: 0.0 };
    let bob = l.join("Bob", true, slow);
    l.run(3_000);
    assert_eq!(l.state(bob, 0), SeatPresenceState::Present);
    let bad_before = l.host.counters().bad_input;
    let e_before = l.host.epoch_id();

    let mut churn: Vec<(ClientSession, u64)> = Vec::new();
    let mut next_join = l.now();
    let end = l.now() + 20_000;
    while l.now() < end {
        if l.now() >= next_join {
            let c = ClientSession::new(Box::new(l.hub.connect(LoopbackConfig::PERFECT)), "Churn", 3);
            churn.push((c, l.now()));
            next_join += 110;
        }
        l.step(10);
        let now = l.now();
        for (c, born) in churn.iter_mut() {
            c.update(now);
            if now >= *born + 50 && !matches!(c.phase(), ClientPhase::Disconnected(_)) {
                c.leave();
            }
        }
        churn.retain(|(_, born)| now < *born + 200);
    }
    assert!(l.host.epoch_id() >= e_before + 20, "the lobby churned: {} epochs", l.host.epoch_id() - e_before);
    assert_eq!(l.host.player_count(), 2, "Bob was not kicked");
    assert_eq!(l.host.counters().bad_input, bad_before, "nothing counted against him");
    assert!(!matches!(l.sessions[bob].phase(), ClientPhase::Disconnected(_)));
    // When the churn stops he is verified again.
    l.run(4_000);
    assert_eq!(l.state(bob, 0), SeatPresenceState::Present);
    assert_eq!(l.state(0, 1), SeatPresenceState::Present);
}

// ─── Scripted hostile hosts, one test per check ────────────────

/// Bob's own epoch entry, for building member lists.
fn member(slot: u8, pubkey: [u8; 32], nonce: [u8; 32]) -> EpochMember {
    EpochMember { slot, pubkey, nonce, info: presence::info_hash(&name_of(slot), &[]) }
}

/// The seat's epoch key is not the key its `Persona` shows (a real
/// friend's), even though the epoch key signed validly.
#[test]
fn a_persona_key_that_is_not_the_epoch_key_is_never_present() {
    let (hk, host_sign) = signer_from_keys(&Keys::generate());
    let (sam_pk, _) = bob_pk_and_signer(); // the friend whose persona is shown
    let (att_pk, att_sign) = bob_pk_and_signer(); // the attacker's key
    let (bob_pk, bob_sign) = bob_pk_and_signer();
    let mut v = Viewer::new(hk, bob_pk, Some(bob_sign));
    v.seat(1, &[(0, hk), (1, bob_pk), (2, sam_pk)], Some(0));
    let members = vec![member(0, hk, [1; 32]), member(1, bob_pk, v.nonce), member(2, att_pk, [2; 32])];
    let d = presence::digest(&hk, 2, &members);
    v.send(ToClient::Epoch { epoch_id: 2, members });
    v.send(ToClient::SeatPresence { slot: 0, epoch_id: 2, sig: host_sign(&d) });
    v.send(ToClient::SeatPresence { slot: 2, epoch_id: 2, sig: att_sign(&d) });
    v.run(100);
    assert_eq!(v.bob.seat_presence(0), SeatPresenceState::Present, "the rest of the lobby is fine");
    assert_ne!(v.bob.seat_presence(2), SeatPresenceState::Present, "Sam's persona on the attacker's key");
    v.run(6_000);
    assert_eq!(v.bob.seat_presence(2), SeatPresenceState::Unverified);
}

/// Sam signed an epoch listing the name and relays `signed_*`; the host
/// shows Bob `shown_*` for his seat. Returns how Bob sees Sam once everything
/// has been relayed, and a few seconds later.
fn sam_shown_as(signed_name: &str, signed_relays: &[&str], shown_name: &str, shown_relays: &[&str]) -> (SeatPresenceState, SeatPresenceState) {
    let strs = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let (hk, host_sign) = signer_from_keys(&Keys::generate());
    let (sam_pk, sam_sign) = bob_pk_and_signer();
    let (bob_pk, bob_sign) = bob_pk_and_signer();
    let mut v = Viewer::new(hk, bob_pk, Some(bob_sign));
    v.seat(1, &[(0, hk), (1, bob_pk), (2, sam_pk)], Some(0));
    // What the host shows for Sam: his relays on his persona, his name in the lobby.
    v.send(ToClient::Persona { slot: 2, pubkey: Some(sam_pk), part: 0, parts: 0, bytes: Vec::new(), inbox_relays: strs(shown_relays) });
    v.send(ToClient::Lobby(LobbyView {
        room_name: "Evil".into(),
        players: (0..3)
            .map(|slot| LobbyPlayer {
                slot,
                name: if slot == 2 { shown_name.to_string() } else { name_of(slot) },
                style: twang_session::Style::palette(slot),
                ready: false,
                link: LinkKind::Direct,
                rtt_ms: None,
                handicap: 10,
                bot: false,
            })
            .collect(),
        pending: Vec::new(),
        host_slot: Some(0),
    }));
    // What Sam signed.
    let sam = EpochMember { slot: 2, pubkey: sam_pk, nonce: [2; 32], info: presence::info_hash(signed_name, &strs(signed_relays)) };
    let members = vec![member(0, hk, [1; 32]), member(1, bob_pk, v.nonce), sam];
    let d = presence::digest(&hk, 2, &members);
    v.send(ToClient::Epoch { epoch_id: 2, members });
    v.send(ToClient::SeatPresence { slot: 0, epoch_id: 2, sig: host_sign(&d) });
    v.send(ToClient::SeatPresence { slot: 2, epoch_id: 2, sig: sam_sign(&d) });
    v.run(100);
    assert_eq!(v.bob.seat_presence(0), SeatPresenceState::Present, "the rest of the lobby is fine");
    assert!(!v.bob.host_problem());
    let soon = v.bob.seat_presence(2);
    v.run(6_000);
    (soon, v.bob.seat_presence(2))
}

/// A host that forwards a seat's relays unchanged is believed.
#[test]
fn a_seat_whose_name_and_relays_arrive_as_signed_is_present() {
    let relays = ["wss://relay.sam.example/v1", "wss://two.example"];
    let (soon, later) = sam_shown_as("S2", &relays, "S2", &relays);
    assert_eq!(soon, SeatPresenceState::Present);
    assert_eq!(later, SeatPresenceState::Present);
}

/// The host forwards other relays than the seat sent, to
/// redirect the viewer's future invites. The seat is Unverified at once, so
/// nothing can be recorded in the played-with book.
#[test]
fn a_host_that_forwards_altered_relays_makes_the_seat_unverified() {
    let signed = ["wss://relay.sam.example/v1"];
    for shown in [&["wss://attacker.example/v1"][..], &[][..], &["wss://relay.sam.example/v1", "wss://attacker.example/v1"][..]] {
        let (soon, later) = sam_shown_as("S2", &signed, "S2", shown);
        assert_eq!(soon, SeatPresenceState::Unverified, "shown {shown:?}");
        assert_eq!(later, SeatPresenceState::Unverified, "shown {shown:?}");
    }
}

/// The host renames a co-player: the lobby shows another name
/// than the seat sent.
#[test]
fn a_host_that_forwards_an_altered_name_makes_the_seat_unverified() {
    let (soon, later) = sam_shown_as("Sam", &[], "Mum", &[]);
    assert_eq!((soon, later), (SeatPresenceState::Unverified, SeatPresenceState::Unverified));
    // ... and with the right name it is Present (the case above is not just a broken rig).
    assert_eq!(sam_shown_as("Sam", &[], "Sam", &[]).0, SeatPresenceState::Present);
}

/// Bob signs for his own name and relays only. An epoch that seats him
/// under another name, or with relays he did not send, gets no signature.
#[test]
fn an_epoch_that_lists_my_name_or_relays_wrongly_gets_no_signature() {
    let (hk, host_sign) = signer_from_keys(&Keys::generate());
    let mut bad = vec![
        ("renamed", presence::info_hash("Robert", &[])),
        ("relays added", presence::info_hash("Bob", &["wss://attacker.example/v1".to_string()])),
    ];
    bad.push(("empty", [0u8; 32]));
    for (what, info) in bad {
        let (bob_pk, bob_sign) = bob_pk_and_signer();
        let mut v = Viewer::new(hk, bob_pk, Some(bob_sign));
        v.seat(1, &[(0, hk), (1, bob_pk)], Some(0));
        let members = vec![member(0, hk, [1; 32]), EpochMember { info, ..member(1, bob_pk, v.nonce) }];
        let d = presence::digest(&hk, 2, &members);
        v.send(ToClient::Epoch { epoch_id: 2, members });
        v.send(ToClient::SeatPresence { slot: 0, epoch_id: 2, sig: host_sign(&d) });
        v.run(100);
        assert_eq!(v.presences_sent(), 0, "{what}");
        assert!(v.bob.host_problem(), "{what}");
    }
}

/// On a real host: Bob's relays reach the epoch exactly as his link sent them, and he signs.
#[test]
fn a_real_host_lists_each_seats_name_and_relays_and_the_seat_signs_them() {
    let mut l = Lobby::new(true);
    l.join_host_seat();
    let relays = vec!["wss://relay.ava.example/v1".to_string()];
    let keys = Keys::generate();
    let (pk, sign) = signer_from_keys(&keys);
    let persona = Some(PeerPersona { pubkey: pk, attestation: Some("att".into()), inbox_relays: relays.clone() });
    let mut s = ClientSession::new(Box::new(l.hub.connect_as(LoopbackConfig::PERFECT, persona)), "Ava", 1);
    s.set_host_pubkey(l.hk);
    s.set_presence_signer(pk, sign);
    s.set_own_inbox_relays(Some("att"), &relays);
    l.sessions.push(s);
    l.run(1_500);
    assert!(l.all_see(&[0, 1], SeatPresenceState::Present));
    // The same joiner not telling its session its relays: the host's list is not what it sent, so no signature.
    let (pk2, sign2) = signer_from_keys(&Keys::generate());
    let persona = Some(PeerPersona { pubkey: pk2, attestation: Some("att".into()), inbox_relays: relays });
    let mut s = ClientSession::new(Box::new(l.hub.connect_as(LoopbackConfig::PERFECT, persona)), "Ben", 2);
    s.set_host_pubkey(l.hk);
    s.set_presence_signer(pk2, sign2);
    l.sessions.push(s);
    l.run(1_500);
    assert!(l.sessions[2].host_problem(), "the epoch lists relays this session never sent");
}

/// A joiner whose attestation the host does not accept (their clocks differ,
/// say) plays as a guest: the host forwards neither the attestation nor the
/// relays, and the joiner still signs, so its seat is proven and nobody is
/// told that something is wrong with the host.
#[test]
fn a_joiner_seated_as_a_guest_still_proves_its_seat() {
    let (hk, host_sign) = signer_from_keys(&Keys::generate());
    let (clock, t) = LoopClock::manual();
    let hub = LoopbackHub::new(clock, 5);
    let cfg = HostConfig { seed: Some(5), require_persona: Some(PersonaCheck::new(|p| if p.attestation.as_deref() == Some("good") { Ok(()) } else { Err("expired".into()) })), host_pubkey: Some(hk), nearby_guests: true, ..HostConfig::default() };
    let mut host = HostAuthority::new(Box::new(hub.host()), cfg);
    host.set_presence_signer(hk, host_sign);
    let relays = vec!["wss://relay.ava.example/v1".to_string()];
    let mut sessions: Vec<ClientSession> = Vec::new();
    for (i, (name, attestation)) in [("Ava", Some("stale")), ("Ben", Some("good")), ("Cat", None)].into_iter().enumerate() {
        let (pk, sign) = signer_from_keys(&Keys::generate());
        let persona = PeerPersona { pubkey: pk, attestation: attestation.map(Into::into), inbox_relays: if attestation.is_some() { relays.clone() } else { Vec::new() } };
        let mut s = ClientSession::new(Box::new(hub.connect_marked(LoopbackConfig::PERFECT, Some(persona), LinkPath::Lan, true)), name, i as u8);
        s.set_host_pubkey(hk);
        s.set_presence_signer(pk, sign);
        s.set_own_inbox_relays(attestation, &relays);
        s.dialled_nearby();
        sessions.push(s);
    }
    for now in (10..3_000).step_by(10) {
        t.store(now, std::sync::atomic::Ordering::Relaxed);
        host.update(now);
        for s in &mut sessions {
            s.update(now);
        }
    }
    for s in &sessions {
        assert!(!s.host_problem());
        for other in &sessions {
            assert_eq!(s.seat_presence(other.my_slot().unwrap()), SeatPresenceState::Present);
        }
        let shown = |i: usize| s.verified_persona(sessions[i].my_slot().unwrap()).cloned().unwrap();
        assert_eq!(shown(0).attestation, None, "the failed attestation goes no further than the host");
        assert!(shown(0).inbox_relays.is_empty());
        assert_eq!((shown(1).attestation.as_deref(), shown(1).inbox_relays), (Some(&b"good"[..]), relays.clone()));
        assert_eq!(shown(2).attestation, None);
    }
}

/// Only a host I dialled nearby, and that seated me as a guest, may leave my
/// relays out: online, or while it shows my attestation, it is a host problem.
#[test]
fn a_host_that_drops_my_relays_but_not_my_attestation_gets_no_signature() {
    let (hk, host_sign) = signer_from_keys(&Keys::generate());
    for (guest, nearby) in [(false, false), (true, false), (false, true), (true, true)] {
        let (bob_pk, bob_sign) = bob_pk_and_signer();
        let mut v = Viewer::new(hk, bob_pk, Some(bob_sign));
        v.bob.set_own_inbox_relays(Some("att"), &["wss://relay.bob.example/v1".to_string()]);
        if nearby {
            v.bob.dialled_nearby();
        }
        v.seat(1, &[(0, hk), (1, bob_pk)], Some(0));
        let bytes = if guest { Vec::new() } else { b"att".to_vec() };
        v.send(ToClient::Persona { slot: 1, pubkey: Some(bob_pk), part: 0, parts: !guest as u8, bytes, inbox_relays: Vec::new() });
        let members = vec![member(0, hk, [1; 32]), member(1, bob_pk, v.nonce)];
        let d = presence::digest(&hk, 2, &members);
        v.send(ToClient::Epoch { epoch_id: 2, members });
        v.send(ToClient::SeatPresence { slot: 0, epoch_id: 2, sig: host_sign(&d) });
        v.run(100);
        assert_eq!(v.presences_sent(), (guest && nearby) as usize, "guest {guest}, nearby {nearby}");
        assert_eq!(v.bob.host_problem(), !(guest && nearby), "guest {guest}, nearby {nearby}");
    }
}

/// An online host that tells Bob "you are a guest" and the others "here is
/// Bob's attestation, and he has no relays". Bob finds it out and does not
/// sign, so nobody sees his seat proven with his relays missing.
#[test]
fn an_online_host_cannot_drop_my_relays_by_calling_me_a_guest() {
    let (hk, host_sign) = signer_from_keys(&Keys::generate());
    let (bob_pk, bob_sign) = bob_pk_and_signer();
    let (ben_pk, ben_sign) = bob_pk_and_signer();
    let mut bob = Viewer::new(hk, bob_pk, Some(bob_sign));
    bob.bob.set_own_inbox_relays(Some("att"), &["wss://relay.bob.example/v1".to_string()]);
    let mut ben = Viewer::new(hk, ben_pk, Some(ben_sign));
    let seats = [(0, hk), (1, bob_pk), (2, ben_pk)];
    bob.seat(1, &seats, Some(0)); // the persona it shows Bob for his own seat has no attestation
    ben.seat(2, &seats, Some(0));
    ben.send(ToClient::Persona { slot: 1, pubkey: Some(bob_pk), part: 0, parts: 1, bytes: b"att".to_vec(), inbox_relays: Vec::new() });
    ben.run(20);
    // (Every viewer here plays under the name "Bob".)
    let bens = EpochMember { info: presence::info_hash("Bob", &[]), ..member(2, ben_pk, ben.nonce) };
    let members = vec![member(0, hk, [1; 32]), member(1, bob_pk, bob.nonce), bens];
    let d = presence::digest(&hk, 2, &members);
    for v in [&mut bob, &mut ben] {
        v.send(ToClient::Epoch { epoch_id: 2, members: members.clone() });
        v.send(ToClient::SeatPresence { slot: 0, epoch_id: 2, sig: host_sign(&d) });
        v.run(100);
    }
    assert!(bob.bob.host_problem(), "Bob is told");
    assert_eq!(bob.presences_sent(), 0, "and signs nothing the host could pass on");
    assert!(!ben.bob.host_problem());
    ben.run(6_000);
    assert_ne!(ben.bob.seat_presence(1), SeatPresenceState::Present);
    assert!(ben.bob.verified_persona(1).is_none());
}

/// The seat the lobby calls the host's must carry the key the transport
/// proved, whoever signed for it.
#[test]
fn a_host_seat_that_is_not_the_proven_host_key_is_never_present() {
    let (hk, _) = signer_from_keys(&Keys::generate());
    let (x_pk, x_sign) = bob_pk_and_signer();
    let (bob_pk, bob_sign) = bob_pk_and_signer();
    let mut v = Viewer::new(hk, bob_pk, Some(bob_sign));
    v.seat(1, &[(1, bob_pk), (2, x_pk)], Some(2));
    let members = vec![member(1, bob_pk, v.nonce), member(2, x_pk, [2; 32])];
    let d = presence::digest(&hk, 2, &members);
    v.send(ToClient::Epoch { epoch_id: 2, members });
    v.send(ToClient::SeatPresence { slot: 2, epoch_id: 2, sig: x_sign(&d) });
    v.run(100);
    assert_eq!(v.bob.seat_presence(2), SeatPresenceState::Unverified, "claimed host seat, wrong key");
    // The same seat, not claimed as the host's, is an ordinary present seat.
    let (bob2_pk, bob2_sign) = bob_pk_and_signer();
    let mut w = Viewer::new(hk, bob2_pk, Some(bob2_sign));
    w.seat(1, &[(1, bob2_pk), (2, x_pk)], None);
    let members = vec![member(1, bob2_pk, w.nonce), member(2, x_pk, [2; 32])];
    let d = presence::digest(&hk, 2, &members);
    w.send(ToClient::Epoch { epoch_id: 2, members });
    w.send(ToClient::SeatPresence { slot: 2, epoch_id: 2, sig: x_sign(&d) });
    w.run(100);
    assert_eq!(w.bob.seat_presence(2), SeatPresenceState::Present);
}

/// One key, one seat.
#[test]
fn a_duplicate_key_in_an_epoch_is_refused_by_signer_and_verifier() {
    let (hk, host_sign) = signer_from_keys(&Keys::generate());
    let (sam_pk, sam_sign) = bob_pk_and_signer();

    // The signer: Sam's key at his own slot and again at another.
    let sam_keys = Keys::generate();
    let (sam_pk2, sam_signer) = signer_from_keys(&sam_keys);
    let mut v = Viewer::new(hk, sam_pk2, Some(sam_signer));
    v.seat(1, &[(0, hk), (1, sam_pk2), (2, sam_pk2)], Some(0));
    let members = vec![member(0, hk, [1; 32]), member(1, sam_pk2, v.nonce), member(2, sam_pk2, v.nonce)];
    v.send(ToClient::Epoch { epoch_id: 2, members });
    v.run(100);
    assert_eq!(v.presences_sent(), 0, "no signature that could stretch to a second seat");
    assert!(v.bob.host_problem());

    // The verifier: someone else's key twice, both validly signed.
    let (bob_pk, bob_sign) = bob_pk_and_signer();
    let mut v = Viewer::new(hk, bob_pk, Some(bob_sign));
    v.seat(1, &[(0, hk), (1, bob_pk), (2, sam_pk), (3, sam_pk)], Some(0));
    let members = vec![member(0, hk, [1; 32]), member(1, bob_pk, v.nonce), member(2, sam_pk, [2; 32]), member(3, sam_pk, [2; 32])];
    let d = presence::digest(&hk, 2, &members);
    v.send(ToClient::Epoch { epoch_id: 2, members });
    v.send(ToClient::SeatPresence { slot: 0, epoch_id: 2, sig: host_sign(&d) });
    v.send(ToClient::SeatPresence { slot: 2, epoch_id: 2, sig: sam_sign(&d) });
    v.send(ToClient::SeatPresence { slot: 3, epoch_id: 2, sig: sam_sign(&d) });
    v.run(100);
    for slot in 0..4 {
        assert_eq!(v.bob.seat_presence(slot), SeatPresenceState::Unverified, "seat {slot}");
    }
    assert_eq!(v.presences_sent(), 0);
}

/// An honest host that finds two seats on one key leaves both out, and the
/// rest of the lobby is unaffected.
#[test]
fn an_honest_host_leaves_seats_sharing_a_key_out_of_the_epoch() {
    let mut l = Lobby::new(true);
    l.join_host_seat();
    let ava = l.join("Ava", true, LoopbackConfig::PERFECT);
    // The same install twice: one key, two connections.
    let twin_keys = Keys::generate();
    for name in ["Twin A", "Twin B"] {
        let (twin_pk, twin_signer) = signer_from_keys(&twin_keys);
        let mut s = ClientSession::new(Box::new(l.hub.connect_as(LoopbackConfig::PERFECT, persona_of(twin_pk))), name, 2);
        s.set_host_pubkey(l.hk);
        s.set_presence_signer(twin_pk, twin_signer);
        l.sessions.push(s);
        l.run(60);
    }
    l.run(1_500);
    assert_eq!(l.state(ava, 0), SeatPresenceState::Present);
    assert_eq!(l.state(0, 1), SeatPresenceState::Present);
    for viewer in [0, ava] {
        assert_ne!(l.state(viewer, 2), SeatPresenceState::Present);
        assert_ne!(l.state(viewer, 3), SeatPresenceState::Present);
    }
}

/// A seat is present for 15 s after the epoch it signed, then nothing.
#[test]
fn an_expired_epoch_makes_every_seat_unverified() {
    let (hk, host_sign) = signer_from_keys(&Keys::generate());
    let (bob_pk, bob_sign) = bob_pk_and_signer();
    let mut v = Viewer::new(hk, bob_pk, Some(bob_sign));
    v.seat(1, &[(0, hk), (1, bob_pk)], Some(0));
    let members = vec![member(0, hk, [1; 32]), member(1, bob_pk, v.nonce)];
    // The 15 s run from Bob's own nonce, not from the epoch's arrival.
    let sent_at = v.nonce_at;
    let d = presence::digest(&hk, 2, &members);
    v.send(ToClient::Epoch { epoch_id: 2, members });
    v.send(ToClient::SeatPresence { slot: 0, epoch_id: 2, sig: host_sign(&d) });
    v.run(150);
    assert_eq!(v.bob.seat_presence(0), SeatPresenceState::Present);
    while v.now() < sent_at + 14_000 {
        v.step(STEP_MS);
    }
    assert_eq!(v.bob.seat_presence(0), SeatPresenceState::Present, "still present at 14 s");
    while v.now() < sent_at + 16_000 {
        v.step(STEP_MS);
    }
    assert_eq!(v.bob.seat_presence(0), SeatPresenceState::Unverified, "expired by 16 s");
    // A new epoch that verifies brings it back.
    let members = vec![member(0, hk, [1; 32]), member(1, bob_pk, v.nonce)];
    let d = presence::digest(&hk, 3, &members);
    v.send(ToClient::Epoch { epoch_id: 3, members });
    v.send(ToClient::SeatPresence { slot: 0, epoch_id: 3, sig: host_sign(&d) });
    v.run(100);
    assert_eq!(v.bob.seat_presence(0), SeatPresenceState::Present);
}

/// Checking runs 5 s from when the seat first appeared; a host that keeps
/// issuing epochs cannot hold a never-signed seat in Checking.
#[test]
fn the_checking_window_is_not_renewed_by_later_epochs() {
    let (hk, host_sign) = signer_from_keys(&Keys::generate());
    let (ghost_pk, _) = bob_pk_and_signer();
    let (bob_pk, bob_sign) = bob_pk_and_signer();
    let mut v = Viewer::new(hk, bob_pk, Some(bob_sign));
    v.seat(1, &[(0, hk), (1, bob_pk), (2, ghost_pk)], Some(0));
    let appeared = v.now();
    let mut id = 2;
    let mut checked = (false, false);
    while v.now() < appeared + 30_000 {
        let members = vec![member(0, hk, [1; 32]), member(1, bob_pk, v.nonce), member(2, ghost_pk, [2; 32])];
        let d = presence::digest(&hk, id, &members);
        v.send(ToClient::Epoch { epoch_id: id, members });
        v.send(ToClient::SeatPresence { slot: 0, epoch_id: id, sig: host_sign(&d) });
        id += 1;
        let next = v.now() + 4_000;
        while v.now() < next {
            v.step(STEP_MS);
            let age = v.now() - appeared;
            let st = v.bob.seat_presence(2);
            if age < 4_900 {
                checked.0 |= st == SeatPresenceState::Checking;
            }
            if age > 5_200 {
                assert_eq!(st, SeatPresenceState::Unverified, "age {age} ms");
                checked.1 = true;
            }
            assert_ne!(st, SeatPresenceState::Present);
        }
    }
    assert!(checked.0 && checked.1);
}

/// A host that lied about my seat once is distrusted for the connection.
#[test]
fn host_problem_is_sticky() {
    let (hk, host_sign) = signer_from_keys(&Keys::generate());
    let (bob_pk, bob_sign) = bob_pk_and_signer();
    let mut v = Viewer::new(hk, bob_pk, Some(bob_sign));
    v.seat(1, &[(0, hk), (1, bob_pk)], Some(0));
    v.send(ToClient::Epoch { epoch_id: 2, members: vec![member(0, hk, [1; 32]), member(1, bob_pk, [0xEE; 32])] });
    v.run(50);
    assert!(v.bob.host_problem());
    // Now the host "behaves": a correct epoch changes nothing.
    let members = vec![member(0, hk, [1; 32]), member(1, bob_pk, v.nonce)];
    let d = presence::digest(&hk, 3, &members);
    v.send(ToClient::Epoch { epoch_id: 3, members });
    v.send(ToClient::SeatPresence { slot: 0, epoch_id: 3, sig: host_sign(&d) });
    v.run(100);
    assert!(v.bob.host_problem(), "sticky");
    assert_eq!(v.presences_sent(), 0, "and Bob signs nothing more for this host");
    assert_eq!(v.bob.seat_presence(0), SeatPresenceState::Unverified);
}

/// At most 4 epochs a second are looked at; the rest are ignored, without
/// calling it a host problem.
#[test]
fn a_flood_of_epochs_is_signed_at_most_four_a_second() {
    let (hk, _) = signer_from_keys(&Keys::generate());
    let (bob_pk, bob_sign) = bob_pk_and_signer();
    let mut v = Viewer::new(hk, bob_pk, Some(bob_sign));
    v.seat(1, &[(0, hk), (1, bob_pk)], Some(0));
    for id in 2..12 {
        v.send(ToClient::Epoch { epoch_id: id, members: vec![member(0, hk, [1; 32]), member(1, bob_pk, v.nonce)] });
    }
    v.run(100);
    assert_eq!(v.presences_sent(), presence::MAX_SIGNS_PER_SEC);
    assert!(!v.bob.host_problem());
    // A second later he looks at epochs again.
    v.run(1_100);
    v.send(ToClient::Epoch { epoch_id: 20, members: vec![member(0, hk, [1; 32]), member(1, bob_pk, v.nonce)] });
    v.run(50);
    assert_eq!(v.presences_sent(), presence::MAX_SIGNS_PER_SEC + 1);
}

/// The host key is `HostConfig::host_pubkey`; a signer for another key
/// signs nothing (the host seat stays unverified) instead of being picked.
#[test]
fn a_signer_for_a_different_key_than_the_host_key_signs_nothing() {
    let (clock, t) = LoopClock::manual();
    let hub = LoopbackHub::new(clock, 5);
    let (hk, _) = signer_from_keys(&Keys::generate());
    let (other_pk, other_sign) = signer_from_keys(&Keys::generate());
    let mut host = HostAuthority::new(Box::new(hub.host()), HostConfig { seed: Some(5), host_pubkey: Some(hk), ..HostConfig::default() });
    host.set_presence_signer(other_pk, other_sign);
    let mut hs = ClientSession::new(Box::new(hub.connect_as(LoopbackConfig::PERFECT, persona_of(hk))), "Host", 0);
    hs.set_host_seat(hk);
    let (g_pk, g_sign) = signer_from_keys(&Keys::generate());
    let mut guest = ClientSession::new(Box::new(hub.connect_as(LoopbackConfig::PERFECT, persona_of(g_pk))), "G", 1);
    guest.set_host_pubkey(hk);
    guest.set_presence_signer(g_pk, g_sign);
    for i in 1..=700 {
        t.store(i * 10, Ordering::Relaxed);
        host.update(i * 10);
        hs.update(i * 10);
        guest.update(i * 10);
    }
    assert!(host.epoch_id() >= 1);
    assert_eq!(guest.seat_presence(0), SeatPresenceState::Unverified, "the host seat was not signed");
    assert_eq!(guest.seat_presence(1), SeatPresenceState::Present, "guests are still verified against the host key");
}

// ─── No signer: everything unverified, the match still plays ────────────────

fn play_a_duel(l: &mut Lobby) {
    let mut bots: Vec<BotPlayer> = (0..l.sessions.len()).map(|i| BotPlayer::new(Difficulty::Normal, 40 + i as u64)).collect();
    l.host.start(l.now()).expect("start");
    for _ in 0..(15 * 60 * 1000 / STEP_MS) {
        let now = l.now() + STEP_MS;
        l.t.store(now, Ordering::Relaxed);
        l.host.update(now);
        for (s, b) in l.sessions.iter_mut().zip(bots.iter_mut()) {
            b.drive(s, now);
            s.update(now);
        }
        if l.host.phase() == HostPhase::Results && l.sessions.iter().all(|s| *s.phase() == ClientPhase::Results) {
            break;
        }
    }
    assert_eq!(l.host.phase(), HostPhase::Results, "the match finished");
    assert_eq!(l.host.violations().1, 0);
}

#[test]
fn without_a_signer_every_seat_is_unverified_and_the_match_still_plays() {
    // Nobody has keys: no epoch at all.
    let mut l = Lobby::new(false);
    for i in 0..2 {
        let mut s = ClientSession::new(Box::new(l.hub.connect(LoopbackConfig::PERFECT)), &format!("P{i}"), i as u8);
        s.set_host_pubkey(l.hk);
        l.sessions.push(s);
    }
    l.run(100);
    assert!(l.all_see(&[0, 1], SeatPresenceState::Unverified));
    play_a_duel(&mut l);
    assert!(l.all_see(&[0, 1], SeatPresenceState::Unverified));

    // The host runs epochs; clients without a signer still see every seat unverified.
    let mut l = Lobby::new(true);
    l.join_host_seat();
    l.join("NoSigner", false, LoopbackConfig::PERFECT);
    l.run(200);
    assert!(!l.sessions[1].host_problem());
    assert_eq!(l.state(1, 0), SeatPresenceState::Unverified);
    assert_eq!(l.state(1, 1), SeatPresenceState::Unverified);
    // The signer-less guest's seat is not present to the host seat either.
    assert_ne!(l.state(0, 1), SeatPresenceState::Present);
    play_a_duel(&mut l);
}

// ─── Version ────────────────────────────────────────────────────────────────

#[test]
fn a_v3_peer_gets_the_version_reject_and_a_v3_host_is_refused() {
    mixed_protocol_refusal(3);
}

#[test]
fn asteroid_v15_and_v16_peers_are_refused_both_ways_before_countdown() {
    for version in [15, 16] { mixed_protocol_refusal(version); }
}

fn mixed_protocol_refusal(version: u8) {
    assert_eq!(proto::PROTO_VERSION, 17);
    // v3 client -> v4 host: the old Hello (no nonce), version byte 3.
    let mut l = Lobby::new(true);
    let mut old = l.hub.connect(LoopbackConfig::PERFECT);
    l.run(30);
    while old.poll().is_some() {}
    let mut v3_hello = vec![3u8];
    v3_hello.extend_from_slice(&0u32.to_le_bytes());
    v3_hello.extend_from_slice(&3u64.to_le_bytes());
    v3_hello.extend_from_slice(b"Old");
    v3_hello.push(0);
    let mut hello = if version == 3 { v3_hello } else {
        // Hello and Welcome are unchanged from the archived v15 codec.
        proto::encode(&proto::ToHost::Hello {
            name: "Old".into(), style: twang_session::Style::palette(0), nonce: [1; 32],
        }).unwrap()
    };
    hello[0] = version;
    old.send_reliable(hello);
    l.run(30);
    let got: Vec<ToClient> = std::iter::from_fn(|| old.poll())
        .filter_map(|e| if let ClientNetEvent::Reliable(b) = e { proto::decode::<ToClient>(&b).ok() } else { None })
        .collect();
    assert!(got.contains(&ToClient::Reject { reason: RejectReason::Version }), "{got:?}");
    assert_eq!(l.host.player_count(), 0);

    // The reverse direction must show the version error too.
    let (clock, t) = LoopClock::manual();
    let hub = LoopbackHub::new(clock, 2);
    let mut raw = RawHost { host: hub.host() };
    let mut c = ClientSession::new(Box::new(hub.connect(LoopbackConfig::PERFECT)), "New", 0);
    t.store(20, Ordering::Relaxed);
    c.update(20);
    let peer = raw.pump().first().map(|p| p.0).expect("joined");
    let mut welcome = proto::encode(&ToClient::Welcome { slot: 0 }).unwrap();
    welcome[0] = version;
    raw.host.send_reliable(peer, welcome);
    t.store(40, Ordering::Relaxed);
    c.update(40);
    assert_eq!(*c.phase(), ClientPhase::Rejected(RejectReason::Version));
}

// ─── Over real QUIC on 127.0.0.1: the host key comes from the transport ─────

/// The guest's host key is the one the QUIC handshake proved. A wrong key set
/// with `set_host_pubkey` must not matter, and both seats become present.
#[test]
fn over_real_quic_the_host_key_is_the_one_the_transport_proved() {
    use decented_net::{host, join_addr, HostEvent, Identity, NetConfig, RoomInfo};
    use std::time::{Duration, Instant};
    use twang_session::net::{QuicClient, QuicHost};

    let mut r = [0u8; 2];
    getrandom::fill(&mut r).unwrap();
    let mut cfg = NetConfig::new(std::env::temp_dir(), "twangthang").lan_only();
    cfg.lan_port = 30000 + (u16::from_le_bytes(r) % 20000);

    let host_id = Identity::ephemeral();
    let handle = host(&cfg, &host_id, RoomInfo { name: "Quic".into(), max_players: 4 });
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match handle.poll() {
            Some(HostEvent::Ready { .. }) => break,
            Some(HostEvent::Failed { reason }) => panic!("host failed: {reason}"),
            _ => std::thread::sleep(Duration::from_millis(5)),
        }
        assert!(Instant::now() < deadline, "host never ready");
    }
    let addr = std::net::SocketAddr::new(std::net::Ipv4Addr::LOCALHOST.into(), handle.local_addr().expect("listening").port());
    let token = handle.lan_token();

    let epoch = Instant::now();
    let local = LoopbackHub::new(LoopClock::Real(epoch), 1);
    let mux = MuxHostTransport::new(local.host(), Box::new(QuicHost::new(handle)));
    let (hk, host_sign) = signer_from_keys(host_id.keys());
    let mut hostauth = HostAuthority::new(Box::new(mux), HostConfig { host_pubkey: Some(hk), ..HostConfig::default() });
    hostauth.set_presence_signer(hk, host_sign);
    let mut host_seat = ClientSession::new(Box::new(local.connect_as(LoopbackConfig::PERFECT, persona_of(hk))), "Host", 0);
    host_seat.set_host_seat(hk);

    let guest_id = Identity::ephemeral();
    let (gk, guest_sign) = signer_from_keys(guest_id.keys());
    let mut guest = ClientSession::new(Box::new(QuicClient::new(join_addr(&cfg, &guest_id, addr, &token))), "Guest", 1);
    guest.set_host_pubkey([0x99; 32]); // wrong, and must be ignored: QUIC proved the real one
    guest.set_presence_signer(gk, guest_sign);

    let mut ok = false;
    while epoch.elapsed() < Duration::from_secs(15) {
        let now = epoch.elapsed().as_millis() as u64;
        hostauth.update(now);
        host_seat.update(now);
        guest.update(now);
        if matches!(guest.phase(), ClientPhase::ConfirmHost(_)) {
            guest.confirm_host();
        }
        if guest.seat_presence(0) == SeatPresenceState::Present
            && guest.seat_presence(1) == SeatPresenceState::Present
            && host_seat.seat_presence(1) == SeatPresenceState::Present
        {
            ok = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    assert!(ok, "guest sees {:?}/{:?}, phase {:?}", guest.seat_presence(0), guest.seat_presence(1), guest.phase());
    assert_eq!(guest.host_identity().map(|h| h.pubkey.clone()), Some(host_id.pubkey().to_hex()));
    guest.leave();
    hostauth.shutdown();
}

// ─── No flicker on heartbeat, frozen in a match ──────

/// Bob (slot 1) in a scripted lobby with the host (slot 0) and Sam (slot 2).
struct Room {
    v: Viewer,
    hk: [u8; 32],
    host_sign: PresenceSigner,
    sam_pk: [u8; 32],
    sam_sign: PresenceSigner,
}

impl Room {
    fn new() -> Room {
        let (hk, host_sign) = signer_from_keys(&Keys::generate());
        let (sam_pk, sam_sign) = bob_pk_and_signer();
        let (bob_pk, bob_sign) = bob_pk_and_signer();
        let mut v = Viewer::new(hk, bob_pk, Some(bob_sign));
        v.seat(1, &[(0, hk), (1, bob_pk), (2, sam_pk)], Some(0));
        Room { v, hk, host_sign, sam_pk, sam_sign }
    }

    fn members(&self, sam_key: [u8; 32]) -> Vec<EpochMember> {
        vec![member(0, self.hk, [1; 32]), member(1, self.v.bob_pk(), self.v.nonce), member(2, sam_key, [2; 32])]
    }

    /// The host issues epoch `id` over the usual three seats (Sam under `sam_key`).
    fn epoch(&mut self, id: u32, sam_key: [u8; 32]) -> [u8; 32] {
        let members = self.members(sam_key);
        let d = presence::digest(&self.hk, id, &members);
        self.v.send(ToClient::Epoch { epoch_id: id, members });
        d
    }

    /// The host relays the host's and Sam's signatures over `d` for epoch `id`.
    fn sign_both(&mut self, id: u32, d: &[u8; 32]) {
        let (h, s) = ((self.host_sign)(d), (self.sam_sign)(d));
        self.v.send(ToClient::SeatPresence { slot: 0, epoch_id: id, sig: h });
        self.v.send(ToClient::SeatPresence { slot: 2, epoch_id: id, sig: s });
    }

    /// Epoch `id` with both signatures.
    fn signed_epoch(&mut self, id: u32) {
        let d = self.epoch(id, self.sam_pk);
        self.sign_both(id, &d);
    }

    fn fresh_sent(&self) -> usize {
        self.v.sent.iter().filter(|m| matches!(m, ToHost::Fresh { .. })).count()
    }

    fn states(&self) -> (SeatPresenceState, SeatPresenceState) {
        (self.v.bob.seat_presence(0), self.v.bob.seat_presence(2))
    }
}

impl Viewer {
    fn bob_pk(&self) -> [u8; 32] {
        // The key Bob signs for is the one his persona shows.
        self.bob_key
    }
}

/// A new epoch arrives and its signatures are still in flight: a seat that
/// was Present stays Present, with nothing to bridge it but the previous epoch.
/// The checking window is long over by then, so a gap would show Unverified.
#[test]
fn a_heartbeat_does_not_flicker_a_present_seat() {
    use SeatPresenceState::Present;
    let mut r = Room::new();
    r.signed_epoch(2);
    r.v.run(100);
    assert_eq!(r.states(), (Present, Present));
    r.v.run(8_000); // well past the 5 s checking window
    assert_eq!(r.states(), (Present, Present));
    // Heartbeat: epoch 3 arrives, its signatures take 300 ms.
    r.epoch(3, r.sam_pk);
    for _ in 0..30 {
        r.v.step(STEP_MS);
        assert_eq!(r.states(), (Present, Present), "no blip before the new signatures");
    }
    let d = presence::digest(&r.hk, 3, &r.members(r.sam_pk));
    r.sign_both(3, &d);
    r.v.run(50);
    assert_eq!(r.states(), (Present, Present));
}

/// Only the immediately previous epoch counts, and only while it is fresh
/// and the slot's key is unchanged.
#[test]
fn a_previous_epoch_signature_only_counts_one_epoch_back_fresh_and_with_the_same_key() {
    use SeatPresenceState::{Present, Unverified};

    // Fresh: still counts at 14 s, not at 16 s after the previous epoch arrived.
    for (gap_ms, want) in [(14_000u64, Present), (15_500, Unverified)] {
        let mut r = Room::new();
        r.signed_epoch(2);
        r.v.run(gap_ms);
        r.epoch(3, r.sam_pk); // no signatures yet
        r.v.run(30);
        assert_eq!(r.states(), (want, want), "previous epoch {gap_ms} ms old");
    }

    // Same key: Sam's slot now carries another key (his persona too), so his
    // signature over epoch 2 says nothing about the new occupant.
    let mut r = Room::new();
    r.signed_epoch(2);
    r.v.run(8_000);
    let (new_pk, _) = bob_pk_and_signer();
    r.v.send(ToClient::Persona { slot: 2, pubkey: Some(new_pk), part: 0, parts: 0, bytes: Vec::new(), inbox_relays: Vec::new() });
    r.epoch(3, new_pk);
    r.v.run(30);
    assert_eq!(r.v.bob.seat_presence(0), Present, "the host's seat is unchanged");
    assert_ne!(r.v.bob.seat_presence(2), Present, "a new key at the slot inherits nothing");

    // Two epochs back: signed 2, nothing signed for 3 or 4.
    let mut r = Room::new();
    r.signed_epoch(2);
    r.v.run(8_000);
    r.epoch(3, r.sam_pk);
    r.v.run(30);
    assert_eq!(r.states(), (Present, Present), "one back is fine");
    r.epoch(4, r.sam_pk);
    r.v.run(30);
    assert_eq!(r.states(), (Unverified, Unverified), "two back is not");

    // Not adjacent: the client never saw epoch 3 (its id skips), so epoch 2 is
    // not "the immediately previous epoch" of 4.
    let mut r = Room::new();
    r.signed_epoch(2);
    r.v.run(8_000);
    r.epoch(4, r.sam_pk);
    r.v.run(30);
    assert_eq!(r.states(), (Unverified, Unverified), "a gap in the ids");
}

/// Start to MatchOver, a seat keeps the state it had at Start, however
/// long the match runs and the epoch ages.
fn start_info(slots: Vec<u8>, at: u64) -> proto::StartInfo {
    let handicaps = vec![10; slots.len()];
    proto::StartInfo { seed: 3, mode: twang_core::Mode::Party, slots, start_at: at, tunables: twang_core::Tunables::default(), handicaps }
}

#[test]
fn a_match_freezes_the_seat_states_and_the_lobby_thaws_them() {
    use SeatPresenceState::{Present, Unverified};
    let mut r = Room::new();
    // Seat 3: a ghost with a persona that never signs; unverified by Start.
    let (ghost_pk, _) = bob_pk_and_signer();
    r.v.send(ToClient::Persona { slot: 3, pubkey: Some(ghost_pk), part: 0, parts: 0, bytes: Vec::new(), inbox_relays: Vec::new() });
    r.v.send(ToClient::Lobby(LobbyView {
        room_name: "Evil".into(),
        players: (0..4)
            .map(|slot| LobbyPlayer { slot, name: name_of(slot), style: twang_session::Style::palette(slot), ready: false, link: LinkKind::Direct, rtt_ms: None, handicap: 10, bot: false })
            .collect(),
        pending: Vec::new(),
        host_slot: Some(0),
    }));
    let members = |r: &Room| {
        let mut m = r.members(r.sam_pk);
        m.push(member(3, ghost_pk, [3; 32]));
        m
    };
    let m = members(&r);
    let d = presence::digest(&r.hk, 2, &m);
    r.v.send(ToClient::Epoch { epoch_id: 2, members: m });
    r.sign_both(2, &d);
    r.v.run(8_000);
    assert_eq!((r.states(), r.v.bob.seat_presence(3)), ((Present, Present), Unverified));

    // The match: 30 s in, the epoch is long expired, yet nothing moved.
    r.v.send(ToClient::Start(start_info(vec![0, 1, 2, 3], r.v.now() + 1_000)));
    r.v.run(30_000);
    assert_ne!(*r.v.bob.phase(), ClientPhase::Lobby);
    assert_eq!(r.states(), (Present, Present), "frozen at Start, 30 s into the match");
    assert_eq!(r.v.bob.seat_presence(3), Unverified, "and an unproven seat stays unproven");

    // MatchOver alone does not thaw: still the Start-time states.
    r.v.send(ToClient::MatchOver { winner: Some(1) });
    r.v.run(50);
    assert_eq!(r.states(), (Present, Present), "frozen through MatchOver");
    // The first new epoch does: live evaluation resumes. The old epoch is
    // 38 s old and the checking window long gone (not restarted for
    // unchanged seats), and the new epoch has no signatures yet.
    r.epoch(3, r.sam_pk);
    r.v.run(50);
    assert_eq!(r.states(), (Unverified, Unverified), "thawed by the first new epoch");
    assert_eq!(r.v.bob.seat_presence(3), Unverified, "not Checking again");
    // Its signatures bring the seats back: the epoch carried Bob's post-match nonce.
    let d = presence::digest(&r.hk, 3, &r.members(r.sam_pk));
    r.sign_both(3, &d);
    r.v.run(50);
    assert_eq!(r.states(), (Present, Present), "live again");
}

/// A match the host calls off (back to the lobby, no MatchOver) starts the 10 s clock at ToLobby.
#[test]
fn a_match_called_off_thaws_ten_seconds_after_the_return_to_the_lobby() {
    use SeatPresenceState::{Present, Unverified};
    let mut r = Room::new();
    r.signed_epoch(2);
    r.v.run(8_000);
    assert_eq!(r.states(), (Present, Present));
    r.v.send(ToClient::Start(start_info(vec![0, 1, 2], r.v.now() + 1_000)));
    r.v.run(20_000);
    assert_eq!(r.states(), (Present, Present), "frozen");
    let fresh = r.fresh_sent();
    r.v.send(ToClient::ToLobby);
    r.v.run(100);
    assert_eq!(*r.v.bob.phase(), ClientPhase::Lobby);
    assert_eq!(r.fresh_sent(), fresh + 1, "Bob sends a nonce at once");
    assert_eq!(r.states(), (Present, Present), "ToLobby alone does not thaw");
    r.v.run(9_700);
    assert_eq!(r.states(), (Present, Present), "9.8 s on");
    r.v.run(400);
    assert_eq!(r.states(), (Unverified, Unverified), "10 s on: live, and epoch 2 is long stale");
}

/// A signature for the previous epoch that is still in flight when the
/// next epoch arrives counts (it verifies against the previous epoch's digest).
#[test]
fn a_late_signature_for_the_previous_epoch_still_counts() {
    use SeatPresenceState::{Checking, Present};
    let mut r = Room::new();
    let d2 = r.epoch(2, r.sam_pk);
    r.v.run(100);
    assert_eq!(r.states(), (Checking, Checking));
    r.epoch(3, r.sam_pk);
    r.v.run(30);
    r.sign_both(2, &d2);
    r.v.run(30);
    assert_eq!(r.states(), (Present, Present));
}

// ─── Freshness from the viewer's own nonce, the freeze keyed by key and bounded ──

/// The host holds an epoch (with Bob's nonce) back and delivers it,
/// or just its signatures, late. Receipt time no longer matters: the nonce is
/// old, so nothing is Present, nothing is signed, and the host is not blamed.
#[test]
fn a_held_back_epoch_or_signature_delivered_late_shows_unverified() {
    use SeatPresenceState::Unverified;

    // The whole epoch held back: its nonce is 16.5 s old when it arrives.
    let mut r = Room::new();
    let members = r.members(r.sam_pk);
    let d = presence::digest(&r.hk, 2, &members);
    r.v.run(16_500);
    let signed_before = r.v.presences_sent();
    r.v.send(ToClient::Epoch { epoch_id: 2, members });
    r.sign_both(2, &d);
    r.v.run(100);
    assert_eq!(r.states(), (Unverified, Unverified), "an old nonce vouches for nobody");
    assert!(!r.v.bob.host_problem(), "stale is not hostile");
    assert_eq!(r.v.presences_sent(), signed_before, "and Bob signs nothing over it");

    // Only the signatures held back: the epoch arrived fresh, they arrive 16 s later.
    let mut r = Room::new();
    let d = r.epoch(2, r.sam_pk);
    r.v.run(16_000);
    r.sign_both(2, &d);
    r.v.run(100);
    assert_eq!(r.states(), (Unverified, Unverified), "a held-back signature");
    assert!(!r.v.bob.host_problem());
}

/// A seated client rolls a new random nonce every 5 s in Lobby/Results and
/// in no other phase.
#[test]
fn a_client_rolls_a_fresh_nonce_every_five_seconds_in_the_lobby_only() {
    let mut r = Room::new();
    assert_eq!(r.fresh_sent(), 0);
    r.v.run(22_000);
    assert_eq!(r.fresh_sent(), 4, "at 5, 10, 15 and 20 s");
    let nonces: Vec<[u8; 32]> = r.v.sent.iter().filter_map(|m| if let ToHost::Fresh { nonce } = m { Some(*nonce) } else { None }).collect();
    let hello = r.v.sent.iter().find_map(|m| if let ToHost::Hello { nonce, .. } = m { Some(*nonce) } else { None }).unwrap();
    let mut all = nonces.clone();
    all.push(hello);
    all.sort();
    all.dedup();
    assert_eq!(all.len(), 5, "every nonce is new");
    // Not in a match.
    r.v.send(ToClient::Start(start_info(vec![0, 1, 2], r.v.now() + 1_000)));
    r.v.run(30_000);
    assert_eq!(r.fresh_sent(), 4, "none during Countdown/Playing");
    // Back in the lobby: at once (the last one is long ago).
    r.v.send(ToClient::ToLobby);
    r.v.run(100);
    assert_eq!(r.fresh_sent(), 5);
}

/// Host side: a `Fresh` is a bad message when faster than one per 2 s or
/// outside Lobby/Results, and it never starts an epoch.
#[test]
fn the_host_limits_fresh_nonces_and_a_fresh_starts_no_epoch() {
    let mut l = Lobby::new(true);
    l.join_host_seat();
    l.join("Ava", true, LoopbackConfig::PERFECT);
    l.run(1_500);
    let (pk, _) = bob_pk_and_signer();
    let mut c = hostile_client(&mut l, pk);
    let fresh = |n: u8| proto::encode(&ToHost::Fresh { nonce: [n; 32] }).unwrap();
    let before = l.host.counters().bad_input;
    c.send_reliable(fresh(1));
    l.run(50);
    assert_eq!(l.host.counters().bad_input, before + 1, "right after Hello: too soon");

    l.run(2_100);
    let (bad, epoch) = (l.host.counters().bad_input, l.host.epoch_id());
    c.send_reliable(fresh(2));
    l.run(50);
    assert_eq!(l.host.counters().bad_input, bad, "2 s later is fine");
    assert_eq!(l.host.epoch_id(), epoch, "a Fresh starts no epoch");

    l.host.start(l.now()).expect("start");
    l.run(200);
    l.run(2_100);
    let bad = l.host.counters().bad_input;
    c.send_reliable(fresh(3));
    l.run(50);
    assert_eq!(l.host.counters().bad_input, bad + 1, "not in a match");
}

/// A frozen-Present Room: Present at Start, then the match begins.
fn frozen_room() -> Room {
    use SeatPresenceState::Present;
    let mut r = Room::new();
    r.signed_epoch(2);
    r.v.run(8_000);
    assert_eq!(r.states(), (Present, Present));
    r.v.send(ToClient::Start(start_info(vec![0, 1, 2], r.v.now() + 3_000)));
    r.v.run(500);
    assert_eq!(r.states(), (Present, Present), "frozen");
    r
}

/// During the freeze a seat cannot change hands. A persona (or an
/// epoch) giving a frozen slot another key latches `host_problem`.
#[test]
fn a_persona_swap_in_a_match_latches_host_problem() {
    use SeatPresenceState::Unverified;
    let (alice, _) = bob_pk_and_signer();

    let mut r = frozen_room();
    r.v.send(ToClient::Persona { slot: 0, pubkey: Some(alice), part: 0, parts: 0, bytes: Vec::new(), inbox_relays: Vec::new() });
    r.v.run(50);
    assert!(r.v.bob.host_problem(), "the host swapped the host seat's persona");
    assert_eq!(r.states(), (Unverified, Unverified));
    // It stays that way back in the lobby.
    r.v.send(ToClient::ToLobby);
    r.v.run(100);
    r.signed_epoch(3);
    r.v.run(100);
    assert!(r.v.bob.host_problem());
    assert_eq!(r.states(), (Unverified, Unverified), "sticky");

    // The same through an epoch.
    let mut r = frozen_room();
    r.epoch(3, alice);
    r.v.run(50);
    assert!(r.v.bob.host_problem(), "an epoch with another key in a frozen slot");
    assert_eq!(r.states(), (Unverified, Unverified));
}

/// A frozen seat whose persona is withdrawn, or that leaves the lobby, is
/// no longer Present (an honest leaver is not a host problem).
#[test]
fn a_frozen_seat_that_leaves_or_loses_its_persona_is_unverified_without_blame() {
    use SeatPresenceState::{Present, Unverified};

    let mut r = frozen_room();
    r.v.send(ToClient::Persona { slot: 2, pubkey: None, part: 0, parts: 0, bytes: Vec::new(), inbox_relays: Vec::new() });
    r.v.run(50);
    assert_eq!(r.states(), (Present, Unverified), "Sam's persona withdrawn");
    assert!(!r.v.bob.host_problem());

    let mut r = frozen_room();
    let lobby = LobbyView {
        room_name: "Evil".into(),
        players: [0u8, 1]
            .iter()
            .map(|&slot| LobbyPlayer { slot, name: name_of(slot), style: twang_session::Style::palette(slot), ready: false, link: LinkKind::Direct, rtt_ms: None, handicap: 10, bot: false })
            .collect(),
        pending: Vec::new(),
        host_slot: Some(0),
    };
    r.v.send(ToClient::Lobby(lobby));
    r.v.run(50);
    assert_eq!(r.states(), (Present, Unverified), "Sam left the lobby");
    assert!(!r.v.bob.host_problem());

    // A persona for a slot nobody held at Start is never Present.
    let mut r = frozen_room();
    let (late, _) = bob_pk_and_signer();
    r.v.send(ToClient::Persona { slot: 5, pubkey: Some(late), part: 0, parts: 0, bytes: Vec::new(), inbox_relays: Vec::new() });
    r.v.run(50);
    assert_eq!(r.v.bob.seat_presence(5), Unverified);
    assert!(!r.v.bob.host_problem());
}

/// An epoch in the match itself is ignored for presence: not signed, no
/// state change, no thaw. Only the first epoch after MatchOver thaws.
#[test]
fn an_epoch_during_the_match_is_ignored_and_only_one_after_matchover_thaws() {
    use SeatPresenceState::{Present, Unverified};
    let mut r = frozen_room();
    assert_eq!(*r.v.bob.phase(), ClientPhase::Countdown);
    let signed = r.v.presences_sent();
    // An epoch without Sam (a thaw would make him not Present) and with a nonce that is fresh.
    let members = vec![member(0, r.hk, [1; 32]), member(1, r.v.bob_pk(), r.v.nonce)];
    let d = presence::digest(&r.hk, 3, &members);
    r.v.send(ToClient::Epoch { epoch_id: 3, members });
    let hs = (r.host_sign)(&d);
    r.v.send(ToClient::SeatPresence { slot: 0, epoch_id: 3, sig: hs });
    r.v.run(100);
    assert_eq!(r.states(), (Present, Present), "state unchanged");
    assert_eq!(r.v.presences_sent(), signed, "not signed");
    assert_eq!(r.v.bob.presence_epoch(), Some(2), "not even looked at");
    r.v.run(3_000);
    assert_eq!(*r.v.bob.phase(), ClientPhase::Playing);
    assert_eq!(r.states(), (Present, Present), "still frozen while playing");

    r.v.send(ToClient::MatchOver { winner: Some(1) });
    r.v.run(50);
    assert_eq!(r.states(), (Present, Present), "frozen through MatchOver");
    let members = vec![member(0, r.hk, [1; 32]), member(1, r.v.bob_pk(), r.v.nonce)];
    r.v.send(ToClient::Epoch { epoch_id: 4, members });
    r.v.run(50);
    assert_eq!(r.v.bob.presence_epoch(), Some(4));
    assert_eq!(r.v.bob.seat_presence(2), Unverified, "thawed: the epoch has no Sam");
}

/// The freeze lasts at most 10 minutes from Start.
#[test]
fn the_freeze_lasts_ten_minutes_at_most() {
    use SeatPresenceState::{Present, Unverified};
    let mut r = frozen_room();
    let start = r.v.now() - 500;
    while r.v.now() < start + 599_000 {
        r.v.step(50);
    }
    assert_eq!(r.states(), (Present, Present), "9:59 into the match");
    while r.v.now() < start + 601_000 {
        r.v.step(50);
    }
    assert_eq!(r.states(), (Unverified, Unverified), "10:01 into the match");
    assert!(!r.v.bob.host_problem());
}

// ─── The post-match handover ─────────────────────────────

/// From MatchOver to the first post-match epoch a Present seat stays
/// Present (no blip); an epoch with only a pre-match nonce does not end the
/// freeze; the first one carrying the post-match nonce does, and then the
/// evaluation is live.
#[test]
fn a_present_seat_stays_present_from_matchover_to_the_first_postmatch_epoch() {
    use SeatPresenceState::Present;
    let mut r = frozen_room();
    r.v.run(3_000);
    assert_eq!(*r.v.bob.phase(), ClientPhase::Playing);
    let (old_nonce, fresh) = (r.v.nonce, r.fresh_sent());
    r.v.send(ToClient::MatchOver { winner: Some(1) });
    r.v.run(50);
    assert_eq!(r.fresh_sent(), fresh + 1, "Bob sends a nonce as soon as the match is over");
    assert_ne!(r.v.nonce, old_nonce);
    let new_nonce = r.v.nonce;
    for _ in 0..300 {
        r.v.step(STEP_MS);
        assert_eq!(r.states(), (Present, Present), "no blip while waiting for the epoch");
    }
    // A stale epoch (the host's heartbeat, with Bob's pre-match nonce): ignored, no thaw.
    let stale = vec![member(0, r.hk, [1; 32]), member(1, r.v.bob_pk(), old_nonce)];
    r.v.send(ToClient::Epoch { epoch_id: 3, members: stale });
    r.v.run(50);
    assert_eq!(r.v.bob.presence_epoch(), Some(2), "not accepted");
    assert_eq!(r.states(), (Present, Present));
    // The post-match epoch (no Sam in it, so a live evaluation shows it).
    let members = vec![member(0, r.hk, [1; 32]), member(1, r.v.bob_pk(), new_nonce)];
    let d = presence::digest(&r.hk, 4, &members);
    r.v.send(ToClient::Epoch { epoch_id: 4, members });
    let hs = (r.host_sign)(&d);
    r.v.send(ToClient::SeatPresence { slot: 0, epoch_id: 4, sig: hs });
    r.v.run(50);
    assert_eq!(r.v.bob.presence_epoch(), Some(4));
    assert_eq!(r.v.bob.seat_presence(0), Present, "live: the host signed epoch 4");
    assert_ne!(r.v.bob.seat_presence(2), Present, "live: Sam is not in it");
}

/// A host that withholds epochs cannot keep the freeze past 10 s after MatchOver.
#[test]
fn the_freeze_ends_ten_seconds_after_matchover_if_the_host_sends_no_epoch() {
    use SeatPresenceState::{Present, Unverified};
    let mut r = frozen_room();
    r.v.run(3_000);
    r.v.send(ToClient::MatchOver { winner: Some(1) });
    r.v.run(9_800);
    assert_eq!(r.states(), (Present, Present), "9.8 s after MatchOver");
    r.v.run(400);
    assert_eq!(r.states(), (Unverified, Unverified), "10.2 s after MatchOver: live, and epoch 2 is stale");
    assert!(!r.v.bob.host_problem());
}

/// Honest host: the first post-match Fresh of every member is accepted
/// outside the limits and folded into ONE new epoch, sent within the host's
/// 1 s of collecting final stats (before Results, so no heartbeat helps); every
/// client takes it, ending its freeze by that epoch and not by the 10 s timer.
#[test]
fn the_host_folds_the_postmatch_nonces_into_one_epoch() {
    let mut l = Lobby::new(true);
    l.join_host_seat();
    let ava = l.join("Ava", true, LoopbackConfig::PERFECT);
    l.run(1_500);
    assert!(l.all_see(&[0, 1], SeatPresenceState::Present));
    let (e_pre, bad) = (l.host.epoch_id(), l.host.counters().bad_input);
    let mut bots: Vec<BotPlayer> = (0..l.sessions.len()).map(|i| BotPlayer::new(Difficulty::Normal, 40 + i as u64)).collect();
    l.host.start(l.now()).expect("start");
    while l.host.phase() != HostPhase::Ending {
        let now = l.now() + STEP_MS;
        l.t.store(now, Ordering::Relaxed);
        l.host.update(now);
        for (s, b) in l.sessions.iter_mut().zip(bots.iter_mut()) {
            b.drive(s, now);
            s.update(now);
        }
        assert!(now < 15 * 60 * 1000, "the match finished");
    }
    l.run(800);
    assert_eq!(l.host.phase(), HostPhase::Ending, "still collecting stats");
    assert_eq!(l.host.counters().bad_input, bad, "the exempt Fresh is not a bad message");
    assert_eq!(l.host.epoch_id(), e_pre + 1, "one epoch for both members' first Fresh");
    for v in [0, ava] {
        assert_eq!(l.sessions[v].presence_epoch(), Some(l.host.epoch_id()), "viewer {v} took the post-match epoch");
    }
    l.run(2_000);
    assert_eq!(l.host.epoch_id(), e_pre + 1, "and no second one in Results");
    assert!(l.all_see(&[0, 1], SeatPresenceState::Present), "everyone is live Present");
}

// ─── Later hardening ────────────────────────────

fn lobby_of(slots: &[u8]) -> LobbyView {
    LobbyView {
        room_name: "Evil".into(),
        players: slots
            .iter()
            .map(|&slot| LobbyPlayer { slot, name: name_of(slot), style: twang_session::Style::palette(slot), ready: false, link: LinkKind::Direct, rtt_ms: None, handicap: 10, bot: false })
            .collect(),
        pending: Vec::new(),
        host_slot: Some(0),
    }
}

fn persona_msg(slot: u8, pubkey: Option<[u8; 32]>) -> ToClient {
    ToClient::Persona { slot, pubkey, part: 0, parts: 0, bytes: Vec::new(), inbox_relays: Vec::new() }
}

/// 64 junk personas on other slots cannot flush Sam's Checking
/// memory and so renew his window. Past 5 s after he appeared his seat is
/// Unverified at every sample, and while it is Checking no persona is exposed.
#[test]
fn junk_personas_on_other_slots_cannot_keep_a_seat_in_checking() {
    use SeatPresenceState::{Checking, Present, Unverified};
    let (hk, host_sign) = signer_from_keys(&Keys::generate());
    let (ghost_pk, _) = bob_pk_and_signer();
    let (bob_pk, bob_sign) = bob_pk_and_signer();
    let mut v = Viewer::new(hk, bob_pk, Some(bob_sign));
    v.seat(1, &[(0, hk), (1, bob_pk), (2, ghost_pk)], Some(0));
    let appeared = v.now();
    let (mut id, mut junk, mut seen_checking) = (2u32, 0u16, false);
    while v.now() < appeared + 30_000 {
        // The host's attack: 64 personas with fresh keys on the other slots...
        for _ in 0..64 {
            junk += 1;
            let mut k = [7u8; 32];
            k[..2].copy_from_slice(&junk.to_be_bytes());
            v.send(persona_msg(3 + (junk % 5) as u8, Some(k)));
        }
        // ...then an epoch that lists the ghost again (host-signed only).
        let members = vec![member(0, hk, [1; 32]), member(1, bob_pk, v.nonce), member(2, ghost_pk, [2; 32])];
        let d = presence::digest(&hk, id, &members);
        v.send(ToClient::Epoch { epoch_id: id, members });
        v.send(ToClient::SeatPresence { slot: 0, epoch_id: id, sig: host_sign(&d) });
        id += 1;
        let next = v.now() + 4_000;
        while v.now() < next {
            v.step(STEP_MS);
            let age = v.now() - appeared;
            let st = v.bob.seat_presence(2);
            seen_checking |= age < 4_900 && st == Checking;
            if age > 5_200 {
                assert_eq!(st, Unverified, "age {age} ms: a ghost seat is Checking only for its first 5 s");
            }
            assert_ne!(st, Present);
            assert!(v.bob.verified_persona(2).is_none(), "no persona unless Present (age {age} ms)");
        }
    }
    assert!(seen_checking, "it did start in Checking");
    // And a proven seat does expose its persona.
    assert!(v.bob.verified_persona(0).is_some(), "host seat is Present: persona exposed");
}

/// A seat vacated mid-match is released, not blamed. The newcomer
/// is Unverified until an epoch after the match proves them; a key change
/// without a vacancy still latches `host_problem`.
#[test]
fn a_seat_vacated_mid_match_is_released_and_the_newcomer_is_unverified_until_proven() {
    // Sam's departure as the client can learn it: a Lobby without him, or a
    // Persona with no key for his slot. Each alone must release the seat.
    vacated_seat_is_released(|r| r.v.send(ToClient::Lobby(lobby_of(&[0, 1]))));
    vacated_seat_is_released(|r| r.v.send(persona_msg(2, None)));
}

fn vacated_seat_is_released(sam_leaves: impl Fn(&mut Room)) {
    use SeatPresenceState::{Present, Unverified};
    let (dan_pk, dan_sign) = bob_pk_and_signer();

    let mut r = frozen_room();
    sam_leaves(&mut r);
    r.v.run(50);
    assert!(!r.v.bob.host_problem());
    assert_eq!(r.v.bob.seat_presence(2), Unverified, "Sam left");
    // Dan takes the slot while Bob is still frozen.
    r.v.send(persona_msg(2, Some(dan_pk)));
    r.v.send(ToClient::Lobby(lobby_of(&[0, 1, 2])));
    r.v.run(50);
    assert!(!r.v.bob.host_problem(), "a vacate-then-newcomer is not a host problem");
    assert_eq!(r.v.bob.seat_presence(2), Unverified, "the newcomer is not Present");
    assert!(r.v.bob.verified_persona(2).is_none());
    assert_eq!(r.v.bob.seat_presence(0), Present, "others stay frozen Present");
    // An epoch during the match proves nothing.
    let members = vec![member(0, r.hk, [1; 32]), member(1, r.v.bob_pk(), r.v.nonce), member(2, dan_pk, [4; 32])];
    let d = presence::digest(&r.hk, 3, &members);
    r.v.send(ToClient::Epoch { epoch_id: 3, members });
    r.v.send(ToClient::SeatPresence { slot: 2, epoch_id: 3, sig: dan_sign(&d) });
    r.v.run(50);
    assert_eq!(r.v.bob.seat_presence(2), Unverified, "mid-match epochs are ignored");
    // After the match an epoch carrying Bob's post-match nonce, signed by Dan, proves him.
    r.v.run(3_000);
    r.v.send(ToClient::MatchOver { winner: Some(1) });
    r.v.run(50);
    let members = vec![member(0, r.hk, [1; 32]), member(1, r.v.bob_pk(), r.v.nonce), member(2, dan_pk, [4; 32])];
    let d = presence::digest(&r.hk, 4, &members);
    r.v.send(ToClient::Epoch { epoch_id: 4, members });
    r.v.run(50);
    assert_ne!(r.v.bob.seat_presence(2), Present, "no signature yet");
    r.v.send(ToClient::SeatPresence { slot: 2, epoch_id: 4, sig: dan_sign(&d) });
    r.v.send(ToClient::SeatPresence { slot: 0, epoch_id: 4, sig: (r.host_sign)(&d) });
    r.v.run(50);
    assert_eq!(r.v.bob.seat_presence(2), Present, "proven by a post-match epoch");
    assert!(!r.v.bob.host_problem());

    // The same swap with no vacancy in between is still a host problem.
    let mut r = frozen_room();
    r.v.send(persona_msg(2, Some(dan_pk)));
    r.v.run(50);
    assert!(r.v.bob.host_problem(), "key change without a vacancy");
    assert_eq!(r.states(), (Unverified, Unverified));
}

/// Results without MatchOver starts the 10 s clock and sends the
/// nonce, and a later MatchOver does not re-arm either.
#[test]
fn results_without_matchover_thaws_within_ten_seconds_and_a_repeat_does_not_rearm() {
    use SeatPresenceState::{Present, Unverified};
    let results = || ToClient::Results(proto::ResultsView { winner: Some(1), standings: Vec::new() });
    let mut r = frozen_room();
    r.v.run(3_000);
    let fresh = r.fresh_sent();
    r.v.send(results());
    r.v.run(50);
    assert_eq!(*r.v.bob.phase(), ClientPhase::Results);
    assert_eq!(r.fresh_sent(), fresh + 1, "Results sends the post-match nonce");
    r.v.run(3_500);
    // A MatchOver arriving late neither re-arms the clock nor sends another nonce.
    r.v.send(ToClient::MatchOver { winner: Some(1) });
    r.v.run(100);
    assert_eq!(r.fresh_sent(), fresh + 1, "one post-match nonce in all");
    r.v.run(6_150);
    assert_eq!(r.states(), (Present, Present), "9.8 s after Results");
    r.v.run(400);
    assert_eq!(r.states(), (Unverified, Unverified), "10.2 s after Results: thawed, not 15 s");
}

/// A `Fresh` within 2 s after Start is ignored silently; at 3 s it
/// is a strike; the strikes from presence messages reset on each ToLobby.
#[test]
fn a_fresh_just_after_start_is_ignored_and_presence_strikes_reset_on_to_lobby() {
    let mut l = Lobby::new(true);
    l.join_host_seat();
    let (pk, _) = bob_pk_and_signer();
    let mut c = hostile_client(&mut l, pk);
    l.run(2_500);
    let fresh = |n: u8| proto::encode(&ToHost::Fresh { nonce: [n; 32] }).unwrap();
    l.host.start(l.now()).expect("start");
    l.run(1_000);
    let bad = l.host.counters().bad_input;
    c.send_reliable(fresh(1));
    l.run(50);
    assert_eq!(l.host.counters().bad_input, bad, "1 s after Start: in flight, ignored");
    l.run(800);
    c.send_reliable(fresh(2));
    l.run(50);
    assert_eq!(l.host.counters().bad_input, bad, "1.9 s after Start: still inside the grace");
    l.run(1_200);
    assert!(matches!(l.host.phase(), HostPhase::Playing), "mid-match");
    c.send_reliable(fresh(3));
    l.run(50);
    assert_eq!(l.host.counters().bad_input, bad + 1, "3 s after Start: a strike");

    // Strikes reset on ToLobby: 15 + 15 stays under the kick limit of 20.
    let stale = |id: u32| proto::encode(&ToHost::Presence { epoch_id: id, sig: [1; 64] }).unwrap();
    for round in 0..2 {
        l.host.to_lobby();
        l.run(1_000);
        let id = l.host.epoch_id() - 1;
        let before = l.host.counters().bad_input;
        for _ in 0..16 {
            c.send_reliable(stale(id)); // the first is a silent stale one, the rest repeat it
        }
        l.run(50);
        let got = l.host.counters().bad_input - before;
        assert!(got >= 14, "round {round}: the repeats are counted ({got})");
        assert!(!kicked(&mut c), "round {round}: only {got} strikes since the last ToLobby");
    }
}

/// Host side (`p.post_match = false`): only the FIRST post-match Fresh is
/// exempt from the limits; the rest are bad messages and a burst is kicked.
#[test]
fn only_the_first_postmatch_fresh_is_exempt_and_a_burst_is_kicked() {
    let mut l = Lobby::new(true);
    l.join_host_seat();
    let (pk, _) = bob_pk_and_signer();
    let mut c = hostile_client(&mut l, pk);
    l.run(2_500);
    l.host.start(l.now()).expect("start");
    l.run(500);
    l.host.to_lobby(); // every member now owes one exempt Fresh
    l.run(100);
    let (bad, epoch) = (l.host.counters().bad_input, l.host.epoch_id());
    for n in 0..30u8 {
        c.send_reliable(proto::encode(&ToHost::Fresh { nonce: [n + 1; 32] }).unwrap());
    }
    l.run(2_000);
    assert!(kicked(&mut c), "a burst of Fresh is kicked");
    assert_eq!(l.host.counters().bad_input - bad, presence_limit(), "the first was exempt; strikes stop at the kick");
    assert!(l.host.epoch_id() <= epoch + 2, "one exempt Fresh forces one epoch, not one per burst message");
}

fn presence_limit() -> u32 {
    twang_session::host::MAX_BAD_MESSAGES
}

/// Client side (`get_or_insert`): a repeat MatchOver does not re-arm the
/// 10 s post-match clock.
#[test]
fn a_repeat_matchover_does_not_extend_the_ten_second_freeze() {
    use SeatPresenceState::{Present, Unverified};
    let mut r = frozen_room();
    r.v.run(3_000);
    r.v.send(ToClient::MatchOver { winner: Some(1) });
    r.v.run(6_000);
    r.v.send(ToClient::MatchOver { winner: Some(1) });
    r.v.run(3_800);
    assert_eq!(r.states(), (Present, Present), "9.8 s after the first MatchOver");
    r.v.run(400);
    assert_eq!(r.states(), (Unverified, Unverified), "10.2 s after the first: the repeat did not re-arm");
}

// ─── The session reports a vacated seat itself ─────────────────────────

/// A `Lobby` that drops a seat takes its persona with it; the session says so
/// (`PersonaChanged`), so the app can drop any display hold on that slot. A
/// `Persona` with no key does the same.
#[test]
fn a_vacated_seat_is_reported_as_a_persona_change() {
    let persona_changed = |v: &Viewer, slot: u8| v.events.iter().any(|e| matches!(e, SessionEvent::PersonaChanged { slot: s } if *s == slot));
    let (hk, _) = signer_from_keys(&Keys::generate());
    let (sam_pk, _) = bob_pk_and_signer();
    let (bob_pk, bob_sign) = bob_pk_and_signer();
    let mut v = Viewer::new(hk, bob_pk, Some(bob_sign));
    v.seat(1, &[(0, hk), (1, bob_pk), (2, sam_pk)], Some(0));
    v.events.clear();
    // The lobby without Sam.
    v.send(ToClient::Lobby(LobbyView {
        room_name: "Evil".into(),
        players: [0u8, 1].iter().map(|&slot| LobbyPlayer { slot, name: name_of(slot), style: twang_session::Style::palette(slot), ready: false, link: LinkKind::Direct, rtt_ms: None, handicap: 10, bot: false }).collect(),
        pending: Vec::new(),
        host_slot: Some(0),
    }));
    v.run(50);
    assert!(persona_changed(&v, 2), "{:?}", v.events);
    assert!(!persona_changed(&v, 0) && !persona_changed(&v, 1));
    // A persona with no key, for a seat that still has one.
    v.events.clear();
    v.send(ToClient::Persona { slot: 0, pubkey: None, part: 0, parts: 0, bytes: Vec::new(), inbox_relays: Vec::new() });
    v.run(50);
    assert!(persona_changed(&v, 0));
}

/// A repeated `Start` mid-match is ignored: it does not re-arm the countdown or
/// raise a second `CountdownStarted` (the app counts a game on that event).
#[test]
fn a_repeated_start_is_ignored() {
    let mut r = Room::new();
    r.signed_epoch(2);
    r.v.run(50);
    r.v.events.clear();
    let at = r.v.now() + 1_000;
    r.v.send(ToClient::Start(start_info(vec![0, 1, 2], at)));
    r.v.run(50);
    let starts = |v: &Viewer| v.events.iter().filter(|e| matches!(e, SessionEvent::CountdownStarted)).count();
    assert_eq!(starts(&r.v), 1);
    r.v.send(ToClient::Start(start_info(vec![0, 1, 2], at + 5_000)));
    r.v.run(50);
    assert_eq!(starts(&r.v), 1, "the second Start is ignored");
}
