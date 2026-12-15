//! Pile-up: every 2 returns something new, and it all stays.
//!
//! The cycle is gravity well, bumper, portal, well, ... Each is placed at a seeded spot
//! by the shared placement rule; a placement that finds no room is skipped but still
//! advances the cycle. +1 per return.
//!
//! With six or more wells `Tunables::influence_for` narrows the bend from 0.28 to 0.20
//! and holds it there, so the wells keep mattering: no cap on the count is needed.

use super::{arcade_impl, ArcadeEvent, Core, Fixture, Rules};
use crate::layout::BallId;
use crate::statics::{FixedWell, Portal, StaticBumper};
use crate::tunables::Tunables;
use glam::Vec2;

/// Returns between new fixtures.
pub const ADD_EVERY: u32 = 2;
/// Radius of the bumpers.
pub const BUMPER_RADIUS: f32 = 0.05;

/// The Pile-up game.
pub struct PileUp {
    core: Core,
    /// How many fixtures the cycle has reached (placed or skipped).
    cycle: usize,
    /// Centres of everything placed.
    placed: Vec<Vec2>,
}

impl PileUp {
    /// A new game with default tunables.
    pub fn new(seed: u64) -> PileUp {
        PileUp::with_tunables(seed, Tunables::default())
    }

    /// A new game with explicit tunables.
    pub fn with_tunables(seed: u64, tunables: Tunables) -> PileUp {
        PileUp {
            core: Core::new(seed, 2, tunables),
            cycle: 0,
            placed: Vec::new(),
        }
    }

    /// Fixtures placed so far.
    pub fn fixtures_placed(&self) -> usize {
        self.placed.len()
    }

    fn add_next(&mut self) {
        let what = [Fixture::Well, Fixture::Bumper, Fixture::Portal][self.cycle % 3];
        self.cycle += 1;
        let top = self.core.top();
        let Some(pos) = self.core.place(&self.placed, top) else {
            return;
        };
        match what {
            Fixture::Well => self.core.extras.wells.push(FixedWell { pos }),
            Fixture::Bumper => self
                .core
                .extras
                .bumpers
                .push(StaticBumper::still(pos, BUMPER_RADIUS)),
            Fixture::Portal => self.core.extras.portals.push(Portal::new(pos)),
        }
        self.placed.push(pos);
        self.core.apply();
        self.core.events.push(ArcadeEvent::Added { what, pos });
    }
}

impl Rules for PileUp {
    const KIND: super::ArcadeKind = super::ArcadeKind::PileUp;
    fn core(&mut self) -> &mut Core {
        &mut self.core
    }
    fn on_return(&mut self, _ball: BallId) {
        if self.core.returns.is_multiple_of(ADD_EVERY) {
            self.add_next();
        }
    }
}

arcade_impl!(PileUp {
    fn pending_portals(&self) -> &[(u8, f32)] {
        self.core.pending_portals()
    }
});
