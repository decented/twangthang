//! Speedball: every return is faster.
//!
//! After each return the returned ball's speed is set to `base * 1.045^returns`
//! (base = `respawn_speed`), keeping its heading, capped at [`SAFE_MAX_SPEED`](super::SAFE_MAX_SPEED).

use super::{arcade_impl, Core, Rules};
use crate::layout::BallId;
use crate::tunables::Tunables;

/// Speed growth per return.
pub const GROWTH: f32 = 1.045;

/// The Speedball game.
pub struct Speedball {
    core: Core,
    base: f32,
}

impl Speedball {
    /// A new game with default tunables.
    pub fn new(seed: u64) -> Speedball {
        Speedball::with_tunables(seed, Tunables::default())
    }

    /// A new game with explicit tunables.
    pub fn with_tunables(seed: u64, tunables: Tunables) -> Speedball {
        let base = tunables.respawn_speed;
        Speedball {
            core: Core::new(seed, 4, tunables),
            base,
        }
    }

    /// The speed a ball is set to after the current number of returns.
    pub fn target_speed(&self) -> f32 {
        self.base * GROWTH.powi(self.core.returns as i32)
    }
}

impl Rules for Speedball {
    const KIND: super::ArcadeKind = super::ArcadeKind::Speedball;
    fn core(&mut self) -> &mut Core {
        &mut self.core
    }
    fn on_return(&mut self, ball: BallId) {
        let s = self.target_speed();
        self.core.set_speed(ball, s);
    }
}

arcade_impl!(Speedball {});
