//! Training drills: six exercises (five scored minutes and the 90-second Handicap
//! challenge) that each drive one [`FieldSim`].
//!
//! A drill is a pure, deterministic controller. Give it a seed, feed it the thumbs
//! with [`Drill::set_touches`] and advance it with [`Drill::step`]; it spawns the
//! balls, judges what happens and keeps the score. The app renders [`Drill::sim`]
//! (plus [`FireDrill::targets`], [`LanesDrill::target`] or the [`SnapDrill`] meter)
//! and plays sounds and haptics from [`Drill::events`].
//!
//! | Drill | Aim | Points |
//! |-------|-----|--------|
//! | [`CatchDrill`] | hold balls on a slack band | 1 per catch |
//! | [`FireDrill`] | power-shoot into a target on the top edge | 1 per hit, up to +2 for speed |
//! | [`SnapDrill`] | fire as hard as you can without snapping | 0..=10 per fire (see [`fire_points`]), -3 per snap |
//! | [`SplitDrill`] | pinch, overcharge and split each ball | 1 per ball split |
//! | [`LanesDrill`] | fire out through the highlighted top-edge lane | 1 per ball sent out the right lane |
//! | [`HandicapDrill`] | return balls as the field speeds up | no score: the result is a handicap |
//!
//! Medals are consts ([`CATCH_MEDALS`], [`FIRE_MEDALS`], [`SNAP_MEDALS`],
//! [`SPLIT_MEDALS`], [`LANES_MEDALS`]); `tests/drills.rs` drives each drill with
//! scripted "competent" and "perfect" players to pin them (competent earns silver,
//! perfect gold). The Handicap challenge has no medals ([`DrillKind::medals`] is
//! `None`).

use crate::layout::{rng_from, BallEntry, BallId, FieldLayout, Mode};
use crate::sim::{clamp_handicap, Exit, FieldEvent, FieldSim, Grip, HANDICAP_MIN};
use crate::tunables::Tunables;
use glam::Vec2;
use rand::Rng;
use rand_pcg::Pcg64Mcg;

/// Length of every scored drill, in seconds.
pub const DRILL_SECS: f32 = 60.0;
/// Length of the [`HandicapDrill`], in seconds.
pub const HANDICAP_SECS: f32 = 90.0;

/// Pause (seconds) between a ball being settled and the next one dropping.
const BALL_GAP: f32 = 0.5;
/// Delay before the first ball.
const FIRST_BALL: f32 = 0.6;
/// A ball still unsettled after this many seconds is removed and counts as a miss.
const BALL_TIMEOUT: f32 = 12.0;
/// No new ball starts with less than this many seconds left.
const LAST_BALL_CUTOFF: f32 = 1.0;
/// Seconds a caught ball stays on the band in [`CatchDrill`] before it is taken off.
const CATCH_HOLD: f32 = 0.35;
/// Points lost on a snap in [`SnapDrill`].
pub const SNAP_PENALTY: u32 = 3;
/// Seconds into [`FireDrill`] when its targets start to move.
pub const TARGETS_MOVE_AT: f32 = 20.0;

/// Medal for a drill score.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Medal {
    /// Below bronze.
    None,
    /// Bronze.
    Bronze,
    /// Silver.
    Silver,
    /// Gold.
    Gold,
}

/// Score needed for each medal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Medals {
    /// Bronze at or above this score.
    pub bronze: u32,
    /// Silver at or above this score.
    pub silver: u32,
    /// Gold at or above this score.
    pub gold: u32,
}

impl Medals {
    /// The medal `score` earns.
    pub fn medal(&self, score: u32) -> Medal {
        if score >= self.gold {
            Medal::Gold
        } else if score >= self.silver {
            Medal::Silver
        } else if score >= self.bronze {
            Medal::Bronze
        } else {
            Medal::None
        }
    }
}

/// Medal thresholds of [`CatchDrill`] (catches; a perfect player gets about 31 of 32).
///
/// All sets are calibrated against scripted players (see `tests/drills.rs`),
/// not people: revisit them after real playtests.
pub const CATCH_MEDALS: Medals = Medals { bronze: 8, silver: 15, gold: 28 };
/// Medal thresholds of [`FireDrill`] (hits plus power bonus).
pub const FIRE_MEDALS: Medals = Medals { bronze: 14, silver: 26, gold: 57 };
/// Medal thresholds of [`SnapDrill`] (summed fire points minus snap penalties).
pub const SNAP_MEDALS: Medals = Medals { bronze: 50, silver: 90, gold: 168 };
/// Medal thresholds of [`SplitDrill`] (balls split).
///
/// Set from the test pilots, seeds 1..=12: the perfect pinch splits 17 or 18 balls
/// (the cycle of fall, split, halves leaving and the gap caps it), the competent one
/// (hand speed 0.8, 0.45 s reaction, 0.12 catch error) 9 to 14. Gold 15 sits just
/// under perfect, silver 8 just under competent, bronze about half of silver.
pub const SPLIT_MEDALS: Medals = Medals { bronze: 4, silver: 8, gold: 15 };
/// Medal thresholds of [`LanesDrill`] (balls sent out the highlighted lane).
///
/// Set from the test pilots, seeds 1..=12: the perfect pilot scores 24 every time,
/// the competent one (hand speed 0.8, 0.45 s reaction, 0.12 catch error, 0.09 rad
/// aim error) 13 to 18. Gold 21 sits between them, silver 12 just under competent,
/// bronze half of silver. (The old Wells thresholds, 3/6/16, died with that drill.)
pub const LANES_MEDALS: Medals = Medals { bronze: 6, silver: 12, gold: 21 };

/// Which drill.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DrillKind {
    /// [`CatchDrill`].
    Catch,
    /// [`FireDrill`].
    Fire,
    /// [`SnapDrill`].
    Snap,
    /// [`SplitDrill`].
    Split,
    /// [`LanesDrill`].
    Lanes,
    /// [`HandicapDrill`].
    Handicap,
}

impl DrillKind {
    /// Every drill, in menu order.
    pub const ALL: [DrillKind; 6] =
        [DrillKind::Catch, DrillKind::Fire, DrillKind::Snap, DrillKind::Split, DrillKind::Lanes, DrillKind::Handicap];

    /// Medal thresholds of this drill; `None` for the Handicap challenge, whose
    /// result is a handicap, not a score.
    pub fn medals(self) -> Option<Medals> {
        match self {
            DrillKind::Catch => Some(CATCH_MEDALS),
            DrillKind::Fire => Some(FIRE_MEDALS),
            DrillKind::Snap => Some(SNAP_MEDALS),
            DrillKind::Split => Some(SPLIT_MEDALS),
            DrillKind::Lanes => Some(LANES_MEDALS),
            DrillKind::Handicap => None,
        }
    }

    /// Length of this drill in seconds ([`DRILL_SECS`], or [`HANDICAP_SECS`]).
    pub fn secs(self) -> f32 {
        match self {
            DrillKind::Handicap => HANDICAP_SECS,
            _ => DRILL_SECS,
        }
    }

    /// Short display name.
    pub fn name(self) -> &'static str {
        match self {
            DrillKind::Catch => "Catch",
            DrillKind::Fire => "Fire",
            DrillKind::Snap => "Snap control",
            DrillKind::Split => "Split",
            DrillKind::Lanes => "Lanes",
            DrillKind::Handicap => "Handicap",
        }
    }

    /// A fresh drill of this kind.
    pub fn create(self, seed: u64) -> Box<dyn Drill> {
        self.create_with(seed, Tunables::default())
    }

    /// A fresh drill of this kind with explicit tunables.
    pub fn create_with(self, seed: u64, tunables: Tunables) -> Box<dyn Drill> {
        match self {
            DrillKind::Catch => Box::new(CatchDrill::with_tunables(seed, tunables)),
            DrillKind::Fire => Box::new(FireDrill::with_tunables(seed, tunables)),
            DrillKind::Snap => Box::new(SnapDrill::with_tunables(seed, tunables)),
            DrillKind::Split => Box::new(SplitDrill::with_tunables(seed, tunables)),
            DrillKind::Lanes => Box::new(LanesDrill::with_tunables(seed, tunables)),
            DrillKind::Handicap => Box::new(HandicapDrill::with_tunables(seed, tunables)),
        }
    }
}

/// Something a drill reports for the app's sound, haptics and popups. Cleared at the
/// start of every [`Drill::step`].
#[derive(Clone, Debug, PartialEq)]
pub enum DrillEvent {
    /// A raw event from the underlying [`FieldSim`] (sounds, haptics, particles).
    Field(FieldEvent),
    /// A new ball dropped in.
    Spawned {
        /// Ball id.
        id: BallId,
    },
    /// Points were scored.
    Scored {
        /// Points gained.
        points: u32,
        /// Streak after the score.
        streak: u32,
    },
    /// The ball was lost (or wasted): the streak is reset.
    Miss,
    /// A snap cost points ([`SnapDrill`]).
    Penalty {
        /// Points lost (the score never goes below 0).
        points: u32,
    },
    /// The Handicap challenge moved the field's handicap to `tenths`.
    Level {
        /// The new handicap in tenths (5..=15).
        tenths: u8,
    },
    /// The time is up.
    Finished,
}

/// What every drill offers the app.
pub trait Drill {
    /// Which drill this is.
    fn kind(&self) -> DrillKind;
    /// Feed the current thumb positions (see [`FieldSim::set_touches`]).
    fn set_touches(&mut self, touches: &[Vec2]);
    /// Advance by `dt` seconds. Does nothing once [`finished`](Self::finished).
    fn step(&mut self, dt: f32);
    /// The field to render.
    fn sim(&self) -> &FieldSim;
    /// Set the field's handicap (tenths, clamped to 5..=15) now, mid-run if need
    /// be. Drills run at 1.0 unless something (the Handicap challenge) sets it.
    fn set_handicap(&mut self, tenths: u8);
    /// Set the player's thumb offset on the drill's field (see [`FieldSim::set_grip`]).
    fn set_grip(&mut self, grip: Grip);
    /// Current score.
    fn score(&self) -> u32;
    /// Current streak: consecutive successes since the last miss.
    fn streak(&self) -> u32;
    /// Best streak so far.
    fn best_streak(&self) -> u32;
    /// Seconds left of the drill's minute (the Handicap challenge's ninety seconds).
    fn time_left(&self) -> f32;
    /// Events of the most recent [`step`](Self::step).
    fn events(&self) -> &[DrillEvent];
    /// True once the time is up.
    fn finished(&self) -> bool;
    /// Medal thresholds, `None` when the drill has no medals.
    fn medals(&self) -> Option<Medals> {
        self.kind().medals()
    }
    /// Medal the current score earns ([`Medal::None`] when the drill has no medals).
    fn medal(&self) -> Medal {
        self.medals().map_or(Medal::None, |m| m.medal(self.score()))
    }
}

/// Points for a fire of `speed` in [`SnapDrill`]: 0 at the slowest launch
/// (`fire_base`) up to 10 at `max_fire_speed`, rounded.
pub fn fire_points(speed: f32, t: &Tunables) -> u32 {
    let span = (t.max_fire_speed - t.fire_base).max(1e-3);
    (((speed - t.fire_base) / span).clamp(0.0, 1.0) * 10.0).round() as u32
}

// ---------------------------------------------------------------------------------
// Shared machinery
// ---------------------------------------------------------------------------------

struct Core {
    sim: FieldSim,
    /// Length of the drill in seconds.
    secs: f32,
    rng: Pcg64Mcg,
    elapsed: f32,
    score: u32,
    streak: u32,
    best_streak: u32,
    events: Vec<DrillEvent>,
    next_id: BallId,
    /// Seconds until the next ball may drop.
    gap: f32,
    had_ball: bool,
    ball_age: f32,
    finished: bool,
    /// A dropped ball, or any halves it has split into, is still on the field. The
    /// drill counts one attempt per dropped ball: its family settles once, when the
    /// last of them has left (see [`Core::settle`]).
    in_play: bool,
    /// The attempt has already scored (any half did): it scores once.
    won: bool,
}

impl Core {
    fn new(layout: FieldLayout, tunables: Tunables, seed: u64, salt: u64) -> Core {
        Core {
            sim: FieldSim::new(layout, tunables, 0),
            secs: DRILL_SECS,
            rng: rng_from(seed, 0xD21_0000 + salt),
            elapsed: 0.0,
            score: 0,
            streak: 0,
            best_streak: 0,
            events: Vec::new(),
            next_id: 1,
            gap: FIRST_BALL,
            had_ball: false,
            ball_age: 0.0,
            finished: false,
            in_play: false,
            won: false,
        }
    }

    fn time_left(&self) -> f32 {
        (self.secs - self.elapsed).max(0.0)
    }

    /// Start a step: clear events, advance the sim. `None` once finished.
    fn begin(&mut self, dt: f32) -> Option<Vec<FieldEvent>> {
        self.events.clear();
        if self.finished {
            return None;
        }
        let dt = dt.max(0.0);
        let fe = self.sim.step(dt);
        self.elapsed += dt;
        self.ball_age += dt;
        for e in &fe {
            self.events.push(DrillEvent::Field(e.clone()));
        }
        Some(fe)
    }

    fn add_score(&mut self, points: u32) {
        self.score += points;
        self.streak += 1;
        self.best_streak = self.best_streak.max(self.streak);
        self.events.push(DrillEvent::Scored { points, streak: self.streak });
    }

    /// Score the attempt, once: a second half of the same family scores nothing.
    fn win(&mut self, points: u32) {
        if !self.won {
            self.won = true;
            self.add_score(points);
        }
    }

    /// Settle the attempt when the last ball of the family has left the field: a
    /// miss unless a half already scored. Call after handling a step's events,
    /// before [`Core::feed`].
    fn settle(&mut self) {
        if self.in_play && self.sim.balls().is_empty() {
            self.in_play = false;
            if !std::mem::take(&mut self.won) {
                self.miss();
            }
        }
    }

    fn miss(&mut self) {
        self.streak = 0;
        self.events.push(DrillEvent::Miss);
    }

    fn penalty(&mut self, points: u32) {
        self.score = self.score.saturating_sub(points);
        self.events.push(DrillEvent::Penalty { points });
    }

    /// Drop the next ball once the field has been empty for [`BALL_GAP`]; remove a
    /// ball that has outstayed [`BALL_TIMEOUT`] (a miss). `speed` is the drop speed.
    fn feed(&mut self, dt: f32, speed: f32, max_angle: f32) {
        if !self.sim.balls().is_empty() {
            self.had_ball = true;
            if self.ball_age > BALL_TIMEOUT {
                let ids: Vec<BallId> = self.sim.balls().iter().map(|b| b.id).collect();
                for id in ids {
                    self.sim.remove_ball(id);
                }
                self.in_play = false;
                if !std::mem::take(&mut self.won) {
                    self.miss();
                }
            } else {
                return;
            }
        }
        if self.had_ball {
            self.had_ball = false;
            self.gap = BALL_GAP;
        }
        self.gap -= dt;
        if self.gap <= 0.0 && self.time_left() > LAST_BALL_CUTOFF {
            let x = self.rng.gen_range(0.2..=0.8);
            let angle = self.rng.gen_range(-max_angle..=max_angle);
            let id = self.next_id;
            self.next_id += 1;
            self.sim.spawn_ball(BallEntry::drop_in(id, x, angle, speed));
            self.events.push(DrillEvent::Spawned { id });
            self.ball_age = 0.0;
            self.in_play = true;
            self.won = false;
        }
    }

    /// Finish: flag the end when the time is up.
    fn end(&mut self) {
        if self.elapsed >= self.secs {
            self.finished = true;
            self.events.push(DrillEvent::Finished);
        }
    }
}

fn duel_layout() -> FieldLayout {
    FieldLayout::new(Mode::Duel, vec![1])
}

macro_rules! drill_common {
    ($ty:ident, $kind:expr) => {
        impl Drill for $ty {
            fn kind(&self) -> DrillKind {
                $kind
            }
            fn set_touches(&mut self, touches: &[Vec2]) {
                if !self.core.finished {
                    self.core.sim.set_touches(touches);
                }
            }
            fn step(&mut self, dt: f32) {
                self.advance(dt);
            }
            fn sim(&self) -> &FieldSim {
                &self.core.sim
            }
            fn set_handicap(&mut self, tenths: u8) {
                self.core.sim.set_handicap(tenths);
            }
            fn set_grip(&mut self, grip: Grip) {
                self.core.sim.set_grip(grip);
            }
            fn score(&self) -> u32 {
                self.core.score
            }
            fn streak(&self) -> u32 {
                self.core.streak
            }
            fn best_streak(&self) -> u32 {
                self.core.best_streak
            }
            fn time_left(&self) -> f32 {
                self.core.time_left()
            }
            fn events(&self) -> &[DrillEvent] {
                &self.core.events
            }
            fn finished(&self) -> bool {
                self.core.finished
            }
        }
    };
}

// ---------------------------------------------------------------------------------
// Catch
// ---------------------------------------------------------------------------------

/// Balls drop one at a time at rising speed (0.7 up to 2.4 over the minute, at wide angles so they rebound off the walls). Hold one
/// on a slack band to score; letting it past the goal line, or bouncing it back off
/// a taut band, is a miss and resets the streak. A caught ball is taken off the band
/// shortly after the catch (unless you fire it first; either way it already scored).
pub struct CatchDrill {
    core: Core,
    /// Seconds until the caught ball is removed.
    release_in: Option<f32>,
}

impl CatchDrill {
    /// Drop speed at the start.
    pub const SPEED_START: f32 = 0.7;
    /// Drop speed at the end.
    pub const SPEED_END: f32 = 2.4;
    /// Largest drop angle off vertical (radians): wide, so balls rebound off the walls.
    pub const MAX_ANGLE: f32 = 0.75;

    /// New drill with default tunables.
    pub fn new(seed: u64) -> Self {
        Self::with_tunables(seed, Tunables::default())
    }

    /// New drill with explicit tunables.
    pub fn with_tunables(seed: u64, tunables: Tunables) -> Self {
        CatchDrill { core: Core::new(duel_layout(), tunables, seed, 1), release_in: None }
    }

    /// Speed of the next ball to drop, at the current time.
    pub fn drop_speed(&self) -> f32 {
        let f = (self.core.elapsed / DRILL_SECS).clamp(0.0, 1.0);
        Self::SPEED_START + (Self::SPEED_END - Self::SPEED_START) * f
    }

    /// Seconds elapsed.
    pub fn elapsed(&self) -> f32 {
        self.core.elapsed
    }

    fn advance(&mut self, dt: f32) {
        let Some(fe) = self.core.begin(dt) else { return };
        // A ball that splits is still one attempt: any half caught scores it, once,
        // and it is a miss only when the last half is gone unscored (settle).
        for e in &fe {
            if let FieldEvent::Caught { .. } = e {
                self.core.win(1);
                self.release_in = Some(CATCH_HOLD);
            }
        }
        // Only a held ball is waiting to be let go: fired away (or dropped) in the
        // hold window, it flies on instead of vanishing.
        if !self.core.sim.balls().iter().any(|b| b.is_held()) {
            self.release_in = None;
        }
        self.core.settle();
        if let Some(left) = self.release_in {
            let left = left - dt;
            if left <= 0.0 {
                let ids: Vec<BallId> = self.core.sim.balls().iter().map(|b| b.id).collect();
                for id in ids {
                    self.core.sim.remove_ball(id);
                }
                self.release_in = None;
            } else {
                self.release_in = Some(left);
            }
        }
        let speed = self.drop_speed();
        self.core.feed(dt, speed, Self::MAX_ANGLE);
        self.core.end();
    }
}
drill_common!(CatchDrill, DrillKind::Catch);

// ---------------------------------------------------------------------------------
// Fire
// ---------------------------------------------------------------------------------

/// A target zone on the top edge: the span `x - half_width ..= x + half_width`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Target {
    /// Centre x.
    pub x: f32,
    /// Half the zone's width.
    pub half_width: f32,
}

impl Target {
    /// True if a ball crossing the top edge at `x` is inside the zone.
    pub fn contains(&self, x: f32) -> bool {
        (x - self.x).abs() <= self.half_width
    }
}

/// Catch a ball, then fire a power shot (launch speed at or above
/// `Tunables::power_threshold`) through one of three glowing targets on the top
/// edge. A hit scores 1, plus a power bonus of up to 2 for a faster shot (see
/// [`FireDrill::hit_points`]). After [`TARGETS_MOVE_AT`] seconds the targets start to
/// slide side to side. A ball that is lost, or leaves outside a target or without
/// power, is a miss.
pub struct FireDrill {
    core: Core,
}

impl FireDrill {
    /// Resting centres of the three targets.
    pub const TARGET_X: [f32; 3] = [0.2, 0.5, 0.8];
    /// Half width of each target.
    pub const TARGET_HALF_WIDTH: f32 = 0.08;
    /// Peak sideways travel of the moving targets.
    pub const SWEEP: f32 = 0.1;
    /// Angular speed (rad/s) of the sliding.
    pub const SWEEP_RATE: f32 = 1.1;
    /// Drop speed.
    pub const DROP_SPEED: f32 = 1.1;

    /// New drill with default tunables.
    pub fn new(seed: u64) -> Self {
        Self::with_tunables(seed, Tunables::default())
    }

    /// New drill with explicit tunables.
    pub fn with_tunables(seed: u64, tunables: Tunables) -> Self {
        FireDrill { core: Core::new(duel_layout(), tunables, seed, 2) }
    }

    /// Seconds elapsed.
    pub fn elapsed(&self) -> f32 {
        self.core.elapsed
    }

    /// The targets as they will be `at` seconds into the drill (they sit still until
    /// [`TARGETS_MOVE_AT`], then sweep sideways, easing in over 2 s). Use it to lead
    /// a shot.
    pub fn targets_at(at: f32) -> [Target; 3] {
        let since = at - TARGETS_MOVE_AT;
        let off = if since <= 0.0 {
            0.0
        } else {
            Self::SWEEP * (since / 2.0).min(1.0) * (since * Self::SWEEP_RATE).sin()
        };
        Self::TARGET_X.map(|x| Target { x: x + off, half_width: Self::TARGET_HALF_WIDTH })
    }

    /// The targets right now.
    pub fn targets(&self) -> [Target; 3] {
        Self::targets_at(self.core.elapsed)
    }

    /// Points for a hit at launch speed `speed`: 1, plus 0 to 2 for how far `speed` is
    /// between `power_threshold` and `max_fire_speed`.
    pub fn hit_points(speed: f32, t: &Tunables) -> u32 {
        let span = (t.max_fire_speed - t.power_threshold).max(1e-3);
        1 + (((speed - t.power_threshold) / span).clamp(0.0, 1.0) * 2.0).round() as u32
    }

    fn advance(&mut self, dt: f32) {
        let Some(fe) = self.core.begin(dt) else { return };
        for e in &fe {
            // A ball that splits is one attempt: the first half to hit scores it.
            if let FieldEvent::BallExited { via: Exit::Lane { x, .. }, power, velocity, .. } = e {
                if *power && self.targets().iter().any(|t| t.contains(*x)) {
                    let pts = Self::hit_points(velocity.length(), self.core.sim.tunables());
                    self.core.win(pts);
                }
            }
        }
        self.core.settle();
        self.core.feed(dt, Self::DROP_SPEED, 0.45);
        self.core.end();
    }
}
drill_common!(FireDrill, DrillKind::Fire);

// ---------------------------------------------------------------------------------
// Snap
// ---------------------------------------------------------------------------------

/// Slow balls; fire each as hard as you dare. A fire scores [`fire_points`] of its
/// launch speed (0 to 10); a snap (widening faster than `Tunables::snap_rate` while
/// holding, or holding a ball for `hold_snap`, or stretching to `max_width`) costs
/// [`SNAP_PENALTY`] points, drops the ball and starts the snap cooldown. The fire's
/// points come from the widen rate alone (the hold-charge bonus is not counted). A
/// ball that is lost is a miss. Draw the meter from
/// [`SnapDrill::widen_rate`] against [`SnapDrill::snap_rate`].
pub struct SnapDrill {
    core: Core,
}

impl SnapDrill {
    /// Drop speed.
    pub const DROP_SPEED: f32 = 0.8;

    /// New drill with default tunables.
    pub fn new(seed: u64) -> Self {
        Self::with_tunables(seed, Tunables::default())
    }

    /// New drill with explicit tunables.
    pub fn with_tunables(seed: u64, tunables: Tunables) -> Self {
        SnapDrill { core: Core::new(duel_layout(), tunables, seed, 3) }
    }

    /// Current widen rate of the band in units/s (0 with no band).
    pub fn widen_rate(&self) -> f32 {
        self.core.sim.widen_rate()
    }

    /// The rate above which the band snaps.
    pub fn snap_rate(&self) -> f32 {
        self.core.sim.tunables().snap_rate
    }

    /// Seconds elapsed.
    pub fn elapsed(&self) -> f32 {
        self.core.elapsed
    }

    fn advance(&mut self, dt: f32) {
        let Some(fe) = self.core.begin(dt) else { return };
        for e in &fe {
            match e {
                // This drill is about the widen rate, so a fire is judged by the launch
                // speed that rate gave, without the hold-charge bonus on top.
                FieldEvent::Fired { widen_rate, .. } => {
                    let t = self.core.sim.tunables();
                    let speed = (t.fire_base + t.fire_per_rate * widen_rate.max(0.0)).min(t.max_fire_speed);
                    let pts = fire_points(speed, t);
                    self.core.win(pts);
                }
                // A snapped (any reason, ball or no ball) or dropped ball is a miss unless
                // a half of its family fires; the attempt settles when the last half is gone.
                FieldEvent::BandSnapped { .. } => self.core.penalty(SNAP_PENALTY),
                _ => {}
            }
        }
        self.core.settle();
        self.core.feed(dt, Self::DROP_SPEED, 0.45);
        self.core.end();
    }
}
drill_common!(SnapDrill, DrillKind::Snap);

// ---------------------------------------------------------------------------------
// Split
// ---------------------------------------------------------------------------------

/// Teaches overcharge and split. Balls drop one at a time; pinch your thumbs
/// together and hold (the band glows white once it is overcharged), then let the
/// ball hit the band: it splits in two. A split scores 1, however many times the
/// family splits; the halves are cleared when they have left the field. A ball
/// that is caught, bounced off a taut band or lost without splitting is a miss
/// (a caught ball is taken off the band shortly after, as in [`CatchDrill`]).
pub struct SplitDrill {
    core: Core,
    /// Seconds until a caught ball is removed.
    release_in: Option<f32>,
}

impl SplitDrill {
    /// Drop speed at the start.
    pub const SPEED_START: f32 = 0.9;
    /// Drop speed at the end.
    pub const SPEED_END: f32 = 2.2;
    /// Largest drop angle off vertical (radians): wide, so balls rebound off the walls.
    pub const MAX_ANGLE: f32 = 0.75;

    /// New drill with default tunables.
    pub fn new(seed: u64) -> Self {
        Self::with_tunables(seed, Tunables::default())
    }

    /// Speed of the next ball to drop, at the current time (it rises over the minute).
    pub fn drop_speed(&self) -> f32 {
        let f = (self.core.elapsed / DRILL_SECS).clamp(0.0, 1.0);
        Self::SPEED_START + (Self::SPEED_END - Self::SPEED_START) * f
    }

    /// New drill with explicit tunables.
    pub fn with_tunables(seed: u64, tunables: Tunables) -> Self {
        SplitDrill { core: Core::new(duel_layout(), tunables, seed, 5), release_in: None }
    }

    /// Seconds elapsed.
    pub fn elapsed(&self) -> f32 {
        self.core.elapsed
    }

    fn advance(&mut self, dt: f32) {
        let Some(fe) = self.core.begin(dt) else { return };
        for e in &fe {
            match e {
                // One ball, one point: a half that splits again, or the other half,
                // scores nothing more.
                FieldEvent::Split { .. } => self.core.win(1),
                FieldEvent::Caught { .. } => self.release_in = Some(CATCH_HOLD),
                _ => {}
            }
        }
        if !self.core.sim.balls().iter().any(|b| b.is_held()) {
            self.release_in = None;
        }
        self.core.settle();
        if let Some(left) = self.release_in {
            let left = left - dt;
            if left <= 0.0 {
                let ids: Vec<BallId> = self.core.sim.balls().iter().map(|b| b.id).collect();
                for id in ids {
                    self.core.sim.remove_ball(id);
                }
                self.release_in = None;
                self.core.settle();
            } else {
                self.release_in = Some(left);
            }
        }
        let speed = self.drop_speed();
        self.core.feed(dt, speed, Self::MAX_ANGLE);
        self.core.end();
    }
}
drill_common!(SplitDrill, DrillKind::Split);

// ---------------------------------------------------------------------------------
// Lanes
// ---------------------------------------------------------------------------------

/// Catch a ball and fire it out through the highlighted one of three lanes along
/// the top edge. Only a fired ball counts (a ball bounced off a taut band or
/// split does not), and only through the highlighted lane: a ball that leaves by
/// another lane, or is lost, is a miss. The highlight moves to another lane (seeded)
/// when the attempt is over, scored or not. The lanes are practice targets, not
/// opponents.
pub struct LanesDrill {
    core: Core,
    target: usize,
    /// The current ball has been fired (only a fired ball scores).
    fired: bool,
}

impl LanesDrill {
    /// How many lanes the top edge is split into.
    pub const LANES: usize = 3;
    /// Drop speed at the start.
    pub const SPEED_START: f32 = 0.9;
    /// Drop speed at the end.
    pub const SPEED_END: f32 = 2.2;
    /// Largest drop angle off vertical (radians): wide, so balls rebound off the walls.
    pub const MAX_ANGLE: f32 = 0.75;

    /// New drill with default tunables.
    pub fn new(seed: u64) -> Self {
        Self::with_tunables(seed, Tunables::default())
    }

    /// Speed of the next ball to drop, at the current time (it rises over the minute).
    pub fn drop_speed(&self) -> f32 {
        let f = (self.core.elapsed / DRILL_SECS).clamp(0.0, 1.0);
        Self::SPEED_START + (Self::SPEED_END - Self::SPEED_START) * f
    }

    /// New drill with explicit tunables.
    pub fn with_tunables(seed: u64, tunables: Tunables) -> Self {
        // Three lanes with practice slots 1..=3 (Duel mode; the drill layouts have no obstacles).
        let layout = FieldLayout::new(Mode::Duel, (1..=Self::LANES as u8).collect());
        let mut core = Core::new(layout, tunables, seed, 4);
        let target = core.rng.gen_range(0..Self::LANES);
        LanesDrill { core, target, fired: false }
    }

    /// The highlighted lane, `0..LANES` from the left.
    pub fn target(&self) -> usize {
        self.target
    }

    /// The x span of lane `index` on the top edge.
    pub fn lane_span(&self, index: usize) -> (f32, f32) {
        self.core.sim.layout().lane_span(index, self.core.sim.tunables().field_w)
    }

    /// Seconds elapsed.
    pub fn elapsed(&self) -> f32 {
        self.core.elapsed
    }

    fn next_target(&mut self) {
        let n = Self::LANES;
        self.target = (self.target + 1 + self.core.rng.gen_range(0..n - 1)) % n;
    }

    fn advance(&mut self, dt: f32) {
        let Some(fe) = self.core.begin(dt) else { return };
        let was_in_play = self.core.in_play;
        for e in &fe {
            match e {
                FieldEvent::Fired { .. } => self.fired = true,
                FieldEvent::BallExited { via: Exit::Lane { x, .. }, .. } => {
                    let lane = self.core.sim.layout().lane_at(*x, self.core.sim.tunables().field_w).map(|(i, _)| i);
                    if self.fired && lane == Some(self.target) {
                        self.core.win(1);
                    }
                }
                _ => {}
            }
        }
        self.core.settle();
        let speed = self.drop_speed();
        self.core.feed(dt, speed, Self::MAX_ANGLE);
        if was_in_play && !self.core.in_play {
            self.next_target();
        }
        if self.core.in_play && !was_in_play {
            self.fired = false;
        }
        self.core.end();
    }
}
drill_common!(LanesDrill, DrillKind::Lanes);

// ---------------------------------------------------------------------------------
// Handicap challenge
// ---------------------------------------------------------------------------------

/// Finds your handicap. Balls drop one at a time on a field that starts at a
/// handicap of 0.8 ([`HandicapDrill::START`] tenths). Every ball you return (it
/// bounces, is fired or splits, and leaves upfield through the top edge) is a
/// clean return, once per ball however many halves it splits into; a ball that is
/// lost is a miss. After [`HandicapDrill::RETURNS_PER_LEVEL`] clean returns in a
/// row at one level the handicap goes up 0.1 (the level has then been *held*); a
/// miss drops it 0.1 and starts the count again. The level stays within 0.5..=1.5.
/// After 90 s the result is the highest level held for three returns, at least 0.5
/// ([`HandicapDrill::result`]). The drill has no score or medals: [`Drill::score`]
/// counts clean returns, for the HUD.
///
/// The drop speed (1.9, wide angles) is tuned so the test pilots (seeds 1..=12)
/// spread out: perfect always reaches 1.5, a competent pilot 1.3 to 1.5, and a
/// slow, late-reacting one 0.5 to 1.1.
pub struct HandicapDrill {
    core: Core,
    level: u8,
    /// Clean returns at the current level since it last changed.
    returns: u32,
    /// The highest level at which three returns were completed.
    held: u8,
}

impl HandicapDrill {
    /// The starting handicap in tenths.
    pub const START: u8 = 8;
    /// Clean returns that take the level up one step.
    pub const RETURNS_PER_LEVEL: u32 = 3;
    /// Drop speed (true units: the handicap then scales how fast the ball moves).
    pub const DROP_SPEED: f32 = 1.9;
    /// Largest drop angle off vertical (radians): wide, so balls rebound off the walls.
    pub const MAX_ANGLE: f32 = 0.75;

    /// New drill with default tunables.
    pub fn new(seed: u64) -> Self {
        Self::with_tunables(seed, Tunables::default())
    }

    /// New drill with explicit tunables.
    pub fn with_tunables(seed: u64, tunables: Tunables) -> Self {
        let mut core = Core::new(duel_layout(), tunables, seed, 6);
        core.secs = HANDICAP_SECS;
        core.sim.set_handicap(Self::START);
        HandicapDrill { core, level: Self::START, returns: 0, held: HANDICAP_MIN }
    }

    /// The field's handicap right now, in tenths.
    pub fn level(&self) -> u8 {
        self.level
    }

    /// Clean returns made at this level so far (0..3).
    pub fn returns_at_level(&self) -> u32 {
        self.returns
    }

    /// The result so far: the highest level held for three returns, never below 0.5.
    pub fn result(&self) -> u8 {
        self.held.max(HANDICAP_MIN)
    }

    /// Seconds elapsed.
    pub fn elapsed(&self) -> f32 {
        self.core.elapsed
    }

    fn set_level(&mut self, tenths: u8) {
        self.level = clamp_handicap(tenths);
        self.core.sim.set_handicap(self.level);
        self.returns = 0;
        self.core.events.push(DrillEvent::Level { tenths: self.level });
    }

    fn advance(&mut self, dt: f32) {
        let Some(fe) = self.core.begin(dt) else { return };
        for e in &fe {
            if let FieldEvent::BallExited { via: Exit::Lane { .. }, .. } = e {
                // A clean return, once per ball (a split ball's second half is not another).
                let before = self.core.score;
                self.core.win(1);
                if self.core.score > before {
                    self.returns += 1;
                    if self.returns >= Self::RETURNS_PER_LEVEL {
                        self.held = self.held.max(self.level);
                        self.set_level(self.level.saturating_add(1));
                    }
                }
            }
        }
        let missed = self.core.events.len();
        self.core.settle();
        // A miss (settled, or timed out in `feed` below) steps the level down.
        let miss_now = self.core.events[missed..].contains(&DrillEvent::Miss);
        if miss_now {
            self.set_level(self.level.saturating_sub(1));
        }
        let missed = self.core.events.len();
        self.core.feed(dt, Self::DROP_SPEED, Self::MAX_ANGLE);
        if self.core.events[missed..].contains(&DrillEvent::Miss) {
            self.set_level(self.level.saturating_sub(1));
        }
        self.core.end();
    }
}
drill_common!(HandicapDrill, DrillKind::Handicap);
