//! Distinct impacts score. Shared returns buy fixtures in order.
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
    /// Shared returns banked toward the next fixture.
    units: f64,
    cycle: usize,
    /// Centres of everything placed.
    placed: Vec<Vec2>,
}

impl PileUp {
    /// Three permanent wells sum their forces. Spread one standard well's
    /// gravity budget across the first three so the first bend is gentler.
    pub const WELL_DIVISOR: f32 = 3.0;

    /// A new game with default tunables.
    pub fn new(seed: u64) -> PileUp {
        PileUp::with_tunables(seed, Tunables::default())
    }

    /// A new game with explicit tunables.
    pub fn with_tunables(seed: u64, mut tunables: Tunables) -> PileUp {
        // Adjust only this local field. Neither the shot nor its award is scaled.
        tunables.well_gravity /= Self::WELL_DIVISOR;
        PileUp {
            core: Core::new(seed, 2, tunables),
            units: 0.0,
            cycle: 0,
            placed: Vec::new(),
        }
    }

    /// Fixtures placed so far.
    pub fn fixtures_placed(&self) -> usize {
        self.placed.len()
    }

    fn add_next(&mut self) -> bool {
        let what = [Fixture::Well, Fixture::Bumper, Fixture::Portal][self.cycle % 3];

        let top = self.core.top();
        let outside_pad = |p: Vec2| p.distance(super::EXIT_PAD) > super::EXIT_RUN + super::EXIT_MARGIN;
        let Some(pos) = self
            .core
            .place_where((0.15, 0.85), (1.24, top - 0.20), &self.placed, top, outside_pad)
            // On a crowded board use the remaining upper half before
            // deferring credit. Keep the same obstacle and ball clearances.
            .or_else(|| {
                self.core
                    .place_where((0.11, 0.89), (1.10, top - 0.11), &self.placed, top, outside_pad)
            })
        else {
            return false;
        };
        self.cycle += 1;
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
        true
    }
}

impl Rules for PileUp {
    const KIND: super::ArcadeKind = super::ArcadeKind::PileUp;
    fn core(&mut self) -> &mut Core {
        &mut self.core
    }
    fn on_return(&mut self, _ball: BallId) {
        self.units += 1.0 / self.core.population as f64;
        if self.units + 1e-12 >= ADD_EVERY as f64 && self.add_next() {
            self.units = (self.units - ADD_EVERY as f64).max(0.0);
        }
    }
    fn on_field(&mut self, ev: &crate::sim::FieldEvent) {
        if let crate::sim::FieldEvent::PortalSunk { portal, .. } = *ev {
            let pos = self.core.extras.portals[portal as usize].pos;
            self.placed.retain(|p| *p != pos);
        }
        if let crate::sim::FieldEvent::StaticBumperHit { id, bumper } = *ev {
            let pos = self.core.extras.bumpers[bumper as usize].pos;
            let speed = self.core.incoming(id, bumper);
            self.core.events.push(ArcadeEvent::RockHit { pos });
            self.core.score_points(super::wall_points(speed), pos, speed);
        }
    }
    fn tick(&mut self, _dt: f32) {
        let mut changed = false;
        for i in (0..self.core.extras.bumpers.len()).rev() {
            if self.core.sim.rock_hp(i) == 0 {
                let pos = self.core.extras.bumpers.remove(i).pos;
                self.placed.retain(|p| *p != pos);
                changed = true;
            }
        }
        if changed {
            self.core.apply();
        }
    }
}

arcade_impl!(PileUp {
    fn pending_portals(&self) -> &[(u8, f32)] {
        self.core.pending_portals()
    }
});

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arcade::{wall_points, Arcade};

    #[test]
    fn no_safe_space_banks_credit_without_skipping_a_fixture() {
        let mut g = PileUp::new(3);
        g.core.population = 1;
        for x in 1..=9 {
            for y in 10..=19 {
                g.placed.push(Vec2::new(x as f32 / 10.0, y as f32 / 10.0));
            }
        }
        g.on_return(1);
        g.on_return(1);
        assert_eq!((g.units, g.cycle), (2.0, 0));
        g.placed.clear();
        g.on_return(1);
        assert_eq!((g.units, g.cycle), (1.0, 1));
        assert_eq!(g.core.extras.wells.len(), 1);
    }

    #[test]
    fn crowded_fixtures_leave_an_exit_for_every_heading() {
        for seed in 1..=12 {
            let mut g = PileUp::new(seed);
            for _ in 0..40 {
                g.add_next();
            }
            assert!(g.placed.len() >= 6);
            for i in 0..32 {
                let dir = Vec2::from_angle(i as f32 * std::f32::consts::TAU / 32.0);
                let path = super::super::Flight::new(super::super::EXIT_PAD, dir);
                assert!(g.core.route_clear(path, super::super::EXIT_MARGIN));
            }
        }
    }

    #[test]
    fn population_change_preserves_fraction_and_fixture_order() {
        let mut g = PileUp::new(1);
        g.core.population = 3;
        for _ in 0..5 {
            g.on_return(1);
        }
        g.core.population = 2;
        g.on_return(1);
        assert_eq!(g.core.extras.wells.len(), 1);
        assert!((g.units - 1.0 / 6.0).abs() < 1e-10);
        g.core.population = 6;
        for _ in 0..11 {
            g.on_return(1);
        }
        assert_eq!(g.core.extras.bumpers.len(), 1);
        assert!(g.units.abs() < 1e-10);
    }

    #[test]
    fn a_real_fragment_can_finish_a_rock_without_awarding_an_extra_hit() {
        let mut g = PileUp::new(0);
        g.core.first_drop = 0.0;
        let at = Vec2::new(0.25, 1.25);
        g.core.extras.bumpers.push(StaticBumper::still(at, BUMPER_RADIUS));
        g.core.apply();
        g.core.sim.spawn_ball_at(1, at - Vec2::Y * 0.09, Vec2::Y * 3.2, None);
        g.step(1.0 / 120.0);
        let fan: Vec<_> = g.sim().fragments().collect();
        assert_eq!(fan.len(), 5);
        assert_eq!(g.sim().rock_bursts(), &[(at, 5, 0.0)]);
        assert_eq!(g.score(), 6);
        for (i, &(origin, v)) in fan.iter().enumerate() {
            assert_eq!(origin, at);
            assert!(fan[..i].iter().all(|&(_, other)| other != v));
        }
        let (start, velocity) = fan[0];
        let target = start + velocity.normalize() * 0.25;
        g.core.extras.bumpers.push(StaticBumper::still(target, BUMPER_RADIUS));
        g.core.apply();
        g.core.sim.spawn_ball_at(2, target - Vec2::Y * 0.09, Vec2::Y * 2.4, None);
        g.step(1.0 / 120.0);
        assert_eq!(g.sim().rock_hp(0), 1);
        assert_eq!(g.score(), 6 + 4);
        // The second direct hit advanced the fan one tick. Work out from each
        // launch velocity the tick it is spent on: at the rock, or at an edge.
        let t = g.sim().tunables().clone();
        let h = t.sim_step;
        let spent: Vec<_> = fan.iter().enumerate().map(|(i, &(_, v))| {
            let side = if v.x < 0.0 { at.x / -v.x } else { (t.field_w - at.x) / v.x };
            let roof = (t.field_h - at.y) / v.y;
            let rock = (0.25 - BUMPER_RADIUS - 0.009) / v.length();
            ((if i == 0 { rock } else { side.min(roof) }) / h).ceil() as usize
        }).collect();
        // Nothing but the first passes near the rock on its way out.
        for &(_, v) in &fan[1..] {
            let d = v.normalize();
            let along = (target - at).dot(d).max(0.0);
            assert!((target - at - d * along).length() > BUMPER_RADIUS + 0.01);
        }
        // Watch one end at the rock and one at the left edge, before the first
        // ball comes down and ends the run.
        assert!(fan[4].1.x < 0.0);
        let last = spent[0].max(spent[4]) + 2;
        assert!(last < 50);
        for tick in 1..=last {
            if tick > 1 {
                g.step(h);
                assert!(!g.events().iter().any(|e| matches!(e, ArcadeEvent::Scored { .. } | ArcadeEvent::RockHit { .. })),
                    "unexpected award at tick {tick}");
            }
            assert_eq!(g.score(), 10, "tick {tick}");
            if tick < spent[0] {
                assert_eq!(g.sim().extras().bumpers.len(), 1);
                assert_eq!(g.sim().rock_hp(0), 1);
            } else {
                assert!(g.sim().extras().bumpers.is_empty());
                if tick == spent[0] {
                    let burst = g.sim().rock_bursts().last().unwrap();
                    assert!(burst.0.distance(target) < 1e-6);
                    assert_eq!(burst.1, 0);
                }
            }

            // Track every survivor by launch velocity.
            let live: Vec<_> = g.sim().fragments().collect();
            for (i, &(origin, v)) in fan.iter().enumerate() {
                let actual = live.iter().find(|&&(_, velocity)| velocity == v);
                assert_eq!(actual.is_some(), tick < spent[i], "chip {i}, tick {tick}");
                if let Some(&(pos, _)) = actual {
                    assert!(pos.distance(origin + v * (tick as f32 * h)) < 1e-4, "chip {i}, tick {tick}");
                }
            }
            assert_eq!(live.len(), spent.iter().filter(|&&n| tick < n).count(), "tick {tick}");
        }
    }

    #[test]
    fn tight_roof_ricochet_only_pays_for_live_surfaces() {
        for (y, speed, steps, expected) in [(1.86, 3.2, 6, 12), (1.86, 4.8, 6, 10), (1.872, 1.6, 5, 10)] {
            let mut g = PileUp::new(4);
            g.core.first_drop = 0.0;
            let pos = Vec2::new(0.25, y);
            g.core.extras.bumpers.push(StaticBumper::still(pos, 0.05));
            g.placed.push(pos);
            g.core.apply();
            g.core.sim.spawn_ball_at(1, Vec2::new(0.25, if speed > 2.0 { 1.955 } else { 1.960 }), -Vec2::Y * speed, None);
            for _ in 0..steps { g.step(1.0 / 120.0); }
            // Lethal first hit removes the third surface: the ball comes back to
            // the roof, or goes on down through the rock with more to spare. The
            // slowest case reaches the roof and separates even though the
            // endpoint does not.
            assert_eq!(g.score(), expected, "{y} {speed} {}", g.sim().rock_hp(0));
            if speed > 2.0 {
                assert!(g.placed.is_empty());
            } else {
                assert_eq!(g.sim().rock_hp(0), 0);
            }
        }
    }

    #[test]
    fn ricochet_uses_arrival_speed_and_contacts_must_separate() {
        // Broken with a little to spare the ball comes back to the roof, with
        // more it goes on down.
        for (speed, points, later) in [(3.2, 6, 12), (4.8, 10, 10)] {
            let mut g = PileUp::new(4);
            g.core.first_drop = 100.0;
            let p = Vec2::new(0.5, 1.6);
            g.core
                .extras
                .bumpers
                .push(StaticBumper::still(p, BUMPER_RADIUS));
            g.core.apply();
            g.core
                .sim
                .spawn_ball_at(1, Vec2::new(0.5, 1.7), -Vec2::Y * speed, None);
            g.step(0.01);
            assert_eq!(wall_points(speed), points);
            assert_eq!(g.score(), points);
            assert!(g.core.extras.bumpers.is_empty());
            assert_eq!(g.sim().fragments().count(), 5);
            g.step(0.35);
            assert_eq!(g.score(), later);
            assert_eq!(g.returns(), 0);
        }
    }
}
