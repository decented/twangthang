//! Fog: you can't see the top. The field above [`fog_y`](Fog::fog_y) is hidden (the
//! app draws it); it starts at 1.20, drops 0.02 per return to a floor of 0.80, and the
//! ball speed ratchets up 2% per return (1% at first; with 1% the stock bot never lost). +1 per return.

use super::{arcade_impl, Core, Rules};
use crate::layout::BallId;
use crate::tunables::Tunables;

/// Where the fog starts.
pub const FOG_START: f32 = 1.20;
/// Fog drop per return.
pub const FOG_STEP: f32 = 0.02;
/// Lowest the fog gets.
pub const FOG_FLOOR: f32 = 0.80;
/// Ball speed gain per return: after the n-th return the ball is moving at least
/// `respawn_speed * SPEED_GAIN^n` (a ratchet; see `Squeeze`).
pub const SPEED_GAIN: f32 = 1.02;

/// The Fog game.
pub struct Fog {
    core: Core,
}

impl Fog {
    /// A new game with default tunables.
    pub fn new(seed: u64) -> Fog {
        Fog::with_tunables(seed, Tunables::default())
    }

    /// A new game with explicit tunables.
    pub fn with_tunables(seed: u64, tunables: Tunables) -> Fog {
        Fog {
            core: Core::new(seed, 7, tunables),
        }
    }

    /// The height above which the field is fogged.
    pub fn fog_y(&self) -> f32 {
        (FOG_START - FOG_STEP * self.core.returns as f32).max(FOG_FLOOR)
    }
}

impl Rules for Fog {
    const KIND: super::ArcadeKind = super::ArcadeKind::Fog;
    fn core(&mut self) -> &mut Core {
        &mut self.core
    }
    fn on_return(&mut self, ball: BallId) {
        let ramp =
            self.core.sim.tunables().respawn_speed * SPEED_GAIN.powi(self.core.returns as i32);
        self.core.raise_speed(ball, ramp);
    }
}

arcade_impl!(Fog {
    fn fog_y(&self) -> Option<f32> {
        Some(Fog::fog_y(self))
    }
});
