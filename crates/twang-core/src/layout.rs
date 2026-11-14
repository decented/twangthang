//! Field layouts: the lanes along the top edge, where planets sit (derived
//! deterministically from the match seed), plus ball entry helpers.

use crate::tunables::Tunables;
use crate::obstacles::{hole_at, wells_at, Hole, Well};
use glam::Vec2;
use rand::SeedableRng;
use rand_pcg::Pcg64Mcg;
use serde::{Deserialize, Serialize};

/// Player slot (0..=7).
pub type Slot = u8;
/// Match-wide ball identifier (assigned by the host).
pub type BallId = u32;

/// Set in every id minted by a splitting field; host ids stay below it.
pub const SPLIT_ID_BIT: BallId = 0x8000_0000;

/// The largest split counter `n` an id can hold (23 bits). A field stops
/// splitting when its counter reaches it, so `n` never wraps.
pub const SPLIT_N_MAX: u32 = 0x7F_FFFF;

/// The id a field owned by `slot` gives its `n`th split-off ball:
/// `SPLIT_ID_BIT | slot << 23 | n` (`n` is masked to 23 bits).
pub fn split_id(slot: Slot, n: u32) -> BallId {
    SPLIT_ID_BIT | (slot as u32) << 23 | (n & SPLIT_N_MAX)
}

/// The split counter `n` inside a split id (the low 23 bits).
pub fn split_id_n(id: BallId) -> u32 {
    id & SPLIT_N_MAX
}

/// The slot whose field minted `id`, or `None` for a host-issued id.
pub fn split_id_owner(id: BallId) -> Option<Slot> {
    (id & SPLIT_ID_BIT != 0).then_some(((id >> 23) & 0xFF) as Slot)
}

/// The first host-minted id of a dimension-hole copy: `HOLE_ID_BIT | n`. Bit 30
/// is clear in every host spawn id (the host stops spawning long before 2^30)
/// and bit 31 is clear (a split id has it set), so the three id spaces never meet.
pub const HOLE_ID_BIT: BallId = 0x4000_0000;

/// The id of the host's `n`th dimension-hole copy (`n` is masked to 30 bits).
pub fn hole_id(n: u32) -> BallId {
    HOLE_ID_BIT | (n & (HOLE_ID_BIT - 1))
}

/// True for an id in the hole-copy space (host-minted, not a split id).
pub fn is_hole_id(id: BallId) -> bool {
    id & SPLIT_ID_BIT == 0 && id & HOLE_ID_BIT != 0
}

/// The counter `n` inside a hole-copy id.
pub fn hole_id_n(id: BallId) -> u32 {
    id & (HOLE_ID_BIT - 1)
}

/// Game mode: how many players the match has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    /// Two players; the top edge is one lane into the opponent's field. The higher
    /// slot's wells are x-mirrored so the two fields line up.
    Duel,
    /// Three to eight players; the top edge is split into one lane per living
    /// opponent.
    Party,
}

/// A fixed, bend-only planet: a hook for tests and exercises. Matches have none
/// (their obstacles are [`Well`]s and the dimension hole, which come and go).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Planet {
    /// Centre in field coordinates.
    pub pos: Vec2,
    /// Body radius (for drawing).
    pub radius: f32,
    /// Radius inside which the planet bends a ball's path.
    pub influence_radius: f32,
}

/// Static decoration/physics objects of one player's field, plus its lanes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FieldLayout {
    /// Game mode.
    pub mode: Mode,
    /// The lanes along the top edge, left to right: the living opponents this
    /// field can send to, in the order of the session's `opponents()`. Empty when
    /// there is nobody to send to (solo drills): the top edge is then a wall.
    /// Updated with [`FieldSim::set_lanes`](crate::FieldSim::set_lanes) when a player
    /// is eliminated (the lanes re-divide).
    pub lanes: Vec<Slot>,
    /// Permanent bend-only planets: a test hook, empty in matches and drills.
    pub planets: Vec<Planet>,
    /// The match seed (drives the well and hole schedules).
    pub seed: u64,
    /// True for the higher slot's field in a Duel: its wells are x-mirrored so the
    /// two fields line up end to end. The hole is never mirrored.
    #[serde(default)]
    pub mirror_wells: bool,
    /// Whether the well and hole schedules run on this field. True for the layouts
    /// of [`layout_for`] (a match); false for [`FieldLayout::new`] (training drills,
    /// the tutorial and tests keep their own empty layouts).
    #[serde(default)]
    pub obstacles: bool,
}

impl FieldLayout {
    /// A layout with these lanes, no planets, seed 0 and no wells or hole (set
    /// [`obstacles`](Self::obstacles) for those).
    pub fn new(mode: Mode, lanes: Vec<Slot>) -> Self {
        Self { mode, lanes, planets: Vec::new(), seed: 0, mirror_wells: false, obstacles: false }
    }

    /// The lane whose span (of `field_w`) contains `x`, as `(index, slot)`; `None`
    /// when there are no lanes.
    pub fn lane_at(&self, x: f32, field_w: f32) -> Option<(usize, Slot)> {
        let n = self.lanes.len();
        (n > 0).then(|| {
            let i = lane_index(x, n, field_w);
            (i, self.lanes[i])
        })
    }

    /// The x span of lane `index` out of `self.lanes.len()`.
    pub fn lane_span(&self, index: usize, field_w: f32) -> (f32, f32) {
        lane_span(index, self.lanes.len(), field_w)
    }

    /// The gravity wells showing at field time `time` (fading ones included, see
    /// [`Well::fade`]). None for a layout without obstacles (drills) or with nobody to send to. Pure:
    /// every phone gets the same answer.
    pub fn wells_at(&self, time: f64, t: &Tunables) -> Vec<Well> {
        if !self.obstacles || self.lanes.is_empty() {
            return Vec::new();
        }
        wells_at(self.seed, self.mirror_wells, time, t)
    }

    /// The dimension hole showing at field time `time`, if any (same place and
    /// moment on every field). None as for [`wells_at`](Self::wells_at).
    pub fn hole_at(&self, time: f64, t: &Tunables) -> Option<Hole> {
        if !self.obstacles || self.lanes.is_empty() {
            return None;
        }
        hole_at(self.seed, time, t)
    }
}

/// Index of the lane containing `x` when `count` equal lanes split `0..field_w`
/// (clamped, so the far edge belongs to the last lane). `count` must be non-zero.
pub fn lane_index(x: f32, count: usize, field_w: f32) -> usize {
    let n = count.max(1);
    let f = (x / field_w * n as f32).floor();
    if f.is_nan() {
        0
    } else {
        (f.max(0.0) as usize).min(n - 1)
    }
}

/// The x span of lane `index` of `count` equal lanes over `0..field_w`.
pub fn lane_span(index: usize, count: usize, field_w: f32) -> (f32, f32) {
    let n = count.max(1) as f32;
    (index as f32 / n * field_w, (index + 1) as f32 / n * field_w)
}

/// Where a ball that left through the top edge at `exit_x` arrives on the
/// receiver's top edge, mirrored within the sender's lane.
/// `sender_lane` is `(index, count)` of the lane the ball left by on the sender's
/// screen; `recv_lane` the lane that sender has on the receiver's screen. With one
/// lane each (Duel) this is `field_w - exit_x`.
pub fn mirrored_arrival_x(
    exit_x: f32,
    sender_lane: (usize, usize),
    recv_lane: (usize, usize),
    field_w: f32,
) -> f32 {
    let (lo, hi) = lane_span(sender_lane.0, sender_lane.1, field_w);
    let f = if hi > lo { ((exit_x - lo) / (hi - lo)).clamp(0.0, 1.0) } else { 0.5 };
    let (rlo, rhi) = lane_span(recv_lane.0, recv_lane.1, field_w);
    rlo + (1.0 - f) * (rhi - rlo)
}

fn splitmix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Build a seeded PCG generator from a seed and a salt.
pub(crate) fn rng_from(seed: u64, salt: u64) -> Pcg64Mcg {
    Pcg64Mcg::seed_from_u64(splitmix(seed ^ splitmix(salt)))
}

/// Layout for `my_slot`'s field using default [`Tunables`]. See [`layout_for_with`].
pub fn layout_for(mode: Mode, my_slot: Slot, lanes: &[Slot], seed: u64) -> FieldLayout {
    layout_for_with(mode, my_slot, lanes, seed, &Tunables::default())
}

/// Deterministic layout for `my_slot`'s field at the start of a match: an empty
/// field. `lanes` are the field's opponents in lane order (the session's
/// `opponents()`; this crate does not decide who may send to whom).
///
/// Wells and the dimension hole follow [`wells_at`] and [`hole_at`]. In a Duel the
/// two players get x-mirrored wells (the lower slot is the unmirrored one) so the
/// fields line up end to end.
pub fn layout_for_with(mode: Mode, my_slot: Slot, lanes: &[Slot], seed: u64, _t: &Tunables) -> FieldLayout {
    let mut layout = FieldLayout::new(mode, lanes.to_vec());
    layout.seed = seed;
    layout.obstacles = true;
    layout.mirror_wells = mode == Mode::Duel && lanes.iter().any(|&s| s < my_slot);
    layout
}

/// Where a ball that comes out of a dimension hole appears: the hole's window
/// and its y (the entry's `x` is the hole's x).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct HoleArrival {
    /// The window of the hole schedule it came out of (see
    /// [`HoleWindow::index`](crate::HoleWindow::index)). The ball cannot be sunk by
    /// that window's hole until it has left the sink radius.
    pub window: u32,
    /// Entry y (the hole's centre).
    pub y: f32,
}

/// How a ball enters a field (host-decided): at `y = field_h - ball_radius`, moving
/// down, or out of the dimension hole (`hole`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct BallEntry {
    /// Ball id.
    pub id: BallId,
    /// Entry x (the hole's x for a hole arrival).
    pub x: f32,
    /// Incoming velocity. Its vertical sign is forced downward and its heading is
    /// clamped to within the configured angle of vertical; speed is kept.
    pub velocity: Vec2,
    /// Power-shot flag, kept across the hand-off.
    pub power: bool,
    /// Last player whose band or placed bumper touched the ball.
    pub last_hitter: Option<Slot>,
    /// Family: the id of the host-spawned ball this one descends from by splits.
    /// Every constructor here sets `family = id`; use [`BallEntry::with_family`] to
    /// carry the family of a ball across a hand-off.
    pub family: BallId,
    /// `Some` when the ball comes out of a dimension hole at `(x, hole.y)` instead
    /// of the top edge; `None` for a lane arrival or a drop-in.
    pub hole: Option<HoleArrival>,
}

impl BallEntry {
    /// The same entry with its family replaced (hand-offs keep the family).
    pub fn with_family(mut self, family: BallId) -> Self {
        self.family = family;
        self
    }

    /// Duel entry: the ball arrives at `x = field_w - exit_x`, with the exit
    /// velocity rotated 180 degrees (the opponent faces the other way), so the
    /// incoming angle off vertical is kept.
    pub fn duel(
        id: BallId,
        exit_x: f32,
        exit_velocity: Vec2,
        power: bool,
        last_hitter: Option<Slot>,
        t: &Tunables,
    ) -> Self {
        Self::arriving(id, t.field_w - exit_x, exit_velocity, power, last_hitter)
    }

    /// Entry through a lane: the ball arrives at `x` on the
    /// receiver's top edge (see [`mirrored_arrival_x`]), with the exit velocity
    /// rotated 180 degrees (the receiver faces the other way).
    pub fn arriving(
        id: BallId,
        x: f32,
        exit_velocity: Vec2,
        power: bool,
        last_hitter: Option<Slot>,
    ) -> Self {
        Self { id, x, velocity: -exit_velocity, power, last_hitter, family: id, hole: None }
    }

    /// A fresh drop-in at `speed`, heading `angle` radians off straight down
    /// (positive leans toward +x). Used for spawns and respawns.
    pub fn drop_in(id: BallId, x: f32, angle: f32, speed: f32) -> Self {
        Self {
            id,
            x,
            velocity: Vec2::new(angle.sin(), -angle.cos()) * speed,
            power: false,
            last_hitter: None,
            family: id,
            hole: None,
        }
    }

    /// A copy coming out of dimension hole `window` at `pos`.
    /// It moves at the sunk ball's speed, clamped to the arrival range
    /// (`min_ball_speed..=max_arrival_speed()`, the charged fire speed), keeps the horizontal part of its heading
    /// (`exit_velocity.x` is **not** flipped) and points down; the sim clamps the
    /// heading like any arrival. `exit_velocity` is the sunk ball's velocity on the
    /// sender's field.
    pub fn from_hole(
        id: BallId,
        window: u32,
        pos: Vec2,
        exit_velocity: Vec2,
        power: bool,
        last_hitter: Option<Slot>,
        t: &Tunables,
    ) -> Self {
        let raw = exit_velocity.length();
        let speed = if raw.is_finite() && raw > 1.0e-6 {
            raw.max(t.min_ball_speed).min(t.max_arrival_speed())
        } else {
            t.respawn_speed
        };
        let dir = if raw.is_finite() && raw > 1.0e-6 {
            Vec2::new(exit_velocity.x, -exit_velocity.y.abs()) / raw
        } else {
            Vec2::NEG_Y
        };
        Self {
            id,
            x: pos.x,
            velocity: dir * speed,
            power,
            last_hitter,
            family: id,
            hole: Some(HoleArrival { window, y: pos.y }),
        }
    }
}
