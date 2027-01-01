//! Routing through lanes and the dimension hole (protocol v8 and on): the
//! host validates the lane, and the ball arrives mirrored within the sender's lane
//! on the receiver's screen; a ball sunk into the hole comes out of every living
//! opponent's hole (one in, N-1 out).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use twang_core::{
    hole_window, is_hole_id, mirrored_arrival_x, split_id_owner, BallEntry, BallId, Exit, FieldSnapshot, HoleArrival, Tunables, Vec2,
    MAX_WINDOWS,
};
use twang_session::proto::{self, ArrivalLane, RejectReason, StartInfo, ToClient, ToHost};
use twang_session::transport::{ClientNetEvent, ClientTransport, LoopbackClient};
use twang_session::host::MAX_LIVE_PER_FIELD;
use twang_session::*;

struct Raw {
    c: LoopbackClient,
    slot: u8,
    inbox: Vec<ToClient>,
}

impl Raw {
    fn send(&mut self, m: &ToHost) {
        self.c.send_reliable(proto::encode(m).unwrap());
    }
    fn pump(&mut self) {
        while let Some(ev) = self.c.poll() {
            if let ClientNetEvent::Reliable(b) = ev {
                self.inbox.push(proto::decode(&b).unwrap());
            }
        }
    }
    /// Take every `BallEnter` received so far.
    fn enters(&mut self) -> Vec<(BallEntry, Option<u8>, Option<ArrivalLane>)> {
        let mut out = Vec::new();
        self.inbox.retain(|m| match m {
            ToClient::BallEnter { entry, from, lane, .. } => {
                out.push((*entry, *from, *lane));
                false
            }
            _ => true,
        });
        out
    }
}

struct Rig {
    host: HostAuthority,
    t: Arc<AtomicU64>,
    raws: Vec<Raw>,
    now: u64,
}

impl Rig {
    fn new(n: usize) -> Rig {
        let (clock, t) = LoopClock::manual();
        let hub = LoopbackHub::new(clock, 5);
        let host = HostAuthority::new(
            Box::new(hub.host()),
            HostConfig { seed: Some(5), initial_balls: Some(1), ..HostConfig::default() },
        );
        let raws = (0..n).map(|_| Raw { c: hub.connect(LoopbackConfig::PERFECT), slot: 0, inbox: vec![] }).collect();
        let mut r = Rig { host, t, raws, now: 0 };
        r.tick(10);
        for (i, raw) in r.raws.iter_mut().enumerate() {
            raw.send(&ToHost::Hello { name: format!("R{i}"), style: twang_session::Style::palette(i as u8), nonce: [i as u8; 32] });
        }
        r.tick(50);
        for raw in r.raws.iter_mut() {
            raw.slot = raw.inbox.iter().find_map(|m| if let ToClient::Welcome { slot } = m { Some(*slot) } else { None }).unwrap();
        }
        r.host.start(r.now).unwrap();
        r.tick(100);
        r
    }

    fn tick(&mut self, ms: u64) {
        for _ in 0..ms / 10 {
            self.now += 10;
            self.t.store(self.now, Ordering::Relaxed);
            self.host.update(self.now);
            for raw in self.raws.iter_mut() {
                raw.pump();
            }
        }
    }

    /// Serve the opening ball to its player and acknowledge it: `(raw index, ball)`.
    fn serve(&mut self) -> (usize, BallId) {
        self.tick(4_000);
        for (i, raw) in self.raws.iter_mut().enumerate() {
            if let Some((e, ..)) = raw.enters().pop() {
                raw.send(&ToHost::BallArrived { ball: e.id });
                self.tick(20);
                return (i, e.id);
            }
        }
        panic!("no ball served");
    }

    fn exit(&mut self, from: usize, ball: BallId, via: Exit) {
        let (sent_at, hitter) = (self.now, self.raws[from].slot);
        self.raws[from].send(&ToHost::BallExit {
            ball,
            via,
            velocity: Vec2::new(0.2, 1.0),
            power: false,
            last_hitter: Some(hitter),
            family: ball,
            sent_at,
        });
        self.tick(20);
    }

    /// Which raw got the ball (and the entry), after an exit; acknowledges it.
    fn received(&mut self, ball: BallId) -> Option<(usize, BallEntry, Option<u8>, Option<ArrivalLane>)> {
        let mut got = None;
        for (i, raw) in self.raws.iter_mut().enumerate() {
            for (e, from, lane) in raw.enters() {
                if e.id == ball {
                    assert!(got.is_none(), "the ball went to two players");
                    raw.send(&ToHost::BallArrived { ball });
                    got = Some((i, e, from, lane));
                }
            }
        }
        self.tick(20);
        got
    }
}

#[test]
fn opponents_is_everyone_else_alive_by_slot() {
    assert_eq!(opponents(&[0, 1, 2, 3], 1), vec![0, 2, 3]);
    assert_eq!(opponents(&[0, 3], 3), vec![0]);
}

#[test]
fn a_lane_exit_goes_to_that_opponent_and_arrives_mirrored_in_the_senders_lane() {
    let mut r = Rig::new(4);
    let (mut holder, ball) = r.serve();
    let alive = [0u8, 1, 2, 3];
    for round in 0..24 {
        let sender = r.raws[holder].slot;
        let mine = opponents(&alive, sender);
        let lane = round % mine.len();
        let target = mine[lane];
        // Somewhere inside that lane.
        let (lo, hi) = twang_core::lane_span(lane, mine.len(), 1.0);
        let x = lo + (hi - lo) * [0.1, 0.5, 0.9][round % 3];
        r.exit(holder, ball, Exit::Lane { slot: target, x, index: lane as u8, count: mine.len() as u8 });
        let (next, entry, from, al) = r.received(ball).expect("forwarded");
        assert_eq!(r.raws[next].slot, target, "the lane's owner got it");
        assert_eq!(from, Some(sender));
        // It comes in through the sender's lane on the receiver's screen.
        let theirs = opponents(&alive, target);
        let idx = theirs.iter().position(|&s| s == sender).unwrap();
        let al = al.expect("lane info");
        assert_eq!((al.index as usize, al.count as usize), (idx, theirs.len()));
        // ...mirrored within it.
        let want = mirrored_arrival_x(x, (lane, mine.len()), (idx, theirs.len()), 1.0);
        assert!((entry.x - want).abs() < 1e-5, "x {} want {want}", entry.x);
        assert!((al.x(1.0) - want).abs() < 1e-5);
        let (rlo, rhi) = twang_core::lane_span(idx, theirs.len(), 1.0);
        assert!(entry.x >= rlo - 1e-6 && entry.x <= rhi + 1e-6, "inside the sender's lane");
        // The heading is turned round: the sender's up is the receiver's down.
        assert!(entry.velocity.y < 0.0 && entry.velocity.x < 0.0);
        holder = next;
    }
    assert_eq!(r.host.counters().bad_input, 0);
    assert_eq!(r.host.violations().1, 0, "{:?}", r.host.violations().0);
}

#[test]
fn a_duel_ball_arrives_at_one_minus_exit_x() {
    let mut r = Rig::new(2);
    let (mut holder, ball) = r.serve();
    for x in [0.05f32, 0.3, 0.5, 0.71, 0.99] {
        let other = r.raws[1 - holder].slot;
        r.exit(holder, ball, Exit::Lane { slot: other, x, index: 0, count: 1 });
        let (next, entry, _, al) = r.received(ball).expect("forwarded");
        assert_eq!(next, 1 - holder);
        assert!((entry.x - (1.0 - x)).abs() < 1e-6, "{} vs {}", entry.x, 1.0 - x);
        let al = al.unwrap();
        assert_eq!((al.index, al.count), (0, 1));
        holder = next;
    }
}

#[test]
fn an_exit_through_a_lane_that_is_not_an_opponents_is_rejected_and_rerouted() {
    let mut r = Rig::new(4);
    let (holder, ball) = r.serve();
    let me = r.raws[holder].slot;
    let bad = r.host.counters().bad_input;
    // Through its own lane, and through a seat that is not in the match.
    for (k, slot) in [me, 7].into_iter().enumerate() {
        let (h, ball) = if k == 0 { (holder, ball) } else { (r.last_holder(ball), ball) };
        let sender = r.raws[h].slot;
        r.exit(h, ball, Exit::Lane { slot, x: 0.4, index: 0, count: 1 });
        let (next, _, from, al) = r.received(ball).expect("a ball is never lost to a bad lane");
        assert_ne!(r.raws[next].slot, sender, "never back to the sender");
        assert_eq!(from, Some(sender));
        assert!(al.is_some());
        assert_eq!(r.host.counters().bad_input, bad + 1 + k as u32);
    }
    assert_eq!(r.host.violations().1, 0, "{:?}", r.host.violations().0);
}

impl Rig {
    /// Where the host's ledger has `ball` (its raw index).
    fn last_holder(&self, ball: BallId) -> usize {
        let on = self.host.ledger().into_iter().find(|(id, _)| *id == ball).map(|(_, s)| s);
        let slot = match on {
            Some(BallState::OnField(s)) => s,
            other => panic!("ball {ball} is {other:?}"),
        };
        self.raws.iter().position(|r| r.slot == slot).unwrap()
    }
}

/// A fully charged shot (`max_fire_speed * (1 + hold_bonus)`) keeps its speed across a
/// lane hand-off; one faster than that is capped to it.
#[test]
fn a_fully_charged_shot_arrives_at_its_speed_over_a_lane() {
    let t = Tunables::default();
    let charged = t.max_fire_speed * (1.0 + t.hold_bonus);
    for (sent, want) in [(charged, charged), (charged * 2.0, charged)] {
        let mut r = Rig::new(2);
        let (holder, ball) = r.serve();
        let (sender, other) = (r.raws[holder].slot, r.raws[1 - holder].slot);
        let now = r.now;
        r.raws[holder].send(&ToHost::BallExit {
            ball,
            via: Exit::Lane { slot: other, x: 0.4, index: 0, count: 1 },
            velocity: Vec2::new(0.0, sent),
            power: true,
            last_hitter: Some(sender),
            family: ball,
            sent_at: now,
        });
        r.tick(20);
        let (_, entry, ..) = r.received(ball).expect("forwarded");
        assert!(want > t.max_fire_speed);
        assert!((entry.velocity.length() - want).abs() < 1e-3, "arrived at {}", entry.velocity.length());
        assert_eq!(r.host.counters().bad_input, 0);
    }
}

// ─── The dimension hole ─────────────────────────────────────────────────────

impl Rig {
    /// Window `index` of this match's hole schedule (its seed is the host's pick).
    fn hole(&self, index: u32) -> twang_core::HoleWindow {
        hole_window(self.start_info().seed, index, &Tunables::default()).unwrap()
    }

    fn start_info(&self) -> StartInfo {
        self.raws[0]
            .inbox
            .iter()
            .find_map(|m| if let ToClient::Start(i) = m { Some(i.clone()) } else { None })
            .expect("the Start")
    }

    /// Host time the `Start` went out (the field sims' clock begins there).
    fn start_sent(&self) -> u64 {
        self.start_info().start_at - twang_session::host::COUNTDOWN_MS
    }

    /// Tick until the match clock (host time since the `Start`) reads `secs`.
    fn tick_to_match_secs(&mut self, secs: f64) {
        let start_at = self.start_sent();
        while ((self.now.saturating_sub(start_at)) as f64) < secs * 1000.0 {
            self.tick(10);
        }
    }

    /// Every raw reports a field snapshot whose clock agrees with the match clock
    /// (the field clock the host places a hole sink with).
    fn snapshots(&mut self) {
        let start_at = self.start_sent();
        let epoch = self.start_info().seed;
        let time_ms = self.now.saturating_sub(start_at) as u32;
        for raw in self.raws.iter_mut() {
            let snap = FieldSnapshot { rocks: twang_core::RockFrame::new(epoch, vec![]), owner: raw.slot, time_ms, balls: vec![], band: None, bumpers: vec![] };
            raw.c.send_lossy(proto::encode(&ToHost::Snapshot(snap)).unwrap());
        }
        self.tick(10);
    }

    /// `from` reports `ball` sunk into hole `window` (its claimed last hitter is
    /// somebody else, to see who the host credits).
    fn sink(&mut self, from: usize, ball: BallId, window: u32, power: bool) {
        let sent_at = self.now;
        let claimed = self.raws[(from + 1) % self.raws.len()].slot;
        self.raws[from].send(&ToHost::BallExit {
            ball,
            via: Exit::Dimension { window },
            velocity: Vec2::new(0.3, 1.0),
            power,
            last_hitter: Some(claimed),
            family: ball,
            sent_at,
        });
        self.tick(20);
    }

    /// Acknowledge and return every hole copy that reached the raws: `(raw index, entry, from, lane)`.
    fn take_copies(&mut self, ack: bool) -> Vec<(usize, BallEntry, Option<u8>, Option<ArrivalLane>)> {
        let mut out = Vec::new();
        for (i, raw) in self.raws.iter_mut().enumerate() {
            for (e, from, lane) in raw.enters() {
                if ack {
                    raw.send(&ToHost::BallArrived { ball: e.id });
                }
                out.push((i, e, from, lane));
            }
        }
        self.tick(20);
        out
    }

    fn ledger_state(&self, ball: BallId) -> Option<BallState> {
        self.host.ledger().into_iter().find(|(id, _)| *id == ball).map(|(_, s)| s)
    }
}

/// A rig of `n` players with the opening ball held by the returned raw, the match
/// clock two seconds into hole window 0, and snapshots in.
fn rig_at_the_hole(n: usize) -> (Rig, usize, BallId, twang_core::HoleWindow) {
    let mut r = Rig::new(n);
    let (holder, ball) = r.serve();
    let w = r.hole(0);
    r.tick_to_match_secs(w.start + 2.0);
    r.snapshots();
    (r, holder, ball, w)
}

#[test]
fn a_sunk_ball_comes_out_of_every_living_opponents_hole() {
    for n in [2usize, 3, 5] {
        let (mut r, holder, ball, w) = rig_at_the_hole(n);
        let sender = r.raws[holder].slot;
        let at = r.now;
        r.sink(holder, ball, 0, true);
        let copies = r.take_copies(false);
        // One in, N-1 out: one copy to each opponent, none to the sender.
        assert_eq!(copies.len(), n - 1, "{n} players");
        let mut got: Vec<u8> = copies.iter().map(|c| r.raws[c.0].slot).collect();
        got.sort_unstable();
        assert_eq!(got, opponents(&(0..n as u8).collect::<Vec<_>>(), sender), "{n} players");
        for (_, e, from, lane) in &copies {
            assert_eq!(*from, Some(sender));
            assert!(lane.is_none(), "a hole copy has no lane");
            assert_eq!(e.hole, Some(HoleArrival { window: 0, y: w.pos.y }));
            assert!((e.x - w.pos.x).abs() < 1e-6, "out of the hole");
            assert!(is_hole_id(e.id) && split_id_owner(e.id).is_none());
            assert_ne!(e.id, ball);
            // The sunk ball's speed and horizontal heading, pointing down; power kept.
            assert!(e.velocity.y < 0.0 && e.velocity.x > 0.0, "{:?}", e.velocity);
            assert!((e.velocity.length() - Vec2::new(0.3, 1.0).length()).abs() < 1e-4);
            assert!(e.power);
            // The sender, not whoever the client claimed, is credited.
            assert_eq!(e.last_hitter, Some(sender));
        }
        // They arrive hole_transit (0.6 s) after the exit.
        let ToClientArrive(arrive) = arrival_of(&mut r, &copies);
        assert!(arrive.iter().all(|&a| a == at + 600), "{arrive:?} vs {}", at + 600);
        // The ledger: the sunk ball is gone, each copy is on its way to its player.
        assert_eq!(r.ledger_state(ball), Some(BallState::Dead));
        for (i, e, ..) in &copies {
            assert!(matches!(r.ledger_state(e.id), Some(BallState::InTransit { to, .. }) if to == r.raws[*i].slot));
        }
        let c = r.host.counters().clone();
        assert_eq!((c.dimension_sinks, c.dimension_copies, c.dimension_skipped), (1, n as u32 - 1, 0));
        assert_eq!((c.bad_input, c.handoffs), (0, 0));
        assert_eq!(r.host.violations().1, 0, "{:?}", r.host.violations().0);
        // They arrive and the ledger puts them on the receivers' fields.
        for (i, e, ..) in &copies {
            r.raws[*i].send(&ToHost::BallArrived { ball: e.id });
        }
        r.tick(40);
        for (i, e, ..) in &copies {
            assert_eq!(r.ledger_state(e.id), Some(BallState::OnField(r.raws[*i].slot)));
        }
        assert_eq!(r.host.violations().1, 0, "{:?}", r.host.violations().0);
    }
}

/// The `arrive_at` of each copy (`take_copies` drops it, so the test re-reads it from the ledger).
struct ToClientArrive(Vec<u64>);
fn arrival_of(r: &mut Rig, copies: &[(usize, BallEntry, Option<u8>, Option<ArrivalLane>)]) -> ToClientArrive {
    ToClientArrive(
        copies
            .iter()
            .map(|(_, e, ..)| match r.ledger_state(e.id) {
                Some(BallState::InTransit { arrive_at, .. }) => arrive_at,
                other => panic!("{other:?}"),
            })
            .collect(),
    )
}

#[test]
fn an_eliminated_player_gets_no_copy() {
    let (mut r, holder, ball, _) = rig_at_the_hole(5);
    let dead_idx = (holder + 1) % 5;
    let dead = r.raws[dead_idx].slot;
    r.raws[dead_idx].c.close();
    r.tick(200);
    r.snapshots();
    let sender = r.raws[holder].slot;
    r.sink(holder, ball, 0, false);
    let live = r.host.ledger().into_iter().filter(|(_, s)| !matches!(s, BallState::Dead)).collect::<Vec<_>>();
    let targets: Vec<u8> = live.iter().filter_map(|(_, s)| if let BallState::InTransit { to, .. } = s { Some(*to) } else { None }).collect();
    assert_eq!(targets.len(), 3, "5 players, one out: 3 opponents get a copy");
    assert!(!targets.contains(&dead) && !targets.contains(&sender), "{targets:?}");
    let copies = r.take_copies(false);
    assert!(copies.iter().all(|c| r.raws[c.0].slot != dead));
    assert_eq!(copies.len(), 3);
    assert_eq!(r.host.violations().1, 0, "{:?}", r.host.violations().0);
}

#[test]
fn copy_ids_are_unique_and_apart_from_split_and_spawn_ids() {
    let (mut r, holder, ball, _) = rig_at_the_hole(3);
    let mut ids = std::collections::BTreeSet::new();
    ids.insert(ball);
    let (mut holder, mut ball) = (holder, ball);
    for round in 0..12 {
        r.sink(holder, ball, 0, false);
        let copies = r.take_copies(true);
        assert_eq!(copies.len(), 2);
        for (_, e, ..) in &copies {
            assert!(ids.insert(e.id), "id {} reused", e.id);
            assert!(is_hole_id(e.id), "{:#x}", e.id);
            assert!(split_id_owner(e.id).is_none());
        }
        // The next sinker holds one of the copies.
        let (i, e, ..) = &copies[round % 2];
        (holder, ball) = (*i, e.id);
    }
    // No spawn id is in the hole id space (the opening ball was id 1).
    assert!(ids.iter().filter(|&&id| !is_hole_id(id)).count() == 1);
    assert_eq!(r.host.violations().1, 0, "{:?}", r.host.violations().0);
}

#[test]
fn the_host_refuses_a_sink_outside_the_window_for_a_wrong_window_or_a_ball_not_live() {
    // Too early, in the fade-in, in the fade-out and too late, all on the host's own
    // match clock (window 0 is open from start + 0.75 s to end - 0.75 s, give or take
    // the 300 ms slack).
    let fade = Tunables::default().hole_fade as f64;
    let w0 = Rig::new(3).hole(0);
    for secs in [10.0, 39.0, w0.start + 0.3, w0.end - 0.3, w0.end + 0.5, 51.0] {
        let mut r = Rig::new(3);
        let w = r.hole(0);
        assert!(
            secs < w.start + fade - 0.3 - 0.02 || secs > w.end - fade + 0.3 + 0.02,
            "the case is outside window 0's open part ({} to {})",
            w.start + fade,
            w.end - fade
        );
        let (holder, ball) = r.serve();
        r.tick_to_match_secs(secs);
        r.snapshots();
        r.sink(holder, ball, 0, false);
        assert!(r.take_copies(false).is_empty(), "t {secs}");
        assert_eq!(r.ledger_state(ball), Some(BallState::Dead), "retired");
        let c = r.host.counters().clone();
        assert_eq!((c.dimension_sinks, c.dimension_copies, c.bad_input), (0, 0, 1), "t {secs}");
        assert_eq!(r.host.violations().1, 0, "a refused sink is not a ledger violation");
    }
    // A window that is not the open one, and one past the schedule's cap.
    for window in [1u32, 7, MAX_WINDOWS, u32::MAX] {
        let (mut r, holder, ball, _) = rig_at_the_hole(3);
        r.sink(holder, ball, window, false);
        assert!(r.take_copies(false).is_empty(), "window {window}");
        assert_eq!(r.host.counters().bad_input, 1);
    }
    // The host judges on its own clock, so the sender's snapshots do not matter.
    let mut r = Rig::new(3);
    let w = r.hole(0);
    let (holder, ball) = r.serve();
    r.tick_to_match_secs(w.start + 2.0);
    r.sink(holder, ball, 0, false);
    assert_eq!(r.take_copies(false).len(), 2);
    // A ball that is dead, in transit, or not the sender's: nothing is sent.
    let (mut r, holder, ball, _) = rig_at_the_hole(3);
    let other = (holder + 1) % 3;
    r.sink(other, ball, 0, false);
    assert!(r.take_copies(false).is_empty(), "not on the sender's field");
    assert_eq!(r.host.violations().1, 1, "a forged exit is a ledger violation, as for a lane");
    r.sink(holder, ball, 0, false);
    assert_eq!(r.take_copies(false).len(), 2, "the real sink still works");
    r.sink(holder, ball, 0, false);
    assert!(r.take_copies(false).is_empty(), "a dead ball cannot be sunk again");
    assert_eq!(r.host.counters().dimension_sinks, 1);
    assert_eq!(r.host.counters().stale_messages, 1);
}

/// An honest client sinks while the hole is fully open on its own clock; the host sees
/// it one-way latency (150 ms) later, and the 300 ms slack covers that at both edges.
#[test]
fn an_honest_sink_at_the_window_edges_is_accepted_with_150_ms_latency() {
    let fade = Tunables::default().hole_fade as f64;
    let w = Rig::new(3).hole(0);
    for client_secs in [w.start + fade, w.end - fade] {
        let mut r = Rig::new(3);
        let (holder, ball) = r.serve();
        r.tick_to_match_secs(client_secs + 0.15);
        r.snapshots();
        r.sink(holder, ball, 0, false);
        assert_eq!(r.take_copies(false).len(), 2, "client sink at {client_secs}");
        assert_eq!(r.host.counters().bad_input, 0);
    }
}

/// A client that repeats one `time_ms` (to keep a window "open" on its own clock)
/// gains nothing: the repeats are dropped as bad input, and after the window closes
/// on the host's clock the sink is refused.
#[test]
fn a_frozen_snapshot_clock_cannot_sink_after_the_window_closes() {
    let mut r = Rig::new(3);
    let (holder, ball) = r.serve();
    let w = r.hole(0);
    let frozen = ((w.start + 2.0) * 1000.0) as u32;
    let snap = |r: &mut Rig, time_ms: u32| {
        let epoch = r.start_info().seed;
        for raw in r.raws.iter_mut() {
            let s = FieldSnapshot { rocks: twang_core::RockFrame::new(epoch, vec![]), owner: raw.slot, time_ms, balls: vec![], band: None, bumpers: vec![] };
            raw.c.send_lossy(proto::encode(&ToHost::Snapshot(s)).unwrap());
        }
        r.tick(10);
    };
    r.tick_to_match_secs(w.start + 2.0);
    snap(&mut r, frozen);
    assert_eq!(r.host.counters().bad_input, 0, "the first one is fine");
    // Repeats, and an older one, are bad input; they refresh nothing.
    r.tick_to_match_secs(w.end + 1.0);
    snap(&mut r, frozen);
    snap(&mut r, frozen - 500);
    assert_eq!(r.host.counters().bad_input, 6, "two repeats from each of three raws");
    r.sink(holder, ball, 0, false);
    assert!(r.take_copies(false).is_empty(), "the window is closed on the host's clock");
    assert_eq!(r.ledger_state(ball), Some(BallState::Dead));
    assert_eq!(r.host.counters().bad_input, 7);
    assert_eq!(r.host.counters().dimension_sinks, 0);
}

#[test]
fn a_receiver_at_the_live_ball_cap_is_skipped_and_the_others_still_get_theirs() {
    // Slots A and B ping-pong one ball with sinks; C never acknowledges, so every
    // copy it is sent stays in flight and counts toward its 256-ball cap.
    let (mut r, holder, ball, _) = rig_at_the_hole(3);
    let c_idx = (holder + 2) % 3;
    let c_slot = r.raws[c_idx].slot;
    let (mut from, mut ball) = (holder, ball);
    let rounds = MAX_LIVE_PER_FIELD + 4;
    for round in 0..rounds {
        let sent_at = r.now;
        let sinker = r.raws[from].slot;
        r.raws[from].send(&ToHost::BallExit {
            ball,
            via: Exit::Dimension { window: 0 },
            velocity: Vec2::new(0.0, 1.0),
            power: false,
            last_hitter: Some(sinker),
            family: ball,
            sent_at,
        });
        r.tick(10);
        // The other of A and B got a copy (always, even when C is full).
        let to = (0..3).find(|&i| i != from && i != c_idx).unwrap();
        let e = r.raws[to].enters().pop().unwrap_or_else(|| panic!("round {round}: no copy for the next sinker")).0;
        r.raws[to].send(&ToHost::BallArrived { ball: e.id });
        from = to;
        ball = e.id;
        r.raws[c_idx].enters();
    }
    r.tick(20);
    let in_flight_to_c = r.host.ledger().iter().filter(|(_, s)| matches!(s, BallState::InTransit { to, .. } if *to == c_slot)).count();
    assert_eq!(in_flight_to_c, MAX_LIVE_PER_FIELD, "C holds exactly the cap");
    let c = r.host.counters().clone();
    assert_eq!(c.dimension_sinks as usize, rounds);
    assert_eq!(c.dimension_skipped, 4, "the copies past the cap were not sent");
    assert_eq!(c.dimension_copies as usize, 2 * rounds - 4);
    assert_eq!(r.host.violations().1, 0, "{:?}", r.host.violations().0);
}

#[test]
fn the_sinker_scores_when_a_copy_is_conceded() {
    let (mut r, holder, ball, _) = rig_at_the_hole(2);
    let sender = r.raws[holder].slot;
    r.sink(holder, ball, 0, false);
    let copies = r.take_copies(true);
    let (i, e, ..) = &copies[0];
    // The receiver's client reports the copy's own last hitter: the sinker.
    assert_eq!(e.last_hitter, Some(sender));
    r.raws[*i].send(&ToHost::GoalConceded { ball: e.id, last_hitter: e.last_hitter });
    r.tick(1_200);
    let st = r.host.match_state().unwrap();
    let score = |s: u8| st.players.iter().find(|p| p.slot == s).unwrap().score;
    let lives = |s: u8| st.players.iter().find(|p| p.slot == s).unwrap().lives;
    assert_eq!(score(sender), 1, "the sinker is credited");
    assert_eq!(lives(r.raws[*i].slot), Tunables::default().lives as u8 - 1);
    assert_eq!(r.host.violations().1, 0, "{:?}", r.host.violations().0);
}

#[test]
fn a_lane_to_a_player_who_has_just_been_eliminated_is_rerouted_without_a_complaint() {
    let mut r = Rig::new(4);
    let (holder, ball) = r.serve();
    let dead_idx = (holder + 1) % 4;
    let dead = r.raws[dead_idx].slot;
    r.raws[dead_idx].c.close();
    r.tick(200);
    // The sender has not heard yet and still sends to the old lane.
    let sender = r.raws[holder].slot;
    let bad = r.host.counters().bad_input;
    r.exit(holder, ball, Exit::Lane { slot: dead, x: 0.4, index: 0, count: 1 });
    let (next, ..) = r.received(ball).expect("forwarded");
    assert_ne!(r.raws[next].slot, dead);
    assert_ne!(r.raws[next].slot, sender);
    assert_eq!(r.host.counters().bad_input, bad, "an honest race is not a bad input");
}

#[test]
fn a_lane_exit_lands_where_the_senders_own_lane_geometry_puts_it() {
    // A player is eliminated, and a ball leaves by a lane cut before the
    // sender heard of it. The sender's lane (index, count) fixes the in-lane spot.
    let mut r = Rig::new(4);
    let (holder, ball) = r.serve();
    let sender = r.raws[holder].slot;
    let all = [0u8, 1, 2, 3];
    let old = opponents(&all, sender);
    let gone = r.raws[(holder + 1) % 4].slot;
    r.raws[(holder + 1) % 4].c.close();
    r.tick(200);
    let alive: Vec<u8> = all.iter().copied().filter(|&s| s != gone).collect();
    let now = opponents(&alive, sender);
    assert_eq!((old.len(), now.len()), (3, 2));
    let target = *now.last().unwrap();
    let old_idx = old.iter().position(|&s| s == target).unwrap();
    let (lo, hi) = twang_core::lane_span(old_idx, old.len(), 1.0);
    let x = lo + (hi - lo) * 0.1;
    r.exit(holder, ball, Exit::Lane { slot: target, x, index: old_idx as u8, count: old.len() as u8 });
    let (next, entry, _, al) = r.received(ball).expect("forwarded");
    assert_eq!(r.raws[next].slot, target);
    let theirs = opponents(&alive, target);
    let idx = theirs.iter().position(|&s| s == sender).unwrap();
    let al = al.unwrap();
    assert_eq!((al.index as usize, al.count as usize), (idx, theirs.len()));
    let want = mirrored_arrival_x(x, (old_idx, old.len()), (idx, theirs.len()), 1.0);
    assert!((entry.x - want).abs() < 1e-5, "x {} want {want}", entry.x);
    // The host's own (now different) division would have put it elsewhere.
    let host_lane = now.iter().position(|&s| s == target).unwrap();
    let host_want = mirrored_arrival_x(x, (host_lane, now.len()), (idx, theirs.len()), 1.0);
    assert!((host_want - want).abs() > 0.05, "the test must tell the two apart");
    assert_eq!(r.host.counters().bad_input, 0, "an honest race is not a bad input");
    assert_eq!(r.host.violations().1, 0, "{:?}", r.host.violations().0);
}

#[test]
fn a_lane_index_outside_its_count_is_counted_and_the_host_falls_back_to_its_own() {
    let mut r = Rig::new(4);
    let (holder, ball) = r.serve();
    let sender = r.raws[holder].slot;
    let alive = [0u8, 1, 2, 3];
    let mine = opponents(&alive, sender);
    let target = mine[1];
    let (lo, hi) = twang_core::lane_span(1, mine.len(), 1.0);
    let x = lo + (hi - lo) * 0.25;
    let bad = r.host.counters().bad_input;
    r.exit(holder, ball, Exit::Lane { slot: target, x, index: 9, count: 3 });
    let (next, entry, _, al) = r.received(ball).expect("a ball is never lost to a bad lane");
    assert_eq!(r.raws[next].slot, target);
    assert_eq!(r.host.counters().bad_input, bad + 1);
    let theirs = opponents(&alive, target);
    let idx = theirs.iter().position(|&s| s == sender).unwrap();
    let want = mirrored_arrival_x(x, (1, mine.len()), (idx, theirs.len()), 1.0);
    assert!((entry.x - want).abs() < 1e-5, "x {} want {want}", entry.x);
    assert!(al.is_some());
}

#[test]
fn a_v7_peer_is_refused_at_the_version_byte() {
    let (clock, _t) = LoopClock::manual();
    let hub = LoopbackHub::new(clock, 5);
    let mut host = HostAuthority::new(Box::new(hub.host()), HostConfig::default());
    let mut old = hub.connect(LoopbackConfig::PERFECT);
    host.update(10);
    while old.poll().is_some() {}
    let mut hello = proto::encode(&ToHost::Hello { name: "Old".into(), style: twang_session::Style::palette(0), nonce: [1; 32] }).unwrap();
    hello[0] = 7;
    old.send_reliable(hello);
    host.update(20);
    host.update(30);
    let got: Vec<ToClient> = std::iter::from_fn(|| old.poll())
        .filter_map(|e| if let ClientNetEvent::Reliable(b) = e { proto::decode::<ToClient>(&b).ok() } else { None })
        .collect();
    assert!(got.contains(&ToClient::Reject { reason: RejectReason::Version }), "{got:?}");
    assert_eq!(host.player_count(), 0);
    assert_eq!(proto::PROTO_VERSION, 17);
}
