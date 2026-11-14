//! Per-player handicap (protocol v7): the host clamps and fixes it at
//! Start, every phone applies only its own, results carry it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use twang_core::{Difficulty, Mode};
use twang_session::proto::{self, ToClient, ToHost};
use twang_session::transport::{ClientNetEvent, LoopbackClient};
use twang_session::*;

struct Rig {
    host: HostAuthority,
    ms: Arc<AtomicU64>,
    now: u64,
}

impl Rig {
    fn tick(&mut self, dt: u64) {
        self.now += dt;
        self.ms.store(self.now, Ordering::Relaxed);
        self.host.update(self.now);
    }
    fn handicaps(&self) -> Vec<u8> {
        self.host.lobby().players.iter().map(|p| p.handicap).collect()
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

fn set(c: &mut LoopbackClient, tenths: u8) {
    c.send_reliable(proto::encode(&ToHost::SetHandicap(tenths)).unwrap());
}

#[test]
fn a_seat_starts_at_one_and_the_host_clamps_what_it_is_sent() {
    let (mut r, _hub, mut cs) = rig(2);
    assert_eq!(r.handicaps(), vec![10, 10]);
    set(&mut cs[0], 12);
    r.tick(10);
    assert_eq!(r.handicaps(), vec![12, 10]);
    set(&mut cs[1], 99);
    r.tick(10);
    assert_eq!(r.handicaps(), vec![12, 15], "clamped to 1.5");
    set(&mut cs[1], 0);
    r.tick(10);
    assert_eq!(r.handicaps(), vec![12, 5], "clamped to 0.5");
    set(&mut cs[1], 7);
    r.tick(10);
    assert_eq!(r.handicaps(), vec![12, 7]);
    // Every client is told, in LobbyView.
    r.tick(500);
    let lobby = drain(&mut cs[0]).into_iter().rev().find_map(|m| if let ToClient::Lobby(l) = m { Some(l) } else { None }).expect("a lobby view");
    assert_eq!(lobby.players.iter().map(|p| p.handicap).collect::<Vec<_>>(), vec![12, 7]);
}

#[test]
fn start_fixes_the_handicaps_per_slot_and_later_changes_are_ignored() {
    let (mut r, _hub, mut cs) = rig(2);
    set(&mut cs[0], 8);
    set(&mut cs[1], 12);
    r.tick(10);
    drain(&mut cs[0]);
    drain(&mut cs[1]);
    r.host.start(r.now).unwrap();
    r.tick(10);
    for c in cs.iter_mut() {
        let start = drain(c).into_iter().find_map(|m| if let ToClient::Start(i) = m { Some(i) } else { None }).expect("Start");
        assert_eq!(start.mode, Mode::Duel);
        assert_eq!(start.slots, vec![0, 1]);
        assert_eq!(start.handicaps, vec![8, 12]);
    }
    // A change after the start does nothing, now or in the results.
    set(&mut cs[0], 15);
    r.tick(10);
    assert_eq!(r.handicaps(), vec![8, 12], "ignored after start");
    assert_eq!(r.host.violations().1, 0);
}

struct Player {
    s: ClientSession,
    bot: BotPlayer,
}

/// A hosted two-player match, handicaps `a` and `b`, to the end on a virtual clock.
fn hosted_duel(a: u8, b: u8, seed: u64) -> (HostAuthority, Vec<Player>, Vec<u8>) {
    let (clock, t) = LoopClock::manual();
    let hub = LoopbackHub::new(clock, seed);
    let mut host = HostAuthority::new(Box::new(hub.host()), HostConfig { seed: Some(seed), ..HostConfig::default() });
    let mut players: Vec<Player> = Vec::new();
    let mut now = 0u64;
    let step = |host: &mut HostAuthority, players: &mut Vec<Player>, now: &mut u64| {
        *now += 10;
        t.store(*now, Ordering::Relaxed);
        host.update(*now);
        for p in players.iter_mut() {
            p.bot.drive(&mut p.s, *now);
            p.s.update(*now);
        }
    };
    for (i, h) in [a, b].into_iter().enumerate() {
        let mut s = ClientSession::new(Box::new(hub.connect(LoopbackConfig::PERFECT)), &format!("P{i}"), i as u8);
        s.set_handicap(h); // before it is even seated: sent on Welcome
        players.push(Player { s, bot: BotPlayer::new(Difficulty::Normal, seed + i as u64) });
        for _ in 0..500 {
            step(&mut host, &mut players, &mut now);
            if players[i].s.my_slot().is_some() {
                break;
            }
        }
    }
    for _ in 0..50 {
        step(&mut host, &mut players, &mut now);
    }
    assert_eq!(host.lobby().players.iter().map(|p| p.handicap).collect::<Vec<_>>(), vec![a, b]);
    host.start(now).unwrap();
    let mut applied: Vec<u8> = Vec::new();
    for _ in 0..(15 * 60 * 100) {
        step(&mut host, &mut players, &mut now);
        if applied.is_empty() && players.iter().all(|p| p.s.sim().is_some() && p.s.start_info().is_some()) {
            // Each phone runs its own handicap and nobody else's.
            applied = players.iter().map(|p| p.s.sim().unwrap().handicap()).collect();
        }
        if host.phase() == HostPhase::Results {
            break;
        }
    }
    assert_eq!(host.phase(), HostPhase::Results, "{:#?}", host.summary());
    (host, players, applied)
}

#[test]
fn a_hosted_duel_with_handicaps_8_and_12_runs_to_the_end_clean() {
    let (host, players, applied) = hosted_duel(8, 12, 0xA8C);
    let (v, n) = host.violations();
    assert_eq!(n, 0, "ledger violations: {v:?}");
    assert_eq!(applied, vec![8, 12], "each phone applies only its own");
    for p in &players {
        assert_eq!(p.s.start_info().unwrap().handicaps, vec![8, 12]);
    }
    let res = host.results().expect("results");
    let mut hs: Vec<(u8, u8)> = res.standings.iter().map(|r| (r.slot, r.handicap)).collect();
    hs.sort();
    assert_eq!(hs, vec![(0, 8), (1, 12)], "results carry each player's handicap");
    assert!(host.summary().completed);
}
