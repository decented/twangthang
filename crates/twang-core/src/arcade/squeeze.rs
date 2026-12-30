//! Squeeze: the roof comes down.
//!
//! The ceiling starts at the top of the field and drops [`DROP_PER_RETURN`] per return
//! and [`CREEP`] per second, down to the floor (`touch zone + 0.40`). At the floor each
//! return speeds the ball up by [`SPEED_GAIN`]. Only the next roof contact scores.

use super::{arcade_impl, Core, Rules};
use crate::layout::BallId;
use crate::tunables::Tunables;

/// Ceiling drop per return.
pub const DROP_PER_RETURN: f32 = 0.025;
/// Ceiling creep per second.
pub const CREEP: f32 = 0.004;
/// Ball speed gain per return once the ceiling is at its floor. A ratchet: the ball is
/// raised to at least `respawn_speed * SPEED_GAIN^k` after the k-th return at the floor
/// (multiplying the speed after the bounce let a soft bounce undo it, and the stock
/// bot then never lost).
pub const SPEED_GAIN: f32 = 1.02;
/// Height of the floor above the top of the touch zone.
pub const FLOOR_ABOVE_ZONE: f32 = 0.40;

/// The Squeeze game.
pub struct Squeeze {
    core: Core,
    floor: f32,
    /// Returns made with the roof at its floor.
    at_floor: i32,
}

impl Squeeze {
    /// A new game with default tunables.
    pub fn new(seed: u64) -> Squeeze {
        Squeeze::with_tunables(seed, Tunables::default())
    }

    /// A new game with explicit tunables.
    pub fn with_tunables(seed: u64, tunables: Tunables) -> Squeeze {
        let floor = tunables.touch_zone_frac * tunables.field_h + FLOOR_ABOVE_ZONE;
        let mut core = Core::new(seed, 1, tunables);
        core.extras.ceiling = Some(core.sim.tunables().field_h);
        core.apply();
        Squeeze {
            core,
            floor,
            at_floor: 0,
        }
    }

    /// Height of the roof right now.
    pub fn ceiling(&self) -> f32 {
        self.core.top()
    }

    fn lower(&mut self, by: f32) {
        let c = self.core.top();
        self.core.extras.ceiling = Some((c - by).max(self.floor));
        self.core.apply();
    }
}

impl Rules for Squeeze {
    const KIND: super::ArcadeKind = super::ArcadeKind::Squeeze;
    fn core(&mut self) -> &mut Core {
        &mut self.core
    }
    fn on_return(&mut self, ball: BallId) {
        self.lower(DROP_PER_RETURN);
        if self.core.top() <= self.floor + 1e-4 {
            self.at_floor += 1;
            let ramp = self.core.sim.tunables().respawn_speed * SPEED_GAIN.powi(self.at_floor);
            self.core.floor = ramp.min(super::SAFE_MAX_SPEED);
            self.core.raise_speed(ball, ramp);
        }
    }
    fn tick(&mut self, dt: f32) {
        self.lower(CREEP * dt);
    }
}

arcade_impl!(Squeeze {});
