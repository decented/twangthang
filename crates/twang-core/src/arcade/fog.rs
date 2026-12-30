//! Nebula Drift. Only visibility follows the Squeeze roof.
use super::{arcade_impl, Core, Rules};
use crate::layout::BallId;
use crate::tunables::Tunables;

/// Where the fog starts.
pub const SPEED_GAIN: f32 = 1.02;

/// The Fog game.
pub struct Fog {
    edge: f32,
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
            edge: tunables.field_h + 0.18,
            core: Core::new(seed, 7, tunables),
        }
    }

    /// The height above which the field is fogged.
    pub fn fog_y(&self) -> f32 {
        self.edge
    }
}

impl Rules for Fog {
    const KIND: super::ArcadeKind = super::ArcadeKind::Fog;
    fn core(&mut self) -> &mut Core {
        &mut self.core
    }
    fn tick(&mut self, dt: f32) {
        let target = (self.core.top() + 0.18
            - super::squeeze::DROP_PER_RETURN * self.core.returns as f32
            - super::squeeze::CREEP * self.core.elapsed)
            .max(1.10);
        self.edge = (self.edge - 0.06 * dt).max(target);
    }
    fn on_return(&mut self, ball: BallId) {
        let ramp =
            self.core.sim.tunables().respawn_speed * SPEED_GAIN.powi(self.core.returns as i32);
        self.core.floor = ramp.min(super::SAFE_MAX_SPEED);
        self.core.raise_speed(ball, ramp);
    }
}

arcade_impl!(Fog {
    fn fog_y(&self) -> Option<f32> {
        Some(Fog::fog_y(self))
    }
});
