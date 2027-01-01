//! Regressions from a review of the network layer: hostile numbers from
//! a peer never reach another phone's simulation, pending joiners are visible
//! and bounded, snapshot relays are rate-limited.

use std::sync::atomic::Ordering;

use twang_core::{
    layout_for_with, BallEntry, BallSnap, BotController, Difficulty, Exit, FieldSim, FieldSnapshot,
    Mode, Tunables, Vec2,
};
use twang_session::proto::{self, StartInfo, ToClient, ToHost};
use twang_session::transport::{ClientNetEvent, LoopbackClient};
use twang_session::{
    sanity, BallState, ClientPhase, ClientSession, ClientTransport, HostAuthority, HostConfig,
    HostPhase, LoopClock, LoopbackConfig, LoopbackHub,
};

struct Rig {
    host: HostAuthority,
    ms: std::sync::Arc<std::sync::atomic::AtomicU64>,
    now: u64,
}

impl Rig {
    fn tick(&mut self, dt: u64) {
        self.now += dt;
        self.ms.store(self.now, Ordering::Relaxed);
        self.host.update(self.now);
    }
}

fn rig(players: usize) -> (Rig, LoopbackHub, Vec<LoopbackClient>) {
    let (clock, ms) = LoopClock::manual();
    let hub = LoopbackHub::new(clock, 1);
    let host = HostAuthority::new(Box::new(hub.host()), HostConfig { seed: Some(1), ..HostConfig::default() });
    let mut r = Rig { host, ms, now: 1 };
    let mut cs: Vec<LoopbackClient> = (0..players).map(|_| hub.connect(LoopbackConfig::PERFECT)).collect();
    r.tick(0);
    for (i, c) in cs.iter_mut().enumerate() {
        c.send_reliable(proto::encode(&ToHost::Hello { name: format!("P{i}"), style: twang_session::Style::palette(i as u8), nonce: [i as u8; 32] }).unwrap());
    }
    r.tick(10);
    (r, hub, cs)
}

fn drain(c: &mut LoopbackClient) -> Vec<ToClient> {
    let mut out = Vec::new();
    while let Some(ev) = c.poll() {
        if let ClientNetEvent::Reliable(b) | ClientNetEvent::Lossy(b) = ev {
            if let Ok(m) = proto::decode::<ToClient>(&b) {
                out.push(m);
            }
        }
    }
    out
}

/// Start a duel and return (index of the client that got the first ball, its ball id).
fn first_ball(r: &mut Rig, cs: &mut [LoopbackClient]) -> (usize, u32) {
    r.host.start(r.now).unwrap();
    for _ in 0..500 {
        r.tick(20);
        for (i, c) in cs.iter_mut().enumerate() {
            for m in drain(c) {
                if let ToClient::BallEnter { entry, .. } = m {
                    return (i, entry.id);
                }
            }
        }
    }
    panic!("no ball issued");
}

fn exit(ball: u32, velocity: Vec2, x: f32, now: u64, to: u8) -> Vec<u8> {
    proto::encode(&ToHost::BallExit {
        ball,
        via: Exit::Lane { slot: to, x, index: 0, count: 1 },
        velocity,
        power: true,
        last_hitter: Some(0),
        family: ball,
        sent_at: now,
    })
    .unwrap()
}

#[test]
fn h2_non_finite_hand_offs_are_never_forwarded_and_the_ball_is_respawned() {
    for (velocity, x) in [
        (Vec2::new(f32::NAN, f32::INFINITY), f32::NAN),
        (Vec2::new(0.0, f32::INFINITY), 0.5),
        (Vec2::new(0.1, 0.5), f32::NEG_INFINITY),
    ] {
        let (mut r, _hub, mut cs) = rig(2);
        let (a, ball) = first_ball(&mut r, &mut cs);
        let v = 1 - a;
        r.tick(3000);
        drain(&mut cs[v]);
        cs[a].send_reliable(proto::encode(&ToHost::BallArrived { ball }).unwrap());
        cs[a].send_reliable(exit(ball, velocity, x, r.now, v as u8));
        r.tick(10);
        for m in drain(&mut cs[v]) {
            if let ToClient::BallEnter { entry, .. } = m {
                assert!(entry.x.is_finite() && sanity::finite(entry.velocity), "forwarded {entry:?}");
                assert_ne!(entry.id, ball, "the poisoned ball must not travel");
            }
        }
        assert_eq!(r.host.ledger().iter().find(|(id, _)| *id == ball).map(|(_, s)| *s), Some(BallState::Dead));
        // The ball is replaced like any dead ball, and nothing counts as a ledger bug.
        r.tick(1500);
        assert!(r.host.ledger().iter().any(|(_, s)| *s != BallState::Dead), "a replacement was issued");
        assert_eq!(r.host.violations().1, 0);
        assert!(r.host.counters().bad_input >= 1);
    }
}

#[test]
fn h2_a_huge_hand_off_speed_is_capped_and_positions_clamped() {
    let (mut r, _hub, mut cs) = rig(2);
    let (a, ball) = first_ball(&mut r, &mut cs);
    let v = 1 - a;
    r.tick(3000);
    drain(&mut cs[v]);
    cs[a].send_reliable(proto::encode(&ToHost::BallArrived { ball }).unwrap());
    cs[a].send_reliable(exit(ball, Vec2::new(0.0, 1.0e6), 1.0e9, r.now, v as u8));
    r.tick(10);
    let t = Tunables::default();
    let entry = drain(&mut cs[v])
        .into_iter()
        .find_map(|m| match m {
            ToClient::BallEnter { entry, .. } if entry.id == ball => Some(entry),
            _ => None,
        })
        .expect("forwarded");
    assert!(entry.velocity.length() <= t.max_arrival_speed() + 1e-3, "{entry:?}");
    assert!((0.0..=t.field_w).contains(&entry.x), "{entry:?}");
}

fn snapshot(epoch: u64, owner: u8, pos: Vec2, time_ms: u32) -> Vec<u8> {
    proto::encode(&ToHost::Snapshot(FieldSnapshot {
        owner,
        rocks: twang_core::RockFrame::new(epoch, &[]),
        time_ms,
        balls: vec![BallSnap { id: 1, pos, vel: Vec2::new(0.0, 1.0), power: false, held: false }],
        band: None,
    }))
    .unwrap()
}

fn slot_of(c: &mut LoopbackClient, msgs: &[ToClient]) -> Option<u8> {
    let _ = c;
    msgs.iter().find_map(|m| match m {
        ToClient::Welcome { slot } => Some(*slot),
        _ => None,
    })
}

#[test]
fn m7_snapshots_are_validated_and_rate_limited() {
    let (mut r, _hub, mut cs) = rig(3);
    let slots: Vec<u8> = cs.iter_mut().map(|c| {
        let m = drain(c);
        slot_of(c, &m).expect("welcomed")
    }).collect();
    r.host.start(r.now).unwrap();
    r.tick(3500);
    let epoch = cs.iter_mut().flat_map(drain).find_map(|message| {
        if let ToClient::Start(info) = message { Some(info.seed) } else { None }
    }).unwrap();
    for c in cs.iter_mut() { drain(c); }
    // A flood: 100 snapshots in one frame, plus junk ones.
    for i in 0..100 {
        cs[0].send_lossy(snapshot(epoch, slots[0], Vec2::new(0.5, 1.0), i));
    }
    cs[0].send_lossy(snapshot(epoch, slots[0], Vec2::new(f32::NAN, 1.0), 200));
    cs[0].send_lossy(snapshot(epoch, slots[0], Vec2::new(50.0, 1.0), 201));
    r.tick(10);
    let got = drain(&mut cs[1]).into_iter().filter(|m| matches!(m, ToClient::Snapshot(s) if s.owner == slots[0])).count();
    assert!(got <= 1, "relayed {got} snapshots in one frame");
    let c = r.host.counters();
    assert!(c.snapshots_throttled >= 98, "{c:?}");
    assert!(c.bad_input >= 2, "{c:?}");
}

#[test]
fn a_snapshot_claiming_a_time_far_beyond_the_match_clock_is_not_relayed() {
    // Every phone works out the field's wells and hole from `time_ms`; a huge one is a long walk.
    let (mut r, _hub, mut cs) = rig(3);
    let slots: Vec<u8> = cs.iter_mut().map(|c| {
        let m = drain(c);
        slot_of(c, &m).expect("welcomed")
    }).collect();
    r.host.start(r.now).unwrap();
    r.tick(3500);
    let epoch = cs.iter_mut().flat_map(drain).find_map(|message| {
        if let ToClient::Start(info) = message { Some(info.seed) } else { None }
    }).unwrap();
    for c in cs.iter_mut() { drain(c); }
    let relayed = |cs: &mut Vec<LoopbackClient>| {
        drain(&mut cs[1]).into_iter().filter(|m| matches!(m, ToClient::Snapshot(s) if s.owner == slots[0])).count()
    };
    let bad = r.host.counters().bad_input;
    cs[0].send_lossy(snapshot(epoch, slots[0], Vec2::new(0.5, 1.0), u32::MAX));
    r.tick(10);
    assert_eq!(relayed(&mut cs), 0, "a snapshot from the far future was relayed");
    assert_eq!(r.host.counters().bad_input, bad + 1);
    // A plausible time passes (about 3.5 s into the match).
    r.tick(200);
    cs[0].send_lossy(snapshot(epoch, slots[0], Vec2::new(0.5, 1.0), 3_000));
    r.tick(10);
    assert_eq!(relayed(&mut cs), 1);
    assert_eq!(r.host.counters().bad_input, bad + 1);
}

#[test]
fn m4_pending_joiners_are_listed_kickable_and_time_out() {
    let (clock, ms) = LoopClock::manual();
    let hub = LoopbackHub::new(clock, 1);
    let host = HostAuthority::new(Box::new(hub.host()), HostConfig::default());
    let mut r = Rig { host, ms, now: 1 };
    let _a = hub.connect(LoopbackConfig::PERFECT);
    let _b = hub.connect(LoopbackConfig::PERFECT);
    r.tick(10);
    let lobby = r.host.lobby();
    assert_eq!(lobby.players.len(), 0);
    assert_eq!(lobby.pending.len(), 2, "both show as joining…");
    let first = lobby.pending[0].peer;
    r.host.kick_pending(first);
    r.tick(10);
    assert_eq!(r.host.lobby().pending.len(), 1);
    // The other never confirms: gone after 30 s.
    r.tick(29_000);
    assert_eq!(r.host.lobby().pending.len(), 1);
    r.tick(1_100);
    assert_eq!(r.host.lobby().pending.len(), 0);
    assert_eq!(r.host.phase(), HostPhase::Lobby);
}

#[test]
fn m4_the_pending_list_reaches_the_clients() {
    let (mut r, hub, mut cs) = rig(1);
    let _waiting = hub.connect(LoopbackConfig::PERFECT);
    r.tick(10);
    r.tick(10);
    let lobby = drain(&mut cs[0])
        .into_iter()
        .filter_map(|m| match m {
            ToClient::Lobby(l) => Some(l),
            _ => None,
        })
        .next_back()
        .expect("a lobby update");
    assert_eq!(lobby.players.len(), 1);
    assert_eq!(lobby.pending.len(), 1);
}

/// A scripted host for a client under test.
struct Script(Vec<ClientNetEvent>);

impl ClientTransport for Script {
    fn poll(&mut self) -> Option<ClientNetEvent> {
        (!self.0.is_empty()).then(|| self.0.remove(0))
    }
    fn send_reliable(&mut self, _: Vec<u8>) {}
    fn send_lossy(&mut self, _: Vec<u8>) {}
    fn rtt_ms(&self) -> Option<u32> {
        None
    }
    fn close(&mut self) {}
}

fn rel(m: &ToClient) -> ClientNetEvent {
    ClientNetEvent::Reliable(proto::encode(m).unwrap())
}

fn start(t: Tunables) -> ToClient {
    ToClient::Start(StartInfo { seed: 1, mode: Mode::Duel, slots: vec![0, 1], start_at: 0, tunables: t, handicaps: vec![10, 10] })
}

#[test]
fn asteroid_snapshots_recover_after_loss_and_ignore_old_matches_and_reordered_frames() {
    let at = Vec2::new(0.4, 1.0);
    let frame = |epoch, time_ms, serial, hp| {
        let mut snap = FieldSnapshot {
            owner: 0, time_ms, balls: vec![], band: None,
            rocks: twang_core::RockFrame::new(epoch, &[]),
        };
        if hp != 0 {
            snap.rocks = twang_core::RockFrame::new(epoch, &[(twang_core::Bumper { by: 1, serial, pos: at }, hp)]);
        }
        ClientNetEvent::Lossy(proto::encode(&ToClient::Snapshot(snap)).unwrap())
    };
    let mut messages = vec![
        ClientNetEvent::Connected { host: None },
        rel(&ToClient::Welcome { slot: 1 }),
        rel(&start(Tunables::default())),
        rel(&ToClient::BumperPlaced { epoch: 1, serial: 5, by: 0, pos: at }),
        rel(&ToClient::BumperPlaced { epoch: 1, serial: 4, by: 0, pos: Vec2::ONE }),
        rel(&ToClient::BumperPlaced { epoch: 9, serial: 6, by: 0, pos: Vec2::ONE }),
        frame(1, 30, 3, 2), // first delivery already damaged
        frame(1, 50, 0, 0), // missed destruction, full absence heals the view
        frame(1, 40, 3, 1),
        frame(1, 60, 8, 5), // same slot and position
        frame(1, 70, 8, 6), // impossible HP
        frame(9, 80, 9, 3),
    ];
    let mut client = ClientSession::new(Box::new(Script(std::mem::take(&mut messages))), "Me", 1);
    client.update(100);
    let pair = &client.snapshots()[&0];
    assert!(pair.prev.as_ref().unwrap().0.rocks.rocks().next().is_none());
    let seen = |snap: &FieldSnapshot| snap.rocks.rocks().map(|(b, hp)| (b.serial, hp)).collect::<Vec<_>>();
    assert_eq!(seen(&pair.interpolated(100)), [(8, 5)]);
    let own = client.sim().unwrap().snapshot();
    // Number 4 comes too late after 5, and number 6 is another match's.
    assert_eq!(seen(&own), [(5, 5)]);
    assert!(own.rocks.rocks().next().unwrap().0.pos.distance(at) < 0.001);
}

#[test]
fn m3_hostile_match_settings_are_refused_without_hanging_or_panicking() {
    let zero_step = Tunables { sim_step: 0.0, ..Tunables::default() };
    let wide_ball = Tunables { ball_radius: 0.6, ..Tunables::default() };
    for t in [zero_step, wide_ball] {
        let script = Script(vec![
            ClientNetEvent::Connected { host: None },
            rel(&ToClient::Welcome { slot: 1 }),
            rel(&start(t)),
        ]);
        let mut s = ClientSession::new(Box::new(script), "Me", 1);
        let began = std::time::Instant::now();
        for i in 0..10 {
            s.update(i * 16);
        }
        assert!(began.elapsed() < std::time::Duration::from_secs(1));
        assert!(matches!(s.phase(), ClientPhase::Failed(_)), "{:?}", s.phase());
        assert!(s.sim().is_none());
    }
}

#[test]
fn h2_a_client_ignores_non_finite_entries_and_hostile_clock_values() {
    let bad = BallEntry::arriving(7, f32::NAN, Vec2::new(f32::NAN, 1.0), false, None);
    let script = Script(vec![
        ClientNetEvent::Connected { host: None },
        rel(&ToClient::Welcome { slot: 1 }),
        rel(&start(Tunables::default())),
        rel(&ToClient::BallEnter { entry: bad, from: Some(0), arrive_at: 0, lane: None }),
        rel(&ToClient::Pong { id: 0, client_t: 0, host_t: u64::MAX }),
        rel(&ToClient::BumperPlaced { epoch: 1, serial: 1, by: 0, pos: Vec2::new(f32::NAN, 0.5) }),
    ]);
    let mut s = ClientSession::new(Box::new(script), "Me", 1);
    for i in 0..200 {
        s.update(i * 16);
    }
    assert!(s.incoming(10_000).is_empty(), "the poisoned entry was dropped");
    assert!(s.sim().is_some_and(|sim| sim.balls().iter().all(|b| sanity::finite(b.pos))));
    assert!(s.clock().offset_ms().is_none_or(|o| o.abs() <= 86_400_000));
}

/// Tunables that pass the check must never panic or hang the sim: random
/// in-range settings, each stepped for 5 simulated seconds with a bot playing.
#[test]
fn m3_any_tunables_that_pass_the_check_run_safely() {
    use rand::{Rng, SeedableRng};
    let mut rng = rand_pcg::Pcg64Mcg::seed_from_u64(0x5AFE);
    let base = serde_json::to_value(Tunables::default()).unwrap();
    let (mut tried, mut ran) = (0, 0);
    while ran < 150 && tried < 5000 {
        tried += 1;
        let mut v = base.clone();
        for (_, x) in v.as_object_mut().unwrap().iter_mut() {
            if rng.gen_bool(0.3) {
                let f = rng.gen_range(0.25f64..=4.0);
                *x = if let Some(u) = x.as_u64() {
                    serde_json::json!(((u as f64) * f).round() as u64)
                } else {
                    serde_json::json!(x.as_f64().unwrap() * f)
                };
            }
        }
        let Ok(t) = serde_json::from_value::<Tunables>(v) else { continue };
        if sanity::tunables_ok(&t).is_err() {
            continue;
        }
        ran += 1;
        let mode = if rng.gen_bool(0.5) { Mode::Duel } else { Mode::Party };
        let slots: Vec<u8> = if mode == Mode::Duel { vec![0, 1] } else { (0..rng.gen_range(3..=8)).collect() };
        let seed = rng.gen::<u64>();
        let t2 = t.clone();
        let res = std::panic::catch_unwind(move || {
            let mut sim = FieldSim::new(layout_for_with(mode, 0, &twang_session::opponents(&slots, 0), seed, &t2), t2.clone(), 0);
            let mut bot = BotController::new(Difficulty::Normal, seed);
            for i in 0..3u32 {
                let e = BallEntry::arriving(i + 1, 0.5, Vec2::new(-0.2, 1.0), false, None);
                sim.spawn_ball(sanity::clean_entry(e, &t2).unwrap());
            }
            let began = std::time::Instant::now();
            for _ in 0..300 {
                let touches = bot.update(&sim, 1.0 / 60.0);
                sim.set_touches(&touches);
                sim.step(1.0 / 60.0);
            }
            assert!(began.elapsed() < std::time::Duration::from_secs(5), "too slow");
        });
        assert!(res.is_ok(), "sim panicked with tunables {t:?}");
    }
    assert!(ran >= 100, "only {ran} of {tried} random settings passed the check");
}

// ─── Verification regressions ──────────────────────

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use twang_session::transport::{HostNetEvent, LinkPath, PeerKey};
use twang_session::HostTransport;

/// What a host did to its peers, and what it was told.
#[derive(Default)]
struct Calls {
    inbox: VecDeque<HostNetEvent>,
    kicked: Vec<PeerKey>,
    disconnected: Vec<PeerKey>,
    timed_out: Vec<PeerKey>,
    sent: Vec<(PeerKey, ToClient)>,
}

#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Calls>>);

impl Recorder {
    fn push(&self, ev: HostNetEvent) {
        self.0.lock().unwrap().inbox.push_back(ev);
    }
    fn join(&self, peer: PeerKey) {
        self.push(HostNetEvent::Joined { peer, path: LinkPath::Lan, persona: None, nearby: false });
    }
    fn hello(&self, peer: PeerKey) {
        let bytes = proto::encode(&ToHost::Hello { name: format!("P{peer}"), style: twang_session::Style::palette(0), nonce: [peer as u8; 32] }).unwrap();
        self.push(HostNetEvent::Reliable { peer, bytes });
    }
    fn rejected(&self, peer: PeerKey) -> Option<proto::RejectReason> {
        self.0.lock().unwrap().sent.iter().find_map(|(p, m)| match m {
            ToClient::Reject { reason } if *p == peer => Some(*reason),
            _ => None,
        })
    }
}

impl HostTransport for Recorder {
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

#[test]
fn n2_refusing_a_joiner_drops_it_without_a_ban() {
    let rec = Recorder::default();
    let mut host = HostAuthority::new(Box::new(rec.clone()), HostConfig { seed: Some(1), ..HostConfig::default() });
    // Full: eight seated, a ninth says hello.
    for p in 1..=9 {
        rec.join(p);
    }
    for p in 1..=9 {
        rec.hello(p);
    }
    host.update(10);
    assert_eq!(host.player_count(), 8);
    assert_eq!(rec.rejected(9), Some(proto::RejectReason::Full));
    // Wrong wire version.
    rec.join(10);
    rec.push(HostNetEvent::Reliable { peer: 10, bytes: vec![proto::PROTO_VERSION.wrapping_add(1), 0] });
    host.update(20);
    assert_eq!(rec.rejected(10), Some(proto::RejectReason::Version));
    // In progress: one still on the confirm screen when the host starts.
    host.kick(7);
    rec.join(11);
    host.update(30);
    host.start(30).unwrap();
    rec.hello(11);
    host.update(40);
    assert_eq!(rec.rejected(11), Some(proto::RejectReason::InProgress));
    let c = rec.0.lock().unwrap();
    assert_eq!(c.disconnected, vec![9, 10, 11], "refusals disconnect");
    assert_eq!(c.kicked, vec![8], "only the host's own kick bans");
}

#[test]
fn n3_a_confirm_timeout_is_reported_as_itself_not_as_a_kick() {
    let (clock, ms) = LoopClock::manual();
    let hub = LoopbackHub::new(clock, 1);
    let host = HostAuthority::new(Box::new(hub.host()), HostConfig::default());
    let mut r = Rig { host, ms, now: 1 };
    let slow = hub.connect(LoopbackConfig::PERFECT);
    let mut client = ClientSession::new(Box::new(slow), "Slow", 0);
    r.tick(10);
    r.tick(30_100);
    r.tick(10);
    client.update(r.now);
    assert_eq!(client.phase(), &ClientPhase::Disconnected("ConfirmTimeout".into()));
}

// End to end over real QUIC: the ban lives in decented-net's deny-list, which
// the loopback can't see.

/// A shared QUIC host transport, so the test can still read its token/address.
#[derive(Clone)]
struct SharedQuic(Arc<Mutex<twang_session::net::QuicHost>>);

impl HostTransport for SharedQuic {
    fn poll(&mut self) -> Option<HostNetEvent> {
        self.0.lock().unwrap().poll()
    }
    fn send_reliable(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        self.0.lock().unwrap().send_reliable(peer, bytes)
    }
    fn send_lossy(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        self.0.lock().unwrap().send_lossy(peer, bytes)
    }
    fn kick(&mut self, peer: PeerKey) {
        self.0.lock().unwrap().kick(peer)
    }
    fn disconnect(&mut self, peer: PeerKey) {
        self.0.lock().unwrap().disconnect(peer)
    }
    fn confirm_timeout(&mut self, peer: PeerKey) {
        self.0.lock().unwrap().confirm_timeout(peer)
    }
    fn set_open(&mut self, open: bool) {
        self.0.lock().unwrap().set_open(open)
    }
    fn set_open_keeping_token(&mut self, open: bool) {
        self.0.lock().unwrap().set_open_keeping_token(open)
    }
    fn rtt_ms(&self, peer: PeerKey) -> Option<u32> {
        self.0.lock().unwrap().rtt_ms(peer)
    }
    fn shutdown(&mut self) {
        self.0.lock().unwrap().shutdown()
    }
}

/// Run the host's frame until `done` (wall clock), or panic after 10 s.
fn run_until(host: &mut HostAuthority, t0: Instant, what: &str, mut done: impl FnMut(&mut HostAuthority) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        host.update(t0.elapsed().as_millis() as u64 + 1);
        if done(host) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for {what}");
}

fn dial(q: &SharedQuic, cfg: &decented_net::NetConfig, id: &decented_net::Identity) -> decented_net::ClientHandle {
    let (addr, token) = {
        let g = q.0.lock().unwrap();
        let h = g.handle().unwrap();
        let a = h.local_addr().expect("listening");
        (std::net::SocketAddr::new(std::net::Ipv4Addr::LOCALHOST.into(), a.port()), h.lan_token())
    };
    decented_net::join_addr(cfg, id, addr, &token)
}

fn connected(cl: &decented_net::ClientHandle, host: &mut HostAuthority, t0: Instant) -> bool {
    let mut out = None;
    run_until(host, t0, "the join outcome", |_| {
        while let Some(ev) = cl.poll() {
            match ev {
                decented_net::ClientEvent::Connected { .. } => out = Some(true),
                decented_net::ClientEvent::Failed { .. } => out = Some(false),
                _ => {}
            }
        }
        out.is_some()
    });
    out.unwrap()
}

fn say_hello(cl: &decented_net::ClientHandle, name: &str) {
    let b = proto::encode(&ToHost::Hello { name: name.into(), style: twang_session::Style::palette(0), nonce: [0; 32] }).unwrap();
    cl.send_reliable(decented_net::Bytes::from(b));
}

#[test]
fn n2_a_joiner_refused_because_the_match_started_can_join_the_next_lobby() {
    let mut r = [0u8; 2];
    getrandom::fill(&mut r).unwrap();
    let mut cfg = decented_net::NetConfig::new(std::env::temp_dir(), "twangthang").lan_only();
    cfg.lan_port = 30000 + (u16::from_le_bytes(r) % 20000);
    let room = decented_net::RoomInfo { name: "Rejoin".into(), max_players: 4 };
    let h = decented_net::host(&cfg, &decented_net::Identity::ephemeral(), room);
    let q = SharedQuic(Arc::new(Mutex::new(twang_session::net::QuicHost::new(h))));
    let mut host = HostAuthority::new(Box::new(q.clone()), HostConfig { seed: Some(1), ..HostConfig::default() });
    let t0 = Instant::now();
    run_until(&mut host, t0, "the host to listen", |_| q.0.lock().unwrap().is_ready());

    let (a, b) = (decented_net::Identity::ephemeral(), decented_net::Identity::ephemeral());
    let late = decented_net::Identity::ephemeral();
    let (ca, cb) = (dial(&q, &cfg, &a), dial(&q, &cfg, &b));
    assert!(connected(&ca, &mut host, t0) && connected(&cb, &mut host, t0));
    say_hello(&ca, "A");
    say_hello(&cb, "B");
    run_until(&mut host, t0, "two seated", |h| h.player_count() == 2);
    // `late` connects but is still on the confirm screen when the host starts.
    let cl = dial(&q, &cfg, &late);
    assert!(connected(&cl, &mut host, t0));
    run_until(&mut host, t0, "a pending joiner", |h| h.lobby().pending.len() == 1);
    host.start(t0.elapsed().as_millis() as u64 + 1).unwrap();
    say_hello(&cl, "Late");
    run_until(&mut host, t0, "the refusal to land", |_| {
        let mut gone = false;
        while let Some(ev) = cl.poll() {
            gone |= matches!(ev, decented_net::ClientEvent::Disconnected { .. });
        }
        gone
    });
    // Back to the lobby: the same identity may dial in again (it was refused,
    // not banned) and take a seat.
    host.to_lobby();
    host.update(t0.elapsed().as_millis() as u64 + 1);
    let again = dial(&q, &cfg, &late);
    assert!(connected(&again, &mut host, t0), "a refused joiner was banned for the room's life");
    say_hello(&again, "Late");
    run_until(&mut host, t0, "the late joiner seated", |h| h.player_count() == 3);
    host.shutdown();
}
