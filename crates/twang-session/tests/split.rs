//! Ball splits and fuses through the match protocol (protocol v6):
//! the host's ledger, families, respawn top-up and the snapshot cap.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use twang_core::{split_id, BallEntry, BallId, Exit, Vec2};
use twang_session::proto::{self, StartInfo, ToClient, ToHost, MAX_MSG};
use twang_session::transport::{ClientNetEvent, ClientTransport, LoopbackClient};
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
    /// Take every `RemoveBall` id received so far.
    fn removes(&mut self) -> Vec<BallId> {
        let mut out = Vec::new();
        self.inbox.retain(|m| match m {
            ToClient::RemoveBall { ball } => {
                out.push(*ball);
                false
            }
            _ => true,
        });
        out
    }
    /// Take every `BallEnter` entry received so far.
    fn enters(&mut self) -> Vec<BallEntry> {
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

struct Rig {
    host: HostAuthority,
    t: Arc<AtomicU64>,
    raws: Vec<Raw>,
    now: u64,
}

impl Rig {
    /// `n` raw players joined and a match started with `initial_balls`.
    fn new(n: usize, initial_balls: u8) -> Rig {
        let (clock, t) = LoopClock::manual();
        let hub = LoopbackHub::new(clock, 5);
        let host = HostAuthority::new(
            Box::new(hub.host()),
            HostConfig { seed: Some(5), initial_balls: Some(initial_balls), ..HostConfig::default() },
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

    /// Acknowledge every served ball; returns `(raw index, entry)`.
    fn serve(&mut self) -> Vec<(usize, BallEntry)> {
        let mut out = Vec::new();
        for (i, raw) in self.raws.iter_mut().enumerate() {
            for e in raw.enters() {
                raw.send(&ToHost::BallArrived { ball: e.id });
                out.push((i, e));
            }
        }
        self.tick(20);
        out
    }

    fn exit(&mut self, from: usize, ball: BallId, via: Exit, family: BallId) {
        let sent_at = self.now;
        self.raws[from].send(&ToHost::BallExit {
            ball,
            via,
            velocity: Vec2::new(0.0, 1.0),
            power: false,
            last_hitter: None,
            family,
            sent_at,
        });
        self.tick(20);
    }

    fn state(&self, ball: BallId) -> Option<BallState> {
        self.host.ledger().into_iter().find(|(id, _)| *id == ball).map(|(_, s)| s)
    }

    fn live(&self) -> usize {
        self.host.ledger().iter().filter(|(_, s)| *s != BallState::Dead).count()
    }

    fn violations(&self) -> usize {
        self.host.violations().1
    }
}

#[test]
fn a_split_is_recorded_only_when_the_parent_child_and_sender_check_out() {
    let mut r = Rig::new(3, 1);
    let (a, e) = r.serve().pop().expect("the opening ball");
    let (ball, sa) = (e.id, r.raws[a].slot);
    let b = (a + 1) % 3;
    let sb = r.raws[b].slot;
    let child = split_id(sa, 1);

    // Refused: another slot's range, a non-split id, an unknown parent, a parent on someone else's field.
    r.raws[a].send(&ToHost::BallSplit { parent: ball, child: split_id(sb, 1) });
    r.raws[a].send(&ToHost::BallSplit { parent: ball, child: 777 });
    r.raws[a].send(&ToHost::BallSplit { parent: 4242, child });
    r.raws[b].send(&ToHost::BallSplit { parent: ball, child: split_id(sb, 1) });
    r.tick(50);
    assert_eq!(r.host.ledger().len(), 1, "{:?}", r.host.ledger());
    assert_eq!(r.host.counters().bad_input, 4);
    assert_eq!(r.violations(), 0, "{:?}", r.host.violations().0);

    // Accepted: the child is on the sender's field with the parent's family.
    r.raws[a].send(&ToHost::BallSplit { parent: ball, child });
    r.tick(50);
    assert_eq!(r.state(child), Some(BallState::OnField(sa)));
    assert_eq!(r.host.family(child), Some(ball));
    assert_eq!(r.host.family(ball), Some(ball));
    assert_eq!(r.host.ledger().len(), 2);

    // A split id is single-use, and a split ball can split again (same family).
    r.raws[a].send(&ToHost::BallSplit { parent: ball, child });
    let grandchild = split_id(sa, 2);
    r.raws[a].send(&ToHost::BallSplit { parent: child, child: grandchild });
    r.tick(50);
    assert_eq!(r.host.counters().bad_input, 5, "the reused id was refused");
    assert_eq!(r.state(grandchild), Some(BallState::OnField(sa)));
    assert_eq!(r.host.family(grandchild), Some(ball));
    assert_eq!(r.live(), 3);
    assert_eq!(r.violations(), 0, "{:?}", r.host.violations().0);
    // Recorded split ids pass "never issued" for as long as the match runs.
    r.tick(2_000);
    assert_eq!(r.violations(), 0, "{:?}", r.host.violations().0);
    assert_eq!(r.host.counters().respawns, 0);
}

#[test]
fn a_fuse_needs_two_balls_of_one_family_on_the_senders_field_and_never_respawns() {
    let mut r = Rig::new(3, 2);
    let mut served = r.serve();
    served.sort_by_key(|(_, e)| e.id);
    assert_eq!(served.len(), 2);
    let (a, e1) = served[0];
    let (h2, e2) = served[1];
    let (ball1, ball2) = (e1.id, e2.id);
    let sa = r.raws[a].slot;
    if h2 != a {
        // Bring ball 2 to a's field by a named well.
        r.exit(h2, ball2, Exit::Lane { slot: sa, x: 0.5, index: 0, count: 1 }, ball2);
        let got = r.raws[a].enters();
        assert_eq!(got.iter().map(|e| e.id).collect::<Vec<_>>(), vec![ball2]);
        r.raws[a].send(&ToHost::BallArrived { ball: ball2 });
        r.tick(20);
    }
    assert_eq!(r.state(ball2), Some(BallState::OnField(sa)));

    // Different families: refused.
    r.raws[a].send(&ToHost::BallFused { kept: ball1, gone: ball2 });
    r.tick(20);
    assert_eq!(r.live(), 2);
    assert_eq!(r.host.counters().bad_input, 1);

    let child = split_id(sa, 1);
    r.raws[a].send(&ToHost::BallSplit { parent: ball1, child });
    r.tick(20);
    // Refused: a ball (and the sibling) it does not own; itself; mixed families.
    let other = (a + 1) % 3;
    r.raws[other].send(&ToHost::BallFused { kept: ball1, gone: child });
    r.raws[a].send(&ToHost::BallFused { kept: ball1, gone: ball1 });
    r.raws[a].send(&ToHost::BallFused { kept: child, gone: ball2 });
    r.raws[a].send(&ToHost::BallFused { kept: ball1, gone: 99_999 });
    r.tick(20);
    assert_eq!(r.live(), 3);
    assert_eq!(r.host.counters().bad_input, 5);

    // Accepted: the gone ball is dead, nothing is respawned.
    r.raws[a].send(&ToHost::BallFused { kept: ball1, gone: child });
    r.tick(20);
    assert_eq!(r.state(child), Some(BallState::Dead));
    assert_eq!(r.state(ball1), Some(BallState::OnField(sa)));
    assert_eq!(r.live(), 2);
    // A dead ball cannot be fused again, nor its id reused for a split.
    r.raws[a].send(&ToHost::BallFused { kept: ball1, gone: child });
    r.raws[a].send(&ToHost::BallSplit { parent: ball1, child });
    r.tick(3_000);
    assert_eq!(r.host.counters().bad_input, 7);
    assert_eq!(r.host.counters().respawns, 0);
    assert_eq!(r.host.ledger().len(), 3, "no new ball was issued: {:?}", r.host.ledger());
    assert_eq!(r.violations(), 0, "{:?}", r.host.violations().0);
}

#[test]
fn conceding_surplus_split_balls_spawns_no_replacement_until_the_target_is_short() {
    let mut r = Rig::new(3, 1);
    let (a, e) = r.serve().pop().unwrap();
    let (ball, sa) = (e.id, r.raws[a].slot);
    let sb = r.raws[(a + 1) % 3].slot;
    let (c1, c2) = (split_id(sa, 1), split_id(sa, 2));
    r.raws[a].send(&ToHost::BallSplit { parent: ball, child: c1 });
    r.tick(200); // the same parent may not split again within the cooldown
    r.raws[a].send(&ToHost::BallSplit { parent: ball, child: c2 });
    r.tick(50);
    assert_eq!(r.live(), 3);

    let view = |r: &Rig| {
        let st = r.host.match_state().unwrap();
        let p = |s: u8| st.players.iter().find(|p| p.slot == s).unwrap().clone();
        (p(sa), p(sb))
    };
    for (i, c) in [c1, c2].into_iter().enumerate() {
        r.raws[a].send(&ToHost::GoalConceded { ball: c, last_hitter: Some(sb) });
        r.tick(50);
        let (pa, pb) = view(&r);
        assert_eq!(pa.lives, 3 - (i as u8 + 1), "a life is lost for every split ball");
        assert_eq!(pb.score, i as u32 + 1, "the last hitter scores for every split ball");
    }
    r.tick(3_000);
    assert_eq!(r.live(), 1);
    assert_eq!(r.host.counters().respawns, 0, "no replacement while live >= target");
    assert_eq!(r.host.ledger().len(), 3);
    assert_eq!(r.violations(), 0, "{:?}", r.host.violations().0);

    // The last ball is a normal one: conceding it leaves the field short, so a replacement comes.
    r.raws[a].send(&ToHost::GoalConceded { ball, last_hitter: Some(sb) });
    r.tick(1_200);
    assert_eq!(r.host.counters().goals, 3);
    assert_eq!(r.host.counters().respawns, 1);
    assert_eq!(r.live(), 1);
    assert_eq!(r.host.ledger().len(), 4);
    assert_eq!(r.violations(), 0, "{:?}", r.host.violations().0);
}

#[test]
fn a_transit_timeout_does_not_top_up_past_the_target() {
    let mut r = Rig::new(3, 1);
    let (a, e) = r.serve().pop().unwrap();
    let (ball, sa) = (e.id, r.raws[a].slot);
    let sb = r.raws[(a + 1) % 3].slot;
    // Split, then hand one half to b and never acknowledge it: it times out in transit.
    let child = split_id(sa, 1);
    r.raws[a].send(&ToHost::BallSplit { parent: ball, child });
    r.tick(20);
    r.exit(a, child, Exit::Lane { slot: sb, x: 0.5, index: 0, count: 1 }, child);
    assert!(matches!(r.state(child), Some(BallState::InTransit { .. })));
    r.tick(20_000);
    assert_eq!(r.state(child), Some(BallState::Dead));
    assert_eq!(r.host.counters().transit_timeouts, 1);
    assert_eq!(r.host.counters().respawns, 0, "one ball is still live: the target is met");
    assert_eq!(r.live(), 1);
    assert_eq!(r.violations(), 0, "{:?}", r.host.violations().0);
}

#[test]
fn a_split_ball_keeps_its_family_through_a_portal_and_a_well_and_can_fuse_there() {
    let mut r = Rig::new(2, 1);
    let (a, e) = r.serve().pop().unwrap();
    let (ball, sa) = (e.id, r.raws[a].slot);
    let b = 1 - a;
    let sb = r.raws[b].slot;
    let child = split_id(sa, 1);
    r.raws[a].send(&ToHost::BallSplit { parent: ball, child });
    r.tick(20);

    // The split child through a well (its sender lies about the family; the ledger wins), the parent through the portal.
    r.exit(a, child, Exit::Lane { slot: sb, x: 0.5, index: 0, count: 1 }, 31_337);
    r.exit(a, ball, Exit::Lane { slot: sb, x: 0.5, index: 0, count: 1 }, ball);
    let got = r.raws[b].enters();
    assert_eq!(got.len(), 2, "{got:?}");
    for e in &got {
        assert_eq!(e.family, ball, "ball {} carries the ledger's family", e.id);
    }
    assert!(got.iter().any(|e| e.id == child) && got.iter().any(|e| e.id == ball));
    for e in &got {
        r.raws[b].send(&ToHost::BallArrived { ball: e.id });
    }
    r.tick(20);
    assert_eq!(r.state(child), Some(BallState::OnField(sb)));
    assert_eq!(r.state(ball), Some(BallState::OnField(sb)));

    // The target fuses it with its sibling.
    r.raws[b].send(&ToHost::BallFused { kept: ball, gone: child });
    r.tick(3_000);
    assert_eq!(r.state(child), Some(BallState::Dead));
    assert_eq!(r.state(ball), Some(BallState::OnField(sb)));
    assert_eq!(r.host.counters().respawns, 0);
    assert_eq!(r.violations(), 0, "{:?}", r.host.violations().0);
}

// ─── Client side ────────────────────────────────────────────────────────────

/// A scripted host that records what the client sends.
struct Capture {
    script: Vec<ClientNetEvent>,
    lossy: Arc<Mutex<Vec<Vec<u8>>>>,
    reliable: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl ClientTransport for Capture {
    fn poll(&mut self) -> Option<ClientNetEvent> {
        (!self.script.is_empty()).then(|| self.script.remove(0))
    }
    fn send_reliable(&mut self, b: Vec<u8>) {
        self.reliable.lock().unwrap().push(b);
    }
    fn send_lossy(&mut self, b: Vec<u8>) {
        self.lossy.lock().unwrap().push(b);
    }
    fn rtt_ms(&self) -> Option<u32> {
        None
    }
    fn close(&mut self) {}
}

fn rel(m: &ToClient) -> ClientNetEvent {
    ClientNetEvent::Reliable(proto::encode(m).unwrap())
}

#[test]
fn a_sixty_ball_field_sends_a_snapshot_under_the_cap_with_the_lowest_ids() {
    let lossy = Arc::new(Mutex::new(Vec::new()));
    let mut script = vec![
        ClientNetEvent::Connected { host: None },
        rel(&ToClient::Welcome { slot: 1 }),
        rel(&ToClient::Start(StartInfo {
            seed: 1,
            mode: twang_core::Mode::Duel,
            slots: vec![0, 1],
            start_at: 0,
            tunables: twang_core::Tunables::default(),
            handicaps: vec![10, 10],
        })),
    ];
    // Ids in descending order, so sorting is exercised.
    for i in (1..=60u32).rev() {
        let e = BallEntry::arriving(i, 0.1 + 0.013 * i as f32, Vec2::new(0.0, -0.05), false, None);
        script.push(rel(&ToClient::BallEnter { entry: e, from: Some(0), arrive_at: 0, lane: None }));
    }
    let mut s = ClientSession::new(
        Box::new(Capture { script, lossy: lossy.clone(), reliable: Arc::new(Mutex::new(Vec::new())) }),
        "Me",
        1,
    );
    let mut checked = false;
    for i in 0..400u64 {
        s.update(i * 16);
        let sent = lossy.lock().unwrap().pop();
        if let Some(bytes) = sent {
            let ToHost::Snapshot(snap) = proto::decode::<ToHost>(&bytes).unwrap() else { continue };
            assert!(bytes.len() <= MAX_MSG);
            let mut all: Vec<BallId> = s.sim().unwrap().snapshot().balls.iter().map(|b| b.id).collect();
            all.sort_unstable();
            if all.len() < 40 {
                continue; // too few balls left on the field to exercise the cap
            }
            let ids: Vec<BallId> = snap.balls.iter().map(|b| b.id).collect();
            assert!(ids.len() < all.len(), "{} of {} fit", ids.len(), all.len());
            assert!(ids.len() >= 12, "only {} balls kept", ids.len());
            assert_eq!(ids, all[..ids.len()], "the lowest ids, ascending");
            checked = true;
            break;
        }
    }
    assert!(checked, "no snapshot of a crowded field was sent");
}

/// Host + two real clients, thumbs pinched under the falling ball: a split on one field
/// reaches the host's ledger (with the right family), and the match stays violation-free.
#[test]
fn a_real_split_on_a_client_field_reaches_the_host_ledger_cleanly() {
    let (clock, t) = LoopClock::manual();
    let hub = LoopbackHub::new(clock, 11);
    let mut host = HostAuthority::new(
        Box::new(hub.host()),
        HostConfig { seed: Some(11), initial_balls: Some(1), ..HostConfig::default() },
    );
    let mut cs: Vec<ClientSession> = Vec::new();
    let mut now = 0u64;
    for i in 0..2 {
        cs.push(ClientSession::new(Box::new(hub.connect(LoopbackConfig::PERFECT)), &format!("P{i}"), i as u8));
        for _ in 0..100 {
            now += 10;
            t.store(now, Ordering::Relaxed);
            host.update(now);
            for c in cs.iter_mut() {
                c.update(now);
            }
        }
    }
    assert!(cs.iter().all(|c| c.my_slot().is_some()));
    host.start(now).unwrap();
    let mut split_seen = None;
    for _ in 0..6_000 {
        now += 10;
        t.store(now, Ordering::Relaxed);
        host.update(now);
        for c in cs.iter_mut() {
            // Pinch under the ball (or at the middle), so the band overcharges and then meets it.
            let x = c.sim().and_then(|s| s.snapshot().balls.first().map(|b| b.pos.x)).unwrap_or(0.5).clamp(0.25, 0.75);
            c.set_touches(&[Vec2::new(x - 0.1, 0.3), Vec2::new(x + 0.1, 0.3)]);
            c.update(now);
        }
        assert_eq!(host.violations().1, 0, "at {now} ms: {:?}", host.violations().0);
        if split_seen.is_none() {
            split_seen = host.ledger().iter().map(|(id, _)| *id).find(|id| id & twang_core::SPLIT_ID_BIT != 0);
        }
        if host.phase() != HostPhase::Playing && host.phase() != HostPhase::Countdown {
            break;
        }
    }
    let child = split_seen.expect("a split reached the host ledger");
    let parent_family = host.family(child).expect("the child has a family");
    assert!(parent_family & twang_core::SPLIT_ID_BIT == 0, "families are host-issued ids");
    assert_eq!(host.violations().1, 0, "{:?}", host.violations().0);
    assert!(host.counters().splits >= 1);
}

// ─── Plausibility limits, refusals and the ledger (review fixes) ───────────

use twang_session::host::{
    MAX_LIVE_PER_FIELD, RESPAWN_DELAY_MS, SPLIT_BUCKET_CAP, SPLIT_COOLDOWN_MS, SPLIT_REFILL_PER_S, SPLIT_REPLIES_PER_UPDATE,
    SUDDEN_DEATH_AT_MS,
};

/// One opening ball on slot `a`'s field: `(rig, a, slot, ball)`.
fn one_ball(n: usize) -> (Rig, usize, u8, BallId) {
    let mut r = Rig::new(n, 1);
    let (a, e) = r.serve().pop().expect("the opening ball");
    let slot = r.raws[a].slot;
    (r, a, slot, e.id)
}

fn lives(r: &Rig, slot: u8) -> u8 {
    r.host.match_state().unwrap().players.iter().find(|p| p.slot == slot).unwrap().lives
}

#[test]
fn a_split_counter_must_keep_rising_and_a_refusal_tells_the_sender_to_drop_the_ball() {
    let (mut r, a, sa, ball) = one_ball(3);
    r.raws[a].send(&ToHost::BallSplit { parent: ball, child: split_id(sa, 5) });
    r.tick(50);
    assert_eq!(r.live(), 2);
    assert!(r.raws[a].removes().is_empty(), "an accepted split removes nothing");

    // Lower and equal counters (from another parent, so only n is wrong): refused, and dropped.
    let c5 = split_id(sa, 5);
    r.raws[a].send(&ToHost::BallSplit { parent: c5, child: split_id(sa, 3) });
    r.tick(20);
    assert_eq!(r.host.counters().bad_input, 1);
    assert_eq!(r.raws[a].removes(), vec![split_id(sa, 3)]);
    r.raws[a].send(&ToHost::BallSplit { parent: c5, child: split_id(sa, 5) });
    r.tick(20);
    assert_eq!(r.host.counters().bad_input, 2);
    // The id that is in the ledger is the real ball: it is not removed.
    assert!(r.raws[a].removes().is_empty());
    assert_eq!(r.state(c5), Some(BallState::OnField(sa)));

    // A higher counter is fine (gaps are allowed).
    r.raws[a].send(&ToHost::BallSplit { parent: c5, child: split_id(sa, 9) });
    r.tick(20);
    assert_eq!(r.state(split_id(sa, 9)), Some(BallState::OnField(sa)));
    assert_eq!(r.live(), 3);
    assert_eq!(r.violations(), 0, "{:?}", r.host.violations().0);
}

/// A flood of refused splits from one seat gets a bounded number of
/// `RemoveBall`s in one host update; another seat's refusal in that update,
/// and the flooder's in the next, still get theirs.
#[test]
fn refused_split_replies_are_bounded_per_seat_per_update() {
    let (mut r, a, sa, _) = one_ball(3);
    let b = (a + 1) % 3;
    let sb = r.raws[b].slot;
    // The parent is not on the sender's field: every split is refused.
    for n in 1..=200 {
        r.raws[a].send(&ToHost::BallSplit { parent: split_id(sa, 900), child: split_id(sa, n) });
    }
    r.raws[b].send(&ToHost::BallSplit { parent: split_id(sb, 900), child: split_id(sb, 1) });
    r.tick(20);
    assert_eq!(r.host.counters().bad_input, 201);
    assert_eq!(r.raws[a].removes().len(), SPLIT_REPLIES_PER_UPDATE as usize);
    assert_eq!(r.raws[b].removes(), vec![split_id(sb, 1)]);
    r.raws[a].send(&ToHost::BallSplit { parent: split_id(sa, 900), child: split_id(sa, 201) });
    r.tick(20);
    assert_eq!(r.raws[a].removes(), vec![split_id(sa, 201)]);
}

#[test]
fn the_same_parent_cannot_split_again_within_the_cooldown() {
    let (mut r, a, sa, ball) = one_ball(3);
    r.raws[a].send(&ToHost::BallSplit { parent: ball, child: split_id(sa, 1) });
    r.tick(SPLIT_COOLDOWN_MS - 50);
    r.raws[a].send(&ToHost::BallSplit { parent: ball, child: split_id(sa, 2) });
    r.tick(20);
    assert_eq!(r.live(), 2);
    assert_eq!(r.host.counters().bad_input, 1);
    assert_eq!(r.raws[a].removes(), vec![split_id(sa, 2)]);
    // The refusal did not restart the clock: once 150 ms have passed since the accepted split, it works.
    r.tick(SPLIT_COOLDOWN_MS);
    r.raws[a].send(&ToHost::BallSplit { parent: ball, child: split_id(sa, 3) });
    r.tick(20);
    assert_eq!(r.state(split_id(sa, 3)), Some(BallState::OnField(sa)));
    assert_eq!(r.live(), 3);
    assert_eq!(r.violations(), 0, "{:?}", r.host.violations().0);
}

#[test]
fn a_field_holds_at_most_max_live_per_field_balls() {
    assert_eq!(MAX_LIVE_PER_FIELD, 256);
    let (mut r, a, sa, ball) = one_ball(3);
    // A chain of splits (each child splits at once: different parents, so no cooldown applies),
    // paced inside the rate limit (one every 50 ms is the refill rate).
    let mut parent = ball;
    for n in 1..MAX_LIVE_PER_FIELD as u32 {
        let child = split_id(sa, n);
        r.raws[a].send(&ToHost::BallSplit { parent, child });
        r.tick(50);
        parent = child;
    }
    r.tick(100);
    assert_eq!(r.live(), MAX_LIVE_PER_FIELD);
    assert_eq!(r.host.counters().bad_input, 0);
    let over = split_id(sa, MAX_LIVE_PER_FIELD as u32);
    r.raws[a].send(&ToHost::BallSplit { parent, child: over });
    r.tick(50);
    assert_eq!(r.state(over), None, "the 257th ball is not recorded");
    assert_eq!(r.live(), MAX_LIVE_PER_FIELD);
    assert_eq!(r.host.counters().bad_input, 1);
    assert_eq!(r.raws[a].removes(), vec![over]);
    // Room frees up as balls die: a fuse, then the split is accepted.
    r.raws[a].send(&ToHost::BallFused { kept: ball, gone: split_id(sa, 1) });
    r.tick(200);
    r.raws[a].send(&ToHost::BallSplit { parent, child: split_id(sa, MAX_LIVE_PER_FIELD as u32 + 1) });
    r.tick(50);
    assert_eq!(r.live(), MAX_LIVE_PER_FIELD);
    assert_eq!(r.violations(), 0, "{:?}", r.host.violations().0);
    // The whole flood costs a bounded amount: eliminating the owner is not a stall.
    assert_eq!(r.host.counters().respawns, 0);
}

#[test]
fn a_refused_splits_child_later_scoring_or_leaving_is_stale_not_a_violation() {
    let (mut r, a, sa, ball) = one_ball(3);
    let other = split_id(sa, 7);
    // The parent is unknown to the host (say it was removed while the split was in flight).
    r.raws[a].send(&ToHost::BallSplit { parent: 4242, child: other });
    r.tick(20);
    assert_eq!(r.raws[a].removes(), vec![other]);
    let before = lives(&r, sa);
    let stale0 = r.host.counters().stale_messages;
    r.raws[a].send(&ToHost::GoalConceded { ball: other, last_hitter: None });
    r.raws[a].send(&ToHost::BallArrived { ball: other });
    r.tick(20);
    r.exit(a, other, Exit::Lane { slot: r.raws[(a + 1) % 3].slot, x: 0.5, index: 0, count: 1 }, other);
    assert_eq!(r.violations(), 0, "{:?}", r.host.violations().0);
    assert_eq!(r.host.counters().stale_messages, stale0 + 3);
    assert_eq!(lives(&r, sa), before, "no life lost for a ball the host never knew");
    assert_eq!(r.host.counters().goals, 0);
    assert_eq!(r.state(ball), Some(BallState::OnField(sa)));

    // Someone else's split range, or a host id, is still a violation.
    let sb = r.raws[(a + 1) % 3].slot;
    r.raws[a].send(&ToHost::GoalConceded { ball: split_id(sb, 1), last_hitter: None });
    r.raws[a].send(&ToHost::GoalConceded { ball: 31_337, last_hitter: None });
    r.tick(20);
    assert_eq!(r.violations(), 2);
}

#[test]
fn a_fuse_must_keep_the_lower_id_the_sim_does_too() {
    let (mut r, a, sa, ball) = one_ball(3);
    let child = split_id(sa, 1);
    r.raws[a].send(&ToHost::BallSplit { parent: ball, child });
    r.tick(20);
    assert_eq!(r.live(), 2);
    // kept = split id, gone = host id: kept > gone, refused.
    r.raws[a].send(&ToHost::BallFused { kept: child, gone: ball });
    r.tick(20);
    assert_eq!(r.live(), 2);
    assert_eq!(r.host.counters().bad_input, 1);
    assert_eq!(r.host.counters().fuses, 0);
    // The other order is what the sim sends (split ids have the top bit, host ids are lower).
    r.raws[a].send(&ToHost::BallFused { kept: ball, gone: child });
    r.tick(20);
    assert_eq!(r.host.counters().fuses, 1);
    assert_eq!(r.state(child), Some(BallState::Dead));
    assert_eq!(r.violations(), 0, "{:?}", r.host.violations().0);
}

#[test]
fn a_fuse_of_a_never_recorded_kept_drops_it_and_leaves_no_phantom() {
    let (mut r, a, sa, ball) = one_ball(3);
    let (c5, c3) = (split_id(sa, 5), split_id(sa, 3));
    r.raws[a].send(&ToHost::BallSplit { parent: ball, child: c5 });
    r.tick(20);
    // n went backwards: refused. Its sim then fused c3 (lower) with c5.
    r.raws[a].send(&ToHost::BallSplit { parent: c5, child: c3 });
    r.tick(20);
    assert_eq!(r.raws[a].removes(), vec![c3]);
    assert_eq!(r.live(), 2);
    r.raws[a].send(&ToHost::BallFused { kept: c3, gone: c5 });
    r.tick(20);
    assert_eq!(r.raws[a].removes(), vec![c3], "the unrecorded ball is dropped");
    assert_eq!(r.state(c5), Some(BallState::Dead), "and the ball it absorbed leaves the ledger");
    assert_eq!(r.live(), 1);
    assert_eq!(r.violations(), 0, "{:?}", r.host.violations().0);
}

#[test]
fn a_fuse_that_leaves_the_field_short_is_topped_up_after_the_respawn_delay() {
    // Target 2: balls A and B. A splits (3 live); B is conceded (2 live, no respawn: the target is met);
    // A and its half fuse (1 live): the missing ball comes after the usual delay, not at once.
    let mut r = Rig::new(3, 2);
    let mut served = r.serve();
    served.sort_by_key(|(_, e)| e.id);
    let ((a, ea), (b, eb)) = (served[0], served[1]);
    let (ball_a, ball_b, sa) = (ea.id, eb.id, r.raws[a].slot);
    let child = split_id(sa, 1);
    r.raws[a].send(&ToHost::BallSplit { parent: ball_a, child });
    r.tick(20);
    r.raws[b].send(&ToHost::GoalConceded { ball: ball_b, last_hitter: Some(sa) });
    r.tick(1_500);
    assert_eq!(r.live(), 2);
    assert_eq!(r.host.counters().respawns, 0, "the split ball covers for the conceded one");

    r.raws[a].send(&ToHost::BallFused { kept: ball_a, gone: child });
    r.tick(20);
    assert_eq!(r.live(), 1);
    r.tick(RESPAWN_DELAY_MS - 200);
    assert_eq!(r.host.counters().respawns, 0, "not spawned straight away");
    assert_eq!(r.violations(), 0, "{:?}", r.host.violations().0);
    r.tick(400);
    assert_eq!(r.host.counters().respawns, 1);
    assert_eq!(r.live(), 2);
    r.tick(3_000);
    assert_eq!(r.host.counters().respawns, 1, "once");
    assert_eq!(r.violations(), 0, "{:?}", r.host.violations().0);
}

#[test]
fn eliminating_or_losing_a_player_with_split_balls_on_the_field_respawns_only_up_to_the_target() {
    // Elimination by lives: the field holds 4 balls when its owner's lives run out.
    let (mut r, a, sa, ball) = one_ball(3);
    let sb = r.raws[(a + 1) % 3].slot;
    let kids: Vec<BallId> = (1..=4).map(|n| split_id(sa, n)).collect();
    let mut parent = ball;
    for &c in &kids {
        r.raws[a].send(&ToHost::BallSplit { parent, child: c });
        parent = c;
    }
    r.tick(50);
    assert_eq!(r.live(), 5);
    for &c in &kids[..3] {
        r.raws[a].send(&ToHost::GoalConceded { ball: c, last_hitter: Some(sb) });
    }
    r.tick(50);
    assert_eq!(lives(&r, sa), 0);
    assert!(!r.host.match_state().unwrap().players.iter().find(|p| p.slot == sa).unwrap().alive);
    // Everything of a's is gone; the target (1 ball) is met by one replacement only.
    assert_eq!(r.host.ledger().iter().filter(|(_, s)| *s == BallState::OnField(sa)).count(), 0);
    r.tick(RESPAWN_DELAY_MS + 500);
    assert_eq!(r.host.counters().respawns, 1, "one ball, not one per held ball");
    assert_eq!(r.live(), 1);
    assert_eq!(r.violations(), 0, "{:?}", r.host.violations().0);
    // The ghost's late messages are stale or refused, never a violation or a new ball.
    r.raws[a].send(&ToHost::BallSplit { parent, child: split_id(sa, 9) });
    r.tick(50);
    assert_eq!(r.live(), 1);

    // Disconnect: the counter follows the respawns actually scheduled.
    let (mut r, a, sa, ball) = one_ball(3);
    let (c1, c2) = (split_id(sa, 1), split_id(sa, 2));
    r.raws[a].send(&ToHost::BallSplit { parent: ball, child: c1 });
    r.raws[a].send(&ToHost::BallSplit { parent: c1, child: c2 });
    r.tick(50);
    assert_eq!(r.live(), 3);
    r.raws[a].c.close();
    r.tick(RESPAWN_DELAY_MS + 500);
    assert_eq!(r.host.counters().disconnect_respawns, 1, "three balls died, one was replaced");
    assert_eq!(r.host.counters().respawns, 1);
    assert_eq!(r.live(), 1);
    assert_eq!(r.violations(), 0, "{:?}", r.host.violations().0);
}

#[test]
fn sudden_death_is_absorbed_by_surplus_split_balls() {
    let (mut r, a, sa, ball) = one_ball(3);
    let kids: Vec<BallId> = (1..=2).map(|n| split_id(sa, n)).collect();
    r.raws[a].send(&ToHost::BallSplit { parent: ball, child: kids[0] });
    r.raws[a].send(&ToHost::BallSplit { parent: kids[0], child: kids[1] });
    r.tick(50);
    assert_eq!(r.live(), 3);
    // The match starts about 3 s in. 35 s into sudden death the target is 3 (one extra
    // at 0 s, another at 30 s): three balls are already in play.
    let at = |r: &Rig, secs: u64| (3_000 + SUDDEN_DEATH_AT_MS + secs * 1_000).saturating_sub(r.now);
    r.tick(at(&r, 35));
    assert_eq!(r.host.counters().respawns, 0, "target 3, live 3");
    assert_eq!(r.live(), 3);
    // 61 s in the target is 4: that one is not covered (checked before the unserved ball times out).
    r.tick(at(&r, 61));
    assert_eq!(r.host.counters().respawns, 1);
    assert_eq!(r.live(), 4);
    assert_eq!(r.violations(), 0, "{:?}", r.host.violations().0);
}

#[test]
fn a_chained_split_flood_is_refused_once_the_bucket_is_empty_and_accepted_again_after_a_refill() {
    assert_eq!((SPLIT_BUCKET_CAP, SPLIT_REFILL_PER_S), (64, 20));
    let (mut r, a, sa, ball) = one_ball(3);
    // 100 splits in one burst, each child splitting at once: the bucket starts full, so 64 are accepted.
    let mut parent = ball;
    let mut accepted = 0;
    for n in 1..=100u32 {
        let child = split_id(sa, n);
        r.raws[a].send(&ToHost::BallSplit { parent: if n <= 64 { parent } else { split_id(sa, 64) }, child });
        if n <= 64 {
            parent = child;
        }
    }
    r.tick(50);
    for n in 1..=100u32 {
        accepted += r.state(split_id(sa, n)).is_some() as u32;
    }
    assert_eq!(accepted, 64);
    assert_eq!(r.live(), 65);
    assert_eq!(r.host.counters().bad_input, 36);
    // The first refused children are dropped; a flood past the per-update bound gets no more replies.
    let removed = r.raws[a].removes();
    let told = (65..=100).take(SPLIT_REPLIES_PER_UPDATE as usize).map(|n| split_id(sa, n)).collect::<Vec<_>>();
    assert_eq!(removed, told, "refused children are dropped up to the bound");

    // Still empty a moment later (about 2 tokens by now)...
    r.raws[a].send(&ToHost::BallSplit { parent, child: split_id(sa, 101) });
    r.raws[a].send(&ToHost::BallSplit { parent, child: split_id(sa, 102) });
    r.raws[a].send(&ToHost::BallSplit { parent, child: split_id(sa, 103) });
    r.tick(20);
    assert_eq!(r.state(split_id(sa, 103)), None, "no token for the third");

    // ...and a second later 20 more are allowed (the parents differ, so no cooldown applies).
    r.tick(1_000);
    let before = r.live();
    let kids: Vec<BallId> = (1..=64).map(|n| split_id(sa, n)).collect();
    for (i, k) in kids.iter().take(30).enumerate() {
        r.raws[a].send(&ToHost::BallSplit { parent: *k, child: split_id(sa, 200 + i as u32) });
    }
    r.tick(50);
    let gained = r.live() - before;
    assert!((20..=22).contains(&gained), "a second refills about 20 tokens, got {gained}");
    assert_eq!(r.violations(), 0, "{:?}", r.host.violations().0);
}

#[test]
fn a_split_and_fuse_loop_cannot_grow_the_ledger_faster_than_the_rate_limit() {
    let (mut r, a, sa, ball) = one_ball(3);
    // 40 balls of the family on the field, so a parent can be reused only every 40 iterations (> the cooldown).
    let mut ring = vec![ball];
    let mut n = 0u32;
    for _ in 0..40 {
        n += 1;
        r.raws[a].send(&ToHost::BallSplit { parent: *ring.last().unwrap(), child: split_id(sa, n) });
        ring.push(split_id(sa, n));
        r.tick(50);
    }
    let start = r.now;
    let len0 = r.host.ledger().len();
    // Split and at once fuse back, 100 times a second, for 6 s.
    for i in 0..600usize {
        n += 1;
        let (parent, child) = (ring[i % ring.len()], split_id(sa, n));
        r.raws[a].send(&ToHost::BallSplit { parent, child });
        r.raws[a].send(&ToHost::BallFused { kept: parent, gone: child });
        r.tick(10);
    }
    let secs = (r.now - start) as f64 / 1000.0;
    let grown = r.host.ledger().len() - len0;
    // Tokens available: a full bucket (the 40 splits were paced, so it refilled) plus the refill.
    let bound = SPLIT_BUCKET_CAP as f64 + SPLIT_REFILL_PER_S as f64 * (secs + 0.1);
    assert!(grown as f64 <= bound, "ledger grew by {grown} in {secs} s (bound {bound})");
    assert!(grown as f64 >= bound * 0.7, "the loop should run close to the limit: grew {grown}");
    assert!(r.host.counters().bad_input > 300, "the rest were refused");
    assert_eq!(r.violations(), 0, "{:?}", r.host.violations().0);
}

#[test]
fn a_kept_that_timed_out_in_transit_then_a_fuse_retires_the_absorbed_ball_and_tops_up() {
    // Family F: host ball `ball` and its split child `c`, both sent to slot B. `c` arrives; `ball`'s
    // BallArrived is late, so the host times it out and tells B to drop it. B has already fused
    // `ball` (kept) with `c` (gone): the host must not keep `c` as a phantom.
    let mut r = Rig::new(2, 1);
    let (a, e) = r.serve().pop().unwrap();
    let (ball, sa) = (e.id, r.raws[a].slot);
    let b = 1 - a;
    let sb = r.raws[b].slot;
    let c = split_id(sa, 1);
    r.raws[a].send(&ToHost::BallSplit { parent: ball, child: c });
    r.tick(20);
    r.exit(a, c, Exit::Lane { slot: sb, x: 0.5, index: 0, count: 1 }, ball);
    r.exit(a, ball, Exit::Lane { slot: sb, x: 0.5, index: 0, count: 1 }, ball);
    r.raws[b].send(&ToHost::BallArrived { ball: c });
    r.tick(20);
    assert_eq!(r.state(c), Some(BallState::OnField(sb)));
    // The wait for `ball`: 350 ms transit + 3 s timeout.
    r.tick(4_000);
    assert_eq!(r.state(ball), Some(BallState::Dead));
    assert_eq!(r.raws[b].removes(), vec![ball]);
    assert_eq!(r.live(), 1);
    assert_eq!(r.host.counters().respawns, 0, "the split ball covers for it, no replacement yet");

    r.raws[b].send(&ToHost::BallFused { kept: ball, gone: c });
    r.tick(20);
    assert_eq!(r.state(c), Some(BallState::Dead), "the absorbed ball is retired");
    assert!(r.raws[b].removes().is_empty(), "kept was already told to go; it is not removed twice");
    assert_eq!(r.live(), 0);
    // A replacement comes after the usual delay.
    r.tick(RESPAWN_DELAY_MS + 500);
    assert_eq!(r.host.counters().respawns, 1);
    assert_eq!(r.live(), 1);
    assert_eq!(r.violations(), 0, "{:?}", r.host.violations().0);
}

#[test]
fn a_late_message_from_another_slot_about_an_unknown_split_id_its_owner_could_have_minted_is_stale() {
    let (mut r, a, sa, ball) = one_ball(3);
    let b = (a + 1) % 3;
    // The owner got to n = 5; n = 3 (never recorded, say pruned or refused) is within its range.
    r.raws[a].send(&ToHost::BallSplit { parent: ball, child: split_id(sa, 5) });
    r.tick(20);
    assert_eq!(r.state(split_id(sa, 3)), None);
    let lost = split_id(sa, 3);
    let stale0 = r.host.counters().stale_messages;
    let before = lives(&r, r.raws[b].slot);
    r.raws[b].send(&ToHost::BallArrived { ball: lost });
    r.raws[b].send(&ToHost::GoalConceded { ball: lost, last_hitter: None });
    r.tick(20);
    r.exit(b, lost, Exit::Lane { slot: r.raws[(b + 1) % 3].slot, x: 0.5, index: 0, count: 1 }, lost);
    assert_eq!(r.violations(), 0, "{:?}", r.host.violations().0);
    assert_eq!(r.host.counters().stale_messages, stale0 + 3);
    assert_eq!(lives(&r, r.raws[b].slot), before);

    // Above the highest counter the owner ever got accepted, or an id never in a match slot's range: a violation.
    r.raws[b].send(&ToHost::BallArrived { ball: split_id(sa, 6) });
    r.raws[b].send(&ToHost::BallArrived { ball: split_id(9, 1) });
    r.tick(20);
    assert_eq!(r.violations(), 2);
}
