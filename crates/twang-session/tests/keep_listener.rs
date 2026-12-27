//! A Twang room on a Fray `Listener` as a Keep hosts it: the admission
//! gate with `admitted_by`, a host with no seat, the polite remove, the Keep
//! pass and `join_invite`. Real QUIC over loopback and Fray's in-memory relay;
//! the match clock is virtual (stepped fast), the links are real.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use decented_net::relay::FakeRelayHub;
use decented_net::{Identity, Listener, ListenerConfig, NetConfig, RoomInfo};
use twang_core::Difficulty;
use twang_session::net::{self, Admission, AdmissionGate, InviteId, JoinInfo, QuicClient, QuicHost};
use twang_session::transport::{HostNetEvent, LinkPath, PeerKey};
use twang_session::*;

const FRAME_MS: u64 = 10;
const CAP_MS: u64 = 15 * 60 * 1000;

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

/// A runtime key with a valid persona attestation for Twang.
fn approved() -> Identity {
    approved_persona().0
}

/// As [`approved`], with the persona key behind the attestation.
fn approved_persona() -> (Identity, [u8; 32]) {
    let runtime = Identity::ephemeral();
    let persona = nostr::Keys::generate();
    let event = decented_signet::attestation::unsigned_attestation(
        net::APP_TAG,
        &persona.public_key(),
        &nostr::PublicKey::from_byte_array(runtime.pubkey().to_bytes()),
        unix_now(),
    )
    .sign_with_keys(&persona)
    .unwrap();
    (runtime.with_attestation(serde_json::to_string(&event).unwrap()), persona.public_key().to_bytes())
}

fn admission() -> PersonaCheck {
    PersonaCheck::new(|p| {
        let key = nostr::PublicKey::from_byte_array(p.pubkey);
        decented_signet::attestation::verify_attestation(
            net::APP_TAG,
            p.attestation.as_deref().ok_or("missing attestation")?,
            &key,
            unix_now(),
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    })
}

fn secret(n: u8) -> [u8; 32] {
    let mut s = [0x5a; 32];
    s[0] = n;
    s
}

/// The transport as the game sees it, remembering every join and leave it was handed.
#[derive(Clone)]
struct HostLink(Arc<Mutex<QuicHost>>, Arc<Mutex<Vec<HostNetEvent>>>);
impl HostTransport for HostLink {
    fn poll(&mut self) -> Option<HostNetEvent> {
        let event = self.0.lock().unwrap().poll()?;
        if matches!(event, HostNetEvent::Joined { .. } | HostNetEvent::Left { .. }) {
            self.1.lock().unwrap().push(event.clone());
        }
        Some(event)
    }
    fn send_reliable(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        self.0.lock().unwrap().send_reliable(peer, bytes);
    }
    fn send_lossy(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        self.0.lock().unwrap().send_lossy(peer, bytes);
    }
    fn kick(&mut self, peer: PeerKey) {
        self.0.lock().unwrap().kick(peer);
    }
    fn disconnect(&mut self, peer: PeerKey) {
        self.0.lock().unwrap().disconnect(peer);
    }
    fn confirm_timeout(&mut self, peer: PeerKey) {
        self.0.lock().unwrap().confirm_timeout(peer);
    }
    fn set_open(&mut self, open: bool) {
        self.0.lock().unwrap().set_open(open);
    }
    fn set_open_keeping_token(&mut self, open: bool) {
        self.0.lock().unwrap().set_open_keeping_token(open);
    }
    fn rtt_ms(&self, peer: PeerKey) -> Option<u32> {
        self.0.lock().unwrap().rtt_ms(peer)
    }
    fn shutdown(&mut self) {
        self.0.lock().unwrap().shutdown();
    }
}

struct Client {
    s: ClientSession,
    bot: BotPlayer,
    events: Vec<SessionEvent>,
}

struct Rig {
    listener: Listener,
    hub: FakeRelayHub,
    keep: Identity,
    cfg: NetConfig,
    quic: Arc<Mutex<QuicHost>>,
    /// The joins and leaves the game was told of.
    told: Arc<Mutex<Vec<HostNetEvent>>>,
    host: HostAuthority,
    crew: BotCrew,
    t: Arc<AtomicU64>,
    clients: Vec<Client>,
    code: String,
}

impl Rig {
    /// A Keep's room on a fresh listener: a host with no seat, a persona check, `gate` in front.
    fn new(auto_rematch: bool, gate: Option<AdmissionGate>) -> Rig {
        Self::with(gate, HostConfig { auto_rematch, ..HostConfig::default() })
    }

    /// As [`Rig::new`], with the rest of the room's settings from `room`.
    fn with(gate: Option<AdmissionGate>, room: HostConfig) -> Rig {
        let listener = Listener::bind(ListenerConfig { stun: Vec::new(), upnp: false, ..ListenerConfig::new() }).unwrap();
        let hub = FakeRelayHub::new();
        let keep = approved();
        let mut cfg = NetConfig::new(std::env::temp_dir().join("twang-keep-unused"), net::APP_TAG);
        cfg.relays = vec!["wss://relay.invalid".into()];
        cfg.relay_fallback = false;
        cfg.stun = Vec::new();
        cfg.host_has_player = false;
        let handle = listener.host_with_relay(
            &cfg,
            &keep,
            RoomInfo { name: "Keep room".into(), max_players: MAX as u8 },
            Some(Box::new(hub.client())),
        );
        let mut quic = QuicHost::new(handle);
        if let Some(gate) = gate {
            quic.set_admission_gate(gate);
        }
        let started = Instant::now();
        while !quic.is_ready() {
            assert!(quic.poll().is_none());
            assert!(quic.failure().is_none(), "room: {:?}", quic.failure());
            assert!(started.elapsed() < Duration::from_secs(10), "room not ready");
            std::thread::sleep(Duration::from_millis(2));
        }
        let code = quic.code().unwrap().to_owned();
        let quic = Arc::new(Mutex::new(quic));
        let told = Arc::new(Mutex::new(Vec::new()));
        let (clock, t) = LoopClock::manual();
        let lh = LoopbackHub::new(clock, 7);
        let host = HostAuthority::new_dedicated(
            Box::new(MuxHostTransport::new(lh.host(), Box::new(HostLink(quic.clone(), told.clone())))),
            HostConfig { seed: Some(7), require_persona: Some(admission()), ..room },
            keep.keys(),
        );
        let crew = BotCrew::new(lh, Difficulty::Normal, 7);
        Rig { listener, hub, keep, cfg, quic, told, host, crew, t, clients: Vec::new(), code }
    }

    fn keep_key(&self) -> [u8; 32] {
        self.keep.pubkey().to_bytes()
    }

    fn lan_addr(&self) -> std::net::SocketAddr {
        std::net::SocketAddr::from(([127, 0, 0, 1], self.listener.local_addr().unwrap().port()))
    }

    fn lan_token(&self) -> String {
        self.quic.lock().unwrap().handle().unwrap().lan_token()
    }

    fn client(&mut self, link: QuicClient) -> usize {
        let i = self.clients.len();
        self.clients.push(Client {
            s: ClientSession::new(Box::new(link), &format!("Remote {i}"), i as u8),
            bot: BotPlayer::new(Difficulty::Normal, 40 + i as u64),
            events: Vec::new(),
        });
        i
    }

    fn join_code(&mut self, id: Identity) -> usize {
        let link = QuicClient::new(decented_net::join_with_relay(&self.cfg, &id, &self.code, Box::new(self.hub.client())));
        self.client(link)
    }

    fn join_lan(&mut self, id: Identity) -> usize {
        let link = QuicClient::new(decented_net::join_addr(&self.cfg, &id, self.lan_addr(), &self.lan_token()));
        self.client(link)
    }

    fn join_invite(&mut self, id: Identity, secret: &[u8; 32]) -> usize {
        let link = net::join_invite_with_relay(&self.cfg, &id, secret, self.keep_key(), Box::new(self.hub.client()));
        self.client(link)
    }

    fn now(&self) -> u64 {
        self.t.load(Ordering::Relaxed)
    }

    /// One 10 ms frame of virtual time, with a real millisecond for the links to move.
    fn step(&mut self) {
        let now = self.now() + FRAME_MS;
        self.t.store(now, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(1));
        self.host.update(now);
        self.crew.update(now);
        for c in &mut self.clients {
            if matches!(c.s.phase(), ClientPhase::ConfirmHost(_)) {
                c.s.confirm_host();
            }
            c.bot.drive(&mut c.s, now);
            let evs = c.s.update(now);
            c.events.extend(evs);
        }
    }

    fn run_until(&mut self, max_ms: u64, mut done: impl FnMut(&Rig) -> bool) -> bool {
        let end = self.now() + max_ms;
        let started = Instant::now();
        while self.now() < end {
            if done(self) {
                return true;
            }
            assert!(started.elapsed() < Duration::from_secs(240), "real-time deadline");
            self.step();
        }
        done(self)
    }

    fn seated(&mut self, i: usize) {
        assert!(
            self.run_until(20_000, |r| r.clients[i].s.my_slot().is_some()),
            "client {i} not seated: {:?}",
            self.clients[i].s.phase()
        );
    }

    fn peer_of(&self, i: usize) -> PeerKey {
        self.host.peer_of_slot(self.clients[i].s.my_slot().unwrap()).unwrap()
    }
}

/// Real links: in a room that lets guests in, the LAN door takes someone with
/// no attestation; a code or an invite from the same machine does not, though
/// that joiner says it is on the LAN too.
#[test]
fn only_the_lan_door_lets_a_guest_in() {
    let mut rig = Rig::with(None, HostConfig { nearby_guests: true, ..HostConfig::default() });
    let invite_secret = secret(9);
    rig.listener.add_invite(net::APP_TAG, invite_secret).unwrap();
    rig.quic.lock().unwrap().handle().unwrap().set_invite_target(true).unwrap();
    std::thread::sleep(Duration::from_millis(400));

    let lan = rig.join_lan(Identity::ephemeral());
    rig.seated(lan);
    let slot = rig.clients[lan].s.my_slot().unwrap();
    assert_eq!(rig.host.persona(slot).unwrap().attestation, None);

    let by_code = rig.join_code(Identity::ephemeral());
    let by_invite = rig.join_invite(Identity::ephemeral(), &invite_secret);
    for i in [by_code, by_invite] {
        assert!(
            rig.run_until(20_000, |r| matches!(r.clients[i].s.phase(), ClientPhase::Rejected(_) | ClientPhase::Disconnected(_) | ClientPhase::Failed(_))),
            "client {i}: {:?}",
            rig.clients[i].s.phase()
        );
        assert!(rig.clients[i].s.my_slot().is_none());
    }
    assert_eq!(rig.host.player_count(), 1);
    // Signed in, the code still works.
    let signed_in = rig.join_code(approved());
    rig.seated(signed_in);
    let told = rig.told.lock().unwrap();
    let joins: Vec<(LinkPath, bool)> = told.iter().filter_map(|e| if let HostNetEvent::Joined { path, nearby, .. } = e { Some((*path, *nearby)) } else { None }).collect();
    assert_eq!(joins.iter().map(|j| j.1).collect::<Vec<_>>(), [true, false, false, false], "{joins:?}");
    assert!(joins[1..].iter().any(|j| j.0 == LinkPath::Lan), "one of them claimed the LAN: {joins:?}");
}

const MAX: usize = twang_session::host::MAX_PLAYERS;

/// A gate that records every join it is asked about and refuses those that came in on the LAN token.
fn recording_gate_refusing_lan() -> (AdmissionGate, Arc<Mutex<Vec<JoinInfo>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let gate: AdmissionGate = Box::new(move |join: &JoinInfo| {
        log.lock().unwrap().push(join.clone());
        match join.admitted_by {
            Admission::Lan => Err("no LAN joins on a Keep".into()),
            _ => Ok(()),
        }
    });
    (gate, seen)
}

#[test]
fn the_gate_sees_how_each_joiner_was_admitted_and_a_refusal_never_reaches_the_game() {
    let (gate, seen) = recording_gate_refusing_lan();
    let mut rig = Rig::new(false, Some(gate));
    let invite_secret = secret(1);
    let invite = rig.listener.add_invite(net::APP_TAG, invite_secret).unwrap();
    assert_eq!(invite, InviteId::of(&invite_secret));
    rig.quic.lock().unwrap().handle().unwrap().set_invite_target(true).unwrap();
    std::thread::sleep(Duration::from_millis(400));

    // By code.
    let (by_code, code_persona) = approved_persona();
    let a = rig.join_code(by_code.clone());
    rig.seated(a);
    // By invite.
    let (by_invite, invite_persona) = approved_persona();
    let b = rig.join_invite(by_invite.clone(), &invite_secret);
    rig.seated(b);
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].admitted_by, Admission::Code);
        assert_eq!(seen[0].link.pubkey, by_code.pubkey().to_bytes());
        assert_eq!(seen[1].admitted_by, Admission::Invite(invite));
        assert_eq!(seen[1].link.pubkey, by_invite.pubkey().to_bytes());
        // `persona` is the verified persona key, not the runtime key the link proved.
        assert_eq!(seen[0].persona, Some(code_persona));
        assert_eq!(seen[1].persona, Some(invite_persona));
        assert_ne!(seen[1].persona, Some(seen[1].link.pubkey), "the persona key is not the install's runtime key");
    }
    // The transport keeps who came in by which token.
    let (peer_a, peer_b) = (rig.peer_of(a), rig.peer_of(b));
    {
        let quic = rig.quic.lock().unwrap();
        assert_eq!(quic.peers_admitted_by(invite), vec![peer_b]);
        assert_eq!(quic.peer_admission(peer_a), Some(Admission::Code));
        assert_eq!(quic.peer_admission(peer_b), Some(Admission::Invite(invite)));
    }

    // By the LAN token: the gate refuses. The game never hears of it; the person is disconnected.
    let lan_id = approved();
    let c = rig.join_lan(lan_id.clone());
    assert!(
        rig.run_until(20_000, |r| matches!(r.clients[c].s.phase(), ClientPhase::Disconnected(_) | ClientPhase::Failed(_))),
        "phase {:?}",
        rig.clients[c].s.phase()
    );
    assert!(rig.clients[c].s.my_slot().is_none());
    assert_eq!(seen.lock().unwrap().last().unwrap().admitted_by, Admission::Lan);
    assert_eq!(rig.host.player_count(), 2, "nobody else was seated");
    assert!(rig.host.lobby().pending.is_empty(), "the game never saw the refused joiner");
    let refused = seen.lock().unwrap().last().unwrap().peer;
    for _ in 0..200 {
        rig.step(); // time for anything the refused peer had queued, and its leave, to arrive
    }
    let told = rig.told.lock().unwrap();
    assert!(
        !told.iter().any(|e| matches!(e, HostNetEvent::Joined { peer, .. } | HostNetEvent::Left { peer } if *peer == refused)),
        "neither the join nor the leave of a refused peer reaches the game: {told:?}"
    );
    drop(told);
    // Refused, not banned: the same key comes back by code and is seated.
    let again = rig.join_code(lan_id);
    rig.seated(again);
    assert_eq!(rig.host.player_count(), 3);
    assert_eq!(seen.lock().unwrap().last().unwrap().admitted_by, Admission::Code);

    // A joiner whose link proved no attestation: the gate sees `persona: None` (and still the raw link),
    // and the game's own check refuses it.
    let before = seen.lock().unwrap().len();
    let bare = rig.join_code(Identity::ephemeral());
    assert!(rig.run_until(20_000, |_| seen.lock().unwrap().len() > before), "the gate is asked about a joiner with no attestation");
    {
        let seen = seen.lock().unwrap();
        let join = seen.last().unwrap();
        assert_eq!(join.persona, None);
        assert!(join.link.attestation.is_none());
        assert_ne!(join.link.pubkey, [0; 32], "the link still proved a runtime key");
    }
    // An attestation made for another runtime key is not this joiner's: unverified too.
    let before = seen.lock().unwrap().len();
    let (donor, _) = approved_persona();
    let borrowed = rig.join_code(Identity::ephemeral().with_attestation(donor.attestation().unwrap().to_string()));
    assert!(rig.run_until(20_000, |_| seen.lock().unwrap().len() > before));
    {
        let seen = seen.lock().unwrap();
        let join = seen.last().unwrap();
        assert!(join.link.attestation.is_some());
        assert_eq!(join.persona, None, "an attestation is for the key it names");
    }
    for _ in 0..300 {
        rig.step();
    }
    assert!(rig.clients[bare].s.my_slot().is_none());
    assert!(rig.clients[borrowed].s.my_slot().is_none());
    assert_eq!(rig.host.player_count(), 3, "neither unverified joiner was seated");
}

#[test]
fn a_seatless_host_on_a_listener_room_plays_to_results_with_the_rematch_off_and_returns_to_the_lobby() {
    let mut rig = Rig::new(false, None);
    let (a, b) = (rig.join_code(approved()), rig.join_lan(approved()));
    rig.seated(a);
    rig.seated(b);
    assert!(rig.host.host_slot().is_none());
    assert_eq!(rig.host.player_count(), 2);
    assert!(rig.quic.lock().unwrap().handle().unwrap().is_open());
    let started = Instant::now();
    assert!(rig.run_until(5_000, |r| r.host.epoch_id() > 0));
    rig.host.start(rig.now()).expect("two remote seats");
    assert!(!rig.quic.lock().unwrap().handle().unwrap().is_open(), "the door shuts when the match starts");
    assert!(
        rig.run_until(CAP_MS, |r| r.host.phase() == HostPhase::Results
            && r.clients.iter().all(|c| *c.s.phase() == ClientPhase::Results)),
        "no Results: host {:?}",
        rig.host.phase()
    );
    println!("match to Results took {:?} real, {} ms virtual", started.elapsed(), rig.now());
    assert_eq!(rig.host.violations().1, 0, "{:?}", rig.host.violations().0);
    assert_eq!(rig.host.summary().standings.len(), 2);
    assert!(!rig.quic.lock().unwrap().handle().unwrap().is_open(), "the door stays shut on the results screen");

    // Ready on the results screen starts nothing.
    let sends = rig.host.rematch_broadcasts();
    for c in &mut rig.clients {
        c.s.set_ready(true);
    }
    for _ in 0..400 {
        rig.step();
    }
    assert_eq!(rig.host.rematch_broadcasts(), sends);
    assert_eq!(rig.host.phase(), HostPhase::Results);

    // The Keep returns the room to the lobby: clients follow, the door reopens, and a newcomer is seated.
    assert!(rig.host.to_lobby());
    assert!(rig.run_until(10_000, |r| r.clients.iter().all(|c| *c.s.phase() == ClientPhase::Lobby)));
    assert!(rig.quic.lock().unwrap().handle().unwrap().is_open());
    let c = rig.join_code(approved());
    rig.seated(c);
    assert_eq!(rig.host.player_count(), 3);
    assert!(rig.host.host_slot().is_none());
}

#[test]
fn remove_peer_tells_the_player_and_a_fresh_join_is_admitted_while_a_kick_would_have_banned_the_key() {
    let mut rig = Rig::new(false, None);
    let invite_secret = secret(2);
    let invite = rig.listener.add_invite(net::APP_TAG, invite_secret).unwrap();
    rig.quic.lock().unwrap().handle().unwrap().set_invite_target(true).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    let player = approved();
    let a = rig.join_invite(player.clone(), &invite_secret);
    rig.seated(a);
    let bystander = rig.join_code(approved());
    rig.seated(bystander);
    let peer = rig.peer_of(a);
    assert_eq!(rig.quic.lock().unwrap().peers_admitted_by(invite), vec![peer]);

    assert!(rig.host.remove_peer(peer, "The Keep's owner removed your invite."));
    assert_eq!(rig.host.player_count(), 1, "the seat is free at once");
    assert!(rig.run_until(10_000, |r| r.clients[a].events.iter().any(|e| matches!(e, SessionEvent::Disconnected(_)))));
    let events = &rig.clients[a].events;
    let told = events.iter().position(|e| matches!(e, SessionEvent::Removed { .. })).expect("told why");
    assert_eq!(events[told], SessionEvent::Removed { reason: "The Keep's owner removed your invite.".into() });
    // An app that predates the message still sees Fray's "kicked", which it shows as "removed".
    let Some(SessionEvent::Disconnected(reason)) = events.iter().find(|e| matches!(e, SessionEvent::Disconnected(_))) else {
        panic!()
    };
    assert!(reason.contains("Kicked"), "{reason}");
    assert!(told < events.iter().position(|e| matches!(e, SessionEvent::Disconnected(_))).unwrap(), "the reason comes first");
    // The bystander is untouched.
    assert!(rig.clients[bystander].s.my_slot().is_some());
    // Once the game has been told of the leave, the transport no longer lists the removed peer.
    assert!(
        rig.run_until(10_000, |r| r.told.lock().unwrap().iter().any(|e| matches!(e, HostNetEvent::Left { peer: p } if *p == peer))),
        "the game is told the removed peer left"
    );
    {
        let quic = rig.quic.lock().unwrap();
        assert!(quic.peers_admitted_by(invite).is_empty(), "a removed peer is not still listed: {:?}", quic.peers_admitted_by(invite));
        assert_eq!(quic.peer_admission(peer), None);
    }

    // The same key joins again with the invite and is seated: no ban.
    let back = rig.join_invite(player.clone(), &invite_secret);
    rig.seated(back);
    assert_eq!(rig.host.player_count(), 2);
    // The rejoin is a new peer: the list holds it alone, not the old one.
    let new_peer = rig.peer_of(back);
    assert_ne!(new_peer, peer, "a rejoin gets a new peer id");
    assert_eq!(rig.quic.lock().unwrap().peers_admitted_by(invite), vec![new_peer]);

    // For contrast, `kick` bans the key for the room's life: it cannot come back.
    let slot = rig.clients[back].s.my_slot().unwrap();
    assert!(rig.host.kick(slot));
    assert!(rig.run_until(10_000, |r| r.clients[back].events.iter().any(|e| matches!(e, SessionEvent::Disconnected(_)))));
    let banned = rig.join_invite(player, &invite_secret);
    assert!(
        rig.run_until(20_000, |r| matches!(r.clients[banned].s.phase(), ClientPhase::Failed(_) | ClientPhase::Disconnected(_))),
        "a kicked key must not be seated"
    );
    assert!(rig.clients[banned].s.my_slot().is_none());
}

#[test]
fn a_keep_pass_from_the_host_reaches_the_client_as_an_event_and_one_for_another_key_is_dropped() {
    let mut rig = Rig::new(false, None);
    let a = rig.join_code(approved());
    rig.seated(a);
    let peer = rig.peer_of(a);
    let (key, pass) = (rig.keep_key(), secret(9));
    assert!(rig.host.send_keep_pass(peer, key, pass));
    assert!(rig.run_until(10_000, |r| r.clients[a].events.iter().any(|e| matches!(e, SessionEvent::KeepPass { .. }))));
    assert!(rig.clients[a].events.contains(&SessionEvent::KeepPass { host_key: key, secret: pass }));
    // A pass naming some other key is not the host's to give: dropped, session unharmed.
    assert!(rig.host.send_keep_pass(peer, [0x77; 32], secret(10)));
    for _ in 0..300 {
        rig.step();
    }
    let passes = rig.clients[a].events.iter().filter(|e| matches!(e, SessionEvent::KeepPass { .. })).count();
    assert_eq!(passes, 1);
    assert_eq!(*rig.clients[a].s.phase(), ClientPhase::Lobby);
    // Not a seated person: nothing sent.
    assert!(!rig.host.send_keep_pass(424_242, key, pass));
}

#[test]
fn join_invite_is_admitted_with_a_live_invite_and_words_a_revoked_one_for_a_keep() {
    let mut rig = Rig::new(false, None);
    let live = secret(3);
    let invite = rig.listener.add_invite(net::APP_TAG, live).unwrap();
    rig.quic.lock().unwrap().handle().unwrap().set_invite_target(true).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    let ok = rig.join_invite(approved(), &live);
    rig.seated(ok);
    assert_eq!(rig.quic.lock().unwrap().peers_admitted_by(invite), vec![rig.peer_of(ok)]);

    // The host's key pinned wrong: the Keep's answer names another host, so it is ignored, as an unlive invite is.
    let wrong_key = {
        let id = approved();
        let link = net::join_invite_with_relay(&rig.cfg, &id, &live, [0x11; 32], Box::new(rig.hub.client()));
        rig.client(link)
    };
    // The invite is revoked: nobody answers it. The text speaks of the Keep and the invite, not a room code.
    assert!(rig.listener.remove_invite(net::APP_TAG, invite));
    std::thread::sleep(Duration::from_millis(400));
    let revoked = rig.join_invite(approved(), &live);
    let want = ClientPhase::Failed(format!("{} [FindingHost]", net::INVITE_NO_ANSWER));
    assert!(rig.run_until(CAP_MS, |r| matches!(r.clients[revoked].s.phase(), ClientPhase::Failed(_))));
    assert_eq!(*rig.clients[revoked].s.phase(), want);
    assert!(rig.run_until(CAP_MS, |r| matches!(r.clients[wrong_key].s.phase(), ClientPhase::Failed(_))));
    assert_eq!(*rig.clients[wrong_key].s.phase(), want);
    // A code join with a code nobody answers is worded for a room code.
    let wrong_code = {
        let id = approved();
        let link = QuicClient::new(decented_net::join_with_relay(&rig.cfg, &id, "ZZZZZZ", Box::new(rig.hub.client())));
        rig.client(link)
    };
    assert!(rig.run_until(CAP_MS, |r| matches!(r.clients[wrong_code].s.phase(), ClientPhase::Failed(_))));
    let ClientPhase::Failed(text) = rig.clients[wrong_code].s.phase().clone() else { unreachable!() };
    assert_eq!(text, "No game answered that code. Check the code and that the room is still open. [FindingHost]");
}

#[test]
fn join_failure_text_words_only_the_two_invite_failures_for_a_keep() {
    use decented_net::{FailReason, JoinStage};
    let words = |r: FailReason, s: JoinStage, invite: bool| net::join_failure_text(&r, s, invite);
    assert_eq!(words(FailReason::NoAnswer, JoinStage::FindingHost, true), format!("{} [FindingHost]", net::INVITE_NO_ANSWER));
    assert_eq!(words(FailReason::NotAdmitted, JoinStage::Connecting, true), format!("{} [Connecting]", net::INVITE_NOT_ADMITTED));
    assert!(!words(FailReason::NoAnswer, JoinStage::FindingHost, true).contains("Code"));
    // A code nobody answers has its own words; every other reason keeps Fray's.
    assert_eq!(words(FailReason::RoomFull, JoinStage::Connecting, true), format!("{} [Connecting]", FailReason::RoomFull));
    assert_eq!(words(FailReason::NoAnswer, JoinStage::FindingHost, false), format!("{} [FindingHost]", net::CODE_NO_ANSWER));
    assert_eq!(words(FailReason::NotAdmitted, JoinStage::Connecting, false), format!("{} [Connecting]", FailReason::NotAdmitted));
}

#[test]
fn host_room_on_builds_a_seatless_room_on_a_listener() {
    let listener = Listener::bind(ListenerConfig { stun: Vec::new(), upnp: false, ..ListenerConfig::new() }).unwrap();
    let mut cfg = NetConfig::new(std::env::temp_dir().join("twang-keep-unused"), net::APP_TAG).lan_only();
    cfg.host_has_player = true; // the helper clears it
    let keep = approved();
    let mut room = net::host_room_on(&listener, &cfg, &keep, "A Keep room that has a rather long name");
    let started = Instant::now();
    while !room.is_ready() {
        assert!(room.poll().is_none());
        assert!(room.failure().is_none(), "{:?}", room.failure());
        assert!(started.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(listener.room_count(), 1);
    assert!(room.handle_mut().unwrap().rotate_code().is_ok(), "the Keep rotates a room's code through the listener's handle");
    // Every one of Fray's seats is a person's: eight can join.
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], listener.local_addr().unwrap().port()));
    let token = room.handle().unwrap().lan_token();
    let clients: Vec<_> = (0..MAX).map(|_| decented_net::join_addr(&cfg, &approved(), addr, &token)).collect();
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut joined = 0;
    while joined < MAX && Instant::now() < deadline {
        if let Some(HostNetEvent::Joined { .. }) = room.poll() {
            joined += 1;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    drop(clients);
    assert_eq!(joined, MAX, "host_has_player must be false so all {MAX} seats are open to people");
}
