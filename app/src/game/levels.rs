//! The Climb's 60 levels, as data, and the difficulty score that shapes them.
//!
//! The table is *generated* from one rising target, [`target`], so that the climb is
//! steady by construction: for every level the generator picks which knobs are on
//! (bots, balls, wells, bumpers, ball speed, or a challenge's counts and clocks) and
//! solves the one free knob (the bots' skill in a match, the challenge's overall
//! intensity in a challenge) so the level's [`difficulty`] lands on the target. Where
//! a new element arrives (a sector's first obstacle) the solved knob simply comes out
//! lower, which is the "lower the other knobs when something new arrives" rule. If a
//! level would not stay above the one before on every tier, its target is raised until
//! it does, so the score is strictly increasing on all three tiers.
//!
//! # Difficulty score
//!
//! A number from 8 (level 1) to about 119 (level 60) on the 3-star tier, computed from the
//! level's parameters on a given star tier (the 1-star tier of level 1 is below 0):
//!
//! * **Match**: `(60 + 38 x (bots - 1)) x skill + 45 x (ball speed - 0.6) + 3.5 x
//!   (balls - 1) + wells + bumpers`, where wells are 2 (coming and going) or 1 + k (k fixed
//!   wells) and a bumper is 1. The player's lives are 3 everywhere; the bots' lives
//!   ([`bot_lives`]) are a knob outside the score (below). (Every bot beyond the first makes
//!   the others' skill count for more: a Party of good bots is worse than a Duel.)
//! * **Challenge**: the score of the level is *assigned* (it is [`target`], the climb's
//!   line); what a slip takes off it comes from the parameters, `128 x mean(u) + load` (see
//!   [`challenge_difficulty`]), where each `u` says how far one parameter is from its easy end
//!   (0) to its hard end (1): how many (rings, bounces, shots, seconds to survive), how little
//!   time each one gets (Survive: how short the gap between drops), how fast the balls are,
//!   and (rings and Precision's gap) how small the target is. Time, speed and size are
//!   measured on a log scale, so that a slip's 5% or 10% is worth the same everywhere. Rally,
//!   Curve and the bank shots end on misses, not on the clock: theirs is generous and not
//!   scored. The load is 2 per bumper, 3 per fixed well and 3 for moving rings. The tables [`V`], [`DU`],
//!   [`PAR`] and [`ROOM`] say how fine each challenge is, how much more it asks for than the
//!   line alone, its par and its clock.
//!
//! # How often 3 stars are won (the target line)
//!
//! The score says how hard a level is *relative to the others*; how often a good player wins
//! it without a slip is a separate target. For the reference player (`climb_eval::STRONG`)
//! the chance of 3 stars is `0.50 - 0.40 x (n - 1) / 59`: one in two at level 1, one in ten
//! at level 60. Plain matches and challenges are within 12 points of that line, bosses no
//! more than 12 below it (`climb_eval::assert_line`, run by an always-on test; the
//! challenge tables are fitted to it by the ignored `calibrate_v`). Skill hardly changes how
//! often the reference concedes a ball (about a third of them, from the first level to the
//! last), so the line is met with **the bots' lives** as much as anything: one in the
//! matches of levels 1-9, two in 11-29, three after; a boss has one life more than the
//! match before it, or the same (the Parties of levels 10, 20, 30 and 40: two; 50 and 60: three).
//! A win takes that many goals; the player keeps 3 lives, and the level card says so.
//!
//! The weights were set so that the score tracks how a reference player fares
//! (`climb_eval`): 45 per unit of ball speed, a bot's skill at 60, and so on
//! (`climb_eval::tests::full_sweep` writes the whole measured table).
//!
//! # Shape
//!
//! Six sectors of ten, each with a boss (a Party of 2 to 5 bots) last and three challenge
//! levels (at 3, 6 and 8, never two in a row): 60 levels, 18 of them challenges and 42
//! matches (36 plain, 6 bosses). Each sector brings one new thing: Orbit plain matches,
//! Nebula wells, Singularity bumpers, Pulsar two and three balls, Quasar fast balls and
//! moving rings, Event Horizon everything against Ace bots (skill up to 1.25).
//!
//! # Tiers
//!
//! Every level starts on its 3-star tier. Each slip is a tier down (2, then 1): a
//! Duel bot 0.08 weaker (a Party's bots less each, so the step in score is the same),
//! balls 5% slower; in a challenge also 10% more time and rings 6% bigger (and a
//! Precision gap 3% wider each side). [`difficulty`] takes the tier.

use super::challenge::{ChallengeKind, ChallengeSpec, PAR_STEP, TIER_SPEED_STEP, TIER_TIME_STEP};
use std::sync::OnceLock;
use twang_core::{FieldExtras, FixedWell, RingPath, StaticBumper, TargetRing, Vec2, MAX_SKILL};

/// Levels in the Climb.
pub const LEVEL_COUNT: usize = 60;
/// Levels in a sector, the boss last.
pub const SECTOR_LEN: usize = 10;

/// Bot skill lost with every slip.
pub const TIER_SKILL_STEP: f32 = 0.08;
/// A slipped bot never goes below this share of its skill.
pub const TIER_SKILL_FLOOR: f32 = 0.0;

/// Weight of bot skill in a match's difficulty.
pub const W_SKILL: f32 = 60.0;
/// Weight of ball speed above 0.6.
pub const W_SPEED: f32 = 45.0;
/// Weight of each ball beyond the first.
pub const W_BALL: f32 = 3.5;
/// Weight of each bot beyond the first.
pub const W_BOT: f32 = 38.0;
/// Load of come-and-go wells.
pub const LOAD_WELLS: f32 = 2.0;
/// Load of each bumper in a match.
pub const LOAD_BUMPER: f32 = 1.0;

/// The slowest ball (level 1).
const SPEED_MIN: f32 = 0.6;

/// Where wells are in a match.
#[derive(Clone, Debug, PartialEq)]
pub enum Wells {
    /// None.
    None,
    /// They come and go on the schedule of every match.
    ComeAndGo,
    /// Always there, at these places.
    Fixed(Vec<Vec2>),
}

/// A match level: bots to beat.
#[derive(Clone, Debug, PartialEq)]
pub struct MatchSpec {
    /// Bots to beat: 1 is a Duel, more is a Party (the bosses).
    pub bots: u8,
    /// Bot skill on the [`twang_core::BotTuning::at_skill`] curve, on the 3-star tier.
    pub skill: f32,
    /// Lives for everyone.
    pub lives: u8,
    /// Goals it takes to beat a bot: its lives, at most `lives`. Fewer in the early levels, where
    /// a short match gives a player fewer chances to concede (and so a fair shot at three stars);
    /// the host still gives the bot `lives`, and the screen calls the match won early.
    pub bot_lives: u8,
    /// Balls the host keeps in play; 0 leaves it to the host (half the players, rounded up: the bosses after
    /// the first).
    pub balls: u8,
    /// Multiplier on the speed balls start at (the 3-star tier's).
    pub ball_speed: f32,
    /// Gravity wells.
    pub wells: Wells,
    /// Static bumpers.
    pub bumpers: Vec<StaticBumper>,
}

impl MatchSpec {
    /// Balls in play: the level's, or what the host serves when it is left to the host.
    pub fn balls_in_play(&self) -> u8 {
        if self.balls > 0 {
            self.balls
        } else {
            (self.bots + 1).div_ceil(2)
        }
    }

    /// The bots' skill and ball-speed multiplier after `slips` slips.
    pub fn at_slips(&self, slips: u8) -> (f32, f32) {
        let s = slips.min(2) as f32;
        // A Party's bots are each worth less of the score, so a slip takes proportionally less
        // off each of them: the tier is the same step in difficulty for a Duel and a boss.
        let step = TIER_SKILL_STEP * W_SKILL / (W_SKILL + W_BOT * (self.bots as f32 - 1.0));
        let skill = (self.skill - step * s).max(self.skill * TIER_SKILL_FLOOR);
        (skill, self.ball_speed * (1.0 - TIER_SPEED_STEP * s))
    }

    /// The fixtures this level puts on every field.
    pub fn extras(&self) -> FieldExtras {
        FieldExtras {
            bumpers: self.bumpers.clone(),
            rings: Vec::new(),
            wells: match &self.wells {
                Wells::Fixed(p) => p.iter().map(|&pos| FixedWell { pos }).collect(),
                _ => Vec::new(),
            },
            no_schedule: self.wells != Wells::ComeAndGo,
            // The bumpers may turn a ball back, but only a player sends it on.
            must_touch: !self.bumpers.is_empty(),
            ..FieldExtras::default()
        }
    }
}

/// What a level is.
#[derive(Clone, Debug, PartialEq)]
pub enum Stage {
    /// Beat the bots.
    Match(MatchSpec),
    /// A skill task, no opponent.
    Challenge(ChallengeSpec),
}

/// One level of the Climb.
#[derive(Clone, Debug, PartialEq)]
pub struct Level {
    /// 1-based.
    pub n: usize,
    /// What it is.
    pub stage: Stage,
    /// A sector boss.
    pub boss: bool,
    /// The target difficulty it was built for (its 3-star tier's [`difficulty`]).
    pub target: f32,
    /// What is new here, for the level card and the review table ("" = nothing).
    pub new: &'static str,
}

impl Level {
    /// The match, if it is one.
    pub fn as_match(&self) -> Option<&MatchSpec> {
        match &self.stage {
            Stage::Match(m) => Some(m),
            Stage::Challenge(_) => None,
        }
    }

    /// The challenge, if it is one.
    pub fn as_challenge(&self) -> Option<&ChallengeSpec> {
        match &self.stage {
            Stage::Challenge(c) => Some(c),
            Stage::Match(_) => None,
        }
    }

    /// Is this a challenge?
    pub fn is_challenge(&self) -> bool {
        matches!(self.stage, Stage::Challenge(_))
    }
}

/// The level table.
pub fn levels() -> &'static [Level] {
    static LEVELS: OnceLock<Vec<Level>> = OnceLock::new();
    LEVELS.get_or_init(build)
}

/// Level `n` (1-based); out-of-range levels clamp to the nearest.
pub fn level(n: usize) -> &'static Level {
    &levels()[n.clamp(1, LEVEL_COUNT) - 1]
}

/// Bosses are every tenth level.
pub fn is_boss(n: usize) -> bool {
    (1..=LEVEL_COUNT).contains(&n) && n.is_multiple_of(SECTOR_LEN)
}

/// The boss's name, for the map and the intro card.
pub fn boss_name(n: usize) -> Option<&'static str> {
    match n {
        10 => Some("Warden of Orbit"),
        20 => Some("The Tangle"),
        30 => Some("The Crucible"),
        40 => Some("Twin Pulse"),
        50 => Some("Redshift"),
        60 => Some("Event Horizon"),
        _ => None,
    }
}

/// The 1-based sector of level `n`, 0-based index: 0 Orbit .. 5 Event Horizon.
pub fn sector_index(n: usize) -> usize {
    (n.clamp(1, LEVEL_COUNT) - 1) / SECTOR_LEN
}

// ─── The difficulty score ───────────────────────────────────────────────────

/// How hard a match is on the tier after `slips` slips.
pub fn match_difficulty(m: &MatchSpec, slips: u8) -> f32 {
    let (skill, speed) = m.at_slips(slips);
    let wells = match &m.wells {
        Wells::None => 0.0,
        Wells::ComeAndGo => LOAD_WELLS,
        Wells::Fixed(p) => 1.0 + p.len() as f32,
    };
    // Each bot beyond the first makes the others' skill count for more (a Party of good bots
    // is far worse than one): the weight on skill grows by W_BOT for each.
    (W_SKILL + W_BOT * (m.bots as f32 - 1.0)) * skill
        + W_SPEED * (speed - SPEED_MIN)
        + W_BALL * (m.balls_in_play() as f32 - 1.0)
        + wells
        + LOAD_BUMPER * m.bumpers.len() as f32
}

/// The ball speeds a challenge is scored over (easy, hard): the same for every kind.
pub const D_SPEED: Span = (0.8, 1.5);
/// The ring radii scored over.
pub const D_RING: Span = (0.12, 0.05);
/// The segment counts of Precision scored over.
pub const D_SEGMENTS: Span = (3.0, 9.0);

/// Weight of a challenge's mean parameter load.
pub const K_CHALLENGE: f32 = 128.0;

/// The easy and hard ends of one challenge parameter.
pub type Span = (f32, f32);

/// Where a kind of challenge runs from easy to hard. `per` is the seconds each unit
/// is given (Survive: the seconds between drops at the start).
#[derive(Clone, Copy, Debug)]
pub struct Ranges {
    /// How many.
    pub goal: Span,
    /// Seconds per unit.
    pub per: Span,
    /// Ball speed.
    pub speed: Span,
    /// Target size: ring radius, or segments for Precision. `None` = not a parameter.
    pub size: Option<Span>,
}

/// The ranges of a kind.
pub fn ranges(k: ChallengeKind) -> Ranges {
    // The clock runs from 2.5 x the reference pilot's pace (easy) to 0.9 x (hard).
    let per = (2.5 * pace(k), 0.9 * pace(k));
    match k {
        ChallengeKind::Targets => Ranges {
            goal: (2.0, 6.0),
            per,
            speed: (0.8, 1.5),
            size: Some((0.11, 0.05)),
        },
        ChallengeKind::Rally => Ranges {
            goal: (8.0, 30.0),
            per,
            speed: (0.8, 1.15),
            size: None,
        },
        ChallengeKind::Power => Ranges {
            goal: (2.0, 7.0),
            per,
            speed: (0.8, 1.4),
            size: None,
        },
        ChallengeKind::Split => Ranges {
            goal: (2.0, 7.0),
            per,
            speed: (0.8, 1.4),
            size: None,
        },
        ChallengeKind::Survive => Ranges {
            goal: (25.0, 42.0),
            per,
            speed: (1.0, 1.15),
            size: None,
        },
        ChallengeKind::Precision => Ranges {
            goal: (2.0, 7.0),
            per,
            speed: (0.8, 1.4),
            size: Some((3.0, 9.0)),
        },
        ChallengeKind::Curve => Ranges {
            goal: (1.0, 4.0),
            per,
            speed: (0.85, 1.0),
            size: Some((0.1, 0.075)),
        },
        ChallengeKind::WallBank => Ranges {
            goal: (2.0, 4.0),
            per,
            speed: (0.8, 1.1),
            size: Some((0.12, 0.08)),
        },
        ChallengeKind::BumperBank => Ranges {
            goal: (1.0, 3.0),
            per,
            speed: (0.8, 1.0),
            size: Some((0.13, 0.1)),
        },
    }
}

/// How far `v` is from the easy end of `span` towards the hard end: 0 at the easy end,
/// 1 at the hard end, beyond either for a parameter that is easier or harder than the
/// range (a slipped tier, or the time a level is finally given).
fn unit(v: f32, span: Span) -> f32 {
    (v - span.0) / (span.1 - span.0)
}

/// As [`unit`] on a log scale: equal *ratios* are equal steps, so "10% more time" costs
/// the same wherever the level sits.
fn unit_log(v: f32, span: Span) -> f32 {
    (v.max(1e-3) / span.0).ln() / (span.1 / span.0).ln()
}

fn lerp(span: Span, u: f32) -> f32 {
    span.0 + (span.1 - span.0) * u
}

/// The value `u` of the way from `span.0` to `span.1` on a log scale (the inverse of [`unit_log`]).
fn lerp_log(span: Span, u: f32) -> f32 {
    span.0 * (span.1 / span.0).powf(u)
}

/// The ring radius of a challenge (0 if it has none).
fn ring_size(c: &ChallengeSpec) -> f32 {
    c.extras.rings.first().map_or(0.0, |r| r.radius)
}

/// How hard a challenge is on the tier after `slips` slips.
pub fn challenge_difficulty(c: &ChallengeSpec, slips: u8) -> f32 {
    let us = challenge_parts(c, slips);
    let mean = us.iter().sum::<f32>() / us.len() as f32;
    4.0 + K_CHALLENGE * mean + challenge_load(c)
}

/// The `u` of each parameter of a challenge on a tier: its count, its clock per unit, its
/// ball speed and (when it has one) the size of its targets.
pub fn challenge_parts(c: &ChallengeSpec, slips: u8) -> Vec<f32> {
    let r = ranges(c.kind);
    let (speed, secs, ring) = c.at_slips(slips);
    let goal = if c.kind == ChallengeKind::Targets {
        c.extras.rings.len() as f32
    } else {
        c.goal as f32
    };
    let per = match c.kind {
        ChallengeKind::Survive => c.rain.0 * (1.0 + TIER_TIME_STEP * slips.min(2) as f32),
        _ => secs / goal.max(1.0),
    };
    // Speed and size are scored on one scale for every kind, so that the same relative
    // change (a tier's 5% slower, 6% bigger) is worth the same everywhere.
    // Rally, Curve and the bank shots end on misses: their clock is generous and not scored. Survive's "clock"
    // is the gap between drops.
    let mut us = vec![unit(goal, r.goal), unit_log(speed, D_SPEED)];
    if is_timed(c.kind) || c.kind == ChallengeKind::Survive {
        us.insert(1, unit_log(per, r.per));
    }
    if r.size.is_some() {
        us.push(if c.kind == ChallengeKind::Precision {
            unit_log(c.segments as f32 / ring, D_SEGMENTS)
        } else {
            unit_log(ring_size(c) * ring, D_RING)
        });
    }
    us
}

/// The obstacle load of a challenge.
fn challenge_load(c: &ChallengeSpec) -> f32 {
    let moving = c
        .extras
        .rings
        .iter()
        .any(|r| !matches!(r.path, RingPath::Still));
    2.0 * c.extras.bumpers.len() as f32
        + 3.0 * c.extras.wells.len() as f32
        + if moving { 3.0 } else { 0.0 }
}

/// How hard level `n` is on the tier after `slips` slips (0 = the 3-star tier).
pub fn difficulty(l: &Level, slips: u8) -> f32 {
    match &l.stage {
        Stage::Match(m) => match_difficulty(m, slips),
        // A challenge's score is where it sits on the climb (its `target`, which its numbers
        // were tuned to, see [`build_challenge`]); what a slip takes off it is what the
        // parameters say (slower balls, more time, bigger targets).
        Stage::Challenge(c) => {
            l.target + challenge_difficulty(c, slips) - challenge_difficulty(c, 0)
        }
    }
}

/// The score level `n` is built to have on its 3-star tier: a straight climb, with each
/// boss a small bump (an extra [`BOSS_BUMP`]) that the climb then carries on from.
pub fn target(n: usize) -> f32 {
    let steps = (n.clamp(1, LEVEL_COUNT) - 1) as f32;
    let bosses_so_far = (1..=n.min(LEVEL_COUNT)).filter(|&k| is_boss(k)).count() as f32;
    D_START + STEP * steps + BOSS_BUMP * bosses_so_far
}

/// The score of level 1.
pub const D_START: f32 = 8.0;
/// The climb per level.
pub const STEP: f32 = 1.8;
/// What a boss adds on top of the step (and the climb carries on from there).
pub const BOSS_BUMP: f32 = 0.8;

// ─── The generator ──────────────────────────────────────────────────────────

/// Where challenges sit in a sector (levels 3, 6 and 8 of its ten).
const CHALLENGE_AT: [usize; 3] = [3, 6, 8];

/// The challenge kinds of each sector, in order.
const SECTOR_KINDS: [[ChallengeKind; 3]; 6] = [
    [
        ChallengeKind::Rally,
        ChallengeKind::Power,
        ChallengeKind::Targets,
    ],
    [
        ChallengeKind::Precision,
        ChallengeKind::Curve,
        ChallengeKind::Survive,
    ],
    [
        // Banking, the easy way first: off a side wall, then off a bumper.
        ChallengeKind::WallBank,
        ChallengeKind::Split,
        ChallengeKind::BumperBank,
    ],
    [
        ChallengeKind::Survive,
        ChallengeKind::Power,
        ChallengeKind::Split,
    ],
    [
        ChallengeKind::Targets,
        ChallengeKind::Rally,
        ChallengeKind::Precision,
    ],
    [
        ChallengeKind::Curve,
        ChallengeKind::Survive,
        ChallengeKind::Targets,
    ],
];

/// Is level `n` a challenge?
pub fn is_challenge_slot(n: usize) -> bool {
    CHALLENGE_AT.contains(&(((n - 1) % SECTOR_LEN) + 1))
}

/// The starting ball speed of a match level before the solve: gentle in Orbit, quick in Quasar.
pub(crate) fn speed_base(n: usize) -> f32 {
    const NODES: [(f32, f32); 12] = [
        (1.0, 0.60),
        (10.0, 0.78),
        (11.0, 0.76),
        (20.0, 0.90),
        (21.0, 0.90),
        (30.0, 0.96),
        (31.0, 0.94),
        (40.0, 1.00),
        (41.0, 1.10),
        (50.0, 1.17),
        (51.0, 1.13),
        (60.0, 1.24),
    ];

    let x = n as f32;
    for w in NODES.windows(2) {
        if x <= w[1].0 {
            let u = (x - w[0].0) / (w[1].0 - w[0].0);
            return w[0].1 + (w[1].1 - w[0].1) * u;
        }
    }
    NODES[NODES.len() - 1].1
}

/// Slower balls on the level where a new obstacle arrives (so a new thing never comes with a
/// jump in difficulty): the twin rocks, level 47, the first Party, boss 10, and the first
/// of three, boss 20. The first two-ball Party against three opponents
/// needs a little more time to track both balls now that opponents keep
/// their grip through a tier change. See [`WANT_OFFSET`] for how the
/// extra time at level 20 affects the skill calculation. At level 21 it is
/// exchanged for a better bot: the first rock, which a hard shot goes
/// through, left the level too easy for a weaker player beside that boss.
fn new_element_relief(n: usize) -> f32 {
    match n {
        10 => 0.02,
        20 => 0.20,
        21 => 0.05,
        47 => 0.08,
        _ => 0.0,
    }
}

/// The rocks of match `n`, which has `count` of them: they stay put in the sector that brings
/// them in, and from level 34 some drift, slowly enough to wait for the gap.
fn bumpers_for(n: usize, count: usize) -> Vec<StaticBumper> {
    let twins = |centre: Vec2| {
        [0.0, 0.5].map(|phase| StaticBumper::orbiting(centre, Vec2::splat(0.18), 14.0, phase, 0.06))
    };
    match n {
        // To and fro below the fixed well, from the right: the first ball has a clear way up.
        // Going round the well itself it kept three stars well below their line.
        34 | 35 => {
            return vec![StaticBumper::orbiting(
                Vec2::new(0.5, 1.3),
                Vec2::new(0.28, 0.05),
                16.0,
                0.0,
                0.05,
            )]
        }
        // A long oval across the field, the other way round.
        41 | 42 | 44 | 45 => {
            return vec![StaticBumper::orbiting(
                Vec2::new(0.5, 1.25),
                Vec2::new(0.3, 0.13),
                -12.0,
                0.0,
                0.06,
            )]
        }
        // Two rocks circling each other.
        47 | 49 => return twins(Vec2::new(0.5, 1.25)).to_vec(),
        // The same between the two wells, and a third that stays above them.
        54 | 55 | 57 | 59 => {
            let mut all = twins(Vec2::new(0.5, 1.2)).to_vec();
            all.push(StaticBumper::still(Vec2::new(0.5, 1.65), 0.05));
            return all;
        }
        _ => {}
    }
    const ALL: [(f32, f32, f32); 3] = [(0.5, 1.3, 0.06), (0.24, 1.15, 0.055), (0.76, 1.15, 0.055)];
    ALL.iter()
        .take(count)
        .map(|&(x, y, radius)| StaticBumper::still(Vec2::new(x, y), radius))
        .collect()
}

fn fixed_wells(count: usize) -> Wells {
    match count {
        0 => Wells::None,
        1 => Wells::Fixed(vec![Vec2::new(0.5, 1.5)]),
        _ => Wells::Fixed(vec![Vec2::new(0.22, 1.55), Vec2::new(0.78, 1.55)]),
    }
}

/// Plain matches up to this level are won by one goal: the bot has a single life, so the first
/// sector's matches (1, 2, 4, 5, 7 and 9) are, and the step to two lives is boss 10 (a Party of
/// two-life bots). It was 7 until v0.8.7, when the first ball of a solo match began to come to
/// the player: the bot's own serve going past it no longer gives a free goal, and level 9, then
/// the first two-goal match, became a 16-point cliff for the weak reference (finish 0.92 at
/// level 7, 0.76 at level 9).
pub const ONE_LIFE_UNTIL: usize = 9;
/// Plain matches after that and up to this level are won by two goals.
pub const TWO_LIVES_UNTIL: usize = 29;

/// The bosses whose bots have two lives, not three: the Parties of levels 10 and 20, so that the
/// first bosses are no cliff for a weaker player (three lives each took the weak reference from
/// about 85 in 100 matches won to about 55), and those of 30 and 40, which a good player almost
/// never beats without a slip otherwise.
pub const TWO_LIFE_BOSSES: [usize; 4] = [10, 20, 30, 40];

/// A bot's lives at level `n` (the goals it takes to beat it; the player always has 3).
///
/// This is a difficulty knob of its own: the reference player concedes about a third of the
/// balls whatever the bot's skill, so how often a match is won without a single slip follows
/// from how many goals it takes. One goal in the first sector's matches (about one in two), two
/// goals up to level 29, all three after. Bosses (a Party) have all three too, except
/// [`TWO_LIFE_BOSSES`]. A weaker player sees the same knob from the other side: the step from
/// one life to two takes about 12 points off the matches they win, so it is taken where the
/// next level is already the harder one, and no boss is more than one life above its neighbours.
pub(crate) fn bot_lives(n: usize, boss: bool) -> u8 {
    if boss {
        if TWO_LIFE_BOSSES.contains(&n) {
            2
        } else {
            3
        }
    } else if n > TWO_LIVES_UNTIL {
        3
    } else if n <= ONE_LIFE_UNTIL {
        1
    } else {
        2
    }
}

/// Which obstacles and balls the match at `pos` (1..=10) of sector `sec` (0..=5) has:
/// `(bots, balls, wells, bumper count)`.
fn match_cfg(sec: usize, pos: usize) -> (u8, u8, Wells, usize) {
    let boss = pos == SECTOR_LEN;
    match sec {
        0 => (
            if boss { 2 } else { 1 },
            // One ball in the first Party too: with two, a weaker player finished it 15 points
            // less often than level 9.
            1,
            Wells::None,
            0,
        ),
        1 => {
            let w = if pos <= 5 {
                Wells::ComeAndGo
            } else {
                // Off to one side, where a slow ball is bent least: the first fixed well in a match.
                Wells::Fixed(vec![Vec2::new(0.78, 1.6)])
            };
            (if boss { 3 } else { 1 }, if boss { 0 } else { 1 }, w, 0)
        }
        2 => {
            // One rock for a single match: the second is what keeps level 22 in line, where a
            // better bot or a slightly faster ball hardly moves how often it is won cleanly.
            let b = match pos {
                1 => 1,
                2..=7 => 2,
                _ => 3,
            };
            (
                if boss { 3 } else { 1 },
                if boss { 0 } else { 1 },
                Wells::ComeAndGo,
                b,
            )
        }
        3 => {
            let balls = if pos <= 7 { 2 } else { 3 };
            (
                if boss { 4 } else { 1 },
                if boss { 0 } else { balls },
                fixed_wells(if pos <= 5 { 1 } else { 2 }),
                if pos <= 5 { 1 } else { 2 },
            )
        }
        4 => (
            if boss { 4 } else { 1 },
            if boss { 0 } else { 3 },
            Wells::ComeAndGo,
            if pos <= 5 { 1 } else { 2 },
        ),
        _ => (
            if boss { 5 } else { 1 },
            if boss { 0 } else { 3 },
            fixed_wells(2),
            3,
        ),
    }
}

/// What is new at a match level, if anything.
fn match_new(n: usize) -> &'static str {
    match n {
        1 => "Slow balls and the gentlest bot. Win to open the next level.",
        10 => "A boss: a Party of two bots, with one ball between you.",
        11 => "Gravity wells come and go. Ball paths bend near them.",
        17 => "A fixed well in a match: it stays where it is.",
        21 => {
            "Space rocks: they bounce a ball, unless it is hard enough to blast through. A ball only leaves your field once you have hit it."
        }
        22 => "A second rock.",
        29 => "A third rock.",
        31 => "Two balls at once against a single bot, with a fixed well and a rock.",
        34 => "A rock on the move: it drifts from side to side below the well. Pick your moment.",
        39 => "Three balls at once against a single bot.",
        41 => "Faster balls, and a rock that drifts round a long oval.",
        47 => "Twin rocks, slowly circling each other. Wait for the gap.",
        51 => "Everything at once: two fixed wells, three rocks and three balls.",
        54 => "Twin rocks between the wells, and a third above them.",
        _ => "",
    }
}

fn challenge_new(sec: usize, kind: ChallengeKind, first_of_kind: bool) -> &'static str {
    match (sec, kind) {
        (0, ChallengeKind::Rally) => "A challenge: no opponent, a clock, and a goal.",
        (4, ChallengeKind::Targets) => "Moving rings.",
        (_, ChallengeKind::Curve) if first_of_kind => {
            "Curve: only a shot the well has bent counts."
        }
        (_, ChallengeKind::WallBank) if first_of_kind => "Bank shots: off a side wall first, then the ring.",
        (_, ChallengeKind::BumperBank) if first_of_kind => "Bank shots again, now up to a rock and back.",
        (_, ChallengeKind::Survive) if first_of_kind => "Survive: balls rain in with three lives.",
        (_, ChallengeKind::Precision) if first_of_kind => {
            "Precision: only the lit gap counts. The first fixed gravity well sits off to the side."
        }
        (_, ChallengeKind::Split) if first_of_kind => "Split: pinch the band, then hit.",
        _ => "",
    }
}

const RING_SPOTS: [(f32, f32); 6] = [
    (0.3, 1.2),
    (0.7, 1.35),
    (0.5, 1.6),
    (0.2, 1.5),
    (0.8, 1.1),
    (0.5, 1.0),
];

/// Build a challenge of `kind` in sector `sec`. `u` is how many (the count, so what it takes
/// to finish at all), `v` how fine (the ball speed, the size of the targets, the gap between
/// drops, how fast a rally speeds up), each from 0 (the easy end of the kind's ranges) to 1
/// (the hard end).
pub(crate) fn make_challenge(
    kind: ChallengeKind,
    sec: usize,
    u: f32,
    v: f32,
    room: f32,
) -> ChallengeSpec {
    let r = ranges(kind);
    let mut c = ChallengeSpec::new(kind);
    let goal = lerp(r.goal, u).round().max(1.0);
    c.goal = goal as u8;
    c.speed = (lerp_log(r.speed, v) * 100.0).round() / 100.0;
    c.secs = (room * pace(kind) * goal * 2.0).round() / 2.0;
    // Obstacles of the sector, kept to the sides where they bend a straight shot little.
    let (wells, bumpers) = match sec {
        0 => (0, 0),
        1 => (1, 0),
        2 => (0, 1),
        3 => (1, 1),
        4 => (0, 1),
        _ => (1, 1),
    };
    let mut extras = FieldExtras::default();
    if !matches!(kind, ChallengeKind::Curve | ChallengeKind::WallBank | ChallengeKind::BumperBank | ChallengeKind::Targets) {
        if wells > 0 {
            extras.wells.push(FixedWell {
                pos: Vec2::new(0.14, 1.5),
            });
        }
        if bumpers > 0 {
            extras
                .bumpers
                .push(StaticBumper::still(Vec2::new(0.86, 1.45), 0.055));
        }
    }
    match kind {
        ChallengeKind::Rally => {
            c.rally_gain = lerp((0.005, 0.012), v);
            c.rally_cap = lerp((1.2, 1.5), v);
        }
        ChallengeKind::Survive => {
            c.goal = lerp(r.goal, u).round() as u8;
            // The gap between drops runs from 1.2 s at intensity 0 to 0.5 s at 1.
            let gap = lerp_log((1.2, 0.5), v);
            c.secs = c.goal as f32;
            c.rain = (
                (gap * 100.0).round() / 100.0,
                ((gap * 0.78).max(0.3) * 100.0).round() / 100.0,
            );
        }
        ChallengeKind::Precision => {
            let seg = lerp_log(r.size.unwrap_or((1.5, 9.0)), v);
            c.segments = (((seg - 1.0) / 2.0).round() as u8) * 2 + 1;
            c.segments = c.segments.clamp(3, 9);
        }
        ChallengeKind::Targets => {
            let rad = (lerp_log(r.size.unwrap_or((0.13, 0.045)), v) * 1000.0).round() / 1000.0;
            let count = goal as usize;
            for (i, &(x, y)) in RING_SPOTS.iter().take(count).enumerate() {
                let mut ring = TargetRing::still(i as u8, Vec2::new(x, y), rad);
                if sec >= 4 && i % 2 == 1 {
                    let dx = if x < 0.5 { 0.2 } else { -0.2 };
                    ring.path = RingPath::Line {
                        to: Vec2::new(x + dx, y),
                        period: lerp((5.0, 3.5), v),
                    };
                }
                extras.rings.push(ring);
            }
            if sec >= 1 && sec != 4 {
                // The sector's own obstacle sits by a wall, clear of the rings.
                if wells > 0 {
                    extras.wells.push(FixedWell {
                        pos: Vec2::new(0.1, 1.75),
                    });
                }
                if bumpers > 0 {
                    extras
                        .bumpers
                        .push(StaticBumper::still(Vec2::new(0.9, 1.75), 0.05));
                }
            }
        }
        ChallengeKind::Curve => {
            let rad = (lerp_log(r.size.unwrap_or((0.13, 0.045)), v) * 1000.0).round() / 1000.0;
            extras.wells.push(FixedWell {
                pos: Vec2::new(0.5, 1.15),
            });
            for (id, x) in [(0, 0.22), (1, 0.78)] {
                extras.rings.push(TargetRing::still(id, Vec2::new(x, 1.75), rad));
            }
            if sec >= 4 {
                for ring in &mut extras.rings {
                    let x = ring.pos.x;
                    ring.path = RingPath::Line {
                        to: Vec2::new(x + if x < 0.5 { 0.07 } else { -0.07 }, ring.pos.y),
                        period: lerp((8.0, 6.0), v),
                    };
                }
            }
        }
        ChallengeKind::WallBank => {
            let rad = (lerp_log(r.size.unwrap_or((0.12, 0.08)), v) * 1000.0).round() / 1000.0;
            for (id, x) in [(0, 0.25), (1, 0.75)] {
                extras.rings.push(TargetRing::still(id, Vec2::new(x, 1.6), rad));
            }
        }
        ChallengeKind::BumperBank => {
            // A bumper up in the middle and a ring below it on each side: the ball goes up,
            // bounces off the underside and comes back down through a ring. (With the rings
            // above it, the ball had to glance off the bumper's side, a much finer shot.)
            let rad = (lerp_log(r.size.unwrap_or((0.13, 0.1)), v) * 1000.0).round() / 1000.0;
            extras.bumpers.push(StaticBumper::still(Vec2::new(0.5, 1.5), 0.11));
            for (id, x) in [(0, 0.3), (1, 0.7)] {
                extras.rings.push(TargetRing::still(id, Vec2::new(x, 1.15), rad.min(0.15)));
            }
        }
        ChallengeKind::Power | ChallengeKind::Split => {}
    }
    c.extras = extras;
    c
}

/// The reference pilot's own pace on each kind: seconds per unit (ring, bounce, shot,
/// split, curved goal) at ball speed 1, thinking pauses included, as measured by
/// `climb_eval` (for Survive: the gap between drops it can just keep up with).
pub fn pace(k: ChallengeKind) -> f32 {
    match k {
        ChallengeKind::Targets => 2.6,
        ChallengeKind::Rally => 4.2,
        ChallengeKind::Power => 4.0,
        ChallengeKind::Split => 3.7,
        ChallengeKind::Survive => 1.2,
        ChallengeKind::Precision => 5.3,
        ChallengeKind::Curve => 5.5,
        ChallengeKind::WallBank => 5.0,
        ChallengeKind::BumperBank => 7.5,
    }
}

/// The clock of each timed challenge (Targets, Power, Split, Precision), in the order of the
/// levels: how many times the reference pilot's own pace per unit (`room x pace x units`,
/// thinking pauses included) the time limit gives. It is tuned so that the share of runs that
/// finish at all (the tier held) follows the matches' (`climb_eval::calibrate`). The other
/// kinds end on misses and have a generous clock ([`UNTIMED_ROOM`]); their entries are unused.
pub const ROOM: [f32; 18] = [
    2.0, 2.02, 2.24, 1.32, 2.0, 1.2, 2.0, 1.08, 1.72, 1.0, 1.13, 0.95, 1.06, 2.0, 1.19, 2.0, 0.85,
    1.28,
];

/// How fine each challenge is (0 = the easy end of its kind's ranges for the ball speed, the size
/// of the targets and the like, 1 = the hard end, beyond for the hardest), in the order of the
/// levels. How *many* it asks for follows the climb's score instead (see [`trend_u`]): the
/// level has to be finishable by a player who is not very good, and the 3 stars are what is
/// hard. It is tuned so that the share of runs that earn 3 stars (no ball lost, no wrong try,
/// inside the par) follows the matches' for the reference pilot (`climb_eval::calibrate_v`).
pub const V: [f32; 18] = [
    0.36, -0.8, 0.16, 0.24, -0.33, -0.03, 0.0, 0.51, 0.3, 0.04, 0.79, 0.85, 0.91, -0.67, -0.8,
    0.32, 0.16, 0.65,
];

/// How much more than the climb's score alone would ask each challenge asks for (added to the
/// count's intensity, see [`trend_u`]): 0 for most; for a kind that a good player seldom
/// slips on at a small count (rallies, splits, power shots), a few more to ask for, so that 3
/// stars are as hard there as in the matches (`climb_eval::calibrate_v`).
pub const DU: [f32; 18] = [
    0.0, 0.0, 0.0, -0.1, -0.3, 0.0, 0.0, 0.0, 0.3, 0.0, -0.3, 0.1, 0.1, -0.3, 0.0, 0.0, 0.0, 0.0,
];

/// The count of challenge `n` as an intensity: the `u` at which the level, with the other
/// numbers following it, scores `want` by the parameter formula ([`challenge_difficulty`]).
pub(crate) fn trend_u(kind: ChallengeKind, sec: usize, room: f32, want: f32) -> f32 {
    let (mut lo, mut hi) = (-0.5f32, 1.05f32);
    for _ in 0..40 {
        let mid = 0.5 * (lo + hi);
        if challenge_difficulty(&make_challenge(kind, sec, mid, mid, room), 0) < want {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    0.5 * (lo + hi)
}

/// The par clock of each challenge's 3-star tier in seconds (0 = none: Survive), in the order
/// of the levels: 15% over what the scripted pilot, which does nothing wrong, needs
/// (`climb_eval::calibrate_u`; a test holds each to at least 10%). The 2-star par is
/// [`PAR_STEP`] longer; the 1-star tier has none.
pub const PAR: [f32; 18] = [
    40.0, 9.0, 14.5, 10.5, 6.0, 0.0, 19.5, 10.5, 18.5, 0.0, 7.5, 14.0, 15.0, 87.5, 25.0, 21.0, 0.0,
    14.5,
];

/// A per-level nudge to the score a level is built for (positive = harder), empty except where
/// the measured Climb needs one (`climb_eval`). Band zones (v0.8.4) moved a few levels' measured
/// rates by more than the formula says. The "stays above
/// the level before" check in [`build`] still holds, so an offset cannot make a level easier than that.
/// Level 57's (+1.2, the room below challenge 58) is the last sector's: band zones left that
/// sector's finish rate 0.2 points over its bound, a miss within seed noise.
/// At level 10 (-1.6) bot skill pays back only part of what one slightly slower ball takes off
/// the score, so a weaker player finishes the first Party.
/// At level 20, moving speed relief from 0.15 to 0.20 removes 0.05 × 45 = 2.25 points.
/// Lower the target by the same amount so the solver keeps the previous nominal bot skill.
/// The ordering check in [`build`] can still raise the target.
/// At level 22 (+2.0) the bot gets better along with the second rock, which on its own made the
/// level easier to finish for a weaker player while making it harder to win cleanly.
pub const WANT_OFFSET: [(usize, f32); 6] = [(7, 2.0), (10, -1.6), (12, -1.7), (20, -2.25), (22, 2.0), (57, 1.2)];

fn want_offset(n: usize) -> f32 {
    WANT_OFFSET
        .iter()
        .find(|&&(l, _)| l == n)
        .map_or(0.0, |&(_, o)| o)
}

fn build() -> Vec<Level> {
    let mut out: Vec<Level> = Vec::with_capacity(LEVEL_COUNT);
    let mut prev_match_skill: Option<(f32, bool)> = None;
    let mut seen_kinds: Vec<ChallengeKind> = Vec::new();
    for n in 1..=LEVEL_COUNT {
        let boss = is_boss(n);
        let mut want = target(n) + want_offset(n);
        // Build the level for the target score; if a slip tier of it would not stay above
        // the level before on every tier, raise the target by the shortfall and build again.
        let level = loop {
            let l = make_level(n, want, prev_match_skill, &seen_kinds);
            let deficit = out.last().map_or(0.0, |prev| {
                (0..3u8)
                    .map(|s| difficulty(prev, s) + 0.02 - difficulty(&l, s))
                    .fold(0.0, f32::max)
            });
            if deficit <= 0.0 || want > target(n) + 6.0 {
                break l;
            }
            want += deficit + 0.03;
        };
        if let Stage::Challenge(c) = &level.stage {
            seen_kinds.push(c.kind);
        }
        if let Stage::Match(m) = &level.stage {
            prev_match_skill = Some((m.skill, boss));
        }
        out.push(level);
    }
    out
}

/// Challenge level `n`, the one at its sector's slot, from the tables [`V`], [`ROOM`] and
/// [`PAR`] and the climb's score. `want` is the score it takes on the climb (see [`difficulty`]).
pub(crate) fn build_challenge(n: usize, want: f32, seen: &[ChallengeKind]) -> Level {
    let sec = sector_index(n);
    let pos = (n - 1) % SECTOR_LEN + 1;
    let slot = CHALLENGE_AT.iter().position(|&p| p == pos).unwrap_or(0);
    let kind = SECTOR_KINDS[sec][slot];
    let idx = sec * 3 + slot;
    // Rally, Survive, Curve and the bank shots end on misses, not the clock: theirs is generous.
    let room = if is_timed(kind) {
        ROOM[idx]
    } else {
        UNTIMED_ROOM
    };
    let mut spec = make_challenge(
        kind,
        sec,
        trend_u(kind, sec, room, want) + DU[idx],
        V[idx],
        room,
    );
    set_par(&mut spec, PAR[idx]);
    let first = !seen.contains(&kind);
    Level {
        n,
        stage: Stage::Challenge(spec),
        boss: false,
        target: want,
        new: challenge_new(sec, kind, first),
    }
}

/// Give a challenge its par (seconds, 0 = none). The time limit is never shorter than the
/// 2-star par (the last one that can be passed, [`PAR_STEP`] longer than the 3-star par) and
/// a little more, so the 1-star tier always has some time left.
pub(crate) fn set_par(c: &mut ChallengeSpec, par: f32) {
    c.par = par;
    if par > 0.0 {
        let last = par * (1.0 + PAR_STEP);
        c.secs = c.secs.max((last * 1.05 * 2.0).ceil() / 2.0);
    }
}

/// The clock of a challenge that ends on misses, in multiples of the reference pilot's pace:
/// generous, so it never binds, and not part of the score.
pub const UNTIMED_ROOM: f32 = 3.0;

/// Does this kind of challenge end on the clock (true) or on misses (false)?
pub fn is_timed(k: ChallengeKind) -> bool {
    matches!(
        k,
        ChallengeKind::Targets
            | ChallengeKind::Power
            | ChallengeKind::Split
            | ChallengeKind::Precision
    )
}

/// Level `n` built to score `want` on its 3-star tier. `prev_match` is the skill and
/// boss-ness of the match before it; `seen` the challenge kinds already used.
fn make_level(
    n: usize,
    want: f32,
    prev_match: Option<(f32, bool)>,
    seen: &[ChallengeKind],
) -> Level {
    let sec = sector_index(n);
    let pos = (n - 1) % SECTOR_LEN + 1;
    let boss = pos == SECTOR_LEN;
    if is_challenge_slot(n) {
        build_challenge(n, want, seen)
    } else {
        let (bots, balls, wells, nb) = match_cfg(sec, pos);
        // A Party is shaken far more by bumpers than a Duel is (and its bots' skill hardly
        // matters), so a boss has fewer bumpers than its sector's matches: one fewer, two
        // fewer of three.
        let count = if boss {
            nb.saturating_sub(if nb >= 3 { 2 } else { 1 })
        } else {
            nb
        };
        let bumpers = bumpers_for(n, count);
        debug_assert_eq!(bumpers.len(), count);
        let mut m = MatchSpec {
            bots,
            skill: 0.0,
            lives: 3,
            bot_lives: bot_lives(n, boss),
            balls,
            ball_speed: speed_base(n) - new_element_relief(n),
            wells,
            bumpers,
        };
        let rest = |m: &MatchSpec| {
            match_difficulty(
                &MatchSpec {
                    skill: 0.0,
                    ..m.clone()
                },
                0,
            )
        };
        let skill_weight = W_SKILL + W_BOT * (bots as f32 - 1.0);
        let mut skill = (want - rest(&m)) / skill_weight;
        // Skill never drops, except at a boss (a Party of weaker bots) or right after one: if the solve would, hold it and let the ball speed take the strain.
        if let Some((p, was_boss)) = prev_match {
            if !was_boss && !boss && skill < p + 0.003 {
                skill = p + 0.003;
                m.skill = skill;
                let without_speed = match_difficulty(
                    &MatchSpec {
                        ball_speed: SPEED_MIN,
                        ..m.clone()
                    },
                    0,
                );
                m.ball_speed = (SPEED_MIN + (want - without_speed) / W_SPEED).max(0.5);
            }
        }
        if skill > MAX_SKILL {
            skill = MAX_SKILL;
            m.skill = skill;
            let without_speed = match_difficulty(
                &MatchSpec {
                    ball_speed: SPEED_MIN,
                    ..m.clone()
                },
                0,
            );
            m.ball_speed = SPEED_MIN + (want - without_speed) / W_SPEED;
        }
        m.skill = (skill.max(0.03) * 1000.0).round() / 1000.0;
        m.ball_speed = (m.ball_speed * 1000.0).round() / 1000.0;
        let d = match_difficulty(&m, 0);
        Level {
            n,
            stage: Stage::Match(m),
            boss,
            target: d,
            new: match_new(n),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sixty_levels_in_six_sectors_with_a_boss_last_and_challenges_between() {
        assert_eq!(levels().len(), 60);
        let mut challenges = 0;
        for (i, l) in levels().iter().enumerate() {
            assert_eq!(l.n, i + 1);
            assert_eq!(l.boss, is_boss(l.n));
            assert_eq!(l.boss, boss_name(l.n).is_some());
            if l.boss {
                assert!(!l.is_challenge(), "bosses are Party matches");
                assert!(l.as_match().unwrap().bots >= 2);
            }
            if l.is_challenge() {
                challenges += 1;
                assert!(
                    i == 0 || !levels()[i - 1].is_challenge(),
                    "never two challenges in a row ({})",
                    l.n
                );
            }
        }
        assert_eq!(challenges, 18, "three a sector");
        for sec in 0..6 {
            let in_sec = &levels()[sec * 10..sec * 10 + 10];
            assert_eq!(in_sec.iter().filter(|l| l.is_challenge()).count(), 3);
            assert_eq!(
                in_sec.iter().filter(|l| !l.is_challenge()).count(),
                7,
                "six matches and the boss"
            );
        }
        let bots: Vec<u8> = (1..=6)
            .map(|s| level(s * 10).as_match().unwrap().bots)
            .collect();
        assert_eq!(bots, vec![2, 3, 3, 4, 4, 5], "2 to 5 bots");
    }

    #[test]
    fn difficulty_climbs_strictly_on_every_tier() {
        for slips in 0..=2u8 {
            let mut prev = f32::MIN;
            for l in levels() {
                let d = difficulty(l, slips);
                assert!(
                    d > prev,
                    "level {} on tier {}: {d} after {prev}",
                    l.n,
                    3 - slips
                );
                prev = d;
            }
        }
    }

    #[test]
    fn the_third_tier_hits_its_target_and_each_slip_is_easier() {
        for l in levels() {
            let d3 = difficulty(l, 0);
            // A match is built to its score; a challenge to its clock, its counts and its speed.
            assert!(
                (d3 - l.target).abs() < if l.is_challenge() { 14.0 } else { 1e-3 },
                "level {}: {d3} vs {}",
                l.n,
                l.target
            );
            // The solve lands near the straight climb (rounding of integer counts aside).
            assert!(
                (d3 - target(l.n)).abs() < 7.0,
                "level {}: {d3} vs {}",
                l.n,
                target(l.n)
            );
            let (d2, d1) = (difficulty(l, 1), difficulty(l, 2));
            assert!(d3 > d2 && d2 > d1, "level {}: {d3} {d2} {d1}", l.n);
        }
    }

    #[test]
    fn bosses_are_only_a_small_bump_above_the_climb() {
        for boss in [10usize, 20, 30, 40, 50, 60] {
            let (before, at) = (difficulty(level(boss - 1), 0), difficulty(level(boss), 0));
            assert!(at - before < 4.5, "boss {boss} jumps {}", at - before);
            if boss < 60 {
                let after = difficulty(level(boss + 1), 0);
                assert!(
                    after > at && after - at < 4.5,
                    "after boss {boss}: {at} -> {after}"
                );
            }
        }
    }

    #[test]
    fn the_bots_lives_never_fall_and_a_boss_is_at_most_one_life_above_the_match_before() {
        let mut prev = 1;
        for n in (1..=LEVEL_COUNT).filter(|&n| !is_challenge_slot(n)) {
            let l = bot_lives(n, is_boss(n));
            if is_boss(n) {
                assert!(
                    l <= prev + 1 && l >= prev.min(2),
                    "boss {n}: {l} lives after {prev}"
                );
            } else {
                assert!(l >= prev.min(2), "level {n}: {l} lives after {prev}");
            }
            if !is_boss(n) {
                prev = l;
            }
        }
    }

    #[test]
    fn every_match_is_valid_and_skill_and_balls_drop_only_right_after_a_boss() {
        let mut prev: Option<&Level> = None;
        for l in levels() {
            let Some(m) = l.as_match() else { continue };
            assert!((1..=5).contains(&m.bots) && m.lives == 3);
            assert!(m.balls <= 3);
            assert!(
                (0.02..=MAX_SKILL).contains(&m.skill),
                "level {} skill {}",
                l.n,
                m.skill
            );
            assert!(
                (0.5..=1.45).contains(&m.ball_speed),
                "level {} speed {}",
                l.n,
                m.ball_speed
            );
            for slips in 0..=2 {
                let (s, v) = m.at_slips(slips);
                assert!(s >= 0.0 && s <= m.skill && v > 0.0 && v <= m.ball_speed);
                let _ = twang_core::BotTuning::at_skill(s);
            }
            if let Some(p) = prev {
                let pm = p.as_match().unwrap();
                if !p.boss && !l.boss {
                    assert!(
                        m.skill >= pm.skill,
                        "skill drops at level {}: {} -> {}",
                        l.n,
                        pm.skill,
                        m.skill
                    );
                    assert!(
                        m.balls_in_play() >= pm.balls_in_play(),
                        "balls drop at level {}",
                        l.n
                    );
                }
            }
            prev = Some(l);
        }
        assert_eq!(level(1).as_match().unwrap().wells, Wells::None);
        assert!(level(1).as_match().unwrap().bumpers.is_empty());
        let top = level(59).as_match().unwrap();
        assert!(top.skill > 1.0 && top.skill <= MAX_SKILL);
    }

    #[test]
    fn the_first_level_of_a_sector_follows_its_boss_without_a_jump() {
        for sec in 1..6 {
            let boss = sec * 10;
            let (b, f) = (difficulty(level(boss), 0), difficulty(level(boss + 1), 0));
            assert!(f > b && f - b < 2.0 * STEP + 0.5, "{b} -> {f}");
            let (bm, fm) = (
                level(boss).as_match().unwrap(),
                level(boss + 1).as_match().unwrap(),
            );
            assert!(fm.bots == 1 && bm.bots >= 2);
        }
    }

    #[test]
    fn every_sector_brings_its_one_new_thing() {
        let m = |n: usize| level(n).as_match().unwrap();
        // Orbit: nothing but bots and balls.
        assert!((1..=9)
            .filter(|&n| !is_challenge_slot(n))
            .all(|n| m(n).wells == Wells::None && m(n).bumpers.is_empty() && m(n).balls == 1));
        // Nebula: wells, no bumpers.
        assert_eq!(m(11).wells, Wells::ComeAndGo);
        assert!(matches!(m(17).wells, Wells::Fixed(_)));
        assert!((11..=19)
            .filter(|&n| !is_challenge_slot(n))
            .all(|n| m(n).bumpers.is_empty()));
        // Singularity: bumpers.
        assert!((21..=29)
            .filter(|&n| !is_challenge_slot(n))
            .all(|n| !m(n).bumpers.is_empty()));
        // Pulsar: two and three balls.
        assert_eq!(m(31).balls, 2);
        assert_eq!(m(39).balls, 3);
        // Quasar: the fast balls.
        // (Level 47 has slower balls for its second bumper; the bot's skill, which never
        // drops, carries that on, so level 49's balls are a tenth quicker, not more.)
        assert!(
            m(49).ball_speed >= 1.1
                && m(55).ball_speed > 1.15
                && m(41).ball_speed > m(31).ball_speed - 0.05
        );
        // Event Horizon: Ace bots.
        assert!(m(59).skill > 1.2);
        // Moving rings arrive in Quasar.
        let moving = |n: usize| {
            level(n)
                .as_challenge()
                .unwrap()
                .extras
                .rings
                .iter()
                .any(|r| !matches!(r.path, RingPath::Still))
        };
        assert!((1..=40)
            .filter(|&n| level(n).is_challenge())
            .all(|n| !moving(n)));
        assert!(moving(43) || moving(46) || moving(48));
    }

    #[test]
    fn challenge_kinds_are_all_used_and_the_first_sector_is_bouncing_and_catching() {
        let kinds: Vec<ChallengeKind> = levels()
            .iter()
            .filter_map(|l| l.as_challenge().map(|c| c.kind))
            .collect();
        for k in ChallengeKind::ALL {
            assert!(kinds.contains(&k), "{k:?}");
        }
        assert_eq!(
            kinds[..3],
            [
                ChallengeKind::Rally,
                ChallengeKind::Power,
                ChallengeKind::Targets
            ]
        );
    }

    #[test]
    fn tier_steps_are_the_same_everywhere() {
        let c = level(3).as_challenge().unwrap();
        let (s1, t1, r1) = c.at_slips(1);
        let (s2, t2, r2) = c.at_slips(2);
        assert!((s1 / c.speed - 0.95).abs() < 1e-5 && (s2 / c.speed - 0.90).abs() < 1e-5);
        assert!((t1 / c.secs - 1.10).abs() < 1e-5 && (t2 / c.secs - 1.20).abs() < 1e-5);
        assert!((r1 - 1.06).abs() < 1e-5 && (r2 - 1.12).abs() < 1e-5);
        assert_eq!(c.at_slips(9), c.at_slips(2), "two slips is the floor");
        let m = level(1).as_match().unwrap();
        assert!(m.at_slips(2).0 >= m.skill * TIER_SKILL_FLOOR - 1e-6);
        let m = level(59).as_match().unwrap();
        assert!(
            (m.at_slips(1).0 - (m.skill - 0.08)).abs() < 1e-5,
            "a Duel loses 0.08 a slip"
        );
        assert!(
            level(60).as_match().unwrap().at_slips(1).0
                > level(60).as_match().unwrap().skill - 0.04,
            "a Party of five loses a third as much each"
        );
    }
}
