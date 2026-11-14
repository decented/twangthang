//! Drill controllers, driven by scripted players ("competent" and "perfect").
use rand::{Rng, SeedableRng};
use rand_pcg::Pcg64Mcg;
use std::collections::VecDeque;
use twang_core::*;

const DT: f32 = 1.0 / 60.0;
const BAND_Y: f32 = 0.5; // band end height; the thumbs sit `band_lift` below it

// ---- a scripted pair of thumbs ------------------------------------------------

#[derive(Clone, Copy)]
struct Skill {
    /// Hand speed limit (field units/s).
    hand_speed: f32,
    /// Delay before reacting to a new ball position (s).
    react: f32,
    /// Half-range of the per-ball catch x error.
    catch_err: f32,
    /// Seconds a ball is held before the player widens.
    hold: f32,
    /// Half-range of the aim (tilt) error in radians.
    tilt_err: f32,
    /// Widen-rate multiplier range, drawn per ball.
    rate_mul: (f32, f32),
    /// Ignores side-wall bounces when predicting where a ball lands, as a human
    /// tracking by eye would.
    naive: bool,
    /// Rate scale for firing (units/s), before the multiplier.
    fire_rate: f32,
}

/// Pilots never ask for more than this fraction of `max_width` (the stretch warning
/// starts at 85%).
const PILOT_MAX_WIDTH_FRAC: f32 = 0.8;

/// Gap between the pinched thumbs of the Split pilots (inside `overcharge_gap`).
const PINCH_GAP: f32 = 0.2;

/// The pilots close to the band's narrowest (a band now catches only there, was 0.20 wide).
/// Their skills' `catch_err` were set against the old, wider target, so the lateral error
/// is scaled by the ratio of the two catch tolerances (half-width plus ball radius).
const PILOT_CATCH_W: f32 = 0.14;
const PILOT_CATCH_W_WAS: f32 = 0.20;
/// How far the band widens from the pilots' catch width to the fire width (`slack_width` 0.30): the
/// aiming pilots add that pull to the flight time they lead a target by.
const FIRE_W_GAP: f32 = 0.30 - PILOT_CATCH_W;
fn catch_err_scale(t: &Tunables) -> f32 {
    (PILOT_CATCH_W * 0.5 + t.ball_radius) / (PILOT_CATCH_W_WAS * 0.5 + t.ball_radius)
}

const COMPETENT: Skill = Skill {
    hand_speed: 1.8,
    react: 0.2,
    catch_err: 0.07,
    hold: 0.45,
    tilt_err: 0.06,
    rate_mul: (0.75, 1.3),
    naive: true,
    fire_rate: 2.0,
};

const PERFECT: Skill = Skill {
    hand_speed: 8.0,
    react: 0.0,
    catch_err: 0.0,
    hold: 0.4,
    tilt_err: 0.0,
    rate_mul: (1.0, 1.0),
    naive: false,
    fire_rate: 2.8,
};

struct Pilot {
    s: Skill,
    rng: Pcg64Mcg,
    cx: f32,
    w: f32,
    tilt: f32,
    seen: VecDeque<(f32, f32)>,
    target_x: f32,
    err_ball: Option<BallId>,
    err: f32,
    /// A pinching (Split) pilot never narrowed its band: its band was always the clamp, so
    /// its aim error keeps its old size.
    pinching: bool,
    hold: f32,
    aim: Option<(f32, f32)>,
}

fn predict_x(pos: Vec2, vel: Vec2, y: f32, r: f32, w: f32, naive: bool) -> Option<f32> {
    if vel.y >= 0.0 || pos.y < y {
        return None;
    }
    let t = (pos.y - y) / -vel.y;
    if naive {
        return Some((pos.x + vel.x * t).clamp(r, w - r));
    }
    let span = w - 2.0 * r;
    let m = (pos.x - r + vel.x * t).rem_euclid(2.0 * span);
    Some(r + if m > span { 2.0 * span - m } else { m })
}

impl Pilot {
    fn new(s: Skill, seed: u64) -> Pilot {
        Pilot {
            s,
            rng: Pcg64Mcg::seed_from_u64(seed ^ 0x9111),
            cx: 0.5,
            w: PILOT_CATCH_W,
            tilt: 0.0,
            seen: VecDeque::new(),
            target_x: 0.5,
            err_ball: None,
            err: 0.0,
            pinching: false,
            hold: 0.0,
            aim: None,
        }
    }

    /// Follow the most urgent falling ball: sets `target_x` (with the pilot's
    /// reaction delay, per-ball error and way of predicting the bounce).
    fn track(&mut self, sim: &FieldSim, dt: f32) {
        let t = sim.tunables();
        let s = self.s;
        // Track the most urgent falling ball with a delay and a per-ball error.
        let mut threat: Option<(f32, BallId, f32)> = None;
        for b in sim.balls().iter().filter(|b| !b.is_held()) {
            if let Some(px) = predict_x(b.pos, b.vel, BAND_Y, t.ball_radius, t.field_w, s.naive) {
                let eta = (b.pos.y - BAND_Y) / -b.vel.y;
                if threat.is_none_or(|(e, ..)| eta < e) {
                    threat = Some((eta, b.id, px));
                }
            }
        }
        if let Some((_, id, px)) = threat {
            if self.err_ball != Some(id) {
                self.err_ball = Some(id);
                let e = if self.pinching { s.catch_err } else { s.catch_err * catch_err_scale(sim.tunables()) };
                self.err = if e > 0.0 { self.rng.gen_range(-e..=e) } else { 0.0 };
            }
            self.seen.push_back((0.0, px + self.err));
        } else {
            self.seen.clear();
            self.err_ball = None;
            self.target_x += (0.5 - self.target_x) * (dt * 2.0).min(1.0);
        }
        for e in &mut self.seen {
            e.0 += dt;
        }
        while let Some(&(age, x)) = self.seen.front() {
            if age >= s.react {
                self.target_x = x;
                self.seen.pop_front();
            } else {
                break;
            }
        }
    }

    /// Thumbs pinched `gap` apart (so the band overcharges) under the ball being
    /// tracked, slewing at the pilot's hand speed.
    fn pinch_touches(&mut self, sim: &FieldSim, dt: f32, gap: f32) -> [Vec2; 2] {
        self.pinching = true;
        self.track(sim, dt);
        let step = self.s.hand_speed * dt;
        let want = self.target_x.clamp(gap * 0.5, sim.tunables().field_w - gap * 0.5);
        self.cx += (want - self.cx).clamp(-step, step);
        let y = BAND_Y - sim.tunables().band_lift;
        [Vec2::new(self.cx - gap * 0.5, y), Vec2::new(self.cx + gap * 0.5, y)]
    }

    /// Touches for this frame. `aim` is asked once per catch for `(tilt, rate)`.
    fn touches(&mut self, sim: &FieldSim, dt: f32, mut aim: impl FnMut(&FieldSim, Vec2, &mut Pcg64Mcg) -> (f32, f32)) -> [Vec2; 2] {
        self.track(sim, dt);
        let t = sim.tunables();
        let s = self.s;
        let view = sim.band_view();
        let holding = view.state == BandState::Holding;
        let (mut goal_w, mut goal_tilt, mut w_rate) = (PILOT_CATCH_W, 0.0, 1.5);
        if holding {
            self.hold += dt;
            if self.aim.is_none() {
                let pos = view.held_ball.and_then(|id| sim.ball(id)).map(|b| b.pos).unwrap_or(Vec2::new(self.cx, BAND_Y));
                let (tilt, rate) = aim(sim, pos, &mut self.rng);
                let te = s.tilt_err;
                let jitter = if te > 0.0 { self.rng.gen_range(-te..=te) } else { 0.0 };
                self.aim = Some((tilt + jitter, rate));
            }
            let (tilt, rate) = self.aim.unwrap();
            goal_tilt = tilt;
            if self.hold >= s.hold {
                // Wide enough to cross the slack width and fire, never near the stretch
                // limit (full stretch snaps the band, the warning starts at 85%).
                goal_w = t.max_width * PILOT_MAX_WIDTH_FRAC;
                w_rate = rate;
            }
        } else {
            self.hold = 0.0;
            self.aim = None;
        }
        self.tilt += (goal_tilt - self.tilt) * (dt * 12.0).min(1.0);
        self.w += (goal_w - self.w).clamp(-w_rate * dt, w_rate * dt);
        let u = Vec2::new(self.tilt.cos(), -self.tilt.sin());
        let half_x = u.x.abs() * self.w * 0.5 + t.band_x_min;
        let want = if holding { self.cx } else { self.target_x };
        let goal = want.clamp(half_x, t.field_w - half_x);
        let step = s.hand_speed * dt;
        self.cx += (goal - self.cx).clamp(-step, step);
        let half = u * (self.w * 0.5);
        let reach_y = u.y.abs() * (self.w * 0.5 + t.band_offset);
        let (lo, hi) = (t.band_lift + reach_y, t.touch_zone_height() + t.band_lift - reach_y);
        let c = Vec2::new(self.cx, BAND_Y.min(hi).max(lo));
        twang_core::touches_for_ends(c - half, c + half, t)
    }

    fn fire_rate(&mut self) -> f32 {
        let (lo, hi) = self.s.rate_mul;
        let m = if hi > lo { self.rng.gen_range(lo..=hi) } else { lo };
        self.s.fire_rate * m
    }
}

// ---- aims -----------------------------------------------------------------------

/// Tilt that sends a ball from `from` toward `to`.
fn tilt_to(from: Vec2, to: Vec2) -> f32 {
    let d = to - from;
    d.x.atan2(d.y.max(0.05)).clamp(-0.9, 0.9)
}

/// Run a drill with a pilot until it finishes; returns it and the event tally.
struct Run {
    drill: Box<dyn Drill>,
    fired: Vec<f32>,
    snaps: u32,
    /// Snaps for any reason but the widen rate: held too long, or stretched to full width.
    bad_snaps: u32,
    /// The Handicap challenge's result in tenths (0 for the other drills).
    handicap: u8,
}

/// Snaps in these events for any reason but the widen rate (held too long, stretched).
fn count_bad_snaps(events: &[DrillEvent]) -> u32 {
    events
        .iter()
        .filter(|e| {
            matches!(
                e,
                DrillEvent::Field(FieldEvent::BandSnapped { reason: SnapReason::Held | SnapReason::Stretched, .. })
            )
        })
        .count() as u32
}

fn run_fire(seed: u64, skill: Skill) -> Run {
    let mut d = FireDrill::new(seed);
    let mut p = Pilot::new(skill, seed);
    let mut r = Run { drill: Box::new(FireDrill::new(0)), fired: vec![], snaps: 0, bad_snaps: 0, handicap: 0 };
    let mut rng_pick = Pcg64Mcg::seed_from_u64(seed ^ 0xF1);
    let mut bad_snaps = 0;
    while !d.finished() {
        let now = d.elapsed();
        let rate0 = p.fire_rate();
        let touches = p.touches(d.sim(), DT, |_sim, pos, _| {
            // Aim at a target, leading it by the flight time of a ~2.6 shot.
            let speed = 1.0 + 0.8 * rate0;
            let i = rng_pick.gen_range(0..3);
            let eta = skill.hold + FIRE_W_GAP / rate0 + (2.0 - pos.y) / speed;
            let tx = FireDrill::targets_at(now + eta)[i].x;
            (tilt_to(pos, Vec2::new(tx, 2.0)), rate0)
        });
        d.set_touches(&touches);
        d.step(DT);
        bad_snaps += count_bad_snaps(d.events());
        for e in d.events() {
            if let DrillEvent::Field(FieldEvent::Fired { speed, .. }) = e {
                r.fired.push(*speed);
            }
        }
    }
    r.bad_snaps = bad_snaps;
    r.drill = Box::new(d);
    r
}

fn run_catch(seed: u64, skill: Skill) -> Run {
    let mut d = CatchDrill::new(seed);
    let mut p = Pilot::new(skill, seed);
    let mut bad_snaps = 0;
    while !d.finished() {
        let touches = p.touches(d.sim(), DT, |_, _, _| (0.0, 1.5));
        d.set_touches(&touches);
        d.step(DT);
        bad_snaps += count_bad_snaps(d.events());
    }
    Run { drill: Box::new(d), fired: vec![], snaps: 0, bad_snaps, handicap: 0 }
}

fn run_snap(seed: u64, skill: Skill) -> Run {
    let mut d = SnapDrill::new(seed);
    let mut p = Pilot::new(skill, seed);
    let mut r = Run { drill: Box::new(SnapDrill::new(0)), fired: vec![], snaps: 0, bad_snaps: 0, handicap: 0 };
    let mut bad_snaps = 0;
    while !d.finished() {
        let rate = p.fire_rate();
        let touches = p.touches(d.sim(), DT, |_, _, _| (0.0, rate));
        d.set_touches(&touches);
        d.step(DT);
        bad_snaps += count_bad_snaps(d.events());
        for e in d.events() {
            match e {
                DrillEvent::Field(FieldEvent::Fired { speed, .. }) => r.fired.push(*speed),
                DrillEvent::Field(FieldEvent::Snapped { .. }) => r.snaps += 1,
                _ => {}
            }
        }
    }
    r.bad_snaps = bad_snaps;
    r.drill = Box::new(d);
    r
}

fn run_split(seed: u64, skill: Skill) -> Run {
    let mut d = SplitDrill::new(seed);
    let mut p = Pilot::new(skill, seed);
    let mut bad_snaps = 0;
    while !d.finished() {
        let touches = p.pinch_touches(d.sim(), DT, PINCH_GAP);
        d.set_touches(&touches);
        d.step(DT);
        bad_snaps += count_bad_snaps(d.events());
    }
    Run { drill: Box::new(d), fired: vec![], snaps: 0, bad_snaps, handicap: 0 }
}

fn run_lanes(seed: u64, skill: Skill) -> Run {
    let mut d = LanesDrill::new(seed);
    let mut p = Pilot::new(skill, seed);
    let mut r = Run { drill: Box::new(LanesDrill::new(0)), fired: vec![], snaps: 0, bad_snaps: 0, handicap: 0 };
    let mut bad_snaps = 0;
    while !d.finished() {
        let rate0 = p.fire_rate();
        let (lo, hi) = d.lane_span(d.target());
        let touches = p.touches(d.sim(), DT, |_, pos, _| (tilt_to(pos, Vec2::new((lo + hi) * 0.5, 2.0)), rate0));
        d.set_touches(&touches);
        d.step(DT);
        bad_snaps += count_bad_snaps(d.events());
        for e in d.events() {
            if let DrillEvent::Field(FieldEvent::Fired { speed, .. }) = e {
                r.fired.push(*speed);
            }
        }
    }
    r.bad_snaps = bad_snaps;
    r.drill = Box::new(d);
    r
}

/// A player who catches each ball and fires it straight up (the challenge only asks
/// for returns, not aim).
fn run_handicap(seed: u64, skill: Skill) -> Run {
    let mut d = HandicapDrill::new(seed);
    let mut p = Pilot::new(skill, seed);
    let mut r = Run { drill: Box::new(HandicapDrill::new(0)), fired: vec![], snaps: 0, bad_snaps: 0, handicap: 0 };
    let mut bad_snaps = 0;
    while !d.finished() {
        let rate0 = p.fire_rate();
        let touches = p.touches(d.sim(), DT, |_, _, _| (0.0, rate0));
        d.set_touches(&touches);
        d.step(DT);
        bad_snaps += count_bad_snaps(d.events());
        for e in d.events() {
            if let DrillEvent::Field(FieldEvent::Fired { speed, .. }) = e {
                r.fired.push(*speed);
            }
        }
    }
    r.bad_snaps = bad_snaps;
    r.handicap = d.result();
    r.bad_snaps = bad_snaps;
    r.drill = Box::new(d);
    r
}

fn play(kind: DrillKind, seed: u64, skill: Skill) -> Run {
    match kind {
        DrillKind::Catch => run_catch(seed, skill),
        DrillKind::Fire => run_fire(seed, skill),
        DrillKind::Snap => run_snap(seed, skill),
        DrillKind::Split => run_split(seed, skill),
        DrillKind::Lanes => run_lanes(seed, skill),
        DrillKind::Handicap => run_handicap(seed, skill),
    }
}

/// The "competent" player for each drill: a decent human. It tracks by eye (no
/// wall-bounce prediction), reacts in 0.2 s, aims within a few degrees and fires a
/// little under the power ceiling. Catch is played more loosely and Snap pushes the
/// rate harder, so it sometimes snaps.
fn competent(kind: DrillKind) -> Skill {
    match kind {
        DrillKind::Catch => Skill { hand_speed: 0.8, react: 0.45, catch_err: 0.12, ..COMPETENT },
        DrillKind::Snap => Skill { fire_rate: 2.4, ..COMPETENT },
        DrillKind::Split => Skill { hand_speed: 0.8, react: 0.45, catch_err: 0.12, ..COMPETENT },
        // Faster hands than before (0.8): a lane shot now needs the band closed to the catch width, and a
        // 0.14 band is a narrower target, so a hand that crosses the field slowly missed more balls.
        DrillKind::Lanes => Skill { hand_speed: 1.0, react: 0.45, catch_err: 0.12, tilt_err: 0.09, ..COMPETENT },
        DrillKind::Handicap => COMPETENT,
        DrillKind::Fire => COMPETENT,
    }
}

const SEEDS: std::ops::RangeInclusive<u64> = 1..=12;

/// A pilot that holds or stretches must respect the band rules: no drill pilot, competent
/// or perfect, ever holds a ball to the hold snap or asks for full width.
#[test]
fn drill_pilots_never_hold_too_long_or_stretch_to_full_width() {
    for kind in DrillKind::ALL {
        for seed in 1..=4u64 {
            for skill in [competent(kind), PERFECT] {
                let r = play(kind, seed, skill);
                assert_eq!(r.bad_snaps, 0, "{kind:?} seed {seed}: a pilot held too long or stretched");
            }
        }
    }
}

#[test]
fn competent_players_earn_silver_and_perfect_players_gold() {
    for kind in DrillKind::ALL {
        let Some(m) = kind.medals() else { continue };
        let mut comp = Vec::new();
        let mut perf = Vec::new();
        for seed in SEEDS {
            let c = play(kind, seed, competent(kind));
            let p = play(kind, seed, PERFECT);
            assert!(c.drill.finished() && p.drill.finished());
            comp.push(c.drill.score());
            perf.push(p.drill.score());
        }
        println!(
            "{:13} bronze {:3} silver {:3} gold {:3} | competent {:?} | perfect {:?}",
            kind.name(), m.bronze, m.silver, m.gold, comp, perf
        );
        for &c in &comp {
            assert_eq!(m.medal(c), Medal::Silver, "{kind:?} competent {c} vs {m:?}");
        }
        for &p in &perf {
            assert_eq!(m.medal(p), Medal::Gold, "{kind:?} perfect {p} vs {m:?}");
        }
    }
}

#[test]
fn medal_thresholds_are_ordered_and_map_scores() {
    assert!(DrillKind::Handicap.medals().is_none(), "the Handicap challenge has no medals");
    for kind in DrillKind::ALL {
        let Some(m) = kind.medals() else { continue };
        assert!(0 < m.bronze && m.bronze < m.silver && m.silver < m.gold, "{kind:?}");
        assert_eq!(m.medal(0), Medal::None);
        assert_eq!(m.medal(m.bronze - 1), Medal::None);
        assert_eq!(m.medal(m.bronze), Medal::Bronze);
        assert_eq!(m.medal(m.silver), Medal::Silver);
        assert_eq!(m.medal(m.gold + 100), Medal::Gold);
    }
}

#[test]
fn every_drill_runs_its_time_then_stops() {
    for kind in DrillKind::ALL {
        let mut d = kind.create(5);
        assert_eq!(d.kind(), kind);
        let secs = kind.secs();
        assert_eq!(secs, if kind == DrillKind::Handicap { HANDICAP_SECS } else { DRILL_SECS });
        assert!(!d.finished() && d.time_left() == secs && d.score() == 0 && d.streak() == 0);
        let mut finished_events = 0;
        let mut steps = 0;
        while !d.finished() {
            d.step(DT);
            steps += 1;
            finished_events += d.events().iter().filter(|e| matches!(e, DrillEvent::Finished)).count();
            assert!(steps < 6000, "never finished");
        }
        assert_eq!(finished_events, 1);
        let want = (secs * 60.0) as i32;
        assert!((want - 10..=want + 10).contains(&steps), "{kind:?} took {steps} steps");
        assert_eq!(d.time_left(), 0.0);
        // Idle player: nothing scored, every ball lost.
        assert_eq!(d.score(), 0, "{kind:?}");
        assert_eq!(d.medal(), Medal::None);
        // Finished drills ignore further steps and report no events.
        let score = d.score();
        d.step(DT);
        assert!(d.events().is_empty() && d.score() == score);
    }
}

#[test]
fn drills_are_deterministic_per_seed() {
    for kind in DrillKind::ALL {
        let a = play(kind, 7, competent(kind));
        let b = play(kind, 7, competent(kind));
        assert_eq!(a.drill.score(), b.drill.score(), "{kind:?}");
        assert_eq!(a.drill.best_streak(), b.drill.best_streak(), "{kind:?}");
        assert_eq!(a.fired, b.fired, "{kind:?}");
    }
}

#[test]
fn a_miss_resets_the_streak_but_not_the_drill() {
    let mut d = CatchDrill::new(3);
    let mut p = Pilot::new(PERFECT, 3);
    let mut peak = 0;
    let mut missed = false;
    while !d.finished() {
        // Perfect for 20 s, then hands off for 10 s (misses), then perfect again.
        let t = d.elapsed();
        let touches = if (20.0..30.0).contains(&t) {
            vec![]
        } else {
            p.touches(d.sim(), DT, |_, _, _| (0.0, 1.5)).to_vec()
        };
        d.set_touches(&touches);
        d.step(DT);
        if d.events().contains(&DrillEvent::Miss) {
            assert_eq!(d.streak(), 0);
            missed = true;
        }
        peak = peak.max(d.streak());
    }
    assert!(missed && peak >= 5);
    assert!(d.best_streak() >= peak);
    assert!(d.score() > 10, "drill kept going after the miss: {}", d.score());
}

#[test]
fn catch_speeds_rise() {
    let mut d = CatchDrill::new(1);
    let first = d.drop_speed();
    for _ in 0..(30.0 / DT) as usize {
        d.step(DT);
    }
    let mid = d.drop_speed();
    for _ in 0..(29.0 / DT) as usize {
        d.step(DT);
    }
    assert!(first < mid && mid < d.drop_speed());
    assert!(d.drop_speed() <= Tunables::default().max_ball_speed);
    assert!((first - CatchDrill::SPEED_START).abs() < 1e-3);
}

#[test]
fn fire_targets_sit_still_then_slide_after_20_seconds() {
    let at0 = FireDrill::targets_at(0.0);
    assert_eq!(at0.map(|t| t.x), FireDrill::TARGET_X);
    assert_eq!(FireDrill::targets_at(TARGETS_MOVE_AT), at0);
    assert_ne!(FireDrill::targets_at(TARGETS_MOVE_AT + 2.0), at0);
    // Never overlap or leave the edge.
    let mut t = 0.0;
    while t < 60.0 {
        let ts = FireDrill::targets_at(t);
        for w in ts.windows(2) {
            assert!(w[0].x + w[0].half_width < w[1].x - w[1].half_width);
        }
        assert!(ts[0].x - ts[0].half_width >= 0.0 && ts[2].x + ts[2].half_width <= 1.0);
        t += 0.1;
    }
    let mut d = FireDrill::new(1);
    assert_eq!(d.targets(), at0);
    for _ in 0..(25.0 / DT) as usize {
        d.step(DT);
    }
    assert_ne!(d.targets(), at0);
}

#[test]
fn fire_scores_only_power_shots_and_pays_a_bonus_for_speed() {
    let t = Tunables::default();
    assert_eq!(FireDrill::hit_points(t.power_threshold, &t), 1);
    assert_eq!(FireDrill::hit_points(t.max_fire_speed, &t), 3);
    // A gentle shot (rate 0.4, plus the charge from a slow pull, gives a launch well under the power threshold) into the
    // targets scores nothing, however well aimed.
    let gentle = Skill { fire_rate: 0.4, ..PERFECT };
    let r = run_fire(2, gentle);
    assert!(r.fired.iter().all(|&s| s < t.power_threshold), "{:?}", r.fired);
    assert_eq!(r.drill.score(), 0);
    // Power shots score more with speed: the 2.0 rate player earns less per hit than 2.8.
    let slow = run_fire(2, Skill { fire_rate: 1.4, tilt_err: 0.0, ..PERFECT });
    let fast = run_fire(2, PERFECT);
    assert!(slow.drill.score() < fast.drill.score());
}

#[test]
fn snap_costs_points_and_cooldown_and_the_meter_tracks_the_widen_rate() {
    let t = Tunables::default();
    // Reckless: always far over the snap rate.
    let mut d = SnapDrill::new(4);
    let mut p = Pilot::new(Skill { fire_rate: 4.5, rate_mul: (1.0, 1.0), ..PERFECT }, 4);
    let mut snaps = 0;
    let mut penalties = 0;
    let mut cooled = false;
    while !d.finished() {
        let touches = p.touches(d.sim(), DT, |_, _, _| (0.0, 4.5));
        d.set_touches(&touches);
        d.step(DT);
        for e in d.events() {
            match e {
                DrillEvent::Field(FieldEvent::Snapped { .. }) => snaps += 1,
                DrillEvent::Penalty { points } => {
                    assert_eq!(*points, SNAP_PENALTY);
                    penalties += 1;
                }
                _ => {}
            }
        }
        cooled |= d.sim().band_state() == BandState::Snapped;
    }
    assert!(snaps >= 10 && snaps == penalties, "snaps {snaps} penalties {penalties}");
    assert!(cooled, "snap cooldown never showed");
    assert_eq!(d.score(), 0, "score floors at zero");
    assert_eq!(d.snap_rate(), t.snap_rate);

    // Careful: the meter climbs near, but never past, the snap rate. The pilot widens at
    // 0.93 of it, above the near-snap warning (`near_snap_frac`) and under the snap.
    let careful = 0.93 * t.snap_rate;
    let mut d = SnapDrill::new(4);
    let mut p = Pilot::new(Skill { fire_rate: careful, ..PERFECT }, 4);
    let mut peak = 0.0f32;
    while !d.finished() {
        let touches = p.touches(d.sim(), DT, |_, _, _| (0.0, careful));
        d.set_touches(&touches);
        d.step(DT);
        peak = peak.max(d.widen_rate());
    }
    assert!(peak > 0.8 * d.snap_rate() && peak <= d.snap_rate(), "peak {peak}");
}

#[test]
fn fire_points_scale_with_speed() {
    let t = Tunables::default();
    assert_eq!(fire_points(0.0, &t), 0);
    assert_eq!(fire_points(t.fire_base, &t), 0);
    assert_eq!(fire_points(t.max_fire_speed, &t), 10);
    assert_eq!(fire_points(9.0, &t), 10);
    let mut prev = 0;
    let mut v = t.fire_base;
    while v <= t.max_fire_speed {
        let p = fire_points(v, &t);
        assert!(p >= prev);
        prev = p;
        v += 0.05;
    }
}

#[test]
fn firing_a_caught_ball_straight_away_is_not_a_miss() {
    // Catch, then fire at once (before the drill takes the ball off): it scored, so
    // the ball leaving through the top must not reset the streak.
    let mut d = CatchDrill::new(2);
    let mut p = Pilot::new(Skill { hold: 0.05, fire_rate: 2.0, ..PERFECT }, 2);
    let (mut fires, mut exits, mut caught) = (0, 0, None);
    while !d.finished() {
        let touches = p.touches(d.sim(), DT, |_, _, _| (0.0, 2.0));
        d.set_touches(&touches);
        d.step(DT);
        fires += d.events().iter().filter(|e| matches!(e, DrillEvent::Field(FieldEvent::Fired { .. }))).count();
        for e in d.events() {
            match e {
                DrillEvent::Field(FieldEvent::Caught { id, .. }) => caught = Some(*id),
                DrillEvent::Field(FieldEvent::BallExited { id, .. }) if caught == Some(*id) => {
                    exits += 1;
                    assert!(!d.events().contains(&DrillEvent::Miss), "a scored ball leaving counted as a miss");
                }
                _ => {}
            }
        }
    }
    assert!(exits >= 5, "only {exits} scored balls left through the top");
    assert!(fires >= 5, "only {fires} quick fires");
    // Every caught ball was fired away, and none of that counted as a miss: the streak
    // is only ever broken by a ball that really got past (these runs lose the odd one
    // to a wall rebound, but never the fired ones).
    assert!(d.best_streak() >= 5, "best streak {}", d.best_streak());
}

#[test]
fn a_ball_that_splits_in_a_drill_is_one_attempt() {
    // Keep a pinched (so overcharged) band under the dropped ball: it splits, and
    // both halves leave through the top. That is one miss, not one per half.
    let mut splits_seen = 0;
    for seed in 1..=4 {
        let mut d = CatchDrill::new(seed);
        let mut misses_this_ball = 0;
        let mut split_this_ball = false;
        while !d.finished() {
            let x = d.sim().balls().first().map_or(0.5, |b| b.pos.x).clamp(0.12, 0.88);
            d.set_touches(&[Vec2::new(x - 0.1, 0.3), Vec2::new(x + 0.1, 0.3)]);
            d.step(DT);
            for e in d.events() {
                match e {
                    DrillEvent::Spawned { .. } => (misses_this_ball, split_this_ball) = (0, false),
                    DrillEvent::Field(FieldEvent::Split { .. }) => split_this_ball = true,
                    DrillEvent::Miss => {
                        misses_this_ball += 1;
                        assert_eq!(misses_this_ball, 1, "seed {seed}: a split ball counted more than one attempt");
                        splits_seen += split_this_ball as u32;
                    }
                    DrillEvent::Scored { .. } => panic!("an overcharged band never catches"),
                    _ => {}
                }
            }
        }
    }
    assert!(splits_seen >= 3, "only {splits_seen} split balls were settled");
}

#[test]
fn a_drill_runs_at_one_and_can_set_its_handicap_mid_run() {
    for kind in DrillKind::ALL {
        let mut d = kind.create(1);
        let start = if kind == DrillKind::Handicap { HandicapDrill::START } else { 10 };
        assert_eq!(d.sim().handicap(), start, "{kind:?} starts at its own level (1.0 unless the challenge)");
        d.step(1.0);
        d.set_handicap(8);
        assert_eq!(d.sim().handicap(), 8);
        d.step(1.0);
        d.set_handicap(40);
        assert_eq!(d.sim().handicap(), 15, "clamped");
    }
}

// ---- Split ------------------------------------------------------------------------

#[test]
fn split_scores_each_ball_once_and_waits_for_the_halves_to_leave() {
    let mut d = SplitDrill::new(3);
    let mut p = Pilot::new(PERFECT, 3);
    let (mut balls, mut splits, mut scored) = (0, 0, 0);
    let mut this_ball = (0, 0);
    let mut halves_seen = 0;
    while !d.finished() {
        let touches = p.pinch_touches(d.sim(), DT, PINCH_GAP);
        d.set_touches(&touches);
        let empty_before = d.sim().balls().is_empty();
        d.step(DT);
        for e in d.events() {
            match e {
                DrillEvent::Spawned { .. } => {
                    // The next ball only drops once the halves of the last one are gone.
                    assert!(empty_before, "a ball dropped while the field still held halves");
                    balls += 1;
                    this_ball = (0, 0);
                }
                DrillEvent::Field(FieldEvent::Split { .. }) => {
                    splits += 1;
                    this_ball.0 += 1;
                }
                DrillEvent::Scored { points, .. } => {
                    assert_eq!(*points, 1);
                    scored += 1;
                    this_ball.1 += 1;
                    assert_eq!(this_ball.1, 1, "a ball scored twice");
                }
                _ => {}
            }
        }
        halves_seen = halves_seen.max(d.sim().balls().len());
    }
    assert_eq!(halves_seen, 2, "a split leaves two halves on the field");
    assert!(balls >= 15);
    assert_eq!(splits, scored, "one point per split ball");
    assert_eq!(d.score(), scored);
    assert_eq!(d.streak(), d.best_streak(), "a perfect pinch never missed");
}

#[test]
fn a_ball_that_is_bounced_or_caught_instead_of_split_is_a_miss() {
    // A taut band across the field bounces every ball: no split, no score.
    let mut d = SplitDrill::new(5);
    let mut misses = 0;
    while !d.finished() {
        d.set_touches(&[Vec2::new(0.1, 0.3), Vec2::new(0.9, 0.3)]);
        d.step(DT);
        misses += d.events().iter().filter(|e| matches!(e, DrillEvent::Miss)).count();
    }
    assert_eq!(d.score(), 0);
    assert!(misses >= 10, "{misses}");
    // A slack, narrow band catches the ball: also no score, and the held ball is taken
    // off so the drill goes on.
    let mut d = SplitDrill::new(5);
    let mut p = Pilot::new(PERFECT, 5);
    let (mut caught, mut spawned) = (0, 0);
    while !d.finished() {
        let touches = p.touches(d.sim(), DT, |_, _, _| (0.0, 1.5));
        d.set_touches(&touches);
        d.step(DT);
        for e in d.events() {
            match e {
                DrillEvent::Field(FieldEvent::Caught { .. }) => caught += 1,
                DrillEvent::Spawned { .. } => spawned += 1,
                _ => {}
            }
        }
    }
    assert_eq!(d.score(), 0);
    assert!(caught >= 10 && spawned >= 15, "caught {caught}, spawned {spawned}");
}

// ---- Handicap challenge -------------------------------------------------------------

/// Drive the challenge: `play` decides, from the elapsed time, whether the pilot plays.
fn drive_handicap(seed: u64, skill: Skill, play_until: f32) -> (HandicapDrill, Vec<(u32, u8)>, Vec<u8>) {
    let mut d = HandicapDrill::new(seed);
    let mut p = Pilot::new(skill, seed);
    // (clean returns so far, level) at each level change; the level after every step.
    let mut changes = Vec::new();
    let mut levels = Vec::new();
    while !d.finished() {
        let touches = if d.elapsed() < play_until { p.touches(d.sim(), DT, |_, _, _| (0.0, 2.0)).to_vec() } else { vec![] };
        d.set_touches(&touches);
        d.step(DT);
        for e in d.events() {
            if let DrillEvent::Level { tenths } = e {
                changes.push((d.score(), *tenths));
            }
        }
        levels.push(d.level());
        assert_eq!(d.sim().handicap(), d.level(), "the field follows the level");
    }
    (d, changes, levels)
}

#[test]
fn the_challenge_starts_at_point_eight_and_steps_up_after_three_clean_returns() {
    let d = HandicapDrill::new(1);
    assert_eq!((d.level(), d.sim().handicap(), d.result()), (8, 8, 5));
    let (d, changes, _) = drive_handicap(1, PERFECT, 1e9);
    // 9 after the 3rd return, 10 after the 6th ... and the cap at 15 (the 15th level
    // is reached after 21 returns; further sets of three stay at 15).
    for (i, &(returns, tenths)) in changes.iter().enumerate() {
        assert_eq!(returns, 3 * (i as u32 + 1), "change {i}");
        assert_eq!(tenths, (9 + i as u8).min(15), "change {i}");
    }
    assert!(changes.len() >= 7 && changes[6].1 == 15);
    assert_eq!(d.level(), 15, "clamped at 1.5");
    assert_eq!(d.result(), 15);
    assert_eq!(d.score(), d.best_streak(), "no misses");
    assert_eq!(d.medal(), Medal::None, "no medals");
}

#[test]
fn a_miss_drops_the_level_by_a_tenth_restarts_the_count_and_clamps_at_half() {
    // Hands off: every ball is lost. 8 -> 7 -> 6 -> 5 and then it stays at 5.
    let (d, changes, levels) = drive_handicap(2, PERFECT, 0.0);
    let tenths: Vec<u8> = changes.iter().map(|c| c.1).collect();
    assert_eq!(&tenths[..4], &[7, 6, 5, 5]);
    assert!(tenths.iter().all(|&t| (5..=15).contains(&t)));
    assert_eq!(*levels.iter().min().unwrap(), 5);
    assert_eq!(d.level(), 5);
    assert_eq!(d.score(), 0);
    assert_eq!(d.result(), 5, "a level never held for three returns still gives 0.5");

    // A miss mid-count starts the count again: 2 returns, a miss, then 3 more returns
    // are needed. Play perfectly for a while, then step away: the level falls, but
    // the result is the highest level HELD for three returns, not the current one.
    let (d, _, _) = drive_handicap(2, PERFECT, 30.0);
    assert!(d.level() < 15, "the level fell once play stopped: {}", d.level());
    assert_eq!(d.level(), 5);
    let held = d.result();
    assert!((10..=15).contains(&held), "30 perfect seconds hold about 1.3: {held}");
}

#[test]
fn the_challenge_counts_a_split_ball_as_one_return() {
    // A pinched (overcharged) band splits every ball; both halves leave through the
    // top, which is still one clean return per ball.
    let mut d = HandicapDrill::new(4);
    let mut p = Pilot::new(PERFECT, 4);
    let (mut spawned, mut splits) = (0, 0);
    while !d.finished() {
        let touches = p.pinch_touches(d.sim(), DT, PINCH_GAP);
        d.set_touches(&touches);
        d.step(DT);
        for e in d.events() {
            match e {
                DrillEvent::Spawned { .. } => spawned += 1,
                DrillEvent::Field(FieldEvent::Split { .. }) => splits += 1,
                _ => {}
            }
        }
    }
    assert!(splits >= 20, "{splits}");
    // One return per split ball (the last may still be in the air when the time is up).
    let in_flight = u32::from(!d.sim().balls().is_empty());
    assert_eq!(d.score() + in_flight, splits, "spawned {spawned}");
    assert_eq!(d.result(), 15);
}

#[test]
fn a_miss_in_the_middle_of_a_count_starts_the_count_again() {
    let mut d = HandicapDrill::new(9);
    let mut p = Pilot::new(PERFECT, 9);
    let mut hands_off = false;
    let mut at_miss = None;
    while !d.finished() {
        let touches = if hands_off { vec![] } else { p.touches(d.sim(), DT, |_, _, _| (0.0, 2.0)).to_vec() };
        d.set_touches(&touches);
        d.step(DT);
        if !hands_off && at_miss.is_none() && d.returns_at_level() == 2 {
            assert_eq!(d.level(), 8);
            hands_off = true;
        }
        if hands_off && at_miss.is_none() && d.events().contains(&DrillEvent::Miss) {
            // Two returns were banked, then a ball was lost: back a tenth and back to zero.
            assert_eq!((d.level(), d.returns_at_level(), d.score()), (7, 0, 2));
            at_miss = Some(d.score());
            hands_off = false;
        }
        if let (Some(base), false) = (at_miss, hands_off) {
            // Three more returns at 0.7 are needed to go up; two are not enough.
            let made = d.score() - base;
            assert_eq!(d.level(), if made >= 3 { 8 } else { 7 }, "after {made} returns");
            if made >= 3 {
                break;
            }
        }
    }
    assert!(at_miss.is_some(), "the miss never came");
    assert_eq!(d.level(), 8);
    assert_eq!(d.result(), 7, "0.7 was held for three returns, 0.8 not yet");
}

#[test]
fn pilots_find_their_handicap() {
    let loose = Skill { hand_speed: 0.8, react: 0.45, catch_err: 0.12, ..COMPETENT };
    for seed in SEEDS {
        let perfect = run_handicap(seed, PERFECT).handicap;
        let comp = run_handicap(seed, competent(DrillKind::Handicap)).handicap;
        let beginner = run_handicap(seed, loose).handicap;
        assert_eq!(perfect, 15, "seed {seed}");
        assert!(comp >= 12, "seed {seed}: competent {comp}");
        assert!((5..=11).contains(&beginner), "seed {seed}: beginner {beginner}");
        assert!(beginner < comp);
    }
}

// ---- Lanes --------------------------------------------------------------------------

#[test]
fn only_the_highlighted_lane_scores() {
    let (mut on_target, mut off_target) = (None, None);
    for (off, slot) in [(false, &mut on_target), (true, &mut off_target)] {
        let mut d = LanesDrill::new(8);
        let mut p = Pilot::new(PERFECT, 8);
        let (mut exits, mut scored_exits, mut targets) = (0, 0, vec![d.target()]);
        while !d.finished() {
            let aim = (d.target() + off as usize) % LanesDrill::LANES;
            let (lo, hi) = d.lane_span(aim);
            let touches = p.touches(d.sim(), DT, |_, pos, _| (tilt_to(pos, Vec2::new((lo + hi) * 0.5, 2.0)), 2.0));
            d.set_touches(&touches);
            let before = d.score();
            let target_before = d.target();
            d.step(DT);
            for e in d.events() {
                if let DrillEvent::Field(FieldEvent::BallExited { via: Exit::Lane { x, .. }, .. }) = e {
                    exits += 1;
                    let lane = lane_index(*x, LanesDrill::LANES, 1.0);
                    // A lane other than the highlighted one never scores.
                    if lane != target_before {
                        assert_eq!(d.score(), before, "lane {lane} scored while {target_before} was lit");
                    } else {
                        scored_exits += 1;
                    }
                }
            }
            if targets.last() != Some(&d.target()) {
                targets.push(d.target());
            }
        }
        assert!(exits >= 10, "{exits} shots left the field");
        // The highlight moves on after every ball, never staying on the same lane.
        assert!(targets.len() >= 10 && targets.windows(2).all(|w| w[0] != w[1]));
        assert!(targets.iter().all(|&t| t < LanesDrill::LANES));
        *slot = Some((d.score(), scored_exits));
    }
    let (on, on_exits) = on_target.unwrap();
    let (off, off_exits) = off_target.unwrap();
    assert!(on >= 20 && on <= on_exits, "aiming at the lit lane: {on} of {on_exits}");
    assert_eq!((off, off_exits), (0, 0), "aiming at an unlit lane scores nothing");
}

#[test]
fn a_bounce_through_the_lit_lane_does_not_score_only_a_fired_ball_does() {
    // A taut band across the field bounces every ball back out through the top, now and
    // then through the lit lane: a bounce is not an aimed shot.
    let mut d = LanesDrill::new(6);
    let mut exits = 0;
    while !d.finished() {
        d.set_touches(&[Vec2::new(0.1, 0.3), Vec2::new(0.9, 0.3)]);
        d.step(DT);
        exits += d.events().iter().filter(|e| matches!(e, DrillEvent::Field(FieldEvent::BallExited { .. }))).count();
    }
    assert!(exits >= 10, "{exits}");
    assert_eq!(d.score(), 0);
}

#[test]
fn the_three_lanes_split_the_top_edge_evenly() {
    let d = LanesDrill::new(1);
    let spans: Vec<(f32, f32)> = (0..3).map(|i| d.lane_span(i)).collect();
    assert!((spans[0].1 - 1.0 / 3.0).abs() < 1e-6 && spans[0].1 == spans[1].0 && spans[1].1 == spans[2].0 && (spans[2].1 - 1.0).abs() < 1e-6);
    assert_eq!(d.sim().layout().lanes.len(), 3);
    assert!(d.sim().wells().is_empty() && d.sim().hole().is_none(), "no obstacles on the practice field");
}
