//! Climb challenge levels: skill tasks with no opponent. They run on the Academy's
//! machinery: a [`LessonRun`] (the real field, the ball feed, the detectors in
//! [`super::academy_run::Judge`]) built from a [`ChallengeSpec`], plus a clock, the
//! star tiers and the pass/fail rules of a level.
//!
//! **Tiers.** A challenge starts on the 3-star tier, its hardest. Every slip drops one
//! tier (3 -> 2 -> 1) and makes the rest a little easier, by the same steps in every
//! challenge: balls 5% slower, 10% more time (added at once), rings 6% bigger. The tier
//! you finish on is your stars. A *slip* is a ball lost past the band, or a wrong try
//! the detector names: a plain bounce where a power shot or a split was asked for, a
//! shot out through the wrong segment, a ring hit that no well or bumper bent. In
//! Survive every ball lost is also a life (three), and the level fails when they are gone.
//!
//! **Par.** Every challenge but Survive (which lasts a set time and ends when it ends) has a
//! *par clock*: the tier-3 par is tight, and passing it is a slip, once, like a lost ball:
//! the run drops to tier 2, whose par is looser ([`PAR_STEP`]), and passing that drops it to
//! tier 1, which has only the time limit. So 3 stars means no ball lost, no wrong try and
//! done inside the tier-3 par.
//!
//! **Ending.** A challenge is won (and its clock and stars are settled) the moment the last one
//! counts: the shot leaves the band, the ball splits, the ring is hit. The *field* plays on until
//! the ball that did it has left the top, or in Rally reached the back wall
//! ([`ChallengeRun::settled`]), and only then does the screen say so. Nothing that happens in
//! that time can take the win away.
//!
//! **Failing.** A challenge fails when its time runs out (Survive: when the lives do);
//! it never fails on a slip, which only costs stars.

use super::academy::{Feed, Format, Kind, Lesson, Setup, Top};
use super::academy_pilot::{AcademyPilot, Skill};
use super::academy_run::{LessonRun, RunOpts};
use twang_core::{BallId, FieldEvent, FieldExtras, Vec2};

/// Balls get this much slower with every slip.
pub const TIER_SPEED_STEP: f32 = 0.05;
/// A slip adds this share of the challenge's time.
pub const TIER_TIME_STEP: f32 = 0.10;
/// Rings get this much bigger with every slip.
pub const TIER_RING_STEP: f32 = 0.06;
/// Each tier down makes the par this share longer than the tier-3 par.
pub const PAR_STEP: f32 = 0.40;
/// The longest the field plays on after the win, in seconds (a ball that is caught or sent round
/// again does not hold the end up for ever).
pub const FOLLOW_MAX: f32 = 4.0;
/// Lives in Survive.
pub const SURVIVE_LIVES: u8 = 3;

/// What a challenge asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChallengeKind {
    /// Send a ball through every target ring.
    Targets,
    /// Keep a rally of bounces going without a miss.
    Rally,
    /// Fire power shots.
    Power,
    /// Split balls.
    Split,
    /// Stay alive while balls rain in.
    Survive,
    /// Fire into the lit segment of the top edge.
    Precision,
    /// Bend a shot round a well and through a ring.
    Curve,
    /// Bounce a shot off a side wall and through a ring.
    WallBank,
    /// Bounce a shot off a bumper and through a ring.
    BumperBank,
}

impl ChallengeKind {
    /// Every kind, in the order the objectives are listed.
    pub const ALL: [ChallengeKind; 9] = [
        ChallengeKind::Targets,
        ChallengeKind::Rally,
        ChallengeKind::Power,
        ChallengeKind::Split,
        ChallengeKind::Survive,
        ChallengeKind::Precision,
        ChallengeKind::Curve,
        ChallengeKind::WallBank,
        ChallengeKind::BumperBank,
    ];

    /// The title on the level card.
    pub fn name(self) -> &'static str {
        match self {
            ChallengeKind::Targets => "Targets",
            ChallengeKind::Rally => "Rally",
            ChallengeKind::Power => "Power",
            ChallengeKind::Split => "Split",
            ChallengeKind::Survive => "Survive",
            ChallengeKind::Precision => "Precision",
            ChallengeKind::Curve => "Curve",
            ChallengeKind::WallBank => "Off the wall",
            ChallengeKind::BumperBank => "Off the rock",
        }
    }

    /// The "How" hint: the skill, and the Academy lesson that teaches it.
    pub fn how(self) -> &'static str {
        match self {
            ChallengeKind::Targets => "Tilt the band to aim your bounce. Academy, Aim with tilt.",
            ChallengeKind::Rally => "Meet every ball with the middle of a taut band. Academy, Bounce a ball.",
            ChallengeKind::Power => "Catch, then pull your thumbs apart fast. Academy, Pull faster, shoot faster.",
            ChallengeKind::Split => "Pinch your thumbs and hold, then hit the ball. Academy, Split.",
            ChallengeKind::Survive => "Stop every ball: bounce or catch it. Academy, Stop a ball.",
            ChallengeKind::Precision => "Catch, tilt to aim, then fire. Academy, Aim your shot.",
            ChallengeKind::Curve => "Send it close past the well: the pull bends your shot. Academy, The battlefield.",
            ChallengeKind::WallBank => "Tilt the band to send the ball into a side wall, so it comes off towards a ring. Academy, Aim with tilt.",
            ChallengeKind::BumperBank => "Hit the rock from below, a little to one side, so the ball drops back through a ring. Academy, The battlefield.",
        }
    }

    /// The scripted player who can do it (the pilot of the balance tests).
    pub fn skill(self) -> Skill {
        match self {
            ChallengeKind::Targets | ChallengeKind::Curve | ChallengeKind::WallBank | ChallengeKind::BumperBank => Skill::track(0.38, 0.5).aimed(),
            ChallengeKind::Rally | ChallengeKind::Survive => Skill::track(0.38, 0.5),
            ChallengeKind::Power => Skill::catcher(0.4).firing(1.6),
            ChallengeKind::Split => Skill::pinch(),
            ChallengeKind::Precision => Skill::catcher(0.4).firing(0.7).aimed(),
        }
    }
}

/// One challenge level, at its 3-star (hardest) tier.
#[derive(Clone, Debug, PartialEq)]
pub struct ChallengeSpec {
    /// What it asks for.
    pub kind: ChallengeKind,
    /// How many: rings (Targets, the number placed), bounces in a row (Rally), power shots,
    /// splits, seconds to survive, lit-segment shots, curved or banked goals.
    pub goal: u8,
    /// Seconds allowed (Survive: how long it lasts is `goal`, this is unused).
    pub secs: f32,
    /// The par clock of the 3-star tier, in seconds: finishing later is a slip. 0 = none.
    pub par: f32,
    /// Ball speed: the feed's speed (Rally: the first ball's).
    pub speed: f32,
    /// Precision: how many segments the top edge has (odd, 3 to 9).
    pub segments: u8,
    /// Rally: speed gained with every bounce of the rally so far (a share of the usual speed).
    pub rally_gain: f32,
    /// Rally: the fastest the ball gets.
    pub rally_cap: f32,
    /// Survive: seconds between drops at the start and at the end.
    pub rain: (f32, f32),
    /// Rings, static bumpers and fixed wells of the field (rings at their 3-star size).
    pub extras: FieldExtras,
}

impl ChallengeSpec {
    /// A spec with the neutral values of its kind.
    pub fn new(kind: ChallengeKind) -> ChallengeSpec {
        ChallengeSpec {
            kind,
            goal: 3,
            secs: 60.0,
            par: 0.0,
            speed: 1.0,
            segments: 3,
            rally_gain: 0.0,
            rally_cap: 2.0,
            rain: (2.0, 1.0),
            extras: FieldExtras::default(),
        }
    }

    /// The Academy lesson that runs it.
    pub fn lesson(&self) -> Lesson {
        let (k, top, feed) = match self.kind {
            ChallengeKind::Targets => (Kind::Targets, Top::Open, Feed::Serve { speed: self.speed, warn: false }),
            ChallengeKind::Rally => (Kind::Rally, Top::Wall, Feed::Serve { speed: self.speed, warn: false }),
            ChallengeKind::Power => (Kind::Power, Top::Open, Feed::Serve { speed: self.speed, warn: false }),
            ChallengeKind::Split => (Kind::Split, Top::Open, Feed::Serve { speed: self.speed, warn: false }),
            ChallengeKind::Survive => (Kind::Survive, Top::Open, Feed::Rain { first: self.rain.0, last: self.rain.1, over: self.goal as f32, speed: self.speed }),
            ChallengeKind::Precision => (Kind::FireLit, Top::Segments(self.segments.clamp(3, 9) | 1), Feed::Serve { speed: self.speed, warn: false }),
            ChallengeKind::Curve => (Kind::Curve, Top::Open, Feed::Serve { speed: self.speed, warn: false }),
            ChallengeKind::WallBank => (Kind::BankWall, Top::Open, Feed::Serve { speed: self.speed, warn: false }),
            ChallengeKind::BumperBank => (Kind::BankBumper, Top::Open, Feed::Serve { speed: self.speed, warn: false }),
        };
        let goal = if self.kind == ChallengeKind::Targets { self.extras.rings.len().min(255) as u8 } else { self.goal };
        Lesson {
            id: 200,
            chapter: 0,
            title: "",
            teach: "",
            ask: "",
            kind: k,
            goal: goal.max(1),
            thr: if k == Kind::Power { 1.8 } else { 0.0 },
            thr2: 0.0,
            setup: Setup { handicap: 10, top, well: false, bumpers: false, hole: false, ghost: false },
            feed,
            skill: self.kind.skill(),
            demo_secs: 6.0,
            pre: "",
            demo: &[],
            format: Format::Solo,
        }
    }

    /// What there is to do, as one line with the numbers in it.
    pub fn goal_line(&self) -> String {
        let n = if self.kind == ChallengeKind::Targets { self.extras.rings.len() } else { self.goal as usize };
        let times = if n == 1 { "once".to_string() } else { format!("{n} times") };
        let plural = |n: usize, one: &str, many: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {many}") };
        match self.kind {
            ChallengeKind::Targets => format!("Send a ball through {} in {:.0} s", plural(n, "ring", "rings"), self.secs),
            ChallengeKind::Rally => format!("Keep {} bounces in a row in {:.0} s", n, self.secs),
            ChallengeKind::Power => format!("Fire {} in {:.0} s", plural(n, "power shot", "power shots"), self.secs),
            ChallengeKind::Split => format!("Split {} in {:.0} s", plural(n, "ball", "balls"), self.secs),
            ChallengeKind::Survive => format!("Survive {n} s as the balls rain in"),
            ChallengeKind::Precision => format!("Fire into the lit gap {times} in {:.0} s", self.secs),
            ChallengeKind::Curve => format!("Bend a shot round the well and through a ring {times} in {:.0} s", self.secs),
            ChallengeKind::WallBank => format!("Bounce it off a side wall and into a ring {times} in {:.0} s", self.secs),
            ChallengeKind::BumperBank => format!("Bounce it off the rock and back through a ring {times} in {:.0} s", self.secs),
        }
    }

    /// The par clock on the tier after `slips` slips, if there is one: the 3-star par, then
    /// [`PAR_STEP`] longer for the 2-star tier; the 1-star tier has none.
    pub fn par_at(&self, slips: u8) -> Option<f32> {
        (self.par > 0.0 && slips < 2).then_some(self.par * (1.0 + PAR_STEP * slips as f32))
    }

    /// The tier-adjusted values after `slips` slips: (speed, seconds, ring size multiplier).
    pub fn at_slips(&self, slips: u8) -> (f32, f32, f32) {
        let s = slips.min(2) as f32;
        (self.speed * (1.0 - TIER_SPEED_STEP * s), self.secs * (1.0 + TIER_TIME_STEP * s), 1.0 + TIER_RING_STEP * s)
    }
}

/// How a challenge stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    /// Still going.
    Running,
    /// Done: the stars are the tier it ended on.
    Passed,
    /// The time ran out.
    TimedOut,
    /// Survive: no lives left.
    OutOfLives,
}

/// What one frame of a challenge did.
#[derive(Debug, Default)]
pub struct ChallengeOut {
    /// The field's events.
    pub events: Vec<FieldEvent>,
    /// The goal moved on.
    pub counted: bool,
    /// A slip happened this frame (a tier was lost).
    pub slipped: bool,
    /// A ball got past the band.
    pub missed: bool,
    /// The slip was the par clock running out.
    pub par_slip: bool,
}

/// A challenge being played.
pub struct ChallengeRun {
    /// The level's spec (3-star values).
    pub spec: ChallengeSpec,
    run: LessonRun,
    /// Slips so far.
    pub slips: u8,
    /// Balls lost so far.
    pub misses: u32,
    /// Seconds played.
    pub elapsed: f32,
    /// Slips that were the par clock (at most two).
    pub par_slips: u8,
    secs_left: f32,
    lives: u8,
    standing: Standing,
    /// Won: the balls still on their way out, and how long they have been followed.
    follow: Vec<BallId>,
    follow_t: f32,
    /// Measuring: the tier never changes (slips are still counted).
    frozen: bool,
}

impl ChallengeRun {
    /// A fresh run on the 3-star tier.
    pub fn new(spec: ChallengeSpec) -> ChallengeRun {
        let opts = RunOpts { extras: spec.extras.clone(), no_ease: true, speed_scale: 1.0, rally_gain: spec.rally_gain, rally_cap: spec.rally_cap, gap_scale: 1.0, is_demo: false };
        let run = LessonRun::with_opts(spec.lesson(), 0, opts);
        let secs_left = spec.secs;
        ChallengeRun { spec, run, slips: 0, misses: 0, elapsed: 0.0, par_slips: 0, secs_left, lives: SURVIVE_LIVES, standing: Standing::Running, follow: Vec::new(), follow_t: 0.0, frozen: false }
    }

    /// A run on the tier after `slips` slips that stays there however it goes (balance
    /// measurements); [`ChallengeRun::tier`] then reports that tier.
    pub fn frozen_at(spec: ChallengeSpec, slips: u8) -> ChallengeRun {
        let mut r = ChallengeRun::new(spec);
        for _ in 0..slips.min(2) {
            r.slip(false);
        }
        r.frozen = true;
        r
    }

    /// The star tier now: 3 until the first slip, then 2, then 1.
    pub fn tier(&self) -> u8 {
        3 - self.slips.min(2)
    }

    /// Stars earned if it ended now.
    pub fn stars(&self) -> u8 {
        self.tier()
    }

    /// How it stands.
    pub fn standing(&self) -> Standing {
        self.standing
    }

    /// It is over and the field has played out: a winning shot has left the top (or, in Rally,
    /// reached the back wall). See the module doc, **Ending**.
    pub fn settled(&self) -> bool {
        self.standing != Standing::Running && (self.follow.is_empty() || self.follow_t >= FOLLOW_MAX)
    }

    /// The underlying field run (for drawing and the pilot).
    pub fn run(&self) -> &LessonRun {
        &self.run
    }

    /// The field, mutably (the screen sets the thumb offset on it).
    pub fn sim_mut(&mut self) -> &mut twang_core::FieldSim {
        self.run.sim_mut()
    }

    /// Progress toward the goal.
    pub fn count(&self) -> u8 {
        self.run.count()
    }

    /// The goal the counter runs to.
    pub fn goal(&self) -> u8 {
        self.run.goal()
    }

    /// The par clock of the tier it is on now (seconds from the start), if it has one.
    pub fn par(&self) -> Option<f32> {
        self.spec.par_at(self.slips)
    }

    /// Seconds left (Survive: seconds still to survive).
    pub fn secs_left(&self) -> f32 {
        if self.spec.kind == ChallengeKind::Survive {
            (self.spec.goal as f32 - self.run.count() as f32).max(0.0)
        } else {
            self.secs_left.max(0.0)
        }
    }

    /// Lives left (Survive only; the other challenges have none).
    pub fn lives(&self) -> u8 {
        self.lives
    }

    /// Has the ring with this id been sent a ball (Targets)?
    pub fn ring_done(&self, id: u8) -> bool {
        self.run.judge.rings_hit & (1u32 << (id as u32 % 32)) != 0
    }

    /// Where the pilot should aim now.
    pub fn aim_point(&self) -> Option<Vec2> {
        self.run.aim_point()
    }

    /// One frame with the thumbs at `thumbs` (field points).
    pub fn step(&mut self, dt: f32, thumbs: &[Vec2]) -> ChallengeOut {
        if self.standing != Standing::Running {
            let out = self.run.step(dt, thumbs);
            self.follow_t += dt;
            self.follow_out(&out.events);
            return ChallengeOut { events: out.events, ..ChallengeOut::default() };
        }
        self.elapsed += dt;
        let out = self.run.step(dt, thumbs);
        let mut res = ChallengeOut { counted: out.counted, missed: out.missed, events: out.events, slipped: false, par_slip: false };
        if out.missed {
            self.misses += 1;
        }
        if out.missed || out.wrong {
            res.slipped = true;
            self.slip(out.missed);
        }
        if self.run.passed() {
            self.standing = Standing::Passed;
            if self.spec.kind != ChallengeKind::Survive {
                self.follow = self.run.sim().balls().iter().map(|b| b.id).collect();
            }
        } else {
            if self.par().is_some_and(|p| self.elapsed > p) && !self.frozen {
                // The par clock ran out: a slip, once for each tier that has a par.
                res.slipped = true;
                res.par_slip = true;
                self.par_slips += 1;
                self.slip(false);
            }
            if self.spec.kind == ChallengeKind::Survive {
                if self.lives == 0 {
                    self.standing = Standing::OutOfLives;
                }
            } else {
                self.secs_left -= dt;
                if self.secs_left <= 0.0 {
                    self.standing = Standing::TimedOut;
                }
            }
        }
        res
    }

    /// Drop the balls that are done from the ones being followed: off the field, or (Rally) at
    /// the back wall.
    fn follow_out(&mut self, events: &[FieldEvent]) {
        let sim = self.run.sim();
        let back = sim.tunables().field_h - 2.0 * sim.tunables().ball_radius;
        let rally = self.spec.kind == ChallengeKind::Rally;
        let at_back = |id: BallId| rally && events.iter().any(|e| matches!(e, FieldEvent::WallBounce { id: b, pos } if *b == id && pos.y >= back));
        self.follow.retain(|&id| sim.ball(id).is_some() && !at_back(id));
    }

    fn slip(&mut self, lost_ball: bool) {
        if self.spec.kind == ChallengeKind::Survive && lost_ball {
            self.lives = self.lives.saturating_sub(1);
        }
        if self.slips >= 2 || self.frozen {
            return;
        }
        self.slips += 1;
        let (speed, _, ring) = self.spec.at_slips(self.slips);
        self.run.set_speed_scale(speed / self.spec.speed.max(1e-3));
        self.secs_left += self.spec.secs * TIER_TIME_STEP;
        self.run.set_gap_scale(1.0 + TIER_TIME_STEP * self.slips as f32);
        self.run.set_lit_margin(0.5 * TIER_RING_STEP * self.slips as f32);
        if !self.spec.extras.rings.is_empty() {
            let mut e = self.spec.extras.clone();
            for r in &mut e.rings {
                r.radius *= ring;
            }
            self.run.sim_mut().set_extras(e);
        }
    }

    /// A scripted player for this challenge.
    pub fn pilot(&self) -> AcademyPilot {
        AcademyPilot::new(self.spec.kind.skill())
    }
}
