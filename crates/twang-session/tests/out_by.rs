//! The kill shot: `PlayerResult::out_by` names the player whose shot took a
//! player's last life, and only that. An own goal and a player still alive leave it
//! `None`. A player who left the match while still in it names itself (see
//! `PlayerResult::left`), which no kill shot ever does.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use twang_core::{lane_span, BallId, Exit, Tunables, Vec2};
use twang_session::proto::{self, ToClient, ToHost};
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
    /// Ids of every `BallEnter` received so far (taken).
    fn enters(&mut self) -> Vec<BallId> {
        let mut out = Vec::new();
        self.inbox.retain(|m| match m {
            ToClient::BallEnter { entry, .. } => {
                out.push(entry.id);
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
    /// Slots still in the match, for lane arithmetic.
    alive: Vec<u8>,
}

impl Rig {
    fn new(n: usize) -> Rig {
        let (clock, t) = LoopClock::manual();
        let hub = LoopbackHub::new(clock, 5);
        let host = HostAuthority::new(Box::new(hub.host()), HostConfig { seed: Some(5), initial_balls: Some(1), ..HostConfig::default() });
        let raws = (0..n).map(|_| Raw { c: hub.connect(LoopbackConfig::PERFECT), slot: 0, inbox: vec![] }).collect();
        let mut r = Rig { host, t, raws, now: 0, alive: vec![] };
        r.tick(10);
        for (i, raw) in r.raws.iter_mut().enumerate() {
            raw.send(&ToHost::Hello { name: format!("R{i}"), style: Style::palette(i as u8), nonce: [i as u8; 32] });
        }
        r.tick(50);
        for raw in r.raws.iter_mut() {
            raw.slot = raw.inbox.iter().find_map(|m| if let ToClient::Welcome { slot } = m { Some(*slot) } else { None }).unwrap();
        }
        r.alive = r.raws.iter().map(|x| x.slot).collect();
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

    fn idx(&self, slot: u8) -> usize {
        self.raws.iter().position(|r| r.slot == slot).unwrap()
    }

    /// The next served ball, acknowledged: `(raw index, ball)`.
    fn serve(&mut self) -> (usize, BallId) {
        self.tick(4_000);
        for i in 0..self.raws.len() {
            if let Some(ball) = self.raws[i].enters().pop() {
                self.raws[i].send(&ToHost::BallArrived { ball });
                self.tick(20);
                return (i, ball);
            }
        }
        panic!("no ball served");
    }

    /// Put the live ball on `victim`'s field (a lane exit if it is elsewhere): the raw index.
    fn ball_on(&mut self, victim: u8) -> (usize, BallId) {
        let (holder, ball) = self.serve();
        let v = self.idx(victim);
        if holder == v {
            return (v, ball);
        }
        let sender = self.raws[holder].slot;
        let mine: Vec<u8> = self.alive.iter().copied().filter(|&s| s != sender).collect();
        let lane = mine.iter().position(|&s| s == victim).unwrap();
        let (lo, hi) = lane_span(lane, mine.len(), 1.0);
        let now = self.now;
        self.raws[holder].send(&ToHost::BallExit {
            ball,
            via: Exit::Lane { slot: victim, x: (lo + hi) * 0.5, index: lane as u8, count: mine.len() as u8 },
            velocity: Vec2::new(0.2, 1.0),
            power: false,
            last_hitter: Some(sender),
            family: ball,
            sent_at: now,
        });
        self.tick(20);
        assert!(self.raws[v].enters().contains(&ball), "the ball reached the victim");
        self.raws[v].send(&ToHost::BallArrived { ball });
        self.tick(20);
        (v, ball)
    }

    /// `victim` concedes goals until out of lives; every goal but the last is
    /// credited to `early`, the last to `last` (None = no hitter).
    fn knock_out(&mut self, victim: u8, early: Option<u8>, last: Option<u8>) {
        let lives = Tunables::default().lives;
        for n in 0..lives {
            let (v, ball) = self.ball_on(victim);
            let last_hitter = if n + 1 == lives { last } else { early };
            self.raws[v].send(&ToHost::GoalConceded { ball, last_hitter });
            self.tick(100);
        }
        self.alive.retain(|&s| s != victim);
    }

    fn disconnect(&mut self, slot: u8) {
        let i = self.idx(slot);
        self.raws[i].c.close();
        self.tick(300);
        self.alive.retain(|&s| s != slot);
    }

    fn out_by(&mut self) -> Vec<(u8, Option<u8>)> {
        self.tick(1_500);
        let res = self.host.results().expect("the match is over");
        res.standings.iter().map(|p| (p.slot, p.out_by)).collect()
    }
}

fn of(rows: &[(u8, Option<u8>)], slot: u8) -> Option<u8> {
    rows.iter().find(|(s, _)| *s == slot).unwrap_or_else(|| panic!("slot {slot} in the standings: {rows:?}")).1
}

#[test]
fn the_last_life_goal_names_the_shooter_and_nothing_else_does() {
    let mut r = Rig::new(4);
    let [a, b, c, d] = [r.raws[0].slot, r.raws[1].slot, r.raws[2].slot, r.raws[3].slot];
    // a's earlier goals are credited to b, but the last life was d's shot.
    r.knock_out(a, Some(b), Some(d));
    // b goes on its own (no hitter); c disconnects; d is left standing.
    r.knock_out(b, Some(d), None);
    r.disconnect(c);
    let rows = r.out_by();
    assert_eq!(of(&rows, a), Some(d), "last life taken by d");
    assert_eq!(of(&rows, b), None, "no hitter: nothing");
    assert_eq!(of(&rows, c), Some(c), "disconnect: names itself, never a shooter");
    assert_eq!(of(&rows, d), None, "the winner is still alive");
    assert_eq!(r.host.violations().1, 0, "{:?}", r.host.violations().0);
}

#[test]
fn a_ghosts_bumper_credits_its_goals_and_elimination_in_the_results() {
    use twang_core::{FieldEvent, FieldLayout, FieldSim, Mode};
    let mut r = Rig::new(3);
    let [ghost, victim, survivor] = [r.raws[0].slot, r.raws[1].slot, r.raws[2].slot];
    r.knock_out(ghost, Some(survivor), Some(survivor));
    for _ in 0..Tunables::default().lives {
        let (v, ball) = r.ball_on(victim);
        let mut sim = FieldSim::new(FieldLayout::new(Mode::Duel, vec![survivor]), Tunables::default(), victim);
        assert!(sim.place_bumper(ghost, Vec2::new(0.5, 1.0)));
        // A return heading upfield is banked down into the goal by the ghost.
        sim.spawn_ball_at(ball, Vec2::new(0.5, 0.85), Vec2::new(0.0, 0.9), Some(victim));
        let goal = (0..240).flat_map(|_| sim.step(1.0 / 120.0)).find_map(|ev| match ev {
            FieldEvent::GoalConceded { id, last_hitter } => Some(ToHost::GoalConceded { ball: id, last_hitter }),
            _ => None,
        }).expect("the bumper banks the ball into the goal");
        r.raws[v].send(&goal);
        r.tick(100);
    }
    r.out_by();
    let results = r.host.results().unwrap();
    assert_eq!(results.standings.iter().find(|p| p.slot == ghost).unwrap().goals, 3);
    assert_eq!(results.standings.iter().find(|p| p.slot == victim).unwrap().out_by, Some(ghost));
    assert_eq!(r.host.violations().1, 0);
}

#[test]
fn an_own_goal_on_the_last_life_is_not_a_kill_shot() {
    let mut r = Rig::new(3);
    let [a, b, c] = [r.raws[0].slot, r.raws[1].slot, r.raws[2].slot];
    // a's last ball was its own (it was the last to touch it); b leaves.
    r.knock_out(a, Some(c), Some(a));
    r.disconnect(b);
    let rows = r.out_by();
    assert_eq!(of(&rows, a), None, "own goal");
    assert_eq!(of(&rows, b), Some(b), "disconnect");
    assert_eq!(of(&rows, c), None, "alive");
}

fn left_slots(r: &Rig) -> Vec<u8> {
    r.host.results().expect("the match is over").standings.iter().filter(|p| p.left()).map(|p| p.slot).collect()
}

#[test]
fn a_two_player_match_whose_other_player_leaves_marks_that_player_as_left() {
    let mut r = Rig::new(2);
    let [a, b] = [r.raws[0].slot, r.raws[1].slot];
    r.disconnect(a);
    r.out_by();
    assert_eq!(r.host.results().unwrap().winner, Some(b));
    assert_eq!(left_slots(&r), vec![a]);
}

#[test]
fn every_other_player_leaving_marks_all_of_them_as_left() {
    let mut r = Rig::new(3);
    let [a, b, c] = [r.raws[0].slot, r.raws[1].slot, r.raws[2].slot];
    r.disconnect(a);
    r.disconnect(b);
    r.out_by();
    assert_eq!(r.host.results().unwrap().winner, Some(c));
    let mut left = left_slots(&r);
    left.sort();
    assert_eq!(left, vec![a, b]);
}

#[test]
fn a_player_knocked_out_who_leaves_before_the_results_is_not_marked_as_left() {
    let mut r = Rig::new(3);
    let [a, b, c] = [r.raws[0].slot, r.raws[1].slot, r.raws[2].slot];
    // c shoots both out; they close the app while the results are still being gathered.
    r.knock_out(a, Some(c), Some(c));
    r.knock_out(b, Some(c), Some(c));
    r.disconnect(a);
    r.disconnect(b);
    let rows = r.out_by();
    assert_eq!(r.host.results().unwrap().winner, Some(c));
    assert_eq!(of(&rows, a), Some(c));
    assert_eq!(of(&rows, b), Some(c));
    assert!(left_slots(&r).is_empty(), "{:?}", left_slots(&r));
}

#[test]
fn a_loser_leaving_on_the_results_screen_is_not_marked_as_left() {
    let mut r = Rig::new(2);
    let [a, b] = [r.raws[0].slot, r.raws[1].slot];
    r.knock_out(a, Some(b), Some(b));
    r.out_by();
    r.disconnect(a);
    r.tick(1_500);
    assert_eq!(r.host.results().unwrap().winner, Some(b));
    assert!(left_slots(&r).is_empty());
}

/// Hand `ball` from raw `from` to `to`'s field naming `last_hitter`: the last
/// hitter the receiver was given.
fn hand_off(r: &mut Rig, from: usize, to: u8, ball: BallId, last_hitter: Option<u8>) -> Option<u8> {
    let now = r.now;
    let (lo, hi) = lane_span(0, 1, 1.0);
    r.raws[from].send(&ToHost::BallExit {
        ball,
        via: Exit::Lane { slot: to, x: (lo + hi) * 0.5, index: 0, count: 1 },
        velocity: Vec2::new(0.2, 1.0),
        power: false,
        last_hitter,
        family: ball,
        sent_at: now,
    });
    r.tick(20);
    let t = r.idx(to);
    let got = r.raws[t]
        .inbox
        .iter()
        .find_map(|m| match m {
            ToClient::BallEnter { entry, .. } if entry.id == ball => Some(entry.last_hitter),
            _ => None,
        })
        .expect("the ball was handed on");
    r.raws[t].enters();
    r.raws[t].send(&ToHost::BallArrived { ball });
    r.tick(20);
    got
}

/// A hand-off naming a seat that is not in the match reaches the
/// receiver with no last hitter; a seat in the match is passed on as it is.
#[test]
fn a_handed_on_ball_names_only_a_seat_in_the_match() {
    let mut r = Rig::new(2);
    let (holder, ball) = r.serve();
    let other = 1 - holder;
    let (sender, receiver) = (r.raws[holder].slot, r.raws[other].slot);
    assert_eq!(hand_off(&mut r, holder, receiver, ball, Some(7)), None);
    assert_eq!(hand_off(&mut r, other, sender, ball, Some(receiver)), Some(receiver));
    assert_eq!(r.host.violations().1, 0, "{:?}", r.host.violations().0);
}

/// A goal credited to a seat that is not in the match scores nobody
/// (the scores are kept for the match's seats only).
#[test]
fn a_goal_credited_to_a_seat_outside_the_match_scores_nobody() {
    let mut r = Rig::new(2);
    let a = r.raws[0].slot;
    let (v, ball) = r.ball_on(a);
    r.raws[v].send(&ToHost::GoalConceded { ball, last_hitter: Some(7) });
    r.tick(100);
    let state = r.raws[0]
        .inbox
        .iter()
        .rev()
        .find_map(|m| if let ToClient::State(s) = m { Some(s.clone()) } else { None })
        .expect("a state view");
    assert_eq!(state.players.len(), 2);
    assert!(state.players.iter().all(|p| p.score == 0), "{:?}", state.players);
    assert_eq!(state.players.iter().find(|p| p.slot == a).unwrap().lives as u32, Tunables::default().lives - 1);
    assert_eq!(r.host.violations().1, 0, "{:?}", r.host.violations().0);
}
