//! A close pass feeds only the well it approaches.
use super::{arcade_impl, ArcadeEvent, Core, Fixture, Rules};

use crate::statics::FixedWell;
use crate::tunables::Tunables;
use glam::Vec2;
use std::f32::consts::{PI, TAU};

/// Centre of the orbit.
pub const CENTRE: Vec2 = Vec2::new(0.5, 1.30);
/// Radius of the orbit.
pub const RADIUS: f32 = 0.22;
/// Seconds per lap at the start.
pub const LAP_START: f32 = 9.0;
pub const MAX_WELLS: usize = 4;
/// Seconds a well takes to ease into its place when another joins.
const EASE: f32 = 0.4;

/// The Orbit game.
pub struct Orbit {
    core: Core,
    phase: f32,
    lap: f32,
    mass: [f32; MAX_WELLS],
    count: usize,
    /// Angle of each well from the lead well.
    offsets: [f32; MAX_WELLS],
}

impl Orbit {
    /// A new game with default tunables.
    pub fn new(seed: u64) -> Orbit {
        Orbit::with_tunables(seed, Tunables::default())
    }

    /// A new game with explicit tunables.
    pub fn with_tunables(seed: u64, tunables: Tunables) -> Orbit {
        let mut o = Orbit {
            core: Core::new(seed, 8, tunables),
            phase: 0.0,
            lap: LAP_START,
            mass: [0.0; MAX_WELLS],
            count: 1,
            offsets: [0.0, PI, 0.0, 0.0],
        };
        o.place_wells();
        o
    }

    /// Seconds per lap right now.
    pub fn lap_secs(&self) -> f32 {
        self.lap
    }

    /// How many wells are circling.
    pub fn well_count(&self) -> usize {
        self.count
    }

    fn well_pos(&self, k: usize) -> Vec2 {
        let a = self.phase + self.offsets[k];
        CENTRE + Vec2::new(a.cos(), a.sin()) * RADIUS
    }

    fn place_wells(&mut self) {
        self.core.extras.wells = (0..self.count)
            .map(|k| FixedWell {
                pos: self.well_pos(k),
            })
            .collect();
        self.core.sim.arcade.as_mut().unwrap().strengths = self.mass[..self.count]
            .iter()
            .map(|m| 0.55 + 1.15 * m)
            .collect();
        self.core.apply();
    }
}

impl Rules for Orbit {
    const KIND: super::ArcadeKind = super::ArcadeKind::Orbit;
    fn core(&mut self) -> &mut Core {
        &mut self.core
    }
    fn tick(&mut self, dt: f32) {
        for i in 0..self.count {
            let p = self.well_pos(i);
            for b in self.core.sim.balls().iter().filter(|b| !b.is_held()) {
                let weight = (1.0 - b.pos.distance(p) / 0.30).max(0.0);
                self.mass[i] = (self.mass[i] + weight * dt * b.vel.length() * 0.85).min(1.0);
            }
            if self.mass[i] >= 1.0 && self.count < MAX_WELLS {
                self.mass[i] = 0.0;
                self.offsets[self.count] = self.offsets[i] + 0.32;
                self.offsets[i] -= 0.32;
                self.count += 1;
                self.core.events.push(ArcadeEvent::Added {
                    what: Fixture::Well,
                    pos: p,
                });
            }
        }
        self.phase = (self.phase + dt * TAU / self.lap) % TAU;
        let k = 1.0 - (-dt / EASE).exp();
        for i in 0..self.count {
            let target = i as f32 * TAU / self.count as f32;
            self.offsets[i] += (target - self.offsets[i]) * k;
        }
        self.place_wells();
    }
}

arcade_impl!(Orbit { fn masses(&self)->&[f32] {&self.mass[..self.count]} });

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arcade::Arcade;

    #[test]
    fn no_clock_growth_and_only_the_near_well_splits() {
        let mut g = Orbit::new(1);
        g.core.first_drop = 1000.0;
        g.step(15.0);
        assert_eq!(g.masses(), &[0.0]);
        g.count = 2;
        g.mass[0] = 0.999;
        g.mass[1] = 0.25;
        g.place_wells();
        let at = g.well_pos(0);
        g.core.sim.spawn_ball_at(1, at, Vec2::Y, None);
        g.tick(0.01);
        assert_eq!(g.masses(), &[0.0, 0.25, 0.0]);
    }
}
