//! Level-defined fixtures of a single field: static bumpers, target rings and fixed
//! gravity wells (Climb levels). They are set on a [`FieldSim`](crate::FieldSim) with
//! [`FieldSim::set_extras`](crate::FieldSim::set_extras); a field without them plays
//! exactly as before. Nothing here is sent over the wire: each phone sets the same
//! list on its own field.

use crate::tunables::Tunables;
use glam::Vec2;
use serde::{Deserialize, Serialize};
use std::f32::consts::TAU;

/// Most target rings a field can hold (a ball remembers which it is inside in a `u32`).
pub const MAX_RINGS: usize = 32;

/// A bumper that is always there. It reflects balls exactly as a ghost's bumper does
/// (same bounce, same gain) but belongs to nobody and never expires.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct StaticBumper {
    /// Centre.
    pub pos: Vec2,
    /// Body radius (a ghost's bumper is `Tunables::bumper_radius`).
    pub radius: f32,
}

/// How a target ring moves.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum RingPath {
    /// It stays where it is.
    Still,
    /// Back and forth along the straight line from the ring's `pos` to `to`, smoothly,
    /// one full there-and-back every `period` seconds (it starts at `pos`).
    Line {
        /// The far end of the line.
        to: Vec2,
        /// Seconds for a there-and-back.
        period: f32,
    },
    /// Round a circle of `radius` that passes through the ring's `pos` at time 0 and
    /// has its centre `radius` to the left of it, one lap every `period` seconds.
    Circle {
        /// Radius of the path.
        radius: f32,
        /// Seconds per lap.
        period: f32,
    },
}

/// A target ring: a sensor circle. A free ball whose path enters it fires one
/// [`FieldEvent::TargetHit`](crate::FieldEvent::TargetHit); it does not touch the ball.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TargetRing {
    /// Identifies the ring in events (unique within a field).
    pub id: u8,
    /// Centre at time 0 (the start of its path).
    pub pos: Vec2,
    /// Sensor radius.
    pub radius: f32,
    /// How it moves.
    pub path: RingPath,
}

impl TargetRing {
    /// A ring that stays put.
    pub fn still(id: u8, pos: Vec2, radius: f32) -> TargetRing {
        TargetRing { id, pos, radius, path: RingPath::Still }
    }

    /// Where the ring is at field time `time` (seconds): a pure function of the time,
    /// so every phone and every frame agrees.
    pub fn pos_at(&self, time: f64) -> Vec2 {
        match self.path {
            RingPath::Still => self.pos,
            RingPath::Line { to, period } => {
                if period <= 0.0 {
                    return self.pos;
                }
                let phase = (time / period as f64).fract() as f32;
                // 0 -> 1 -> 0 smoothly.
                let u = 0.5 - 0.5 * (phase * TAU).cos();
                self.pos.lerp(to, u)
            }
            RingPath::Circle { radius, period } => {
                if period <= 0.0 {
                    return self.pos;
                }
                let phase = (time / period as f64).fract() as f32;
                let a = phase * TAU;
                let centre = self.pos + Vec2::new(-radius, 0.0);
                centre + Vec2::new(a.cos(), a.sin()) * radius
            }
        }
    }
}

/// A gravity well that never goes away: it pulls like a scheduled well at full fade.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct FixedWell {
    /// Centre.
    pub pos: Vec2,
}

/// Radius of a [`Portal`] unless set otherwise.
pub const PORTAL_RADIUS: f32 = 0.06;

fn portal_radius() -> f32 {
    PORTAL_RADIUS
}

/// A portal (Arcade): a free ball whose path enters it is removed and the sim emits
/// [`FieldEvent::PortalSunk`](crate::FieldEvent::PortalSunk). The controller decides
/// what comes out and when (see [`FieldSim::spawn_from_portal`](crate::FieldSim::spawn_from_portal)).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Portal {
    /// Centre.
    pub pos: Vec2,
    /// Sink radius (default [`PORTAL_RADIUS`]).
    #[serde(default = "portal_radius")]
    pub radius: f32,
}

impl Portal {
    /// A portal at `pos` with the default radius.
    pub fn new(pos: Vec2) -> Portal {
        Portal { pos, radius: PORTAL_RADIUS }
    }
}

/// Everything a level adds to a field.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FieldExtras {
    /// Static bumpers.
    pub bumpers: Vec<StaticBumper>,
    /// Target rings (at most [`MAX_RINGS`]).
    pub rings: Vec<TargetRing>,
    /// Fixed gravity wells.
    pub wells: Vec<FixedWell>,
    /// Switch the match's come-and-go wells off on this field (a level without wells).
    pub no_schedule: bool,
    /// Arcade: replaces the field's height as the top wall of a field with no lanes
    /// (the roof can come down). `None` keeps the top at `field_h`.
    #[serde(default)]
    pub ceiling: Option<f32>,
    /// Arcade: portals.
    #[serde(default)]
    pub portals: Vec<Portal>,
    /// A ball that comes in stays until this field's band has touched it: if a bumper sends
    /// it back up first, it comes off the top edge instead of leaving. Without this a row of
    /// bumpers plays the match on its own. Local levels only, and never serialised, so the
    /// checkpoint format of a multiplayer field is the same with and without it.
    #[serde(skip)]
    pub must_touch: bool,
}

impl FieldExtras {
    /// True when there is nothing to add.
    pub fn is_empty(&self) -> bool {
        self.bumpers.is_empty() && self.rings.is_empty() && self.wells.is_empty() && !self.no_schedule
            && self.ceiling.is_none() && self.portals.is_empty() && !self.must_touch
    }

    /// Radius inside which a fixed well bends a ball: the tunables' radius for this many wells.
    pub(crate) fn influence(&self, t: &Tunables) -> f32 {
        t.influence_for(self.wells.len())
    }
}
