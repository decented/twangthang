//! The per-player field simulation: ball physics, the energy band, walls, the
//! top-edge lanes, gravity wells, the dimension hole, planets and bumpers. Pure and deterministic: no IO,
//! no clocks; the only randomness is a small PRNG seeded from the match seed and
//! the owner (split speeds and angles).

use crate::asteroids::Knock;
use crate::layout::{rng_from, split_id, BallEntry, BallId, FieldLayout, Slot, SPLIT_N_MAX};
use crate::obstacles::{Hole, Well};
use crate::statics::{FieldExtras, MAX_RINGS};
use crate::tunables::Tunables;
use glam::Vec2;
use rand::Rng;
use rand_pcg::Pcg64Mcg;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::f32::consts::FRAC_PI_2;

/// Separation left between a ball and a surface after contact resolution.
const CONTACT_EPS: f32 = 1.0e-4;
/// Lengths below this are treated as zero.
const LEN_EPS: f32 = 1.0e-6;
/// Maximum band collisions resolved for one ball in one sub-step.
const MAX_COLLISIONS: usize = 4;
/// A ball has separated from the band it last touched once its centre is this many
/// ball radii from the band: just clear of it (a gap of a tenth of a radius, well past
/// the contact epsilon); until then the band only carries it.
const SEPARATED_RADII: f32 = 1.1;
/// Number of points in [`BandView::points`].
pub const BAND_SAMPLES: usize = 25;
/// Warning levels at or below this are noise (f32/f64 rounding at the start of a ramp)
/// and raise no `NearSnap` event.
const NEAR_SNAP_EVENT_MIN: f32 = 1.0e-3;
/// Slack when converting the step accumulator to a whole number of sub-steps.
const ACC_EPS: f64 = 1.0e-4;
/// Degrees between neighbouring balls of one release.
const FAN_DEG: f32 = 20.0;
/// Room left between balls side by side on the band and at their launch.
const ROW_GAP: f32 = 0.002;
/// Time constant (seconds) with which held balls slide to their places side by side.
const ROW_EASE: f32 = 0.05;
/// For this long after a release (in the balls' own time) its balls pass through each other, so
/// one coming back off a side wall is not swallowed by its neighbour.
const VOLLEY_SECS: f32 = 0.6;

/// A ball exiting a field.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Exit {
    /// Through the top edge, in the lane that belongs to `slot` (an opponent).
    Lane {
        /// The opponent the lane leads to.
        slot: Slot,
        /// x where the ball crossed the top edge.
        x: f32,
        /// Which lane that was, counting from the left (`< count`) on the
        /// sender's screen. With `count` it fixes where in the lane `x` is, even
        /// if the host has since divided the edge differently.
        index: u8,
        /// How many lanes the sender's top edge was divided into.
        count: u8,
    },
    /// Sunk into the dimension hole: it comes out of every living opponent's hole.
    Dimension {
        /// The hole's window in the schedule (see [`HoleWindow::index`](crate::HoleWindow::index)).
        window: u32,
    },
}

/// Something that happened during [`FieldSim::step`]; used by the session layer
/// (hand-offs, goals) and by the app (sound, haptics, particles).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum FieldEvent {
    /// A taut band bounced a ball.
    BandBounce {
        /// Ball id.
        id: BallId,
        /// Speed after the bounce.
        speed: f32,
        /// Contact position.
        pos: Vec2,
        /// The ball's speed just before the bounce.
        speed_in: f32,
        /// Distance between the band ends at contact.
        width: f32,
        /// The band's own velocity along the face normal at contact (positive: moving
        /// upfield, into the ball). `swing_factor` times this is what it added.
        swing: f32,
    },
    /// A slack band caught a ball, or a ball joined the ones a band was already holding.
    Caught {
        /// Ball id.
        id: BallId,
        /// Target sag depth for this catch (a ball that joins takes the depth of the others).
        sag: f32,
        /// Where the ball touched the band.
        pos: Vec2,
        /// The ball's speed just before the catch.
        speed_in: f32,
    },
    /// A caught ball was fired by widening the band. One event for each ball held, left to right.
    Fired {
        /// Ball id.
        id: BallId,
        /// True when the launch speed reached the power threshold.
        power: bool,
        /// Launch speed.
        speed: f32,
        /// Widen rate (units/s) that produced the launch.
        widen_rate: f32,
        /// Hold charge (0..1) at the launch.
        charge: f32,
    },
    /// The band snapped while holding a ball (whatever the reason, see
    /// [`FieldEvent::BandSnapped`]); the ball was released. One event for each ball held, none
    /// for a stretch snap with no ball held.
    Snapped {
        /// Ball id.
        id: BallId,
    },
    /// The band snapped, with or without a ball held. Emitted for every snap, alongside
    /// [`FieldEvent::Snapped`] when a ball was released.
    BandSnapped {
        /// Why it snapped.
        reason: SnapReason,
        /// The ball that was released, if one was held (the one held longest, if several were).
        ball: Option<BallId>,
    },
    /// Never emitted any more (a held ball used to fade through the band; now a ball
    /// held too long snaps the band, see [`SnapReason::Held`]). Kept so that matches on
    /// it still compile.
    Faded {
        /// Ball id.
        id: BallId,
    },
    /// A caught ball was dropped because a touch lifted.
    Dropped {
        /// Ball id.
        id: BallId,
    },
    /// Widen rate is in the warning zone; emitted at most once per `step` call.
    NearSnap {
        /// Warning level 0..1.
        level: f32,
    },
    /// A ball hit a side wall (or the top wall, when there are no lanes).
    WallBounce {
        /// Ball id.
        id: BallId,
        /// Contact position.
        pos: Vec2,
    },
    /// A ball entered a planet's influence.
    PlanetBend {
        /// Ball id.
        id: BallId,
    },
    /// A ball entered a gravity well's influence.
    WellBend {
        /// Ball id.
        id: BallId,
    },
    /// A ball moving upfield entered the dimension hole's influence.
    HoleBend {
        /// Ball id.
        id: BallId,
    },
    /// A ghost's bumper reflected a ball.
    BumperHit {
        /// Ball id.
        id: BallId,
        /// Ghost that placed the bumper.
        by: Slot,
    },
    /// A level's static bumper reflected a ball (the index is into
    /// [`FieldExtras::bumpers`]).
    StaticBumperHit {
        /// Ball id.
        id: BallId,
        /// Which bumper.
        bumper: u8,
    },
    /// A free ball's path entered a target ring (once per pass: it fires again only
    /// after the ball has left the ring).
    TargetHit {
        /// The ring's id ([`TargetRing::id`](crate::TargetRing::id)).
        id: u8,
        /// The ball that went through.
        ball: BallId,
    },
    /// A placed rock broke.
    BumperBroken {
        /// Player who placed it.
        by: Slot,
        /// Its [`Bumper::serial`].
        serial: u32,
    },
    /// A ball left this field (lane or dimension hole). It is removed from the sim.
    BallExited {
        /// Ball id.
        id: BallId,
        /// How it left.
        via: Exit,
        /// Velocity at exit.
        velocity: Vec2,
        /// Power-shot flag.
        power: bool,
        /// Last player whose band or placed bumper touched it.
        last_hitter: Option<Slot>,
        /// Family of the ball (kept across the hand-off).
        family: BallId,
    },
    /// A ball hit an overcharged band and split in two.
    Split {
        /// The ball that was hit (keeps its id).
        parent: BallId,
        /// The new ball (a freshly minted split id).
        child: BallId,
        /// Family of both.
        family: BallId,
        /// Hit position.
        pos: Vec2,
    },
    /// Two free balls of one family touched while closing and merged.
    Fused {
        /// The surviving ball (the lower id).
        kept: BallId,
        /// The ball that was removed.
        gone: BallId,
        /// Where the fused ball sits (the midpoint).
        pos: Vec2,
    },
    /// The band's overcharge started (`on`) or ended. Edge-triggered.
    Overcharged {
        /// True when it starts, false when it ends.
        on: bool,
    },
    /// A free ball's path entered a portal (Arcade). It is removed from the sim.
    PortalSunk {
        /// Index into [`FieldExtras::portals`].
        portal: u8,
        /// The ball that went in.
        ball: BallId,
        /// Its speed.
        speed: f32,
    },
    /// A ball crossed the goal line. It is removed from the sim.
    GoalConceded {
        /// Ball id.
        id: BallId,
        /// Last player whose band or placed bumper touched it (the scorer, unless it is the owner).
        last_hitter: Option<Slot>,
    },
}

/// Why the band snapped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SnapReason {
    /// Widened faster than `snap_rate` while holding a ball.
    Rate,
    /// A ball was held for `hold_snap` seconds.
    Held,
    /// The thumbs asked for `max_width` or more.
    Stretched,
}

/// State of the energy band.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BandState {
    /// No band (fewer than two touches, no cooldown running).
    None,
    /// A touch lifted recently; the band cannot reform yet.
    Cooldown,
    /// Band below `Tunables::catch_width`: sagging, catches balls.
    Slack,
    /// Band any wider than that: straight, bounces balls.
    Taut,
    /// Slack and currently holding a caught ball.
    Holding,
    /// The band snapped and is offline: for `snap_cooldown`, and after a stretch snap
    /// until the requested width has also dropped below `snap_rearm` of `max_width`
    /// (then [`BandView::cooldown_frac`] stays 0).
    Snapped,
    /// Active, not holding, and overcharged: never catches, splits balls.
    Overcharged,
}

/// A ball in play on a field.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Ball {
    /// Match-wide id.
    pub id: BallId,
    /// Centre position.
    pub pos: Vec2,
    /// Velocity (field units per second).
    pub vel: Vec2,
    /// Power-shot flag (set by a fast fire, cleared by a band hit).
    pub power: bool,
    /// Last player whose band or placed bumper touched the ball.
    pub last_hitter: Option<Slot>,
    /// Family: the id of the host-spawned ball this one descends from by splits.
    pub family: BallId,
    caught: Option<Caught>,
    in_well: bool,
    in_hole: bool,
    in_planet: bool,
    /// Bit `i` is set while the ball's path is inside target ring `i` of the field's extras.
    in_rings: u32,
    /// Set for a copy that came out of a dimension hole: the hole's window and
    /// centre. It cannot be sunk by that hole until it is outside the sink radius.
    immune: Option<(u32, Vec2)>,
    /// Set for a ball that came out of a portal: its index and centre. It cannot be
    /// sunk by that portal until its path is outside the portal's radius.
    portal_immune: Option<(u8, Vec2)>,
    /// Touched the band (bounce, split or fire) and has not separated from it yet:
    /// the band carries it instead of hitting it again.
    on_band: bool,
    /// This field's band has touched the ball since it came in. Kept only on a field with
    /// [`FieldExtras::must_touch`] (false elsewhere), and never serialised.
    #[serde(skip)]
    touched: bool,
}

impl Ball {
    /// True while a slack band is holding this ball.
    pub fn is_held(&self) -> bool {
        self.caught.is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct Caught {
    /// Position of the ball along the band, 0..1. Balls held together slide to lie side by side.
    s: f32,
    /// Seconds since the catch (drives the sag ease).
    ease_t: f32,
    /// Hold clock in seconds (the hold charge and the hold snap run off this). Every ball held
    /// at the same time has the same value; it drops when another joins.
    held_time: f64,
    /// Final sag depth, the same for every ball held at the same time.
    sag_target: f32,
}

/// The wells and hole showing at one instant (what the free balls feel).
#[derive(Default)]
struct Obstacles {
    wells: Vec<Well>,
    hole: Option<Hole>,
}

/// A rock an out player placed on this field. It stands until it is broken.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bumper {
    /// Ghost that placed it.
    pub by: Slot,
    /// Its number in the match, which no other placed rock ever has.
    pub serial: u32,
    /// Centre.
    pub pos: Vec2,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Band {
    active: bool,
    a: Vec2,
    b: Vec2,
    from_a: Vec2,
    from_b: Vec2,
    tgt_a: Vec2,
    tgt_b: Vec2,
    vel_a: Vec2,
    vel_b: Vec2,
    width: f32,
    history: VecDeque<(f64, f32)>,
    widen_rate: f32,
    #[serde(with = "checkpoint_deadline")]lift_until: f64,
    #[serde(with = "checkpoint_deadline")]snap_until: f64,
    /// After any snap: offline until the requested width is below `snap_rearm` (and the cooldown is over).
    rearm_wait: bool,
    /// Seconds the touch points have stayed within `overcharge_gap` (no ball held).
    charge_t: f32,
    overcharged: bool,
}

// The sole nonfinite checkpoint sentinel is represented explicitly rather
// than accepting arbitrary floating-point infinities in authority images.
mod checkpoint_deadline {
    use serde::{Deserialize, Serialize};
    pub fn serialize<S: serde::Serializer>(v: &f64, s: S) -> Result<S::Ok, S::Error> {
        if *v == f64::NEG_INFINITY {
            None::<f64>.serialize(s)
        } else if v.is_finite() {
            Some(*v).serialize(s)
        } else {
            Err(serde::ser::Error::custom("invalid deadline"))
        }
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
        match Option::<f64>::deserialize(d)? {
            None => Ok(f64::NEG_INFINITY),
            Some(v) if v.is_finite() => Ok(v),
            _ => Err(serde::de::Error::custom("invalid deadline")),
        }
    }}

impl Band {
    fn new() -> Self {
        Self {
            active: false,
            a: Vec2::ZERO,
            b: Vec2::ZERO,
            from_a: Vec2::ZERO,
            from_b: Vec2::ZERO,
            tgt_a: Vec2::ZERO,
            tgt_b: Vec2::ZERO,
            vel_a: Vec2::ZERO,
            vel_b: Vec2::ZERO,
            width: 0.0,
            history: VecDeque::new(),
            widen_rate: 0.0,
            lift_until: f64::NEG_INFINITY,
            snap_until: f64::NEG_INFINITY,
            rearm_wait: false,
            charge_t: 0.0,
            overcharged: false,
        }
    }
}

/// Compact snapshot of a ball for the lossy channel.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BallSnap {
    /// Ball id.
    pub id: BallId,
    /// Position.
    pub pos: Vec2,
    /// Velocity.
    pub vel: Vec2,
    /// Power-shot flag.
    pub power: bool,
    /// Whether the band holds it.
    pub held: bool,
}

/// Compact snapshot of the band.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BandSnap {
    /// Left end.
    pub a: Vec2,
    /// Right end.
    pub b: Vec2,
    /// State.
    pub state: BandState,
    /// Current sag depth (0 if none).
    pub sag: f32,
}

/// Compact snapshot of a field (sent at 10 Hz, drives thumbnails and ghost view).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FieldSnapshot {
    /// Field owner.
    pub owner: Slot,
    /// Sim time in milliseconds.
    pub time_ms: u32,
    /// Balls in play.
    pub balls: Vec<BallSnap>,
    /// Band (absent when there is no band geometry to show).
    pub band: Option<BandSnap>,
    /// Placed rocks with their damage, and what breaking them threw off.
    pub rocks: crate::RockFrame,
}

/// Everything a renderer needs to draw the band.
#[derive(Clone, Debug, PartialEq)]
pub struct BandView {
    /// Band state.
    pub state: BandState,
    /// Left end (valid for Slack/Taut/Holding/Snapped/Cooldown; in Cooldown and
    /// Snapped it is where the band was when it went).
    pub a: Vec2,
    /// Right end.
    pub b: Vec2,
    /// Sampled curve from `a` to `b` including sag ([`BAND_SAMPLES`] points when the
    /// band exists, empty otherwise).
    pub points: Vec<Vec2>,
    /// Distance between the ends.
    pub width: f32,
    /// Brightness/tension 0..1 (width relative to `max_width`; 0 with no band).
    pub tension: f32,
    /// Near-snap warning level 0..1: the largest of the widen-rate level and the
    /// hold-time level (both only while holding a ball) and the stretch level (any
    /// time the band is up).
    pub near_snap: f32,
    /// Hold charge 0..1 while a ball is held (0 at the catch, 1 after `hold_charge_time`),
    /// 0 otherwise. Drives the glow.
    pub hold_charge: f32,
    /// Current sag depth of the held balls (0 if none).
    pub sag: f32,
    /// Id of the ball held longest, if any.
    pub held_ball: Option<BallId>,
    /// Remaining fraction (1..0) of the lift or snap cooldown; 0 when none.
    pub cooldown_frac: f32,
    /// Overcharge progress 0..1: `charge_t / overcharge_time` while charging, 1.0 when
    /// overcharged, 0 otherwise (no band, or a ball held).
    pub charge: f32,
}

/// Which way the band is facing: `n` is the unit normal with `n.y >= 0`.
struct Frame {
    u: Vec2,
    n: Vec2,
    len: f32,
}

fn frame(a: Vec2, b: Vec2) -> Option<Frame> {
    let d = b - a;
    let len = d.length();
    if len < LEN_EPS {
        return None;
    }
    let u = d / len;
    Some(Frame { u, n: Vec2::new(-u.y, u.x), len })
}

struct Hit {
    t: f32,
    pos: Vec2,
    /// Surface normal used to push the ball out.
    push: Vec2,
    /// True when the contact was on the band face (not an end cap).
    face: bool,
    s: f32,
}

/// Swept circle (radius `r`, centre from `q0` along `disp`) against a band
/// segment, approached from the upfield side only.
fn sweep_band(a: Vec2, b: Vec2, fr: &Frame, q0: Vec2, disp: Vec2, r: f32) -> Option<Hit> {
    let n = fr.n;
    let d0 = n.dot(q0 - a);
    let d1 = n.dot(q0 + disp - a);
    let mut best: Option<Hit> = None;
    let mut consider = |h: Hit| {
        if best.as_ref().is_none_or(|bh| h.t < bh.t) {
            best = Some(h);
        }
    };
    // Face.
    if d0 >= 0.0 && d1 < d0 && !(d0 > r && d1 >= r) {
        let t = if d0 > r { (d0 - r) / (d0 - d1) } else { 0.0 };
        let p = q0 + disp * t;
        let s = fr.u.dot(p - a);
        if (0.0..=fr.len).contains(&s) {
            consider(Hit { t, pos: p, push: n, face: true, s: s / fr.len });
        }
    }
    // End caps.
    for e in [a, b] {
        let w = q0 - e;
        let aa = disp.length_squared();
        let c = w.length_squared() - r * r;
        let bb = 2.0 * w.dot(disp);
        let t = if c <= 0.0 {
            // Already touching the cap: a hit only if moving toward it.
            (bb < 0.0).then_some(0.0)
        } else if aa < LEN_EPS * LEN_EPS || bb >= 0.0 {
            None
        } else {
            let disc = bb * bb - 4.0 * aa * c;
            if disc < 0.0 {
                None
            } else {
                let t = (-bb - disc.sqrt()) / (2.0 * aa);
                (0.0..=1.0).contains(&t).then_some(t)
            }
        };
        if let Some(t) = t {
            let p = q0 + disp * t;
            if n.dot(p - a) >= 0.0 {
                let dir = p - e;
                let push = if dir.length() > LEN_EPS { dir.normalize() } else { n };
                let s = (fr.u.dot(p - a) / fr.len).clamp(0.0, 1.0);
                consider(Hit { t, pos: p, push, face: false, s });
            }
        }
    }
    best
}

/// Velocity after a band bounce, before `min_vertical_frac`: reflect off `nrm` (if
/// moving into it), add the band's swing, apply `bounce_gain` and the width power
/// factor, then the `max_ball_speed` cap. The free-ball speed floor and
/// `min_vertical_frac` are applied afterwards (see [`constrain_free`]). Shared by taut
/// bounces and splits.
fn band_bounce_velocity(vel: Vec2, nrm: Vec2, band_vel: Vec2, width: f32, t: &Tunables) -> Vec2 {
    let vn = vel.dot(nrm);
    let mut v = if vn < 0.0 { vel - 2.0 * vn * nrm } else { vel };
    v += nrm * (t.swing_factor * band_vel.dot(nrm));
    let mut speed = v.length() * t.bounce_gain;
    // The band's power is shared along its length.
    // Never boosted for a band narrower than the reference: a narrow taut band (between
    // the catch width and `power_ref_width`) bounces like a reference-width one.
    if width > LEN_EPS {
        speed *= t.power_ref_width / width.max(t.power_ref_width);
    }
    speed = speed.min(t.max_ball_speed);
    if v.length() > LEN_EPS {
        v.normalize() * speed
    } else {
        v
    }
}

/// Rescale `v` so that `v.y * sign >= frac * |v|`, keeping its speed.
fn enforce_min_vertical(v: Vec2, frac: f32, sign: f32) -> Vec2 {
    let speed = v.length();
    if speed < LEN_EPS {
        return v;
    }
    let min_vy = frac * speed;
    if v.y * sign >= min_vy {
        return v;
    }
    let vy = sign * min_vy;
    let vx_mag = (speed * speed - vy * vy).max(0.0).sqrt();
    let vx_sign = if v.x < 0.0 { -1.0 } else { 1.0 };
    Vec2::new(vx_sign * vx_mag, vy)
}

/// The rules every free ball keeps on every step (speed floor and shot
/// angles): first the speed is raised to `min_ball_speed`, then the vertical speed to
/// `min_vertical_frac` of the speed. `sign` is the vertical direction to enforce;
/// `None` keeps the ball's own (upfield if exactly level). A still ball has no
/// direction and is sent straight in `sign`'s direction.
fn constrain_free(v: Vec2, t: &Tunables, sign: Option<f32>) -> Vec2 {
    let sign = sign.unwrap_or(if v.y < 0.0 { -1.0 } else { 1.0 });
    let speed = v.length();
    let v = if speed < LEN_EPS {
        Vec2::new(0.0, sign * t.min_ball_speed)
    } else if speed < t.min_ball_speed {
        v * (t.min_ball_speed / speed)
    } else {
        v
    };
    enforce_min_vertical(v, t.min_vertical_frac, sign)
}

/// How far a band end sits inside its thumb, given the thumb's distance `d` to the
/// wall on that side: the full `inset` (the player's grip, `band_offset` by default)
/// once the thumb is that far from the wall, shrinking to zero at the wall (the end
/// then moves at twice the thumb's speed).
fn wall_inset(d: f32, inset: f32) -> f32 {
    if inset <= LEN_EPS {
        0.0
    } else {
        inset * (d / inset).clamp(0.0, 1.0)
    }
}

/// Where a player's band ends sit relative to their thumbs: `inset` along
/// the thumb line, `lift` straight up. A property of the player's own hands, so it
/// belongs to the field they drive, not to the shared [`Tunables`] (online, the host
/// sends those to everyone). Each phone sets its own with [`FieldSim::set_grip`];
/// a field that never does uses `band_offset` / `band_lift`, which default to the
/// same values as [`Grip::default`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Grip {
    /// How far each end sits in from its thumb, in field units (0..=[`GRIP_INSET_MAX`]).
    pub inset: f32,
    /// How far each end is lifted above the inset position ([`GRIP_LIFT_MIN`]..=[`GRIP_LIFT_MAX`];
    /// below zero for long thumbs, whose touch lands above where the band should be).
    pub lift: f32,
}

/// Smallest step the grip is tuned in (1% of the field width).
pub const GRIP_STEP: f32 = 0.01;
/// Largest grip inset.
pub const GRIP_INSET_MAX: f32 = 0.25;
/// Largest grip lift.
pub const GRIP_LIFT_MAX: f32 = 0.15;
/// Smallest grip lift: negative, so long thumbs can set the band ends below their touch.
pub const GRIP_LIFT_MIN: f32 = -0.10;
/// The tightest a pinch is ever asked to be, whatever the grip (see [`FieldSim::pinch_gap`]).
pub const PINCH_GAP_MIN: f32 = 0.15;

impl Default for Grip {
    fn default() -> Self {
        Grip { inset: 0.15, lift: 0.05 }
    }
}

impl Grip {
    /// A grip with both values clamped into range (`inset` 0..=[`GRIP_INSET_MAX`],
    /// `lift` [`GRIP_LIFT_MIN`]..=[`GRIP_LIFT_MAX`]); a value that is not a number becomes the default.
    pub fn new(inset: f32, lift: f32) -> Grip {
        let d = Grip::default();
        let inset = if inset.is_finite() { inset } else { d.inset };
        let lift = if lift.is_finite() { lift } else { d.lift };
        Grip { inset: inset.clamp(0.0, GRIP_INSET_MAX), lift: lift.clamp(GRIP_LIFT_MIN, GRIP_LIFT_MAX) }
    }

    /// This grip with both values clamped into range.
    pub fn clamped(self) -> Grip {
        Grip::new(self.inset, self.lift)
    }
}

/// Inverse of the thumbs-to-band mapping: the two touch points that put
/// the band ends at `a` and `b` (`a.x <= b.x`), each up to `band_offset` outside its
/// end along the line `a`-`b`, less near a wall, and `band_lift` below it. Used by
/// bots, the pilot and tests to drive [`FieldSim::set_touches`]. The thumbs may come
/// out below the field floor or above the touch zone for ends the thumbs cannot reach.
pub fn touches_for_ends(a: Vec2, b: Vec2, t: &Tunables) -> [Vec2; 2] {
    let lift = Vec2::new(0.0, t.band_lift);
    let (a, b) = (a - lift, b - lift);
    let d = b - a;
    let len = d.length();
    let u = if len > LEN_EPS { d / len } else { Vec2::X };
    let off = t.band_offset;
    let i_a = if a.x - u.x * off >= off { off } else { a.x.max(0.0) / (1.0 + u.x) };
    let dist_b = t.field_w - b.x;
    let i_b = if dist_b - u.x * off >= off { off } else { dist_b.max(0.0) / (1.0 + u.x) };
    [a - u * i_a, b + u * i_b]
}

fn smoothstep(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Shape of the sagging curve: 1 from `lo` to `hi` (one point with a single ball), 0 at both
/// ends, smooth.
fn sag_profile(t: f32, lo: f32, hi: f32) -> f32 {
    let (lo, hi) = (lo.clamp(0.01, 0.99), hi.clamp(0.01, 0.99));
    let x = if t < lo {
        (lo - t) / lo
    } else if t > hi {
        (t - hi) / (1.0 - hi)
    } else {
        0.0
    };
    (1.0 - x * x).max(0.0)
}

/// The stretch `from..to` of the line `p + u * q` that lies inside the box `lo..hi`
/// (`from > to` if none of it does).
fn span_inside(p: Vec2, u: Vec2, lo: Vec2, hi: Vec2) -> (f32, f32) {
    let (mut from, mut to) = (-1.0e3f32, 1.0e3f32);
    for (p, u, lo, hi) in [(p.x, u.x, lo.x, hi.x), (p.y, u.y, lo.y, hi.y)] {
        if u.abs() > 1.0e-3 {
            let (q0, q1) = ((lo - p) / u, (hi - p) / u);
            from = from.max(q0.min(q1));
            to = to.min(q0.max(q1));
        }
    }
    (from, to)
}

/// `n` places (two or more) side by side about `mean`, kept within `from..=to` and closed up
/// evenly if they don't fit: the first place and the distance between neighbours.
fn row_places(n: usize, mean: f32, pitch: f32, (from, to): (f32, f32)) -> (f32, f32) {
    let (from, to) = if from <= to { (from, to) } else { ((from + to) * 0.5, (from + to) * 0.5) };
    let gaps = (n - 1) as f32;
    let pitch = pitch.min((to - from) / gaps);
    let half = pitch * gaps * 0.5;
    (mean.clamp(from + half, (to - half).max(from + half)) - half, pitch)
}

/// Launch angles off vertical (radians, left to right) of `n` balls (two or more) released from a
/// band whose normal is at `normal`: [`FAN_DEG`] apart about it. Where an outer ball would pass the
/// lowest angle a shot may have, that side of the fan stops there and the balls share out what is
/// left evenly. A fan of more than half a turn stops at the line of the band as well, or its outer
/// balls would be fired back into it.
fn fan_angles(n: usize, normal: f32, min_vertical_frac: f32) -> impl Iterator<Item = f32> {
    let limit = min_vertical_frac.clamp(0.0, 1.0).acos();
    let aim = normal.clamp(-limit, limit);
    let half = 0.5 * FAN_DEG.to_radians() * (n - 1) as f32;
    let (mut from, mut to) = ((aim - half).max(-limit), (aim + half).min(limit));
    if half > FRAC_PI_2 + 1.0e-3 {
        (from, to) = (from.max(normal - FRAC_PI_2), to.min(normal + FRAC_PI_2));
    }
    (0..n).map(move |k| from + (to - from) * (k as f32 / (n - 1) as f32))
}

/// Distance from `p` to segment `a`-`b`.
fn dist_point_segment(p: Vec2, a: Vec2, b: Vec2) -> f32 {
    let ab = b - a;
    let l2 = ab.length_squared();
    if l2 < LEN_EPS * LEN_EPS {
        return (p - a).length();
    }
    let t = ((p - a).dot(ab) / l2).clamp(0.0, 1.0);
    (p - (a + ab * t)).length()
}

/// A bumper of body radius `radius` at `centre` reflects `ball` if it is touching it and
/// moving into it: turned, pushed clear, and no faster or slower than it came. Returns
/// whether it did. Placed rocks and a level's static bumpers share this, so they bounce
/// identically. `drift` is the bumper's own velocity (zero for all but a moving one): the
/// ball turns as seen from the bumper, so one that drifts into a ball pushes it away.
fn bumper_reflect(ball: &mut Ball, centre: Vec2, radius: f32, drift: Vec2, t: &Tunables) -> bool {
    let d = ball.pos - centre;
    let dist = d.length();
    let reach = t.ball_radius + radius;
    let rel = ball.vel - drift;
    if dist >= reach || rel.dot(d) >= 0.0 {
        return false;
    }
    let nrm = if dist > LEN_EPS { d / dist } else { Vec2::Y };
    let v = rel - 2.0 * rel.dot(nrm) * nrm + drift;
    ball.vel = v.try_normalize().unwrap_or(nrm) * ball.vel.length();
    ball.pos = centre + nrm * (reach + CONTACT_EPS);
    true
}

/// Points a ball must have to spare when it breaks a rock to go straight on. With fewer it
/// comes back off it. Either way it keeps its speed.
pub(crate) const GOES_THROUGH: u8 = 3;

#[derive(Clone, Debug, Default)]
pub(crate) struct ArcadePhysics {
    pub outbound: Vec<BallId>,
    /// Balls being turned back towards the band.
    pub steered: Vec<BallId>,
    pub strengths: Vec<f32>,
    pub roofs: Vec<(BallId, f32)>,
    pub impacts: Vec<(BallId, u8, f32)>,
    pub shatter_slots: Vec<usize>,
}

/// One player's field: fixed 1/120 s sub-stepped physics. Drive it with
/// [`set_touches`](Self::set_touches) every frame and [`step`](Self::step) with the
/// frame time; react to the returned [`FieldEvent`]s.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FieldSim {
    #[serde(skip)]
    pub(crate) arcade: Option<ArcadePhysics>,
    // Checkpoints retain contacts, spent slots, flights and the independent RNG.
    asteroids: Option<crate::asteroids::Asteroids>,
    layout: FieldLayout,
    t: Tunables,
    owner: Slot,
    acc: f64,
    time: f64,
    balls: Vec<Ball>,
    bumpers: Vec<Bumper>,
    /// Level fixtures: static bumpers, target rings, fixed wells (empty in a match).
    extras: FieldExtras,
    touches: Vec<Vec2>,
    band: Band,
    pending: Vec<FieldEvent>,
    near_snap_peak: f32,
    /// Split-off balls waiting to join the field at the end of the sub-step.
    spawned: Vec<Ball>,
    /// Test only: where the last split put its halves (parent, child), before any
    /// further motion or fusing in the same sub-step.
    #[cfg(test)]
    #[serde(skip)]
    last_placement: Option<(Vec2, Vec2)>,
    /// Split ids minted so far (the `n` of the next [`split_id`]).
    split_n: u32,
    /// This field's handicap in tenths (5..=15, default 10): free balls move at
    /// `handicap / 10` x normal speed. Integer so there is no drift.
    handicap: u8,
    /// The player's thumb offset. `None` = the tunables' `band_offset` /
    /// `band_lift`.
    grip: Option<Grip>,
    /// Split speeds and angles (seeded from the match seed and the owner).
    rng: Pcg64Mcg,
    /// The balls of the last release of two or more, and for how much longer they don't fuse
    /// with each other (empty once that is over).
    volley: (Vec<BallId>, f32),
}

/// Lowest handicap, in tenths (0.5).
pub const HANDICAP_MIN: u8 = 5;
/// Highest handicap, in tenths (1.5).
pub const HANDICAP_MAX: u8 = 15;
/// The default handicap, in tenths (1.0).
pub const HANDICAP_DEFAULT: u8 = 10;

/// Clamp a handicap (tenths) into [`HANDICAP_MIN`]`..=`[`HANDICAP_MAX`].
pub fn clamp_handicap(tenths: u8) -> u8 {
    tenths.clamp(HANDICAP_MIN, HANDICAP_MAX)
}

impl FieldSim {
    /// Structural restore checks at a runner boundary. The surrounding codec
    /// also audits every numeric leaf and validates the session's tunables.
    pub fn validate_checkpoint(&self) -> Result<(), &'static str> {
        let mut ids = std::collections::BTreeSet::new();
        let mut lanes = std::collections::BTreeSet::new();
        if self.owner >= 8
            || !(HANDICAP_MIN..=HANDICAP_MAX).contains(&self.handicap)
            || !self.time.is_finite()
            || self.time < 0.0
            || !self.acc.is_finite()
            || self.acc < 0.0
            || !self.t.sim_step.is_finite()
            || self.t.sim_step <= 0.0
            || self.acc >= self.t.sim_step as f64 + 1e-8
            || self.layout.lanes.len() > 7
            || self
                .layout
                .lanes
                .iter()
                .any(|s| *s >= 8 || *s == self.owner || !lanes.insert(*s))
            || self.split_n > SPLIT_N_MAX
            || self.touches.len() > 2
            || !self.spawned.is_empty()
            || self.balls.len() > 1024
            || self.bumpers.len() > crate::MAX_FIELD_ROCKS
            || self.volley.0.len() > 1024
            || !(0.0..=VOLLEY_SECS).contains(&self.volley.1)
            || !self.asteroids.as_ref().is_some_and(|a| a.valid(self.layout.seed, self.owner, &self.bumpers, &self.t))
            || self.band.history.len() > 1024
            || !self.extras.is_empty()
            || !self.layout.planets.is_empty()
        {
            return Err("invalid retained multiplayer field");
        }
        for ball in &self.balls {
            if !ids.insert(ball.id)
                || ball.last_hitter.is_some_and(|s| s >= 8)
                || ball.caught.is_some_and(|c| {
                    !(0.0..=1.0).contains(&c.s)
                        || c.ease_t < 0.0
                        || c.held_time < 0.0
                        || c.sag_target < 0.0
                })
                || ball.immune.is_some_and(|(_, pos)| !pos.is_finite())
                || ball.portal_immune.is_some()
                || !ball.pos.is_finite()
                || !ball.vel.is_finite()
            {
                return Err("invalid retained ball");
            }
        }
        // Balls held together share one hold clock and one sag.
        let mut held = self.balls.iter().filter_map(|b| b.caught);
        if let Some(first) = held.next() {
            if held.any(|c| c.held_time != first.held_time || c.sag_target != first.sag_target) {
                return Err("held balls disagree on their charge");
            }
        }
        if self
            .bumpers
            .iter()
            .any(|b| b.by >= 8 || !b.pos.is_finite())
            || self.band.charge_t < 0.0
            || self.band.width < 0.0
            || self.band.history.iter().any(|(at, w)| {
                !at.is_finite() || *at > self.time + 1e-8 || !w.is_finite() || *w < 0.0
            })
            || self
                .band
                .history
                .iter()
                .zip(self.band.history.iter().skip(1))
                .any(|(a, b)| a.0 > b.0)
            || [self.band.lift_until, self.band.snap_until]
                .iter()
                .any(|v| !v.is_finite() && *v != f64::NEG_INFINITY)
        {
            return Err("invalid retained field timers");
        }
        Ok(())
    }

    /// Rebase only the match-time coordinate after a fenced migration pause.
    /// Positions, RNG, split IDs, ages and the fractional fixed-step accumulator
    /// stay intact. A correction beyond 250 ms fails before any mutation.
    pub fn rebase_clock(&mut self, target_seconds: f64) -> Result<f64, &'static str> {
        let delta = target_seconds - self.time;
        if !target_seconds.is_finite()
            || target_seconds < 0.0
            || !delta.is_finite()
            || delta.abs() > 0.250_001
        {
            return Err("migration clock correction exceeds 250 ms");
        }
        let shift = |value: f64| -> Result<f64, &'static str> {
            if value == f64::NEG_INFINITY {
                return Ok(value);
            }
            let shifted = value + delta;
            if !shifted.is_finite() {
                return Err("invalid migration deadline");
            }
            Ok(shifted)
        };
        let lift = shift(self.band.lift_until)?;
        let snap = shift(self.band.snap_until)?;
        let history = self
            .band
            .history
            .iter()
            .map(|(at, width)| Ok((shift(*at)?, *width)))
            .collect::<Result<VecDeque<_>, &'static str>>()?;
        self.time = target_seconds;
        self.band.lift_until = lift;
        self.band.snap_until = snap;
        self.band.history = history;
        Ok(delta)
    }/// Create an empty field for `owner`.
    pub fn new(layout: FieldLayout, tunables: Tunables, owner: Slot) -> Self {
        let rng = rng_from(layout.seed, 0x5B17_0000 + owner as u64);
        Self {
            layout,
            t: tunables,
            owner,
            acc: 0.0,
            time: 0.0,
            balls: Vec::new(),
            bumpers: Vec::new(),
            extras: FieldExtras::default(),
            arcade: None,
            asteroids: None,
            touches: Vec::new(),
            band: Band::new(),
            pending: Vec::new(),
            near_snap_peak: 0.0,
            spawned: Vec::new(),
            #[cfg(test)]
            last_placement: None,
            split_n: 0,
            handicap: HANDICAP_DEFAULT,
            grip: None,
            rng,
            volley: (Vec::new(), 0.0),
        }
    }

    /// This field's handicap in tenths (10 = 1.0).
    pub fn handicap(&self) -> u8 {
        self.handicap
    }

    /// Set this field's handicap in tenths, clamped to 5..=15. Only free balls'
    /// motion is scaled (by `tenths / 10`, in time, never in velocity): the band,
    /// held balls, cooldowns and every speed rule stay in real
    /// time and true units. It may change mid-run (a drill's ramp).
    pub fn set_handicap(&mut self, tenths: u8) {
        self.handicap = clamp_handicap(tenths);
    }

    /// Set where this field's band ends sit relative to the thumbs, clamped
    /// into range. The player's own hands: set it on the field a person drives, never
    /// on a bot's. Without it the field uses the tunables' `band_offset` / `band_lift`.
    pub fn set_grip(&mut self, grip: Grip) {
        self.grip = Some(grip.clamped());
    }

    /// The grip set with [`set_grip`](Self::set_grip), if any.
    pub fn grip(&self) -> Option<Grip> {
        self.grip
    }

    /// The field's owner slot.
    pub fn owner(&self) -> Slot {
        self.owner
    }

    /// Active tunables.
    pub fn tunables(&self) -> &Tunables {
        &self.t
    }

    /// Replace the tunables (debug sliders). Takes effect from the next sub-step.
    pub fn set_tunables(&mut self, t: Tunables) {
        self.t = t;
    }

    /// The layout (lanes, planets).
    pub fn layout(&self) -> &FieldLayout {
        &self.layout
    }

    /// Replace the lanes along the top edge: the living opponents, left to right.
    /// Call when an opponent is eliminated (the lanes re-divide). A ball already in
    /// flight simply leaves by whichever lane then contains its x.
    pub fn set_lanes(&mut self, lanes: Vec<Slot>) {
        self.layout.lanes = lanes;
    }

    /// The gravity wells showing now (fading ones included, see [`Well::fade`]).
    /// Empty with nobody to send to.
    pub fn wells(&self) -> Vec<Well> {
        self.wells_at(self.time)
    }

    /// The wells showing at field time `time` (seconds): for drawing a little ahead
    /// of the last whole step.
    pub fn wells_at(&self, time: f64) -> Vec<Well> {
        let mut wells = if self.extras.no_schedule { Vec::new() } else { self.layout.wells_at(time, &self.t) };
        if !self.extras.wells.is_empty() {
            let influence = self.extras.influence(&self.t);
            wells.extend(self.extras.wells.iter().enumerate().map(|(i,w)| Well { pos: w.pos, radius: self.t.planet_radius, influence, fade: self.arcade.as_ref().and_then(|a| a.strengths.get(i)).copied().unwrap_or(1.0) }));
        }
        wells
    }

    /// Height of the top wall: the extras' ceiling when the top is closed and one is
    /// set, else `field_h`.
    fn top(&self) -> f32 {
        match self.extras.ceiling {
            Some(c) if self.layout.lanes.is_empty() => c.min(self.t.field_h),
            _ => self.t.field_h,
        }
    }

    /// Enable field-owned asteroid simulation. Repeated setup preserves damage.
    pub fn enable_local_asteroids(&mut self, seed: u64) {
        if self.asteroids.is_some() { return; }
        let mut state = crate::asteroids::Asteroids::new(seed);
        state.sync(&[], &self.extras.bumpers, self.time, &[]);
        self.asteroids = Some(state);
    }

    /// Enable crossings only for sessions with actual peers, never a
    /// lesson with decorative exit lanes or an enclosed Arcade field.
    pub fn enable_match_asteroids(&mut self) {
        self.enable_local_asteroids(self.layout.seed);
        self.asteroids.as_mut().unwrap().routing = true;
    }

    /// Whether a fragment is in flight on this field or on its way in.
    pub fn shards_live(&self) -> bool {
        self.asteroids.as_ref().is_some_and(|a| a.busy())
    }

    /// Remove outgoing crossings for exactly one transport.
    pub fn take_shard_exits(&mut self, fixtures: bool) -> Vec<crate::ShardExit> {
        self.asteroids.as_mut().map_or_else(Vec::new, |a| a.take_exits(fixtures))
    }

    /// Warn in the receiver's current coordinates. The announced x is then fixed.
    pub fn warn_shard(&mut self, e: crate::ShardExit, delivery: u64) -> bool {
        if e.epoch != self.layout.seed || e.to != self.owner || !e.valid(&self.t) { return false; }
        let Some(i) = self.layout.lanes.iter().position(|s| *s == e.from) else { return false };
        let x = crate::mirrored_arrival_x(e.x, (e.lane.0 as usize, e.lane.1 as usize),
            (i,self.layout.lanes.len()), self.t.field_w);
        self.asteroids.as_mut().is_some_and(|a| a.queue(e, delivery, x, &self.t))
    }

    /// Entry, heading and warning progress for each incoming fragment.
    pub fn shard_warnings(&self) -> impl Iterator<Item=(Vec2,Vec2,f32)> + '_ {
        self.asteroids.iter().flat_map(|a| a.warnings(&self.t))
    }

    /// Where fragments were spent on the band, with their ages in seconds.
    pub fn shard_pops(&self) -> &[(Vec2, f32)] {
        self.asteroids.as_ref().map_or(&[], |a| a.pops.as_slice())
    }

    /// Apply an ordered host placement once, even after destruction and replay.
    pub fn place_ordered(&mut self, epoch: u64, serial: u32, by: Slot, pos: Vec2) -> bool {
        if epoch != self.layout.seed || by == self.owner || by >= 8 || !pos.is_finite() { return false; }
        let Some(state) = &mut self.asteroids else { return false };
        if !state.place_ordered(serial, by, pos, self.t.bumper_radius) { return false; }
        self.bumpers.push(Bumper { by, serial, pos });
        true
    }

    /// Replace spent lesson targets between attempts, keeping partial damage.
    pub fn replenish_lesson_rocks(&mut self) {
        if let Some(a) = &mut self.asteroids { a.rearm(); }
    }

    /// Health by current fixture slot. Zero denotes a spent collider.
    pub fn rock_hp(&self, index: usize) -> u8 {
        self.asteroids.as_ref().map_or(5, |a| a.hp(index))
    }

    /// Remaining health of the placed rock `serial`, 0 once it has gone.
    pub fn placed_hp(&self, serial: u32) -> u8 {
        self.asteroids.as_ref().and_then(|a| a.placed(serial).map(|i| a.hp(i))).unwrap_or(0)
    }

    #[cfg(test)]
    pub(crate) fn asteroids_mut(&mut self) -> &mut crate::asteroids::Asteroids { self.asteroids.as_mut().unwrap() }

    /// Active asteroid fragments as field positions and velocities.
    pub fn fragments(&self) -> impl Iterator<Item = (Vec2, Vec2)> + '_ {
        self.asteroids.iter().flat_map(|a| a.pieces())
    }

    /// Active fragments with cosmetic metadata for local rendering only.
    pub fn chip_views(&self) -> impl Iterator<Item = crate::ChipView> + '_ {
        self.asteroids.iter().flat_map(|a| a.chips())
    }

    /// Short-lived break effects as centre, fragment count and age in seconds.
    pub fn rock_bursts(&self) -> &[(Vec2, u8, f32)] {
        self.asteroids.as_ref().map_or(&[], |a| a.bursts())
    }

    /// Give this field its level fixtures (static bumpers, target rings, fixed wells),
    /// replacing any it had. At most [`MAX_RINGS`] rings are kept. Balls already in
    /// play forget which rings they were inside.
    pub fn set_extras(&mut self, mut extras: FieldExtras) {
        extras.rings.truncate(MAX_RINGS);
        if let Some(a) = &mut self.asteroids {
            a.sync(&self.extras.bumpers, &extras.bumpers, self.time,
                self.arcade.as_ref().map_or(&[][..], |a| a.shatter_slots.as_slice()));
        }
        self.extras = extras;
        for b in &mut self.balls {
            b.in_rings = 0;
        }
    }

    /// The level fixtures set with [`set_extras`](Self::set_extras).
    pub fn extras(&self) -> &FieldExtras {
        &self.extras
    }

    /// Where each target ring is at field time `time`: `(ring id, centre, radius)`.
    pub fn rings_at(&self, time: f64) -> Vec<(u8, Vec2, f32)> {
        self.extras.rings.iter().map(|r| (r.id, r.pos_at(time), r.radius)).collect()
    }

    /// The dimension hole showing now (fading included, see [`Hole::is_open`]).
    pub fn hole(&self) -> Option<Hole> {
        self.hole_at(self.time)
    }

    /// The dimension hole showing at field time `time` (seconds).
    pub fn hole_at(&self, time: f64) -> Option<Hole> {
        self.layout.hole_at(time, &self.t)
    }

    /// Sim time in seconds (whole sub-steps only).
    pub fn time(&self) -> f64 {
        self.time
    }

    /// Balls currently in play on this field.
    pub fn balls(&self) -> &[Ball] {
        &self.balls
    }

    /// Look up a ball by id.
    pub fn ball(&self, id: BallId) -> Option<&Ball> {
        self.balls.iter().find(|b| b.id == id)
    }

    /// Live bumpers.
    pub fn bumpers(&self) -> &[Bumper] {
        &self.bumpers
    }

    /// The band's current widen rate (units/s) as the snap check sees it: the
    /// steepest recent widening, `0.0` with no band. A holding band snaps when this
    /// exceeds [`Tunables::snap_rate`]; training drills draw it as a meter.
    pub fn widen_rate(&self) -> f32 {
        if self.band.active {
            self.band.widen_rate.max(0.0)
        } else {
            0.0
        }
    }

    /// Current band state.
    pub fn band_state(&self) -> BandState {
        let b = &self.band;
        if b.active {
            if self.held_index().is_some() {
                BandState::Holding
            } else if b.overcharged {
                BandState::Overcharged
            } else if b.width < self.t.catch_width() {
                BandState::Slack
            } else {
                BandState::Taut
            }
        } else if self.time < b.snap_until || b.rearm_wait {
            BandState::Snapped
        } else if self.time < b.lift_until {
            BandState::Cooldown
        } else {
            BandState::None
        }
    }

    /// Feed the current thumb positions (0..=2 raw points in field coordinates; extras
    /// are ignored). Points above the touch zone are pulled down into it. Call every
    /// frame before [`step`](Self::step). A band needs two touches; if one lifts the
    /// band is gone and `lift_cooldown` starts.
    pub fn set_touches(&mut self, touches: &[Vec2]) {
        let zone = self.t.touch_zone_height();
        self.touches = touches
            .iter()
            .take(2)
            .map(|p| Vec2::new(p.x.clamp(0.0, self.t.field_w), p.y.clamp(0.0, zone)))
            .collect();
        if self.touches.len() >= 2 {
            let (a, b) = self.band_targets();
            self.band.tgt_a = a;
            self.band.tgt_b = b;
        } else if self.band.active {
            self.drop_band();
        }
    }

    /// The width the thumbs ask for: the
    /// distance between the band ends before the `min_width..=max_width` clamp, i.e.
    /// the thumb distance less the wall insets. `0.0` with fewer than two touches.
    pub fn requested_width(&self) -> f32 {
        if self.touches.len() < 2 {
            return 0.0;
        }
        let t = &self.t;
        let (mut ta, mut tb) = (self.touches[0], self.touches[1]);
        if ta.x > tb.x {
            std::mem::swap(&mut ta, &mut tb);
        }
        let len = (tb - ta).length();
        let (inset, _) = self.inset_lift();
        (len - wall_inset(ta.x, inset) - wall_inset(t.field_w - tb.x, inset)).max(0.0)
    }

    /// The thumb gap at or under which the band charges towards overcharge (a pinch):
    /// `overcharge_gap` for the default grip, widened by however much further in this
    /// player's grip sets the band ends (twice the extra inset, one per side). A player
    /// with big thumbs raises the inset, and the same move that lets their band narrow
    /// to the clamp lets their pinch reach a split; never under [`PINCH_GAP_MIN`].
    pub fn pinch_gap(&self) -> f32 {
        let (inset, _) = self.inset_lift();
        (self.t.overcharge_gap + 2.0 * (inset - self.t.band_offset)).max(PINCH_GAP_MIN)
    }

    /// How much of the two full insets the side walls take away for the current
    /// touches (0 mid-field). `0.0` with fewer than two touches.
    fn wall_lost_inset(&self) -> f32 {
        if self.touches.len() < 2 {
            return 0.0;
        }
        let (mut ta, mut tb) = (self.touches[0], self.touches[1]);
        if ta.x > tb.x {
            std::mem::swap(&mut ta, &mut tb);
        }
        let (inset, _) = self.inset_lift();
        (2.0 * inset - wall_inset(ta.x, inset) - wall_inset(self.t.field_w - tb.x, inset)).max(0.0)
    }

    /// How far the band ends sit in from the thumbs and up: the grip's, else the
    /// tunables' `band_offset` / `band_lift`.
    fn inset_lift(&self) -> (f32, f32) {
        match self.grip {
            Some(g) => (g.inset, g.lift),
            None => (self.t.band_offset, self.t.band_lift),
        }
    }

    /// Stretch warning level 0..1: from `stretch_warn` to 1.0 of `max_width`, on the
    /// requested width. 0 with no band up.
    fn stretch_level(&self) -> f32 {
        if !self.band.active || self.t.max_width <= 0.0 {
            return 0.0;
        }
        let w = self.requested_width() / self.t.max_width;
        ((w - self.t.stretch_warn) / (1.0 - self.t.stretch_warn).max(1.0e-6)).clamp(0.0, 1.0)
    }

    /// Hold charge 0..1 for a ball held `held_time` seconds.
    fn charge_of(&self, held_time: f64) -> f32 {
        if self.t.hold_charge_time <= 0.0 {
            return 1.0;
        }
        ((held_time / self.t.hold_charge_time as f64) as f32).clamp(0.0, 1.0)
    }

    /// Hold-time warning level 0..1, ramping over the last `hold_snap_warn` before `hold_snap`.
    fn hold_level(&self, held_time: f64) -> f32 {
        let warn = (self.t.hold_snap_warn as f64).max(1.0e-6);
        (((held_time - (self.t.hold_snap as f64 - warn)) / warn) as f32).clamp(0.0, 1.0)
    }

    /// Band end positions for the current touches: the ends lie on the
    /// thumb line, up to the grip's `inset` (`band_offset` by default) inside each
    /// thumb. The inset shrinks to zero as
    /// a thumb nears its wall (so a thumb at the wall puts its end at the wall), and
    /// the band is then centred on the shifted ends' midpoint with the width kept
    /// within `min_width..=max_width`. The ends are never inset independently of the
    /// centring, so they cannot cross. Each end is then clamped inside the field (and
    /// the width re-expanded if a wall shortened it below `min_width`). Both ends are
    /// lifted by the grip's `lift` (`band_lift` by default) before the clamp, so the ends can be pinned at the top of
    /// the field by high thumbs.
    fn band_targets(&self) -> (Vec2, Vec2) {
        let t = &self.t;
        let (mut ta, mut tb) = (self.touches[0], self.touches[1]);
        if ta.x > tb.x {
            std::mem::swap(&mut ta, &mut tb);
        }
        let d = tb - ta;
        let len = d.length();
        let u = if len > LEN_EPS { d / len } else { Vec2::X };
        let (inset, lift) = self.inset_lift();
        let (i_a, i_b) = (wall_inset(ta.x, inset), wall_inset(t.field_w - tb.x, inset));
        let (a0, b0) = (ta + u * i_a, tb - u * i_b);
        let mid = (a0 + b0) * 0.5 + Vec2::new(0.0, lift);
        let half = ((len - i_a - i_b) * 0.5).clamp(t.min_width * 0.5, t.max_width * 0.5);
        let y_min = t.ball_radius + t.band_y_margin;
        let y_max = self.top() - t.ball_radius;
        let fix = |p: Vec2| {
            Vec2::new(p.x.clamp(t.band_x_min, t.band_x_max), p.y.clamp(y_min, y_max))
        };
        let mut a = fix(mid - u * half);
        let mut b = fix(mid + u * half);
        // A wall clamp can shorten the band below min_width: re-expand about the
        // clamped midpoint, shifting the pair back inside the x range.
        let w = (b - a).length();
        if w < t.min_width {
            let m = (a + b) * 0.5;
            let du = if w > LEN_EPS { (b - a) / w } else { u };
            let mut m = m;
            let hx = du.x.abs() * t.min_width * 0.5;
            let lo = t.band_x_min + hx;
            let hi = t.band_x_max - hx;
            if lo <= hi {
                m.x = m.x.clamp(lo, hi);
            }
            a = m - du * (t.min_width * 0.5);
            b = m + du * (t.min_width * 0.5);
            a.y = a.y.clamp(y_min, y_max);
            b.y = b.y.clamp(y_min, y_max);
        }
        (a, b)
    }

    /// Band lost because a touch lifted.
    fn drop_band(&mut self) {
        let (a, b) = (self.band.a, self.band.b);
        let mut ev = Vec::new();
        for i in self.held_row() {
            let id = self.balls[i].id;
            self.release_ball(i, a, b);
            ev.push(FieldEvent::Dropped { id });
        }
        self.band.active = false;
        self.band.widen_rate = 0.0;
        self.band.width = 0.0;
        self.band.history.clear();
        self.end_charge(&mut ev);
        self.pending.append(&mut ev);
        self.band.lift_until = self.time + self.t.lift_cooldown as f64;
    }

    /// Put a ball into the field per the entry rules: at
    /// `y = field_h - ball_radius`, moving down, heading clamped to within
    /// `entry_max_angle_deg` of vertical, speed kept. An entry with `hole` set comes
    /// out of the dimension hole at `(x, hole.y)` instead, and cannot be sunk by
    /// that hole until it is outside the sink radius.
    pub fn spawn_ball(&mut self, entry: BallEntry) {
        let speed = {
            let s = entry.velocity.length();
            if s < LEN_EPS {
                self.t.respawn_speed
            } else {
                s
            }
        };
        let max_ang = self.t.entry_max_angle_deg.to_radians();
        let ang = entry.velocity.x.atan2(entry.velocity.y.abs()).clamp(-max_ang, max_ang);
        let vel = Vec2::new(ang.sin(), -ang.cos()) * speed;
        let r = self.t.ball_radius;
        let x = entry.x.clamp(r, self.t.field_w - r);
        let pos = match entry.hole {
            Some(h) => Vec2::new(x, h.y.clamp(r, self.t.field_h - r)),
            None => Vec2::new(x, self.top() - r),
        };
        self.insert_ball(entry.id, entry.family, pos, vel, entry.power, entry.last_hitter);
        if let (Some(h), Some(b)) = (entry.hole, self.balls.last_mut()) {
            b.immune = Some((h.window, pos));
        }
    }

    /// Put a ball out of portal `portal` (an index into [`FieldExtras::portals`]) at the
    /// portal's centre, moving at `vel`. It cannot be sunk by that portal until its path
    /// is outside the portal's radius. Returns false (and does nothing) for an unknown portal.
    pub fn spawn_from_portal(&mut self, id: BallId, portal: u8, vel: Vec2) -> bool {
        let Some(p) = self.extras.portals.get(portal as usize).copied() else {
            return false;
        };
        self.insert_ball(id, id, p.pos, vel, false, None);
        if let Some(b) = self.balls.last_mut() {
            b.portal_immune = Some((portal, p.pos));
        }
        true
    }

    /// Place a ball at an arbitrary position with an arbitrary velocity (tests, debug
    /// tools, restoring state). Replaces any ball with the same id.
    /// The ball is its own family (`family = id`); use
    /// [`spawn_ball_at_family`](Self::spawn_ball_at_family) to give it another.
    pub fn spawn_ball_at(&mut self, id: BallId, pos: Vec2, vel: Vec2, last_hitter: Option<Slot>) {
        self.insert_ball(id, id, pos, vel, false, last_hitter);
    }

    /// [`spawn_ball_at`](Self::spawn_ball_at) with an explicit `family` and power flag
    /// (tests, restoring state). Hand-offs carry the family in [`BallEntry::family`].
    pub fn spawn_ball_at_family(
        &mut self,
        id: BallId,
        family: BallId,
        pos: Vec2,
        vel: Vec2,
        power: bool,
        last_hitter: Option<Slot>,
    ) {
        self.insert_ball(id, family, pos, vel, power, last_hitter);
    }

    /// How many split ids this field has minted (the next one is
    /// `split_id(owner, splits_minted())`).
    pub fn splits_minted(&self) -> u32 {
        self.split_n
    }

    fn insert_ball(
        &mut self,
        id: BallId,
        family: BallId,
        pos: Vec2,
        vel: Vec2,
        power: bool,
        lh: Option<Slot>,
    ) {
        self.remove_ball(id);
        self.balls.push(Ball {
            id,
            family,
            pos,
            vel,
            power,
            last_hitter: lh,
            caught: None,
            in_well: false,
            in_hole: false,
            in_planet: false,
            in_rings: 0,
            immune: None,
            portal_immune: None,
            on_band: false,
            touched: false,
        });
    }

    /// Put up a rock for `by` at `pos`, numbered by this field: lessons and tests. A match
    /// uses [`place_ordered`](Self::place_ordered). Returns false (and does nothing) if that
    /// player has [`MAX_PLACED_ROCKS`](crate::MAX_PLACED_ROCKS) here already.
    pub fn place_bumper(&mut self, by: Slot, pos: Vec2) -> bool {
        if self.bumpers.iter().filter(|b| b.by == by).count() >= crate::MAX_PLACED_ROCKS {
            return false;
        }
        self.enable_local_asteroids(self.layout.seed);
        let state = self.asteroids.as_mut().unwrap();
        let serial = state.next_serial();
        if !state.place_ordered(serial, by, pos, self.t.bumper_radius) { return false; }
        self.bumpers.push(Bumper { by, serial, pos });
        true
    }

    /// Set a free ball's velocity (Climb rally: the ball speeds up as the rally goes on),
    /// kept inside the speed limits. A held ball is left alone. Returns whether it did.
    pub fn set_ball_velocity(&mut self, id: BallId, vel: Vec2) -> bool {
        let max = self.t.max_ball_speed;
        match self.balls.iter_mut().find(|b| b.id == id && b.caught.is_none()) {
            Some(b) => {
                b.vel = if vel.length() > max { vel.normalize_or_zero() * max } else { vel };
                true
            }
            None => false,
        }
    }

    /// Turn a free ball towards `heading` (a unit vector) by at most `angle` radians. Its
    /// place and speed stay.
    pub(crate) fn turn_ball(&mut self, id: BallId, heading: Vec2, angle: f32) {
        if let Some(b) = self.balls.iter_mut().find(|b| b.id == id && b.caught.is_none()) {
            let speed = b.vel.length();
            let by = b.vel.angle_to(heading).clamp(-angle, angle);
            b.vel = Vec2::from_angle(by).rotate(b.vel).normalize_or_zero() * speed;
        }
    }

    /// Remove a ball (e.g. host respawned it elsewhere). A held ball frees the band.
    pub fn remove_ball(&mut self, id: BallId) {
        if let Some(a) = &mut self.asteroids { a.forget(id); }
        self.balls.retain(|b| b.id != id);
    }

    /// Next unused split id of this field (never repeats within a [`FieldSim`]).
    fn mint_split_id(&mut self) -> BallId {
        loop {
            let id = split_id(self.owner, self.split_n);
            self.split_n += 1;
            if !self.balls.iter().chain(self.spawned.iter()).any(|b| b.id == id) {
                return id;
            }
        }
    }

    /// The ball held longest. Its sag and hold clock stand for every held ball.
    fn held_index(&self) -> Option<usize> {
        let mut best: Option<(usize, f32)> = None;
        for (i, c) in self.balls.iter().enumerate().filter_map(|(i, b)| Some((i, b.caught?))) {
            if best.is_none_or(|(_, t)| c.ease_t > t) {
                best = Some((i, c.ease_t));
            }
        }
        best.map(|(i, _)| i)
    }

    /// Every held ball, left to right along the band.
    fn held_row(&self) -> Vec<usize> {
        let mut row: Vec<(f32, BallId, usize)> =
            self.balls.iter().enumerate().filter_map(|(i, b)| Some((b.caught?.s, b.id, i))).collect();
        row.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        row.into_iter().map(|(.., i)| i).collect()
    }

    /// A ball is about to join the ones already held: the charge drops to `(n - 1) / n` for the
    /// `n` balls there will be, and the hold clock with it. Past full charge the clock runs on
    /// towards the snap, so it is counted from full. Returns the sag and the clock the new ball
    /// takes, or `None` if the band holds nothing.
    fn share_charge(&mut self) -> Option<(f32, f64)> {
        let c = self.balls[self.held_index()?].caught?;
        let before = self.balls.iter().filter(|b| b.caught.is_some()).count() as f64;
        let full = self.t.hold_charge_time.max(0.0) as f64;
        let held_time = c.held_time.min(full) * before / (before + 1.0);
        for c in self.balls.iter_mut().filter_map(|b| b.caught.as_mut()) {
            c.held_time = held_time;
        }
        Some((c.sag_target, held_time))
    }

    /// Slide the held balls in `row` towards their places side by side on the band.
    fn settle_row(&mut self, row: &[usize], h: f32) {
        let n = row.len();
        let (a, b) = (self.band.a, self.band.b);
        let Some(fr) = frame(a, b).filter(|_| n > 1) else { return };
        let r = self.t.ball_radius;
        let (from, to) = span_inside(
            a,
            fr.u,
            Vec2::new(r, f32::NEG_INFINITY),
            Vec2::new(self.t.field_w - r, f32::INFINITY),
        );
        let s_of = |i: usize| self.balls[i].caught.map_or(0.5, |c| c.s);
        let mean = row.iter().map(|&i| s_of(i)).sum::<f32>() / n as f32 * fr.len;
        let (first, pitch) =
            row_places(n, mean, 2.0 * r + ROW_GAP, (from.max(0.0), to.min(fr.len)));
        let k = h / (h + ROW_EASE);
        for (j, &i) in row.iter().enumerate() {
            if let Some(c) = self.balls[i].caught.as_mut() {
                let place = (first + pitch * j as f32) / fr.len;
                c.s = (c.s + (place - c.s) * k).clamp(0.0, 1.0);
            }
        }
    }

    /// Where the held balls in `row` (two or more) leave from and how fast, left to right: side
    /// by side just above the band and inside the walls, fanned out about its normal.
    fn volley(&self, row: &[usize], fr: &Frame, speed: f32) -> Vec<(Vec2, Vec2)> {
        let t = &self.t;
        let r = t.ball_radius;
        let base = self.band.a + fr.n * (r + CONTACT_EPS);
        let (lo, hi) = (Vec2::splat(r), Vec2::new(t.field_w - r, self.top() - r));
        let n = row.len();
        let mean = row.iter().filter_map(|&i| self.balls[i].caught).map(|c| c.s).sum::<f32>() / n as f32 * fr.len;
        let (first, pitch) = row_places(n, mean, 2.0 * r + ROW_GAP, span_inside(base, fr.u, lo, hi));
        fan_angles(n, fr.n.x.atan2(fr.n.y), t.min_vertical_frac)
            .enumerate()
            .map(|(k, angle)| {
                let pos = base + fr.u * (first + pitch * k as f32);
                let (sin, cos) = angle.sin_cos();
                (pos.clamp(lo, hi), Vec2::new(sin, cos) * speed)
            })
            .collect()
    }

    /// Advance the simulation by `dt` seconds of real time, running as many fixed
    /// 1/120 s sub-steps as fit (the remainder carries over). Returns events in order.
    pub fn step(&mut self, dt: f32) -> Vec<FieldEvent> {
        let mut events = std::mem::take(&mut self.pending);
        let h = self.t.sim_step as f64;
        self.acc += dt.max(0.0) as f64;
        let n = (self.acc / h + ACC_EPS).floor().max(0.0) as usize;
        self.acc = (self.acc - n as f64 * h).max(0.0);
        if n == 0 {
            return events;
        }
        self.near_snap_peak = 0.0;
        self.band.from_a = self.band.a;
        self.band.from_b = self.band.b;
        for k in 1..=n {
            self.substep(k as f32 / n as f32, &mut events);
        }
        if let Some(a) = &mut self.asteroids { a.shown(); }
        if self.near_snap_peak > NEAR_SNAP_EVENT_MIN {
            events.push(FieldEvent::NearSnap { level: self.near_snap_peak });
        }
        events
    }

    /// Arcade resolves its rules after each physics step. Preserve the same
    /// frame-wide thumb interpolation as step(), even with several returns.
    pub(crate) fn arcade_step(&mut self, first: bool, fraction: f32) -> Vec<FieldEvent> {
        let mut events = std::mem::take(&mut self.pending);
        if first {
            self.band.from_a = self.band.a;
            self.band.from_b = self.band.b;
        }
        self.near_snap_peak = 0.0;
        self.substep(fraction, &mut events);
        if self.near_snap_peak > NEAR_SNAP_EVENT_MIN {
            events.push(FieldEvent::NearSnap { level: self.near_snap_peak });
        }
        events
    }

    pub(crate) fn arcade_speed(&mut self, base: &Tunables, old: f32, scale: f32) {
        for b in self.balls.iter_mut().filter(|b|b.caught.is_none()){
            b.vel=b.vel/old*scale;
        }
        let t = &mut self.t;
        // Keep even a fully charged diagonal launch within one wall span.
        // The frame accumulator belongs to Arcade, so changing h loses no time.
        let fastest = base.max_fire_speed * (1.0 + base.hold_bonus) * scale;
        t.sim_step = base.sim_step.min(0.25 / fastest);
        t.swing_factor=base.swing_factor*scale;
        t.min_ball_speed = base.min_ball_speed * scale;
        t.base_ball_speed = base.base_ball_speed * scale;
        t.max_ball_speed = base.max_ball_speed * scale;
        t.respawn_speed = base.respawn_speed * scale;
        t.fire_base = base.fire_base * scale;
        t.fire_per_rate = base.fire_per_rate * scale;
        t.max_fire_speed = base.max_fire_speed * scale;
        t.power_threshold = base.power_threshold * scale;
        t.sag_per_speed = base.sag_per_speed / scale;
    }

    fn substep(&mut self, frac: f32, ev: &mut Vec<FieldEvent>) {
        let h = self.t.sim_step;
        self.time += h as f64;
        let shards = self.shards_live();
        let old = if shards { self.band_view().points } else { Vec::new() };
        self.update_band(frac, h);
        self.update_stretch(ev);
        self.update_charge(h, ev);
        self.update_held(ev);
        let top = self.top();
        let new = if shards { self.band_view().points } else { Vec::new() };
        if let Some(a) = &mut self.asteroids {
            a.advance(&self.extras.bumpers, self.time, &self.balls, self.t.ball_radius, top, h,
                      &old, &new, Some((&self.layout, self.owner, self.t.field_w)));
        }
        // Free balls run on handicap time (h x sim_step); the band and the held
        // balls above stay on real time.
        self.update_free_balls(h * (self.handicap as f32 / 10.0), h, ev);
        if let Some(a) = &mut self.asteroids {
            self.bumpers.retain(|b| {
                if a.placed(b.serial).is_some_and(|i| a.hp(i) == 0) {
                    a.clear(b.serial);
                    ev.push(FieldEvent::BumperBroken { by: b.by, serial: b.serial });
                    return false;
                }
                true
            });
        }
        self.balls.append(&mut self.spawned);
        if !self.volley.0.is_empty() {
            self.volley.1 -= h * (self.handicap as f32 / 10.0);
            if self.volley.1 <= 0.0 {
                self.volley = (Vec::new(), 0.0);
            }
        }
        if self.arcade.is_none() { self.fuse_balls(ev); }
    }

    /// Reset the charge and, if the band was overcharged, say so.
    fn end_charge(&mut self, ev: &mut Vec<FieldEvent>) {
        self.band.charge_t = 0.0;
        if self.band.overcharged {
            self.band.overcharged = false;
            ev.push(FieldEvent::Overcharged { on: false });
        }
    }

    /// Overcharge: the band charges while its two touch points stay within
    /// [`pinch_gap`](Self::pinch_gap) (`overcharge_gap` for the default grip) with no ball held, and is overcharged once that has lasted
    /// `overcharge_time`. Anything else resets the charge.
    ///
    /// Near a side wall the inset shrinks (see `wall_inset`), so the narrowest band
    /// there needs the thumbs closer (about 0.30 apart). The gap tightens by half of
    /// the inset the walls take away: a catch grip at a wall is not a pinch, and a
    /// thumb on the wall still pinches at about the old 0.25.
    fn update_charge(&mut self, h: f32, ev: &mut Vec<FieldEvent>) {
        let pinched = self.band.active
            && self.held_index().is_none()
            && self.touches.len() >= 2
            && (self.touches[0] - self.touches[1]).length() <= self.pinch_gap() - 0.5 * self.wall_lost_inset();
        if !pinched {
            self.end_charge(ev);
            return;
        }
        self.band.charge_t += h;
        // Whole sub-steps are summed in f32: allow a hair of slack on the threshold.
        if !self.band.overcharged && self.band.charge_t >= self.t.overcharge_time - h * 1.0e-3 {
            self.band.overcharged = true;
            ev.push(FieldEvent::Overcharged { on: true });
        }
    }

    /// Merge touching, closing pairs of free balls of one family
    /// until none is left. The lower id survives.
    fn fuse_balls(&mut self, ev: &mut Vec<FieldEvent>) {
        let reach = 2.0 * self.t.ball_radius;
        'again: loop {
            for i in 0..self.balls.len() {
                for j in (i + 1)..self.balls.len() {
                    let (a, b) = (&self.balls[i], &self.balls[j]);
                    if a.family != b.family || a.caught.is_some() || b.caught.is_some() {
                        continue;
                    }
                    if self.volley.0.contains(&a.id) && self.volley.0.contains(&b.id) {
                        continue;
                    }
                    let d = b.pos - a.pos;
                    if d.length() >= reach || (b.vel - a.vel).dot(d) >= 0.0 {
                        continue;
                    }
                    let (lo, hi) = if a.id < b.id { (i, j) } else { (j, i) };
                    let (kept, gone) = (&self.balls[lo], &self.balls[hi]);
                    let fast =
                        if kept.vel.length() >= gone.vel.length() { kept } else { gone };
                    let sum = kept.vel + gone.vel;
                    let dir = if sum.length() > LEN_EPS { sum.normalize() } else { fast.vel.normalize_or_zero() };
                    let speed = 0.5 * (kept.vel.length() + gone.vel.length());
                    let (vel, pos) = (dir * speed, (kept.pos + gone.pos) * 0.5);
                    let (power, lh) = (kept.power || gone.power, fast.last_hitter);
                    let touched = kept.touched || gone.touched;
                    let (kid, gid) = (kept.id, gone.id);
                    let k = &mut self.balls[lo];
                    k.pos = pos;
                    k.vel = vel;
                    k.power = power;
                    k.last_hitter = lh;
                    k.touched = touched;
                    self.balls.remove(hi);
                    ev.push(FieldEvent::Fused { kept: kid, gone: gid, pos });
                    continue 'again;
                }
            }
            break;
        }
    }

    fn update_band(&mut self, frac: f32, h: f32) {
        if !self.band.active {
            // A stretch snap keeps the band offline until the cooldown has passed and the
            // requested width is back below `snap_rearm` of `max_width` (or the thumbs lifted).
            if self.band.rearm_wait
                && self.time >= self.band.snap_until
                && (self.touches.len() < 2
                    || self.requested_width() < self.t.snap_rearm * self.t.max_width)
            {
                self.band.rearm_wait = false;
            }
            if self.touches.len() >= 2
                && !self.band.rearm_wait
                && self.time >= self.band.lift_until
                && self.time >= self.band.snap_until
            {
                let (a, b) = self.band_targets();
                let bd = &mut self.band;
                bd.active = true;
                bd.a = a;
                bd.b = b;
                bd.tgt_a = a;
                bd.tgt_b = b;
                bd.from_a = a;
                bd.from_b = b;
                bd.vel_a = Vec2::ZERO;
                bd.vel_b = Vec2::ZERO;
                bd.width = (b - a).length();
                bd.history.clear();
                bd.widen_rate = 0.0;
                bd.history.push_back((self.time, bd.width));
            }
            return;
        }
        let bd = &mut self.band;
        let na = bd.from_a.lerp(bd.tgt_a, frac);
        let nb = bd.from_b.lerp(bd.tgt_b, frac);
        bd.vel_a = (na - bd.a) / h;
        bd.vel_b = (nb - bd.b) / h;
        bd.a = na;
        bd.b = nb;
        bd.width = (nb - na).length();
        bd.history.push_back((self.time, bd.width));
        let cutoff = self.time - self.t.widen_window as f64;
        while bd.history.len() > 1 && bd.history[0].0 < cutoff - h as f64 * 0.5 {
            bd.history.pop_front();
        }
        // Widen rate: the steepest chord (>= widen_min_span long) of the width over the
        // last widen_window seconds, ending now. A plain 100 ms average could never
        // exceed (slack_width - min_width) / 0.1 = 1.6 at the moment the width crosses
        // slack_width, so snapping would be unreachable; the steepest chord keeps
        // "measured over the last 100 ms" while making a hard yank register.
        let mut rate = 0.0f32;
        let mut have = false;
        for &(t0, w0) in bd.history.iter() {
            let span = (self.time - t0) as f32;
            if span + 1.0e-6 >= self.t.widen_min_span {
                let r = (bd.width - w0) / span;
                if !have || r > rate {
                    rate = r;
                    have = true;
                }
            }
        }
        bd.widen_rate = if have { rate } else { 0.0 };
    }

    /// Ride position of a held ball on the (sagging) band.
    fn ride_pos(&self, c: &Caught) -> Vec2 {
        let (a, b) = (self.band.a, self.band.b);
        let Some(fr) = frame(a, b) else { return a };
        let e = smoothstep(c.ease_t / self.t.sag_ease);
        let chord = a + fr.u * (fr.len * c.s);
        chord + fr.n * (self.t.ball_radius * (1.0 - e)) - Vec2::new(0.0, c.sag_target * e)
    }

    /// Release a held ball below the band, moving straight down at `release_speed`.
    fn release_ball(&mut self, i: usize, a: Vec2, b: Vec2) {
        let r = self.t.ball_radius;
        let down = Vec2::new(0.0, -self.t.release_speed);
        let ball = &mut self.balls[i];
        ball.caught = None;
        ball.vel = down;
        if let Some(fr) = frame(a, b) {
            let d = fr.n.dot(ball.pos - a);
            let limit = -(r + CONTACT_EPS);
            if d > limit {
                ball.pos -= fr.n * (d - limit);
            }
        }
    }

    /// Snap the band: release every held ball at (0, -min_ball_speed), take the band
    /// offline for `snap_cooldown` and say why.
    fn snap_band(&mut self, reason: SnapReason, ev: &mut Vec<FieldEvent>) {
        let (a, b) = (self.band.a, self.band.b);
        let ball = self.held_index().map(|i| self.balls[i].id);
        for i in self.held_row() {
            let id = self.balls[i].id;
            self.release_ball(i, a, b);
            ev.push(FieldEvent::Snapped { id });
        }
        self.band.active = false;
        self.band.widen_rate = 0.0;
        self.band.history.clear();
        self.band.snap_until = self.time + self.t.snap_cooldown as f64;
        self.band.rearm_wait = true;
        ev.push(FieldEvent::BandSnapped { reason, ball });
    }

    /// Full stretch: a requested width of `max_width` or more snaps the band,
    /// ball or no ball. Never while the band is offline.
    fn update_stretch(&mut self, ev: &mut Vec<FieldEvent>) {
        if !self.band.active {
            return;
        }
        let level = self.stretch_level();
        self.near_snap_peak = self.near_snap_peak.max(level);
        if self.requested_width() >= self.t.max_width {
            self.snap_band(SnapReason::Stretched, ev);
        }
    }

    fn update_held(&mut self, ev: &mut Vec<FieldEvent>) {
        if !self.band.active {
            return;
        }
        let row = self.held_row();
        if row.is_empty() {
            return;
        }
        let h = self.t.sim_step;
        let (a, b) = (self.band.a, self.band.b);
        let rate = self.band.widen_rate;
        let width = self.band.width;
        let mut held_time = 0.0;
        for &i in &row {
            if let Some(c) = self.balls[i].caught.as_mut() {
                c.held_time += h as f64;
                c.ease_t += h;
                held_time = c.held_time;
            }
        }
        let warn_start = self.t.near_snap_frac * self.t.snap_rate;
        let level = ((rate - warn_start) / (self.t.snap_rate - warn_start)).clamp(0.0, 1.0);
        self.near_snap_peak = self.near_snap_peak.max(level).max(self.hold_level(held_time));

        if rate > self.t.snap_rate {
            self.snap_band(SnapReason::Rate, ev);
        } else if held_time >= self.t.hold_snap as f64 - 1.0e-6 {
            self.snap_band(SnapReason::Held, ev);
        } else if width >= self.t.slack_width {
            let Some(fr) = frame(a, b) else { return };
            // Holding charges the shot: the launch speed and its cap both rise by the
            // same factor, so a power shot is still judged by `power_threshold`.
            let charge = self.charge_of(held_time);
            let boost = 1.0 + self.t.hold_bonus * charge;
            let speed = (self.t.fire_base + self.t.fire_per_rate * rate.max(0.0))
                .min(self.t.max_fire_speed)
                * boost;
            let owner = self.owner;
            let r = self.t.ball_radius;
            let power = speed >= self.t.power_threshold;
            let shots = match row[..] {
                [i] => {
                    let s = self.balls[i].caught.map_or(0.5, |c| c.s);
                    let chord = a + fr.u * (fr.len * s);
                    let vel = enforce_min_vertical(fr.n * speed, self.t.min_vertical_frac, 1.0);
                    vec![(chord + fr.n * (r + CONTACT_EPS), vel)]
                }
                _ => {
                    self.volley = (row.iter().map(|&i| self.balls[i].id).collect(), VOLLEY_SECS);
                    self.volley(&row, &fr, speed)
                }
            };
            for (&i, (pos, vel)) in row.iter().zip(shots) {
                let ball = &mut self.balls[i];
                ball.caught = None;
                ball.pos = pos;
                ball.vel = vel;
                ball.on_band = true;
                ball.power = power;
                ball.last_hitter = Some(owner);
                ev.push(FieldEvent::Fired { id: ball.id, power, speed, widen_rate: rate, charge });
            }
        } else {
            self.settle_row(&row, h);
            let mut fallen = Vec::new();
            for &i in &row {
                let Some(c) = self.balls[i].caught else { continue };
                let pos = self.ride_pos(&c);
                let ball = &mut self.balls[i];
                ball.vel = (pos - ball.pos) / h;
                ball.pos = pos;
                if pos.y < 0.0 {
                    fallen.push(ball.id);
                    ev.push(FieldEvent::GoalConceded { id: ball.id, last_hitter: ball.last_hitter });
                }
            }
            self.balls.retain(|b| !fallen.contains(&b.id));
        }
    }

    fn update_free_balls(&mut self, h: f32, real_h: f32, ev: &mut Vec<FieldEvent>) {
        // Wells pull in proportion to their fade; the hole pulls in proportion to its
        // fade and sinks only when fully open.
        let obstacles = if self.balls.iter().any(|b| b.caught.is_none()) {
            Obstacles { wells: self.wells(), hole: self.hole() }
        } else {
            Obstacles::default()
        };
        let mut i = 0;
        while i < self.balls.len() {
            if self.balls[i].caught.is_some() {
                i += 1;
                continue;
            }
            let mut ball = self.balls[i].clone();
            let keep = self.move_ball(&mut ball, &obstacles, h, real_h, ev);
            if keep {
                self.balls[i] = ball;
                i += 1;
            } else {
                self.balls.remove(i);
            }
        }
    }

    /// Advance one free ball by `h` of its own (handicap) time while the band
    /// moves `real_h` (one real sub-step). Returns false if the ball left the field.
    fn move_ball(
        &mut self,
        ball: &mut Ball,
        obstacles: &Obstacles,
        h: f32,
        real_h: f32,
        ev: &mut Vec<FieldEvent>,
    ) -> bool {
        let mut t = self.t.clone();
        // Keep the entire advertised 360-degree launch direction until first contact.
        // So may a ball being turned back to the band, which has to pass through level.
        if self.arcade.as_ref().is_some_and(|a| a.outbound.contains(&ball.id) || a.steered.contains(&ball.id)) {
            t.min_vertical_frac=0.0;
        }
        let r = t.ball_radius;

        // Wells, the dimension hole and any fixed planets: bend (and, for the hole,
        // sink below). Slingshot: pulled harder while approaching, flung out on the
        // way away.
        let mut acc = Vec2::ZERO;
        let (mut near_well, mut near_hole, mut near_planet) = (false, false, false);
        let pull = |pos: Vec2, ball: &Ball| -> Option<Vec2> {
            let d = pos - ball.pos;
            let dist = d.length();
            if dist <= LEN_EPS {
                return None;
            }
            let slingshot = if ball.vel.dot(d) > 0.0 { t.gravity_in } else { t.gravity_out };
            Some(d / dist * (slingshot * t.well_gravity / (dist * dist + t.well_softening)))
        };
        for w in &obstacles.wells {
            if w.fade > 0.0 && ball.pos.distance(w.pos) < w.influence {
                if let Some(a) = pull(w.pos, ball) {
                    acc += a * w.fade;
                    near_well = true;
                }
            }
        }
        // The hole acts only on upfield balls; falling balls pass beneath it.
        if let Some(hole) = obstacles.hole.filter(|_| ball.vel.y > 0.0) {
            if hole.fade > 0.0 && ball.pos.distance(hole.pos) < t.influence_for(1) {
                if let Some(a) = pull(hole.pos, ball) {
                    acc += a * hole.fade;
                    near_hole = true;
                }
            }
        }
        for p in &self.layout.planets {
            if ball.pos.distance(p.pos) < p.influence_radius {
                if let Some(a) = pull(p.pos, ball) {
                    acc += a;
                    near_planet = true;
                }
            }
        }
        if near_well && !ball.in_well {
            ev.push(FieldEvent::WellBend { id: ball.id });
        }
        if near_hole && !ball.in_hole {
            ev.push(FieldEvent::HoleBend { id: ball.id });
        }
        if near_planet && !ball.in_planet {
            ev.push(FieldEvent::PlanetBend { id: ball.id });
        }
        ball.in_well = near_well;
        ball.in_hole = near_hole;
        ball.in_planet = near_planet;
        ball.vel += acc * h;
        ball.vel = constrain_free(ball.vel, &t, None);

        let start = ball.pos;
        let band_frame = if self.band.active { frame(self.band.a, self.band.b) } else { None };
        let slack = self.band.width < t.catch_width();
        let holding = self.held_index().is_some();
        let overcharged = self.band.overcharged && !holding;
        let band_vel = (self.band.vel_a + self.band.vel_b) * 0.5;
        // How far the band moved over this real sub-step at the point nearest the
        // ball: its ends move independently, so a tilting band moves faster at one end.
        let mut shift = band_frame.as_ref().map_or(Vec2::ZERO, |fr| {
            let s = (fr.u.dot(ball.pos - self.band.a) / fr.len).clamp(0.0, 1.0);
            self.band.vel_a.lerp(self.band.vel_b, s) * real_h
        });

        // Band collisions (continuous), swept in the frame of the band where it is
        // now (already moved this sub-step): it started `shift` back, so relative to
        // it the ball started at `ball.pos + shift` and moves by its own path less the
        // band's. After a hit the band still has the rest of its shift to make, so the
        // rest of the step is swept the same way.
        let mut remaining = h;
        for _ in 0..MAX_COLLISIONS {
            let Some(fr) = band_frame.as_ref() else { break };
            let q0 = ball.pos + shift;
            let disp = ball.pos + ball.vel * remaining - q0;
            let Some(hit) = sweep_band(self.band.a, self.band.b, fr, q0, disp, r) else {
                ball.pos += ball.vel * remaining;
                remaining = 0.0;
                break;
            };
            shift *= 1.0 - hit.t;
            ball.pos = hit.pos + hit.push * CONTACT_EPS - shift;
            remaining *= 1.0 - hit.t;
            let nrm = if hit.face { fr.n } else { hit.push };
            if ball.on_band {
                // Not separated since its last contact: one contact per approach, so
                // the band only carries it: it keeps to the band's upfield
                // side and takes the band's own speed along the normal there. No
                // event, gain, swing, catch or split; never past `max_ball_speed`.
                let band_n = self.band.vel_a.lerp(self.band.vel_b, hit.s).dot(nrm);
                let v = ball.vel + nrm * (band_n - ball.vel.dot(nrm)).max(0.0);
                ball.vel = if v.length() > t.max_ball_speed { v.normalize() * t.max_ball_speed } else { v };
                // It rides the band to the end of the sub-step: the rest of its path
                // in the band's frame, less any part of it into the band.
                let rest = ball.vel * remaining - shift;
                ball.pos += ball.vel * remaining - nrm * rest.dot(nrm).min(0.0);
                remaining = 0.0;
                break;
            }
            // A band holding a ball takes in any other that lands on it, whatever its width.
            if (slack || holding) && !overcharged {
                let v_rel = ball.vel - band_vel;
                let v_rel_speed = ball.vel.length();
                let vn = (-v_rel.dot(fr.n)).max(0.0);
                let sag = (t.sag_per_speed * vn).min(t.sag_max);
                let (sag, held_time) = self.share_charge().unwrap_or((sag, 0.0));
                ball.caught = Some(Caught { s: hit.s, ease_t: 0.0, held_time, sag_target: sag });
                ball.vel = Vec2::ZERO;
                ball.power = false;
                ball.last_hitter = Some(self.owner);
                ball.touched = self.extras.must_touch;
                ev.push(FieldEvent::Caught { id: ball.id, sag, pos: hit.pos, speed_in: v_rel_speed });
                return true;
            }
            let speed_in = ball.vel.length();
            let v = band_bounce_velocity(ball.vel, nrm, band_vel, self.band.width, &t);
            // Past SPLIT_N_MAX splits the counter would wrap into ids already used
            // (the host refuses those): the field stops splitting and the ball
            // bounces as a taut band would (never a catch). Unreachable in play.
            if overcharged && self.split_n < SPLIT_N_MAX {
                // Overcharged band: split. Both halves leave at the speed this bounce
                // would have had, either side of the band normal at split_angle plus a
                // little random each.
                let speed = constrain_free(v, &t, Some(1.0)).length();
                let spread = t.split_angle_jitter_deg.max(0.0);
                let ang_p = (t.split_angle_deg + self.rng.gen_range(0.0..=spread)).to_radians();
                let ang_c = (t.split_angle_deg + self.rng.gen_range(0.0..=spread)).to_radians();
                let dir = |a: f32| {
                    let (s, c) = a.sin_cos();
                    let d = fr.n * c + (-fr.u) * s;
                    enforce_min_vertical(d * speed, t.min_vertical_frac, 1.0)
                };
                let (v_parent, v_child) = (dir(ang_p), dir(-ang_c));
                let off = fr.u * (r + CONTACT_EPS);
                // Place the pair as a unit: push the hit point off the band line,
                // then keep the midpoint far enough from the walls that both
                // halves fit, so a split next to a wall never squeezes them
                // together (they would overlap, and could fuse straight back).
                let mut mid = ball.pos;
                let d = fr.n.dot(mid - self.band.a);
                if d < r + CONTACT_EPS {
                    mid += fr.n * (r + CONTACT_EPS - d);
                }
                let reach = r + off.x.abs();
                mid.x = mid.x.clamp(reach, (t.field_w - reach).max(reach));
                // The clamp slides the pair along x, which on a steep band moves it
                // back towards the band line: lift it straight up (x stays put) until
                // both halves, which share the midpoint's distance, are clear again.
                let d = fr.n.dot(mid - self.band.a);
                if d < r + CONTACT_EPS && fr.n.y > 0.05 {
                    mid.y += (r + CONTACT_EPS - d) / fr.n.y;
                }
                #[cfg(test)]
                {
                    self.last_placement = Some((mid - off, mid + off));
                }
                let hit_pos = ball.pos;
                let child_id = self.mint_split_id();
                let child = Ball {
                    id: child_id,
                    family: ball.family,
                    pos: mid + off,
                    vel: v_child,
                    power: ball.power,
                    last_hitter: Some(self.owner),
                    caught: None,
                    in_well: false,
                    in_hole: false,
                    in_planet: false,
                    in_rings: 0,
                    immune: None,
                    portal_immune: None,
                    on_band: true,
                    touched: self.extras.must_touch,
                };
                // Placed against the band where it is now; the parent still has the
                // rest of this sub-step to move in the band's frame.
                ball.pos = mid - off - shift;
                ball.vel = v_parent;
                ball.on_band = true;
                ball.last_hitter = Some(self.owner);
                ball.touched = self.extras.must_touch;
                let family = ball.family;
                self.spawned.push(child);
                ev.push(FieldEvent::Split { parent: ball.id, child: child_id, family, pos: hit_pos });
                continue;
            }
            ball.vel = constrain_free(v, &t, Some(1.0));
            ball.on_band = true;
            ball.power = false;
            ball.last_hitter = Some(self.owner);
            ball.touched = self.extras.must_touch;
            ev.push(FieldEvent::BandBounce {
                id: ball.id,
                speed: ball.vel.length(),
                pos: ball.pos,
                speed_in,
                width: self.band.width,
                swing: band_vel.dot(nrm),
            });
        }
        if remaining > 0.0 {
            ball.pos += ball.vel * remaining;
        }
        if ball.on_band
            && (band_frame.is_none()
                || dist_point_segment(ball.pos, self.band.a, self.band.b) > SEPARATED_RADII * r)
        {
            ball.on_band = false;
        }

        // The hole's sink (fully open, upfield balls only): did the path pass over
        // the centre? A copy that just came out of this hole is immune until it has
        // left the sink radius (this whole step's path, so the step that leaves is still safe).
        if let Some((window, centre)) = ball.immune {
            if dist_point_segment(centre, start, ball.pos) > t.well_sink_radius {
                ball.immune = None;
            } else if obstacles.hole.is_none_or(|h| h.window != window) {
                // The hole it came out of is gone: nothing to be immune from.
                ball.immune = None;
            }
        }
        if let Some(hole) = obstacles.hole.filter(|h| h.is_open && ball.vel.y > 0.0) {
            let immune = ball.immune.is_some_and(|(window, _)| window == hole.window);
            if !immune && dist_point_segment(hole.pos, start, ball.pos) <= t.well_sink_radius {
                ev.push(FieldEvent::BallExited {
                    id: ball.id,
                    via: Exit::Dimension { window: hole.window },
                    velocity: ball.vel,
                    power: ball.power,
                    last_hitter: ball.last_hitter,
                    family: ball.family,
                });
                return false;
            }
        }

        // Portals (Arcade): a path through one sinks the ball. A ball that came out of a
        // portal is immune to it until its whole step's path is outside the radius.
        if let Some((index, centre)) = ball.portal_immune {
            let gone = self.extras.portals.get(index as usize).is_none_or(|p| p.pos != centre);
            let radius = self.extras.portals.get(index as usize).map_or(0.0, |p| p.radius);
            if gone || dist_point_segment(centre, start, ball.pos) > radius {
                ball.portal_immune = None;
            }
        }
        for (i, p) in self.extras.portals.iter().enumerate() {
            if ball.portal_immune.is_some_and(|(j, _)| j as usize == i) {
                continue;
            }
            if self.arcade.is_some() && ev.iter().any(|e| matches!(e, FieldEvent::PortalSunk { portal, .. } if *portal as usize == i)) { continue; }
            if dist_point_segment(p.pos, start, ball.pos) <= p.radius {
                ev.push(FieldEvent::PortalSunk { portal: i.min(255) as u8, ball: ball.id, speed: ball.vel.length() });
                return false;
            }
        }

        // Bumpers: a ghost's, then the level's static ones (same reflection). A ball going
        // through one it broke meets the next on the same line.
        let roof_line = self.top() - r;
        // What a rock feels: the ball as it crosses the field, on its handicap. Gravity can
        // push one past the fastest shot, which no other field would accept a chunk of.
        let pace = (self.handicap as f32 / 10.0).min(1.0);
        let breaker = |v: Vec2| (v * pace).clamp_length_max(t.max_arrival_speed());
        for bp in &self.bumpers {
            if self.placed_hp(bp.serial) == 0 { continue; }
            let (from, incoming) = (ball.pos, ball.vel);
            if bumper_reflect(ball, bp.pos, t.bumper_radius, Vec2::ZERO, &t) {
                if let Some(a) = &mut self.asteroids {
                    if let Some(i) = a.placed(bp.serial) {
                        match a.hit(i, ball, incoming, breaker(incoming), roof_line) {
                            Knock::Nothing => continue,
                            Knock::Held => {}
                            // The rock is gone, so nothing turned the ball or pushed it out.
                            Knock::Broke(spare) if spare >= GOES_THROUGH => (ball.pos, ball.vel) = (from, incoming),
                            Knock::Broke(_) => {}
                        }
                    }
                }
                ball.last_hitter = Some(bp.by);
                ev.push(FieldEvent::BumperHit { id: ball.id, by: bp.by });
            }
        }
        for (i, bp) in self.extras.bumpers.iter().enumerate() {
            if self.rock_hp(i) == 0 { continue; }
            let (from, incoming) = (ball.pos, ball.vel);
            if bumper_reflect(
                ball,
                bp.pos_at(self.time),
                bp.radius,
                bp.vel_at(self.time),
                &t,
            ) {
                if let Some(state) = &mut self.asteroids {
                    match state.hit(i, ball, incoming, breaker(incoming), roof_line) {
                        Knock::Nothing => continue,
                        Knock::Held => {}
                        Knock::Broke(spare) if spare >= GOES_THROUGH => (ball.pos, ball.vel) = (from, incoming),
                        Knock::Broke(_) => {}
                    }
                }
                if let Some(a) = &mut self.arcade {
                    a.impacts.push((ball.id, i as u8, incoming.length()));
                }
                ev.push(FieldEvent::StaticBumperHit { id: ball.id, bumper: i.min(255) as u8 });
            }
        }

        // Target rings: a free ball whose path enters one fires once per pass.
        if !self.extras.rings.is_empty() {
            let mut inside = ball.in_rings;
            for (i, ring) in self.extras.rings.iter().enumerate() {
                let hit = ball.caught.is_none() && dist_point_segment(ring.pos_at(self.time), start, ball.pos) <= ring.radius;
                if hit && inside & (1 << i) == 0 {
                    ev.push(FieldEvent::TargetHit { id: ring.id, ball: ball.id });
                }
                if hit {
                    inside |= 1 << i;
                } else {
                    inside &= !(1 << i);
                }
            }
            ball.in_rings = inside;
        }

        // Side walls.
        let mut wall = false;
        if ball.pos.x < r {
            ball.pos.x = r + (r - ball.pos.x);
            ball.vel.x = ball.vel.x.abs();
            wall = true;
        } else if ball.pos.x > t.field_w - r {
            ball.pos.x = (t.field_w - r) - (ball.pos.x - (t.field_w - r));
            ball.vel.x = -ball.vel.x.abs();
            wall = true;
        }
        // A ball the band has not touched yet does not leave again: it comes off the top edge.
        if self.extras.must_touch && !ball.touched && ball.vel.y > 0.0 && ball.pos.y > self.top() - r {
            ball.pos.y = self.top() - r;
            // A ball going (nearly) straight up is turned a little, or it could hop between the
            // edge and the bumper for ever.
            let speed = ball.vel.length();
            let mut x = ball.vel.x / ball.vel.length().max(LEN_EPS);
            if x.abs() < 0.15 {
                x = if ball.id % 2 == 0 { 0.15 } else { -0.15 };
            }
            ball.vel = Vec2::new(x, -(1.0 - x * x).max(0.0).sqrt()) * speed;
            wall = true;
        }
        // Top edge: a lane per opponent (a Duel has the one lane), or a wall when
        // there is nobody to send to.
        if let Some((index, slot)) = self.layout.lane_at(ball.pos.x, t.field_w).filter(|_| ball.pos.y >= t.field_h) {
            ev.push(FieldEvent::BallExited {
                id: ball.id,
                via: Exit::Lane {
                    slot,
                    x: ball.pos.x,
                    index: index.min(255) as u8,
                    count: self.layout.lanes.len().min(255) as u8,
                },
                velocity: ball.vel,
                power: ball.power,
                last_hitter: ball.last_hitter,
                family: ball.family,
            });
            return false;
        }
        let top = self.top();
        if self.layout.lanes.is_empty() && ball.pos.y > top - r {
            if let Some(a) = &mut self.arcade {
                if self.asteroids.as_mut().is_none_or(|state| state.roof_hit(ball.id, Vec2::new(ball.pos.x, top - r), r)) {
                    a.roofs.push((ball.id, ball.vel.length()));
                }
            }
            if self.extras.ceiling.is_some() {
                // A roof that came down on the ball pushes it down, never traps it.
                ball.pos.y = top - r;
            } else {
                ball.pos.y = (top - r) - (ball.pos.y - (top - r));
            }
            ball.vel.y = -ball.vel.y.abs();
            wall = true;
        }
        // Floor and shot angle again after the walls and bumpers. A band
        // hit has already set an upfield direction, which this keeps.
        ball.vel = constrain_free(ball.vel, &t, None);
        if wall {
            ev.push(FieldEvent::WallBounce { id: ball.id, pos: ball.pos });
        }

        // Goal line.
        if ball.pos.y < 0.0 {
            ev.push(FieldEvent::GoalConceded { id: ball.id, last_hitter: ball.last_hitter });
            return false;
        }
        true
    }

    /// Compact snapshot for the lossy channel.
    pub fn snapshot(&self) -> FieldSnapshot {
        let v = self.band_view();
        let band = match v.state {
            BandState::None | BandState::Cooldown => None,
            s => Some(BandSnap { a: v.a, b: v.b, state: s, sag: v.sag }),
        };
        FieldSnapshot {
            owner: self.owner,
            time_ms: (self.time * 1000.0) as u32,
            balls: self
                .balls
                .iter()
                .map(|b| BallSnap {
                    id: b.id,
                    pos: b.pos,
                    vel: b.vel,
                    power: b.power,
                    held: b.caught.is_some(),
                })
                .collect(),
            band,
            rocks: crate::RockFrame::capture(self.layout.seed, self.asteroids.as_ref()),
        }
    }

    /// Everything a renderer needs to draw the band this frame.
    pub fn band_view(&self) -> BandView {
        let state = self.band_state();
        let bd = &self.band;
        let held = self.held_index();
        let caught = held.and_then(|i| self.balls[i].caught);
        let held_ball = held.map(|i| self.balls[i].id);
        let sag = caught
            .map(|c| c.sag_target * smoothstep(c.ease_t / self.t.sag_ease))
            .unwrap_or(0.0);
        let near_snap = {
            let held_level = caught.map_or(0.0, |c| {
                let ws = self.t.near_snap_frac * self.t.snap_rate;
                let rate = ((bd.widen_rate - ws) / (self.t.snap_rate - ws)).clamp(0.0, 1.0);
                rate.max(self.hold_level(c.held_time))
            });
            held_level.max(self.stretch_level())
        };
        let hold_charge = caught.map_or(0.0, |c| self.charge_of(c.held_time));
        let (cooldown_frac, show_ends) = match state {
            BandState::Cooldown if self.t.lift_cooldown > 0.0 => {
                // Keep the ends where the band was: zeroed ends drew the emitters and
                // the thumb tethers at the field's bottom-left corner.
                (((bd.lift_until - self.time) as f32 / self.t.lift_cooldown).clamp(0.0, 1.0), true)
            }
            BandState::Snapped if self.t.snap_cooldown > 0.0 => {
                (((bd.snap_until - self.time) as f32 / self.t.snap_cooldown).clamp(0.0, 1.0), true)
            }
            _ => (0.0, bd.active),
        };
        let (a, b) = if show_ends { (bd.a, bd.b) } else { (Vec2::ZERO, Vec2::ZERO) };
        let mut points = Vec::new();
        if bd.active {
            let depth = match state {
                BandState::Holding => sag,
                // An overcharged band never catches: straight, no idle sag.
                BandState::Overcharged => 0.0,
                _ if bd.width < self.t.catch_width() => {
                    self.t.idle_sag * (1.0 - bd.width / self.t.slack_width)
                }
                _ => 0.0,
            };
            // Level under every held ball; the stretch grows as one that joins settles in.
            let s = caught.map_or(0.5, |c| c.s);
            let (mut lo, mut hi) = (s, s);
            for c in self.balls.iter().filter_map(|b| b.caught) {
                let reach = s + (c.s - s) * smoothstep(c.ease_t / self.t.sag_ease);
                lo = lo.min(reach);
                hi = hi.max(reach);
            }
            for k in 0..BAND_SAMPLES {
                let u = k as f32 / (BAND_SAMPLES - 1) as f32;
                let p = bd.a.lerp(bd.b, u) - Vec2::new(0.0, depth * sag_profile(u, lo, hi));
                points.push(p);
            }
        }
        BandView {
            state,
            a,
            b,
            points,
            width: if bd.active { bd.width } else { 0.0 },
            tension: if bd.active { (bd.width / self.t.max_width).clamp(0.0, 1.0) } else { 0.0 },
            near_snap,
            hold_charge,
            sag,
            held_ball,
            cooldown_frac,
            charge: if !bd.active || held.is_some() {
                0.0
            } else if bd.overcharged {
                1.0
            } else if self.t.overcharge_time > 0.0 {
                (bd.charge_t / self.t.overcharge_time).clamp(0.0, 1.0)
            } else {
                0.0
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{FieldLayout, Mode};

    fn bot_arrow(speed: f32, x: f32) -> crate::ShardExit {
        crate::ShardExit {
            epoch: 0, from: 1, to: 0, lane: (0,1), x,
            source: crate::RockSource::Ghost(2), placement: 1, index: 0,
            velocity: Vec2::Y * speed, power: if speed > 2.0 { 5 } else { 1 }, secondary: false,
        }
    }

    /// The same controller in two fields, one with fragments coming down on its band.
    #[test]
    fn a_bot_plays_the_same_whatever_fragments_fly_at_it() {
        use crate::{BotController, BotTuning};
        for hz in [30,60] {
            let dt = 1.0 / hz as f32;
            for skill in [0.0,0.25,0.5,0.75,1.0,1.25] {
                for (speed,x) in [(2.4,0.5),(0.8,0.5),(0.315,0.5),(0.315,0.05)] {
                    let mut s = FieldSim::new(FieldLayout::new(Mode::Party,vec![1]),Tunables::default(),0);
                    s.enable_match_asteroids();
                    s.spawn_ball_at(5,Vec2::new(0.3,1.9),Vec2::new(0.2,-0.9),None);
                    let mut calm = s.clone();
                    let mut bot = BotController::with_tuning(BotTuning::at_skill(skill),41);
                    let mut control = bot.clone();
                    for _ in 0..hz {
                        for (sim,bot) in [(&mut s,&mut bot),(&mut calm,&mut control)] {
                            let hands = bot.update(sim,dt);
                            sim.set_touches(&hands);
                            sim.step(dt);
                        }
                    }
                    // One from the other field, and one of a rock of its own close above the band.
                    assert!(s.warn_shard(bot_arrow(speed,x),1));
                    let v = s.band_view();
                    s.asteroids_mut().inject((v.a+v.b)*0.5+Vec2::Y*0.1,-Vec2::Y*speed,false);
                    let mut pops = 0;
                    for _ in 0..8*hz {
                        let hands = bot.update(&s,dt);
                        assert_eq!(hands,control.update(&calm,dt),"{hz} {skill} {speed}");
                        s.set_touches(&hands);
                        calm.set_touches(&hands);
                        assert_eq!(s.step(dt),calm.step(dt));
                        assert_eq!(s.band_view(),calm.band_view());
                        assert!(!matches!(s.band_state(),BandState::Cooldown | BandState::Snapped));
                        pops += s.shard_pops().iter().filter(|p| p.1 < dt - 1e-4).count();
                    }
                    assert_eq!(serde_json::to_vec(&bot).unwrap(),serde_json::to_vec(&control).unwrap());
                    assert!(!s.shards_live());
                    assert!(pops >= 1 && pops <= 2,"{hz} {skill} {speed} {x}: {pops}");
                }
            }
        }
    }

    /// The band sweeps up into a fragment, or a fragment rises into a still band, or just
    /// past the end of it: each meets it on the very tick their paths cross.
    #[test]
    fn a_fragment_is_spent_on_the_tick_it_meets_a_moving_band() {
        for hz in [30,60] {
            for (from,past,hit) in [(0.35,false,Some(6)),(0.5,false,Some(1)),(0.5,true,None)] {
                let mut s = FieldSim::new(FieldLayout::new(Mode::Party,vec![1]),Tunables::default(),0);
                s.enable_match_asteroids();
                let hands = |y: f32| [Vec2::new(0.2,y-0.05),Vec2::new(0.8,y-0.05)];
                s.set_touches(&hands(from));
                for _ in 0..hz { s.step(1.0 / hz as f32); }
                let v = s.band_view();
                assert!((v.a.y-from).abs() < 1e-5);
                // One thousandth beyond the .009 contact radius at the end of the band.
                let start = if past { v.b + Vec2::X*0.010 } else { (v.a+v.b)*0.5 } - Vec2::Y*0.016;
                s.asteroids_mut().inject(start,Vec2::Y*3.2,false);
                s.set_touches(&hands(0.5));
                let n = 120 / hz;
                let (mut contact,mut gone) = (None,None);
                for tick in 1..=60 {
                    let k = (tick-1) % n + 1;
                    let events = s.arcade_step(k==1,k as f32 / n as f32);
                    assert!(events.is_empty(),"{events:?}");
                    if contact.is_none() && !s.shard_pops().is_empty() { contact = Some(tick); }
                    if gone.is_none() && !s.shards_live() { gone = Some(tick); }
                }
                assert_eq!(contact,hit,"{hz} {from} {past}");
                // Past the band it flies on to the top edge.
                assert_eq!(gone,Some(hit.unwrap_or(57)),"{hz} {from} {past}");
                assert!(matches!(s.band_state(),BandState::Taut));
            }
        }
    }

    fn shard_field(steps: usize) -> FieldSim {
        let mut s = FieldSim::new(FieldLayout::new(Mode::Duel, vec![1]), Tunables::default(), 0);
        s.enable_local_asteroids(73);
        s.set_touches(&[Vec2::new(0.4,0.25),Vec2::new(0.6,0.25)]);
        for _ in 0..steps { s.step(1.0/120.0); }
        s
    }

    fn chip(s: &mut FieldSim, speed: f32, child: bool) {
        let v = s.band_view();
        let p = v.points[v.points.len()/2];
        let dy = if speed.abs() < 1.0 { 0.0 } else { speed.signum()*0.016 };
        s.asteroids.as_mut().unwrap().inject(p - Vec2::Y*dy, Vec2::Y*speed, child);
    }

    #[test]
    fn shard_crosses_once_warns_from_receipt_and_reaches_the_opposing_band() {
        let h = 1.0/120.0;
        for child in [false,true] {
            let mut sender = FieldSim::new(FieldLayout::new(Mode::Party,vec![2]),Tunables::default(),0);
            sender.enable_match_asteroids();
            sender.asteroids.as_mut().unwrap().inject(Vec2::new(0.48,1.99),Vec2::Y*2.2,child);
            sender.step(h);
            let exits = sender.take_shard_exits(false);
            assert_eq!(exits.len(),1);
            let e = exits[0];
            assert_eq!((e.from,e.to,e.secondary),(0,2,child));
            assert!(!sender.shards_live());
            assert!(sender.take_shard_exits(false).is_empty());
            for pinch in [false,true] {
                let mut s = FieldSim::new(FieldLayout::new(Mode::Party,vec![0]),Tunables::default(),2);
                s.enable_match_asteroids();
                assert!(s.warn_shard(e,1));
                assert!(!s.warn_shard(e,1));
                s.step(0.10);
                let (p,d,progress) = s.shard_warnings().next().unwrap();
                assert!((p.x-0.52).abs() < 0.00001 && d.y < -0.99);
                assert_eq!(progress,0.0);
                let mut popped = false;
                let mut launched = false;
                for tick in 0..180 {
                    let width = if pinch && tick >= 30 { 0.1 } else { 0.29 };
                    s.set_touches(&[Vec2::new(0.5-width,0.25),Vec2::new(0.5+width,0.25)]);
                    let ev = s.step(h);
                    if tick < 78 { assert_eq!(s.chip_views().count(),0); }
                    launched |= s.chip_views().next().is_some();
                    popped |= !s.shard_pops().is_empty();
                    assert!(!ev.iter().any(|e| matches!(e,FieldEvent::BandSnapped { .. })));
                    assert!(s.take_shard_exits(false).is_empty());
                }
                assert!(launched && popped && !s.shards_live());
                assert_eq!(s.band_state(),if pinch { BandState::Overcharged } else { BandState::Taut });
                assert_eq!(s.splits_minted(),0);
            }
        }
    }

    #[test]
    fn a_slow_chunk_crosses_both_fields_or_burns_out_on_its_own() {
        let h = 1.0/120.0;
        let fields = || [0,2].map(|i| {
            let mut s = FieldSim::new(FieldLayout::new(Mode::Party,vec![2-i]),Tunables::default(),i);
            s.enable_match_asteroids();
            s
        });
        // All the way up from just over the floor, in just under the longest flight.
        let [mut sender, mut s] = fields();
        sender.asteroids_mut().inject(Vec2::new(0.48,0.01),Vec2::Y*0.58,false);
        let mut ticks = 0;
        let e = loop {
            sender.step(h);
            ticks += 1;
            if let Some(&e) = sender.take_shard_exits(false).first() { break e; }
            sender.validate_checkpoint().unwrap();
            assert!(sender.shards_live() && ticks < 420, "lost after {ticks}");
        };
        assert!((ticks as f32*h - 1.99/0.58).abs() < 0.02);
        assert!(!sender.shards_live());
        // It falls at its own pace, warned of in full, all the way to the floor.
        assert!(s.warn_shard(e,1));
        s.step(0.0);
        let mut lowest = 2.0f32;
        let mut ticks = 0;
        while s.shards_live() {
            s.step(h);
            s.validate_checkpoint().unwrap();
            ticks += 1;
            assert!(ticks < 600);
            if let Some(c) = s.chip_views().next() {
                assert!((c.velocity + Vec2::Y*0.58).length() < 1e-5 && (c.pos.x-0.52).abs() < 1e-5);
                assert_eq!((c.heading,c.placement,c.index),(None,e.placement,e.index));
                lowest = lowest.min(c.pos.y);
            }
        }
        assert!(lowest < 0.01);
        assert!((ticks as f32*h - 0.65 - 2.0/0.58).abs() < 0.04, "{ticks}");
        assert!(s.take_shard_exits(false).is_empty());

        // Slower still, the same flight burns out short of the edge.
        let [mut sender, _] = fields();
        sender.asteroids_mut().inject(Vec2::new(0.48,0.01),Vec2::Y*0.5,false);
        for _ in 0..421 { sender.step(h); }
        assert!(!sender.shards_live() && sender.take_shard_exits(false).is_empty());
    }

    #[test]
    fn a_field_full_of_real_chunks_restores_at_every_step() {
        // The slowest break there is and the fastest, each chunk free to hit a second
        // weakened rock, with one slow chunk slanting in from the other field.
        for (tenths,speed) in [(5u8,1.25),(5,1.7),(10,4.8)] {
            let mut broke = false;
            for seed in 0..12 {
                let mut s = FieldSim::new(FieldLayout { seed, ..FieldLayout::new(Mode::Party,vec![1]) },Tunables::default(),0);
                s.enable_match_asteroids();
                s.set_handicap(tenths);
                let at = Vec2::new(0.5,0.8);
                for (k,pos) in [at,at+Vec2::new(0.0,0.4),at+Vec2::new(-0.3,0.3),at+Vec2::new(0.3,0.3)].into_iter().enumerate() {
                    assert!(s.place_ordered(seed,1+k as u32,2+k as u8,pos));
                    s.asteroids_mut().weaken(k);
                }
                s.warn_shard(crate::ShardExit { epoch: seed, placement: 90, velocity: Vec2::new(1.0,1.0).normalize()*0.315,
                    ..bot_arrow(1.0,0.5) },1);
                s.spawn_ball_at(7,at-Vec2::Y*0.0845,Vec2::Y*speed,None);
                let (mut received,mut oldest) = (false,0.0f32);
                for tick in 0..1200 {
                    s.step(1.0/120.0);
                    if tick == 0 { s.remove_ball(7); assert_eq!(s.chip_views().count(),5); }
                    s.take_shard_exits(false);
                    assert_eq!(s.validate_checkpoint(),Ok(()),"seed {seed} tick {tick}");
                    for c in s.chip_views() {
                        broke |= c.placement != 1 && c.heading.is_some();
                        received |= c.heading.is_none();
                        if c.heading.is_some() { oldest = oldest.max(c.age); }
                    }
                }
                assert!(received && !s.shards_live());
                assert!(oldest < crate::SHARD_MAX_FLIGHT);
            }
            // A chunk of the gentlest break only has the power to finish a rock exactly.
            assert_eq!(broke,speed > 1.25);
        }
    }

    #[test]
    fn shard_boundary_uses_swept_lane_and_no_return_through_side_or_decorative_exit() {
        let h = 1.0/120.0;
        for routing in [false,true] {
            let mut s = FieldSim::new(FieldLayout::new(Mode::Party,vec![2,3]),Tunables::default(),0);
            if routing { s.enable_match_asteroids(); } else { s.enable_local_asteroids(5); }
            let a = s.asteroids.as_mut().unwrap();
            let velocity = Vec2::new(1.0,1.0).normalize()*2.2;
            a.inject(Vec2::new(0.49,1.997),velocity,false);
            a.inject(Vec2::new(0.999,1.99),velocity,true);
            s.step(h);
            assert!(!s.shards_live());
            let exits = s.take_shard_exits(false);
            if routing {
                assert_eq!(exits.len(),1);
                assert_eq!(exits[0].to,2);
                assert!((exits[0].x-0.493).abs() < 0.00001);
                let mut remote = FieldSim::new(FieldLayout::new(Mode::Party,vec![3,0]),Tunables::default(),2);
                remote.enable_match_asteroids();
                assert!(remote.warn_shard(exits[0],1));
                let (p,d,_) = remote.shard_warnings().next().unwrap();
                assert!((p.x-0.507).abs() < 0.00001 && d.x < 0.0);
            } else { assert!(exits.is_empty()); }
        }
    }

    #[test]
    fn shard_transfer_adds_rock_damage_with_no_third_generation() {
        for terminal in [false,true] {
            let mut s = FieldSim::new(FieldLayout::new(Mode::Party,vec![0]),Tunables::default(),1);
            s.enable_match_asteroids();
            let at = Vec2::new(0.5,1.5);
            assert!(s.place_ordered(0,2,3,at));
            s.spawn_ball_at(7,at-Vec2::Y*0.09,Vec2::Y*2.4,None);
            s.step(1.0/120.0);
            s.remove_ball(7);
            assert_eq!(s.placed_hp(2),1);
            let e = crate::ShardExit { epoch:0, from:0, to:1, source:crate::RockSource::Ghost(2),
                lane:(0,1), x:0.5, velocity:Vec2::Y*2.2, power:3, secondary:terminal, placement:1, index:0 };
            assert!(s.warn_shard(e,1));
            for _ in 0..120 {
                let ev = s.step(1.0/120.0);
                assert!(!ev.iter().any(|e| matches!(e,FieldEvent::BumperHit { .. })));
                if s.bumpers().is_empty() { break; }
            }
            assert!(s.bumpers().is_empty());
            assert_eq!(s.chip_views().count(), if terminal {0} else {5});
        }
    }

    /// The band, the ball it holds and its charge, with fragments hitting it and without.
    #[test]
    fn any_fragment_hitting_any_band_leaves_it_and_its_ball_and_charge_alone() {
        let h = 1.0/120.0;
        for case in ["slack","taut","holding","pinched","charging","charged","full"] {
            let half = match case { "slack" => 0.145, "taut" | "full" => 0.3, "holding" => 0.145, _ => 0.1 };
            let steps = match case { "pinched" => 1, "charging" => 46, "charged" => 60, _ => 10 };
            let mut base = FieldSim::new(FieldLayout::new(Mode::Duel, vec![1]), Tunables::default(), 0);
            base.enable_local_asteroids(73);
            base.set_touches(&[Vec2::new(0.5-half,0.25),Vec2::new(0.5+half,0.25)]);
            for _ in 0..steps { base.step(h); }
            if case == "holding" {
                let mid = base.band_view().points[BAND_SAMPLES/2];
                base.spawn_ball_at(5, mid, -Vec2::Y, None);
                base.balls[0].caught = Some(Caught { s: 0.5, ease_t: 1.0, held_time: 0.1, sag_target: 0.08 });
            }
            assert_eq!(base.band_state(), match case {
                "slack" | "pinched" | "charging" => BandState::Slack, "holding" => BandState::Holding,
                "charged" => BandState::Overcharged, _ => BandState::Taut,
            }, "{case}");
            for speed in [-4.08, -0.315, 0.315, 4.08] {
                // One fragment, three at once, and a shower that lasts.
                for count in [1,3,20] {
                    let mut s = base.clone();
                    let mut control = base.clone();
                    let mut pops = 0;
                    for tick in 0..40 {
                        for n in 0..3 {
                            if 3*tick + n < count { chip(&mut s, speed, n == 1); }
                        }
                        assert_eq!(s.step(h), control.step(h), "{case} {speed} {count}");
                        assert_eq!(s.band_view(), control.band_view(), "{case} {speed} {count}");
                        assert_eq!(s.balls(), control.balls());
                        pops += s.shard_pops().iter().filter(|p| p.1 == 0.0).count();
                    }
                    assert_eq!(pops, count, "{case} {speed}: each is spent, with its own puff");
                    assert!(!s.shards_live());
                    assert_eq!(s.snapshot(), control.snapshot());
                    assert_eq!(s.rng.gen::<u64>(), control.rng.gen::<u64>());
                }
            }
        }
    }

    #[test]
    fn fragments_pass_where_a_lifted_or_broken_band_was() {
        let h = 1.0/120.0;
        for broken in [false,true] {
            let mut s = shard_field(1);
            if broken {
                s.set_touches(&[Vec2::new(0.01,0.25),Vec2::new(0.99,0.25)]);
                while s.band_state() != BandState::Snapped { s.step(h); }
            } else {
                s.set_touches(&[]);
                s.step(h);
                assert_eq!(s.band_state(), BandState::Cooldown);
            }
            let v = s.band_view();
            s.asteroids_mut().inject((v.a+v.b)*0.5+Vec2::Y*0.05,-Vec2::Y*2.0,false);
            for _ in 0..10 { s.step(h); }
            let c = s.chip_views().next().unwrap();
            assert!(c.pos.y < v.a.y - 0.05 && s.shard_pops().is_empty());
        }
    }

    #[test]
    fn a_ball_splits_on_a_charged_band_as_fragments_hit_it() {
        let mut s = shard_field(60);
        let mid = s.band_view().points[BAND_SAMPLES/2];
        s.spawn_ball_at(12, mid + Vec2::Y * 0.039, -Vec2::Y, None);
        let mut control = s.clone();
        chip(&mut s, 4.0, false);
        chip(&mut s, -4.0, true);
        for field in [&mut s, &mut control] { field.step(1.0/120.0); }
        assert_eq!(s.shard_pops().len(), 2);
        assert_eq!(s.splits_minted(), 1);
        assert_eq!(s.snapshot(), control.snapshot());
        assert_eq!(s.rng.gen::<u64>(), control.rng.gen::<u64>());
        assert_eq!(s.band_state(), BandState::Overcharged);
    }

    /// One rock at (0.5, 1.2), a ghost's or a level's, with `hp` left.
    fn one_rock(ghost: bool, hp: u8, radius: f32) -> FieldSim {
        let mut s = FieldSim::new(FieldLayout::new(Mode::Duel, vec![1]), Tunables::default(), 0);
        s.enable_local_asteroids(3);
        let at = Vec2::new(0.5, 1.2);
        if ghost {
            assert!(s.place_bumper(2, at));
        } else {
            s.set_extras(FieldExtras { no_schedule: true, bumpers: vec![crate::StaticBumper::still(at, radius)], ..Default::default() });
        }
        for _ in hp..5 {
            // One point each, and no ball left behind.
            s.spawn_ball_at(90, at - Vec2::Y * (radius + 0.0349), Vec2::Y * 0.9, None);
            s.step(1.0/120.0);
            s.remove_ball(90);
            s.step(1.0/120.0);
        }
        assert_eq!(if ghost { s.placed_hp(1) } else { s.rock_hp(0) }, hp);
        s
    }

    #[test]
    fn a_ball_rebounds_from_a_rock_it_only_just_breaks_and_goes_through_with_more() {
        let h = 1.0/120.0;
        let at = Vec2::new(0.5, 1.2);
        let mut seen = std::collections::BTreeSet::new();
        for ghost in [false, true] {
            for hp in 1..=5u8 {
                for s in [0.8, 0.85, 1.0, 1.25, 1.3, 1.7, 2.2, 2.6, 3.0, 3.2, 3.6, 4.0, 4.4, 4.8, 6.0] {
                    // Head on, and grazing it at up to about 70 degrees.
                    for across in [0.0, 0.04, -0.06, 0.079] {
                        for way in [Vec2::Y, Vec2::new(0.6, -0.8)] {
                            let base = one_rock(ghost, hp, 0.05);
                            let v = way * s;
                            let from = at + Vec2::new(way.y, -way.x) * across - way * ((0.085f32.powi(2) - across * across).sqrt() - 0.001);
                            let (mut sim, mut plain) = (base.clone(), one_rock(false, hp, 0.05));
                            plain.asteroids = None;
                            for f in [&mut sim, &mut plain] { f.spawn_ball_at(7, from - v * h, v, None); }
                            let (events, as_ever) = (sim.step(h), plain.step(h));
                            let (b, bounced) = (sim.ball(7).unwrap(), plain.ball(7).unwrap());
                            let hits = |ev: &[FieldEvent]| ev.iter().filter(|e| matches!(e, FieldEvent::StaticBumperHit { id: 7, .. } | FieldEvent::BumperHit { id: 7, .. })).count();
                            assert_eq!((hits(&events), hits(&as_ever)), (1, 1), "{hp} {s} {across}");
                            let points = crate::arcade::wall_points(s) as u8;
                            let left = if ghost { sim.placed_hp(1) } else { sim.rock_hp(0) };
                            assert_eq!(left, hp.saturating_sub(points));
                            if left > 0 {
                                assert_eq!((b.vel, b.pos), (bounced.vel, bounced.pos), "one that holds is as it always was");
                                continue;
                            }
                            let spare = points - hp;
                            let speed = b.vel.length();
                            assert!((speed - s).abs() < 1e-5 * s, "{hp}: {speed} from {s}");
                            if spare <= 2 {
                                assert!(b.vel.normalize().distance(bounced.vel.normalize()) < 1e-4);
                                assert_eq!(b.pos, bounced.pos);
                            } else {
                                assert!(b.vel.normalize().distance(way) < 1e-4, "straight on");
                                assert!(b.pos.distance(from) < 1e-5, "and not pushed aside");
                                // Nothing is left in its way.
                                for _ in 0..8 { assert!(hits(&sim.step(h)) == 0); }
                                let b = sim.ball(7).unwrap();
                                assert!(b.pos.distance(from + way * speed * 8.0 * h) < 1e-4);
                            }
                            seen.insert(spare);
                        }
                    }
                }
            }
        }
        assert_eq!(seen.into_iter().collect::<Vec<_>>(), (0..=9).collect::<Vec<_>>());
    }

    #[test]
    fn a_power_ball_stays_one_through_a_rock_and_off_it() {
        for (s, hp, left) in [(4.8, 5, 0), (3.2, 1, 0), (3.2, 4, 0), (2.2, 1, 0), (2.2, 5, 1)] {
            let mut sim = one_rock(false, hp, 0.05);
            sim.spawn_ball_at(7, Vec2::new(0.5, 1.2 - 0.084 - s / 120.0), Vec2::Y * s, None);
            sim.balls[0].power = true;
            sim.step(1.0/120.0);
            assert_eq!((sim.rock_hp(0), sim.ball(7).unwrap().power), (left, true), "{s} {hp}");
        }
    }

    /// Rocks touching each other along the way: some meet the ball in the same step, some one
    /// after another. Restored from a checkpoint at any point, it goes on just the same.
    #[test]
    fn a_ball_going_through_a_chain_hits_each_rock_once_at_the_speed_it_came_with() {
        let h = 1.0/120.0;
        for (gap, aside) in [(0.1, 0.0), (0.03, 0.0), (0.02, 0.03)] {
            let spots: Vec<_> = (0..4).map(|k| Vec2::new(0.5 + aside * (k % 2) as f32, 1.0 + gap * k as f32)).collect();
            let mut s = FieldSim::new(FieldLayout::new(Mode::Duel, vec![1]), Tunables::default(), 0);
            s.enable_local_asteroids(3);
            s.set_extras(FieldExtras { no_schedule: true, bumpers: spots.iter().map(|&p| crate::StaticBumper::still(p, 0.05)).collect(), ..Default::default() });
            for i in 0..4 { s.asteroids_mut().weaken(i); }
            s.spawn_ball_at(7, Vec2::new(0.5, 0.88), Vec2::Y * 4.8, None);
            let (speed, mut met) = (4.8f32, vec![]);
            for tick in 0..60 {
                let bytes = serde_json::to_vec(&s).unwrap();
                let mut restored: FieldSim = serde_json::from_slice(&bytes).unwrap();
                let events = s.step(h);
                assert_eq!(events, restored.step(h), "{tick}");
                assert_eq!(s.balls(), restored.balls(), "{tick}");
                // Its own chips would reach some of them first.
                s.asteroids_mut().sweep();
                for e in events {
                    let FieldEvent::StaticBumperHit { id: 7, bumper } = e else { continue };
                    met.push(bumper);
                }
                let Some(b) = s.ball(7) else { break };
                assert!(b.vel.distance(Vec2::Y * speed) < 1e-4, "{gap} {tick}: {} not {speed}", b.vel);
            }
            assert_eq!(met, [0, 1, 2, 3], "{gap} {aside}");
            assert!((0..4).all(|i| s.rock_hp(i) == 0));
        }
    }

    #[test]
    fn a_ball_goes_through_a_drifting_rock_on_its_own_line() {
        let h = 1.0/120.0;
        let orbit = crate::StaticBumper::orbiting(Vec2::new(0.5, 1.2), Vec2::new(0.25, 0.1), 2.0, 0.13, 0.05);
        let mut s = FieldSim::new(FieldLayout::new(Mode::Duel, vec![1]), Tunables::default(), 0);
        s.enable_local_asteroids(3);
        s.set_extras(FieldExtras { no_schedule: true, bumpers: vec![orbit], ..Default::default() });
        s.asteroids_mut().weaken(0);
        for _ in 0..30 { s.step(h); }
        let way = Vec2::new(0.28, 0.96);
        let next = orbit.pos_at(s.time() + h as f64);
        assert!(orbit.vel_at(s.time()).length() > 0.3);
        s.spawn_ball_at(7, next - way * (0.08 + 3.2 * h), way * 3.2, None);
        assert_eq!(s.step(h), vec![FieldEvent::StaticBumperHit { id: 7, bumper: 0 }]);
        for _ in 0..20 { assert!(s.step(h).is_empty()); }
        let b = s.ball(7).unwrap();
        assert!(b.vel.distance(way * 3.2) < 1e-4, "{}", b.vel);
        assert!(b.pos.distance(next - way * 0.08 + b.vel * 20.0 * h) < 1e-4);
    }

    /// A level's rock comes back while the ball that went through it is still around. It is a
    /// new rock: one contact, as for any other ball, and no second for staying pressed to it.
    #[test]
    fn a_rock_that_returns_takes_one_fresh_hit_from_the_ball_that_went_through() {
        let h = 1.0/120.0;
        let mut s = one_rock(false, 1, 0.05);
        s.spawn_ball_at(7, Vec2::new(0.5, 1.09), Vec2::Y * 3.2, None);
        let mut hits = 0;
        for tick in 0..30 {
            hits += s.step(h).iter().filter(|e| matches!(e, FieldEvent::StaticBumperHit { .. })).count();
            s.asteroids_mut().sweep();
            if tick == 2 {
                assert_eq!((hits, s.rock_hp(0)), (1, 0));
                assert!(s.ball(7).unwrap().pos.distance(Vec2::new(0.5, 1.2)) < 0.085, "inside its space");
                s.replenish_lesson_rocks();
            }
        }
        assert!((1..=2).contains(&hits), "{hits}");
        // Broken if it met the new rock, whole if it was already on its way out.
        assert_eq!(s.rock_hp(0), if hits == 2 { 0 } else { 5 });
        assert!((s.ball(7).unwrap().vel.length() - 3.2).abs() < 1e-4);
    }

    /// Every way a ball can meet a rock, at every free-ball rate and above the speed any shot
    /// has: off it, through it, grazing it, still or drifting, one or several in a step.
    #[test]
    fn no_rock_ever_changes_a_balls_speed() {
        let h = 1.0/120.0;
        let (mut off, mut through, mut several) = (0, 0, 0);
        for tenths in [5u8, 10, 15] {
            for hp in [1u8, 5] {
                for drift in [false, true] {
                    for speed in [0.8f32, 1.3, 2.6, 4.8, 7.5] {
                        for k in 0..24 {
                            let way = Vec2::from_angle(0.3 + k as f32 * std::f32::consts::TAU / 24.0);
                            // The vertical-angle rule is the band's and the walls'; this is a ball in flight.
                            let mut s = FieldSim::new(FieldLayout::new(Mode::Duel, vec![1]), Tunables::default(), 0);
                            s.enable_local_asteroids(3);
                            s.set_handicap(tenths);
                            let mid = Vec2::new(0.5, 1.2);
                            let bumpers: Vec<_> = [0.0, 0.05].into_iter().map(|gap| {
                                let p = mid + way * gap + way.perp() * 0.02 * (k % 3) as f32;
                                if drift { crate::StaticBumper::orbiting(p, Vec2::new(0.1, 0.05), 2.0, 0.13, 0.05) } else { crate::StaticBumper::still(p, 0.05) }
                            }).collect();
                            s.set_extras(FieldExtras { no_schedule: true, bumpers, ..Default::default() });
                            if hp == 1 { for i in 0..2 { s.asteroids_mut().weaken(i); } }
                            s.spawn_ball_at(7, mid - way * 0.2, way * speed, None);
                            let mut was = way * speed;
                            for _ in 0..40 {
                                let hits = s.step(h).iter().filter(|e| matches!(e, FieldEvent::StaticBumperHit { id: 7, .. })).count();
                                let Some(b) = s.ball(7) else { break };
                                let now = b.vel;
                                assert!((now.length() - speed).abs() < 2e-5 * speed, "{tenths} {hp} {drift} {speed} {k}: {}", now.length());
                                if hits > 0 { if now.distance(was) < 1e-3 * speed { through += 1 } else { off += 1 } }
                                several += usize::from(hits > 1);
                                was = now;
                            }
                        }
                    }
                }
            }
        }
        assert!(off > 200 && through > 100 && several > 10, "{off} {through} {several}");
    }

    #[test]
    fn placed_rocks_stand_until_broken_three_at_most_for_each_player() {
        let h = 1.0/120.0;
        for tenths in [5u8, 10, 15] {
            let mut s = FieldSim::new(FieldLayout::new(Mode::Duel, vec![1]), Tunables::default(), 0);
            s.enable_match_asteroids();
            s.set_handicap(tenths);
            for (serial, x) in [(4, 0.15), (6, 0.5), (9, 0.85)] {
                assert!(s.place_ordered(0, serial, 3, Vec2::new(x, 1.5)));
            }
            assert!(!s.place_ordered(0, 10, 3, Vec2::new(0.5, 0.9)), "a fourth");
            assert!(s.place_ordered(0, 11, 5, Vec2::new(0.5, 0.9)), "another player's own count");
            for _ in 0..120 * 60 { assert!(s.step(h).is_empty()); }
            assert_eq!(s.bumpers().iter().map(|b| (b.by, b.serial)).collect::<Vec<_>>(), [(3, 4), (3, 6), (3, 9), (5, 11)]);
            // A full shot cracks the middle one of three open: that one goes, and frees a place.
            s.spawn_ball_at(7, Vec2::new(0.5, 1.4), Vec2::Y * 4.8, None);
            let events: Vec<_> = (0..10).flat_map(|_| s.step(h)).collect();
            assert!(events.contains(&FieldEvent::BumperBroken { by: 3, serial: 6 }), "{events:?}");
            assert_eq!((s.placed_hp(6), s.placed_hp(4), s.bumpers().len()), (0, 5, 3));
            assert!(!s.place_ordered(0, 6, 3, Vec2::new(0.5, 1.2)), "never the same one twice");
            assert!(s.place_ordered(0, 12, 3, Vec2::new(0.5, 1.2)));
            assert_eq!(s.validate_checkpoint(), Ok(()));
            let mut restored: FieldSim = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
            assert_eq!((restored.bumpers(), restored.validate_checkpoint()), (s.bumpers(), Ok(())));
            assert!(!restored.place_ordered(0, 13, 3, Vec2::new(0.5, 0.7)));
        }
    }

    /// Rocks placed close round a ball, or round one by a wall, leave it no room to part from
    /// them. It knocks its way out, whatever its speed and the players' handicap.
    #[test]
    fn a_ball_ringed_by_placed_rocks_breaks_out() {
        let h = 1.0/120.0;
        for (n, walled) in [(3u32, false), (4, false), (2, true)] {
            let centre = Vec2::new(if walled { 0.0375 } else { 0.5 }, 1.2);
            let mut trapped = 0;
            for k in 0..200 {
                let mut s = FieldSim::new(FieldLayout::new(Mode::Duel, vec![1]), Tunables::default(), 0);
                s.enable_match_asteroids();
                s.set_handicap([5, 10, 15][k % 3]);
                for i in 0..n {
                    let turn = if walled { i as f32 * 2.0 - 1.0 } else { k as f32 * 0.37 + i as f32 * std::f32::consts::TAU / n as f32 };
                    let at = centre + Vec2::from_angle(turn) * (0.084 + 0.0005 * (k % 5) as f32);
                    assert!(s.place_ordered(0, i + 1, 2 + (i % 2) as u8, at));
                }
                s.spawn_ball_at(7, centre, Vec2::from_angle(k as f32 * 1.91) * (0.9 + 0.1 * (k % 20) as f32), None);
                let out = (0..120 * 3).any(|_| {
                    s.step(h);
                    assert_eq!(s.validate_checkpoint(), Ok(()));
                    s.ball(7).is_none_or(|b| b.pos.distance(centre) > 0.15)
                });
                trapped += usize::from(!out);
            }
            assert_eq!(trapped, 0, "of 200 still inside {n} rocks after 3 s");
        }
    }

    #[test]
    fn a_saved_ball_in_contact_with_two_rocks_is_refused() {
        let mut s = FieldSim::new(FieldLayout::new(Mode::Duel, vec![1]), Tunables::default(), 0);
        s.enable_match_asteroids();
        for (serial, y) in [(1, 1.2), (2, 1.5)] { assert!(s.place_ordered(0, serial, 3, Vec2::new(0.5, y))); }
        s.spawn_ball_at(7, Vec2::new(0.5, 1.116), Vec2::Y, None);
        s.step(1.0/120.0);
        let text = serde_json::to_string(&s).unwrap();
        assert!(text.contains("\"touching\":[7]"), "{text}");
        assert_eq!(s.validate_checkpoint(), Ok(()));
        let bad: FieldSim = serde_json::from_str(&text.replace("\"touching\":[]", "\"touching\":[7]")).unwrap();
        assert!(bad.validate_checkpoint().is_err());
    }

    /// Slow or fast, full on or just brushing it, one meeting with one rock is one hit.
    #[test]
    fn one_meeting_with_a_rock_is_one_hit() {
        let h = 1.0/120.0;
        for tenths in [5u8, 10, 15] {
            for k in 0..60 {
                let across = 0.0849 * (k as f32 / 59.0);
                for speed in [0.5, 0.9, 1.6] {
                    let mut s = one_rock(true, 5, 0.05);
                    s.set_handicap(tenths);
                    s.spawn_ball_at(7, Vec2::new(0.5 + across, 1.08), Vec2::Y * speed, None);
                    let hits = (0..120).flat_map(|_| s.step(h)).filter(|e| matches!(e, FieldEvent::BumperHit { .. })).count();
                    assert!(hits == 1 || hits == 0 && across > 0.08, "{across} {speed}: {hits}");
                }
            }
        }
    }

    #[test]
    fn a_wide_fan_keeps_to_the_open_side_of_the_band() {
        let low = Tunables::default().min_vertical_frac;
        let limit = low.acos();
        for n in 2..=40usize {
            for deg in -89..=89 {
                let normal = (deg as f32).to_radians();
                let a: Vec<f32> = fan_angles(n, normal, low).collect();
                let gap = (a[n - 1] - a[0]) / (n - 1) as f32;
                assert!(gap > 0.0 && a.windows(2).all(|w| (w[1] - w[0] - gap).abs() < 1e-5), "{n} at {deg}");
                assert!(a.iter().all(|x| x.abs() <= limit + 1e-5), "{n} at {deg}");
                if n > 10 {
                    assert!(a.iter().all(|x| (x - normal).cos() > -1e-5), "{n} at {deg}: {a:?}");
                } else {
                    // Ten span half a turn: as wide as a fan gets before it is cut to the band.
                    let (aim, half) = (normal.clamp(-limit, limit), (10.0 * (n - 1) as f32).to_radians());
                    assert!((a[0] - (aim - half).max(-limit)).abs() < 1e-5 && (a[n - 1] - (aim + half).min(limit)).abs() < 1e-5);
                }
            }
        }
    }

    /// Two placed rocks side by side: breaking one sends fragments into the next, which
    /// takes the damage and, when it breaks too, counts for the player who put it there.
    #[test]
    fn placed_rocks_close_together_break_each_other() {
        let h = 1.0/120.0;
        let mut chained = 0;
        for seed in 0..20 {
            let mut s = FieldSim::new(FieldLayout { seed, ..FieldLayout::new(Mode::Duel, vec![1]) }, Tunables::default(), 0);
            s.enable_match_asteroids();
            assert!(s.place_ordered(seed, 1, 3, Vec2::new(0.5, 1.2)));
            assert!(s.place_ordered(seed, 2, 3, Vec2::new(0.5, 1.32)));
            assert!(s.place_ordered(seed, 3, 4, Vec2::new(0.5, 1.44)));
            for i in 1..3 { s.asteroids_mut().weaken(i); }
            s.spawn_ball_at(7, Vec2::new(0.5, 1.1), Vec2::Y * 4.8, None);
            s.step(h);
            s.remove_ball(7);
            let mut broken: Vec<_> = (0..240).flat_map(|_| s.step(h)).filter_map(|e| match e {
                FieldEvent::BumperBroken { by, serial } => Some((by, serial)),
                _ => None,
            }).collect();
            broken.sort();
            if s.placed_hp(1) == 0 { broken.insert(0, (3, 1)); broken.dedup(); }
            chained += usize::from(broken.contains(&(3, 2)));
        }
        assert!(chained >= 15, "{chained} of 20");
    }

    #[test]
    fn a_rock_by_the_roof_lets_a_ball_through_to_it_and_back() {
        let h = 1.0/120.0;
        let mut s = FieldSim::new(FieldLayout::new(Mode::Duel, vec![]), Tunables::default(), 0);
        s.enable_local_asteroids(3);
        s.set_extras(FieldExtras { no_schedule: true, bumpers: [1.9, 1.6].map(|y| crate::StaticBumper::still(Vec2::new(0.5, y), 0.05)).to_vec(), ..Default::default() });
        for i in 0..2 { s.asteroids_mut().weaken(i); }
        s.spawn_ball_at(7, Vec2::new(0.5, 1.75), Vec2::Y * 4.8, None);
        let mut met = vec![];
        for _ in 0..30 {
            for e in s.step(h) {
                if let FieldEvent::StaticBumperHit { bumper, .. } = e { met.push(bumper); }
            }
        }
        assert_eq!(met, [0, 1]);
        let b = s.ball(7).unwrap();
        assert!(b.vel.y < -3.5 && b.pos.y < 1.6, "{} {}", b.pos, b.vel);
    }

    /// The halves of a split are placed a full ball apart, inside the walls and
    /// upfield of the band, wherever along a wall the ball hits and however the band leans.
    /// This reads the placement as the split made it (`last_placement`), before the rest of
    /// the sub-step moves the parent on (it may bounce off the wall) and before anything can
    /// fuse the pair. `tests/split.rs` looks at what is left after the sub-step.
    #[test]
    fn wall_splits_place_the_halves_apart_inside_the_walls_and_upfield_before_any_fuse() {
        let t = Tunables::default();
        let r = t.ball_radius;
        let h = t.sim_step;
        let mut checked = 0;
        for tilt_deg in [-25.0f32, -20.0, -10.0, 0.0, 10.0, 20.0, 25.0] {
            let th = tilt_deg.to_radians();
            let u = Vec2::new(th.cos(), th.sin());
            let left = Vec2::new(0.0, 0.25);
            let right = Vec2::new(t.field_w, 0.25);
            for (name, thumbs) in [("left wall", [left, left + u * 0.22]), ("right wall", [right - u * 0.22, right])] {
                for k in 0..14 {
                    let x = if name == "left wall" { 0.04 + 0.012 * k as f32 } else { t.field_w - 0.04 - 0.012 * k as f32 };
                    let what = format!("{name}, tilt {tilt_deg}, x {x}");
                    let mut sim = FieldSim::new(FieldLayout::new(Mode::Duel, vec![1]), t.clone(), 0);
                    sim.set_touches(&thumbs);
                    for _ in 0..(0.5 / h).round() as usize {
                        sim.step(h);
                    }
                    if sim.band_state() != BandState::Overcharged {
                        continue;
                    }
                    let b = sim.band_view();
                    let y = b.a.y.max(b.b.y) + 0.12;
                    sim.spawn_ball_at(7, Vec2::new(x, y), Vec2::new(0.0, -0.9), None);
                    sim.last_placement = None;
                    for _ in 0..(1.0 / h) as usize {
                        let ev = sim.step(h);
                        if ev.iter().any(|e| matches!(e, FieldEvent::Split { .. })) {
                            break;
                        }
                    }
                    let Some((p, c)) = sim.last_placement else { continue };
                    assert!((p - c).length() >= 2.0 * r, "{what}: halves overlap: {p:?} {c:?}");
                    let b = sim.band_view();
                    let along = (b.b - b.a).normalize();
                    let n = if along.perp().y >= 0.0 { along.perp() } else { -along.perp() };
                    for pos in [p, c] {
                        assert!(pos.x >= r - 1e-4 && pos.x <= t.field_w - r + 1e-4, "{what}: outside the walls {pos:?}");
                        assert!(n.dot(pos - b.a) >= r - 1e-3, "{what}: not clear of the band: {pos:?}");
                    }
                    checked += 1;
                }
            }
        }
        assert!(checked >= 60, "only {checked} wall splits were checked");
    }
}
#[cfg(test)]
mod migration_clock_tests {
    use super::*;
    use crate::layout::{layout_for, Mode};
    #[test]
    fn rebase_preserves_fractional_step_lifetimes_rng_and_sentinel_deadlines() {
        let mut sim = FieldSim::new(layout_for(Mode::Duel, 0, &[1], 42), Tunables::default(), 0);
        sim.time = 5.0;
        sim.acc = 0.004;
        sim.band.lift_until = f64::NEG_INFINITY;
        sim.band.snap_until = 5.5;
        sim.band.history.push_back((4.9, 0.3));
        sim.band.charge_t = 0.7;
        let rock = Bumper { by: 1, serial: 4, pos: Vec2::new(0.4, 1.0) };
        sim.bumpers.push(rock);
        let rng = sim.rng.clone();
        let split = sim.split_n;
        assert!((sim.rebase_clock(4.8).unwrap() + 0.2).abs() < 1e-8);
        assert_eq!(sim.acc, 0.004);
        assert_eq!(sim.band.lift_until, f64::NEG_INFINITY);
        assert!((sim.band.snap_until - 5.3).abs() < 1e-8);
        assert!((sim.band.history[0].0 - 4.7).abs() < 1e-8);
        assert_eq!(sim.band.charge_t, 0.7);
        assert_eq!(sim.bumpers, [rock]);
        assert_eq!(sim.split_n, split);
        assert_eq!(format!("{:?}", sim.rng), format!("{rng:?}"));
        let before = sim.clone();
        for target in [0.0, 5.2, f64::NAN, f64::INFINITY] {
            assert!(sim.rebase_clock(target).is_err());
            assert_eq!(sim.time, before.time);
            assert_eq!(sim.band.history, before.band.history);
        }
    }
}
