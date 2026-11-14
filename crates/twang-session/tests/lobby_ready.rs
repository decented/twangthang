//! The lobby ready rule: the
//! host's lobby runs the rematch's rule. When every seated player is ready (bots
//! always are, the host's own seat included) and there are 2+, the host starts the
//! synchronised 3-2-1 and the match begins at its end, with no second countdown.
//! The host can force a start now with `start`, ready or not.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use twang_core::Difficulty;
use twang_session::host::COUNTDOWN_MS;
use twang_session::*;

const FRAME_MS: u64 = 10;

struct Player {
    s: ClientSession,
    skew: u64,
    /// The phone is dead: no longer ticked (no Leave, no Ready(false), no keepalive).
    muted: bool,
}

struct World {
    t: Arc<AtomicU64>,
    hub: LoopbackHub,
    host: HostAuthority,
    crew: BotCrew,
    players: Vec<Player>,
}

impl World {
    /// `n` people in a lobby; slot 0 is the host's own player (zero latency).
    fn new(n: usize, seed: u64) -> World {
        let (clock, t) = LoopClock::manual();
        let hub = LoopbackHub::new(clock, seed);
        let host = HostAuthority::new(
            Box::new(hub.host()),
            HostConfig {
                seed: Some(seed),
                ..HostConfig::default()
            },
        );
        let crew = BotCrew::new(hub.clone(), Difficulty::Normal, seed);
        let mut w = World {
            t,
            hub,
            host,
            crew,
            players: Vec::new(),
        };
        for _ in 0..n {
            w.join();
        }
        w
    }

    fn join(&mut self) -> usize {
        let i = self.players.len();
        let cfg = if i == 0 {
            LoopbackConfig::PERFECT
        } else {
            LoopbackConfig {
                latency_ms: 40,
                jitter_ms: 5,
                lossy_loss: 0.0,
            }
        };
        let c = self.hub.connect(cfg);
        let skew = 1_000 + 7_919 * i as u64;
        self.players.push(Player {
            s: ClientSession::new(Box::new(c), &format!("P{i}"), i as u8),
            skew,
            muted: false,
        });
        self.run_until(5_000, |w| w.players[i].s.my_slot().is_some());
        i
    }

    fn now(&self) -> u64 {
        self.t.load(Ordering::Relaxed)
    }

    fn step(&mut self) {
        let now = self.now() + FRAME_MS;
        self.t.store(now, Ordering::Relaxed);
        self.host.update(now);
        self.crew.update(now);
        for p in self.players.iter_mut().filter(|p| !p.muted) {
            p.s.update(now + p.skew);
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

    fn run_for(&mut self, ms: u64) {
        self.run_until(ms, |_| false);
    }

    fn ready_all(&mut self) {
        for p in &mut self.players {
            p.s.set_ready(true);
        }
    }

    fn agreed_end(&self) -> Option<u64> {
        let first = self.players.first()?.s.rematch_ends_at()?;
        self.players
            .iter()
            .all(|p| p.s.rematch_ends_at() == Some(first))
            .then_some(first)
    }

    fn nobody_counting(&self) -> bool {
        self.players.iter().all(|p| p.s.rematch_ends_at().is_none())
    }

    fn all_playing(&self) -> bool {
        self.players
            .iter()
            .all(|p| *p.s.phase() == ClientPhase::Playing)
    }
}

#[test]
fn a_lobby_with_an_unready_joiner_does_not_start_when_the_host_is_ready() {
    let mut w = World::new(3, 0x101);
    w.players[0].s.set_ready(true);
    w.players[1].s.set_ready(true);
    w.run_for(6_000);
    assert!(w.nobody_counting(), "P2 is not ready");
    assert_eq!(w.host.phase(), HostPhase::Lobby);
    assert_eq!(w.host.rematch_broadcasts(), 0);
    let ready: Vec<bool> = w.host.lobby().players.iter().map(|p| p.ready).collect();
    assert_eq!(
        ready,
        vec![true, true, false],
        "the host's own ready is in the roster everyone sees"
    );
    // The roster the joiner holds shows the host ready too.
    let seen = w.players[2].s.lobby().unwrap();
    assert!(
        seen.players
            .iter()
            .find(|p| Some(p.slot) == seen.host_slot.or(Some(0)))
            .unwrap()
            .ready
    );
}

#[test]
fn everyone_ready_runs_one_3_2_1_and_the_match_starts_at_its_end() {
    let mut w = World::new(3, 0x102);
    w.run_for(2_000); // the clocks sync in the lobby
    w.ready_all();
    assert!(
        w.run_until(1_000, |w| w.agreed_end().is_some()),
        "no countdown after everyone readied"
    );
    let ends_at = w.agreed_end().unwrap();
    assert!(
        ends_at <= w.now() + COUNTDOWN_MS && ends_at + 1_000 >= w.now() + COUNTDOWN_MS,
        "a 3 s countdown"
    );
    for p in &w.players {
        let ms = p.s.rematch_countdown_ms(w.now() + p.skew).unwrap();
        assert!(ms <= COUNTDOWN_MS && ms > 1_500, "{ms}");
    }
    w.run_for(ends_at - w.now() - FRAME_MS);
    assert_eq!(
        w.host.phase(),
        HostPhase::Lobby,
        "still the lobby until the 0"
    );
    assert!(w.run_until(1_000, |w| w.host.phase() == HostPhase::Playing));
    assert!(
        w.now() >= ends_at && w.now() < ends_at + 2 * FRAME_MS,
        "started at {}, end {ends_at}",
        w.now()
    );
    assert!(w.run_until(1_000, World::all_playing));
    for p in &w.players {
        let info = p.s.start_info().unwrap();
        assert_eq!(info.start_at, ends_at, "play begins at the countdown's end");
        assert_eq!(info.slots.len(), 3);
        assert!(
            p.s.countdown_ms(w.now() + p.skew).is_none(),
            "one countdown, not two"
        );
        assert!(p.s.rematch_ends_at().is_none() && !p.s.is_ready());
    }
    assert_eq!(w.host.violations().1, 0, "{:?}", w.host.violations().0);
}

#[test]
fn a_joiner_who_un_readies_during_the_3_2_1_cancels_it_for_everyone() {
    let mut w = World::new(3, 0x103);
    w.ready_all();
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some()));
    let first_end = w.agreed_end().unwrap();
    w.run_for(1_500);
    w.players[2].s.set_ready(false);
    assert!(
        w.run_until(1_000, |w| w.nobody_counting()),
        "cancelled for everyone"
    );
    w.run_for(first_end.saturating_sub(w.now()) + 2_000);
    assert_eq!(w.host.phase(), HostPhase::Lobby, "no match starts");
    let again = w.now();
    w.players[2].s.set_ready(true);
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some()));
    assert!(
        w.agreed_end().unwrap() >= again + COUNTDOWN_MS,
        "a fresh 3-2-1 from 3"
    );
    assert!(w.run_until(5_000, World::all_playing));
}

#[test]
fn someone_joining_during_the_3_2_1_cancels_it_and_needs_their_own_ready() {
    let mut w = World::new(2, 0x104);
    w.ready_all();
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some()));
    w.run_for(1_000);
    let n = w.join();
    assert!(
        w.run_until(1_000, |w| w.nobody_counting()),
        "the join cancelled it"
    );
    w.run_for(6_000);
    assert_eq!(w.host.phase(), HostPhase::Lobby);
    assert!(
        w.nobody_counting(),
        "and it stays off until the newcomer is ready"
    );
    w.players[n].s.set_ready(true);
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some()));
    assert!(w.run_until(5_000, World::all_playing));
    assert_eq!(w.host.player_count(), 3);
}

#[test]
fn the_unready_player_leaving_lets_the_rest_start_their_3_2_1() {
    let mut w = World::new(3, 0x105);
    w.players[0].s.set_ready(true);
    w.players[1].s.set_ready(true);
    w.run_for(1_000);
    assert!(w.nobody_counting());
    let mut gone = w.players.pop().unwrap();
    gone.s.leave();
    drop(gone);
    assert!(
        w.run_until(1_000, |w| w.agreed_end().is_some()),
        "the two ready players count down"
    );
    assert_eq!(w.host.player_count(), 2);
    assert!(w.run_until(5_000, World::all_playing));
}

#[test]
fn a_force_start_begins_now_with_the_unready_included() {
    let mut w = World::new(3, 0x106);
    w.players[0].s.set_ready(true);
    w.run_for(500);
    w.host.start(w.now()).unwrap();
    assert!(w.run_until(1_000, |w| w
        .players
        .iter()
        .all(|p| *p.s.phase() == ClientPhase::Countdown)));
    for p in &w.players {
        let info = p.s.start_info().unwrap();
        assert_eq!(info.slots.len(), 3, "everyone seated plays, ready or not");
        assert!(
            p.s.countdown_ms(w.now() + p.skew).is_some(),
            "the game screen's own 3-2-1"
        );
    }
    assert!(w.run_until(5_000, World::all_playing));
}

#[test]
fn a_force_start_overtakes_a_running_3_2_1_and_shows_exactly_one() {
    let mut w = World::new(3, 0x107);
    w.ready_all();
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some()));
    w.run_for(1_200);
    w.host.start(w.now()).unwrap();
    assert!(w.run_until(1_000, |w| w
        .players
        .iter()
        .all(|p| *p.s.phase() == ClientPhase::Countdown)));
    assert!(w.nobody_counting(), "the lobby 3-2-1 was called off");
    for p in &w.players {
        assert!(
            p.s.countdown_ms(w.now() + p.skew)
                .is_some_and(|ms| ms > 1_000),
            "one fresh countdown"
        );
    }
    assert!(w.run_until(6_000, World::all_playing));
}

#[test]
fn host_plus_bots_start_on_the_hosts_ready_alone() {
    let mut w = World::new(1, 0x108);
    w.crew.add_bot(&w.host, Difficulty::Normal, "Bot").unwrap();
    w.run_for(500);
    assert_eq!(w.host.player_count(), 2);
    w.run_for(3_000);
    assert!(w.nobody_counting(), "the host is not ready yet");
    w.players[0].s.set_ready(true);
    assert!(
        w.run_until(1_000, |w| w.agreed_end().is_some()),
        "one tap, a 3-2-1"
    );
    assert!(w.run_until(5_000, |w| w.host.phase() == HostPhase::Playing));
    assert!(w.run_until(1_000, World::all_playing));
}

#[test]
fn a_silent_ready_lobby_client_is_cleared_and_stops_the_3_2_1() {
    let mut w = World::new(3, 0x109);
    w.ready_all();
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some()));
    let ends_at = w.agreed_end().unwrap();
    w.players[2].muted = true;
    assert!(
        w.run_until(ends_at - w.now() - 100, |w| w.players[..2]
            .iter()
            .all(|p| p.s.rematch_ends_at().is_none())),
        "cancelled before the 0"
    );
    let ready: Vec<bool> = w.host.lobby().players.iter().map(|p| p.ready).collect();
    assert_eq!(ready, vec![true, true, false], "its ready is cleared");
    w.run_for(ends_at - w.now() + 3_000);
    assert_eq!(
        w.host.phase(),
        HostPhase::Lobby,
        "no match starts with the dead seat"
    );
}

#[test]
fn a_ready_lobby_client_keeps_itself_alive_with_still_ready() {
    let mut w = World::new(2, 0x10A);
    w.players[1].s.set_ready(true);
    // Only the guest is ready: no countdown, and the keepalive keeps its flag for a long while.
    w.run_for(10_000);
    assert!(w.players[1].s.is_ready());
    assert_eq!(
        w.host
            .lobby()
            .players
            .iter()
            .map(|p| p.ready)
            .collect::<Vec<_>>(),
        vec![false, true]
    );
    w.players[0].s.set_ready(true);
    assert!(
        w.run_until(1_000, |w| w.agreed_end().is_some()),
        "and it counts when the host joins in"
    );
}

#[test]
fn a_joiner_whose_clock_has_not_synced_still_sees_a_3_2_1_that_falls() {
    let mut w = World::new(1, 0x10C);
    w.run_for(2_000);
    w.players[0].s.set_ready(true);
    // A guest that readies the instant it is seated, before its first pong has come back.
    let c = w.hub.connect(LoopbackConfig { latency_ms: 40, jitter_ms: 5, lossy_loss: 0.0 });
    w.players.push(Player { s: ClientSession::new(Box::new(c), "Quick", 1), skew: 55_555, muted: false });
    let mut seen_unsynced_countdown = false;
    let mut last_unsynced: Option<u64> = None;
    let mut fell = false;
    w.run_until(5_000, |w| w.players[1].s.my_slot().is_some());
    w.players[1].s.set_ready(true);
    for _ in 0..400 {
        w.step();
        let s = &w.players[1].s;
        if s.rematch_ends_at().is_some() && s.clock().offset_ms().is_none() {
            seen_unsynced_countdown = true;
            let ms = s.rematch_countdown_ms(w.now() + w.players[1].skew).expect("a countdown even before the clock has synced");
            assert!(ms <= COUNTDOWN_MS, "never longer than 3 s: {ms}");
            if let Some(prev) = last_unsynced {
                assert!(ms <= prev, "it falls: {prev} then {ms}");
                fell |= ms < prev;
            }
            last_unsynced = Some(ms);
        }
        if s.clock().offset_ms().is_some() {
            break;
        }
    }
    assert!(seen_unsynced_countdown, "the test must catch the countdown before the clock syncs");
    assert!(fell, "the unsynced countdown must fall as time passes");
    assert!(w.run_until(1_000, |w| w.players[1].s.rematch_countdown_ms(w.now() + w.players[1].skew).is_some_and(|ms| ms <= COUNTDOWN_MS)));
}

#[test]
fn a_joiner_going_to_the_background_cancels_the_lobby_3_2_1_for_everyone() {
    let mut w = World::new(3, 0x10D);
    w.run_for(2_000);
    w.ready_all();
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some()));
    w.run_for(1_000);
    // The screen's on_background is exactly this.
    w.players[2].s.set_ready(false);
    assert!(w.run_until(1_000, |w| w.nobody_counting()));
    w.run_for(5_000);
    assert_eq!(w.host.phase(), HostPhase::Lobby);
}

#[test]
fn a_bot_added_during_the_3_2_1_restarts_it_from_3_and_removed_one_does_too() {
    let mut w = World::new(1, 0x10E);
    w.crew.add_bot(&w.host, Difficulty::Normal, "Bot").unwrap();
    w.run_for(2_000);
    w.players[0].s.set_ready(true);
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some()));
    let first = w.agreed_end().unwrap();
    w.run_for(1_500);
    w.crew.add_bot(&w.host, Difficulty::Normal, "Bot2").unwrap();
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some_and(|e| e > first)), "restarted from 3");
    let second = w.agreed_end().unwrap();
    w.run_for(1_500);
    assert!(w.crew.remove_bot(&w.host).unwrap());
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some_and(|e| e > second)), "and again after a removal");
    assert!(w.run_until(5_000, World::all_playing));
    assert_eq!(w.host.player_count(), 2);
}

#[test]
fn a_kick_during_the_3_2_1_restarts_it_for_the_rest() {
    let mut w = World::new(3, 0x10F);
    w.run_for(2_000);
    w.ready_all();
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some()));
    let first = w.agreed_end().unwrap();
    w.run_for(1_200);
    let slot = w.players[2].s.my_slot().unwrap();
    w.host.kick(slot);
    assert!(w.run_until(1_000, |w| w.players[..2].iter().all(|p| p.s.rematch_ends_at().is_some_and(|e| e > first))));
}
