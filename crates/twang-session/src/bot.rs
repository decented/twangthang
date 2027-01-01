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

    /// Start from the band as it stands on `sim`.
    #[cfg(test)]
    pub(crate) fn take_up_band(&mut self, sim: &twang_core::FieldSim) {
        self.bot.resume_live_band(sim);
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
            let hands = self.bot.update(sim, dt);
            session.set_touches(&hands);
        }
    }
}
