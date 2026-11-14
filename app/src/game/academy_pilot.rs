//! The Academy's scripted thumbs. A [`Skill`] is the "right action" of a lesson,
//! closed-loop against the live field (it follows the balls and the held state like
//! a careful player). It drives the demo copy of a lesson (the top half of the
//! split screen) and is the "scripted pilot" of the lesson tests; the wrong-action tests
//! use other skills. Thumbs are produced with [`touches_for_ends`], so the band ends
//! land where the skill asks with the default grip.

use twang_core::{touches_for_ends, BandState, FieldSim, Tunables, Vec2};

/// What the thumbs do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// No thumbs at all.
    Idle,
    /// Two thumbs land on the circles (lesson 1).
    Place,
    /// Slide the band to and fro (lesson 2).
    Slide,
    /// A taut band under the lowest falling ball.
    Track,
    /// A narrow band that catches, holds and acts (lift or fire) while it holds.
    Catch,
    /// Thumbs pinched together under the ball: an overcharged band.
    Pinch,
    /// Pull wide until the band snaps, then bring the thumbs in and bounce.
    Snapper,
}

/// One scripted action. Build with the constructors below.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Skill {
    pub mode: Mode,
    /// Band width (Track), or the width of a catching band is always the minimum.
    pub width: f32,
    /// Band height: where the ends sit.
    pub y: f32,
    /// Track: push the band up at this speed as the ball arrives (0 = hold still).
    pub push: f32,
    /// Catch: seconds to hold before pulling apart.
    pub hold: f32,
    /// Catch: widen rate to fire with (0 = never fire; hold until it snaps).
    pub rate: f32,
    /// Tilt towards the lesson's aim point.
    pub aim: bool,
    /// Catch: the first ball is caught far too low (to sink), the rest properly.
    pub sink_first: bool,
}

const MIN_WIDTH: f32 = 0.14;
/// How fast the band's centre may slide (field units per second).
const SLEW: f32 = 2.4;
/// Tilt limit of the band's normal from vertical (cosine of 28 degrees).
const MIN_NY: f32 = 0.883;
/// The pinched thumbs' gap: inside `overcharge_gap`.
const PINCH_GAP: f32 = 0.2;
/// Height of the sunk-catch band (low enough to bottom out for a fast ball).
const SINK_Y: f32 = 0.12;

impl Skill {
    const fn base(mode: Mode) -> Skill {
        Skill { mode, width: 0.38, y: 0.5, push: 0.0, hold: 0.0, rate: 0.0, aim: false, sink_first: false }
    }
    pub const fn idle() -> Skill {
        Skill::base(Mode::Idle)
    }
    pub const fn place() -> Skill {
        Skill::base(Mode::Place)
    }
    pub const fn slide() -> Skill {
        Skill::base(Mode::Slide)
    }
    /// A taut band of this width and height under the ball.
    pub const fn track(width: f32, y: f32) -> Skill {
        Skill { width, y, ..Skill::base(Mode::Track) }
    }
    /// A catching band that holds `hold` seconds.
    pub const fn catcher(hold: f32) -> Skill {
        Skill { hold, ..Skill::base(Mode::Catch) }
    }
    pub const fn pinch() -> Skill {
        Skill::base(Mode::Pinch)
    }
    pub const fn snapper() -> Skill {
        Skill::base(Mode::Snapper)
    }
    /// Push the band up into the ball at this speed.
    pub const fn push(mut self, speed: f32) -> Skill {
        self.push = speed;
        self
    }
    /// Tilt to aim at the lesson's aim point.
    pub const fn aimed(mut self) -> Skill {
        self.aim = true;
        self
    }
    /// Pull apart at this widen rate once the hold is over.
    pub const fn firing(mut self, rate: f32) -> Skill {
        self.rate = rate;
        self
    }
    /// Catch with the band here (a low catch).
    pub const fn at(mut self, y: f32) -> Skill {
        self.y = y;
        self
    }
    /// The first catch is too low and sinks.
    pub const fn sinking_first(mut self) -> Skill {
        self.sink_first = true;
        self
    }
    /// Snapper: wait this long after the snap before bringing the thumbs in.
    pub const fn waiting(mut self, secs: f32) -> Skill {
        self.hold = secs;
        self
    }
    /// The same skill with a different band width.
    pub const fn wide(mut self, width: f32) -> Skill {
        self.width = width;
        self
    }
}

pub struct AcademyPilot {
    pub skill: Skill,
    t: f32,
    center: f32,
    rise: f32,
    held_for: f32,
    hold_mid: Option<Vec2>,
    hold_w: f32,
    catches: u32,
    snapped_for: Option<f32>,
}

impl AcademyPilot {
    pub fn new(skill: Skill) -> AcademyPilot {
        AcademyPilot { skill, t: 0.0, center: 0.5, rise: 0.0, held_for: 0.0, hold_mid: None, hold_w: MIN_WIDTH, catches: 0, snapped_for: None }
    }

    /// Seconds since it started.
    pub fn elapsed(&self) -> f32 {
        self.t
    }

    /// Thumb points for this frame. `aim` is the lesson's aim point, if it has one.
    pub fn touches(&mut self, sim: &FieldSim, aim: Option<Vec2>, dt: f32) -> Vec<Vec2> {
        self.t += dt;
        let t = sim.tunables();
        let sk = self.skill;
        match sk.mode {
            Mode::Idle => Vec::new(),
            Mode::Place => {
                if self.t < 0.5 {
                    return Vec::new();
                }
                self.circles()
            }
            Mode::Slide => {
                let x = 0.5 + 0.17 * (self.t * 2.4).sin();
                let c = self.circles();
                vec![Vec2::new(c[0].x + x - 0.5, c[0].y), Vec2::new(c[1].x + x - 0.5, c[1].y)]
            }
            Mode::Track => self.track(sim, aim, dt),
            Mode::Catch => self.catch(sim, aim, dt),
            Mode::Pinch => self.pinch(sim, aim, dt),
            Mode::Snapper => self.snapper(sim, aim, dt, t),
        }
    }

    /// The circles lesson 1 asks for (taut band, default grip).
    fn circles(&self) -> Vec<Vec2> {
        let s = 0.38 + 2.0 * 0.15;
        vec![Vec2::new(0.5 - s * 0.5, 0.22), Vec2::new(0.5 + s * 0.5, 0.22)]
    }

    /// The lowest free ball that is coming down.
    fn target(sim: &FieldSim) -> Option<(Vec2, Vec2)> {
        sim.balls().iter().filter(|b| !b.is_held() && b.vel.y < 0.0).min_by(|a, b| a.pos.y.total_cmp(&b.pos.y)).map(|b| (b.pos, b.vel))
    }

    /// Where a falling ball will be at height `y` (walls reflect).
    fn predict_x(pos: Vec2, vel: Vec2, y: f32, t: &Tunables) -> f32 {
        let tt = if vel.y < -1e-3 { ((pos.y - y) / -vel.y).max(0.0) } else { 0.0 };
        let mut x = pos.x + vel.x * tt;
        let (lo, hi) = (t.ball_radius, 1.0 - t.ball_radius);
        for _ in 0..4 {
            if x < lo {
                x = 2.0 * lo - x;
            }
            if x > hi {
                x = 2.0 * hi - x;
            }
        }
        x
    }

    /// Slide the centre towards `want`, no faster than [`SLEW`].
    fn slew(&mut self, want: f32, dt: f32) {
        let step = SLEW * dt;
        self.center += (want - self.center).clamp(-step, step);
    }

    /// Band direction (u.x > 0) for a normal `n`, with the tilt limited.
    fn dir_for_normal(n: Vec2) -> Vec2 {
        let mut n = n.normalize_or_zero();
        if n.y < MIN_NY {
            let s = if n.x >= 0.0 { 1.0 } else { -1.0 };
            n = Vec2::new(s * (1.0 - MIN_NY * MIN_NY).sqrt(), MIN_NY);
        }
        Vec2::new(n.y, -n.x)
    }

    /// The direction a shot should leave in to reach `to` from `from`, within 60 degrees of upright.
    fn out_dir(from: Vec2, to: Vec2) -> Vec2 {
        let mut r = (to - from).normalize_or_zero();
        if r.y < 0.5 {
            let s = if r.x >= 0.0 { 1.0 } else { -1.0 };
            r = Vec2::new(s * 0.866, 0.5);
        }
        r
    }

    fn ends(mid: Vec2, u: Vec2, w: f32, t: &Tunables) -> Vec<Vec2> {
        let half = u.x.abs() * w * 0.5;
        let (lo, hi) = (t.band_x_min + half, t.band_x_max - half);
        let m = Vec2::new(mid.x.clamp(lo, hi.max(lo)), mid.y);
        touches_for_ends(m - u * (w * 0.5), m + u * (w * 0.5), t).to_vec()
    }

    fn track(&mut self, sim: &FieldSim, aim: Option<Vec2>, dt: f32) -> Vec<Vec2> {
        let t = sim.tunables();
        let sk = self.skill;
        let tgt = Self::target(sim);
        // Pushing up into the ball as it comes.
        let near = tgt.is_some_and(|(p, _)| p.y - (sk.y + self.rise) < 0.34 && p.y > sk.y - 0.05);
        if sk.push > 0.0 && near {
            self.rise = (self.rise + sk.push * dt).min(0.3);
        } else {
            self.rise = (self.rise - 1.0 * dt).max(0.0);
        }
        let y = sk.y + self.rise;
        let mut u = Vec2::X;
        if let Some((p, v)) = tgt {
            let x = Self::predict_x(p, v, y, t);
            self.slew(x, dt);
            if sk.aim {
                if let Some(a) = aim {
                    let d = v.normalize_or_zero();
                    let r = Self::out_dir(Vec2::new(self.center, y), a);
                    u = Self::dir_for_normal(r - d);
                }
            }
        }
        Self::ends(Vec2::new(self.center, y), u, sk.width, t)
    }

    fn catch(&mut self, sim: &FieldSim, aim: Option<Vec2>, dt: f32) -> Vec<Vec2> {
        let t = sim.tunables();
        let sk = self.skill;
        let state = sim.band_state();
        if state == BandState::Holding {
            self.held_for += dt;
            let bv = sim.band_view();
            if self.hold_mid.is_none() {
                self.hold_mid = Some((bv.a + bv.b) * 0.5);
                self.hold_w = bv.width.max(MIN_WIDTH);
            }
            let mid = self.hold_mid.unwrap_or(Vec2::new(0.5, sk.y));
            let mut u = if bv.width > 1e-3 { ((bv.b - bv.a) / bv.width).normalize_or_zero() } else { Vec2::X };
            if sk.aim {
                if let (Some(a), Some(ball)) = (aim, sim.balls().iter().find(|b| b.is_held())) {
                    u = Self::dir_for_normal(Self::out_dir(ball.pos, a));
                }
            }
            if self.held_for >= sk.hold && sk.rate > 0.0 {
                self.hold_w += sk.rate * dt;
            }
            return Self::ends(mid, u, self.hold_w, t);
        }
        if self.hold_mid.take().is_some() {
            self.catches += 1;
        }
        self.held_for = 0.0;
        self.hold_w = MIN_WIDTH;
        let y = if sk.sink_first && self.catches == 0 { SINK_Y } else { sk.y };
        if let Some((p, v)) = Self::target(sim) {
            let x = Self::predict_x(p, v, y, t);
            self.slew(x, dt);
        }
        Self::ends(Vec2::new(self.center, y), Vec2::X, MIN_WIDTH, t)
    }

    fn pinch(&mut self, sim: &FieldSim, aim: Option<Vec2>, dt: f32) -> Vec<Vec2> {
        let t = sim.tunables();
        let sk = self.skill;
        let y = 0.5 - t.band_lift;
        let mut u = Vec2::X;
        if let Some((p, v)) = Self::target(sim) {
            let x = Self::predict_x(p, v, y + t.band_lift, t).clamp(PINCH_GAP * 0.5, 1.0 - PINCH_GAP * 0.5);
            self.slew(x, dt);
        }
        if sk.aim {
            if let Some(a) = aim {
                // A split leaves along the band's normal, so the normal itself points at the aim.
                u = Self::dir_for_normal(Self::out_dir(Vec2::new(self.center, 0.5), a));
            }
        }
        let h = PINCH_GAP * 0.5;
        vec![Vec2::new(self.center, y) - u * h, Vec2::new(self.center, y) + u * h]
    }

    fn snapper(&mut self, sim: &FieldSim, aim: Option<Vec2>, dt: f32, t: &Tunables) -> Vec<Vec2> {
        let _ = aim;
        match (self.snapped_for, sim.band_state()) {
            (None, BandState::Snapped) => self.snapped_for = Some(0.0),
            (Some(s), _) => self.snapped_for = Some(s + dt),
            _ => {}
        }
        // Pull wide until it snaps, then (after a beat) bring the thumbs in and bounce.
        let Some(since) = self.snapped_for else {
            return Self::ends(Vec2::new(0.5, 0.5), Vec2::X, t.max_width * 1.1, t);
        };
        if since < self.skill.hold.max(0.3) {
            return Self::ends(Vec2::new(0.5, 0.5), Vec2::X, t.max_width * 1.1, t);
        }
        let mut s = self.skill;
        s.mode = Mode::Track;
        let mut inner = AcademyPilot { skill: s, t: self.t, center: self.center, rise: 0.0, held_for: 0.0, hold_mid: None, hold_w: MIN_WIDTH, catches: 0, snapped_for: None };
        let out = inner.track(sim, None, dt);
        self.center = inner.center;
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use twang_core::{FieldLayout, Mode as FieldMode};

    fn sim() -> FieldSim {
        FieldSim::new(FieldLayout::new(FieldMode::Duel, vec![1]), Tunables::default(), 0)
    }

    #[test]
    fn the_tilt_helper_points_the_normal_where_asked_and_limits_it() {
        // Straight up: a flat band.
        let u = AcademyPilot::dir_for_normal(Vec2::Y);
        assert!((u - Vec2::X).length() < 1e-5);
        // Tilted right: the right end is lower (u.y < 0).
        let u = AcademyPilot::dir_for_normal(Vec2::new(0.3, 0.95));
        assert!(u.x > 0.0 && u.y < 0.0);
        // Far too steep: limited to 28 degrees.
        let u = AcademyPilot::dir_for_normal(Vec2::new(0.9, 0.3));
        assert!((u.y.abs() - 28f32.to_radians().sin()).abs() < 1e-3, "{u:?}");
    }

    #[test]
    fn the_pilot_places_the_band_ends_where_the_skill_asks() {
        let mut s = sim();
        let mut p = AcademyPilot::new(Skill::track(0.38, 0.5));
        s.spawn_ball_at(1, Vec2::new(0.4, 1.0), Vec2::new(0.0, -1.0), None);
        for _ in 0..60 {
            let th = p.touches(&s, None, 1.0 / 60.0);
            s.set_touches(&th);
            s.step(1.0 / 60.0);
        }
        let bv = s.band_view();
        assert!((bv.width - 0.38).abs() < 0.01, "{}", bv.width);
        assert!(((bv.a.y + bv.b.y) * 0.5 - 0.5).abs() < 0.01);
    }
}
