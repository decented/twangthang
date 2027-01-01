//! `twang-core`: the pure game simulation for Twang Thang (energy-band pong/pinball).
//!
//! No IO, no async, no platform code. Each player's phone runs one [`FieldSim`]
//! at a fixed 1/120 s internal step; the session layer routes balls between fields
//! using the [`FieldEvent`]s it emits.
//!
//! * [`Tunables`] holds every gameplay constant.
//! * [`layout_for`] places the top-edge lanes (the field starts empty); [`wells_at`] and
//!   [`hole_at`] give the gravity wells and the dimension hole of any field from the
//!   match seed and the time.
//! * [`FieldSim`] is the simulation: feed it [`FieldSim::set_touches`] and
//!   [`FieldSim::step`]; read [`FieldSim::snapshot`] and [`FieldSim::band_view`].
//! * [`BotController`] plays a field through the same `set_touches` input;
//!   [`BotTuning::at_skill`] gives it a continuous skill.
//! * [`Drill`] controllers ([`CatchDrill`], [`FireDrill`], [`SnapDrill`],
//!   [`SplitDrill`], [`LanesDrill`], [`HandicapDrill`]) run the training exercises
//!   on a [`FieldSim`].
//!
//! Coordinates: x in 0..1, y in 0..2, y points up, the goal line is y=0.

#![deny(missing_docs)]

mod arcade;
mod asteroids;
mod bot;
mod drills;
mod layout;
mod obstacles;
mod sim;
mod statics;
mod tunables;

pub use asteroids::{ChipView, RockFrame, RockSource, ShardExit, MAX_FIELD_ROCKS, MAX_PLACED_ROCKS, SHARD_MAX_FLIGHT};
pub use arcade::{
    Arcade, ArcadeEvent, ArcadeKind, Bullseye, Fixture, Fog, Juggler, Orbit, Pegs, PileUp,
    Speedball, Squeeze, MAX_BALLS, PORTAL_DELAY, SAFE_MAX_SPEED, ZONE_TOP,
};
pub use bot::{BotController, BotTuning, Difficulty, MAX_SKILL};
pub use drills::{
    fire_points, CatchDrill, Drill, DrillEvent, DrillKind, FireDrill, HandicapDrill, LanesDrill,
    Medal, Medals, SnapDrill, SplitDrill, Target, CATCH_MEDALS, DRILL_SECS, FIRE_MEDALS,
    HANDICAP_SECS, LANES_MEDALS, SNAP_MEDALS, SNAP_PENALTY, SPLIT_MEDALS, TARGETS_MOVE_AT,
};
pub use glam::Vec2;
pub use layout::{
    hole_id, hole_id_n, is_hole_id, lane_index, lane_span, layout_for, layout_for_with,
    mirrored_arrival_x, split_id, split_id_n, split_id_owner, BallEntry, BallId, FieldLayout,
    HoleArrival, Mode, Planet, Slot, HOLE_ID_BIT, SPLIT_ID_BIT, SPLIT_N_MAX,
};
pub use obstacles::{
    hole_at, hole_window, hole_windows, well_windows, wells_at, Hole, HoleWindow, Well, WellWindow,
    MAX_WINDOWS, PLACEMENT_TRIES,
};
pub use sim::{
    clamp_handicap, touches_for_ends, Ball, BallSnap, BandSnap, BandState, BandView, Bumper, Exit,
    FieldEvent, FieldSim, FieldSnapshot, Grip, SnapReason, BAND_SAMPLES, GRIP_INSET_MAX,
    GRIP_LIFT_MAX, GRIP_LIFT_MIN, GRIP_STEP, HANDICAP_DEFAULT, HANDICAP_MAX, HANDICAP_MIN,
    PINCH_GAP_MIN,
};
pub use statics::{
    BumperPath, FieldExtras, FixedWell, Portal, RingPath, StaticBumper, TargetRing, MAX_RINGS,
    PORTAL_RADIUS,
};
pub use tunables::{Tunables, CATCH_MARGIN};
