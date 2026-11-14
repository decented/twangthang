//! The rematch flow: after a
//! match everyone presses Ready; when all connected players are ready (2+) the
//! host starts a synchronised 3-2-1 that any "Not ready", leave or join
//! cancels; at 0 the host sends `Start` and play begins at once.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use twang_core::Difficulty;
use twang_session::host::{COUNTDOWN_MS, REMATCH_OPENING_LEAD_MS};
use twang_session::*;

const FRAME_MS: u64 = 10;
const CAP_MS: u64 = 15 * 60 * 1000;

struct Player {
    s: ClientSession,
    bot: BotPlayer,
    skew: u64,
    /// The phone is dead: it is no longer ticked (no Leave, no Ready(false), no keepalive).
    muted: bool,
}

struct World {
    t: Arc<AtomicU64>,
    hub: LoopbackHub,
    host: HostAuthority,
    players: Vec<Player>,
}

impl World {
    fn new(n: usize, link: LoopbackConfig, seed: u64) -> World {
        let (clock, t) = LoopClock::manual();
        let hub = LoopbackHub::new(clock, seed);
        let host = HostAuthority::new(
            Box::new(hub.host()),
            HostConfig {
                seed: Some(seed),
                ..HostConfig::default()
            },
        );
        let mut w = World {
            t,
            hub,
            host,
            players: Vec::new(),
        };
        for i in 0..n {
            let cfg = if i == 0 {
                LoopbackConfig::PERFECT
            } else {
                link
            };
            let c = w.hub.connect(cfg);
            let skew = 1_000 + 7_919 * i as u64;
            w.players.push(Player {
                s: ClientSession::new(Box::new(c), &format!("Bot {i}"), i as u8),
                bot: BotPlayer::new(Difficulty::Normal, seed.wrapping_add(i as u64 * 31)),
                skew,
                muted: false,
            });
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
        self.tick_clients(now);
    }

    fn tick_clients(&mut self, now: u64) {
        for p in self.players.iter_mut().filter(|p| !p.muted) {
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

    fn run_for(&mut self, ms: u64) {
        self.run_until(ms, |_| false);
    }

    fn all_results(&self) -> bool {
        self.host.phase() == HostPhase::Results
            && self
                .players
                .iter()
                .all(|p| *p.s.phase() == ClientPhase::Results)
    }

    fn ready_flags(&self) -> Vec<bool> {
        self.host.lobby().players.iter().map(|p| p.ready).collect()
    }

    fn ready_all(&mut self) {
        for p in &mut self.players {
            p.s.set_ready(true);
        }
    }

    /// The end time every client was told, if they all agree and all have one.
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
}

/// `n` players play a match to its results.
fn at_results(n: usize, seed: u64) -> World {
    let link = LoopbackConfig {
        latency_ms: 40,
        jitter_ms: 5,
        lossy_loss: 0.0,
    };
    let mut w = World::new(n, link, seed);
    w.host.start(w.now()).expect("start");
    assert!(
        w.run_until(CAP_MS, |w| w.all_results()),
        "no results: {:#?}",
        w.host.summary()
    );
    w
}

#[test]
fn ready_flags_are_reset_when_the_match_is_over() {
    let link = LoopbackConfig {
        latency_ms: 40,
        jitter_ms: 5,
        lossy_loss: 0.0,
    };
    let mut w = World::new(3, link, 0x11);
    // Ready in the lobby, then play: the lobby ticks do not carry into the results.
    w.ready_all();
    w.run_for(300);
    assert!(w.ready_flags().iter().all(|&r| r), "ready in the lobby");
    w.host.start(w.now()).unwrap();
    assert!(w.run_until(CAP_MS, |w| w.all_results()));
    assert_eq!(w.ready_flags(), vec![false, false, false]);
    assert!(w.players.iter().all(|p| !p.s.is_ready()));
    assert!(w.nobody_counting());
}

#[test]
fn everyone_ready_starts_a_3_2_1_and_start_goes_out_at_its_end() {
    let mut w = at_results(3, 0x22);
    w.ready_all();
    assert!(
        w.run_until(1_000, |w| w.agreed_end().is_some()),
        "no countdown after everyone readied"
    );
    let ends_at = w.agreed_end().unwrap();
    assert!(
        ends_at >= w.now() + COUNTDOWN_MS - 1_000 && ends_at <= w.now() + COUNTDOWN_MS,
        "a 3 s countdown: ends {ends_at}, now {}",
        w.now()
    );
    // Every phone counts down on the one host clock.
    for p in &w.players {
        let ms = p.s.rematch_countdown_ms(w.now() + p.skew).unwrap();
        assert!(ms <= COUNTDOWN_MS && ms > 1_500, "{ms}");
    }
    let seed1 = w.players[1].s.start_info().unwrap().seed;
    // Still the results screen until the end time.
    let before = ends_at - w.now() - FRAME_MS;
    w.run_for(before);
    assert_eq!(w.host.phase(), HostPhase::Results);
    assert!(w
        .players
        .iter()
        .all(|p| *p.s.phase() == ClientPhase::Results));
    // At 0 the host starts the match at once.
    // (play begins at the end time itself, so the host passes straight through its Countdown phase)
    assert!(w.run_until(1_000, |w| w.host.phase() == HostPhase::Playing));
    assert!(
        w.now() >= ends_at && w.now() < ends_at + 2 * FRAME_MS,
        "started at {}, end {ends_at}",
        w.now()
    );
    assert!(w.run_until(1_000, |w| w
        .players
        .iter()
        .all(|p| *p.s.phase() == ClientPhase::Playing)));
    for p in &w.players {
        let info = p.s.start_info().unwrap();
        assert_eq!(info.start_at, ends_at, "play begins at the countdown's end");
        assert_ne!(info.seed, seed1, "a new seed");
        assert!(
            p.s.countdown_ms(w.now() + p.skew).is_none(),
            "one countdown, not two"
        );
        assert!(p.s.results().is_none() && p.s.rematch_ends_at().is_none() && !p.s.is_ready());
    }
    assert!(
        w.run_until(CAP_MS, |w| w.all_results()),
        "the rematch plays to the end"
    );
    assert_eq!(w.host.summary().players, 3);
    assert_eq!(w.host.violations().1, 0, "{:?}", w.host.violations().0);
}

#[test]
fn the_host_player_must_be_ready_too() {
    let mut w = at_results(3, 0x33);
    // Slot 0 is the host's own player (zero latency).
    for i in 1..3 {
        w.players[i].s.set_ready(true);
    }
    w.run_for(5_000);
    assert!(w.nobody_counting(), "the host's player is not ready yet");
    assert_eq!(
        w.ready_flags(),
        vec![false, true, true],
        "ready players stay ready while they keep saying so"
    );
    w.players[0].s.set_ready(true);
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some()));
}

#[test]
fn not_ready_during_the_countdown_cancels_it_for_everyone_and_re_ready_restarts_from_3() {
    let mut w = at_results(3, 0x44);
    w.ready_all();
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some()));
    let first_end = w.agreed_end().unwrap();
    w.run_for(1_500);
    w.players[2].s.set_ready(false);
    assert!(
        w.run_until(1_000, |w| w.nobody_counting()),
        "cancelled for everyone"
    );
    assert_eq!(w.ready_flags(), vec![true, true, false]);
    // It stays cancelled well past the old end time, and no match starts.
    w.run_for(first_end.saturating_sub(w.now()) + 2_000);
    assert_eq!(w.host.phase(), HostPhase::Results);
    assert!(w.nobody_counting());
    // Ready again: a fresh countdown from 3.
    let re_ready_at = w.now();
    w.players[2].s.set_ready(true);
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some()));
    let second_end = w.agreed_end().unwrap();
    assert!(second_end > first_end);
    assert!(
        second_end >= re_ready_at + COUNTDOWN_MS && second_end <= re_ready_at + COUNTDOWN_MS + 500,
        "{second_end} vs {re_ready_at}"
    );
    assert!(
        w.run_until(5_000, |w| w
            .players
            .iter()
            .all(|p| *p.s.phase() == ClientPhase::Playing)),
        "and the match then starts"
    );
}

#[test]
fn a_leave_cancels_the_countdown_and_it_restarts_if_the_rest_are_still_ready() {
    let mut w = at_results(3, 0x55);
    w.ready_all();
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some()));
    let first_end = w.agreed_end().unwrap();
    w.run_for(1_200);
    let mut gone = w.players.pop().unwrap();
    gone.s.leave();
    drop(gone);
    // Two ready players remain: cancelled, then a new 3-2-1 from 3 (later end).
    assert!(
        w.run_until(1_000, |w| w.agreed_end().is_some_and(|e| e > first_end)),
        "restart after the leave"
    );
    assert_eq!(w.host.player_count(), 2);
    let second_end = w.agreed_end().unwrap();
    assert!(
        second_end >= first_end + 1_000,
        "{second_end} vs {first_end}"
    );
    assert!(w.run_until(5_000, |w| w
        .players
        .iter()
        .all(|p| *p.s.phase() == ClientPhase::Playing)));
    assert_eq!(w.host.phase(), HostPhase::Playing);
}

#[test]
fn a_leave_that_leaves_fewer_than_two_cancels_for_good() {
    let mut w = at_results(2, 0x66);
    w.ready_all();
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some()));
    let mut gone = w.players.pop().unwrap();
    gone.s.leave();
    drop(gone);
    assert!(w.run_until(1_000, |w| w.nobody_counting()));
    w.run_for(6_000);
    assert_eq!(
        w.host.phase(),
        HostPhase::Results,
        "one player is not a match"
    );
    assert!(w.nobody_counting());
}

#[test]
fn fewer_than_two_players_never_start_a_countdown() {
    let mut w = at_results(2, 0x77);
    let mut gone = w.players.pop().unwrap();
    gone.s.leave();
    drop(gone);
    w.run_for(500);
    assert_eq!(w.host.player_count(), 1);
    w.players[0].s.set_ready(true);
    w.run_for(6_000);
    assert!(
        w.nobody_counting(),
        "a lone ready player has no one to play"
    );
    assert_eq!(w.host.phase(), HostPhase::Results);
}

#[test]
fn a_joiner_during_the_countdown_is_refused_and_the_countdown_runs_on() {
    // Joining is a lobby-only thing (the room is closed once a match runs), so a Hello during the
    // results countdown is turned away without touching the roster or the countdown.
    let mut w = at_results(3, 0x88);
    w.ready_all();
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some()));
    let ends_at = w.agreed_end().unwrap();
    let mut late = ClientSession::new(Box::new(w.hub.connect(LoopbackConfig::PERFECT)), "Late", 5);
    for _ in 0..20 {
        w.step();
        late.update(w.now());
    }
    assert!(
        matches!(
            late.phase(),
            ClientPhase::Failed(_) | ClientPhase::Rejected(_)
        ),
        "{:?}",
        late.phase()
    );
    assert_eq!(w.host.player_count(), 3);
    assert_eq!(w.agreed_end(), Some(ends_at), "the same countdown");
    assert!(w.run_until(5_000, |w| w
        .players
        .iter()
        .all(|p| *p.s.phase() == ClientPhase::Playing)));
}

#[test]
fn a_not_ready_that_reaches_the_host_after_its_zero_is_ignored() {
    let mut w = at_results(3, 0x99);
    w.ready_all();
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some()));
    let ends_at = w.agreed_end().unwrap();
    // Run to the frame before 0, then tap "Not ready": it is in flight when the host reaches 0.
    let lead = ends_at - w.now() - FRAME_MS;
    w.run_for(lead);
    assert_eq!(w.host.phase(), HostPhase::Results);
    w.players[0].s.set_ready(false); // zero-latency link: waiting at the host's door
                                     // The host's next frame is its 0 (now == ends_at): the match starts before it reads the tap.
    w.step();
    assert!(w.now() >= ends_at);
    assert_eq!(w.host.phase(), HostPhase::Playing, "started, not cancelled");
    w.run_for(200);
    assert!(w
        .players
        .iter()
        .all(|p| matches!(p.s.phase(), ClientPhase::Countdown | ClientPhase::Playing)));
    assert!(
        w.ready_flags().iter().all(|&r| !r),
        "ready flags are cleared by the start"
    );
    assert!(w.nobody_counting());
}

#[test]
fn a_not_ready_one_frame_before_the_zero_still_cancels() {
    let mut w = at_results(3, 0xAA);
    w.ready_all();
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some()));
    let ends_at = w.agreed_end().unwrap();
    let lead = ends_at - w.now() - 2 * FRAME_MS;
    w.run_for(lead);
    w.players[0].s.set_ready(false);
    w.step(); // the host reads it a frame before its 0
    w.run_for(300);
    assert_eq!(w.host.phase(), HostPhase::Results);
    assert!(w.nobody_counting());
}

/// The earliest `arrive_at` among the opening balls announced to the players.
fn first_arrival(w: &World) -> Option<u64> {
    w.players
        .iter()
        .flat_map(|p| p.s.incoming(w.now() + p.skew))
        .map(|i| i.arrive_at)
        .min()
}

/// Run until the match has been started for every phone, then a moment more so every opening ball
/// is announced; the earliest arrival, relative to the play start.
fn opening_lead(w: &mut World) -> u64 {
    assert!(w.run_until(5_000, |w| w.players.iter().all(|p| matches!(
        p.s.phase(),
        ClientPhase::Countdown | ClientPhase::Playing
    ))));
    w.run_for(100);
    let start_at = w.players[1].s.start_info().unwrap().start_at;
    first_arrival(w).expect("opening balls announced") - start_at
}

#[test]
fn a_ready_player_who_goes_silent_cancels_the_countdown_before_it_ends() {
    let mut w = at_results(3, 0xBB);
    w.ready_all();
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some()));
    let ends_at = w.agreed_end().unwrap();
    // Player 2's phone dies: no Leave, no Ready(false), nothing more on the wire.
    w.players[2].muted = true;
    assert!(
        w.run_until(ends_at - w.now() - 100, |w| w.players[..2]
            .iter()
            .all(|p| p.s.rematch_ends_at().is_none())),
        "the others were never told it stopped"
    );
    assert!(w.now() < ends_at, "cancelled before the 0");
    assert_eq!(
        w.ready_flags(),
        vec![true, true, false],
        "its ready is cleared"
    );
    // No match starts with the dead seat.
    w.run_for(ends_at - w.now() + 3_000);
    assert_eq!(w.host.phase(), HostPhase::Results);
    assert!(w.players[..2]
        .iter()
        .all(|p| p.s.rematch_ends_at().is_none()));
    // The phone comes back: it is no longer ready (it says so itself), and ready again restarts the 3-2-1.
    w.players[2].muted = false;
    w.run_for(3_000);
    assert!(
        !w.players[2].s.is_ready(),
        "the host's 'not ready' is believed"
    );
    assert!(w.nobody_counting());
    w.players[2].s.set_ready(true);
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some()));
}

#[test]
fn the_opening_balls_of_a_rematch_come_later_than_a_lobby_starts() {
    let link = LoopbackConfig {
        latency_ms: 40,
        jitter_ms: 5,
        lossy_loss: 0.0,
    };
    // Lobby start: the first ball is 300 ms after the 3-2-1 the game screen shows.
    let mut w = World::new(3, link, 0xCC);
    w.run_for(3_000); // clocks synced
    w.host.start(w.now()).unwrap();
    assert_eq!(opening_lead(&mut w), 300);
    // Rematch: the 3-2-1 was on the results screen and the field was not in view, so the band is
    // not placed yet: the first ball waits REMATCH_OPENING_LEAD_MS longer.
    assert!(w.run_until(CAP_MS, |w| w.all_results()));
    w.ready_all();
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some()));
    assert_eq!(opening_lead(&mut w), 300 + REMATCH_OPENING_LEAD_MS);
}

#[test]
fn a_burst_of_ready_taps_in_one_frame_makes_at_most_one_broadcast() {
    let mut w = at_results(3, 0xDD);
    for i in 1..3 {
        w.players[i].s.set_ready(true);
    }
    w.run_for(500);
    assert_eq!(w.host.rematch_broadcasts(), 0);
    // Player 0 (zero-latency link: all of it lands in the host's next frame) flips ready six times.
    for r in [true, false, true, false, true, false, true] {
        w.players[0].s.set_ready(r);
    }
    w.run_for(100);
    assert_eq!(
        w.host.rematch_broadcasts(),
        1,
        "one countdown, however many taps"
    );
    assert!(w.agreed_end().is_some());
    // The same burst during the countdown restarts it from 3 once (or cancels once if it ends on false).
    for r in [false, true, false, true] {
        w.players[0].s.set_ready(r);
    }
    w.run_for(100);
    assert_eq!(w.host.rematch_broadcasts(), 2, "one restart");
    assert!(w.agreed_end().is_some());
    for r in [false, true, false] {
        w.players[0].s.set_ready(r);
    }
    w.run_for(100);
    assert_eq!(w.host.rematch_broadcasts(), 3, "one cancel");
    assert!(w.nobody_counting());
}

#[test]
fn a_host_stall_past_the_zero_counts_down_again_instead_of_starting() {
    let mut w = at_results(3, 0xEE);
    w.ready_all();
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some()));
    let ends_at = w.agreed_end().unwrap();
    // The host freezes for a second past the 0 (GC, an app pause) while the phones carry on.
    while w.now() < ends_at + 1_000 {
        let now = w.now() + FRAME_MS;
        w.t.store(now, Ordering::Relaxed);
        w.tick_clients(now);
    }
    w.step();
    assert_eq!(
        w.host.phase(),
        HostPhase::Results,
        "not started on a stale clock"
    );
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some_and(|e| e > ends_at)));
    assert!(w.run_until(5_000, |w| w
        .players
        .iter()
        .all(|p| *p.s.phase() == ClientPhase::Playing)));
}

#[test]
fn a_start_that_is_not_the_countdowns_end_still_shows_its_own_get_ready() {
    let mut w = at_results(3, 0xF0);
    w.ready_all();
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some()));
    // The host starts from the results screen while the 3-2-1 runs: a plain start, 3 s from now.
    w.host.start(w.now()).unwrap();
    assert!(w.run_until(1_000, |w| w
        .players
        .iter()
        .all(|p| *p.s.phase() == ClientPhase::Countdown)));
    assert!(w.nobody_counting());
    for p in &w.players {
        assert!(
            p.s.countdown_ms(w.now() + p.skew).is_some(),
            "GET READY is shown"
        );
    }
}

#[test]
fn a_kick_during_the_countdown_restarts_it_for_the_rest() {
    let mut w = at_results(3, 0xF1);
    w.ready_all();
    assert!(w.run_until(1_000, |w| w.agreed_end().is_some()));
    let first_end = w.agreed_end().unwrap();
    w.run_for(1_000);
    let slot = w.players[2].s.my_slot().unwrap();
    w.host.kick(slot);
    assert!(w.run_until(1_000, |w| w.players[..2]
        .iter()
        .all(|p| p.s.rematch_ends_at().is_some_and(|e| e > first_end))));
    assert_eq!(w.host.player_count(), 2);
}
