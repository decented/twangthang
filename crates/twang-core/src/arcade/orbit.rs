//! Orbit: the wells are moving.
//!
//! Two fixed-well fixtures circle the point (0.5, 1.30) at radius 0.28, opposite each
//! other, one lap per 9 s. Every 10 returns another well joins (spaced evenly, up to 4)
//! and the lap time drops 10% (down to 5 s). +1 per return.
//!
//! The wells are moved by rewriting `extras.wells` every step (this game has no rings,
//! so `set_extras` resetting ring state is harmless); the sim needs no path support.
//! A joining well buds off the last one and eases to its place, as do the others.

use super::{arcade_impl, ArcadeEvent, Core, Fixture, Rules};
use crate::layout::BallId;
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
/// Shortest lap.
pub const LAP_MIN: f32 = 5.0;
/// Returns between new wells.
pub const JOIN_EVERY: u32 = 10;
/// Most wells.
pub const MAX_WELLS: usize = 4;
/// Seconds a well takes to ease into its place when another joins.
const EASE: f32 = 0.4;

/// The Orbit game.
pub struct Orbit {
    core: Core,
    phase: f32,
    lap: f32,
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
        self.core.apply();
    }
}

impl Rules for Orbit {
    const KIND: super::ArcadeKind = super::ArcadeKind::Orbit;
    fn core(&mut self) -> &mut Core {
        &mut self.core
    }
    fn on_return(&mut self, _ball: BallId) {
        if !self.core.returns.is_multiple_of(JOIN_EVERY) {
            return;
        }
        self.lap = (self.lap * 0.9).max(LAP_MIN);
        if self.count < MAX_WELLS {
            self.offsets[self.count] = self.offsets[self.count - 1];
            self.count += 1;
            let pos = self.well_pos(self.count - 1);
            self.core.events.push(ArcadeEvent::Added {
                what: Fixture::Well,
                pos,
            });
        }
    }
    fn tick(&mut self, dt: f32) {
        self.phase = (self.phase + dt * TAU / self.lap) % TAU;
        let k = 1.0 - (-dt / EASE).exp();
        for i in 0..self.count {
            let target = i as f32 * TAU / self.count as f32;
            self.offsets[i] += (target - self.offsets[i]) * k;
        }
        self.place_wells();
    }
}

arcade_impl!(Orbit {});
