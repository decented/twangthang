//! A bot player for practice, tests and `twang-headless`: drives a
//! [`ClientSession`] through the same touches a human would, and as a ghost
//! drops a bumper on a random living field whenever allowed.

use rand::{Rng, SeedableRng};
use rand_pcg::Pcg64Mcg ;
use serde::{Deserialize, Serialize} ;
use twang_core::{BotController, Difficulty, Vec2};

use crate::client::{ClientPhase, ClientSession};

 #[derive(Serialize, Deserialize)] pub struct BotPlayer {
    bot: BotController,
    seed: u64,
    retunes: u64,
    rng: Pcg64Mcg,
    last: Option<u64>,
    next_bumper_try: u64,
    pub bumpers_placed: u32,
}

impl BotPlayer {
     pub(crate) fn migration_validate(&self) -> decented_net::migration::Result<()> {
        self.bot
            .validate_checkpoint()
            .map_err(decented_net::migration::Error::Invalid)
    } pub fn new(difficulty: Difficulty, seed: u64) -> Self {
        BotPlayer {
            bot: BotController::new(difficulty, seed),
            seed,
            retunes: 0,
            rng: Pcg64Mcg::seed_from_u64(seed ^ 0x6057),
            last: None,
            next_bumper_try: 0,
            bumpers_placed: 0,
        }
    }

    /// Retained-session rebase after a migration pause: the controller's
    /// frame baseline restarts at `local_now` (no catch-up step), and the
    /// remaining bumper wait measured at `frozen_local` is kept. Seed, retunes
    /// and RNG are unchanged. Refused, with nothing changed, if time ran back.
    pub fn rebase_for_migration(
        &mut self,
        frozen_local: u64,
        local_now: u64,
    ) -> Result<(), &'static str> {
        let next = self.migration_rebase_plan(frozen_local, local_now)?;
        self.migration_rebase_apply(next, local_now);
        Ok(())
    }
    /// The checks of [`Self::rebase_for_migration`], with nothing changed:
    /// the new bumper deadline, for [`Self::migration_rebase_apply`].
    pub(crate) fn migration_rebase_plan(
        &self,
        frozen_local: u64,
        local_now: u64,
    ) -> Result<u64, &'static str> {
        if local_now < frozen_local {
            return Err("migration bot clock ran backwards");
        }
        let wait = self.next_bumper_try.saturating_sub(frozen_local);
        local_now.checked_add(wait).ok_or("migration bot timer")
    }
    /// Commit a checked rebase (infallible).
    pub(crate) fn migration_rebase_apply(&mut self, next_bumper_try: u64, local_now: u64) {
        self.next_bumper_try = next_bumper_try;
        self.last = Some(local_now);
    }
    /// Milliseconds until the next ghost bumper attempt (read-only).
    pub fn bumper_wait_ms(&self, now: u64) -> u64 {
        self.next_bumper_try.saturating_sub(now)
    }
    /// The controller's last frame time (read-only).
    pub fn last_frame(&self) -> Option<u64> {
        self.last
    }

    /// Play at another difficulty from now on (the lobby's selector). The
    /// controller starts over, which costs it one reaction time.
    pub fn set_difficulty(&mut self, difficulty: Difficulty) {
        self.retunes += 1;
        self.bot = BotController::new(difficulty, self.seed.wrapping_add(self.retunes * 0x9E37));
    }

    /// Call before `session.update(now)` each frame.
    pub fn drive(&mut self, session: &mut ClientSession, now: u64) {
        let dt = self.last.map(|t| now.saturating_sub(t) as f32 / 1000.0).unwrap_or(0.0).min(0.1);
        self.last = Some(now);
        if !matches!(session.phase(), ClientPhase::Countdown | ClientPhase::Playing) {
            return;
        }
        if session.is_ghost() {
            if session.ghost_target().is_none() {
                session.cycle_ghost_target();
            }
            if now >= self.next_bumper_try && session.bumper_cooldown_ms(now) == 0 {
                self.next_bumper_try = now + 500;
                // Watch somebody random, drop it in the upper field.
                for _ in 0..self.rng.gen_range(0..3) {
                    session.cycle_ghost_target();
                }
                let pos = Vec2::new(self.rng.gen_range(0.15..0.85), self.rng.gen_range(0.9..1.7));
                if session.place_bumper(pos, now) {
                    self.bumpers_placed += 1;
                }
            }
            return;
        }
        if let Some(sim) = session.sim() {
            let hands = self.bot.match_touches(sim, dt);
            session.set_touches(hands.as_ref().map_or(&[][..], |pair| &pair[..]));
        }
    }
}

#[cfg(test)]
mod shard_match_bot {
    use super::*;
    use crate::{ClientPhase, HostAuthority, HostConfig, LoopClock, LoopbackConfig, LoopbackHub, SessionEvent};
    use std::sync::atomic::Ordering;
    use twang_core::{BandState, FieldEvent, RockSource, ShardExit, SnapReason};

    #[derive(Default, Debug, PartialEq, Eq)]
    struct Report {
        winner: Option<u8>,
        duration: u64,
        cues: usize,
        opportunities: usize,
        lifts: usize,
        snaps: usize,
        fragment_snaps: usize,
        misses: usize,
        misses_in_lift: usize,
        catches: usize,
    }

    // Two living Duel seats cannot have a third, eliminated player. Stage
    // identical receiver inputs on both fields, without bypassing any ball
    // physics or scoring. This estimates *conditional* costs and benefits,
    // not the frequency of real ghost breaks or host approval of transfers.
    fn duel(seed: u64, difficulty: Difficulty, candidate: usize, enabled: bool) -> Report {
        let (clock, time) = LoopClock::manual();
        let hub = LoopbackHub::new(clock, seed);
        let mut host = HostAuthority::new(Box::new(hub.host()),HostConfig {
            seed: Some(seed), ..HostConfig::default()
        });
        let mut seats = Vec::new();
        let mut now = 0u64;
        for i in 0..2 {
            let s = ClientSession::new(Box::new(hub.connect(LoopbackConfig::PERFECT)), "Test", i as u8);
            // Identical controller seeds by role, including when swapping seats.
            let bot = if i == candidate { BotPlayer::new(difficulty,seed+97) }
                else { BotPlayer::new(Difficulty::Normal,seed+193) };
            seats.push((s,bot));
            for _ in 0..500 {
                now += 10;
                time.store(now,Ordering::Relaxed);
                host.update(now);
                for (s,_) in &mut seats { s.update(now); }
                if seats[i].0.my_slot().is_some() { break; }
            }
            assert_eq!(seats[i].0.my_slot(),Some(i as u8));
        }
        host.start(now).unwrap();
        let start = now;
        let mut stats = Report::default();
        let mut opportunity = false;
        let mut lift_until = 0;
        for tick in 1..=300*60u64 {
            let prev = now;
            now = start + tick*1000/60;
            time.store(now,Ordering::Relaxed);
            host.update(now);
            // Every fifth seed is a no-cue control. Otherwise one matched
            // receipt every 6 s, starting 2 s into play, independent of balls,
            // band positions, controller, and score. Stop at match end.
            let inject = seed % 5 != 0 && tick % 360 == 300
                && seats.iter().all(|(s,_)| *s.phase() == ClientPhase::Playing && !s.is_ghost());
            if inject {
                stats.cues += 1;
                opportunity = false;
                let k = tick / 360;
                let x = [0.5,0.375,0.625,0.08][((seed+k)%4) as usize];
                let fast = (seed + k/2) % 2 == 0;
                for (i,(s,_)) in seats.iter_mut().enumerate() {
                    let sim = s.asteroid_test_field();
                    let e = ShardExit {
                        epoch: sim.layout().seed, from: 1-i as u8, to: i as u8,
                        lane: (0,1), x, source: RockSource::Ghost(2), placement: 1+k as u32,
                        index: 0, velocity: Vec2::Y * if fast { 4.0 } else { 0.8 },
                        power: if fast { 5 } else { 1 }, secondary: false,
                    };
                    assert!(sim.warn_shard(e,k+1));
                }
            }
            for (i,(s,bot)) in seats.iter_mut().enumerate() {
                // Count once per cue where the chip comes down on the current
                // free span without a falling ball, independent of whether
                // this skill reacts in time.
                if i == candidate && !opportunity {
                    if let Some(sim) = s.sim() {
                        if let Some(pos) = sim.chip_views().next().map(|c| c.pos) {
                            let b = sim.band_view();
                            if (b.a.y..b.a.y+1.0).contains(&pos.y)
                                && matches!(b.state,BandState::Slack | BandState::Taut)
                                && (b.a.x..=b.b.x).contains(&pos.x)
                                && !sim.balls().iter().any(|b| b.vel.y < 0.0)
                            {
                                stats.opportunities += 1;
                                opportunity = true;
                            }
                        }
                    }
                }
                let active = s.sim().is_some_and(|sim| matches!(sim.band_state(),BandState::Slack | BandState::Taut));
                if i == candidate && !enabled {
                    // The old controller, with the same last-frame bookkeeping.
                    let dt = bot.last.map_or(0.0,|last| (now-last) as f32 / 1000.0).min(0.1);
                    bot.last = Some(now);
                    if matches!(s.phase(),ClientPhase::Playing | ClientPhase::Countdown) && !s.is_ghost() {
                        if let Some(sim) = s.sim() {
                            let hands = bot.bot.update(sim,dt);
                            s.set_touches(&hands);
                        }
                    }
                } else {
                    bot.drive(s,now);
                }
                if i == candidate && active && !s.is_ghost()
                    && s.sim().is_some_and(|sim| sim.band_state() == BandState::Cooldown)
                {
                    stats.lifts += 1;
                    lift_until = prev + 500;
                }
                for event in s.update(now) {
                    if i != candidate { continue; }
                    match event {
                        SessionEvent::Field(FieldEvent::BandSnapped { reason,.. }) => {
                            stats.snaps += 1;
                            stats.fragment_snaps += usize::from(reason == SnapReason::Fragment);
                        }
                        SessionEvent::Field(FieldEvent::GoalConceded { .. }) => {
                            stats.misses += 1;
                            stats.misses_in_lift += usize::from(now <= lift_until);
                        }
                        SessionEvent::Field(FieldEvent::Caught { .. }) => stats.catches += 1,
                        SessionEvent::Field(FieldEvent::Dropped { .. }) => panic!("bot dropped held ball"),
                        _ => {}
                    }
                }
            }
            if seats.iter().all(|(s,_)| *s.phase() == ClientPhase::Results) {
                let result = host.summary();
                assert!(result.completed && result.violation_count == 0, "{result:?}");
                stats.winner = result.winner;
                stats.duration = result.duration_ms;
                return stats;
            }
        }
        panic!("duel exceeded 300s, seed={seed} seat={candidate} {difficulty:?}");
    }

    #[test]
    #[ignore = "bounded synthetic exposures, 120 paired Duels (240 games)"]
    fn paired_duels() {
        for difficulty in [Difficulty::Easy,Difficulty::Normal,Difficulty::Hard] {
            let mut changes = [[0usize;3];3];
            let mut totals = [[0usize;9];2];
            for seed in 1..=20 {
                for seat in 0..2 {
                    let old = duel(seed,difficulty,seat,false);
                    let new = duel(seed,difficulty,seat,true);
                    let outcome = |r: &Report| match r.winner {
                        Some(s) if s == seat as u8 => 0, Some(_) => 1, None => 2,
                    };
                    changes[outcome(&old)][outcome(&new)] += 1;
                    for (total,r) in totals.iter_mut().zip([&old,&new]) {
                        let row = [r.cues,r.opportunities,usize::from(r.opportunities == 0),
                            r.lifts,r.snaps,r.fragment_snaps,r.misses,r.misses_in_lift,r.catches];
                        for (sum,n) in total.iter_mut().zip(row) { *sum += n; }
                    }
                    eprintln!("forced {difficulty:?} seed={seed} seat={seat} old={old:?} new={new:?}");
                    if difficulty == Difficulty::Easy || seed%5 == 0 { assert_eq!(old,new); }
                }
            }
            eprintln!("forced {difficulty:?} old_rows_new_cols_win_loss_draw={changes:?} old_new_cues_opportunities_zero_games_lifts_snaps_fragment_snaps_misses_misses_during_lift_catches={totals:?}");
        }
    }
}
