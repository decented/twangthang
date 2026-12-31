//! Balance measurements for the Climb (tests only): every level played at a chosen tier by
//! a fixed-strength reference player, many seeds, and the table written out for review.
//!
//! * **Matches**: the reference is a bot at [`REF_MATCH_SKILL`] playing as you (the same
//!   `SkillBot` the opponents are made of, so skill means the same thing on both sides).
//! * **Challenges**: the scripted pilot made human by [`NoisyPilot`]: a reaction lag, a
//!   wandering hand and now and then a lapse, all set by one number, [`REF_PILOT_SKILL`].
//!
//! The tier is held for the whole run (no slip changes it), so each row measures one
//! version of one level.

use super::academy_pilot::AcademyPilot;
use super::challenge::{ChallengeRun, Standing};
use super::levels::{self, Level, Stage, Wells};
use crate::ui::screens::solo_game::{SoloEnd, SoloGameScreen};
use crate::ui::screens::test_support::{temp_dir, Harness};
use crate::ui::screens::{Screen, Transition};
use twang_core::{FieldSim, Tunables, Vec2};

/// The skill of the bot standing in for a good player in the match sweeps.
pub const REF_MATCH_SKILL: f32 = 1.0;
/// The skill of the noisy pilot standing in for a good player in the challenge sweeps (0..1).
pub const REF_PILOT_SKILL: f32 = 0.2;

/// A reference player: how well the bot standing in for you plays the matches, and how
/// human the scripted pilot is in the challenges.
#[derive(Clone, Copy, Debug)]
pub struct Reference {
    /// For the tables.
    pub name: &'static str,
    /// The skill of the bot that plays your side of a match.
    pub match_skill: f32,
    /// The pilot's skill in the challenges (0..1, see [`NoisyPilot`]).
    pub pilot_skill: f32,
}

/// The good player the whole Climb is measured against.
pub const STRONG: Reference = Reference {
    name: "strong",
    match_skill: REF_MATCH_SKILL,
    pilot_skill: REF_PILOT_SKILL,
};
/// A much weaker player (a bot of skill 0.4, a noisier pilot): the early levels are read
/// against this one, where the strong player is already at the ceiling.
pub const WEAK: Reference = Reference {
    name: "weak",
    match_skill: 0.4,
    pilot_skill: 0.05,
};

/// A scripted pilot with a human's flaws, driven by one skill number in 0..1.
pub struct NoisyPilot {
    inner: AcademyPilot,
    rng: u64,
    lag: f32,
    jitter: f32,
    lapse_every: f32,
    lapse_len: f32,
    smooth: Vec<Vec2>,
    offset: Vec2,
    t: f32,
    frozen_until: f32,
    /// Mean seconds the hand rests after each success (a person takes a breath).
    think: f32,
}

impl NoisyPilot {
    /// `skill` 1 is the scripted pilot itself; lower is a slower, shakier hand.
    pub fn new(inner: AcademyPilot, seed: u64, skill: f32) -> NoisyPilot {
        let s = skill.clamp(0.0, 1.0);
        let mut pilot = NoisyPilot {
            inner,
            rng: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
            lag: 0.03 + 0.4 * (1.0 - s),
            jitter: 0.16 * (1.0 - s),
            lapse_every: 4.0 + 20.0 * s,
            lapse_len: 0.5 * (1.0 - s) + 0.05,
            smooth: Vec::new(),
            offset: Vec2::ZERO,
            t: 0.0,
            frozen_until: 0.0,
            think: 2.5 * (1.0 - s),
        };
        // A person does not start on the beat: the hand comes up some time in the first few
        // seconds. This is what spreads the finishing times of a clean run (without it they
        // are the serve cadence to a tenth of a second and a par clock is a knife edge).
        let wait = pilot.rand01() * 4.0 * (1.0 - s);
        pilot.frozen_until = wait;
        pilot
    }

    fn rand01(&mut self) -> f32 {
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        ((self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32) / (1u64 << 24) as f32
    }

    /// The hand rests a moment (after a success): a random pause with the pilot's mean.
    pub fn rest(&mut self) {
        let u = self.rand01().max(1e-3);
        self.frozen_until = self.t + -u.ln() * self.think;
    }

    fn gauss(&mut self) -> f32 {
        (0..4).map(|_| self.rand01()).sum::<f32>() - 2.0
    }

    /// Thumbs for this frame.
    pub fn touches(&mut self, sim: &FieldSim, aim: Option<Vec2>, dt: f32) -> Vec<Vec2> {
        let ideal = self.inner.touches(sim, aim, dt);
        self.t += dt;
        if self.t < self.frozen_until {
            return self.smooth.clone();
        }
        if self.rand01() < dt / self.lapse_every {
            self.frozen_until = self.t + self.lapse_len;
        }
        let (gx, gy) = (self.gauss(), self.gauss());
        self.offset +=
            -self.offset * (dt / 0.5) + Vec2::new(gx, gy * 0.3) * (self.jitter * dt.sqrt());
        let target: Vec<Vec2> = ideal.iter().map(|p| *p + self.offset).collect();
        if self.smooth.len() != target.len() {
            self.smooth = target;
        } else {
            let k = 1.0 - (-dt / self.lag.max(1e-3)).exp();
            for (s, t) in self.smooth.iter_mut().zip(&target) {
                *s += (*t - *s) * k;
            }
        }
        self.smooth.clone()
    }
}

/// One challenge run by the noisy pilot at a held tier.
#[derive(Clone, Copy, Debug, Default)]
pub struct ChallengeEval {
    pub completed: bool,
    pub secs: f32,
    pub misses: u32,
    /// Slips (balls lost, wrong tries, the par clock), live runs only.
    pub slips: u8,
    /// Stars earned: the tier it finished on (0 = failed).
    pub stars: u8,
}

/// Play challenge level `n` on the tier after `slips` slips with the reference pilot.
pub fn eval_challenge(n: usize, slips: u8, seed: u64, pilot_skill: f32) -> ChallengeEval {
    let spec = levels::level(n)
        .as_challenge()
        .cloned()
        .expect("a challenge level");
    eval_challenge_spec(n, &spec, Some(slips), seed, pilot_skill)
}

/// As [`eval_challenge`] for any spec in level `n`'s slot.
pub fn eval_challenge_spec(
    n: usize,
    spec: &super::challenge::ChallengeSpec,
    slips: Option<u8>,
    seed: u64,
    pilot_skill: f32,
) -> ChallengeEval {
    let spec = spec.clone();
    // `None`: a live run as in play (it starts on tier 3 and drops tiers as it slips).
    let mut run = match slips {
        Some(k) => ChallengeRun::frozen_at(spec, k),
        None => ChallengeRun::new(spec),
    };
    let mut pilot = NoisyPilot::new(run.pilot(), seed.wrapping_add(n as u64 * 7919), pilot_skill);
    let dt = 1.0 / 60.0;
    let mut guard = 0;
    while run.standing() == Standing::Running && guard < 60 * 400 {
        let th = pilot.touches(run.run().sim(), run.aim_point(), dt);
        let out = run.step(dt, &th);
        if out.counted {
            pilot.rest();
        }
        guard += 1;
    }
    ChallengeEval {
        completed: run.standing() == Standing::Passed,
        secs: run.elapsed,
        misses: run.misses,
        slips: run.slips,
        stars: if run.standing() == Standing::Passed {
            run.stars()
        } else {
            0
        },
    }
}

/// One match played by the reference bot at a held tier.
#[derive(Clone, Copy, Debug, Default)]
pub struct MatchEval {
    pub won: bool,
    pub secs: f32,
    pub conceded: u32,
    pub scored: u32,
    /// Stars earned (0 = lost): follows the goals conceded.
    pub stars: u8,
}

/// Play match level `n` on the tier after `slips` slips with the reference bot as the player.
/// `slips` = `None` plays it live, as in play: it starts on tier 3 and every goal conceded
/// drops a tier.
pub fn eval_match(
    h: &mut Harness,
    n: usize,
    slips: Option<u8>,
    seed: u64,
    ref_skill: f32,
) -> MatchEval {
    h.opts.seed = Some(seed.wrapping_add(n as u64 * 104_729));
    let opts = h.opts.clone();
    let mut s = SoloGameScreen::climb(n, "Ref", 0, 10, Tunables::default(), &opts)
        .with_reference_player(ref_skill);
    if let Some(k) = slips {
        s = s.at_tier(k);
    }
    let dt = 1.0 / 20.0;
    let mut t = 0.0;
    let mut secs = 600.0;
    while t < 600.0 {
        if let Transition::To(_) = s.update(&mut h.ctx(dt, 0.0)) {
            secs = t;
            break;
        }
        t += dt;
    }
    let won = s.ending() == Some(SoloEnd::Won);
    MatchEval {
        won,
        secs,
        conceded: s.conceded,
        scored: s.my_score(),
        stars: if won {
            crate::game::solo::stars_for(s.conceded)
        } else {
            0
        },
    }
}

/// A harness for the match sweeps.
pub fn harness() -> Harness {
    let mut h = Harness::new();
    h.data_dir = temp_dir("climb-eval");
    h.opts.autoplay = true;
    h
}

/// One measured cell: a level on a tier.
#[derive(Clone, Copy, Debug, Default)]
pub struct Cell {
    /// Share of runs completed (matches: won).
    pub rate: f32,
    /// Mean seconds a run took.
    pub secs: f32,
    /// Mean goals conceded by the player (matches) or balls lost (challenges).
    pub lost: f32,
    /// Mean goals scored by the player (matches only).
    pub scored: f32,
}

/// How live runs of a level end: the share earning 3, 2 and 1 stars, and the share failed.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stars {
    /// Exact live completions, before converting to rates.
    pub completed: u32,
    /// 3 stars: finished on tier 3, no slip at all (the "Flawless" rate).
    pub three: f32,
    /// 2 stars.
    pub two: f32,
    /// 1 star.
    pub one: f32,
    /// Failed (lost the match, ran out of time or lives).
    pub fail: f32,
}

/// Measure level `n` on a tier over `seeds` runs.
pub fn measure(h: &mut Harness, n: usize, slips: u8, seeds: u32, r: &Reference) -> Cell {
    let (mut won, mut secs, mut lost, mut scored) = (0.0, 0.0, 0.0, 0.0);
    for k in 0..seeds {
        let seed = 1000 + k as u64;
        if levels::level(n).is_challenge() {
            let e = eval_challenge(n, slips, seed, r.pilot_skill);
            won += e.completed as u32 as f32;
            secs += e.secs;
            lost += e.misses as f32;
        } else {
            let e = eval_match(h, n, Some(slips), seed, r.match_skill);
            won += e.won as u32 as f32;
            secs += e.secs;
            lost += e.conceded as f32;
            scored += e.scored as f32;
        }
    }
    let k = seeds.max(1) as f32;
    Cell {
        rate: won / k,
        secs: secs / k,
        lost: lost / k,
        scored: scored / k,
    }
}

/// Measure level `n` played live (start on tier 3, drop a tier at every slip) over `seeds` runs.
pub fn measure_live(h: &mut Harness, n: usize, seeds: u32, r: &Reference) -> Stars {
    let mut c = [0u32; 4];
    for k in 0..seeds {
        let seed = 1000 + k as u64;
        let stars = if levels::level(n).is_challenge() {
            let spec = levels::level(n)
                .as_challenge()
                .cloned()
                .expect("a challenge level");
            eval_challenge_spec(n, &spec, None, seed, r.pilot_skill).stars
        } else {
            eval_match(h, n, None, seed, r.match_skill).stars
        };
        c[stars as usize] += 1;
    }
    let k = seeds.max(1) as f32;
    Stars {
        completed: seeds - c[0],
        three: c[3] as f32 / k,
        two: c[2] as f32 / k,
        one: c[1] as f32 / k,
        fail: c[0] as f32 / k,
    }
}

fn wells_text(w: &Wells) -> String {
    match w {
        Wells::None => "none".into(),
        Wells::ComeAndGo => "come and go".into(),
        Wells::Fixed(p) => format!("{} fixed", p.len()),
    }
}

/// A level's parameters on a tier, as one line.
pub fn params_text(l: &Level, slips: u8) -> String {
    match &l.stage {
        Stage::Match(m) => {
            let (skill, speed) = m.at_slips(slips);
            format!("{} bot(s), skill {:.3}, ball speed x{:.3}, {} ball(s), wells {}, {} bumper(s), you {} lives and the bot(s) {}", m.bots, skill, speed, m.balls_in_play(), wells_text(&m.wells), m.bumpers.len(), m.lives, m.bot_lives)
        }
        Stage::Challenge(c) => {
            let (speed, secs, ring) = c.at_slips(slips);
            let moving = c
                .extras
                .rings
                .iter()
                .filter(|r| !matches!(r.path, twang_core::RingPath::Still))
                .count();
            let what = match c.kind {
                super::challenge::ChallengeKind::Targets => format!(
                    "{} rings (r {:.3}, {} moving)",
                    c.extras.rings.len(),
                    c.extras.rings.first().map_or(0.0, |r| r.radius * ring),
                    moving
                ),
                super::challenge::ChallengeKind::Rally => format!(
                    "{} bounces, +{:.1}%/bounce up to {:.1}",
                    c.goal,
                    c.rally_gain * 100.0,
                    c.rally_cap
                ),
                super::challenge::ChallengeKind::Power => format!("{} power shots", c.goal),
                super::challenge::ChallengeKind::Split => format!("{} splits", c.goal),
                crate::game::challenge::ChallengeKind::Survive => format!(
                    "survive {} s, drops every {:.2}..{:.2} s, 3 lives",
                    c.goal,
                    c.rain.0 * (1.0 + super::challenge::TIER_TIME_STEP * slips as f32),
                    c.rain.1 * (1.0 + super::challenge::TIER_TIME_STEP * slips as f32)
                ),
                super::challenge::ChallengeKind::Precision => format!(
                    "{} shots into the lit gap of {} (gap +{:.0}%)",
                    c.goal,
                    c.segments,
                    100.0 * (ring - 1.0)
                ),
                super::challenge::ChallengeKind::Curve
                | super::challenge::ChallengeKind::WallBank
                | super::challenge::ChallengeKind::BumperBank => format!(
                    "{} curved or banked goals (r {:.3}, {} moving)",
                    c.goal,
                    c.extras.rings.first().map_or(0.0, |r| r.radius * ring),
                    moving
                ),
            };
            let extras = format!(
                "{} bumper(s), {} fixed well(s)",
                c.extras.bumpers.len(),
                c.extras.wells.len()
            );
            if c.kind == crate::game::challenge::ChallengeKind::Survive {
                format!("{} | no par | ball speed {:.2} | {}", what, speed, extras)
            } else {
                let par = c
                    .par_at(slips)
                    .map_or("no par".to_string(), |p| format!("par {p:.1} s"));
                format!(
                    "{} in {:.1} s ({par}) | ball speed {:.2} | {}",
                    what, secs, speed, extras
                )
            }
        }
    }
}

/// Run `f` over `items` on all the cores, each with a harness of its own, results in order.
fn par_map<T: Send>(items: Vec<usize>, f: impl Fn(&mut Harness, usize) -> T + Sync) -> Vec<T> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let next = AtomicUsize::new(0);
    let out: std::sync::Mutex<Vec<Option<T>>> =
        std::sync::Mutex::new((0..items.len()).map(|_| None).collect());
    let threads = std::thread::available_parallelism()
        .map_or(2, |n| n.get())
        .min(8);
    std::thread::scope(|sc| {
        for _ in 0..threads {
            sc.spawn(|| {
                let mut h = harness();
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= items.len() {
                        break;
                    }
                    let v = f(&mut h, items[i]);
                    out.lock().unwrap()[i] = Some(v);
                }
                let _ = std::fs::remove_dir_all(&h.data_dir);
            });
        }
    });
    out.into_inner()
        .unwrap()
        .into_iter()
        .map(|x| x.expect("every item ran"))
        .collect()
}

/// How live runs of levels 1 to `upto` end, for a reference, over `seeds` seeds each.
pub fn live_curve(seeds: u32, r: &Reference, upto: usize) -> Vec<Stars> {
    par_map((1..=upto).collect(), |h, n| measure_live(h, n, seeds, r))
}

/// The five-level centred moving average (shorter at the two ends).
pub fn moving_average(v: &[f32]) -> Vec<f32> {
    (0..v.len())
        .map(|i| {
            let w = &v[i.saturating_sub(2)..(i + 3).min(v.len())];
            w.iter().sum::<f32>() / w.len() as f32
        })
        .collect()
}

/// What the rules for a smooth curve say about a series of 3-star rates, level 1 first.
#[derive(Clone, Debug)]
pub struct CurveCheck {
    /// The moving average.
    pub ma: Vec<f32>,
    /// The biggest rise of the moving average from one level to the next, and the level it rises to.
    pub worst_rise: (f32, usize),
    /// The level (not a boss) furthest from the moving average, and by how much (signed).
    pub worst_off: (f32, usize),
    /// Each boss's rate minus the moving average there.
    pub boss_gaps: Vec<(usize, f32)>,
}

/// Measure a series against the rules: the moving average does not rise (more than 3 points),
/// every level but a boss is within 15 points of it, every boss no more than 12 below it.
pub fn check_curve(v: &[f32]) -> CurveCheck {
    let ma = moving_average(v);
    // Only where the window is whole on both sides: the ends are shorter averages.
    let worst_rise = (2..v.len().saturating_sub(3))
        .map(|i| (ma[i + 1] - ma[i], i + 2))
        .fold((f32::MIN, 0), |a, b| if b.0 > a.0 { b } else { a });
    let off = |i: usize| v[i] - ma[i];
    let worst_off = (0..v.len())
        .filter(|&i| !levels::level(i + 1).boss)
        .map(|i| (off(i), i + 1))
        .fold(
            (0.0f32, 0),
            |a, b| if b.0.abs() > a.0.abs() { b } else { a },
        );
    let boss_gaps = (0..v.len())
        .filter(|&i| levels::level(i + 1).boss)
        .map(|i| (i + 1, off(i)))
        .collect();
    CurveCheck {
        ma,
        worst_rise,
        worst_off,
        boss_gaps,
    }
}

/// Assert the rules for a series (see [`check_curve`]), with the numbers in the message.
pub fn assert_curve(name: &str, v: &[f32]) {
    let c = check_curve(v);
    assert!(
        c.worst_rise.0 <= 0.03,
        "{name}: the 5-level average rises {:+.1} points into level {}",
        100.0 * c.worst_rise.0,
        c.worst_rise.1
    );
    assert!(
        c.worst_off.0.abs() <= 0.15,
        "{name}: level {} is {:+.1} points from the average",
        c.worst_off.1,
        100.0 * c.worst_off.0
    );
    for (n, g) in &c.boss_gaps {
        assert!(
            *g >= -0.12,
            "{name}: boss {n} is {:+.1} points below the average",
            100.0 * g
        );
    }
}

/// The Flawless line the Climb is tuned to follow, for the strong reference: the chance of 3
/// stars is about one in two at level 1 and falls in a straight line to about one in ten at
/// level 60.
pub fn target_line(n: usize) -> f32 {
    0.50 - 0.40 * (n as f32 - 1.0) / 59.0
}

/// How far a Flawless series (level 1 first) sits from [`target_line`], level by level (signed:
/// positive = easier than the line).
pub fn line_offsets(v: &[f32]) -> Vec<f32> {
    v.iter()
        .enumerate()
        .map(|(i, x)| x - target_line(i + 1))
        .collect()
}

/// Assert that every match and challenge is within 12 points of the line, and no boss more
/// than 12 points below it.
pub fn assert_line(name: &str, v: &[f32]) {
    for (i, off) in line_offsets(v).iter().enumerate() {
        let n = i + 1;
        if levels::level(n).boss {
            assert!(
                *off >= -0.12,
                "{name}: boss {n} is {:+.1} points from the line (more than 12 below)",
                100.0 * off
            );
        } else {
            assert!(
                off.abs() <= 0.12,
                "{name}: level {n} is {:+.1} points from the line",
                100.0 * off
            );
        }
    }
}

/// Every measurement the review table is made of.
pub struct Sweep {
    /// Seeds per cell.
    pub seeds: u32,
    /// The strong reference with the tier held, per level, tiers 3, 2 and 1.
    pub cells: Vec<[Cell; 3]>,
    /// The strong reference playing live (start on tier 3, a slip drops a tier), per level.
    pub strong: Vec<Stars>,
    /// The weak reference playing live, levels 1 to [`WEAK_LEVELS`].
    pub weak: Vec<Stars>,
}

/// How many levels the weak reference is measured on.
pub const WEAK_LEVELS: usize = 20;

/// Run every measurement of the sweep.
pub fn sweep(seeds: u32) -> Sweep {
    let cells = par_map((1..=60).collect(), |h, n| {
        [
            measure(h, n, 0, seeds, &STRONG),
            measure(h, n, 1, seeds, &STRONG),
            measure(h, n, 2, seeds, &STRONG),
        ]
    });
    Sweep {
        seeds,
        cells,
        strong: live_curve(seeds, &STRONG, 60),
        weak: live_curve(seeds, &WEAK, WEAK_LEVELS),
    }
}

fn pct(x: f32) -> String {
    format!("{:.0}%", 100.0 * x)
}

fn range(v: &[f32]) -> String {
    match (
        v.iter().cloned().reduce(f32::min),
        v.iter().cloned().reduce(f32::max),
    ) {
        (Some(lo), Some(hi)) => format!("{} to {}", pct(lo), pct(hi)),
        _ => "-".to_string(),
    }
}

/// The curve summary that opens the review table.
fn summary(out: &mut String, sw: &Sweep) {
    use std::fmt::Write;
    let flawless: Vec<f32> = sw.strong.iter().map(|s| s.three).collect();
    let done: Vec<f32> = sw.strong.iter().map(|s| 1.0 - s.fail).collect();
    let c = check_curve(&flawless);
    let at = |v: &[f32], ns: &[usize]| {
        ns.iter()
            .map(|&n| format!("L{n} {}", pct(v[n - 1])))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let _ = writeln!(
        out,
        "## Curve summary (live play, {} seeds per level)\n",
        sw.seeds
    );
    let _ = writeln!(out, "**Flawless** is the chance of 3 stars: a run that starts on tier 3 and never slips (no goal conceded in a match; no ball lost, no wrong try and inside the par in a challenge), played live as in the game. **Won/cleared** is the chance of finishing at all (any stars). The strong reference (a bot of skill {REF_MATCH_SKILL} in the matches, a pilot of skill {REF_PILOT_SKILL} in the challenges) is the good player the whole Climb is measured against.\n");
    let _ = writeln!(
        out,
        "* Strong reference, Flawless: {}.",
        at(&flawless, &[1, 5, 10, 20, 30, 40, 50, 60])
    );
    let _ = writeln!(
        out,
        "* Strong reference, won/cleared: {}.",
        at(&done, &[1, 5, 10, 20, 30, 40, 50, 60])
    );
    let _ = writeln!(out, "* The five-level moving average of Flawless rises by at most {:+.1} points from one level to the next (into level {}); the level furthest from it (not a boss) is level {} at {:+.1} points.", 100.0 * c.worst_rise.0, c.worst_rise.1, c.worst_off.1, 100.0 * c.worst_off.0);
    let offs = line_offsets(&flawless);
    let worst = |plain: bool, want_challenge: Option<bool>| {
        offs.iter()
            .enumerate()
            .filter(|(i, _)| {
                levels::level(i + 1).boss != plain
                    && want_challenge.is_none_or(|c| levels::level(i + 1).is_challenge() == c)
            })
            .fold((0.0f32, 0usize), |a, (i, o)| {
                if o.abs() > a.0.abs() {
                    (*o, i + 1)
                } else {
                    a
                }
            })
    };
    let (wm, wc) = (worst(true, Some(false)), worst(true, Some(true)));
    let _ = writeln!(out, "* **The target line**: Flawless is meant to follow {} at level 1 falling straight to {} at level 60 (`climb_eval::target_line`). Furthest from it: a match, L{} at {:+.0} points; a challenge, L{} at {:+.0} points (both inside the 12 allowed).", pct(target_line(1)), pct(target_line(60)), wm.1, 100.0 * wm.0, wc.1, 100.0 * wc.0);
    let _ = writeln!(
        out,
        "* Bosses against the line: {}.",
        levels::levels()
            .iter()
            .filter(|l| l.boss)
            .map(|l| format!("L{} {:+.0}", l.n, 100.0 * offs[l.n - 1]))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let _ = writeln!(
        out,
        "* Bosses against the moving average: {}.",
        c.boss_gaps
            .iter()
            .map(|(n, g)| format!("L{n} {:+.0}", 100.0 * g))
            .collect::<Vec<_>>()
            .join(", ")
    );
    if !sw.weak.is_empty() {
        let wf: Vec<f32> = sw.weak.iter().map(|s| s.three).collect();
        let wd: Vec<f32> = sw.weak.iter().map(|s| 1.0 - s.fail).collect();
        let _ = writeln!(out, "* Weak reference (a bot of skill {} in the matches, a pilot of skill {} in the challenges), levels 1 to {}: Flawless {}; won/cleared {}.\n", WEAK.match_skill, WEAK.pilot_skill, sw.weak.len(), at(&wf, &[1, 5, 10, 15, 20]), at(&wd, &[1, 5, 10, 15, 20]));
    } else {
        let _ = writeln!(out);
    }
    let _ = writeln!(out, "| Sector | Levels | Flawless, all | Matches | Challenges | Won/cleared, all | Biggest rise of the average | New in this sector |");
    let _ = writeln!(out, "|---|---|---:|---:|---:|---:|---|---|");
    for sec in 0..6usize {
        let ls = &levels::levels()[sec * 10..sec * 10 + 10];
        let all: Vec<f32> = ls.iter().map(|l| flawless[l.n - 1]).collect();
        let m: Vec<f32> = ls
            .iter()
            .filter(|l| !l.is_challenge())
            .map(|l| flawless[l.n - 1])
            .collect();
        let ch: Vec<f32> = ls
            .iter()
            .filter(|l| l.is_challenge())
            .map(|l| flawless[l.n - 1])
            .collect();
        let dn: Vec<f32> = ls.iter().map(|l| done[l.n - 1]).collect();
        let (wn, wr) =
            ls.iter()
                .map(|l| l.n)
                .filter(|&n| n > 1)
                .fold((0usize, f32::MIN), |a, n| {
                    if c.ma[n - 1] - c.ma[n - 2] > a.1 {
                        (n, c.ma[n - 1] - c.ma[n - 2])
                    } else {
                        a
                    }
                });
        let biggest = if wn == 0 {
            "-".to_string()
        } else {
            format!("{:+.1} pts into L{}", 100.0 * wr, wn)
        };
        let new: Vec<String> = ls
            .iter()
            .filter(|l| !l.new.is_empty())
            .map(|l| format!("L{}: {}", l.n, l.new))
            .collect();
        let _ = writeln!(
            out,
            "| {} | {} to {} | {} | {} | {} | {} | {} | {} |",
            crate::game::solo::Sector::ALL[sec].name(),
            ls[0].n,
            ls[9].n,
            range(&all),
            range(&m),
            range(&ch),
            range(&dn),
            biggest,
            new.join(" ")
        );
    }
    let _ = writeln!(out);
}

/// The review table (markdown): the curve summary, the star distribution of every level,
/// then one row per level and tier with the parameters, the score and the measured numbers.
pub fn markdown(sw: &Sweep) -> String {
    use std::fmt::Write;
    let seeds = sw.seeds;
    let mut out = String::new();
    let _ = writeln!(out, "# Climb: all 60 levels, three star tiers\n");
    let _ = writeln!(out, "Generated by `climb_eval::tests::full_sweep` (an `#[ignore]` test in `app/src/game/climb_eval.rs`); the table itself is `app/src/game/levels.rs`. Each row is one level on one tier.\n");
    summary(&mut out, sw);
    let _ = writeln!(out, "## How to read it\n");
    let _ = writeln!(out, "* **Tiers and stars.** Every level starts on tier 3 (3 stars, the hardest). Each slip drops one tier (3 to 2 to 1) and makes the rest a smidge easier; the stars you finish with are the tier you finished on. Steps, the same everywhere: a Duel bot plays {:.2} worse per slip (a Party's bots less each, so the step in score is the same); balls *start* 5% slower (the ones already in flight are not touched); a challenge gets 10% more time and rings 6% bigger (a Precision gap 3% wider each side). A slip is a goal conceded (matches), or in a challenge a ball lost, a wrong try (a plain bounce where a power shot or a split was asked for, a shot out through the wrong gap, a ring hit that no well or bumper bent), or the **par clock** running out. Matches keep 3 lives; Survive has 3 lives.", super::levels::TIER_SKILL_STEP);
    let _ = writeln!(out, "* **Par.** Every challenge but Survive has a par: the tier-3 par is {:.0}% over what the scripted pilot (which does nothing wrong) needs, plus 1.5 s, and passing it is a slip (once), like a lost ball. The tier-2 par is {:.0}% longer, and tier 1 has only the time limit. The HUD shows the stars still available with the par for them (\"under 0:12\"). Survive lasts a set time and ends when it ends, so its bite is the balls lost.", 15.0, 100.0 * super::challenge::PAR_STEP);
    let _ = writeln!(out, "* **Score** (difficulty): a match is `(60 + 38 x (bots - 1)) x skill + 45 x (ball speed - 0.6) + 3.5 x (balls - 1) + wells + bumpers`, with wells 2 (coming and going) or 1 + k (k fixed) and 1 per bumper. A challenge's score is where it sits on the same climb (the same straight line, a small bump at each boss): its numbers were tuned so that the reference pilot's Flawless rate follows the target line (below); what a slip takes off it (slower balls, more time, bigger targets) comes from `128 x mean(u) + load`, where each `u` says how far one parameter is from its easy end (0) to its hard end (1) (how many; the clock per unit, for Survive the gap between drops; ball speed; target size), time, speed and size on a log scale, and load = 2 per bumper, 3 per fixed well, 3 for moving rings. The table is generated to climb strictly with the level number on every tier (a unit test checks it).");
    let _ = writeln!(out, "* **Measured**, two ways. *Flawless* and the star distribution: the references playing live (start on tier 3, slips drop tiers), {seeds} seeds per level. *Done* (the held-tier columns): the strong reference with the tier held for the whole run, {seeds} seeds per cell. Matches: a bot playing as you (`Done` = won; `Lost` = goals it conceded; `Scored` = goals it scored; `Secs` = virtual seconds). Challenges: the scripted pilot made human (reaction lag, a wandering hand, lapses, a breath after each success, a late start); `Done` = completed in time, `Lost` = balls lost.");
    let _ = writeln!(out, "* **What is tuned to what.** Matches: bots' skill from the score; the bots' lives (1 in the matches of levels 1-7, 2 in 9-29, 3 after; bosses 2 in levels 10, 20, 30 and 40, otherwise 3) and the ball speed on level 47 are tuned so that Flawless follows the target line `0.50 - 0.40 x (n-1)/59` (`levels::bot_lives`). Challenges: the count follows the score; how fine (ball speed, target size), the par and for some kinds an extra count (`levels::V`, `levels::DU`, `levels::PAR`) are tuned so that Flawless follows the target line (`climb_eval::tests::calibrate_v`); the time limit (`levels::ROOM`) leaves a generous margin. Boss Parties have fewer bumpers than their sector's matches, because bumpers hurt a Party far more than a Duel and the bots' skill hardly matters there.\n");
    let _ = writeln!(out, "## Stars per level (live play)\n");
    let _ = writeln!(out, "Chance of finishing with 3 / 2 / 1 stars, or failing, for the strong reference (and the weak one on levels 1 to {WEAK_LEVELS}).\n", WEAK_LEVELS = WEAK_LEVELS);
    let _ = writeln!(
        out,
        "| Lvl | Type | Strong 3* | 2* | 1* | Fail | Weak 3* | 2* | 1* | Fail |"
    );
    let _ = writeln!(out, "|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|");
    for l in levels::levels() {
        let kind = level_kind(l);
        let s = sw.strong[l.n - 1];
        let w = sw.weak.get(l.n - 1).map_or(" | | | ".to_string(), |w| {
            format!(
                "{} | {} | {} | {}",
                pct(w.three),
                pct(w.two),
                pct(w.one),
                pct(w.fail)
            )
        });
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} | {} |",
            l.n,
            kind,
            pct(s.three),
            pct(s.two),
            pct(s.one),
            pct(s.fail),
            w
        );
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "## Every level and tier\n");
    let _ = writeln!(out, "| Lvl | Sector | Type | Tier | Stars | What is new | Parameters | Score | Done | Secs | Lost | Scored | Flawless |");
    let _ = writeln!(
        out,
        "|---:|---|---|:-:|:-:|---|---|---:|---:|---:|---:|---:|---:|"
    );
    for l in levels::levels() {
        let sector = crate::game::solo::Sector::of(l.n).name();
        let kind = level_kind(l);
        for slips in 0..3u8 {
            let tier = 3 - slips;
            let d = levels::difficulty(l, slips);
            let c = sw.cells[l.n - 1][slips as usize];
            let scored = if l.is_challenge() {
                "-".to_string()
            } else {
                format!("{:.1}", c.scored)
            };
            let new = if slips == 0 { l.new } else { "" };
            let flawless = if slips == 0 {
                pct(sw.strong[l.n - 1].three)
            } else {
                String::new()
            };
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} | {} | {} | {} | {:.1} | {} | {:.0} | {:.1} | {} | {} |",
                l.n,
                sector,
                kind,
                tier,
                tier,
                new,
                params_text(l, slips).replace('|', ";"),
                d,
                pct(c.rate),
                c.secs,
                c.lost,
                scored,
                flawless
            );
        }
    }
    out
}

fn level_kind(l: &Level) -> String {
    match &l.stage {
        Stage::Match(m) if l.boss => format!("Boss match ({} bots)", m.bots),
        Stage::Match(_) => "Match".to_string(),
        Stage::Challenge(c) => format!("Challenge: {}", c.kind.name()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::challenge::{ChallengeKind, ChallengeSpec};
    use crate::game::PracticeMatch;
    use twang_core::FieldEvent;
    use twang_session::SessionEvent;

    /// Seconds the par adds to [`PAR_FACTOR`] times the scripted pilot's time: a hand that
    /// comes up a moment after the ball.
    const PAR_SLACK: f32 = 1.5;
    /// The par is this many times the scripted pilot's time (which does nothing wrong and
    /// never hesitates) plus [`PAR_SLACK`] ...
    const PAR_FACTOR: f32 = 1.15;
    /// ... except at the bank shots (off a wall at level 23, off a bumper at 28), where the
    /// reference pilot, who does hesitate there, takes about twice as long as the scripted one
    /// and 1.15 would make 3 stars a matter of the clock alone.
    fn par_factor(n: usize) -> f32 {
        match n {
            23 => 1.5,
            28 => 2.0,
            _ => PAR_FACTOR,
        }
    }

    /// A ball nobody has hit may bounce between the top edge and the bumpers, but not for long:
    /// it is usually down in two or three seconds, whatever way it came in.
    #[test]
    fn a_ball_never_hangs_about_above_the_bumpers() {
        use twang_core::{BallEntry, FieldLayout, FieldSim, Mode};
        let with_bumpers = levels::levels().iter().filter_map(|l| l.as_match().map(|m| (l.n, m))).filter(|(_, m)| !m.bumpers.is_empty());
        for (n, m) in with_bumpers {
            let mut secs: Vec<f32> = Vec::new();
            for i in 0..1500u32 {
                let (x, a) = (0.04 + 0.92 * (i % 50) as f32 / 49.0, -50.0 + 100.0 * (i / 50) as f32 / 29.0);
                let mut sim = FieldSim::new(FieldLayout::new(Mode::Duel, vec![1]), Tunables::default(), 0);
                sim.enable_local_asteroids(i as u64);
                sim.set_extras(m.extras());
                sim.spawn_ball(BallEntry::drop_in(i + 1, x, a.to_radians(), 0.8 * m.ball_speed));
                let mut t = 0.0;
                while t < 60.0 && sim.ball(i + 1).is_some_and(|b| b.pos.y > 0.6) {
                    sim.step(1.0 / 60.0);
                    t += 1.0 / 60.0;
                }
                secs.push(t);
            }
            secs.sort_by(f32::total_cmp);
            let at = |q: f32| secs[((secs.len() - 1) as f32 * q) as usize];
            assert!(at(0.5) < 4.0 && at(0.9) < 10.0 && at(1.0) < 30.0, "level {n}: median {:.1} s, 90% {:.1}, longest {:.1}", at(0.5), at(0.9), at(1.0));
        }
    }

    /// The bumpers never play a match by themselves: on a field whose player does nothing, no
    /// ball goes back out of the top (three bumpers in a row used to send back one in two, and
    /// level 29 was won one time in four without a touch).
    #[test]
    fn no_ball_leaves_an_untouched_field_in_a_match_with_bumpers() {
        let levels_: Vec<usize> = levels::levels().iter().filter(|l| l.as_match().is_some_and(|m| !m.bumpers.is_empty())).map(|l| l.n).collect();
        assert!(levels_.len() > 20);
        let rows = par_map(levels_, |_, n| {
            let sp = levels::level(n).as_match().unwrap();
            let (mut seen, mut left) = (0, 0);
            for seed in 1..=6u64 {
                let t = crate::ui::screens::solo_game::climb_tunables(&Tunables::default(), 3, sp.ball_speed);
                let mut m = PracticeMatch::with_balls(sp.bots as usize, sp.skill, "Idle", 0, seed * 7919 + n as u64, t, (sp.balls > 0).then_some(sp.balls));
                m.set_field_extras(&sp.extras());
                m.start();
                let mut on = 0;
                for _ in 0..(30 * 60) {
                    let evs = m.advance(1.0 / 30.0);
                    left += evs.iter().filter(|e| matches!(e, SessionEvent::Field(FieldEvent::BallExited { .. }))).count();
                    let now = m.me().sim().map_or(0, |s| s.balls().len());
                    seen += now.saturating_sub(on);
                    on = now;
                }
            }
            (n, seen, left)
        });
        for (n, seen, left) in rows {
            assert!(seen > 0, "level {n}: balls came in");
            assert_eq!(left, 0, "level {n}: {left} balls left a field nobody touched");
        }
    }

    /// The scripted pilot's time for a challenge, doing nothing wrong (no par).
    fn clean_time(spec: &ChallengeSpec) -> f32 {
        let mut run = ChallengeRun::frozen_at(spec.clone(), 0);
        let mut pilot = run.pilot();
        let dt = 1.0 / 60.0;
        let mut guard = 0;
        while run.standing() == Standing::Running && guard < 60 * 400 {
            let th = pilot.touches(run.run().sim(), run.aim_point(), dt);
            run.step(dt, &th);
            guard += 1;
        }
        run.elapsed
    }

    /// Tunes `levels::V`, `levels::DU` and `levels::PAR`: for each challenge the fineness (ball
    /// speed, target size) at which the share of runs earning 3 stars (no ball lost, no wrong
    /// try, inside the par, which is 1.15 x the scripted pilot's time and 1.5 s, see `par_factor`) is the
    /// target line (`target_line`), with the reference pilot; where even the finest allowed (no
    /// faster than a third above the ball of the matches around it) does not get the rate down
    /// to the line, a bigger count is asked for first. Prints the tables to paste.
    #[test]
    #[ignore]
    fn calibrate_v() {
        let seeds: u32 = std::env::var("SEEDS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(100);
        let r = STRONG;
        let levels_: Vec<usize> = (0..6).flat_map(|s| [3, 6, 8].map(|p| s * 10 + p)).collect();
        // `ONLY=6,13` tunes just those levels.
        let only: Option<Vec<usize>> = std::env::var("ONLY")
            .ok()
            .map(|v| v.split(',').filter_map(|x| x.trim().parse().ok()).collect());
        let picked: Vec<usize> = (0..levels_.len())
            .filter(|&i| only.as_ref().is_none_or(|o| o.contains(&levels_[i])))
            .collect();
        let rows = par_map(picked, |_, idx| {
            let n = levels_[idx];
            let kind = levels::level(n).as_challenge().unwrap().kind;
            let room = if levels::is_timed(kind) {
                levels::ROOM[idx]
            } else {
                levels::UNTIMED_ROOM
            };
            let sec = (n - 1) / 10;
            let tu = levels::trend_u(kind, sec, room, levels::level(n).target);
            let tr = target_line(n);
            let build = |du: f32, v: f32| {
                let mut sp = levels::make_challenge(kind, sec, tu + du, v, room);
                if kind != ChallengeKind::Survive {
                    let par = ((par_factor(n) * clean_time(&sp) + PAR_SLACK) * 2.0).ceil() / 2.0;
                    levels::set_par(&mut sp, par);
                }
                sp
            };
            let flawless = |sp: &ChallengeSpec| -> f32 {
                (0..seeds)
                    .filter(|&k| {
                        eval_challenge_spec(n, sp, None, 1000 + k as u64, r.pilot_skill).stars == 3
                    })
                    .count() as f32
                    / seeds as f32
            };
            let cap = levels::speed_base(n) + 0.3;
            let (mut vl, mut vh) = (0.0f32, 1.2f32);
            for _ in 0..12 {
                let mid = 0.5 * (vl + vh);
                if build(0.0, mid).speed <= cap {
                    vl = mid;
                } else {
                    vh = mid;
                }
            }
            let vmax = vl;
            // The count: the smallest extra that lets the finest level reach the line (or, if
            // the easiest is too hard, the smallest count that is easy enough).
            let mut du = 0.0f32;
            while du < 0.6 && flawless(&build(du, vmax)) > tr + 0.04 {
                du += 0.1;
            }
            while du > -0.3 && flawless(&build(du, 0.0)) < tr - 0.04 {
                du -= 0.1;
            }
            // Below 0 is easier than the kind's easy end (bigger targets, slower drops).
            let (mut lo, mut hi) = (-0.8f32, vmax);
            for _ in 0..11 {
                let mid = 0.5 * (lo + hi);
                if flawless(&build(du, mid)) > tr {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            let v = (0.5 * (lo + hi) * 100.0).round() / 100.0;
            let sp = build(du, v);
            let done = (0..seeds)
                .filter(|&k| {
                    eval_challenge_spec(n, &sp, Some(0), 1000 + k as u64, r.pilot_skill).completed
                })
                .count() as f32
                / seeds as f32;
            let text = format!("L{n:2} {kind:?} target {tr:.2} -> du {du:.1} v {v:.2} par {:.1} T {:.1} (flawless {:.2}, done on tier 3 {done:.2}) goal {} speed {:.2}", sp.par, sp.secs, flawless(&sp), sp.goal, sp.speed);
            (text, v, (du * 10.0).round() / 10.0, sp.par)
        });
        for row in &rows {
            println!("{}", row.0);
        }
        println!("V = {:?}", rows.iter().map(|r| r.1).collect::<Vec<_>>());
        println!("DU = {:?}", rows.iter().map(|r| r.2).collect::<Vec<_>>());
        println!("PAR = {:?}", rows.iter().map(|r| r.3).collect::<Vec<_>>());
    }

    #[test]
    #[ignore]
    fn diag_challenge() {
        let n: usize = std::env::var("N").unwrap().parse().unwrap();
        let sp = levels::level(n).as_challenge().unwrap().clone();
        let mut nopar = sp.clone();
        nopar.par = 0.0;
        for (name, s) in [("with par", &sp), ("no par", &nopar)] {
            let mut st = [0u32; 4];
            let (mut misses, mut secs, mut slips) = (0.0, 0.0, 0.0);
            for k in 0..100u64 {
                let e = eval_challenge_spec(n, s, None, 1000 + k, STRONG.pilot_skill);
                st[3 - e.stars as usize] += 1;
                misses += e.misses as f32;
                slips += e.slips as f32;
                secs += e.secs;
            }
            println!("L{n} {name}: 3* {} 2* {} 1* {} fail {}  misses {:.2} slips {:.2} secs {:.1} (par {:.1} T {:.1})", st[0], st[1], st[2], st[3], misses / 100.0, slips / 100.0, secs / 100.0, s.par, s.secs);
        }
    }

    /// Live Flawless / 2 / 1 / fail of every level, for the strong reference (`WEAK=1`: the weak one).
    #[test]
    #[ignore]
    fn flawless_curve() {
        let seeds: u32 = std::env::var("SEEDS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(100);
        let (r, upto) = if std::env::var("WEAK").is_ok() {
            (WEAK, WEAK_LEVELS)
        } else {
            (STRONG, 60)
        };
        println!("{} reference, {seeds} seeds", r.name);
        for (i, c) in live_curve(seeds, &r, upto).iter().enumerate() {
            let l = levels::level(i + 1);
            println!(
                "L{:2} {} D{:6.1} 3* {:.2} 2* {:.2} 1* {:.2} fail {:.2} {}",
                l.n,
                if l.is_challenge() {
                    "C"
                } else if l.boss {
                    "B"
                } else {
                    "M"
                },
                levels::difficulty(l, 0),
                c.three,
                c.two,
                c.one,
                c.fail,
                "#".repeat((c.three * 40.0).round() as usize)
            );
        }
    }

    /// Seeds of the always-on measurements. The seeds are fixed, so the numbers do not move
    /// from run to run; this many keep a level's own error near 2 points. (It was 100, about 4
    /// points, until v0.8.7: at 100 a gameplay change redraws every trajectory and the weak
    /// rules can contradict each other on the draw alone, e.g. boss 20 had to be both >= 0.675
    /// and <= 0.64.)
    const SEEDS: u32 = 400;

    // Compare the one-sided drop directly in counts. All levels in this
    // curve have SEEDS trials. A boss exactly 12 percentage points below
    // its neighbours is allowed, regardless of how the rates round.
    fn boss_gap_ok(levels: &[Stars], n: usize) -> bool {
        let mut total = 0i64;
        let mut neighbours = 0i64;
        for k in n.saturating_sub(2).max(1)..=(n + 2).min(levels.len()) {
            if k != n {
                total += i64::from(levels[k - 1].completed);
                neighbours += 1;
            }
        }
        assert_eq!(neighbours, 4);
        let gap = total - neighbours * i64::from(levels[n - 1].completed);
        100 * gap <= 12 * neighbours * i64::from(SEEDS)
    }

    #[test]
    fn boss_gap_includes_exactly_twelve_percentage_points() {
        let mut levels = [Stars::default(); WEAK_LEVELS];
        // Boss 10 has four neighbours. Vary their sum by one win
        // around 4 * (300 + 48), with 300 wins on the boss.
        levels[9].completed = 300;
        for n in [8, 9, 11, 12] {
            levels[n - 1].completed = 348;
        }
        for (wins, allowed) in [(347, true), (348, true), (349, false)] {
            levels[11].completed = wins;
            assert_eq!(boss_gap_ok(&levels, 10), allowed, "level 12 wins {wins}");
        }

        // Synthetic counts for boss 20. The inclusive limit is 192/1600.
        let mut levels = [Stars::default(); WEAK_LEVELS + 2];
        levels[17].completed = 371;
        levels[19].completed = 270;
        levels[18].completed = 265;
        levels[20].completed = 310;
        for (wins, allowed) in [(325, true), (326, true), (327, false)] {
            levels[21].completed = wins;
            assert_eq!(boss_gap_ok(&levels, 20), allowed, "level 22 wins {wins}");
        }
    }

    /// The always-on check: the strong reference's chance of 3 stars falls along the Climb as
    /// a smooth curve (the rules of [`assert_curve`]), the challenges sit on the matches'
    /// line (within 12 points), and the Climb ends far below where it starts.
    #[test]
    fn three_stars_get_harder_along_the_climb_smoothly() {
        let strong = live_curve(SEEDS, &STRONG, 60);
        let flawless: Vec<f32> = strong.iter().map(|s| s.three).collect();
        assert_curve("strong Flawless", &flawless);
        assert_line("strong Flawless", &flawless);
        let mean = |a: usize, b: usize| flawless[a..b].iter().sum::<f32>() / (b - a) as f32;
        assert!(
            mean(0, 10) - mean(50, 60) >= 0.10,
            "first sector {:.2}, last {:.2}",
            mean(0, 10),
            mean(50, 60)
        );
        // Finishing at all gets harder too.
        let done = |a: usize, b: usize| {
            strong[a..b].iter().map(|s| 1.0 - s.fail).sum::<f32>() / (b - a) as f32
        };
        assert!(
            done(0, 10) >= 0.8 && done(50, 60) <= 0.6,
            "won/cleared: first sector {:.2}, last {:.2}",
            done(0, 10),
            done(50, 60)
        );
    }

    /// The weak reference sees the early gradient the strong one cannot (it is at the ceiling
    /// there): it finishes fewer of the levels as they rise, and it meets no cliff on the way,
    /// the first bosses included. Rules, on the chance of finishing a level (any stars):
    /// * from one match to the next (a boss counts as a match; the challenges in between are
    ///   skipped: this player clears nearly every challenge, a flat ceiling with no gradient)
    ///   the chance falls by no more than 12 points;
    /// * a boss finishes at most 12 points below the mean of the two levels before and
    ///   the two after it. Levels 21 and 22 count only for this comparison at boss 20;
    /// * the challenges are cleared nine times in ten;
    /// * the 5-level average does not rise by more than 6 points, and the first five levels
    ///   are at least 15 points easier to finish than levels 16-20.
    #[test]
    fn a_weaker_player_feels_the_early_levels_get_harder() {
        let mut weak = live_curve(SEEDS, &WEAK, WEAK_LEVELS);
        let done: Vec<f32> = weak.iter().map(|s| 1.0 - s.fail).collect();
        let ma = moving_average(&done);
        let worst_rise = (2..done.len() - 3)
            .map(|i| ma[i + 1] - ma[i])
            .fold(f32::MIN, f32::max);
        assert!(
            worst_rise <= 0.06,
            "the weak player's average chance of finishing rises {:+.1} points",
            100.0 * worst_rise
        );
        let mut prev: Option<(usize, f32)> = None;
        for (i, d) in done.iter().enumerate() {
            let n = i + 1;
            if levels::level(n).is_challenge() {
                assert!(
                    *d >= 0.9,
                    "the weak player clears challenge {n} only {:.0}% of the time",
                    100.0 * d
                );
                continue;
            }
            if let Some((m, p)) = prev {
                // A drop of exactly 12 points is allowed (48 of 400 seeds: match 9 to boss
                // 10 is just that); the rates are f32, so their difference can round a hair over.
                assert!(
                    p - d <= 0.12 + 1e-4,
                    "the weak player finishes {:.0}% of match {m} but {:.0}% of match {n}: a drop of {:.0} points",
                    100.0 * p,
                    100.0 * d,
                    100.0 * (p - d)
                );
            }
            prev = Some((n, *d));
        }
        for n in (1..=WEAK_LEVELS).filter(|&n| levels::level(n).boss) {
            if n == 20 {
                let mut h = harness();
                for k in [21, 22] {
                    weak.push(measure_live(&mut h, k, SEEDS, &WEAK));
                }
            }
            let around = [n - 2, n - 1, n + 1, n + 2].map(|k| weak[k - 1].completed);
            let mean = around.iter().sum::<u32>() as f32 / (4 * SEEDS) as f32;
            eprintln!("boss {n}: {} of {SEEDS}, neighbours {around:?}", weak[n - 1].completed);
            assert!(
                boss_gap_ok(&weak, n),
                "boss {n}: the weak player finishes {:.0}%, the levels around it {:.0}%",
                100.0 * done[n - 1],
                100.0 * mean
            );
        }
        let mean = |a: usize, b: usize| done[a..b].iter().sum::<f32>() / (b - a) as f32;
        assert!(
            mean(0, 5) - mean(15, 20) >= 0.15,
            "levels 1-5 {:.2}, levels 16-20 {:.2}",
            mean(0, 5),
            mean(15, 20)
        );
    }

    /// Slips make levels easier, a little: the easier tiers do not lower the chances (within noise).
    #[test]
    fn each_tier_down_is_easier_for_the_reference_player() {
        let rows = par_map((2..=60).step_by(3).collect(), |h, n| {
            (
                measure(h, n, 0, 40, &STRONG).rate,
                measure(h, n, 1, 40, &STRONG).rate,
                measure(h, n, 2, 40, &STRONG).rate,
            )
        });
        let (hard, mid, easy) = rows
            .iter()
            .fold((0.0, 0.0, 0.0), |a, r| (a.0 + r.0, a.1 + r.1, a.2 + r.2));
        // A slip is a smidge easier, not a different level: about two points of completion per
        // slip for this player, so only the direction is checked, over 20 levels and 40 seeds.
        assert!(
            easy >= hard - 0.4 && mid >= hard - 0.8 && easy >= mid - 0.8,
            "tier 3 {hard:.1}, tier 2 {mid:.1}, tier 1 {easy:.1}"
        );
    }

    /// The full measured curve: every level on every tier, `SEEDS` seeds (default 100).
    /// Writes the review table (`CLIMB_LEVELS_OUT`, default `climb-levels.md` in the temp
    /// dir) and checks the curve. Run with
    /// `cargo test -p twang-thang --lib climb_eval::tests::full_sweep -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn full_sweep() {
        let seeds: u32 = std::env::var("SEEDS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(100);
        let sw = sweep(seeds);
        let out = std::env::var("CLIMB_LEVELS_OUT").unwrap_or_else(|_| {
            std::env::temp_dir()
                .join("climb-levels.md")
                .to_string_lossy()
                .into_owned()
        });
        std::fs::write(&out, markdown(&sw)).expect("write the table");
        println!("wrote {out}");
        let flawless: Vec<f32> = sw.strong.iter().map(|s| s.three).collect();
        let c = check_curve(&flawless);
        println!(
            "worst rise of the 5-level average: {:+.1} points into level {}",
            100.0 * c.worst_rise.0,
            c.worst_rise.1
        );
        println!(
            "furthest from the average: level {} at {:+.1}",
            c.worst_off.1,
            100.0 * c.worst_off.0
        );
        println!(
            "bosses against the average: {:?}",
            c.boss_gaps
                .iter()
                .map(|(n, g)| (*n, (100.0 * g).round()))
                .collect::<Vec<_>>()
        );
        assert_curve("strong Flawless", &flawless);
        assert_line("strong Flawless", &flawless);
        // Easier tiers are easier: over the whole Climb for certain, and level by level within
        // noise (100 seeds put one cell's error near 5 points, a difference of two near 7, and
        // a duel against a bot stronger than the reference is a coin toss).
        let mean = |t: usize| sw.cells.iter().map(|c| c[t].rate).sum::<f32>() / 60.0;
        assert!(
            mean(2) >= mean(1) - 0.01 && mean(1) >= mean(0) - 0.01,
            "tier means 3/2/1 = {:.3}/{:.3}/{:.3}",
            mean(0),
            mean(1),
            mean(2)
        );
        for (n, c) in sw.cells.iter().enumerate() {
            let (a, b, c) = (c[0].rate, c[1].rate, c[2].rate);
            assert!(
                b >= a - 0.25 && c >= b - 0.25,
                "level {}: tiers 3/2/1 = {a:.2}/{b:.2}/{c:.2}",
                n + 1
            );
        }
    }
}
