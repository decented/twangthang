//! The per-player field simulation: ball physics, the energy band, walls, the
//! top-edge lanes, gravity wells, the dimension hole, planets and bumpers. Pure and deterministic: no IO,
//! no clocks; the only randomness is a small PRNG seeded from the match seed and
//! the owner (split speeds and angles).

use crate::layout::{rng_from, split_id, BallEntry, BallId, FieldLayout, Slot, SPLIT_N_MAX};
use crate::obstacles::{Hole, Well};
use crate::statics::{FieldExtras, MAX_RINGS};
use crate::tunables::Tunables;
use glam::Vec2;
use rand::Rng;
use rand_pcg::Pcg64Mcg;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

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
    /// A slack band caught a ball.
    Caught {
        /// Ball id.
        id: BallId,
        /// Target sag depth for this catch.
        sag: f32,
        /// Where the ball touched the band.
        pos: Vec2,
        /// The ball's speed just before the catch.
        speed_in: f32,
    },
    /// A caught ball was fired by widening the band.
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
    /// [`FieldEvent::BandSnapped`]); the ball was released. Not emitted for a stretch
    /// snap with no ball held.
    Snapped {
        /// Ball id.
        id: BallId,
    },
    /// The band snapped, with or without a ball held. Emitted for every snap, alongside
    /// [`FieldEvent::Snapped`] when a ball was released.
    BandSnapped {
        /// Why it snapped.
        reason: SnapReason,
        /// The ball that was released, if one was held.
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
    /// A bumper's lifetime ran out.
    BumperExpired {
        /// Ghost that placed the bumper.
        by: Slot,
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
    /// A rock fragment struck an active band before it was split-ready.
    Fragment,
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
    /// Position of the ball along the band, 0..1.
    s: f32,
    /// Seconds since the catch (drives the sag ease).
    ease_t: f32,
    /// Seconds held (the hold charge and the hold snap run off this).
    held_time: f64,
    /// Final sag depth.
    sag_target: f32,
}

/// The wells and hole showing at one instant (what the free balls feel).
#[derive(Default)]
struct Obstacles {
    wells: Vec<Well>,
    hole: Option<Hole>,
}

/// A ghost's bumper on this field.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bumper {
    /// Ghost that placed it.
    pub by: Slot,
    /// Centre.
    pub pos: Vec2,
    /// Seconds of life left.
    pub ttl: f32,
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
    /// Live bumpers.
    pub bumpers: Vec<Bumper>,
    /// Complete ghost damage and effect view for this frame.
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
    /// Current sag depth of the held ball (0 if none).
    pub sag: f32,
    /// Id of the held ball, if any.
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

/// Shape of the sagging curve: 1 at `s`, 0 at both ends, smooth.
fn sag_profile(t: f32, s: f32) -> f32 {
    let s = s.clamp(0.01, 0.99);
    let x = if t < s { (s - t) / s } else { (t - s) / (1.0 - s) };
    (1.0 - x * x).max(0.0)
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
/// moving into it: mirrored velocity, `bumper_gain` times the speed (never past what the
/// ball had or `max_ball_speed`, whichever is more), pushed clear. Returns whether it did.
/// Ghost bumpers and a level's static bumpers share this, so they bounce identically. `drift`
/// is the bumper's own velocity (zero for all but a moving one): the ball bounces as seen
/// from the bumper, so one that drifts into a ball pushes it away.
fn bumper_reflect(ball: &mut Ball, centre: Vec2, radius: f32, drift: Vec2, t: &Tunables) -> bool {
    let d = ball.pos - centre;
    let dist = d.length();
    let reach = t.ball_radius + radius;
    let rel = ball.vel - drift;
    if dist >= reach || rel.dot(d) >= 0.0 {
        return false;
    }
    let nrm = if dist > LEN_EPS { d / dist } else { Vec2::Y };
    let old_speed = ball.vel.length();
    let v = rel - 2.0 * rel.dot(nrm) * nrm + drift;
    let cap = old_speed.max(t.max_ball_speed);
    let speed = (old_speed * t.bumper_gain).min(cap);
    ball.vel = v.normalize_or_zero() * speed;
    ball.pos = centre + nrm * (reach + CONTACT_EPS);
    true
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ArcadePhysics {
    pub outbound: Vec<BallId>,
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
            || self.bumpers.len() > 7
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
        if self
            .bumpers
            .iter()
            .any(|b| b.by >= 8 || b.ttl < 0.0 || !b.pos.is_finite())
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
        }
    }

    /// This field's handicap in tenths (10 = 1.0).
    pub fn handicap(&self) -> u8 {
        self.handicap
    }

    /// Set this field's handicap in tenths, clamped to 5..=15. Only free balls'
    /// motion is scaled (by `tenths / 10`, in time, never in velocity): the band,
    /// held balls, cooldowns, bumper lifetimes and every speed rule stay in real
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
        for b in &self.bumpers { state.place(b.by, b.pos, self.t.bumper_radius); }
        self.asteroids = Some(state);
    }

    /// Enable crossings only for sessions with actual peers, never a
    /// lesson with decorative exit lanes or an enclosed Arcade field.
    pub fn enable_match_asteroids(&mut self) {
        self.enable_local_asteroids(self.layout.seed);
        self.asteroids.as_mut().unwrap().routing = true;
    }

    /// Whether a shard can currently threaten this field.
    pub fn shard_hazard(&self) -> bool {
        self.asteroids.as_ref().is_some_and(|a| a.hazard())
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

    /// Local pinch intercepts with their ages in seconds.
    pub fn shard_pops(&self) -> &[(Vec2, f32)] {
        self.asteroids.as_ref().map_or(&[], |a| a.pops.as_slice())
    }

    /// Apply an ordered host placement once, even after destruction and replay.
    pub fn place_ordered(&mut self, epoch: u64, serial: u32, by: Slot, pos: Vec2) -> bool {
        if epoch != self.layout.seed || by == self.owner || by >= 8 || !pos.is_finite() { return false; }
        let Some(state) = &mut self.asteroids else { return false };
        if !state.place_ordered(serial, by, pos, self.t.bumper_radius) { return false; }
        self.bumpers.retain(|b| b.by != by);
        self.bumpers.push(Bumper { by, pos, ttl: self.t.bumper_lifetime });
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

    /// Remaining health for a player-placed rock.
    pub fn ghost_hp(&self, by: Slot) -> u8 {
        self.asteroids.as_ref().and_then(|a| a.ghost(by).map(|i| a.hp(i))).unwrap_or(5)
    }

    #[cfg(test)]
    pub(crate) fn asteroids_mut(&mut self) -> &mut crate::asteroids::Asteroids { self.asteroids.as_mut().unwrap() }

    /// Placement serial of a player's live rock, 0 without one. The same number as in
    /// [`RockFrame::live`](crate::RockFrame::live) and on the chunks it breaks into.
    pub fn ghost_placement(&self, by: Slot) -> u32 {
        self.asteroids.as_ref().and_then(|a| a.ghost(by).map(|i| a.placement(i))).unwrap_or(0)
    }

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
        if let Some(i) = self.held_index() {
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

    /// Drop a ghost's bumper at `pos`. Returns false (and does nothing) if that ghost
    /// already has a live bumper on this field. The 4 s cooldown between bumpers is
    /// tracked by the session layer (`Tunables::bumper_cooldown`).
    pub fn place_bumper(&mut self, by: Slot, pos: Vec2) -> bool {
        if self.bumpers.iter().any(|b| b.by == by) {
            return false;
        }
        if let Some(a) = &mut self.asteroids { a.place(by, pos, self.t.bumper_radius); }
        self.bumpers.push(Bumper { by, pos, ttl: self.t.bumper_lifetime });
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

    fn held_index(&self) -> Option<usize> {
        self.balls.iter().position(|b| b.caught.is_some())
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
        let hazard = self.shard_hazard();
        let old = if hazard { self.band_view().points } else { Vec::new() };
        self.update_band(frac, h);
        self.update_stretch(ev);
        self.update_charge(h, ev);
        self.update_held(ev);
        self.update_bumpers(h, ev);
        let top = self.top();
        let new = if hazard { self.band_view().points } else { Vec::new() };
        let split_ready = self.split_ready();
        if let Some(a) = &mut self.asteroids {
            if a.advance(&self.extras.bumpers, self.time, &self.balls, self.t.ball_radius, top, h,
                         &old, &new, split_ready, Some((&self.layout, self.owner, self.t.field_w))) {
                self.end_charge(ev);
                self.snap_band(SnapReason::Fragment, ev);
            }
        }
        // Free balls run on handicap time (h x sim_step); the band and the held
        // balls above stay on real time.
        self.update_free_balls(h * (self.handicap as f32 / 10.0), h, ev);
        if let Some(a) = &mut self.asteroids {
            self.bumpers.retain(|b| {
                if a.ghost(b.by).is_some_and(|i| a.hp(i) == 0) {
                    a.expire(b.by);
                    ev.push(FieldEvent::BumperExpired { by: b.by });
                    return false;
                }
                true
            });
        }
        self.balls.append(&mut self.spawned);
        if self.arcade.is_none() { self.fuse_balls(ev); }
    }

    fn split_ready(&self) -> bool {
        self.band.active && self.band.overcharged && self.held_index().is_none() && self.split_n < SPLIT_N_MAX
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

    /// Snap the band: release any held ball at (0, -min_ball_speed), take the band
    /// offline for `snap_cooldown` and say why.
    fn snap_band(&mut self, reason: SnapReason, ev: &mut Vec<FieldEvent>) {
        let (a, b) = (self.band.a, self.band.b);
        let mut ball = None;
        if let Some(i) = self.held_index() {
            let id = self.balls[i].id;
            self.release_ball(i, a, b);
            ball = Some(id);
        }
        self.band.active = false;
        self.band.widen_rate = 0.0;
        self.band.history.clear();
        self.band.snap_until = self.time + self.t.snap_cooldown as f64;
        self.band.rearm_wait = true;
        if let Some(id) = ball {
            ev.push(FieldEvent::Snapped { id });
        }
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
        let Some(i) = self.held_index() else { return };
        let h = self.t.sim_step;
        let (a, b) = (self.band.a, self.band.b);
        let rate = self.band.widen_rate;
        let width = self.band.width;
        let id = self.balls[i].id;
        let mut c = self.balls[i].caught.expect("held ball has catch state");
        c.held_time += h as f64;
        c.ease_t += h;
        self.balls[i].caught = Some(c);
        let warn_start = self.t.near_snap_frac * self.t.snap_rate;
        let level = ((rate - warn_start) / (self.t.snap_rate - warn_start)).clamp(0.0, 1.0);
        self.near_snap_peak = self.near_snap_peak.max(level).max(self.hold_level(c.held_time));

        if rate > self.t.snap_rate {
            self.snap_band(SnapReason::Rate, ev);
        } else if c.held_time >= self.t.hold_snap as f64 - 1.0e-6 {
            self.snap_band(SnapReason::Held, ev);
        } else if width >= self.t.slack_width {
            let Some(fr) = frame(a, b) else { return };
            // Holding charges the shot: the launch speed and its cap both rise by the
            // same factor, so a power shot is still judged by `power_threshold`.
            let boost = 1.0 + self.t.hold_bonus * self.charge_of(c.held_time);
            let speed = (self.t.fire_base + self.t.fire_per_rate * rate.max(0.0))
                .min(self.t.max_fire_speed)
                * boost;
            let chord = a + fr.u * (fr.len * c.s);
            let owner = self.owner;
            let r = self.t.ball_radius;
            let vel = enforce_min_vertical(fr.n * speed, self.t.min_vertical_frac, 1.0);
            let power = speed >= self.t.power_threshold;
            let ball = &mut self.balls[i];
            ball.caught = None;
            ball.pos = chord + fr.n * (r + CONTACT_EPS);
            ball.vel = vel;
            ball.on_band = true;
            ball.power = power;
            ball.last_hitter = Some(owner);
            ev.push(FieldEvent::Fired { id, power, speed, widen_rate: rate, charge: self.charge_of(c.held_time) });
        } else {
            let pos = self.ride_pos(&c);
            let ball = &mut self.balls[i];
            ball.vel = (pos - ball.pos) / h;
            ball.pos = pos;
            if pos.y < 0.0 {
                let lh = ball.last_hitter;
                self.balls.remove(i);
                ev.push(FieldEvent::GoalConceded { id, last_hitter: lh });
            }
        }
    }

    fn update_bumpers(&mut self, h: f32, ev: &mut Vec<FieldEvent>) {
        for b in &mut self.bumpers {
            b.ttl -= h;
        }
        self.bumpers.retain(|b| {
            if b.ttl <= 0.0 {
                if let Some(a) = &mut self.asteroids { a.expire(b.by); }
                ev.push(FieldEvent::BumperExpired { by: b.by });
                false
            } else {
                true
            }
        });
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
        if self.arcade.as_ref().is_some_and(|a|a.outbound.contains(&ball.id)){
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
            if slack && !holding && !overcharged {
                let v_rel = ball.vel - band_vel;
                let v_rel_speed = ball.vel.length();
                let vn = (-v_rel.dot(fr.n)).max(0.0);
                let sag = (t.sag_per_speed * vn).min(t.sag_max);
                ball.caught =
                    Some(Caught { s: hit.s, ease_t: 0.0, held_time: 0.0, sag_target: sag });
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
            if self.split_ready() {
                // Overcharged band: split. The halves leave at about normal ball
                // speed (no power factor, no swing): one `1 + j` times
                // `base_ball_speed`, the other `1 - j` times it, and either side of the
                // band normal at split_angle plus a little random each.
                let j = {
                    let (lo, hi) = (t.split_speed_jitter_min, t.split_speed_jitter_max.max(t.split_speed_jitter_min));
                    self.rng.gen_range(lo..=hi)
                };
                let parent_faster = self.rng.gen::<bool>();
                let spread = t.split_angle_jitter_deg.max(0.0);
                let ang_p = (t.split_angle_deg + self.rng.gen_range(0.0..=spread)).to_radians();
                let ang_c = (t.split_angle_deg + self.rng.gen_range(0.0..=spread)).to_radians();
                let (fast, slow) = (t.base_ball_speed * (1.0 + j), t.base_ball_speed * (1.0 - j));
                let (sp_parent, sp_child) = if parent_faster { (fast, slow) } else { (slow, fast) };
                let dir = |a: f32, speed: f32| {
                    let (s, c) = a.sin_cos();
                    let d = fr.n * c + (-fr.u) * s;
                    constrain_free(d * speed.min(t.max_ball_speed), &t, Some(1.0))
                };
                let (v_parent, v_child) = (dir(ang_p, sp_parent), dir(-ang_c, sp_child));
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

        // Bumpers: a ghost's, then the level's static ones (same reflection).
        let roof_line = self.top() - r;
        // What a rock feels: the ball as it crosses the field, on its handicap. Gravity can
        // push one past the fastest shot, which no other field would accept a chunk of.
        let pace = (self.handicap as f32 / 10.0).min(1.0);
        let breaker = |v: Vec2| (v * pace).clamp_length_max(t.max_arrival_speed());
        for bp in &self.bumpers {
            if self.ghost_hp(bp.by) == 0 { continue; }
            let incoming = ball.vel;
            if bumper_reflect(ball, bp.pos, t.bumper_radius, Vec2::ZERO, &t) {
                if let Some(a) = &mut self.asteroids {
                    if let Some(i) = a.ghost(bp.by) {
                        if !a.hit(i, ball, incoming, breaker(incoming), roof_line) { continue; }
                    }
                }
                ball.last_hitter = Some(bp.by);
                ev.push(FieldEvent::BumperHit { id: ball.id, by: bp.by });
            }
        }
        for (i, bp) in self.extras.bumpers.iter().enumerate() {
            if self.rock_hp(i) == 0 { continue; }
            let incoming = ball.vel;
            if bumper_reflect(
                ball,
                bp.pos_at(self.time),
                bp.radius,
                bp.vel_at(self.time),
                &t,
            ) {
                if let Some(state) = &mut self.asteroids {
                    if !state.hit(i, ball, incoming, breaker(incoming), roof_line) { continue; }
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
            bumpers: self.bumpers.clone(),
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
            let (depth, s) = match caught {
                Some(c) => (sag, c.s),
                // An overcharged band never catches: straight, no idle sag.
                None if state == BandState::Overcharged => (0.0, 0.5),
                None if bd.width < self.t.catch_width() => {
                    (self.t.idle_sag * (1.0 - bd.width / self.t.slack_width), 0.5)
                }
                None => (0.0, 0.5),
            };
            for k in 0..BAND_SAMPLES {
                let u = k as f32 / (BAND_SAMPLES - 1) as f32;
                let p = bd.a.lerp(bd.b, u) - Vec2::new(0.0, depth * sag_profile(u, s));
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

    #[test]
    fn shard_match_bot_cue_timing_and_rearm() {
        use crate::{BotController, BotTuning};
        for hz in [30,60] {
            let dt = 1.0 / hz as f32;
            for skill in [0.0,0.25,0.5,0.75,1.0,1.25] {
                let tuning = BotTuning::at_skill(skill);
                let reaction = tuning.reaction_base + tuning.reaction_per_speed * 0.9;
                // The last enters at 0.2 and slants in to the middle of the band.
                for (speed,x,slope,pair) in [(4.0,0.5,0.0,false),(1.4,0.5,0.0,false),(0.435,0.5,0.0,false),
                    (4.0,0.5,0.0,true),(0.435,0.5,0.0,true),(4.0,0.05,0.0,false),(0.435,0.05,0.0,false),
                    (0.8,0.8,-0.2,false)] {
                    let arrow = crate::ShardExit { velocity: Vec2::new(slope,1.0).normalize()*speed, ..bot_arrow(speed,x) };
                    let mut s = FieldSim::new(FieldLayout::new(Mode::Party,vec![1]),Tunables::default(),0);
                    s.enable_match_asteroids();
                    let mut bot = BotController::with_tuning(tuning,41);
                    let mut old = bot.clone();
                    let mut control = s.clone();
                    for sim in [&mut s,&mut control] {
                        assert!(sim.warn_shard(arrow,1));
                        if pair {
                            assert!(sim.warn_shard(crate::ShardExit { index: 1, ..arrow },2));
                        }
                    }
                    let (mut lifts,mut snaps,mut old_snaps) = (0,0,0);
                    let mut first = None;
                    let mut rearmed = None;
                    for tick in 0..6*hz {
                        let hands = bot.match_touches(&s,dt);
                        let before = old.update(&control,dt);
                        if hands.is_none() {
                            // On time for the chip that is really coming, slow or fast.
                            let chip = s.chip_views().next().unwrap();
                            let v = s.band_view();
                            let eta = (chip.pos.y-(v.a.y+v.b.y)*0.5) / -chip.velocity.y;
                            assert!(eta > 0.0 && eta <= reaction.clamp(0.10,0.20) + 1e-4, "{eta}");
                            assert!(matches!(s.band_state(),BandState::Slack | BandState::Taut));
                            lifts += 1;
                            first = Some(tick);
                        }
                        let hands = hands.as_ref().map_or(&[][..], |p| &p[..]);
                        if lifts == 0 { assert_eq!(hands,&before[..]); }
                        s.set_touches(hands);
                        control.set_touches(&before);
                        let count = |events: Vec<FieldEvent>| events.iter().filter(|e| matches!(e,
                            FieldEvent::BandSnapped { reason: SnapReason::Fragment, .. })).count();
                        snaps += count(s.step(dt));
                        old_snaps += count(control.step(dt));
                        if first.is_some() && rearmed.is_none() && matches!(s.band_state(),BandState::Slack | BandState::Taut) {
                            rearmed = Some(tick+1);
                        }
                    }
                    let centre = x != 0.05;
                    let dodge = centre && skill >= 0.5;
                    assert_eq!(old_snaps,usize::from(centre));
                    assert_eq!(lifts,usize::from(dodge));
                    assert_eq!(snaps,usize::from(centre && !dodge));
                    if let Some(i) = first {
                        let since_visible = (i-1) as f32 * dt;
                        assert!(since_visible >= reaction);
                        let down = (rearmed.unwrap()-i) as f32 * dt;
                        assert!(down >= 0.499 && down <= 0.501 + dt);
                    }
                    assert!(!s.shard_hazard());
                    assert_eq!(serde_json::to_vec(&old).unwrap(),serde_json::to_vec(&bot).unwrap());
                    eprintln!("scripted hz={hz} skill={skill} speed={speed} x={x} slope={slope} pair={pair} lift_frame={first:?} rearm={rearmed:?} snaps={old_snaps}->{snaps}");
                }
            }
        }
    }

    #[test]
    fn shard_match_bot_preserves_collection_and_blind_play() {
        use crate::{BotController,Difficulty};
        for hz in [30,60] {
            let dt = 1.0 / hz as f32;
            for case in ["free","holding","pinch","blind","plain"] {
                let mut s = FieldSim::new(FieldLayout::new(Mode::Party,vec![1]),Tunables::default(),0);
                s.enable_match_asteroids();
                let mut old = BotController::new(Difficulty::Normal,88);
                let gap = if matches!(case,"holding"|"pinch") { 0.1 } else { 0.3 };
                s.set_touches(&[Vec2::new(0.5-gap,0.3),Vec2::new(0.5+gap,0.3)]);
                if !matches!(case,"blind"|"plain") { assert!(s.warn_shard(bot_arrow(4.0,0.5),1)); }
                // Long enough for the chip to be about 70 ms above the band.
                for _ in 0..hz { s.step(dt); }
                match case {
                    "holding" => {
                        let mid = s.band_view().points[BAND_SAMPLES/2];
                        s.spawn_ball_at(5,mid,-Vec2::Y,None);
                        s.balls[0].caught = Some(Caught { s: 0.5, ease_t: 1.0, held_time: 0.1, sag_target: 0.08 });
                        assert_eq!(s.band_state(),BandState::Holding);
                    }
                    "pinch" => assert_eq!(s.band_state(),BandState::Overcharged),
                    "blind" => chip(&mut s,3.2,false),
                    _ => s.spawn_ball_at(5,Vec2::new(0.5,1.1),-Vec2::Y,None),
                }
                if case == "blind" {
                    // Preserve the manual handover exactly. The band moves
                    // 0.35 -> 0.50 before this shard can catch it.
                    blind_trace(s, old, hz, "moving", Some(6));
                    continue;
                }
                let mut new = old.clone();
                if case == "free" {
                    // The falling ball is all that holds it back.
                    let mut alone = s.clone();
                    alone.remove_ball(5);
                    assert_eq!(new.clone().match_touches(&alone,dt),None);
                }
                let before = old.update(&s,dt);
                assert_eq!(new.match_touches(&s,dt),Some(before),"{case}");
                assert_eq!(serde_json::to_vec(&old).unwrap(),serde_json::to_vec(&new).unwrap());
                s.set_touches(&before);
                let events = s.step(dt);
                assert!(!events.iter().any(|e| matches!(e,FieldEvent::Dropped{..})));
            }
        }
    }

    #[test]
    fn shard_match_bot_stationary_blind_hit_and_tip_miss() {
        use crate::{BotController,Difficulty};
        for hz in [30,60] {
            let mut s = FieldSim::new(FieldLayout::new(Mode::Party,vec![1]),Tunables::default(),0);
            s.enable_match_asteroids();
            let mut old = BotController::new(Difficulty::Normal,88);
            let dt = 1.0 / hz as f32;
            // Establish the actual neutral band before injecting either chip.
            for _ in 0..(hz*3/5) {
                let hands = old.update(&s,dt);
                s.set_touches(&hands);
                s.step(dt);
            }
            let mut miss = s.clone();
            let tip = miss.band_view().b;
            // One thousandth beyond the .009 contact radius. The fragment
            // crosses the tip's height and stays live to the top edge, 1.516 above.
            miss.asteroids.as_mut().unwrap().inject(tip + Vec2::new(0.010,-0.016),Vec2::Y*3.2,false);
            chip(&mut s,3.2,false);
            blind_trace(s,old.clone(),hz,"stationary",Some(1));
            blind_trace(miss,old,hz,"outside_tip",None);
        }
    }

    /// Chunks of my own rock give no arrow: the bot times the lift by sight alone.
    #[test]
    fn shard_match_bot_dodges_local_chunks_it_has_time_to_see() {
        use crate::{BotController, BotTuning};
        for hz in [30,60] {
            let dt = 1.0 / hz as f32;
            for skill in [0.0,0.25,0.5,0.75,1.0,1.25] {
                // The slowest takes over a second. From just above the band even the
                // best bot has no time to react.
                for (speed,above,seen) in [(0.435,0.5,true),(0.8,0.5,true),(1.9,0.6,true),(1.0,0.05,false),(4.0,0.2,false)] {
                    let mut s = FieldSim::new(FieldLayout::new(Mode::Party,vec![1]),Tunables::default(),0);
                    s.enable_match_asteroids();
                    let mut bot = BotController::with_tuning(BotTuning::at_skill(skill),41);
                    let mut old = bot.clone();
                    let play = |s: &mut FieldSim, hands: Option<[Vec2;2]>| {
                        s.set_touches(hands.as_ref().map_or(&[][..], |p| &p[..]));
                        s.step(dt).iter().filter(|e| matches!(e,
                            FieldEvent::BandSnapped { reason: SnapReason::Fragment, .. })).count()
                    };
                    for _ in 0..hz {
                        let hands = bot.match_touches(&s,dt);
                        assert!(hands.is_some() && old.update(&s,dt) == hands.unwrap());
                        play(&mut s,hands);
                    }
                    let v = s.band_view();
                    let mid = (v.a+v.b)*0.5;
                    s.asteroids_mut().inject(mid+Vec2::Y*above,-Vec2::Y*speed,false);
                    let (mut lifts,mut snaps) = (0,0);
                    for _ in 0..2*hz {
                        let hands = bot.match_touches(&s,dt);
                        old.update(&s,dt);
                        lifts += usize::from(hands.is_none());
                        snaps += play(&mut s,hands);
                    }
                    let dodge = seen && skill >= 0.5;
                    assert_eq!((lifts,snaps),(usize::from(dodge),usize::from(!dodge)),"{hz} {skill} {speed} {above}");
                    assert_eq!(serde_json::to_vec(&old).unwrap(),serde_json::to_vec(&bot).unwrap());
                }
            }
        }
    }

    fn blind_trace(mut s: FieldSim, mut old: crate::BotController, hz: i32, label: &str, hit: Option<i32>) {
        let mut candidate = s.clone();
        let mut new = old.clone();
        let dt = 1.0 / hz as f32;
        let n = 120 / hz;
        let mut contacts = Vec::new();
        let mut disappeared = None;
        let initial = s.chip_views().next().unwrap().pos;
        let initial_y = if label == "moving" { 0.35 } else { 0.50 };
        assert!((initial.y - (initial_y-0.016)).abs() < 1e-5);
        for frame in 0..(hz/2) {
            let hands = old.update(&s,dt);
            let pair = new.match_touches(&candidate,dt).expect("no time to react, no dodge");
            assert_eq!(hands,pair);
            assert_eq!(serde_json::to_vec(&old).unwrap(),serde_json::to_vec(&new).unwrap());
            s.set_touches(&hands);
            candidate.set_touches(&pair);

            // Replay each input frame on clones through the same substep
            // path with its original interpolation fractions. Calling step(h)
            // repeatedly instead would move the band fully on tick one.
            let mut a = s.clone();
            let mut b = candidate.clone();
            let mut trace = Vec::new();
            for k in 1..=n {
                let tick = frame*n+k;
                let fraction = k as f32 / n as f32;
                let incoming = a.chip_views().next().map(|c| c.pos);
                let events = a.arcade_step(k==1,fraction);
                assert_eq!(events,b.arcade_step(k==1,fraction));
                assert_eq!(a.snapshot(),b.snapshot());
                assert_eq!(serde_json::to_vec(&a.rng).unwrap(),serde_json::to_vec(&b.rng).unwrap());
                assert!(a.shard_warnings().next().is_none() && b.shard_warnings().next().is_none());
                assert!(!matches!(a.band_state(),BandState::Cooldown));
                assert!(a.shard_pops().is_empty() && b.shard_pops().is_empty());
                let after = a.chip_views().next().map(|c| c.pos);
                assert_eq!(after,b.chip_views().next().map(|c| c.pos));
                if let Some(p) = incoming {
                    let centre_y = (a.band.a.y + a.band.b.y)*0.5;
                    let want = initial_y + (0.50-initial_y) * (tick.min(n) as f32/n as f32);
                    assert!((centre_y - want).abs() < 1e-5);
                    assert!((p.y - (initial.y + (tick-1) as f32*3.2/120.0)).abs() < 1e-5);
                    eprintln!("blind {label} hz={hz} tick={tick} band_y={centre_y} before={p:?} after={after:?} events={events:?}");
                    if after.is_none() { disappeared = Some(tick); }
                }
                for event in &events {
                    if let FieldEvent::BandSnapped { reason, .. } = event {
                        assert_eq!(*reason,SnapReason::Fragment);
                        contacts.push(tick);
                    }
                }
                trace.extend(events);
            }
            let actual = s.step(dt);
            assert_eq!(actual,candidate.step(dt));
            assert_eq!(actual,trace);
            assert_eq!(s.snapshot(),a.snapshot());
            assert_eq!(candidate.snapshot(),b.snapshot());
            assert_eq!(s.snapshot(),candidate.snapshot());
            assert!(!actual.iter().any(|e| matches!(e,FieldEvent::Dropped{..})));
        }
        assert_eq!(contacts,hit.into_iter().collect::<Vec<_>>());
        assert_eq!(disappeared,Some(hit.unwrap_or(57)));
        assert!(!s.shard_hazard() && !candidate.shard_hazard());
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
            sender.asteroids.as_mut().unwrap().inject(Vec2::new(0.48,1.99),Vec2::Y*3.2,child);
            sender.step(h);
            let exits = sender.take_shard_exits(false);
            assert_eq!(exits.len(),1);
            let e = exits[0];
            assert_eq!((e.from,e.to,e.secondary),(0,2,child));
            assert!(!sender.shard_hazard());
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
                let mut snaps = 0;
                let mut popped = false;
                let mut launched = false;
                for tick in 0..180 {
                    let width = if pinch && tick >= 30 { 0.1 } else { 0.29 };
                    s.set_touches(&[Vec2::new(0.5-width,0.25),Vec2::new(0.5+width,0.25)]);
                    let ev = s.step(h);
                    if tick < 78 { assert_eq!(s.chip_views().count(),0); }
                    launched |= s.chip_views().next().is_some();
                    popped |= !s.shard_pops().is_empty();
                    snaps += ev.iter().filter(|e| matches!(e,FieldEvent::BandSnapped { .. })).count();
                    assert!(s.take_shard_exits(false).is_empty());
                }
                assert!(launched && !s.shard_hazard());
                assert_eq!((snaps,popped),if pinch {(0,true)} else {(1,false)});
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
            assert!(sender.shard_hazard() && ticks < 420, "lost after {ticks}");
        };
        assert!((ticks as f32*h - 1.99/0.58).abs() < 0.02);
        assert!(!sender.shard_hazard());
        // It falls at its own pace, warned of in full, all the way to the floor.
        assert!(s.warn_shard(e,1));
        s.step(0.0);
        let mut lowest = 2.0f32;
        let mut ticks = 0;
        while s.shard_hazard() {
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
        assert!(!sender.shard_hazard() && sender.take_shard_exits(false).is_empty());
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
                s.warn_shard(crate::ShardExit { epoch: seed, placement: 90, velocity: Vec2::new(1.0,1.0).normalize()*0.42,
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
                assert!(received && !s.shard_hazard());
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
            let velocity = Vec2::new(1.0,1.0).normalize()*3.2;
            a.inject(Vec2::new(0.49,1.997),velocity,false);
            a.inject(Vec2::new(0.999,1.99),velocity,true);
            s.step(h);
            assert!(!s.shard_hazard());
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
            assert_eq!(s.ghost_hp(3),1);
            let e = crate::ShardExit { epoch:0, from:0, to:1, source:crate::RockSource::Ghost(2),
                lane:(0,1), x:0.5, velocity:Vec2::Y*3.0, power:3, secondary:terminal, placement:1, index:0 };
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

    #[test]
    fn shard_charge_threshold_both_directions_and_generations() {
        let h = 1.0/120.0;
        for child in [true,false] {
            for speed in [-4.08, -0.001, 0.001, 4.08] {
                for ticks in [46,47,48] {
                    let mut s = shard_field(ticks);
                    chip(&mut s, speed, child);
                    let mut events = s.step(h);
                    // The band springs straight as it arms and outruns a chip
                    // just under it, which then meets it one step later.
                    if s.shard_hazard() {
                        assert!(ticks == 47 && speed == 4.08, "{ticks} {speed}");
                        events.extend(s.step(h));
                    }
                    assert!(!s.shard_hazard());
                    assert_eq!(s.splits_minted(), 0);
                    assert!(s.balls().is_empty());
                    let snaps = events.iter().filter(|e| matches!(e, FieldEvent::BandSnapped { .. })).count();
                    assert_eq!((snaps, s.shard_pops().len()), if ticks == 46 { (1,0) } else { (0,1) });
                    for _ in 0..10 { assert!(!s.step(h).iter().any(|e| matches!(e, FieldEvent::BandSnapped { .. }))); }
                }
            }
        }
    }

    #[test]
    fn shard_pair_and_ball_preserve_normal_split_rng_and_charge() {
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
        s.set_touches(&[Vec2::new(0.2,0.25),Vec2::new(0.8,0.25)]);
        chip(&mut s, 0.0, false);
        chip(&mut s, 0.0, true);
        let ev = s.step(1.0/120.0);
        assert_eq!(ev.iter().filter(|e| matches!(e, FieldEvent::BandSnapped { .. })).count(), 1);
        assert_eq!(s.chip_views().count(), 1);
    }

    #[test]
    fn shard_held_drop_and_lift_have_distinct_cooldowns() {
        let h = 1.0/120.0;
        let mut s = shard_field(1);
        let mid = s.band_view().points[BAND_SAMPLES/2];
        s.spawn_ball_at(5, mid, -Vec2::Y, None);
        s.balls[0].caught = Some(Caught { s: 0.5, ease_t: 1.0, held_time: 0.1, sag_target: 0.08 });
        chip(&mut s, 0.0, true);
        let mut lifted = s.clone();
        lifted.set_touches(&[]);
        lifted.step(h);
        assert_eq!(lifted.band_state(), BandState::Cooldown);
        assert!(lifted.shard_hazard());
        lifted.set_touches(&[Vec2::new(0.3,0.25), Vec2::new(0.7,0.25)]);
        let events = s.step(h);
        assert!(events.iter().any(|e| matches!(e, FieldEvent::BandSnapped { reason: SnapReason::Fragment, ball: Some(5) })));
        assert!(s.ball(5).is_some_and(|b| !b.is_held() && b.vel.y < 0.0));
        assert!(!s.shard_hazard());
        for _ in 0..62 { lifted.step(h); s.step(h); }
        assert!(lifted.band.active);
        assert_eq!(s.band_state(), BandState::Snapped);
        for _ in 0..61 { s.step(h); }
        assert!(s.band.active);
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
        sim.bumpers.push(Bumper {
            by: 1,
            pos: Vec2::new(0.4, 1.0),
            ttl: 2.0,
        });
        let rng = sim.rng.clone();
        let split = sim.split_n;
        assert!((sim.rebase_clock(4.8).unwrap() + 0.2).abs() < 1e-8);
        assert_eq!(sim.acc, 0.004);
        assert_eq!(sim.band.lift_until, f64::NEG_INFINITY);
        assert!((sim.band.snap_until - 5.3).abs() < 1e-8);
        assert!((sim.band.history[0].0 - 4.7).abs() < 1e-8);
        assert_eq!(sim.band.charge_t, 0.7);
        assert_eq!(sim.bumpers[0].ttl, 2.0);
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
