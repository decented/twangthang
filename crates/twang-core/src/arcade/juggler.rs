//! Juggler: another ball every 6 returns (up to [`MAX_BALLS`](super::MAX_BALLS)). +1 per return.

use super::{arcade_impl, Core, Rules};
use crate::tunables::Tunables;

/// Returns between new balls.
pub const BALL_EVERY: u32 = 6;

/// The Juggler game.
pub struct Juggler {
    core: Core,
}

impl Juggler {
    /// A new game with default tunables.
    pub fn new(seed: u64) -> Juggler {
        Juggler::with_tunables(seed, Tunables::default())
    }

    /// A new game with explicit tunables.
    pub fn with_tunables(seed: u64, tunables: Tunables) -> Juggler {
        Juggler {
            core: Core::new(seed, 3, tunables),
        }
    }
}

impl Rules for Juggler {
    const KIND: super::ArcadeKind = super::ArcadeKind::Juggler;
    fn core(&mut self) -> &mut Core {
        &mut self.core
    }
    fn on_return(&mut self, _ball: crate::layout::BallId) {
        if self.core.returns.is_multiple_of(BALL_EVERY) {
            self.core.drop_ball();
        }
    }
}

arcade_impl!(Juggler {});
