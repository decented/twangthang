//! Whole matches over the in-process loopback on a virtual clock.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use twang_core::{BallEntry, Difficulty, Exit, Vec2};
use twang_session::proto::{self, ToClient, ToHost};
use twang_session::transport::{ClientNetEvent, ClientTransport, LoopbackClient};
use twang_session::*;

const FRAME_MS: u64 = 10;
const CAP_MS: u64 = 15 * 60 * 1000;

struct Player {
    s: ClientSession,
    bot: BotPlayer,
    /// This player's local clock runs `skew` ms ahead of the host's.
    skew: u64,
}

struct World {
    t: Arc<AtomicU64>,
    hub: LoopbackHub,
    host: HostAuthority,
    players: Vec<Player>,
}

impl World {
    /// Host + `n` players (player 0 is the host's own, zero latency).
    fn new(n: usize, link: LoopbackConfig, seed: u64) -> World {
        let (clock, t) = LoopClock::manual();
        let hub = LoopbackHub::new(clock, seed);
        let host = HostAuthority::new(
            Box::new(hub.host()),
            HostConfig { seed: Some(seed), ..HostConfig::default() },
        );
        let mut w = World { t, hub, host, players: Vec::new() };
        for i in 0..n {
            let cfg = if i == 0 { LoopbackConfig::PERFECT } else { link };
            let c = w.hub.connect(cfg);
            // Distinct, large clock skews: clock sync must actually work.
            let skew = 1_000 + 7_919 * i as u64;
            w.players.push(Player {
                s: ClientSession::new(Box::new(c), &format!("Bot {i}"), i as u8),
                bot: BotPlayer::new(Difficulty::Normal, seed.wrapping_add(i as u64 * 31)),
                skew,
            });
            // Join one at a time so slots come out in order.
            w.run_until(5_000, |w| w.players[i].s.my_slot().is_some());
        }
        w
    }

    fn now(&self) -> u64 {
        self.t.load(Ordering::Relaxed)
    }

    fn step(&mut self) {
        let now = self.now() + FRAME_MS;
        self.t.store(now, Ordering::Relaxed);
        self.host.update(now);
        for p in &mut self.players {
            let local = now + p.skew;
            p.bot.drive(&mut p.s, local);
            p.s.update(local);
        }
    }

    fn run_until(&mut self, max_ms: u64, mut done: impl FnMut(&World) -> bool) -> bool {
        let end = self.now() + max_ms;
        while self.now() < end {
            if done(self) {
                return true;
            }
            self.step();
        }
        done(self)
    }

    fn all_results(&self) -> bool {
        self.host.phase() == HostPhase::Results
            && self.players.iter().all(|p| *p.s.phase() == ClientPhase::Results || p.s.my_slot().is_none())
    }

    fn assert_clean(&self) {
        let (v, n) = self.host.violations();
        assert_eq!(n, 0, "ledger violations: {v:?}");
    }
}

fn play_to_results(w: &mut World) {
    w.host.start(w.now()).expect("start");
    let finished = w.run_until(CAP_MS, |w| w.all_results());
    let s = w.host.summary();
    assert!(finished, "match did not finish within the cap: {s:#?}");
}

/// 8 bots at 150 ms with 5% lossy loss for 30 s of play, zero violations;
/// then players drop out one at a time (disconnect → eliminated → balls
/// respawned) until one is left, who gets the results. (A natural 8-bot match
/// now ends in well under 3:00, so this one stops early to test attrition.)
#[test]
fn eight_bots_at_150ms_with_5pct_lossy_loss_run_clean_then_attrition_ends_it() {
    // (Seed picked so that a leaver is holding a ball when it goes; the obstacles reshuffled play in v0.6.0, and balls going through broken rocks did again.)
    let link = LoopbackConfig { latency_ms: 150, jitter_ms: 30, lossy_loss: 0.05 };
    let mut w = World::new(8, link, 0x7A48);
    w.host.start(w.now()).unwrap();
    w.run_until(30_000, |_| false);
    w.assert_clean();
    assert_eq!(w.host.phase(), HostPhase::Playing, "still running: {:?}", w.host.summary());
    let c = w.host.counters().clone();
    assert!(c.handoffs > 10, "{c:?}");
    assert!(c.balls_issued >= 4, "4 opening balls: {c:?}");
    assert!(c.snapshots_relayed > 5_000, "{c:?}");
    for p in &w.players {
        let off = p.s.clock().offset_ms().expect("synced");
        assert!((off + p.skew as i64).abs() <= 20, "offset {off} for skew {}", p.skew);
        assert_eq!(p.s.snapshots().len(), 7, "a snapshot from every other field");
    }
    let (sent, dropped) = w.hub.lossy_counts();
    let rate = dropped as f64 / sent as f64;
    assert!((0.04..0.06).contains(&rate), "lossy loss {rate}");

    // Attrition: the last remote player standing leaves last.
    while w.players.len() > 1 {
        let mut gone = w.players.pop().unwrap();
        gone.s.leave();
        drop(gone);
        w.run_until(5_000, |_| false);
        w.assert_clean();
    }
    let done = w.run_until(5_000, |w| w.all_results());
    assert!(done, "{:?}", w.host.summary());
    let s = w.host.summary();
    assert!(s.completed);
    // Slot 0 wins unless the bots already knocked it out in the first 30 s.
    let winner = s.winner.expect("a winner");
    assert_eq!(s.standings.len(), 8);
    assert_eq!(s.standings[0].slot, winner);
    assert!(s.counters.disconnect_respawns > 0);
    assert_eq!(w.players[0].s.results().unwrap().winner, Some(winner));
    let ledger = w.host.ledger();
    assert_eq!(ledger.len() as u32, s.counters.balls_issued + s.counters.dimension_copies + s.counters.splits);
    assert!(ledger.iter().all(|(_, st)| *st == BallState::Dead));
}

/// Real clients and a real host agree on the dimension hole: bots aim at it, the host
/// accepts every sink (its estimate of the sender's field clock lands inside the open
/// window), each living opponent gets a copy, and the incoming warning of a copy sits
/// at the hole (its centre, from the seed) with a downward heading.
#[test]
fn bots_sink_balls_into_the_hole_and_the_copies_come_out_of_the_opponents_holes() {
    let link = LoopbackConfig { latency_ms: 80, jitter_ms: 20, lossy_loss: 0.02 };
    let mut sinks = 0;
    let mut warnings = 0;
    for seed in [0x51A1u64, 0x51A2, 0x51A3, 0x51A4, 0x51A5, 0x51A6, 0x51A7, 0x51A8] {
        let mut w = World::new(4, link, seed);
        w.host.start(w.now()).unwrap();
        let end = w.now() + CAP_MS;
        while w.now() < end && !w.all_results() {
            w.step();
            for p in &w.players {
                let Some(info) = p.s.start_info() else { continue };
                for iw in p.s.incoming(w.now() + p.skew).into_iter().filter(|i| i.hole_window.is_some()) {
                    let hw = twang_core::hole_window(info.seed, iw.hole_window.unwrap(), &info.tunables).expect("a real window");
                    assert_eq!((iw.x, iw.y), (hw.pos.x, hw.pos.y), "the warning is at the hole");
                    assert!(iw.velocity.y < 0.0, "heading down: {:?}", iw.velocity);
                    assert!(iw.lane.is_none() && iw.from.is_some());
                    warnings += 1;
                }
            }
        }
        assert!(w.all_results(), "{:?}", w.host.summary());
        w.assert_clean();
        let c = w.host.counters().clone();
        assert_eq!(c.bad_input, 0, "no sink was refused: {c:?}");
        // 4 players: one in, three out while all live, fewer once somebody is out.
        assert!(c.dimension_copies >= c.dimension_sinks && c.dimension_copies <= 3 * c.dimension_sinks, "{c:?}");
        sinks += c.dimension_sinks;
    }
    assert!(sinks > 0 && warnings > 0, "sinks {sinks} warnings {warnings}");
}

/// Play one 5-player match and check every lane arrival on every phone. A phone in
/// `legacy` runs the canonical (by-slot) lane order, like a 0.8.6 phone. Returns the
/// number of arrivals checked (announcements and spawns) and how many spawns were
/// checked after the lane count had changed since the host numbered the lane.
fn check_lane_arrivals(w: &mut World, legacy: &[usize]) -> (usize, usize) {
    for &i in legacy {
        w.players[i].s.set_seeded_order(false);
    }
    w.host.start(w.now()).unwrap();
    let end = w.now() + CAP_MS;
    let (mut arrivals, mut spawns) = (0, 0);
    // Per phone: the lane arrivals announced and not yet spawned (id -> sender).
    let mut pending: Vec<std::collections::HashMap<u32, u8>> = vec![Default::default(); w.players.len()];
    while w.now() < end && !w.all_results() {
        w.step();
        let Some(info) = w.players[0].s.start_info() else { continue };
        let (field_w, slots) = (info.tunables.field_w, info.slots.clone());
        let order = twang_session::display_order(info.seed, &slots);
        for (k, p) in w.players.iter().enumerate() {
            let (Some(me), Some(sim)) = (p.s.my_slot(), p.s.sim()) else { continue };
            let seeded = !legacy.contains(&k);
            let lanes_of = |s: u8| -> Vec<u8> {
                let alive = p.s.alive_slots();
                if seeded {
                    order.iter().copied().filter(|x| *x != s && alive.contains(x)).collect()
                } else {
                    slots.iter().copied().filter(|x| *x != s && alive.contains(x)).collect()
                }
            };
            // A phone's own lanes are its opponents in its order (once the first state has arrived).
            if p.s.match_state().is_some() && !p.s.is_ghost() {
                assert_eq!(sim.layout().lanes, p.s.opponents_of(me));
                assert_eq!(p.s.opponents_of(me), lanes_of(me), "phone {k}");
            }
            // A ball that spawned since the last frame came in through its sender's lane here.
            let mut seen = std::collections::HashMap::new();
            for iw in p.s.incoming(w.now() + p.skew).into_iter().filter(|i| i.lane.is_some()) {
                let (Some(from), Some(lane)) = (iw.from, iw.lane) else { continue };
                // Announced: the lane is the sender's lane among my current lanes.
                let lanes = &sim.layout().lanes;
                let at = lanes.iter().position(|&s| s == from);
                if let Some(at) = at {
                    assert_eq!(lane.index as usize, at, "phone {k}: arrives through the sender's lane here");
                    assert_eq!(lane.count as usize, lanes.len(), "phone {k}: counted over my lanes");
                    let (lo, hi) = twang_core::lane_span(at, lanes.len(), field_w);
                    assert!(iw.x >= lo - 1e-4 && iw.x <= hi + 1e-4, "phone {k}: x {} outside lane {at} {lo}..{hi}", iw.x);
                    arrivals += 1;
                }
                seen.insert(iw.ball, from);
            }
            for (id, from) in std::mem::take(&mut pending[k]) {
                if seen.contains_key(&id) {
                    continue;
                }
                let Some(ball) = sim.ball(id) else { continue }; // removed, not spawned
                let lanes = &sim.layout().lanes;
                let Some(at) = lanes.iter().position(|&s| s == from) else { continue };
                let (lo, hi) = twang_core::lane_span(at, lanes.len(), field_w);
                // The ball may have moved for one frame since it spawned.
                let slack = ball.vel.length() * 0.011 + 1e-3;
                assert!(
                    ball.pos.x >= lo - slack && ball.pos.x <= hi + slack,
                    "phone {k}: ball {id} from {from} spawned at x {} outside lane {at} of {} ({lo}..{hi})",
                    ball.pos.x,
                    lanes.len()
                );
                spawns += 1;
            }
            pending[k] = seen;
        }
    }
    assert!(w.all_results(), "{:?}", w.host.summary());
    w.assert_clean();
    assert_eq!(w.host.counters().bad_input, 0, "{:?}", w.host.counters());
    (arrivals, spawns)
}

/// Lanes, thumbnails and spectator tabs follow the match's seeded display order: the
/// same on every phone, different from match to match, humans (the low slots) not
/// always first; and a ball arriving through the sender's lane is drawn, and spawns,
/// in the lane this phone has for that sender, whatever order the host numbered lanes
/// in and however many players have gone since (including the elimination handled in
/// the same host pass as the exit).
#[test]
fn lanes_follow_the_seeded_display_order_on_every_phone() {
    let link = LoopbackConfig { latency_ms: 40, jitter_ms: 10, lossy_loss: 0.0 };
    let mut firsts = std::collections::HashSet::new();
    let mut orders = std::collections::HashSet::new();
    let (mut arrivals, mut spawns) = (0, 0);
    for seed in [0x70A1u64, 0x70A2, 0x70A3, 0x70A4, 0x70A5, 0x70A6] {
        let mut w = World::new(5, link, seed);
        let (a, s) = check_lane_arrivals(&mut w, &[]);
        arrivals += a;
        spawns += s;
        let info = w.players[0].s.start_info().expect("started");
        let all = twang_session::display_order(info.seed, &info.slots);
        firsts.insert(all[0]);
        orders.insert(all);
    }
    assert!(arrivals > 20, "{arrivals} lane arrivals checked");
    assert!(spawns > 20, "{spawns} lane spawns checked");
    assert!(orders.len() >= 4, "{} distinct orders in 6 matches", orders.len());
    assert!(firsts.len() >= 3, "the same player is first in every match: {firsts:?}");
}

/// A mixed match: phones with the canonical lane order (like 0.8.6) beside seeded
/// ones. The host numbers lanes canonically for everyone; each kind of phone puts a
/// ball in its own lane for the sender, and the host (routing by slot) sees no bad
/// exits from either.
#[test]
fn a_canonical_order_phone_and_seeded_phones_play_one_match() {
    let link = LoopbackConfig { latency_ms: 40, jitter_ms: 10, lossy_loss: 0.0 };
    let (mut arrivals, mut spawns) = (0, 0);
    for (seed, legacy) in [(0x70B1u64, vec![1usize]), (0x70B2, vec![2, 3]), (0x70B3, vec![4]), (0x70B4, vec![0])] {
        let mut w = World::new(5, link, seed);
        let (a, s) = check_lane_arrivals(&mut w, &legacy);
        arrivals += a;
        spawns += s;
        assert_eq!(w.host.counters().transit_timeouts, 0, "{:?}", w.host.counters());
    }
    assert!(arrivals > 20, "{arrivals} lane arrivals checked");
    assert!(spawns > 20, "{spawns} lane spawns checked");
}

/// A phone fed by a script, for pinning down message orders the loopback will not produce.
struct Fed {
    q: Arc<std::sync::Mutex<std::collections::VecDeque<ClientNetEvent>>>,
}

impl ClientTransport for Fed {
    fn poll(&mut self) -> Option<ClientNetEvent> {
        self.q.lock().unwrap().pop_front()
    }
    fn send_reliable(&mut self, _: Vec<u8>) {}
    fn send_lossy(&mut self, _: Vec<u8>) {}
    fn rtt_ms(&self) -> Option<u32> {
        None
    }
    fn close(&mut self) {}
}

/// The host numbers an arrival's lane over the lanes it has, canonically (by slot). When it
/// handles a goal that eliminates player X and then S's exit in one pass, the `BallEnter`
/// (lane count n-1) reaches the receiver BEFORE the `State` that tells it X is out. The ball
/// must still spawn in S's lane as the receiver draws it once X is gone (`announce_after`
/// false), and so must a ball announced over all n lanes when X goes before it spawns.
#[test]
fn an_elimination_in_flight_still_spawns_the_ball_in_the_senders_lane() {
    use twang_core::{lane_span, Mode, Tunables};
    use twang_session::proto::{ArrivalLane, MatchPhase, MatchStateView, PlayerState, StartInfo};
    let slots: Vec<u8> = vec![0, 1, 2, 3];
    // A seed and a sender/victim pair for which canonical and display lane numbers disagree.
    let pick = (0..200u64)
        .flat_map(|seed| [(1u8, 2u8), (1, 3), (2, 1), (2, 3), (3, 1), (3, 2)].map(|(s, x)| (seed, s, x)))
        .find(|&(seed, s, x)| {
            let display: Vec<u8> = display_order(seed, &slots).into_iter().filter(|&q| q != 0 && q != x).collect();
            let canon: Vec<u8> = slots.iter().copied().filter(|&q| q != 0 && q != x).collect();
            display.iter().position(|&q| q == s) != canon.iter().position(|&q| q == s)
        })
        .expect("a seed whose orders disagree");
    let (seed, sender, victim) = pick;
    for announce_after in [false, true] {
        let q = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
        let mut s = ClientSession::new(Box::new(Fed { q: Arc::clone(&q) }), "R", 0);
        let push = |m: ToClient| q.lock().unwrap().push_back(ClientNetEvent::Reliable(proto::encode(&m).unwrap()));
        let state = |dead: Option<u8>| MatchStateView {
            phase: MatchPhase::Playing,
            start_at: 0,
            elapsed_ms: 1_000,
            players: slots
                .iter()
                .map(|&slot| PlayerState { slot, lives: if Some(slot) == dead { 0 } else { 3 }, score: 0, alive: Some(slot) != dead, connected: true, rocks: 0 })
                .collect(),
            balls_in_play: 1,
        };
        let tunables = Tunables::default();
        q.lock().unwrap().push_back(ClientNetEvent::Connected { host: None });
        push(ToClient::Welcome { slot: 0 });
        push(ToClient::Start(StartInfo { seed, mode: Mode::Party, slots: slots.clone(), start_at: 0, tunables: tunables.clone(), handicaps: vec![10; 4] }));
        push(ToClient::State(state(None)));
        let mut t = 1_000;
        s.update(t);
        assert!(s.sim().is_some(), "the match started");
        // The ball enters over the lanes the host had when it numbered the lane.
        let over: Vec<u8> = if announce_after { vec![1, 2, 3] } else { vec![1, 2, 3].into_iter().filter(|&q| q != victim).collect() };
        let index = over.iter().position(|&q| q == sender).unwrap() as u8;
        let lane = ArrivalLane { index, count: over.len() as u8, frac: 0.5 };
        let entry = BallEntry { id: 7, x: lane.x(tunables.field_w), velocity: Vec2::new(0.0, -1.0), power: false, last_hitter: None, family: 7, hole: None };
        push(ToClient::BallEnter { entry, from: Some(sender), arrive_at: t + 300, lane: Some(lane) });
        t += 10;
        s.update(t);
        push(ToClient::State(state(Some(victim))));
        while t < 1_400 {
            t += 10;
            s.update(t);
        }
        let sim = s.sim().unwrap();
        let ball = sim.ball(7).expect("the ball spawned");
        let lanes = sim.layout().lanes.clone();
        let at = lanes.iter().position(|&q| q == sender).expect("the sender is in my lanes");
        assert_eq!(lanes.len(), 2);
        let (lo, hi) = lane_span(at, lanes.len(), tunables.field_w);
        let slack = ball.vel.length() * 0.2;
        assert!(
            ball.pos.x >= lo - slack && ball.pos.x <= hi + slack && (ball.pos.x - (lo + hi) * 0.5).abs() < (hi - lo) * 0.5,
            "announce_after {announce_after}: spawned at x {} but the sender's lane {at} of {lanes:?} is {lo}..{hi}",
            ball.pos.x
        );
    }
}

/// The literal goal: 8 bots play to a natural finish.
#[test]
fn eight_bots_at_150ms_with_5pct_lossy_loss_play_to_completion_cleanly() {
    // Seed 0x7A49: with the 0.8.8 snap and pinch tunables the old seed (0x7A48) no longer had a bot sink a ball into the hole.
    let link = LoopbackConfig { latency_ms: 150, jitter_ms: 30, lossy_loss: 0.05 };
    let mut w = World::new(8, link, 0x7A49);
    assert_eq!(w.host.player_count(), 8);
    play_to_results(&mut w);
    w.assert_clean();

    let s = w.host.summary();
    println!("{}", serde_json::to_string_pretty(&s).unwrap());
    assert!(s.completed);
    assert_eq!(s.mode.as_deref(), Some("Party"));
    let winner = s.winner.expect("a winner");
    assert!(s.counters.handoffs > 20, "balls moved between fields: {:?}", s.counters);
    assert!(s.counters.goals >= 21, "7 players lost 3 lives each: {:?}", s.counters);
    assert!(s.counters.respawns > 0);
    assert!(s.counters.bumpers > 0, "ghosts dropped bumpers");
    assert_eq!(s.counters.transit_timeouts, 0);
    assert_eq!(s.standings.len(), 8);
    assert_eq!(s.standings[0].slot, winner);

    // Everyone agrees on the result.
    for p in &w.players {
        assert_eq!(p.s.results().unwrap().winner, Some(winner));
        // Clock sync recovered each player's skew to within a few ms.
        let off = p.s.clock().offset_ms().expect("synced");
        assert!((off + p.skew as i64).abs() <= 20, "offset {off} for skew {}", p.skew);
    }
    // 5% lossy loss really happened, and snapshots still flowed.
    let (sent, dropped) = w.hub.lossy_counts();
    let rate = dropped as f64 / sent as f64;
    assert!((0.03..0.07).contains(&rate), "lossy loss {rate}");
    assert!(s.counters.snapshots_relayed > 1000);
    // Every ball issued is accounted for and dead at the end.
    let ledger = w.host.ledger();
    assert_eq!(ledger.len() as u32, s.counters.balls_issued + s.counters.dimension_copies + s.counters.splits);
    assert!(ledger.iter().all(|(_, st)| *st == BallState::Dead));
    // The bots aim at the dimension hole now and then, and the host took those sinks.
    assert!(s.counters.dimension_sinks > 0, "{:?}", s.counters);
    assert_eq!(s.counters.dimension_skipped, 0);
    // At 150 ms and 5% lossy loss no sink was refused: the host's estimate of the sender's
    // field clock (from its snapshots) stays inside the window's fades and 100 ms tolerance.
    assert_eq!(s.counters.bad_input, 0, "{:?}", s.counters);
    // Stats reached the host.
    assert!(s.standings.iter().any(|r| r.stats.longest_rally > 0));
}

#[test]
fn duel_plays_through_the_portal() {
    let link = LoopbackConfig { latency_ms: 60, jitter_ms: 10, lossy_loss: 0.02 };
    let mut w = World::new(2, link, 0xD0E1);
    play_to_results(&mut w);
    w.assert_clean();
    let s = w.host.summary();
    assert_eq!(s.mode.as_deref(), Some("Duel"));
    assert!(s.counters.handoffs > 0, "{:?}", s.counters);
    assert_eq!(s.counters.dimension_copies, s.counters.dimension_sinks, "Duel: one in, one out");
}

/// A hosted 3- and 4-player party plays to the end: lanes and the dimension hole carry
/// balls, no ledger violation, every client's lanes are `opponents(me)` all along (and
/// re-divide when somebody is out).
#[test]
fn three_and_four_player_parties_play_to_the_end_over_lanes_and_the_hole() {
    for (n, seed) in [(3usize, 0x1A4E_u64), (4, 0x2B5F)] {
        let link = LoopbackConfig { latency_ms: 60, jitter_ms: 10, lossy_loss: 0.02 };
        let mut w = World::new(n, link, seed);
        w.host.start(w.now()).unwrap();
        let mut seen_fewer_lanes = false;
        let end = w.now() + CAP_MS;
        while w.now() < end && !w.all_results() {
            w.step();
            if w.now().is_multiple_of(500) {
                for p in &w.players {
                    let Some(me) = p.s.my_slot() else { continue };
                    let Some(sim) = p.s.sim() else { continue };
                    let want = p.s.opponents_of(me);
                    assert_eq!(sim.layout().lanes, want, "slot {me}'s lanes follow opponents(me)");
                    seen_fewer_lanes |= p.s.alive_slots().len() < n;
                }
            }
        }
        assert!(w.all_results(), "{n}-player match did not finish: {:#?}", w.host.summary());
        w.assert_clean();
        let s = w.host.summary();
        assert_eq!(s.mode.as_deref(), Some("Party"));
        assert!(s.counters.handoffs > 0, "{:?}", s.counters);
        assert_eq!(s.counters.bad_input, 0, "an honest client never names a bad lane: {:?}", s.counters);
        assert!(seen_fewer_lanes, "the lanes re-divided when somebody was out");
    }
}

#[test]
fn disconnect_mid_match_respawns_its_balls_and_play_continues() {
    let link = LoopbackConfig { latency_ms: 80, jitter_ms: 10, lossy_loss: 0.05 };
    let mut w = World::new(4, link, 0xD15C);
    w.host.start(w.now()).unwrap();
    // Wait until a remote player (not the host's own) has a ball on its field.
    let victim_slot = {
        let mut found = None;
        w.run_until(120_000, |w| {
            found = w.host.ledger().iter().find_map(|(_, st)| match st {
                BallState::OnField(s) if *s != 0 => Some(*s),
                _ => None,
            });
            found.is_some()
        });
        found.expect("a remote field got a ball")
    };
    let idx = w.players.iter().position(|p| p.s.my_slot() == Some(victim_slot)).unwrap();
    let mut gone = w.players.remove(idx);
    gone.s.leave();
    drop(gone);

    let respawned = w.run_until(5_000, |w| w.host.counters().disconnect_respawns > 0);
    assert!(respawned, "the leaver's balls were respawned");
    let st = w.host.match_state().unwrap();
    let v = st.players.iter().find(|p| p.slot == victim_slot).unwrap();
    assert!(!v.alive && !v.connected);
    w.assert_clean();
    let finished = w.run_until(CAP_MS, |w| w.all_results());
    assert!(finished);
    w.assert_clean();
    assert_ne!(w.host.summary().winner, Some(victim_slot));
}

#[test]
fn host_leaving_ends_the_match_on_every_client() {
    let link = LoopbackConfig { latency_ms: 100, jitter_ms: 0, lossy_loss: 0.0 };
    let mut w = World::new(3, link, 0x4057);
    w.host.start(w.now()).unwrap();
    w.run_until(10_000, |_| false);
    assert!(w.players.iter().all(|p| *p.s.phase() == ClientPhase::Playing));
    w.host.shutdown();
    let all = w.run_until(1_000, |w| w.players.iter().all(|p| *p.s.phase() == ClientPhase::HostLeft));
    assert!(all, "{:?}", w.players.iter().map(|p| p.s.phase().clone()).collect::<Vec<_>>());
}

#[test]
fn rematch_keeps_the_players_and_starts_a_new_seed() {
    let link = LoopbackConfig { latency_ms: 40, jitter_ms: 5, lossy_loss: 0.05 };
    let mut w = World::new(3, link, 0x2E3A);
    play_to_results(&mut w);
    w.assert_clean();
    let seed1 = w.players[1].s.start_info().unwrap().seed;
    w.host.start(w.now()).unwrap();
    let restarted = w.run_until(2_000, |w| w.players.iter().all(|p| *p.s.phase() == ClientPhase::Countdown));
    assert!(restarted);
    let seed2 = w.players[1].s.start_info().unwrap().seed;
    assert_ne!(seed1, seed2);
    assert!(w.players.iter().all(|p| p.s.results().is_none() && !p.s.is_ghost()));
    let finished = w.run_until(CAP_MS, |w| w.all_results());
    assert!(finished);
    w.assert_clean();
    assert_eq!(w.host.summary().players, 3);
}

#[test]
fn late_joiners_are_refused_while_a_match_runs() {
    let mut w = World::new(2, LoopbackConfig::PERFECT, 1);
    w.host.start(w.now()).unwrap();
    w.run_until(100, |_| false);
    let mut late = ClientSession::new(Box::new(w.hub.connect(LoopbackConfig::PERFECT)), "Late", 3);
    for _ in 0..10 {
        w.step();
        late.update(w.now());
    }
    assert!(matches!(late.phase(), ClientPhase::Failed(_) | ClientPhase::Rejected(_)), "{:?}", late.phase());
}

// ─── Scripted clients: routing rules checked message by message ─────────────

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
    fn take_enters(&mut self) -> Vec<BallEntry> {
        let mut out = Vec::new();
        self.inbox.retain(|m| match m {
            ToClient::BallEnter { entry, .. } => {
                out.push(*entry);
                false
            }
            _ => true,
        });
        out
    }
}

#[test]
fn wells_route_by_target_and_wildcards_and_dead_targets_go_to_a_living_opponent() {
    let (clock, t) = LoopClock::manual();
    let hub = LoopbackHub::new(clock, 9);
    let mut host = HostAuthority::new(Box::new(hub.host()), HostConfig { seed: Some(9), ..HostConfig::default() });
    let mut raws: Vec<Raw> = Vec::new();
    let mut now = 0;
    let mut tick = |host: &mut HostAuthority, raws: &mut Vec<Raw>, ms: u64| {
        for _ in 0..ms / 10 {
            now += 10;
            t.store(now, Ordering::Relaxed);
            host.update(now);
            for r in raws.iter_mut() {
                r.pump();
            }
        }
        now
    };
    for i in 0..4 {
        let mut r = Raw { c: hub.connect(LoopbackConfig::PERFECT), slot: 255, inbox: Vec::new() };
        tick(&mut host, &mut vec![], 10);
        r.pump();
        r.send(&ToHost::Hello { name: format!("R{i}"), style: twang_session::Style::palette(i), nonce: [i; 32] });
        raws.push(r);
        tick(&mut host, &mut raws, 30);
        let r = raws.last_mut().unwrap();
        r.slot = r.inbox.iter().find_map(|m| if let ToClient::Welcome { slot } = m { Some(*slot) } else { None }).unwrap();
    }
    let now0 = tick(&mut host, &mut raws, 10);
    host.start(now0).unwrap();
    tick(&mut host, &mut raws, 4_000);

    // Collect the opening balls and acknowledge them.
    let mut on_field: Vec<(usize, u32)> = Vec::new();
    for (i, r) in raws.iter_mut().enumerate() {
        for e in r.take_enters() {
            on_field.push((i, e.id));
        }
    }
    for &(i, ball) in &on_field {
        raws[i].send(&ToHost::BallArrived { ball });
    }
    tick(&mut host, &mut raws, 50);
    assert_eq!(on_field.len(), 2, "ceil(4/2) opening balls");

    // Bounce one ball around through a lane that is not an opponent's (the sender's
    // own) many times: it goes to a random opponent, never the sender.
    let (mut holder, ball) = on_field[0];
    let mut seen_targets = std::collections::BTreeSet::new();
    for round in 0..40 {
        let sender = raws[holder].slot;
        let via = Exit::Lane { slot: sender, x: 0.5, index: 0, count: 1 };
        let sent_at = now0 + 4_000 + round * 100;
        raws[holder].send(&ToHost::BallExit {
            ball, via, velocity: Vec2::new(0.1, 1.0), power: false, last_hitter: Some(sender), family: ball, sent_at,
        });
        tick(&mut host, &mut raws, 20);
        let mut next = None;
        for (i, r) in raws.iter_mut().enumerate() {
            if r.take_enters().iter().any(|e| e.id == ball) {
                next = Some(i);
            }
        }
        let next = next.expect("the ball was forwarded");
        assert_ne!(next, holder, "a stand-in target is never the sender");
        seen_targets.insert(raws[next].slot);
        raws[next].send(&ToHost::BallArrived { ball });
        tick(&mut host, &mut raws, 20);
        holder = next;
    }
    assert!(seen_targets.len() >= 3, "stand-in targets spread over opponents: {seen_targets:?}");
    assert_eq!(host.counters().bad_input, 40, "the 40 exits through the sender's own lane were counted");

    // A named, living target gets it.
    let sender = raws[holder].slot;
    let target_idx = (holder + 1) % 4;
    let target = raws[target_idx].slot;
    raws[holder].send(&ToHost::BallExit {
        ball, via: Exit::Lane { slot: target, x: 0.5, index: 0, count: 1 }, velocity: Vec2::new(0.0, 1.0),
        power: true, last_hitter: Some(sender), family: ball, sent_at: now0 + 9_000,
    });
    tick(&mut host, &mut raws, 20);
    let e = raws[target_idx].take_enters();
    assert!(e.iter().any(|e| e.id == ball && e.power), "a lane goes to its player, power kept");
    raws[target_idx].send(&ToHost::BallArrived { ball });
    holder = target_idx;

    // Kill a player (disconnect) that isn't the holder; their lane is gone, a ball sent
    // there goes to a living opponent.
    let dead_idx = (holder + 1) % 4;
    let dead_slot = raws[dead_idx].slot;
    raws[dead_idx].c.close();
    tick(&mut host, &mut raws, 50);
    for _ in 0..20 {
        let sender = raws[holder].slot;
        raws[holder].send(&ToHost::BallExit {
            ball, via: Exit::Lane { slot: dead_slot, x: 0.5, index: 0, count: 1 }, velocity: Vec2::new(0.0, 1.0),
            power: false, last_hitter: Some(sender), family: ball, sent_at: t.load(Ordering::Relaxed),
        });
        tick(&mut host, &mut raws, 20);
        let mut next = None;
        for (i, r) in raws.iter_mut().enumerate() {
            if r.take_enters().iter().any(|e| e.id == ball) {
                next = Some(i);
            }
        }
        let next = next.expect("forwarded");
        assert_ne!(next, holder);
        assert_ne!(raws[next].slot, dead_slot, "never to an eliminated player");
        raws[next].send(&ToHost::BallArrived { ball });
        tick(&mut host, &mut raws, 20);
        holder = next;
    }
    // A forged exit for a ball that isn't on the sender's field is refused and counted.
    let liar = (0..4).find(|&i| i != holder && i != dead_idx).unwrap();
    raws[liar].send(&ToHost::BallExit {
        ball, via: Exit::Dimension { window: 0 }, velocity: Vec2::ZERO,
        power: false, last_hitter: None, family: ball, sent_at: t.load(Ordering::Relaxed),
    });
    tick(&mut host, &mut raws, 20);
    assert_eq!(host.violations().1, 1, "the mismatch was logged and ignored");
    assert!(raws.iter_mut().all(|r| r.take_enters().is_empty()), "and nothing was forwarded");
}

#[test]
fn a_ball_lost_in_transit_is_respawned_after_the_timeout() {
    let (clock, t) = LoopClock::manual();
    let hub = LoopbackHub::new(clock, 5);
    let mut host = HostAuthority::new(Box::new(hub.host()), HostConfig { seed: Some(5), ..HostConfig::default() });
    let mut raws: Vec<Raw> = (0..2).map(|_| Raw { c: hub.connect(LoopbackConfig::PERFECT), slot: 0, inbox: vec![] }).collect();
    let mut now = 0u64;
    let mut tick = |host: &mut HostAuthority, raws: &mut Vec<Raw>, ms: u64| {
        for _ in 0..ms / 10 {
            now += 10;
            t.store(now, Ordering::Relaxed);
            host.update(now);
            for r in raws.iter_mut() {
                r.pump();
            }
        }
        now
    };
    tick(&mut host, &mut raws, 10);
    for (i, r) in raws.iter_mut().enumerate() {
        r.send(&ToHost::Hello { name: format!("R{i}"), style: twang_session::Style::palette(i as u8), nonce: [i as u8; 32] });
    }
    let n = tick(&mut host, &mut raws, 50);
    host.start(n).unwrap();
    // Nobody ever acknowledges: the opening ball must time out and be replaced.
    tick(&mut host, &mut raws, 3_000 + 300 + 3_000 + 200);
    assert_eq!(host.counters().transit_timeouts, 1);
    assert!(raws.iter().any(|r| r.inbox.iter().any(|m| matches!(m, ToClient::RemoveBall { ball: 1 }))));
    let ledger = host.ledger();
    assert_eq!(ledger[0], (1, BallState::Dead));
    assert!(matches!(ledger[1].1, BallState::InTransit { .. }), "{ledger:?}");
    assert_eq!(host.violations().1, 0);
}

// ─── Personas, back to lobby, live tunables ─────────────────────────────────

fn persona(key: [u8; 32], attestation: Option<&str>) -> Option<PeerPersona> {
    Some(PeerPersona { pubkey: key, attestation: attestation.map(str::to_string), inbox_relays: Vec::new() })
}

fn persona_with_relays(key: [u8; 32], attestation: &str, relays: &[&str]) -> Option<PeerPersona> {
    Some(PeerPersona { pubkey: key, attestation: Some(attestation.to_string()), inbox_relays: relays.iter().map(|s| s.to_string()).collect() })
}

/// The host refuses joiners whose persona fails its check (missing, or
/// rejected by the verifier), and relays every seat's key and raw attestation
/// to every player, in pieces when it is long. The relay is checked through
/// `verified_persona`, the only way an app can read it: a seat's persona is
/// there only once its owner has proved presence, so every player
/// who is meant to show up here has a real key and a presence signer.
#[test]
fn persona_gate_refuses_unattested_joiners_and_relays_every_seat() {
    use decented_net::Keys;
    use twang_session::presence::signer_from_keys;
    let (clock, t) = LoopClock::manual();
    let hub = LoopbackHub::new(clock, 3);
    let check = PersonaCheck::new(|p| {
        if p.attestation.as_deref().is_some_and(|a| a.starts_with("ok:")) {
            Ok(())
        } else {
            Err("attestation does not verify".into())
        }
    });
    let (host_pk, host_signer) = signer_from_keys(&Keys::generate());
    let (alice_pk, alice_signer) = signer_from_keys(&Keys::generate());
    let (dee_pk, dee_signer) = signer_from_keys(&Keys::generate());
    let mut alice_signer = Some(alice_signer);
    let cfg = HostConfig { seed: Some(3), require_persona: Some(check), host_pubkey: Some(host_pk), ..HostConfig::default() };
    let mut host = HostAuthority::new(Box::new(hub.host()), cfg);
    host.set_presence_signer(host_pk, host_signer);
    let long = format!("ok:{}", "a".repeat(1500));
    let mut sessions: Vec<ClientSession> = Vec::new();
    let mut now = 0u64;
    let mut run = |host: &mut HostAuthority, sessions: &mut Vec<ClientSession>, ms: u64| {
        for _ in 0..ms / 10 {
            now += 10;
            t.store(now, Ordering::Relaxed);
            host.update(now);
            for s in sessions.iter_mut() {
                s.update(now);
            }
        }
    };
    let joins = [
        (persona(host_pk, Some("ok:host")), "Host"),
        (persona_with_relays(alice_pk, &long, &["wss://relay.a.example", "wss://relay.b.example/path"]), "Alice"),
        (persona([2; 32], Some("forged")), "Mallory"),
        (persona([3; 32], None), "NoSignet"),
        (None, "NoKey"),
    ];
    for (p, name) in joins {
        let mut s = ClientSession::new(Box::new(hub.connect_as(LoopbackConfig::PERFECT, p)), name, 0);
        match name {
            "Host" => s.set_host_seat(host_pk),
            "Alice" => {
                s.set_host_pubkey(host_pk);
                s.set_presence_signer(alice_pk, alice_signer.take().expect("one Alice"));
                // Her signature covers her relays: she tells her session what her link sent.
                s.set_own_inbox_relays(Some(&long), &["wss://relay.a.example".to_string(), "wss://relay.b.example/path".to_string()]);
            }
            _ => {}
        }
        sessions.push(s);
        run(&mut host, &mut sessions, 50);
    }
    assert!(sessions[0].my_slot().is_some() && sessions[1].my_slot().is_some());
    for s in &sessions[2..] {
        assert_eq!(*s.phase(), ClientPhase::Rejected(proto::RejectReason::Unverified), "{:?}", s.phase());
    }
    assert_eq!(host.take_refusals().len(), 3);
    assert_eq!(host.player_count(), 2);
    // Both seated players prove presence over the epochs.
    run(&mut host, &mut sessions, 2_000);

    // Alice sees the host's seat (pinned as the host's) and her own, intact.
    let alice = &sessions[1];
    let lobby = alice.lobby().unwrap();
    let hs = lobby.host_slot.expect("host seat");
    assert_eq!(Some(hs), sessions[0].my_slot());
    assert_eq!(alice.verified_persona(hs), Some(&SeatPersona { pubkey: host_pk, attestation: Some(b"ok:host".to_vec()), inbox_relays: Vec::new() }));
    let me = alice.my_slot().unwrap();
    let mine = alice.verified_persona(me).expect("my own seat");
    assert_eq!(mine.pubkey, alice_pk);
    assert_eq!(mine.attestation.as_deref(), Some(long.as_bytes()), "reassembled from its parts");
    assert_eq!(mine.inbox_relays, ["wss://relay.a.example", "wss://relay.b.example/path"], "the seat's relays arrive with it (protocol v10)");
    // The host's own session sees Alice's relays too, as every client does.
    assert_eq!(sessions[0].verified_persona(me).map(|p| p.inbox_relays.clone()), Some(vec!["wss://relay.a.example".to_string(), "wss://relay.b.example/path".to_string()]));
    assert!(alice.verified_persona(hs).unwrap().inbox_relays.is_empty());
    // The host's own session sees both too.
    let h = &sessions[0];
    assert_eq!(h.lobby().unwrap().players.len(), 2);
    assert!(h.lobby().unwrap().players.iter().all(|p| h.verified_persona(p.slot).is_some()));

    // A newcomer learns every seated persona; everyone learns the newcomer's.
    let mut dee = ClientSession::new(Box::new(hub.connect_as(LoopbackConfig::PERFECT, persona(dee_pk, Some("ok:dee")))), "Dee", 0);
    dee.set_host_pubkey(host_pk);
    dee.set_presence_signer(dee_pk, dee_signer);
    sessions.push(dee);
    run(&mut host, &mut sessions, 2_000);
    let dee = sessions.last().unwrap();
    let dslot = dee.my_slot().expect("seated");
    assert_eq!(dee.lobby().unwrap().players.len(), 3);
    assert!(dee.lobby().unwrap().players.iter().all(|p| dee.verified_persona(p.slot).is_some()));
    assert_eq!(sessions[1].verified_persona(dslot).map(|p| p.pubkey), Some(dee_pk));

    // When Dee leaves, the seat's persona goes with her.
    let mut dee = sessions.pop().unwrap();
    dee.leave();
    run(&mut host, &mut sessions, 100);
    assert!(sessions[1].verified_persona(dslot).is_none());
    assert!(sessions[1].lobby().unwrap().players.iter().all(|p| p.slot != dslot));
}

#[test]
fn back_to_lobby_keeps_the_players_and_reopens_the_room() {
    let mut w = World::new(2, LoopbackConfig::PERFECT, 0x10B);
    play_to_results(&mut w);
    // While the results show, the room is closed.
    let mut early = ClientSession::new(Box::new(w.hub.connect(LoopbackConfig::PERFECT)), "Early", 2);
    for _ in 0..10 {
        w.step();
        early.update(w.now());
    }
    assert!(matches!(early.phase(), ClientPhase::Failed(_) | ClientPhase::Rejected(_)), "{:?}", early.phase());

    w.host.to_lobby();
    assert_eq!(w.host.phase(), HostPhase::Lobby);
    let back = w.run_until(1_000, |w| w.players.iter().all(|p| *p.s.phase() == ClientPhase::Lobby));
    assert!(back, "clients leave the results screen");
    assert!(w.players.iter().all(|p| p.s.results().is_none() && !p.s.is_ready()));
    assert_eq!(w.host.player_count(), 2, "everyone stays connected");

    // A new player can join the reopened room, and the next match has three.
    let c = w.hub.connect(LoopbackConfig::PERFECT);
    w.players.push(Player { s: ClientSession::new(Box::new(c), "New", 5), bot: BotPlayer::new(Difficulty::Normal, 77), skew: 333 });
    assert!(w.run_until(1_000, |w| w.players[2].s.my_slot().is_some()), "{:?}", w.players[2].s.phase());
    assert_eq!(w.host.player_count(), 3);
    w.host.start(w.now()).unwrap();
    assert!(w.run_until(2_000, |w| w.players.iter().all(|p| *p.s.phase() == ClientPhase::Countdown)));
    assert_eq!(w.players[2].s.start_info().unwrap().slots.len(), 3);
}

/// A duel on a fixed seed: every ball on either field, sampled each 50 ms
/// for `ms` of play; `change` is applied to player 0 one second into play.
fn duel_trace(ms: u64, change: Option<twang_core::Tunables>) -> (World, Vec<Vec<twang_core::BallSnap>>) {
    let mut w = World::new(2, LoopbackConfig::PERFECT, 0x7E57);
    w.host.start(w.now()).unwrap();
    assert!(w.run_until(5_000, |w| *w.players[0].s.phase() == ClientPhase::Playing));
    w.run_until(1_000, |_| false);
    if let Some(t) = change {
        w.players[0].s.set_tunables(t).expect("valid tunables");
    }
    let mut trace = Vec::new();
    for _ in 0..ms / 50 {
        w.run_until(50, |_| false);
        for p in &w.players {
            trace.push(p.s.sim().map(|s| s.snapshot().balls).unwrap_or_default());
        }
    }
    (w, trace)
}

#[test]
fn set_tunables_changes_the_running_sim() {
    let (_, a) = duel_trace(6_000, None);
    let (_, b) = duel_trace(6_000, None);
    assert!(a.iter().any(|f| !f.is_empty()), "balls were in play");
    assert_eq!(a, b, "the duel is deterministic");
    let base = twang_core::Tunables::default();
    let t = twang_core::Tunables { max_ball_speed: base.max_ball_speed * 0.3, ball_radius: base.ball_radius * 1.6, ..base.clone() };
    let (mut w, c) = duel_trace(6_000, Some(t.clone()));
    assert_ne!(a, c, "the new tunables changed how play went");
    let s = &mut w.players[0].s;
    assert_eq!(s.sim().unwrap().tunables(), &t, "the live sim runs them");
    assert_eq!(s.start_info().unwrap().tunables, t, "and the session's own checks use them");
    // Unusable values are refused and change nothing.
    let bad = twang_core::Tunables { sim_step: 0.0, ..base };
    assert!(s.set_tunables(bad).is_err());
    assert_eq!(s.sim().unwrap().tunables(), &t);
}
