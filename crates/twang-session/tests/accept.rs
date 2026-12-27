//! Bluetooth joiners need the host's Accept before they are seated; LAN and
//! direct joiners never do. "Bluetooth" is whatever the transport's `path`
//! says, never anything the joiner sends.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use twang_session::proto::{self, LinkKind, RejectReason, ToClient, ToHost};
use twang_session::transport::{HostNetEvent, LinkPath, PeerKey};
use twang_session::*;

#[derive(Default)]
struct Calls {
    inbox: VecDeque<HostNetEvent>,
    kicked: Vec<PeerKey>,
    disconnected: Vec<PeerKey>,
    timed_out: Vec<PeerKey>,
    sent: Vec<(PeerKey, ToClient)>,
}

#[derive(Clone, Default)]
struct Rec(Arc<Mutex<Calls>>);

impl Rec {
    fn join(&self, peer: PeerKey, path: LinkPath, key: Option<u8>) {
        let persona = key.map(|k| PeerPersona { pubkey: [k; 32], attestation: None, inbox_relays: Vec::new() });
        self.0.lock().unwrap().inbox.push_back(HostNetEvent::Joined { peer, path, persona, nearby: false });
    }
    /// A peer the transport marks `nearby` (or not), with this attestation.
    fn join_marked(&self, peer: PeerKey, path: LinkPath, nearby: bool, attestation: Option<&str>) {
        let persona = Some(PeerPersona { pubkey: [peer as u8; 32], attestation: attestation.map(Into::into), inbox_relays: vec!["wss://relay.example".into()] });
        self.0.lock().unwrap().inbox.push_back(HostNetEvent::Joined { peer, path, persona, nearby });
    }
    fn refused(&self, peer: PeerKey) -> bool {
        self.got(peer, |m| matches!(m, ToClient::Reject { reason: RejectReason::Unverified })) && self.0.lock().unwrap().disconnected.contains(&peer)
    }
    fn hello(&self, peer: PeerKey) {
        self.hello_v(peer, proto::PROTO_VERSION);
    }
    fn hello_named(&self, peer: PeerKey, name: &str) {
        let bytes = proto::encode(&ToHost::Hello { name: name.into(), style: twang_session::Style::palette(0), nonce: [peer as u8; 32] }).unwrap();
        self.0.lock().unwrap().inbox.push_back(HostNetEvent::Reliable { peer, bytes });
    }
    fn fresh(&self, peer: PeerKey, nonce: [u8; 32]) {
        let bytes = proto::encode(&ToHost::Fresh { nonce }).unwrap();
        self.0.lock().unwrap().inbox.push_back(HostNetEvent::Reliable { peer, bytes });
    }
    fn ping(&self, peer: PeerKey) {
        let bytes = proto::encode(&ToHost::Ping { id: 1, client_t: 5 }).unwrap();
        self.0.lock().unwrap().inbox.push_back(HostNetEvent::Reliable { peer, bytes });
    }
    fn ponged(&self, peer: PeerKey) -> bool {
        self.got(peer, |m| matches!(m, ToClient::Pong { .. }))
    }
    fn hello_v(&self, peer: PeerKey, v: u8) {
        let mut bytes = proto::encode(&ToHost::Hello { name: format!("P{peer}"), style: twang_session::Style::palette(0), nonce: [peer as u8; 32] }).unwrap();
        bytes[0] = v;
        self.0.lock().unwrap().inbox.push_back(HostNetEvent::Reliable { peer, bytes });
    }
    fn got(&self, peer: PeerKey, f: impl Fn(&ToClient) -> bool) -> bool {
        self.0.lock().unwrap().sent.iter().any(|(p, m)| *p == peer && f(m))
    }
    fn welcomed(&self, peer: PeerKey) -> bool {
        self.got(peer, |m| matches!(m, ToClient::Welcome { .. }))
    }
    fn gets_roster(&self, peer: PeerKey) -> bool {
        self.got(peer, |m| matches!(m, ToClient::Lobby(_) | ToClient::Persona { .. } | ToClient::Epoch { .. }))
    }
}

impl HostTransport for Rec {
    fn poll(&mut self) -> Option<HostNetEvent> {
        self.0.lock().unwrap().inbox.pop_front()
    }
    fn send_reliable(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        if let Ok(m) = proto::decode::<ToClient>(&bytes) {
            self.0.lock().unwrap().sent.push((peer, m));
        }
    }
    fn send_lossy(&mut self, _: PeerKey, _: Vec<u8>) {}
    fn kick(&mut self, peer: PeerKey) {
        self.0.lock().unwrap().kicked.push(peer);
    }
    fn disconnect(&mut self, peer: PeerKey) {
        self.0.lock().unwrap().disconnected.push(peer);
    }
    fn confirm_timeout(&mut self, peer: PeerKey) {
        self.0.lock().unwrap().timed_out.push(peer);
    }
    fn set_open(&mut self, _: bool) {}
    fn set_open_keeping_token(&mut self, _: bool) {}
    fn rtt_ms(&self, _: PeerKey) -> Option<u32> {
        None
    }
    fn shutdown(&mut self) {}
}

fn host(rec: &Rec) -> HostAuthority {
    HostAuthority::new(Box::new(rec.clone()), HostConfig { seed: Some(1), ..HostConfig::default() })
}

#[test]
fn a_bluetooth_peer_is_not_seated_until_the_host_accepts_but_a_lan_peer_is() {
    let rec = Rec::default();
    let mut h = host(&rec);
    rec.join(1, LinkPath::Lan, Some(1));
    rec.join(2, LinkPath::Bluetooth, Some(2));
    rec.hello(1);
    rec.hello(2);
    h.update(10);
    assert_eq!(h.player_count(), 1, "only the LAN peer");
    assert!(rec.welcomed(1));
    assert!(!rec.welcomed(2), "no welcome, no slot");
    assert!(!rec.gets_roster(2), "a waiting joiner is told nothing about the room");
    let lobby = h.lobby();
    assert_eq!(lobby.pending.len(), 1);
    assert_eq!(lobby.pending[0].link, LinkKind::Bluetooth);
    assert!(lobby.pending[0].awaiting_accept);
    let reqs = h.join_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].peer, 2);
    assert_eq!(reqs[0].persona.as_ref().map(|p| p.pubkey), Some([2; 32]), "the proven key, for the prompt");
    assert_eq!(reqs[0].hello_name, "P2");

    assert!(h.accept_pending(2));
    assert_eq!(h.player_count(), 2);
    assert!(rec.welcomed(2));
    assert!(h.join_requests().is_empty());
    let l = h.lobby();
    assert!(l.pending.is_empty());
    assert!(l.players.iter().any(|p| p.link == LinkKind::Bluetooth), "shown as Bluetooth, not LAN");
    assert!(l.players.iter().any(|p| p.link == LinkKind::Lan));
}

/// A room that checks attestations ("good" is the valid one).
fn checking_host(rec: &Rec, nearby_guests: bool) -> HostAuthority {
    let check = PersonaCheck::new(|p| if p.attestation.as_deref() == Some("good") { Ok(()) } else { Err("expired".into()) });
    HostAuthority::new(Box::new(rec.clone()), HostConfig { seed: Some(1), require_persona: Some(check), nearby_guests, ..HostConfig::default() })
}

fn attestation_of(h: &HostAuthority, peer: PeerKey) -> Option<String> {
    h.lobby().players.iter().map(|p| p.slot).filter_map(|s| h.persona(s)).find(|p| p.pubkey == [peer as u8; 32]).expect("seated").attestation.clone()
}

#[test]
fn a_guest_close_by_is_seated_and_an_attestation_that_fails_is_dropped() {
    let rec = Rec::default();
    let mut h = checking_host(&rec, true);
    rec.join_marked(1, LinkPath::Lan, true, None);
    rec.join_marked(2, LinkPath::Lan, true, Some("expired one"));
    rec.join_marked(3, LinkPath::Lan, true, Some("good"));
    (1..=3).for_each(|p| rec.hello(p));
    h.update(10);
    assert_eq!(h.player_count(), 3);
    assert!((1..=3).all(|p| rec.welcomed(p) && !rec.refused(p)));
    assert!(h.take_refusals().is_empty(), "nobody was turned away");
    assert_eq!(attestation_of(&h, 1), None);
    assert_eq!(attestation_of(&h, 2), None, "one that failed is never kept, forwarded or shown");
    assert_eq!(attestation_of(&h, 3).as_deref(), Some("good"));
    // Nobody was sent a byte of the failed one.
    let sent = rec.0.lock().unwrap();
    let parts: Vec<u8> = sent.sent.iter().filter_map(|(_, m)| if let ToClient::Persona { bytes, .. } = m { Some(bytes.clone()) } else { None }).flatten().collect();
    assert!(!String::from_utf8_lossy(&parts).contains("expired"));
}

/// `path` is the joiner's own word, so a claimed LAN path opens nothing.
#[test]
fn a_joiner_that_only_claims_the_lan_is_refused() {
    let rec = Rec::default();
    let mut h = checking_host(&rec, true);
    rec.join_marked(1, LinkPath::Lan, false, None);
    rec.join_marked(2, LinkPath::Lan, false, Some("expired one"));
    rec.join_marked(3, LinkPath::Direct, false, None);
    rec.join_marked(4, LinkPath::Bluetooth, false, None);
    rec.join_marked(5, LinkPath::Direct, false, Some("good"));
    (1..=5).for_each(|p| rec.hello(p));
    h.update(10);
    assert!((1..=4).all(|p| rec.refused(p) && !rec.welcomed(p)));
    assert!(rec.welcomed(5), "signed in, from anywhere");
    assert_eq!(h.player_count(), 1);
    assert_eq!(h.take_refusals().len(), 4);
}

#[test]
fn a_room_that_did_not_opt_in_refuses_guests_from_anywhere() {
    assert!(!HostConfig::default().nearby_guests);
    let rec = Rec::default();
    let mut h = checking_host(&rec, false);
    rec.join_marked(1, LinkPath::Lan, true, None);
    rec.join_marked(2, LinkPath::Bluetooth, true, None);
    // Not even a peer with no proven key gets by in a room that did.
    let rec2 = Rec::default();
    let mut open = checking_host(&rec2, true);
    rec2.0.lock().unwrap().inbox.push_back(HostNetEvent::Joined { peer: 1, path: LinkPath::Lan, persona: None, nearby: true });
    h.update(10);
    open.update(10);
    assert!(rec.refused(1) && rec.refused(2) && rec2.refused(1));
}

#[test]
fn a_bluetooth_guest_still_waits_for_the_accept() {
    let rec = Rec::default();
    let mut h = checking_host(&rec, true);
    rec.join_marked(1, LinkPath::Bluetooth, true, Some("expired one"));
    rec.hello(1);
    h.update(10);
    assert_eq!(h.player_count(), 0);
    assert!(!rec.welcomed(1) && !rec.refused(1));
    let asked = h.join_requests();
    assert_eq!((asked.len(), asked[0].hello_name.as_str()), (1, "P1"));
    assert_eq!(asked[0].persona.as_ref().and_then(|p| p.attestation.clone()), None, "the prompt is not given one that failed");
    assert!(h.accept_pending(1));
    assert_eq!(h.player_count(), 1);
    assert!(rec.welcomed(1));
}

#[test]
fn accepting_early_seats_the_peer_when_its_hello_arrives() {
    let rec = Rec::default();
    let mut h = host(&rec);
    rec.join(5, LinkPath::Bluetooth, None);
    h.update(10);
    assert!(h.join_requests().is_empty(), "nothing to ask until it says Hello");
    assert!(h.accept_pending(5));
    assert!(!h.accept_pending(5), "once");
    assert_eq!(h.player_count(), 0);
    rec.hello(5);
    h.update(20);
    assert_eq!(h.player_count(), 1);
    assert!(rec.welcomed(5));
}

#[test]
fn lan_and_direct_peers_never_need_accept() {
    let rec = Rec::default();
    let mut h = host(&rec);
    rec.join(1, LinkPath::Lan, None);
    rec.join(2, LinkPath::Direct, None);
    h.update(5);
    assert!(!h.accept_pending(1));
    assert!(!h.accept_pending(2));
    assert!(!h.accept_pending(99), "not a pending peer");
    rec.hello(1);
    rec.hello(2);
    h.update(10);
    assert_eq!(h.player_count(), 2);
    assert!(h.join_requests().is_empty());
}

#[test]
fn declining_closes_the_link_and_a_declined_peer_cannot_be_seated() {
    let rec = Rec::default();
    let mut h = host(&rec);
    rec.join(3, LinkPath::Bluetooth, Some(3));
    rec.hello(3);
    h.update(10);
    assert_eq!(h.join_requests().len(), 1);
    h.kick_pending(3);
    assert_eq!(rec.0.lock().unwrap().kicked, vec![3], "the transport closes the link");
    assert!(h.join_requests().is_empty());
    assert!(!h.accept_pending(3), "gone");
    rec.hello(3);
    h.update(20);
    assert_eq!(h.player_count(), 0);
}

#[test]
fn an_unanswered_request_times_out_and_the_link_is_dropped() {
    let rec = Rec::default();
    let mut h = host(&rec);
    rec.join(4, LinkPath::Bluetooth, None);
    h.update(1000);
    rec.hello(4);
    h.update(1010);
    // The joiner's own 30 s confirm clock no longer applies once it confirmed.
    h.update(1010 + 40_000);
    assert_eq!(h.join_requests().len(), 1);
    h.update(1010 + ACCEPT_TIMEOUT_MS);
    assert!(h.join_requests().is_empty());
    assert_eq!(h.player_count(), 0);
    // The joiner is told it took too long (the confirm-timeout
    // close, "Took too long - try joining again"), not that the connection
    // was lost; and it is not banned.
    let c = rec.0.lock().unwrap();
    assert_eq!(c.timed_out, vec![4]);
    assert!(c.disconnected.is_empty(), "{:?}", c.disconnected);
    assert!(c.kicked.is_empty());
}

#[test]
fn a_resent_hello_neither_resets_the_accept_clock_nor_changes_the_name() {
    let rec = Rec::default();
    let mut h = host(&rec);
    rec.join(4, LinkPath::Bluetooth, Some(4));
    h.update(1000);
    rec.hello_named(4, "A");
    h.update(1010);
    // 50 s in, the knocker sends another Hello under a different name.
    rec.hello_named(4, "B");
    h.update(1010 + 50_000);
    let reqs = h.join_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].hello_name, "A", "the name the host read stays the name it accepts");
    // The clock still runs from the first Hello: it is gone 60 s after it.
    h.update(1010 + ACCEPT_TIMEOUT_MS);
    assert!(h.join_requests().is_empty(), "a re-sent Hello must not hold the slot");
    assert_eq!(rec.0.lock().unwrap().timed_out, vec![4]);

    // And what the host accepts is what is seated.
    rec.join(5, LinkPath::Bluetooth, Some(5));
    rec.hello_named(5, "A");
    rec.hello_named(5, "B");
    h.update(100_000);
    assert!(h.accept_pending(5));
    let names: Vec<String> = h.lobby().players.into_iter().map(|p| p.name).collect();
    assert_eq!(names, vec!["A".to_string()]);
}

#[test]
fn a_stranger_waiting_for_accept_is_not_answered_when_it_pings() {
    let rec = Rec::default();
    let mut h = host(&rec);
    rec.join(1, LinkPath::Bluetooth, Some(1));
    rec.join(2, LinkPath::Lan, Some(2));
    rec.ping(1);
    rec.ping(2);
    rec.hello_named(1, "Bt");
    rec.ping(1);
    h.update(10);
    assert!(!rec.ponged(1), "no Pong (and so no host clock) before Accept");
    assert!(rec.ponged(2), "a LAN peer is answered as before");
    // Once accepted and seated it is answered like anyone.
    assert!(h.accept_pending(1));
    rec.ping(1);
    h.update(20);
    assert!(rec.ponged(1));
}

#[test]
fn turning_the_door_off_drops_the_waiting_bluetooth_peers_and_no_one_else() {
    let rec = Rec::default();
    let mut h = host(&rec);
    rec.join(1, LinkPath::Lan, None);
    rec.join(2, LinkPath::Bluetooth, Some(2));
    rec.join(3, LinkPath::Bluetooth, Some(3));
    rec.join(4, LinkPath::Bluetooth, Some(4));
    rec.hello(1);
    rec.hello(2);
    rec.hello(3);
    h.update(10);
    assert!(h.accept_pending(2));
    h.drop_waiting_bluetooth();
    let c = rec.0.lock().unwrap();
    let mut gone = c.disconnected.clone();
    gone.sort();
    assert_eq!(gone, vec![3, 4], "the one with a Hello and the one without");
    assert!(c.kicked.is_empty(), "not banned");
    drop(c);
    assert_eq!(h.player_count(), 2, "the LAN peer and the accepted Bluetooth peer stay");
    assert!(h.join_requests().is_empty());
}

/// Over Bluetooth the confirm step (after a slower link set-up)
/// gets 60 s, not the 30 s a LAN joiner gets; either way a joiner that runs
/// out of time is told it took too long (the confirm-timeout close), never
/// banned, and the host's screen just loses the row.
#[test]
fn a_bluetooth_joiner_gets_60_s_to_confirm_and_a_lan_joiner_30() {
    use twang_session::host::{BT_PENDING_TIMEOUT_MS, PENDING_TIMEOUT_MS};
    assert_eq!((PENDING_TIMEOUT_MS, BT_PENDING_TIMEOUT_MS), (30_000, 60_000));
    let rec = Rec::default();
    let mut h = host(&rec);
    rec.join(6, LinkPath::Bluetooth, None);
    rec.join(7, LinkPath::Lan, None);
    h.update(100);
    h.update(100 + PENDING_TIMEOUT_MS);
    assert_eq!(rec.0.lock().unwrap().timed_out, vec![7], "the LAN joiner is out at 30 s");
    assert_eq!(h.lobby().pending.len(), 1, "the Bluetooth joiner is still confirming at 30 s");
    h.update(100 + BT_PENDING_TIMEOUT_MS - 1);
    assert_eq!(h.lobby().pending.len(), 1);
    h.update(100 + BT_PENDING_TIMEOUT_MS);
    let c = rec.0.lock().unwrap();
    assert_eq!(c.timed_out, vec![7, 6], "told it took too long");
    assert!(c.disconnected.is_empty() && c.kicked.is_empty(), "{:?} {:?}", c.disconnected, c.kicked);
    drop(c);
    assert!(h.lobby().pending.is_empty());
}

#[test]
fn an_old_protocol_hello_over_bluetooth_still_gets_the_version_reject() {
    let rec = Rec::default();
    let mut h = host(&rec);
    rec.join(7, LinkPath::Bluetooth, None);
    rec.hello_v(7, proto::PROTO_VERSION - 1);
    h.update(10);
    assert!(rec.got(7, |m| *m == ToClient::Reject { reason: RejectReason::Version }));
    assert_eq!(rec.0.lock().unwrap().disconnected, vec![7]);
    assert_eq!(h.player_count(), 0);
}

#[test]
fn accepting_after_the_match_started_is_refused_in_progress_not_seated() {
    let rec = Rec::default();
    let mut h = host(&rec);
    rec.join(1, LinkPath::Lan, None);
    rec.join(2, LinkPath::Lan, None);
    rec.join(8, LinkPath::Bluetooth, None);
    rec.hello(1);
    rec.hello(2);
    rec.hello(8);
    h.update(10);
    assert_eq!(h.player_count(), 2);
    h.start(20).unwrap();
    assert!(h.accept_pending(8));
    assert!(rec.got(8, |m| *m == ToClient::Reject { reason: RejectReason::InProgress }));
    assert!(!rec.welcomed(8));
}

/// A Bluetooth joiner waiting for the Accept keeps its held nonce fresh with
/// `Fresh`, under the seated limit: at most one per 2 s from
/// the last nonce taken (the Hello's included), else a bad message. A peer
/// that is not waiting at the door gets nothing from a `Fresh`.
#[test]
fn a_waiting_joiner_refreshes_its_nonce_at_most_once_per_two_seconds() {
    let rec = Rec::default();
    let mut h = host(&rec);
    rec.join(4, LinkPath::Bluetooth, Some(4));
    rec.join(5, LinkPath::Bluetooth, Some(5));
    h.update(1000);
    rec.hello(4);
    h.update(1010);
    rec.fresh(4, [9; 32]);
    h.update(1500);
    assert_eq!(h.counters().bad_input, 1, "0.5 s after the Hello is too soon");
    rec.fresh(4, [10; 32]);
    h.update(3020);
    assert_eq!(h.counters().bad_input, 1, "2 s after the Hello is fine");
    rec.fresh(4, [11; 32]);
    h.update(4000);
    assert_eq!(h.counters().bad_input, 2, "and the clock restarts from the last one taken");
    // No Hello yet: nothing is held, nothing changes, no strike.
    rec.fresh(5, [12; 32]);
    h.update(6000);
    assert_eq!(h.counters().bad_input, 2);
    assert_eq!(h.join_requests().len(), 1);
}

/// A waiting joiner's `Fresh` keeps its nonce fresh, never its place in
/// the queue. The Accept clock runs from the Hello alone, so a joiner that
/// sends a `Fresh` every 2 s for the whole wait is still dropped 60 s after
/// its Hello (the confirm-timeout close, not a ban).
#[test]
fn a_waiting_joiners_fresh_does_not_reset_the_accept_clock() {
    let rec = Rec::default();
    let mut h = host(&rec);
    rec.join(4, LinkPath::Bluetooth, Some(4));
    h.update(1000);
    rec.hello(4);
    h.update(1010);
    let mut t = 1010;
    let mut n = 20u8;
    while t + 2_000 < 1010 + ACCEPT_TIMEOUT_MS {
        t += 2_000;
        rec.fresh(4, [n; 32]);
        n += 1;
        h.update(t);
    }
    assert_eq!(h.counters().bad_input, 0, "every Fresh was within the rate limit");
    assert_eq!(h.join_requests().len(), 1, "still waiting just before 60 s");
    assert!(rec.0.lock().unwrap().timed_out.is_empty());
    h.update(1010 + ACCEPT_TIMEOUT_MS);
    assert!(h.join_requests().is_empty(), "60 s after the Hello it is gone, Fresh or not");
    assert_eq!(h.player_count(), 0);
    let c = rec.0.lock().unwrap();
    assert_eq!(c.timed_out, vec![4], "told it took too long");
    assert!(c.disconnected.is_empty() && c.kicked.is_empty(), "{:?} {:?}", c.disconnected, c.kicked);
}

/// A waiting joiner's `Fresh` starts no epoch and bumps no epoch id: its
/// nonce reaches no other viewer until it is seated. The host has a key, so
/// epochs are live; a LAN peer is seated and has had its epoch.
#[test]
fn a_waiting_joiners_fresh_starts_no_epoch() {
    let rec = Rec::default();
    let mut h = HostAuthority::new(
        Box::new(rec.clone()),
        HostConfig { seed: Some(1), host_pubkey: Some([0xAA; 32]), ..HostConfig::default() },
    );
    rec.join(1, LinkPath::Lan, Some(1));
    rec.join(2, LinkPath::Bluetooth, Some(2));
    h.update(1000);
    rec.hello(1);
    h.update(1010);
    assert_eq!(h.player_count(), 1);
    assert!(h.epoch_id() >= 1, "the seated LAN peer has had its epoch");
    rec.hello(2);
    h.update(1100);
    let epochs = |rec: &Rec| rec.0.lock().unwrap().sent.iter().filter(|(_, m)| matches!(m, ToClient::Epoch { .. })).count();
    let (id, sent) = (h.epoch_id(), epochs(&rec));
    // Two Fresh, each past the 2 s limit and the 0.5 s epoch gap, but before
    // the 5 s heartbeat that would start an epoch on its own.
    rec.fresh(2, [30; 32]);
    h.update(3200);
    rec.fresh(2, [31; 32]);
    h.update(5300);
    assert_eq!(h.counters().bad_input, 0);
    assert_eq!(h.epoch_id(), id, "a waiting Fresh starts no epoch");
    assert_eq!(epochs(&rec), sent, "and nobody is sent one");
    assert_eq!(h.join_requests().len(), 1);
}

// ─── The lobby 3-2-1 and the host's own Accept / Kick ───────────────────────

impl Rec {
    fn msg(&self, peer: PeerKey, m: ToHost) {
        let bytes = proto::encode(&m).unwrap();
        self.0.lock().unwrap().inbox.push_back(HostNetEvent::Reliable { peer, bytes });
    }
    fn count_of(&self, f: impl Fn(&ToClient) -> bool) -> usize {
        self.0.lock().unwrap().sent.iter().filter(|(_, m)| f(m)).count()
    }
}

/// Two ready LAN peers in a lobby with a lobby 3-2-1 running; returns the host and the 3-2-1's end.
fn counting(rec: &Rec) -> (HostAuthority, u64) {
    let mut h = host(rec);
    for p in [1u32, 2] {
        rec.join(p, LinkPath::Lan, Some(p as u8));
        rec.hello(p);
    }
    h.update(10);
    assert_eq!(h.player_count(), 2);
    for p in [1u32, 2] {
        rec.msg(p, ToHost::Ready(true));
    }
    h.update(20);
    assert_eq!(h.rematch_broadcasts(), 1, "everyone is ready: the 3-2-1 started");
    (h, 20 + host::COUNTDOWN_MS)
}

/// Step the host to just before `to` in 100 ms frames, the ready peers keeping themselves alive.
fn run_to(h: &mut HostAuthority, rec: &Rec, from: u64, to: u64) {
    let mut t = from;
    while t + 100 < to {
        t += 100;
        for p in [1u32, 2] {
            rec.msg(p, ToHost::StillReady);
        }
        h.update(t);
    }
}

#[test]
fn an_accept_between_frames_just_before_the_zero_cancels_the_3_2_1_instead_of_starting_with_the_newcomer() {
    let rec = Rec::default();
    let (mut h, ends_at) = counting(&rec);
    rec.join(3, LinkPath::Bluetooth, Some(3));
    rec.hello(3);
    h.update(30);
    assert_eq!(h.lobby().pending.len(), 1);
    run_to(&mut h, &rec, 30, ends_at);
    // The host taps Accept between frames; the next frame reaches the 0.
    assert!(h.accept_pending(3));
    for p in [1u32, 2] {
        rec.msg(p, ToHost::StillReady);
    }
    h.update(ends_at);
    assert_eq!(h.phase(), HostPhase::Lobby, "no match starts with an unready newcomer");
    assert_eq!(h.player_count(), 3);
    assert_eq!(rec.count_of(|m| matches!(m, ToClient::Start(_))), 0);
    assert!(rec.got(1, |m| matches!(m, ToClient::RematchCancelled)), "and everyone is told it is off");
}

#[test]
fn a_kick_between_frames_just_before_the_zero_restarts_the_3_2_1_for_the_rest() {
    let rec = Rec::default();
    let mut h = host(&rec);
    for p in [1u32, 2, 3] {
        rec.join(p, LinkPath::Lan, Some(p as u8));
        rec.hello(p);
    }
    h.update(10);
    for p in [1u32, 2, 3] {
        rec.msg(p, ToHost::Ready(true));
    }
    h.update(20);
    let ends_at = 20 + host::COUNTDOWN_MS;
    assert_eq!(h.rematch_broadcasts(), 1);
    let mut t = 20;
    while t + 100 < ends_at {
        t += 100;
        for p in [1u32, 2, 3] {
            rec.msg(p, ToHost::StillReady);
        }
        h.update(t);
    }
    let slot = h.lobby().players[2].slot;
    h.kick(slot);
    for p in [1u32, 2] {
        rec.msg(p, ToHost::StillReady);
    }
    h.update(ends_at);
    assert_eq!(h.phase(), HostPhase::Lobby, "the kick is judged first");
    assert_eq!(rec.count_of(|m| matches!(m, ToClient::Start(_))), 0);
    assert!(h.rematch_broadcasts() >= 2, "a fresh 3-2-1 from 3 for the two left");
}

#[test]
fn a_force_start_in_the_same_millisecond_the_3_2_1_began_still_cancels_it() {
    let rec = Rec::default();
    let (mut h, ends_at) = counting(&rec);
    // Same host time as the countdown's first frame: `start()` would end at the same instant.
    h.start(20).unwrap();
    assert_eq!(h.phase(), HostPhase::Countdown);
    assert!(rec.got(1, |m| matches!(m, ToClient::RematchCancelled)), "the lobby 3-2-1 is called off, so no phone treats it as the match's");
    let _ = ends_at;
}
