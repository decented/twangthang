//! Shared, uncapped speed. Accumulate before rounding for display.
use super::{arcade_impl, Core, Rules};
use crate::layout::BallId;
use crate::tunables::Tunables;

/// Shared return credit controls the multiplier for the whole field.
pub struct Speedball {
    core: Core,
    base: Tunables,
    units: f64,
}

impl Speedball {
    /// A new game with default tunables.
    pub fn new(seed: u64) -> Speedball {
        Speedball::with_tunables(seed, Tunables::default())
    }

    /// A new game with explicit tunables.
    pub fn with_tunables(seed: u64, tunables: Tunables) -> Speedball {
        let base = tunables.clone();
        Speedball {
            core: Core::new(seed, 4, tunables),
            base,
            units: 0.0,
        }
    }

    /// The speed a ball is set to after the current number of returns.
    pub fn target_speed(&self) -> f32 {
        self.base.respawn_speed * self.core.scale
    }
}

impl Rules for Speedball {
    const KIND: super::ArcadeKind = super::ArcadeKind::Speedball;
    fn core(&mut self) -> &mut Core {
        &mut self.core
    }
    fn on_return(&mut self, _: BallId) {
        self.units += 1.0 / self.core.population as f64;
    }
    fn tick(&mut self, _: f32) {
        let next = 1.0 + (self.units / 10.0) as f32;
        let old = self.core.scale;
        if old == next {
            return;
        }
        let sim = &mut self.core.sim;
        sim.arcade_speed(&self.base, old, next);
        self.core.scale = next;
    }
}

arcade_impl!(Speedball {});

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arcade::Arcade;
    use glam::Vec2;

    #[test]
    fn every_free_ball_scales_once_and_loss_does_not_change_power() {
        let mut g = Speedball::new(7);
        g.core.first_drop = 100.0;
        g.core.population = 3;
        for id in 1..=3 {
            g.core.sim.spawn_ball_at(
                id,
                Vec2::new(id as f32 * 0.2, 1.0),
                Vec2::Y * id as f32,
                None,
            );
            g.on_return(id);
        }
        g.tick(0.0);
        assert!((g.multiplier() - 1.1).abs() < 1e-6);
        for b in g.sim().balls() {
            assert!((b.vel.y - b.id as f32 * 1.1).abs() < 1e-5);
        }
        g.core
            .sim
            .spawn_ball_at(1, Vec2::new(0.3, 0.001), -Vec2::Y, None);
        g.step(0.02);
        assert!(!g.finished());
        assert_eq!(g.sim().balls().len(), 2);
        assert!((g.multiplier() - 1.1).abs() < 1e-6);
    }

    #[test]
    fn original_stationary_30_fps_contact_at_16_859999() {
        let mut g = Speedball::new(8);
        g.core.first_drop = 0.0;
        g.units = 105.0;
        g.tick(0.0);
        let touches = [Vec2::new(0.2, 0.12), Vec2::new(0.8, 0.12)];
        g.set_touches(&touches);
        g.step(0.1);
        g.set_touches(&touches);
        g.core
            .sim
            .spawn_ball_at(1, Vec2::new(0.5, 0.65), -Vec2::Y * 16.859999, None);
        for _ in 0..30 {
            g.step(1.0 / 30.0);
            if g.returns() > 0 || g.finished() {
                break;
            }
        }
        assert_eq!(g.returns(), 1);
        assert!(!g.finished());
        assert!(g.sim().ball(1).unwrap().vel.y > 0.0);
    }

    #[test]
    fn replay_original_stress_fixture_with_and_without_scheduled_drop() {
        use crate::arcade::ArcadeEvent;
        for delay in [0.0, 100.0] {
            let mut g = Speedball::new(8);
            g.core.first_drop = delay;
            g.units = 105.0;
            g.tick(0.0);
            let touches = [Vec2::new(0.2, 0.12), Vec2::new(0.8, 0.12)];
            g.set_touches(&touches);
            g.step(0.1);
            let mut injection = None;
            for i in 0..2500 {
                g.set_touches(&touches);
                let speed = 0.8 + 29.2 * (i % 101) as f32 / 100.0;
                g.core
                    .sim
                    .spawn_ball_at(1, Vec2::new(0.5, 0.65), -Vec2::Y * speed, None);
                let before = g.returns();
                for _ in 0..30 {
                    g.step(1.0 / 30.0);
                    if g.events()
                        .iter()
                        .any(|e| matches!(e, ArcadeEvent::Spawned { id: 1 }))
                    {
                        injection = Some((i, speed, g.elapsed()));
                    }
                    if g.returns() > before || g.finished() {
                        break;
                    }
                }
                if g.finished() {
                    eprintln!(
                        "loss at {i}, {speed}, elapsed {}, replacement {injection:?}",
                        g.elapsed()
                    );
                    assert_eq!(injection.map(|(index, _, _)| index), Some(i));
                    assert_eq!(speed, 16.859999);
                    break;
                }
                assert_eq!(g.returns(), before + 1);
                g.units = 105.0;
                g.tick(0.0);
            }
            eprintln!(
                "delay {delay}, returns {}, replacement {injection:?}, finished {}",
                g.returns(),
                g.finished()
            );
            if delay == 0.0 {
                assert!(injection.is_none());
                assert_eq!(g.returns(), 2500);
                assert!(!g.finished());
            } else {
                assert!(injection.is_some());
            }
        }
    }

    #[test]
    fn high_speed_contacts_at_both_frame_rates() {
        for fps in [30, 60] {
            for moving in [false, true] {
                for i in 0..2500 {
                    // Each shot gets a fresh field. A normal scheduled drop must
                    // never replace the injected ball in this contact test.
                    let mut g = Speedball::new(i as u64);
                    g.core.first_drop = 0.0;
                    let speed = 0.8 + 29.2 * (i % 101) as f32 / 100.0;
                    g.units = ((speed as f64 / 2.6 - 1.0) * 10.0).max(0.0);
                    g.tick(0.0);
                    g.set_touches(&[Vec2::new(0.16, 0.12), Vec2::new(0.84, 0.12)]);
                    g.step(0.1);
                    let y = if moving { 0.16 } else { 0.12 };
                    g.set_touches(&[Vec2::new(0.16, y), Vec2::new(0.84, y)]);
                    g.core
                        .sim
                        .spawn_ball_at(1, Vec2::new(0.5, 0.65), -Vec2::Y * speed, None);
                    let before = g.returns();
                    for _ in 0..fps {
                        g.step(1.0 / fps as f32);
                        if g.returns() > before || g.finished() {
                            break;
                        }
                    }
                    assert!(!g.finished(), "fps {fps} moving {moving} speed {speed}");
                    assert_eq!(g.returns(), before + 1);
                    assert!(g.sim().ball(1).is_some());
                }
            }
        }
    }

    #[test]
    fn simultaneous_returns_apply_before_the_next_physics_step() {
        let mut g = Speedball::new(1);
        g.core.first_drop = 0.0;
        g.set_touches(&[Vec2::new(0.16, 0.25), Vec2::new(0.84, 0.25)]);
        g.step(0.10);
        for (id, x) in [(1, 0.43), (2, 0.57)] {
            g.core
                .sim
                .spawn_ball_at(id, Vec2::new(x, 0.338), -Vec2::Y * 1.6, None);
        }
        g.core
            .sim
            .spawn_ball_at(3, Vec2::new(0.5, 1.5), Vec2::Y * 2.0, None);
        g.step(1.0 / 120.0);
        assert_eq!(g.returns(), 2);
        let scale = 1.0 + 0.2 / 3.0;
        assert!((g.multiplier() - scale).abs() < 1e-6);
        assert!((g.sim().ball(3).unwrap().vel.y - 2.0 * scale).abs() < 1e-5);
        assert_eq!(g.score(), 0);
    }
}
