//! `HostConfig::initial_balls`: a fixed number of balls at match start and on
//! every respawn; `None` keeps the usual `ceil(alive / 2)`.

use std::sync::atomic::Ordering;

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
}

fn live(host: &HostAuthority) -> usize {
    host.ledger().iter().filter(|(_, s)| *s != BallState::Dead).count()
}

/// A Duel with `initial_balls`: (live balls once the opening balls are served,
/// live balls after a goal has been conceded and the replacement served).
fn duel(initial_balls: Option<u8>) -> (usize, usize) {
    let (clock, t) = LoopClock::manual();
    let hub = LoopbackHub::new(clock, 5);
    let mut host = HostAuthority::new(Box::new(hub.host()), HostConfig { seed: Some(5), initial_balls, ..HostConfig::default() });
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
    for r in raws.iter_mut() {
        r.slot = r.inbox.iter().find_map(|m| if let ToClient::Welcome { slot } = m { Some(*slot) } else { None }).unwrap();
    }
    host.start(n).unwrap();
    // Let every ball be served, and acknowledge each so none times out.
    tick(&mut host, &mut raws, 100);
    for r in raws.iter_mut() {
        let ids: Vec<_> = r.inbox.iter().filter_map(|m| if let ToClient::BallEnter { entry, .. } = m { Some(entry.id) } else { None }).collect();
        r.inbox.clear();
        for ball in ids {
            r.send(&ToHost::BallArrived { ball });
        }
    }
    tick(&mut host, &mut raws, 3_000);
    let at_start = live(&host);
    // Concede one ball, then give the host time to serve the replacement.
    let (ball, slot) = host
        .ledger()
        .iter()
        .find_map(|(id, s)| if let BallState::OnField(slot) = s { Some((*id, *slot)) } else { None })
        .expect("a ball is on a field");
    raws.iter_mut().find(|r| r.slot == slot).unwrap().send(&ToHost::GoalConceded { ball, last_hitter: None });
    tick(&mut host, &mut raws, 100);
    assert_eq!(host.counters().goals, 1);
    assert_eq!(host.violations().1, 0, "{:?}", host.violations().0);
    tick(&mut host, &mut raws, 1_100);
    assert_eq!(host.counters().respawns, 1);
    (at_start, live(&host))
}

#[test]
fn some_two_serves_two_balls_in_a_duel_at_start_and_after_a_goal() {
    assert_eq!(duel(Some(2)), (2, 2));
}

#[test]
fn none_keeps_one_ball_in_a_duel() {
    assert_eq!(duel(None), (1, 1));
}

#[test]
fn the_ball_count_is_clamped_to_one_to_four() {
    assert_eq!(duel(Some(0)), (1, 1));
    assert_eq!(duel(Some(200)), (4, 4));
}
