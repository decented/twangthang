//! Manual splits only. Lose one ball and the run ends.
use super::{arcade_impl, Core, Rules};
use crate::tunables::Tunables;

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
}

arcade_impl!(Juggler {});

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arcade::{wall_points, Arcade};
    use glam::Vec2;

    #[test]
    fn first_concession_ends_even_with_spares_and_armed_shots_pay_n_minus_one() {
        for n in 1..=5 {
            let mut g = Juggler::new(3);
            g.core.first_drop = 100.0;
            for id in 1..=n {
                g.core
                    .sim
                    .spawn_ball_at(id, Vec2::new(0.5, 1.96), Vec2::Y * 2.0, None);
                g.core.armed.push(id);
            }
            g.step(0.01);
            assert_eq!(g.score(), n * (n - 1) * wall_points(2.0));
            g.core
                .sim
                .spawn_ball_at(1, Vec2::new(0.5, 0.001), -Vec2::Y, None);
            g.step(0.01);
            assert!(g.finished());
        }
    }
}
