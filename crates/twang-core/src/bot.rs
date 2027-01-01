//! Bot band controller. Drives a field only through the same
//! `set_touches` input a human uses.

use crate::layout::{rng_from, BallId};
use crate::sim::{touches_for_ends, BandState, FieldSim};
use glam::Vec2;
use rand::Rng;
use rand_pcg::Pcg64Mcg;
use  serde::{Deserialize, Serialize};
use std::collections::VecDeque;

/// Bot skill level.
#[ derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize) ]
pub enum Difficulty {
    /// Slow, sloppy, only ever bounces.
    Easy,
    /// Reasonable reactions; sometimes narrows the band, catches and fires.
    Normal,
    /// Fast and accurate; catches and fires often.
    Hard,
}

/// Every number behind a bot's behaviour. [`Difficulty::tuning`] gives the presets.
///
/// Misses come from human-like error that grows with the incoming ball's speed:
/// the bot reacts `reaction_base + reaction_per_speed * speed` seconds after it sees
/// the ball, and its aim is off by a per-ball error uniformly within
/// `aim_error_base + aim_error_per_speed * speed` field units.
#[ derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize) ]
pub struct BotTuning {
    /// Reaction delay (seconds) for a ball of zero speed.
    pub reaction_base: f32,
    /// Extra reaction delay (seconds) per unit of ball speed.
    pub reaction_per_speed: f32,
    /// Half-range of the aim error (field units) for a ball of zero speed.
    pub aim_error_base: f32,
    /// Extra half-range of the aim error per unit of ball speed.
    pub aim_error_per_speed: f32,
    /// Hand speed limit (field units per second).
    pub hand_speed: f32,
    /// Chance of choosing to catch an approaching ball.
    pub catch_chance: f32,
    /// Fastest ball it dares to catch.
    pub catch_max_speed: f32,
    /// Seconds it holds a catch before firing.
    pub fire_delay: f32,
    /// Widen rate it uses to fire (units/s, kept well under the snap rate).
    pub fire_rate: f32,
    /// Band width when bouncing.
    pub taut_width: f32,
    /// Band width when catching: the band's narrowest (`min_width`; a band catches only
    /// below `Tunables::catch_width`). Clamped to that in play.
    pub catch_width: f32,
    /// Rate at which the bot changes its band width when not firing (units/s).
    pub width_rate: f32,
    /// Resting height of the band centre.
    pub band_y: f32,
    /// Largest tilt of the band from level when aiming a shot (radians).
    pub max_tilt: f32,
}

/// Anchor tuning for skill 0.0 (Easy): slow, sloppy, only ever bounces.
const EASY: BotTuning = BotTuning {
    reaction_base: 0.30,
    reaction_per_speed: 1.40,
    aim_error_base: 0.10,
    aim_error_per_speed: 0.85,
    hand_speed: 0.7,
    catch_chance: 0.0,
    catch_max_speed: 0.0,
    fire_delay: 0.5,
    fire_rate: 1.5,
    taut_width: 0.50,
    catch_width: 0.155,
    width_rate: 1.2,
    band_y: 0.5,
    max_tilt: 0.7,
};

/// Anchor tuning for skill 0.5 (Normal).
const NORMAL: BotTuning = BotTuning {
    reaction_base: 0.10,
    reaction_per_speed: 0.15,
    aim_error_base: 0.06,
    aim_error_per_speed: 0.29,
    hand_speed: 2.4,
    catch_chance: 0.35,
    catch_max_speed: 1.5,
    fire_delay: 0.45,
    fire_rate: 2.0,
    taut_width: 0.46,
    catch_width: 0.155,
    width_rate: 1.2,
    band_y: 0.5,
    max_tilt: 0.7,
};

/// Anchor tuning for skill 1.0 (Hard).
const HARD: BotTuning = BotTuning {
    reaction_base: 0.04,
    reaction_per_speed: 0.06,
    aim_error_base: 0.03,
    aim_error_per_speed: 0.155,
    hand_speed: 4.0,
    catch_chance: 0.6,
    catch_max_speed: 2.2,
    fire_delay: 0.3,
    fire_rate: 2.4,
    taut_width: 0.44,
    catch_width: 0.155,
    width_rate: 1.2,
    band_y: 0.5,
    max_tilt: 0.7,
};

/// How far above `slack_width` a bot keeps a band it means to bounce with.
const TAUT_MARGIN: f32 = 0.03;
/// The catch width the bots' aim errors were tuned at, before band zones (a band caught at
/// any width under `slack_width`; the bots closed to this). A catch is now made at the
/// band's narrowest, so the target is narrower: a bot going for one scales its aim error by
/// the ratio of the two catch tolerances (half-width plus ball radius), which keeps the
/// share of catch attempts that miss, and so the concede curve, where it was.
const CATCH_REF_WIDTH: f32 = 0.20;
/// A bot never asks for more than this fraction of `max_width`: full stretch snaps the
/// band and the warning starts at 85%, so it stays clear of both.
const MAX_WIDTH_FRAC: f32 = 0.8;
/// How far above `slack_width` a bot widens to fire: just far enough to cross it with
/// the fire rate behind it, nowhere near the stretch limit.
const FIRE_OVERSHOOT: f32 = 0.12;
/// Extra seconds a bot holds on top of its `fire_delay` to build charge.
const CHARGE_EXTRA: f32 = 0.3;
/// The gentlest pull a bot fires with, whatever charge it has (units/s).
const MIN_FIRE_RATE: f32 = 1.0;
/// The slowest return (as a fraction of `base_ball_speed`) a bot's bounce aims to give.
const MIN_RETURN_FRAC: f32 = 0.55;

/// Anchor tuning for skill [`MAX_SKILL`] ("Ace"): Hard nudged a little towards the
/// edge of what the physics allows.
///
/// W1a's first Ace (hand 5.5, reaction 30 ms, aim error 15 mm) conceded 0 of 960
/// balls, which nobody can beat. This one sits 27 % of the way from Hard towards
/// that first Ace on every field: it concedes about 4 % of the balls in the
/// harness (Hard 9.3 %), and still about 20 % of *power shots* (see
/// `bot_at_1_1_still_concedes_power_shots` in `tests/bot.rs`).
///
/// * `catch_max_speed` stays under `Tunables::max_ball_speed` (2.6), so it never
///   claims to catch a ball no band could hold.
/// * The effective reaction at the spawn speed of a ball
///   (`reaction_base + reaction_per_speed * 0.9`) is 86 ms, above the 60 ms floor.
/// * The aim error never drops below 10 mm (0.01 field units) for a still ball.
/// * `fire_rate` stays well under the 3.0 snap rate.
const ACE: BotTuning = BotTuning {
    reaction_base: 0.0373,
    reaction_per_speed: 0.0546,
    aim_error_base: 0.026,
    aim_error_per_speed: 0.1348,
    hand_speed: 4.4,
    catch_chance: 0.654,
    catch_max_speed: 2.28,
    fire_delay: 0.278,
    fire_rate: 2.43,
    taut_width: 0.4346,
    catch_width: 0.155,
    width_rate: 1.2,
    band_y: 0.5,
    max_tilt: 0.7,
};

/// How fast the skill moves from Hard to Ace between 1.0 and [`MAX_SKILL`]: the
/// fraction travelled is `((s - 1) / 0.25) ^ ACE_CURVE`. An exponent under 1 makes
/// it steeper at first and flatter near Ace: the concede rate falls off a cliff as
/// the fields approach the first Ace, so the shape keeps `s = 1.1` near 7 % and
/// `s = 1.25` near 4 %.
const ACE_CURVE: f32 = 0.7;

/// Largest skill [`BotTuning::at_skill`] accepts ("Ace").
pub const MAX_SKILL: f32 = 1.25;

/// Exact at both ends (`t = 0` gives `a`, `t = 1` gives `b`).
fn mix(a: f32, b: f32, t: f32) -> f32 {
    a * (1.0 - t) + b * t
}

fn mix_tuning(a: &BotTuning, b: &BotTuning, t: f32) -> BotTuning {
    BotTuning {
        reaction_base: mix(a.reaction_base, b.reaction_base, t),
        reaction_per_speed: mix(a.reaction_per_speed, b.reaction_per_speed, t),
        aim_error_base: mix(a.aim_error_base, b.aim_error_base, t),
        aim_error_per_speed: mix(a.aim_error_per_speed, b.aim_error_per_speed, t),
        hand_speed: mix(a.hand_speed, b.hand_speed, t),
        catch_chance: mix(a.catch_chance, b.catch_chance, t),
        catch_max_speed: mix(a.catch_max_speed, b.catch_max_speed, t),
        fire_delay: mix(a.fire_delay, b.fire_delay, t),
        fire_rate: mix(a.fire_rate, b.fire_rate, t),
        taut_width: mix(a.taut_width, b.taut_width, t),
        catch_width: mix(a.catch_width, b.catch_width, t),
        width_rate: mix(a.width_rate, b.width_rate, t),
        band_y: mix(a.band_y, b.band_y, t),
        max_tilt: mix(a.max_tilt, b.max_tilt, t),
    }
}

impl BotTuning {
    /// Tuning for a continuous skill `s`, clamped to `0.0..=1.25`.
    ///
    /// `0.0` is exactly [`Difficulty::Easy`], `0.5` Normal and `1.0` Hard; between
    /// those every field is interpolated linearly (so each is monotone in `s`).
    /// From `1.0` to `1.25` it moves on to "Ace" along a gentle curve (see
    /// `ACE_CURVE`), within physical limits (see the `ACE` anchor): reaction of at
    /// least 60 ms at spawn speed, no catch above the
    /// maximum ball speed, and a small aim-error floor. A NaN `s` counts as 0.
    pub fn at_skill(s: f32) -> BotTuning {
        let s = if s.is_nan() { 0.0 } else { s.clamp(0.0, MAX_SKILL) };
        if s <= 0.5 {
            mix_tuning(&EASY, &NORMAL, s / 0.5)
        } else if s <= 1.0 {
            mix_tuning(&NORMAL, &HARD, (s - 0.5) / 0.5)
        } else {
            mix_tuning(&HARD, &ACE, ((s - 1.0) / (MAX_SKILL - 1.0)).powf(ACE_CURVE))
        }
    }
}

impl Difficulty {
    /// Skill value on the [`BotTuning::at_skill`] curve: 0, 0.5 or 1.0.
    pub fn skill(self) -> f32 {
        match self {
            Difficulty::Easy => 0.0,
            Difficulty::Normal => 0.5,
            Difficulty::Hard => 1.0,
        }
    }

    /// The preset tuning for this difficulty (`BotTuning::at_skill(self.skill())`).
    pub fn tuning(self) -> BotTuning {
        BotTuning::at_skill(self.skill())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tunables::Tunables;

    #[test]
    fn live_retune_tracks_moving_band_and_finishes_real_catch() {
        use crate::{FieldEvent, FieldLayout, Mode};
        for hz in [20, 30, 60] {
            let dt = 1.0 / hz as f32;
            for sign in [-1.0_f32, 1.0] {
                for held in [false, true] {
                    let mut sim = FieldSim::new(FieldLayout::new(Mode::Duel, vec![1]), Tunables::default(), 0);
                    assert!(sim.grip().is_none());
                    let empty = sim.clone();
                    let mid = Vec2::new(0.5 + sign * 0.27, 0.5);
                    let half = Vec2::new(0.0775, -sign * 0.006);
                    let start = mid - Vec2::X * (sign * 0.012);
                    sim.set_touches(&touches_for_ends(start - half, start + half, sim.tunables()));
                    sim.step(dt);
                    if held {
                        sim.spawn_ball_at(5, start + Vec2::Y * 0.09, -Vec2::Y, None);
                        for _ in 0..hz / 3 {
                            sim.step(dt);
                        }
                        assert_eq!(sim.band_view().held_ball, Some(5));
                    } else {
                        sim.spawn_ball_at(7, Vec2::new(1.0 - mid.x, 1.55), -Vec2::Y, None);
                    }
                    let prior = sim.band_view();
                    sim.set_touches(&touches_for_ends(mid - half, mid + half, sim.tunables()));
                    sim.step(dt);
                    let v = sim.band_view();
                    assert!((v.a.x - prior.a.x) * sign > 0.01);
                    assert_eq!(v.held_ball, held.then_some(5));
                    let p = BotTuning::at_skill(1.0);
                    let mut cold = BotController::with_tuning(p, 1070);
                    let mut hot = cold.clone();
                    hot.resume_live_band(&sim);
                    assert_eq!(cold.clone().rng.gen::<u64>(), hot.clone().rng.gen::<u64>());
                    assert_eq!(hot.reaction, p.reaction_base);
                    assert!(hot.seen.is_empty() && hot.plan_ball.is_none() && !hot.plan_catch);
                    assert!(hot.aim_point.is_none());
                    let axis = Vec2::new(hot.tilt.cos(), -hot.tilt.sin());
                    assert!((axis * hot.width).distance(v.b - v.a) < 1e-5);
                    assert_eq!(hot.hold_time, v.hold_charge * sim.tunables().hold_charge_time);
                    let x = (v.a.x + v.b.x) * 0.5;
                    assert_eq!(hot.target_x, x);

                    // Replay each command on a fresh copy of the original empty
                    // field. Its first activation adopts band_targets directly.
                    // Do not redraw either controller or split the live step.
                    let command = |hands: &[Vec2; 2]| {
                        let mut probe = empty.clone();
                        probe.set_touches(hands);
                        probe.step(dt);
                        probe.band_view()
                    };
                    let case = format!("{hz} Hz sign={sign} held={held} from={:?}/{:?}", v.a, v.b);
                    let mut legacy = sim.clone();
                    let old_hands = cold.match_touches(&sim, dt).expect(&case);
                    let requested = command(&old_hands);
                    legacy.set_touches(&old_hands);
                    let old_events = legacy.step(dt);
                    let old = legacy.band_view();
                    let trace = format!("{case} cold cmd={:?}/{:?} got={:?}/{:?} cooldown={} events={old_events:?}",
                        requested.a, requested.b, old.a, old.b, old.cooldown_frac);
                    let cx = (requested.a.x + requested.b.x) * 0.5;
                    assert!((cx - 0.5).abs() < 1e-5 && (cx - x).abs() > p.hand_speed * dt, "{trace}");
                    let fraction = if held { 0.5 } else { 1.0 };
                    assert!(old.a.distance(v.a.lerp(requested.a, fraction)) < 1e-5
                        && old.b.distance(v.b.lerp(requested.b, fraction)) < 1e-5, "{trace}");
                    let snaps: Vec<_> = old_events.iter().filter_map(|e| match e {
                        FieldEvent::BandSnapped { reason, ball } => Some((*reason, *ball)),
                        _ => None,
                    }).collect();
                    let released: Vec<_> = old_events.iter().filter_map(|e| match e {
                        FieldEvent::Snapped { id } => Some(*id),
                        _ => None,
                    }).collect();
                    assert!(!old_events.iter().any(|e| matches!(e,
                        FieldEvent::Fired { .. } | FieldEvent::Dropped { .. })), "{trace}");
                    if held {
                        assert!((requested.width - (p.taut_width - p.width_rate * dt)).abs() < 1e-5, "{trace}");
                        assert_eq!(snaps, vec![(crate::SnapReason::Rate, Some(5))], "{trace}");
                        assert_eq!(released, vec![5], "{trace}");
                        assert_eq!(old.state, BandState::Snapped, "{trace}");
                        assert_eq!(old.held_ball, None, "{trace}");
                        // At 120 Hz the snap freezes the ends on tick 3/6, 2/4 or 1/2.
                        let since_snap = (1.0 - old.cooldown_frac) * sim.tunables().snap_cooldown;
                        assert!((since_snap - dt * 0.5).abs() < 1e-5, "{trace}");
                    } else {
                        assert!(snaps.is_empty() && released.is_empty(), "{trace}");
                        assert!(((old.a.x + old.b.x) * 0.5 - x).abs() > p.hand_speed * dt, "{trace}");
                    }

                    let hands = hot.match_touches(&sim, dt).expect(&case);
                    let target = command(&hands);
                    sim.set_touches(&hands);
                    let events = sim.step(dt);
                    let after = sim.band_view();
                    let trace = format!("{case} hot cmd={:?}/{:?} got={:?}/{:?} events={events:?}",
                        target.a, target.b, after.a, after.b);
                    for pose in [&target, &after] {
                        assert!(((pose.a.x + pose.b.x) * 0.5 - x).abs() <= p.hand_speed * dt + 1e-5, "{trace}");
                        assert!((pose.width - v.width).abs() <= p.width_rate * dt + 1e-5, "{trace}");
                    }
                    assert!(after.a.distance(target.a) < 1e-5 && after.b.distance(target.b) < 1e-5, "{trace}");
                    assert_eq!(after.held_ball, v.held_ball, "{trace}");
                    assert!(!events.iter().any(|e| matches!(e, FieldEvent::BandSnapped { .. }
                        | FieldEvent::Dropped { .. } | FieldEvent::Fired { .. })), "{trace}");
                    if held {
                        assert!(after.hold_charge > v.hold_charge, "{trace}");
                        let mut fired = 0;
                        for frame in 0..hz {
                            let hands = hot.match_touches(&sim, dt).unwrap();
                            sim.set_touches(&hands);
                            for e in sim.step(dt) {
                                match e {
                                    FieldEvent::Fired { id: 5, .. } => fired += 1,
                                    FieldEvent::BandSnapped { .. } | FieldEvent::Dropped { .. } =>
                                        panic!("{trace} lost hold on follow-up frame {frame}: {e:?}"),
                                    _ => {}
                                }
                            }
                        }
                        assert_eq!(fired, 1, "{trace}");
                    }
                }
            }
        }
    }

    #[test]
    fn anchors_are_exact() {
        assert_eq!(BotTuning::at_skill(0.0), EASY);
        assert_eq!(BotTuning::at_skill(0.5), NORMAL);
        assert_eq!(BotTuning::at_skill(1.0), HARD);
        assert_eq!(BotTuning::at_skill(1.25), ACE);
        assert_eq!(Difficulty::Easy.tuning(), EASY);
        assert_eq!(Difficulty::Normal.tuning(), NORMAL);
        assert_eq!(Difficulty::Hard.tuning(), HARD);
    }

    #[test]
    fn skill_is_clamped() {
        assert_eq!(BotTuning::at_skill(-3.0), EASY);
        assert_eq!(BotTuning::at_skill(9.0), ACE);
        assert_eq!(BotTuning::at_skill(f32::NAN), EASY);
    }

    fn fields(t: &BotTuning) -> [f32; 14] {
        [
            t.reaction_base,
            t.reaction_per_speed,
            t.aim_error_base,
            t.aim_error_per_speed,
            t.hand_speed,
            t.catch_chance,
            t.catch_max_speed,
            t.fire_delay,
            t.fire_rate,
            t.taut_width,
            t.catch_width,
            t.width_rate,
            t.band_y,
            t.max_tilt,
        ]
    }

    #[test]
    fn every_field_is_monotone_in_skill() {
        let mut prev = fields(&BotTuning::at_skill(0.0));
        let mut dir = [0.0f32; 14];
        for i in 1..=125 {
            let cur = fields(&BotTuning::at_skill(i as f32 * 0.01));
            for k in 0..14 {
                let d = cur[k] - prev[k];
                if d.abs() > 1e-6 {
                    assert!(dir[k] == 0.0 || dir[k] * d > 0.0, "field {k} changes direction at {i}");
                    dir[k] = d;
                }
            }
            prev = cur;
        }
    }

    #[test]
    fn ace_stays_within_physical_limits() {
        let t = Tunables::default();
        let ace = BotTuning::at_skill(MAX_SKILL);
        assert!(ace.reaction_base + ace.reaction_per_speed * t.base_ball_speed >= 0.06);
        assert!(ace.catch_max_speed <= t.max_ball_speed);
        assert!(ace.aim_error_base >= 0.01);
        assert!(ace.fire_rate < t.snap_rate * 0.9);
        // Faster than Hard on every axis that matters.
        let hard = BotTuning::at_skill(1.0);
        assert!(ace.hand_speed > hard.hand_speed && ace.aim_error_base < hard.aim_error_base);
    }
}

/// Chance that a bot holding a ball aims at a fully open dimension hole instead of a lane.
const HOLE_AIM_CHANCE: f32 = 0.3;

/// A bot that plays one field. Call [`BotController::update`] once per frame and feed
/// the result to [`FieldSim::set_touches`].
#[ derive(Clone, Debug, Serialize, Deserialize) ]
pub struct BotController {
    p: BotTuning,
    reaction: f32,
    rng: Pcg64Mcg,
    centre_x: f32,
    width: f32,
    tilt: f32,
    /// Delayed observations: (age seconds, predicted x, ball id).
    seen: VecDeque<(f32, f32, BallId)>,
    target_x: f32,
    plan_ball: Option<BallId>,
    plan_catch: bool,
    aim_offset: f32,
    hold_time: f32,
    aim_point: Option<Vec2>,
}

impl BotController {
     /// Reject malformed retained controller state before driving a field.
    pub fn validate_checkpoint(&self) -> Result<(), &'static str> {
        let p = self.p;
        let nonnegative = [
            p.reaction_base,
            p.reaction_per_speed,
            p.aim_error_base,
            p.aim_error_per_speed,
            p.hand_speed,
            p.catch_chance,
            p.catch_max_speed,
            p.fire_delay,
            p.fire_rate,
            p.taut_width,
            p.catch_width,
            p.width_rate,
            p.band_y,
            p.max_tilt,
            self.reaction,
            self.width,
            self.hold_time,
        ];
        let finite = [self.centre_x, self.tilt, self.target_x, self.aim_offset];
        if nonnegative.iter().any(|n| !n.is_finite() || *n < 0.0)
            || finite.iter().any(|n| !n.is_finite())
            || p.catch_chance > 1.0
            || p.catch_width > p.taut_width
            || self.seen.len() > 1024
            || self
                .seen
                .iter()
                .any(|(age, x, _)| !age.is_finite() || *age < 0.0 || !x.is_finite())
            || self.aim_point.is_some_and(|p| !p.is_finite())
        {
            return Err("invalid retained bot controller");
        }
        Ok(())
    } /// New bot with a seeded RNG.
    pub fn new(difficulty: Difficulty, seed: u64) -> Self {
        Self::with_tuning(difficulty.tuning(), seed)
    }

    /// New bot with explicit tuning and a seeded RNG.
    pub fn with_tuning(tuning: BotTuning, seed: u64) -> Self {
        Self {
            p: tuning,
            reaction: tuning.reaction_base,
            rng: rng_from(seed, 0xB07),
            centre_x: 0.5,
            width: tuning.taut_width,
            tilt: 0.0,
            seen: VecDeque::new(),
            target_x: 0.5,
            plan_ball: None,
            plan_catch: false,
            aim_offset: 0.0,
            hold_time: 0.0,
            aim_point: None,
        }
    }

    /// Seed a freshly retuned controller from its own live band. Keep the
    /// new reaction delay, empty observation queue and new RNG untouched.
    pub fn resume_live_band(&mut self, sim: &FieldSim) {
        let v = sim.band_view();
        if !matches!(v.state, BandState::Slack | BandState::Taut | BandState::Holding | BandState::Overcharged) {
            return;
        }
        let span = v.b - v.a;
        self.centre_x = (v.a.x + v.b.x) * 0.5;
        self.target_x = self.centre_x;
        self.width = v.width;
        // update() uses (cos(tilt), -sin(tilt)) for the band axis.
        self.tilt = (-span.y).atan2(span.x);
        if v.held_ball.is_some() {
            // Full charge already triggers the ordinary release path.
            self.hold_time = v.hold_charge * sim.tunables().hold_charge_time;
        }
    }

    /// Match-only input. Advance the normal ball plan and its RNG exactly once,
    /// even on a frame where the player would lift both thumbs to dodge.
    pub fn match_touches(&mut self, sim: &FieldSim, dt: f32) -> Option<[Vec2; 2]> {
        let hands = self.update(sim, dt);
        if self.lift_for_chunk(sim) { None } else { Some(hands) }
    }

    fn lift_for_chunk(&self, sim: &FieldSim) -> bool {
        // Reads only what is drawn: where a chunk is and how it moves, never its
        // power or whose rock it came from. Prefer collecting a ball to abandoning it.
        if !matches!(sim.band_state(), BandState::Taut | BandState::Slack)
            || sim.chip_views().next().is_none()
            || sim.balls().iter().any(|b| b.vel.y < 0.0)
        {
            return false;
        }
        let t = sim.tunables();
        let band = sim.band_view();
        let lead = crate::asteroids::lead(t);
        // Use the same reference speed for everyone, including skill values
        // between the presets.
        let reaction = self.p.reaction_base + self.p.reaction_per_speed * t.base_ball_speed;
        // A bot too slow to answer an arrow never dodges, even a chunk that
        // gives it all the time in the world.
        if reaction > 0.9 * lead { return false; }
        let window = reaction.clamp(0.10, 0.20);
        // One lift must cover the crossing even on custom settings.
        if t.lift_cooldown <= window + t.sim_step { return false; }
        let coarse = |x: f32| (x * 16.0).round() / 16.0;
        let row = (band.a.y + band.b.y) * 0.5;
        sim.chip_views().any(|c| {
            // The arrow announced a received chunk before it arrived.
            let seen = c.age + if c.heading.is_none() { lead } else { 0.0 };
            // When it crosses comes from the chunk itself: a bin of height is
            // a long time for a slow one.
            let drop = row - c.pos.y;
            if seen < reaction || !(0.0..=window).contains(&(drop / c.velocity.y)) {
                return false;
            }
            // Where it crosses is read in rough bins. No knowledge of a rock
            // which might intercept it first.
            let slope = (c.velocity.x / c.velocity.y * 8.0).round() / 8.0;
            let x = coarse(c.pos.x) + slope * drop;
            (coarse(band.a.x)..=coarse(band.b.x)).contains(&x)
        })
    }

    /// Where a ball will cross `y`, unfolding side-wall bounces.
    fn predict_x(pos: Vec2, vel: Vec2, y: f32, r: f32, w: f32) -> Option<f32> {
        if vel.y >= 0.0 || pos.y < y {
            return None;
        }
        let t = (pos.y - y) / -vel.y;
        let span = w - 2.0 * r;
        let raw = pos.x - r + vel.x * t;
        let m = raw.rem_euclid(2.0 * span);
        Some(r + if m > span { 2.0 * span - m } else { m })
    }

    /// Decide this frame's touches. `sim` is read-only; `dt` is the frame time.
    pub fn update(&mut self, sim: &FieldSim, dt: f32) -> [Vec2; 2] {
        let t = sim.tunables();
        let r = t.ball_radius;
        let view = sim.band_view();

        // Most urgent free ball: soonest to reach band height.
        let mut threat: Option<(f32, BallId, f32, f32)> = None; // (eta, id, pred_x, speed)
        for b in sim.balls().iter().filter(|b| !b.is_held()) {
            if let Some(px) = Self::predict_x(b.pos, b.vel, self.p.band_y, r, t.field_w) {
                let eta = (b.pos.y - self.p.band_y) / -b.vel.y;
                if threat.is_none_or(|(e, ..)| eta < e) {
                    threat = Some((eta, b.id, px, b.vel.length()));
                }
            }
        }

        // New threat: pick an aim error and decide whether to try a catch.
        if let Some((_, id, _, speed)) = threat {
            if self.plan_ball != Some(id) {
                self.plan_ball = Some(id);
                let e = self.p.aim_error_base + self.p.aim_error_per_speed * speed;
                self.reaction = self.p.reaction_base + self.p.reaction_per_speed * speed;
                self.aim_offset = if e > 0.0 { self.rng.gen_range(-e..=e) } else { 0.0 };
                self.plan_catch = speed <= self.p.catch_max_speed
                    && self.rng.gen::<f32>() < self.p.catch_chance;
                if self.plan_catch {
                    self.aim_offset *= (self.p.catch_width * 0.5 + r) / (CATCH_REF_WIDTH * 0.5 + r);
                }
            }
            let (_, id, px, _) = threat.unwrap();
            self.seen.push_back((0.0, px + self.aim_offset, id));
        }
        for s in &mut self.seen {
            s.0 += dt;
        }
        while let Some(&(age, x, _)) = self.seen.front() {
            if age >= self.reaction {
                self.target_x = x;
                self.seen.pop_front();
            } else {
                break;
            }
        }
        if threat.is_none() {
            self.seen.clear();
            self.target_x += (0.5 - self.target_x) * (dt * 2.0).min(1.0);
            self.plan_ball = None;
            self.plan_catch = false;
        }

        // Width, tilt and firing.
        let holding = view.state == BandState::Holding;
        let mut width_target = if self.plan_catch {
            self.p.catch_width
        } else {
            // A taut bounce is softer the wider the band,
            // and a slow ball bounced softly crawls: with `min_vertical_frac` it can take half
            // a minute to cross the field. So for a slow ball, no wider than returns it at
            // `MIN_RETURN_FRAC * base_ball_speed` (any ball at or above base speed: `taut_width`
            // as tuned), never so narrow that the band goes slack (and catches).
            let lo = (t.slack_width + TAUT_MARGIN).min(self.p.taut_width);
            let want = threat.map_or(self.p.taut_width, |(.., speed)| t.power_ref_width * speed * t.bounce_gain / (MIN_RETURN_FRAC * t.base_ball_speed));
            want.min(self.p.taut_width).max(lo)
        };
        let mut width_rate = self.p.width_rate;
        let mut tilt_target = 0.0;
        if holding {
            self.hold_time += dt;
            if self.aim_point.is_none() {
                self.aim_point = Some(self.choose_aim(sim));
            }
            let held_pos = view
                .held_ball
                .and_then(|id| sim.ball(id))
                .map(|b| b.pos)
                .unwrap_or(Vec2::new(self.centre_x, self.p.band_y));
            if let Some(aim) = self.aim_point {
                let d = aim - held_pos;
                tilt_target = d.x.atan2(d.y.max(0.05)).clamp(-self.p.max_tilt, self.p.max_tilt);
            }
            width_target = self.p.catch_width;
            // Hold a moment for some charge (a held ball snaps the band at `hold_snap`),
            // and never past `hold_charge_time` + a little whatever the tuning says.
            let delay = (self.p.fire_delay + CHARGE_EXTRA).min(t.hold_charge_time + 0.05);
            if self.hold_time >= delay || view.hold_charge >= 1.0 {
                width_target = (t.slack_width + FIRE_OVERSHOOT).min(t.max_width * MAX_WIDTH_FRAC);
                // The charge it has built already gives the shot part of its speed, so it
                // needs a gentler pull for the same launch speed (and stays further from
                // the snap rate).
                let boost = 1.0 + t.hold_bonus * view.hold_charge;
                let want = (t.fire_base + t.fire_per_rate * self.p.fire_rate) / boost;
                width_rate = if t.fire_per_rate > 0.0 {
                    // A restored controller may carry a rate under the usual floor (validation only asks
                    // for a finite, non-negative one); `clamp` panics if its bounds are reversed.
                    ((want - t.fire_base) / t.fire_per_rate).clamp(MIN_FIRE_RATE.min(self.p.fire_rate), self.p.fire_rate)
                } else {
                    self.p.fire_rate
                };
            }
        } else {
            self.hold_time = 0.0;
            self.aim_point = None;
        }
        self.tilt += (tilt_target - self.tilt) * (dt * 12.0).min(1.0);
        let dw = width_target - self.width;
        self.width += dw.clamp(-width_rate * dt, width_rate * dt);
        self.width = self.width.clamp(t.min_width, t.max_width * MAX_WIDTH_FRAC);

        // Hand motion toward the (delayed, noisy) target. While holding, stay put
        // (only nudged inside the field so a tilted band keeps both ends on screen).
        let u = Vec2::new(self.tilt.cos(), -self.tilt.sin());
        let half_x = (u.x.abs() * self.width * 0.5 + t.band_x_min).min(t.field_w * 0.5);
        let desired = if holding { self.centre_x } else { self.target_x };
        let goal = desired.clamp(half_x, t.field_w - half_x);
        let step = self.p.hand_speed * dt;
        self.centre_x += (goal - self.centre_x).clamp(-step, step);

        // Band ends from centre, width and tilt; the thumbs sit outside them.
        let half = u * (self.width * 0.5);
        // Keep the tilted thumbs inside the touch zone, or set_touches would clamp them
        // and change the band's tilt. The thumbs sit `band_lift` below the band ends.
        let reach_y = u.y.abs() * (self.width * 0.5 + t.band_offset);
        let (lo, hi) = (t.band_lift + reach_y, t.touch_zone_height() + t.band_lift - reach_y);
        let c = Vec2::new(self.centre_x, self.p.band_y.min(hi).max(lo));
        touches_for_ends(c - half, c + half, t)
    }

    /// Where the bot is aiming the ball it holds (a point on the top edge in an
    /// opponent's lane, or an open dimension hole's centre); `None` while it holds nothing.
    pub fn aim_point(&self) -> Option<Vec2> {
        self.aim_point
    }

    /// Where to send the held ball: usually the middle of a chosen opponent's lane
    /// on the top edge; sometimes, when it is fully open, the dimension hole (every
    /// opponent gets a copy).
    fn choose_aim(&mut self, sim: &FieldSim) -> Vec2 {
        let t = sim.tunables();
        let layout = sim.layout();
        let n = layout.lanes.len();
        if n == 0 {
            return Vec2::new(0.5 * t.field_w, t.field_h);
        }
        if let Some(hole) = sim.hole().filter(|h| h.is_open) {
            if self.rng.gen::<f32>() < HOLE_AIM_CHANCE {
                return hole.pos;
            }
        }
        let lane = if n > 1 { self.rng.gen_range(0..n) } else { 0 };
        let (lo, hi) = layout.lane_span(lane, t.field_w);
        // The middle half of the lane, so a tilt error still lands inside it.
        let q = 0.25 * (hi - lo);
        Vec2::new(self.rng.gen_range(lo + q..=hi - q), t.field_h)
    }
}
