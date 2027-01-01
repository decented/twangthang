//! One Academy lesson being played: the real field (`FieldSim`, the player's own
//! rules), the ball feed, the challenge detector ([`Judge`], a pure function of what
//! was seen), the kind hints for wrong tries, and the ease-off. No drawing and no
//! egui: the screen wraps it, and so do the tests (with a scripted pilot).

use super::academy::{Feed, Format, Kind, Lesson, Top};
use super::academy_pilot::AcademyPilot;
use std::collections::HashMap;
use twang_core::{BallId, BandState, Exit, FieldEvent, FieldExtras, FieldLayout, FieldSim, Mode, Planet, Slot, SnapReason, Tunables, Vec2};
use twang_session::IncomingWarning;

/// The player at the end of an open top edge.
pub const OTHER: Slot = 1;
/// The practice players of the lane lessons (slots 1, 2, 3).
pub const NAMES: [&str; 3] = ["Nova", "Orbit", "Pixel"];
/// Stand-in ghosts (slots 2 and 3 drop the bumpers of lesson 27, slot 2 is lesson 32's ghost).
pub const GHOST: Slot = 2;

/// A served ball is aimed this far from the band's midpoint (limit: 0.25).
const AIM_OFFSET: f32 = 0.18;
/// Pause before a ball is served, and before one is served again after a miss.
const FEED_SECS: f32 = 0.8;
const RETRY_SECS: f32 = 1.2;
/// The incoming-ball warning before a ball enters.
const WARN_SECS: f32 = 1.3;
/// A hint stays up this long.
const HINT_SECS: f32 = 2.6;
/// Wrong tries in a row before the ghost shows the move again, and before the lesson eases off.
const REPLAY_AFTER: u8 = 2;
const EASE_AFTER: u8 = 3;
/// The most the lesson eases off.
pub const MAX_EASE: u8 = 3;
/// Seconds a held ball is kept in lessons that don't fire it, before it is let go.
const REMOVE_CATCH_AFTER: f32 = 0.8;
const REMOVE_SINK_AFTER: f32 = 0.9;
/// Lesson 30: seconds before the practice player goes out, and the warning before the lanes change.
const OUT_AT: f32 = 2.0;
const OUT_WARN: f32 = 1.2;
/// Where the stand-in ghost drops its bumper (the Wells and bumpers lesson has one).
const BUMPERS_L27: [Vec2; 1] = [Vec2::new(0.27, 1.3)];
/// Seconds the demo copy runs ahead of the player's own feed.
pub const LAG_SECS: f32 = 1.5;
/// The ceiling rises from 1.0 to 2.0 over this long; the demo fades over the first part of it.
pub const RISE_SECS: f32 = 0.8;
pub const FADE_SECS: f32 = 0.6;
/// The pause between the split-phase success and the rise, to see the result.
const RISE_PAUSE: f32 = 0.3;
/// A ball is served this soon after the rise begins (it falls from the rising roof).
const RISE_SERVE: f32 = 0.1;
/// The "Nice!" beat before the next lesson.
pub const BEAT_SECS: f32 = 1.0;
/// Wrong tries (misses included) the split phase takes before the lesson moves on to the solo phase.
const SPLIT_TRIES: u8 = 4;
/// Two thumbs must be down this long before the first ball of a lesson with a `pre` line.
const GO_DOWN: f32 = 0.3;
/// Rally misses before one fewer in a row will do.
const RALLY_EASE_MISSES: u8 = 3;
/// The ceiling of the split phase, and the field's own top.
pub const SPLIT_CEILING: f32 = 1.0;
const GHOST_SPOTS: [Vec2; 3] = [Vec2::new(0.3, 1.1), Vec2::new(0.7, 1.0), Vec2::new(0.5, 1.2)];
/// A stuck ball is cleared after this long.
const STUCK_SECS: f32 = 30.0;
/// Degrees a well must turn a shot for it to count as a curve.
const CURVE_DEG: f32 = 10.0;
/// How far ahead (seconds) the pilot aims at a moving ring.
const RING_LEAD: f64 = 0.9;
/// Raindrops (Climb survive) aim within this of the middle of the field.
const RAIN_X: (f32, f32) = (0.14, 0.86);

/// Why a try did not count, or what to say. Text is in [`Hint::text`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hint {
    Retry,
    SpreadMore,
    TooClose,
    WasBounce,
    CatchFirst,
    TooWide,
    NotFastEnough,
    SlowBall,
    PushUp,
    TiltMore,
    Sank,
    StartLow,
    PullFaster,
    HoldLonger,
    TooFast,
    LetGoSooner,
    NotSoWide,
    PullHarder,
    WiderBand,
    SnapFirst,
    BringInSoon,
    PinchHold,
    PinchFirst,
    AimPair,
    Bend,
    BumperFirst,
    AimHole,
    WrongLane { got: Slot, want: Slot },
    BumperGone,
    Easier,
    CurveIt,
    WallFirst,
}

impl Hint {
    /// The words, kindly. `name` gives a practice player's name.
    pub fn text(&self, name: &dyn Fn(Slot) -> String) -> String {
        match *self {
            Hint::Retry => "Try again".into(),
            Hint::SpreadMore => "Spread your thumbs apart a little.".into(),
            Hint::TooClose => "Too close. Keep your thumbs apart.".into(),
            Hint::WasBounce => "That was a bounce. Bring your thumbs closer together to catch.".into(),
            Hint::CatchFirst => "That was a bounce. Catch the ball first, then pull your thumbs apart.".into(),
            Hint::TooWide => "Too wide. Bring your thumbs a bit closer.".into(),
            Hint::NotFastEnough => "Not fast enough. A shorter band hits harder.".into(),
            Hint::SlowBall => "That ball was slow. Wait for a faster one.".into(),
            Hint::PushUp => "Push up as it hits.".into(),
            Hint::TiltMore => "Tilt more".into(),
            Hint::Sank => "It sank! Lift your thumbs to keep the band up.".into(),
            Hint::StartLow => "Catch it with the band low, in the lower part.".into(),
            Hint::PullFaster => "Pull apart faster.".into(),
            Hint::HoldLonger => "Hold a little longer. Let it glow.".into(),
            Hint::TooFast => "Too fast! Ease off a little.".into(),
            Hint::LetGoSooner => "Let go sooner.".into(),
            Hint::NotSoWide => "Not so wide.".into(),
            Hint::PullHarder => "Pull faster, but stop before the red sparks.".into(),
            Hint::WiderBand => "Wider! Stretch the band, but not all the way.".into(),
            Hint::SnapFirst => "First snap it: pull your thumbs wide apart.".into(),
            Hint::BringInSoon => "Bring your thumbs in as soon as it snaps.".into(),
            Hint::PinchHold => "Pinch your thumbs together, and hold.".into(),
            Hint::PinchFirst => "Pinch first, then hit.".into(),
            Hint::AimPair => "Tilt to send both halves to the lit side.".into(),
            Hint::Bend => "Aim so your shot passes close to the well.".into(),
            Hint::BumperFirst => "Bounce it off a rock first.".into(),
            Hint::AimHole => "Aim into the hole.".into(),
            Hint::WrongLane { got, want } => format!("That went to {}. Aim for {}.", name(got), name(want)),
            Hint::BumperGone => "The rock isn't there. Wait for the ghost's next one.".into(),
            Hint::Easier => "Let's make it a little easier.".into(),
            Hint::WallFirst => "Bounce it off a side wall first.".into(),
            Hint::CurveIt => "Bend it round the well, or bank it off a rock, first.".into(),
        }
    }
}

/// What touched a ball last (what a ball that leaves was sent by).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Touch {
    None,
    Bounce { width: f32, swing: f32, speed_in: f32 },
    Fire,
    Split,
}

/// What is remembered about a ball since its last touch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Memo {
    pub touch: Touch,
    /// A well bent its path since that touch.
    pub bent: bool,
    /// The ball's velocity as it came into the well's reach (for how much it was bent).
    pub enter: Option<Vec2>,
    /// A bumper hit it since that touch.
    pub bumped: bool,
    /// It came off a side wall since that touch (open tops only).
    pub walled: bool,
}

impl Memo {
    pub const NONE: Memo = Memo { touch: Touch::None, bent: false, enter: None, bumped: false, walled: false };

    fn is_band_touch(&self) -> bool {
        !matches!(self.touch, Touch::None)
    }
}

/// What the detector sees: events turned into plain facts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Seen {
    /// Once a frame.
    Tick { dt: f32, thumbs: usize, mid: Option<Vec2>, state: BandState, gap: f32 },
    Bounce { width: f32, swing: f32, speed_in: f32, bumper_live: bool },
    Caught { band_y: f32, bumper_live: bool },
    /// A low catch has been held long enough without sinking.
    HeldOk,
    Fired { power: bool, speed: f32, rate: f32, charge: f32 },
    /// Out of the top (`lane` = whose lane).
    Exited { id: BallId, lane: Slot, x: f32, speed: f32, vel: Vec2, memo: Memo },
    /// Into the dimension hole.
    Sunk,
    Snapped { reason: SnapReason },
    Overcharged,
    Split { parent: BallId, child: BallId },
    Fused,
    /// A ball crossed the goal line; `held` = it was riding the band.
    Lost { id: BallId, held: bool },
    /// A ball went through target ring `id` (Climb challenges).
    Ring { id: u8, memo: Memo, vel: Vec2 },
}

/// What the detector decided.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Verdict {
    /// One more toward the goal.
    pub counted: bool,
    /// A wrong try, with why.
    pub wrong: Option<Hint>,
    /// A friendly nudge that is not a wrong try.
    pub note: Option<Hint>,
    /// The run of successes was reset.
    pub reset: bool,
    /// Said with the "Nice!".
    pub cheer: Option<&'static str>,
}

impl Verdict {
    fn count() -> Verdict {
        Verdict { counted: true, ..Verdict::default() }
    }
    fn wrong(h: Hint) -> Verdict {
        Verdict { wrong: Some(h), ..Verdict::default() }
    }
    fn note(h: Hint) -> Verdict {
        Verdict { note: Some(h), ..Verdict::default() }
    }
    fn reset(h: Hint) -> Verdict {
        Verdict { wrong: Some(h), reset: true, ..Verdict::default() }
    }
}

fn snap_hint(reason: SnapReason) -> Hint {
    match reason {
        SnapReason::Rate => Hint::TooFast,
        SnapReason::Held => Hint::LetGoSooner,
        SnapReason::Stretched => Hint::NotSoWide,
    }
}

/// Is `x` in lit segment `lit` of `n` equal ones?
pub fn in_segment(x: f32, lit: usize, n: usize) -> bool {
    let n = n.max(1);
    let i = ((x * n as f32).floor().max(0.0) as usize).min(n - 1);
    i == lit
}

/// The challenge detector of one lesson: counts what only the taught skill can do.
/// Pure: it sees [`Seen`] facts and answers a [`Verdict`]; it never touches a field.
#[derive(Clone, Debug)]
pub struct Judge {
    lesson: Lesson,
    tun: Tunables,
    ease: u8,
    /// Progress toward the goal.
    pub count: u8,
    acc: f32,
    last_mid: Option<Vec2>,
    /// The lit segment (index) of the aim lessons.
    pub lit: usize,
    lit_n: usize,
    lit_seq: usize,
    /// Lesson 21: waiting for the snap (0) or racing the clock (1), and the clock.
    pub stage: u8,
    timer: f32,
    armed: bool,
    pair: Option<(BallId, BallId, [Option<f32>; 2])>,
    /// Lessons 29 and 30: the lane to send to.
    pub target: Slot,
    /// Lesson 30: the lanes have changed.
    pub armed_lanes: bool,
    /// Climb targets: the rings already sent a ball through (bit per ring id).
    pub rings_hit: u32,
    /// Climb precision: how much wider (share of a segment, each side) the lit segment is accepted.
    pub lit_margin: f32,
}

impl Judge {
    pub fn new(lesson: Lesson, ease: u8, tun: Tunables) -> Judge {
        let lit_n = match lesson.setup.top {
            Top::Thirds | Top::WallThirds => 3,
            Top::Halves => 2,
            Top::Segments(n) => n.max(1) as usize,
            _ => 1,
        };
        let lit = match lesson.setup.top {
            Top::Thirds => 0,
            Top::Halves => 1,
            _ => 0,
        };
        Judge {
            lesson,
            tun,
            ease,
            count: 0,
            acc: 0.0,
            last_mid: None,
            lit,
            lit_n,
            lit_seq: 0,
            stage: 0,
            timer: 0.0,
            armed: false,
            pair: None,
            target: 3,
            armed_lanes: false,
            rings_hit: 0,
            lit_margin: 0.0,
        }
    }

    /// How many equal segments the top edge is divided into for the aim lessons (1 = not at all).
    pub fn lit_n(&self) -> usize {
        self.lit_n
    }

    /// Thresholds ease off 7% a step.
    pub fn relax(&self) -> f32 {
        1.0 - 0.07 * self.ease as f32
    }

    /// A low catch is being held (lesson 13).
    pub fn armed(&self) -> bool {
        self.armed
    }

    /// Seconds left on lesson 21's clock (0 when it isn't running).
    pub fn clock(&self) -> f32 {
        if self.stage == 1 {
            self.timer.max(0.0)
        } else {
            0.0
        }
    }

    /// The widest a bounce may be in lesson 9.
    pub fn max_width(&self) -> f32 {
        self.lesson.thr2 + 0.02 * self.ease as f32
    }

    /// Is `x` in the lit segment, allowing the margin?
    fn in_lit(&self, x: f32) -> bool {
        if self.lit_margin <= 0.0 {
            return in_segment(x, self.lit, self.lit_n);
        }
        let w = 1.0 / self.lit_n.max(1) as f32;
        let (lo, hi) = (self.lit as f32 * w, (self.lit as f32 + 1.0) * w);
        x >= lo - self.lit_margin * w && x <= hi + self.lit_margin * w
    }

    fn next_lit(&mut self) {
        self.lit_seq += 1;
        self.lit = match self.lit_n {
            // The Aim lesson alternates left and right.
            3 if self.lesson.setup.top == Top::WallThirds => [0, 2][self.lit_seq % 2],
            3 => [0, 2, 1][self.lit_seq % 3],
            2 => (self.lit_seq + 1) % 2,
            // Odd n: step by more than half the edge, so the lit segment jumps about.
            n if n > 3 => (self.lit + n.div_ceil(2)) % n,
            _ => 0,
        };
    }

    fn counted(&mut self) -> Verdict {
        self.count = self.count.saturating_add(1);
        Verdict::count()
    }

    /// Reset the run (and say why).
    fn reset(&mut self, h: Hint) -> Verdict {
        self.count = 0;
        Verdict::reset(h)
    }

    /// Feed one fact; get the verdict.
    pub fn observe(&mut self, s: &Seen) -> Verdict {
        let l = self.lesson;
        let k = self.relax();
        match (l.kind, s) {
            // 1: two thumbs down
            (Kind::Thumbs, Seen::Tick { dt, thumbs, .. }) => {
                self.acc = if *thumbs >= 2 { self.acc + dt } else { 0.0 };
                if self.acc >= 0.25 {
                    return self.counted();
                }
            }
            // 2: slide the band
            (Kind::Slide, Seen::Tick { mid, .. }) => {
                if let (Some(m), Some(p)) = (mid, self.last_mid) {
                    self.acc += (*m - p).length();
                }
                self.last_mid = *mid;
                if self.acc >= 0.2 {
                    return self.counted();
                }
            }
            (Kind::Bounce | Kind::StopArrival, Seen::Bounce { .. }) => return self.counted(),
            (Kind::OutTop, Seen::Exited { .. }) => return Verdict { cheer: Some("It went to the other player!"), ..self.counted() },
            // 8: fast balls
            (Kind::FastBounce, Seen::Bounce { speed_in, .. }) => {
                return if *speed_in >= l.thr * k { self.counted() } else { Verdict::note(Hint::SlowBall) };
            }
            // 9: a short, taut band sends a fast shot out of the top
            (Kind::Narrow, Seen::Bounce { width, .. }) => {
                if *width > self.max_width() {
                    return Verdict::wrong(Hint::TooWide);
                }
            }
            (Kind::Narrow, Seen::Exited { speed, memo, .. }) => {
                if let Touch::Bounce { width, .. } = memo.touch {
                    if width <= self.max_width() {
                        return if *speed >= l.thr * k { self.counted() } else { Verdict::wrong(Hint::NotFastEnough) };
                    }
                }
            }
            // 10: swing
            (Kind::Swing, Seen::Bounce { swing, .. }) => {
                return if *swing >= l.thr * k { self.counted() } else { Verdict::wrong(Hint::PushUp) };
            }
            // 11 and 16: through the lit segment
            (Kind::TiltOut, Seen::Exited { x, memo, .. }) => {
                if matches!(memo.touch, Touch::Bounce { .. }) {
                    return if self.in_lit(*x) {
                        let v = self.counted();
                        self.next_lit();
                        v
                    } else {
                        Verdict::wrong(Hint::TiltMore)
                    };
                }
            }
            (Kind::FireLit, Seen::Exited { x, memo, .. }) => match memo.touch {
                Touch::Fire => {
                    return if self.in_lit(*x) {
                        let v = self.counted();
                        self.next_lit();
                        v
                    } else {
                        Verdict::wrong(Hint::TiltMore)
                    };
                }
                Touch::Bounce { .. } => return Verdict::wrong(Hint::CatchFirst),
                _ => {}
            },
            // 12: catch
            (Kind::Catch, Seen::Caught { .. }) => return self.counted(),
            (Kind::Catch, Seen::Bounce { .. }) => return Verdict::wrong(Hint::WasBounce),
            // 13: catch low, and keep it up
            (Kind::SaveSink, Seen::Caught { band_y, .. }) => {
                if *band_y <= l.thr {
                    self.armed = true;
                } else {
                    self.armed = false;
                    return Verdict::note(Hint::StartLow);
                }
            }
            (Kind::SaveSink, Seen::HeldOk) => {
                if self.armed {
                    self.armed = false;
                    return self.counted();
                }
            }
            (Kind::SaveSink, Seen::Lost { held: true, .. }) => {
                self.armed = false;
                return Verdict::wrong(Hint::Sank);
            }
            (Kind::SaveSink, Seen::Bounce { .. }) => return Verdict::wrong(Hint::WasBounce),
            // 14: catch and fire out of the top
            (Kind::FireOut, Seen::Exited { memo, .. }) => match memo.touch {
                Touch::Fire => return self.counted(),
                Touch::Bounce { .. } => return Verdict::wrong(Hint::CatchFirst),
                _ => {}
            },
            // 15: a power shot
            (Kind::Power, Seen::Fired { power, speed, .. }) => {
                return if *power || *speed >= l.thr * k { self.counted() } else { Verdict::wrong(Hint::PullFaster) };
            }
            // 17 and 19: a charged shot
            (Kind::Charged, Seen::Fired { charge, .. }) => {
                return if *charge >= l.thr * k { self.counted() } else { Verdict::wrong(Hint::HoldLonger) };
            }
            // 18: strong pulls in a row
            (Kind::StrongPulls, Seen::Fired { rate, .. }) => {
                return if *rate >= l.thr * self.tun.snap_rate * k { self.counted() } else { Verdict::note(Hint::PullHarder) };
            }
            // 20: wide bounces
            (Kind::WideBounce, Seen::Bounce { width, .. }) => {
                return if *width >= l.thr * self.tun.max_width * k { self.counted() } else { Verdict::note(Hint::WiderBand) };
            }
            // 21: snap, then re-form and bounce in time
            (Kind::AfterSnap, Seen::Snapped { .. }) => {
                if self.stage == 0 {
                    self.stage = 1;
                    self.timer = l.thr + 0.4 * self.ease as f32;
                }
            }
            (Kind::AfterSnap, Seen::Tick { dt, .. }) => {
                if self.stage == 1 {
                    self.timer -= dt;
                    if self.timer <= 0.0 {
                        self.stage = 0;
                        return Verdict::wrong(Hint::BringInSoon);
                    }
                }
            }
            (Kind::AfterSnap, Seen::Bounce { .. }) => {
                if self.stage == 1 {
                    self.stage = 0;
                    return self.counted();
                }
                return Verdict::note(Hint::SnapFirst);
            }
            // 22: overcharge
            (Kind::Energise, Seen::Overcharged) => return self.counted(),
            (Kind::Energise, Seen::Tick { dt, thumbs, state, gap, .. }) => {
                let wide = *thumbs >= 2 && *state != BandState::Overcharged && *gap > self.tun.overcharge_gap;
                self.acc = if wide { self.acc + dt } else { 0.0 };
                self.timer = (self.timer - dt).max(0.0);
                if self.acc >= 2.5 && self.timer <= 0.0 {
                    self.acc = 0.0;
                    self.timer = 3.0;
                    return Verdict::note(Hint::PinchHold);
                }
            }
            // 23: split
            (Kind::Split, Seen::Split { .. }) => return self.counted(),
            (Kind::Split, Seen::Bounce { .. } | Seen::Caught { .. }) => return Verdict::wrong(Hint::PinchFirst),
            // 24: both halves out of the top, on the lit side
            (Kind::SplitSide, Seen::Split { parent, child }) => self.pair = Some((*parent, *child, [None, None])),
            (Kind::SplitSide, Seen::Fused) => self.pair = None,
            (Kind::SplitSide, Seen::Bounce { .. } | Seen::Caught { .. }) => return Verdict::wrong(Hint::PinchFirst),
            (Kind::SplitSide, Seen::Exited { id, x, .. }) => {
                if let Some((a, b, xs)) = self.pair.as_mut() {
                    if *id == *a {
                        xs[0] = Some(*x);
                    } else if *id == *b {
                        xs[1] = Some(*x);
                    }
                    if let [Some(x0), Some(x1)] = *xs {
                        self.pair = None;
                        let mean = 0.5 * (x0 + x1);
                        return if in_segment(mean, self.lit, 2) {
                            let v = self.counted();
                            self.next_lit();
                            v
                        } else {
                            Verdict::wrong(Hint::AimPair)
                        };
                    }
                }
            }
            (Kind::SplitSide, Seen::Lost { .. }) => {
                if self.pair.take().is_some() {
                    return Verdict::wrong(Hint::AimPair);
                }
            }
            // 26 and 27: bent by the well, banked off a bumper
            (Kind::Wells, Seen::Exited { memo, vel, .. }) if memo.is_band_touch() => {
                let turned = memo.enter.map_or(0.0, |e| e.angle_to(*vel).abs().to_degrees());
                return if memo.bent && turned >= l.thr * k { self.counted() } else { Verdict::wrong(Hint::Bend) };
            }
            // Wells and bumpers: either one counts.
            (Kind::Field, Seen::Exited { memo, vel, .. }) if memo.is_band_touch() => {
                let turned = memo.enter.map_or(0.0, |e| e.angle_to(*vel).abs().to_degrees());
                return if memo.bumped || (memo.bent && turned >= l.thr * k) { self.counted() } else { Verdict::wrong(Hint::CurveIt) };
            }
            (Kind::Bumpers, Seen::Exited { memo, .. }) if memo.is_band_touch() => {
                return if memo.bumped { self.counted() } else { Verdict::wrong(Hint::BumperFirst) };
            }
            // 28: into the hole
            (Kind::Hole, Seen::Sunk) => return Verdict { cheer: Some("Sent to everyone!"), ..self.counted() },
            (Kind::Hole, Seen::Exited { .. }) => return Verdict::wrong(Hint::AimHole),
            // 29 and 30: the named lane
            (Kind::LaneTarget | Kind::LanesChange, Seen::Exited { lane, memo, .. }) if memo.is_band_touch() => {
                if Kind::LanesChange == l.kind && !self.armed_lanes {
                    return Verdict::default();
                }
                return if *lane == self.target { self.counted() } else { Verdict::wrong(Hint::WrongLane { got: *lane, want: self.target }) };
            }
            // 31: stop arrivals
            (Kind::Arrivals, Seen::Bounce { .. } | Seen::Caught { .. }) => return self.counted(),
            // Climb: rings, rallies, survival, curves
            // Only a ball you sent counts: one that falls in from the top and happens to cross a ring does not.
            (Kind::Targets, Seen::Ring { id, memo, .. }) if memo.is_band_touch() => {
                let bit = 1u32 << (*id as u32 % 32);
                if self.rings_hit & bit == 0 {
                    self.rings_hit |= bit;
                    return self.counted();
                }
            }
            (Kind::Rally, Seen::Bounce { .. }) => return self.counted(),
            (Kind::Rally, Seen::Lost { .. }) => self.count = 0,
            (Kind::Survive, Seen::Tick { dt, .. }) => {
                self.acc += dt;
                while self.acc >= 1.0 {
                    self.acc -= 1.0;
                    self.count = self.count.saturating_add(1);
                }
            }
            (Kind::Curve, Seen::Ring { memo, vel, .. }) if memo.is_band_touch() => {
                // A well must have turned the shot (a pass at a distance is not a curve); hitting a rock counts as it is, whether the ball came back off it or broke through.
                let turned = memo.enter.map_or(0.0, |e| e.angle_to(*vel).abs().to_degrees());
                return if memo.bumped || (memo.bent && turned >= CURVE_DEG) { self.counted() } else { Verdict::wrong(Hint::CurveIt) };
            }
            (Kind::BankWall, Seen::Ring { memo, .. }) if memo.is_band_touch() => {
                return if memo.walled { self.counted() } else { Verdict::wrong(Hint::WallFirst) };
            }
            // The rings are below the bumper: crossing one on the way up is no try at all.
            (Kind::BankBumper, Seen::Ring { memo, .. }) if memo.is_band_touch() && memo.bumped => return self.counted(),
            // A shot that went out without touching what it should bank off: say so, no slip.
            (Kind::BankWall, Seen::Exited { memo, .. }) if memo.is_band_touch() && !memo.walled => return Verdict::note(Hint::WallFirst),
            (Kind::BankBumper, Seen::Exited { memo, .. }) if memo.is_band_touch() && !memo.bumped => return Verdict::note(Hint::BumperFirst),
            // 32: stop or bounce while the ghost's bumper is there
            (Kind::GhostBumper, Seen::Bounce { bumper_live, .. } | Seen::Caught { bumper_live, .. }) => {
                return if *bumper_live { self.counted() } else { Verdict::note(Hint::BumperGone) };
            }
            _ => {}
        }
        // Snaps, in every lesson that runs a streak or fires.
        if let Seen::Snapped { reason } = s {
            match l.kind {
                Kind::StrongPulls | Kind::Charged | Kind::WideBounce => return self.reset(snap_hint(*reason)),
                Kind::Power | Kind::FireOut | Kind::FireLit => return Verdict::wrong(snap_hint(*reason)),
                _ => {}
            }
        }
        Verdict::default()
    }
}

/// The ball an event is about, if it is about one.
fn event_ball(ev: &FieldEvent) -> Option<BallId> {
    match ev {
        FieldEvent::BandBounce { id, .. }
        | FieldEvent::Caught { id, .. }
        | FieldEvent::Fired { id, .. }
        | FieldEvent::WallBounce { id, .. }
        | FieldEvent::GoalConceded { id, .. }
        | FieldEvent::BallExited { id, .. }
        | FieldEvent::Dropped { id }
        | FieldEvent::WellBend { id }
        | FieldEvent::PlanetBend { id }
        | FieldEvent::BumperHit { id, .. }
        | FieldEvent::StaticBumperHit { id, .. } => Some(*id),
        FieldEvent::Split { parent, .. } => Some(*parent),
        _ => None,
    }
}

/// Where on a circle (`centre`, `reach`) a ball from `from` must strike to be reflected to `to`:
/// the point where the two make the same angle with the circle's normal.
fn bank_point(from: Vec2, to: Vec2, centre: Vec2, reach: f32) -> Vec2 {
    let at = |a: f32| centre + Vec2::new(a.cos(), a.sin()) * reach;
    let start = (from - centre).to_angle();
    // The short way round from facing `from` to facing `to`.
    let span = (from - centre).angle_to(to - centre);
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..24 {
        let mid = 0.5 * (lo + hi);
        let (p, n) = (at(start + span * mid), Vec2::from_angle(start + span * mid));
        let off = |q: Vec2| (q - p).angle_to(n).abs();
        if off(from) < off(to) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    at(start + span * 0.5 * (lo + hi))
}

/// An incoming-ball warning that is running, and the ball it announces.
#[derive(Clone, Copy, Debug)]
pub struct Warn {
    pub id: BallId,
    pub x: f32,
    pub vel: Vec2,
    pub t: f32,
    pub from: Option<Slot>,
    pub power: bool,
}

/// What one [`LessonRun::step`] did.
#[derive(Debug, Default)]
pub struct RunOut {
    pub events: Vec<FieldEvent>,
    /// The challenge moved on this frame.
    pub counted: bool,
    /// A wrong try (with its hint on show).
    pub wrong: bool,
    /// A ball got past.
    pub missed: bool,
    /// The ghost should show the move again (two wrong tries in a row).
    pub replay_demo: bool,
    /// The lesson eased off.
    pub eased: bool,
    pub cheer: Option<&'static str>,
}

/// How a run differs from a plain Academy lesson (Climb challenges).
#[derive(Clone, Debug)]
pub struct RunOpts {
    /// Level fixtures: static bumpers, target rings, fixed wells.
    pub extras: FieldExtras,
    /// Never ease off after wrong tries (a challenge is a test; the Climb eases by tier instead).
    pub no_ease: bool,
    /// Multiplier on the ball feed's speed.
    pub speed_scale: f32,
    /// Rally: the ball leaves each bounce `1 + this x (bounces so far)` times as fast, up to `rally_cap`.
    pub rally_gain: f32,
    /// Rally: the fastest a rally ball gets.
    pub rally_cap: f32,
    /// Survive: multiplier on the gap between raindrops.
    pub gap_scale: f32,
    /// This run is the demo copy of an Academy lesson (it shows, it is never judged for the lesson).
    pub is_demo: bool,
}

impl Default for RunOpts {
    fn default() -> RunOpts {
        RunOpts { extras: FieldExtras::default(), no_ease: false, speed_scale: 1.0, rally_gain: 0.0, rally_cap: 2.0, gap_scale: 1.0, is_demo: false }
    }
}

/// Where a lesson is in its rhythm: watch, then do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// The demo copy above, the player's ceiling at 1.0.
    Split,
    /// The demo fades out and the player's ceiling rises (see [`LessonRun::rise`]).
    Rising,
    /// The player alone (the ceiling is the field's full height).
    Solo,
    /// The demo only, full height; the lesson has no challenge and ends after one loop.
    Watch,
    /// The demo full screen, one loop; then the player's own full-height field ([`Phase::Solo`]).
    WatchFirst,
}

/// The demo copy: the same lesson played by the scripted pilot.
struct Demo {
    run: Box<LessonRun>,
    pilot: AcademyPilot,
    /// Seconds the demo has run (counted from the first ball's go).
    t: f32,
    round: usize,
    thumbs: Vec<Vec2>,
    events: Vec<FieldEvent>,
}

impl Demo {
    fn new(lesson: Lesson, round: usize) -> Demo {
        let skills = lesson.demo_rounds();
        let skill = skills[round.min(skills.len() - 1)];
        // The demo never finishes: it keeps serving and showing.
        let l = Lesson { goal: 255, ..lesson };
        let opts = RunOpts { no_ease: true, is_demo: true, ..RunOpts::default() };
        let mut run = Box::new(LessonRun::with_opts(l, 0, opts));
        run.set_feed(false);
        Demo { run, pilot: AcademyPilot::new(skill), t: 0.0, round, thumbs: Vec::new(), events: Vec::new() }
    }
}

/// A lesson on a field.
pub struct LessonRun {
    pub lesson: Lesson,
    ease: u8,
    feed_on: bool,
    sim: FieldSim,
    pub judge: Judge,
    pub t: f32,
    next_id: u32,
    serve_in: Option<f32>,
    warn: Option<Warn>,
    flip: bool,
    served: u32,
    memo: HashMap<BallId, Memo>,
    hold_id: Option<BallId>,
    held_t: f32,
    ok_sent: bool,
    fails: u8,
    wrong_streak: u8,
    hint: Option<(Hint, f32)>,
    cheer: Option<(&'static str, f32)>,
    /// Where the last ball was lost (x), for the screen's puff.
    pub miss_x: Option<f32>,
    last_x: f32,
    arrival_ix: usize,
    lanes_t: f32,
    /// Lesson 30: the player who is about to go out, and how far the warning has run (0..1).
    pub going_out: Option<(Slot, f32)>,
    ghost_cd: f32,
    ghost_n: usize,
    snap_serve: bool,
    ball_age: f32,
    /// The challenge is met (`passed`).
    pub finished: bool,
    /// This frame's aim target.
    last_x_exit: f32,
    opts: RunOpts,
    /// Seconds to the next raindrop (Feed::Rain).
    rain_in: f32,
    rng: u64,
    phase: Phase,
    demo: Option<Box<Demo>>,
    /// The first ball may be served (a lesson with a `pre` line waits for two thumbs down).
    go: bool,
    down_t: f32,
    /// Seconds the player's feed still waits after `go`: the demo runs this far ahead.
    lag_left: f32,
    /// Seconds into the rise of the ceiling.
    rise_t: f32,
    /// The split-phase success is in, and the rise starts in this many seconds.
    rise_in: Option<f32>,
    /// Balls that already did their part (a success in the split phase): nothing they do is judged.
    spent: Vec<BallId>,
    /// Seconds since the lesson was passed.
    beat_t: f32,
    /// Rally misses so far (three in a row will do after a few).
    rally_misses: u8,
    /// Wrong tries in the split phase.
    split_tries: u8,
}

impl LessonRun {
    /// A lesson on a fresh field.
    pub fn new(lesson: Lesson, ease: u8) -> LessonRun {
        Self::with_opts(lesson, ease, RunOpts::default())
    }

    /// As [`LessonRun::new`], with a Climb challenge's differences.
    pub fn with_opts(lesson: Lesson, ease: u8, mut opts: RunOpts) -> LessonRun {
        let split = lesson.format == Format::Split;
        let phase = if opts.is_demo {
            Phase::Solo
        } else {
            match lesson.format {
                Format::Solo => Phase::Solo,
                Format::Split => Phase::Split,
                Format::WatchThenDo => Phase::WatchFirst,
                Format::Watch => Phase::Watch,
            }
        };
        if split {
            opts.extras.ceiling = Some(SPLIT_CEILING);
        }
        let mut tun = Tunables::default();
        if lesson.setup.hole {
            tun.hole_first = 1.5;
            tun.hole_life = 9.0;
            tun.hole_gap_min = 2.5;
            tun.hole_gap_max = 2.5;
            tun.hole_x_min = 0.5;
            tun.hole_x_max = 0.5;
            tun.hole_y_min = 1.45;
            tun.hole_y_max = 1.45;
        }
        // The wells' own schedule stays out of every lesson (lesson 26 uses a fixed planet).
        tun.well_first = 1.0e9;
        let lanes: Vec<Slot> = match lesson.setup.top {
            Top::Wall | Top::WallThirds => Vec::new(),
            Top::Lanes3 => vec![1, 2, 3],
            _ => vec![OTHER],
        };
        let mode = if lanes.len() > 1 { Mode::Party } else { Mode::Duel };
        let mut layout = FieldLayout::new(mode, lanes);
        layout.obstacles = lesson.setup.hole;
        if lesson.setup.well {
            layout.planets.push(Planet { pos: Vec2::new(0.5, 1.15), radius: tun.planet_radius, influence_radius: 0.2 });
        }
        let mut sim = FieldSim::new(layout, tun.clone(), 0);
        sim.enable_local_asteroids(sim.layout().seed);
        sim.set_handicap(lesson.setup.handicap.saturating_sub(ease).max(5));
        let mut judge = Judge::new(lesson, ease, tun);
        if lesson.kind == Kind::LaneTarget {
            judge.target = 3;
        }
        let mut run = LessonRun {
            lesson,
            ease,
            feed_on: true,
            sim,
            judge,
            t: 0.0,
            next_id: 1,
            serve_in: None,
            warn: None,
            flip: false,
            served: 0,
            memo: HashMap::new(),
            hold_id: None,
            held_t: 0.0,
            ok_sent: false,
            fails: 0,
            wrong_streak: 0,
            hint: None,
            cheer: None,
            miss_x: None,
            last_x: 0.5,
            arrival_ix: 0,
            lanes_t: 0.0,
            going_out: None,
            ghost_cd: 0.5,
            ghost_n: 0,
            snap_serve: false,
            ball_age: 0.0,
            finished: false,
            last_x_exit: 0.5,
            rain_in: 1.5,
            rng: 0x2545_F491_4F6C_DD1D,
            opts,
            phase,
            demo: None,
            go: lesson.pre.is_empty(),
            down_t: 0.0,
            lag_left: if phase == Phase::Split { LAG_SECS } else { 0.0 },
            rise_t: 0.0,
            rise_in: None,
            spent: Vec::new(),
            beat_t: 0.0,
            rally_misses: 0,
            split_tries: 0,
        };
        if run.has_demo_copy() {
            run.demo = Some(Box::new(Demo::new(lesson, 0)));
        }
        run.sim.set_extras(run.opts.extras.clone());
        if lesson.setup.bumpers {
            for (i, p) in BUMPERS_L27.iter().enumerate() {
                run.sim.place_bumper(2 + i as Slot, *p);
            }
        }
        run
    }

    /// Switch the ball feed on or off (the Teach beat runs the field with no balls).
    pub fn set_feed(&mut self, on: bool) {
        self.feed_on = on;
    }

    /// Accept the lit segment this much wider each side (share of its width).
    pub fn set_lit_margin(&mut self, m: f32) {
        self.judge.lit_margin = m;
    }

    /// Stretch the gaps between raindrops (Survive easing by a tier).
    pub fn set_gap_scale(&mut self, k: f32) {
        self.opts.gap_scale = k;
    }

    /// Scale the ball feed's speed (a Climb challenge easing by a tier).
    pub fn set_speed_scale(&mut self, k: f32) {
        self.opts.speed_scale = k;
    }

    pub fn ease(&self) -> u8 {
        self.ease
    }

    pub fn sim(&self) -> &FieldSim {
        &self.sim
    }

    pub fn sim_mut(&mut self) -> &mut FieldSim {
        &mut self.sim
    }

    /// The challenge's goal for this run.
    pub fn goal(&self) -> u8 {
        // A split lesson asks for one alone (the one in the split does not count toward it).
        if self.lesson.format == Format::Split {
            return 1;
        }
        // The Rally: after a few misses, one fewer in a row will do.
        if self.lesson.kind == Kind::Rally && !self.opts.no_ease && self.rally_misses >= RALLY_EASE_MISSES {
            return self.lesson.goal.saturating_sub(1).max(1);
        }
        self.lesson.goal.max(1)
    }

    pub fn count(&self) -> u8 {
        self.judge.count
    }

    pub fn passed(&self) -> bool {
        match self.phase {
            Phase::Split | Phase::WatchFirst => false,
            Phase::Watch => self.finished,
            Phase::Rising | Phase::Solo => self.judge.count >= self.goal(),
        }
    }

    /// The hint on show, if any.
    pub fn hint(&self) -> Option<Hint> {
        self.hint.map(|h| h.0)
    }

    pub fn cheer(&self) -> Option<&'static str> {
        self.cheer.map(|c| c.0)
    }

    /// The point the pilot (and the ghost demo) should aim at, if the lesson has one.
    pub fn aim_point(&self) -> Option<Vec2> {
        let top = self.roof();
        match self.lesson.kind {
            Kind::TiltOut | Kind::FireLit => Some(Vec2::new((self.judge.lit as f32 + 0.5) / self.judge.lit_n().max(3) as f32, top)),
            Kind::Targets => self.next_ring_aim(),
            Kind::Curve => self.curve_aim(),
            Kind::BankWall => self.wall_bank_aim(),
            Kind::BankBumper => self.bumper_bank_aim(),
            Kind::SplitSide => Some(Vec2::new(0.25 + 0.5 * self.judge.lit as f32, top)),
            Kind::Wells | Kind::Field => {
                // Pass beside the well on the side the band is on: its pull curves the shot.
                let bv = self.sim.band_view();
                let x = if bv.points.is_empty() { 0.5 } else { (bv.a.x + bv.b.x) * 0.5 };
                Some(Vec2::new(0.5 + if x < 0.5 { -0.1 } else { 0.1 }, 1.15))
            }
            Kind::Bumpers => self.bumper_aim(),
            Kind::Hole => self.sim.hole().map(|h| h.pos).or(Some(Vec2::new(0.5, 1.45))),
            Kind::LaneTarget | Kind::LanesChange => {
                let lanes = &self.sim.layout().lanes;
                let i = lanes.iter().position(|s| *s == self.judge.target)?;
                let (lo, hi) = self.sim.layout().lane_span(i, 1.0);
                Some(Vec2::new((lo + hi) * 0.5, top))
            }
            _ => None,
        }
    }

    /// Where the band is, as an x (the middle if it is not up).
    fn band_x(&self) -> f32 {
        let bv = self.sim.band_view();
        if bv.points.is_empty() {
            0.5
        } else {
            (bv.a.x + bv.b.x) * 0.5
        }
    }

    /// Targets: the nearest ring not yet hit, where it will be about a second from now.
    fn next_ring_aim(&self) -> Option<Vec2> {
        let bx = self.band_x();
        let now = self.sim.time();
        self.sim
            .extras()
            .rings
            .iter()
            .filter(|r| self.judge.rings_hit & (1u32 << (r.id as u32 % 32)) == 0)
            .map(|r| r.pos_at(now + RING_LEAD))
            .min_by(|a, b| ((a.x - bx).abs() + 0.3 * a.y).total_cmp(&((b.x - bx).abs() + 0.3 * b.y)))
    }

    /// Curve: bank off the nearest bumper, or skim the well on the band's side.
    fn curve_aim(&self) -> Option<Vec2> {
        if !self.sim.extras().bumpers.is_empty() {
            let bx = self.band_x();
            return self.sim.extras().bumpers.iter().enumerate().filter(|(i, _)| self.sim.rock_hp(*i) > 0).map(|(_, b)| b).min_by(|a, b| (a.pos.x - bx).abs().total_cmp(&(b.pos.x - bx).abs())).map(|b| {
                let side = if b.pos.x < 0.5 { 1.0 } else { -1.0 };
                b.pos + Vec2::new(side * (b.radius + 0.03), -0.02)
            });
        }
        let w = self.sim.extras().wells.first()?;
        let side = if self.band_x() < w.pos.x { -1.0 } else { 1.0 };
        Some(w.pos + Vec2::new(side * 0.1, 0.0))
    }

    /// Where the rings will be about a second from now.
    fn rings_soon(&self) -> impl Iterator<Item = Vec2> + '_ {
        let at = self.sim.time() + RING_LEAD;
        self.sim.extras().rings.iter().map(move |r| r.pos_at(at))
    }

    /// Where a shot leaves the band from.
    fn shot_from(&self) -> Vec2 {
        let bv = self.sim.band_view();
        Vec2::new(self.band_x(), if bv.points.is_empty() { self.lesson.skill.y } else { (bv.a.y + bv.b.y) * 0.5 })
    }

    /// Bank off a side wall: aim at a ring's mirror image in the wall (a point off the field),
    /// the one that takes the least tilt.
    fn wall_bank_aim(&self) -> Option<Vec2> {
        let (r, from) = (self.sim.tunables().ball_radius, self.shot_from());
        self.rings_soon()
            .flat_map(|p| [Vec2::new(2.0 * r - p.x, p.y), Vec2::new(2.0 * (1.0 - r) - p.x, p.y)])
            .min_by(|a, b| (a.x - from.x).abs().total_cmp(&(b.x - from.x).abs()))
    }

    /// Bank off a bumper: the point of it where a ball from the band is reflected into a ring.
    fn bumper_bank_aim(&self) -> Option<Vec2> {
        let from = self.shot_from();
        let (_, b) = self.sim.extras().bumpers.iter().enumerate().find(|(i, _)| self.sim.rock_hp(*i) > 0)?;
        let ring = self.rings_soon().min_by(|a, b| (a.x - from.x).abs().total_cmp(&(b.x - from.x).abs()))?;
        Some(bank_point(from, ring, b.pos, b.radius + self.sim.tunables().ball_radius))
    }

    /// Lesson 27's aim: the nearest live bumper's side, so the ball glances off it.
    fn bumper_aim(&self) -> Option<Vec2> {
        let band_x = {
            let bv = self.sim.band_view();
            if bv.points.is_empty() {
                0.5
            } else {
                (bv.a.x + bv.b.x) * 0.5
            }
        };
        self.sim.bumpers().iter().min_by(|a, b| (a.pos.x - band_x).abs().total_cmp(&(b.pos.x - band_x).abs())).map(|b| {
            // Graze it from the inside (towards the middle of the field).
            let side = if b.pos.x < 0.5 { 1.0 } else { -1.0 };
            b.pos + Vec2::new(side * 0.07, -0.02)
        })
    }

    /// The lit span along the top edge `(lo, hi)`, for the screen.
    pub fn lit_span(&self) -> Option<(f32, f32)> {
        match self.lesson.setup.top {
            Top::Thirds | Top::WallThirds => Some((self.judge.lit as f32 / 3.0, (self.judge.lit as f32 + 1.0) / 3.0)),
            Top::Halves => Some((self.judge.lit as f32 / 2.0, (self.judge.lit as f32 + 1.0) / 2.0)),
            Top::Segments(n) => Some((self.judge.lit as f32 / n as f32, (self.judge.lit as f32 + 1.0) / n as f32)),
            _ => None,
        }
    }

    /// The named lane of lessons 29 and 30.
    pub fn target_lane(&self) -> Option<Slot> {
        matches!(self.lesson.kind, Kind::LaneTarget | Kind::LanesChange).then_some(self.judge.target).filter(|t| self.sim.layout().lanes.contains(t))
    }

    /// The practice player lesson 30 is waiting to see go out.
    pub fn out_player(&self) -> Option<Slot> {
        (self.lesson.kind == Kind::LanesChange).then_some(2)
    }

    /// Lesson 32's ghost is waiting to drop a bumper.
    pub fn ghost_slot(&self) -> Option<Slot> {
        self.lesson.setup.ghost.then_some(GHOST)
    }

    /// The warnings to draw (lesson 5 and the arrivals).
    pub fn incoming(&self) -> Vec<IncomingWarning> {
        let y = self.sim.tunables().field_h - self.sim.tunables().ball_radius;
        self.warn
            .map(|w| IncomingWarning {
                ball: w.id,
                x: w.x,
                y,
                hole_window: None,
                velocity: w.vel,
                from: w.from.or(Some(OTHER)),
                lane: None,
                power: w.power,
                arrive_at: 0,
                progress: (w.t / WARN_SECS).clamp(0.0, 1.0),
            })
            .into_iter()
            .collect()
    }

    pub fn warn_progress(&self) -> Option<f32> {
        self.warn.map(|w| (w.t / WARN_SECS).clamp(0.0, 1.0))
    }

    /// The lowest ball (position, velocity).
    pub fn lowest_ball(&self) -> Option<(Vec2, Vec2)> {
        self.sim.balls().iter().min_by(|a, b| a.pos.y.total_cmp(&b.pos.y)).map(|b| (b.pos, b.vel))
    }

    /// Drive the scripted thumbs one frame.
    pub fn pilot_thumbs(&self, pilot: &mut AcademyPilot, dt: f32) -> Vec<Vec2> {
        pilot.touches(&self.sim, self.aim_point(), dt)
    }

    fn bumper_live(&self) -> bool {
        !self.sim.bumpers().is_empty()
    }

    fn set_hint(&mut self, h: Hint) {
        self.hint = Some((h, HINT_SECS));
    }

    fn clear_balls(&mut self) {
        let ids: Vec<BallId> = self.sim.balls().iter().map(|b| b.id).collect();
        for id in ids {
            self.sim.remove_ball(id);
        }
        self.memo.clear();
        self.warn = None;
        self.hold_id = None;
    }

    /// Does this lesson teach catching (so a catch is not a mistake)?
    fn catches(&self) -> bool {
        matches!(self.lesson.kind, Kind::Catch | Kind::SaveSink | Kind::FireOut | Kind::Power | Kind::FireLit | Kind::Charged | Kind::StrongPulls | Kind::Arrivals | Kind::GhostBumper | Kind::Split | Kind::SplitSide | Kind::Survive)
    }

    fn splits(&self) -> bool {
        matches!(self.lesson.kind, Kind::Split | Kind::SplitSide | Kind::Energise)
    }

    /// Does the feed serve balls right now?
    fn feeding(&self) -> bool {
        if !self.feed_on || self.finished || !self.go || self.lag_left > 0.0 || self.rise_in.is_some() {
            return false;
        }
        if matches!(self.phase, Phase::Watch | Phase::WatchFirst) {
            return false;
        }
        match self.lesson.kind {
            Kind::AfterSnap => false, // served by the snap
            Kind::LanesChange => self.judge.armed_lanes,
            Kind::GhostBumper => self.sim.bumpers().iter().any(|b| b.ttl > 3.4),
            Kind::Hole => self.sim.hole().is_some(),
            _ if matches!(self.lesson.feed, Feed::Rain { .. }) => false,
            _ => !matches!(self.lesson.feed, Feed::None),
        }
    }

    fn pick_speed(&mut self) -> f32 {
        self.base_speed() * self.opts.speed_scale
    }

    fn base_speed(&mut self) -> f32 {
        let k = self.judge.relax();
        match self.lesson.feed {
            Feed::Serve { speed, .. } | Feed::OnSnap { speed } => {
                // Eased lessons slow the thresholded speeds a notch too.
                if matches!(self.lesson.kind, Kind::Narrow) {
                    (speed * k.max(0.8)).max(self.lesson.thr * k + 0.25)
                } else {
                    speed
                }
            }
            Feed::Ramp { from, step, to } => {
                let cap = (self.lesson.thr * k + 0.3).min(to);
                (from + step * self.served as f32).min(cap)
            }
            _ => self.sim.tunables().base_ball_speed,
        }
    }

    fn rand01(&mut self) -> f32 {
        // xorshift64*
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        ((self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32) / (1u64 << 24) as f32
    }

    /// Climb survive: a ball falls in from the top at a random place, aimed somewhere over the band.
    fn drop_rain(&mut self, speed: f32) {
        let r = self.sim.tunables().ball_radius;
        let top = self.sim.tunables().field_h - r;
        let sx = RAIN_X.0 + (RAIN_X.1 - RAIN_X.0) * self.rand01();
        let tx = (0.18 + 0.64 * self.rand01()).clamp(0.18, 0.82);
        let dir = (Vec2::new(tx, 0.4) - Vec2::new(sx, top)).normalize_or_zero();
        let id = self.next_id;
        self.next_id += 1;
        self.served += 1;
        self.sim.spawn_ball_at(id, Vec2::new(sx, top), dir * speed, None);
    }

    /// Serve a ball (or start its warning): aimed within `AIM_OFFSET` of where the band is now.
    fn serve(&mut self) {
        // A bank lesson may require more successful passes than the rock
        // can survive. Replenish only spent targets on an empty field.
        if matches!(self.lesson.kind, Kind::BankBumper | Kind::Curve) && self.sim.balls().is_empty() {
            self.sim.replenish_lesson_rocks();
        }
        let r = self.sim.tunables().ball_radius;
        let top = self.roof() - r;
        let (mid_x, band_y) = {
            let bv = self.sim.band_view();
            if self.lesson.has_demo() {
                // The demo and the player get the same balls: aimed at the same places, whatever
                // the band is doing.
                (0.5, self.lesson.skill.y)
            } else if matches!(bv.state, BandState::Slack | BandState::Taut | BandState::Holding | BandState::Overcharged) {
                let m = (bv.a + bv.b) * 0.5;
                (m.x, m.y)
            } else {
                (0.5, 0.4)
            }
        };
        let speed = self.pick_speed();
        let id = self.next_id;
        let (sx, tx, from, power) = match self.lesson.feed {
            Feed::Arrivals => {
                // Three players send in turn: from their lanes, the last one a POWER ball.
                let i = self.arrival_ix % 3;
                let lane_x = [0.17, 0.5, 0.83][i];
                let off = [AIM_OFFSET, -AIM_OFFSET, AIM_OFFSET][i] * 0.5;
                (lane_x, (mid_x + off).clamp(0.2, 0.8), Some(i as Slot + 1), i == 2)
            }
            _ => {
                self.flip = !self.flip;
                let off = if self.flip { AIM_OFFSET } else { -AIM_OFFSET };
                let tx = (mid_x + off).clamp(0.2, 0.8);
                let sx = if self.lesson.kind == Kind::BankBumper {
                    // Down the side, clear of the bumper in the middle.
                    if tx < 0.5 { 0.12 } else { 0.88 }
                } else {
                    (tx - off * 0.5).clamp(0.12, 0.88)
                };
                (sx, tx, None, false)
            }
        };
        let dir = (Vec2::new(tx, band_y) - Vec2::new(sx, top)).normalize_or_zero();
        let speed = if power { speed.max(1.7) } else { speed };
        let vel = dir * speed;
        self.next_id += 1;
        self.served += 1;
        self.ball_age = 0.0;
        let warn = matches!(self.lesson.feed, Feed::Serve { warn: true, .. } | Feed::Arrivals);
        if warn {
            self.warn = Some(Warn { id, x: sx, vel, t: 0.0, from, power });
        } else {
            self.sim.spawn_ball_at(id, Vec2::new(sx, top), vel, None);
        }
    }
}

impl LessonRun {
    /// One frame. `thumbs` are field points (two for a band).
    pub fn step(&mut self, dt: f32, thumbs: &[Vec2]) -> RunOut {
        let mut out = RunOut::default();
        self.advance(dt, thumbs);
        if self.finished {
            // Let balls run out and nothing else.
            self.sim.set_touches(thumbs);
            out.events = self.sim.step(dt);
            return out;
        }
        self.t += dt;
        self.scripts(dt);
        self.sim.set_touches(thumbs);
        let evs = self.sim.step(dt);
        let mut verdicts: Vec<Verdict> = Vec::new();
        for ev in &evs {
            self.on_event(ev, &mut verdicts, &mut out);
        }
        // The held ball: how long, for the low catch and for balls that are let go.
        let bv = self.sim.band_view();
        self.track_hold(dt, &mut verdicts);
        // A frame fact for the detectors that watch time.
        let mid = matches!(bv.state, BandState::Slack | BandState::Taut | BandState::Holding | BandState::Overcharged).then(|| (bv.a + bv.b) * 0.5);
        let touches = thumbs.len();
        // Measured as if the grip were the default, so the detectors can compare it with
        // `overcharge_gap` whatever the player's thumb offset (see `FieldSim::pinch_gap`).
        let slack = self.sim.pinch_gap() - self.sim.tunables().overcharge_gap;
        let gap = if thumbs.len() >= 2 { (thumbs[0] - thumbs[1]).length() - slack } else { 0.0 };
        verdicts.push(self.judge.observe(&Seen::Tick { dt, thumbs: touches, mid, state: bv.state, gap }));
        for v in verdicts {
            self.apply(v, &mut out);
        }
        if let Some((x, _)) = self.lowest_ball().map(|(p, v)| (p.x, v)) {
            self.last_x = x;
        }
        // A frame's feed.
        self.progress_feed(dt);
        if let Some((_, left)) = self.hint.as_mut() {
            *left -= dt;
        }
        if self.hint.is_some_and(|h| h.1 <= 0.0) {
            self.hint = None;
        }
        if let Some((_, left)) = self.cheer.as_mut() {
            *left -= dt;
        }
        if self.cheer.is_some_and(|h| h.1 <= 0.0) {
            self.cheer = None;
        }
        out.events = evs;
        // The split phase's success: the rise comes next, and the ball that did it is done.
        if self.phase == Phase::Split && self.judge.count >= 1 && self.rise_in.is_none() {
            self.rise_in = Some(RISE_PAUSE);
            self.judge.count = 0;
            self.spent = self.sim.balls().iter().map(|b| b.id).collect();
        }
        // Four tries in the split and no success: on to the solo phase anyway.
        if self.phase == Phase::Split && self.rise_in.is_none() && self.split_tries >= SPLIT_TRIES {
            self.begin_rising();
        }
        if self.passed() {
            self.finished = true;
            self.hint = None;
        }
        out
    }

    /// The rhythm of the lesson: the go gate, the demo copy, the rise of the ceiling.
    fn advance(&mut self, dt: f32, thumbs: &[Vec2]) {
        if self.finished {
            self.beat_t += dt;
        }
        if !self.go {
            self.down_t = if thumbs.len() >= 2 { self.down_t + dt } else { 0.0 };
            if self.down_t >= GO_DOWN {
                self.go = true;
            }
        }
        if self.go && self.lag_left > 0.0 {
            self.lag_left = (self.lag_left - dt).max(0.0);
        }
        self.step_demo(dt);
        match self.phase {
            Phase::Split => {
                if let Some(left) = self.rise_in.as_mut() {
                    *left -= dt;
                    if *left <= 0.0 {
                        self.begin_rising();
                    }
                }
            }
            Phase::Rising => {
                self.rise_t += dt;
                if self.rise_t >= FADE_SECS {
                    self.demo = None;
                }
                if self.rise_t >= RISE_SECS {
                    self.phase = Phase::Solo;
                    self.set_ceiling(None);
                } else {
                    let u = self.rise_t / RISE_SECS;
                    let eased = u * u * (3.0 - 2.0 * u);
                    let field_h = self.sim.tunables().field_h;
                    self.set_ceiling(Some(SPLIT_CEILING + (field_h - SPLIT_CEILING) * eased));
                }
            }
            Phase::WatchFirst => {
                if self.demo.as_ref().is_some_and(|d| d.t >= self.lesson.demo_secs) {
                    self.demo = None;
                    self.phase = Phase::Solo;
                    self.serve_in = Some(FEED_SECS);
                }
            }
            Phase::Watch => {
                if !self.finished && self.demo.as_ref().is_some_and(|d| d.t >= self.lesson.demo_secs) {
                    self.finished = true;
                    self.hint = None;
                }
            }
            Phase::Solo => {}
        }
    }

    /// The demo copy plays on (its feed runs from the go), and starts its next round when due.
    fn step_demo(&mut self, dt: f32) {
        let (go, lesson, lit) = (self.go, self.lesson, self.judge.lit);
        let Some(d) = self.demo.as_mut() else { return };
        d.run.set_feed(go);
        // The demo aims for the third the player's roof has lit (the two roofs never disagree).
        if self.phase == Phase::Split && lesson.setup.top == Top::WallThirds {
            d.run.judge.lit = lit;
        }
        if go {
            d.t += dt;
        }
        let rounds = lesson.demo_rounds().len();
        if rounds > 1 && matches!(self.phase, Phase::Watch | Phase::WatchFirst) {
            let per = (lesson.demo_secs / rounds as f32).max(0.1);
            let round = ((d.t / per) as usize).min(rounds - 1);
            if round != d.round {
                let t = d.t;
                **d = Demo::new(lesson, round);
                d.t = t;
                d.run.set_feed(go);
            }
        }
        let thumbs = d.run.pilot_thumbs(&mut d.pilot, dt);
        d.events = d.run.step(dt, &thumbs).events;
        d.thumbs = thumbs;
    }

    /// The split phase is over: the demo fades, the ceiling rises and a ball falls from it.
    fn begin_rising(&mut self) {
        self.phase = Phase::Rising;
        self.rise_t = 0.0;
        self.rise_in = None;
        self.lag_left = 0.0;
        self.clear_balls();
        self.spent.clear();
        self.judge.count = 0;
        self.hint = None;
        self.serve_in = Some(RISE_SERVE);
    }

    /// Move the player's roof (`None`: the field's own top).
    fn set_ceiling(&mut self, c: Option<f32>) {
        if self.opts.extras.ceiling != c {
            self.opts.extras.ceiling = c;
            self.sim.set_extras(self.opts.extras.clone());
        }
    }

    /// Height of the top wall now.
    fn roof(&self) -> f32 {
        let field_h = self.sim.tunables().field_h;
        self.sim.extras().ceiling.map_or(field_h, |c| c.min(field_h))
    }

    /// Does this lesson show a demo copy now or later (Split, WatchThenDo, Watch; not the demo itself)?
    fn has_demo_copy(&self) -> bool {
        !self.opts.is_demo && self.lesson.has_demo()
    }

    /// Scripted goings-on: the bumpers, the ghost, the player who goes out.
    fn scripts(&mut self, dt: f32) {
        if self.lesson.setup.bumpers {
            for (i, p) in BUMPERS_L27.iter().enumerate() {
                let by = 2 + i as Slot;
                if !self.sim.bumpers().iter().any(|b| b.by == by)
                    && !self.sim.rock_bursts().iter().any(|(at, _, _)| at == p)
                    && self.sim.balls().iter().all(|b| b.pos.distance(*p)
                        > self.sim.tunables().ball_radius + self.sim.tunables().bumper_radius)
                {
                    self.sim.place_bumper(by, *p);
                }
            }
        }
        if self.lesson.setup.ghost {
            if self.sim.bumpers().iter().any(|b| b.by == GHOST) {
                self.ghost_cd = 4.0;
            } else {
                self.ghost_cd -= dt;
                if self.ghost_cd <= 0.0 {
                    let spot = GHOST_SPOTS[self.ghost_n % GHOST_SPOTS.len()];
                    self.ghost_n += 1;
                    self.sim.place_bumper(GHOST, spot);
                }
            }
        }
        if self.lesson.kind == Kind::LanesChange && !self.judge.armed_lanes {
            self.lanes_t += dt;
            if self.lanes_t >= OUT_AT && self.going_out.is_none() {
                self.going_out = Some((2, 0.0));
            }
            if let Some((s, p)) = self.going_out {
                let p = p + dt / OUT_WARN;
                if p >= 1.0 {
                    self.going_out = None;
                    self.sim.set_lanes(vec![1, 3]);
                    self.judge.armed_lanes = true;
                    self.judge.target = 3;
                    self.serve_in = Some(0.6);
                } else {
                    self.going_out = Some((s, p));
                }
            }
        }
    }

    fn on_event(&mut self, ev: &FieldEvent, verdicts: &mut Vec<Verdict>, out: &mut RunOut) {
        let bl = self.bumper_live();
        // A ball that already did its part is let go quietly.
        if let Some(id) = event_ball(ev) {
            if self.spent.contains(&id) {
                if matches!(ev, FieldEvent::GoalConceded { .. } | FieldEvent::BallExited { .. }) {
                    self.spent.retain(|b| *b != id);
                    self.memo.remove(&id);
                }
                return;
            }
        }
        match ev {
            // A closed top: a returned ball that reaches the roof is the shot the detectors judge
            // (where it came out, what bent it), as an exit through a lane is in an open one.
            FieldEvent::WallBounce { id, pos } if self.lesson.setup.top.is_roof() => {
                let r = self.sim.tunables().ball_radius;
                let vel = self.sim.ball(*id).map(|b| b.vel);
                if let (Some(vel), true) = (vel, pos.y >= self.roof() - r - 0.04) {
                    let memo = self.memo.get(id).copied().unwrap_or(Memo::NONE);
                    if memo.is_band_touch() && vel.y < 0.0 {
                        self.last_x_exit = pos.x;
                        verdicts.push(self.judge.observe(&Seen::Exited { id: *id, lane: OTHER, x: pos.x, speed: vel.length(), vel, memo }));
                        self.memo.insert(*id, Memo::NONE);
                    }
                }
            }
            // An open top: the only walls are the sides.
            FieldEvent::WallBounce { id, .. } => {
                if let Some(m) = self.memo.get_mut(id) {
                    m.walled |= m.is_band_touch();
                }
            }
            FieldEvent::BandBounce { id, width, swing, speed_in, .. } => {
                self.memo.insert(*id, Memo { touch: Touch::Bounce { width: *width, swing: *swing, speed_in: *speed_in }, ..Memo::NONE });
                verdicts.push(self.judge.observe(&Seen::Bounce { width: *width, swing: *swing, speed_in: *speed_in, bumper_live: bl }));
                if self.lesson.kind == Kind::Rally && self.opts.rally_gain > 0.0 {
                    if let Some(b) = self.sim.ball(*id) {
                        let v = b.vel;
                        let sp = v.length();
                        // A band hit gives the ball about the same speed every time, so the speed-up is
                        // laid on afresh after each one: a rally of n bounces runs at (1 + gain x n) times that.
                        if sp > 1e-3 && sp < self.opts.rally_cap {
                            let to = (sp * (1.0 + self.opts.rally_gain * (self.judge.count as f32 + 1.0))).min(self.opts.rally_cap);
                            self.sim.set_ball_velocity(*id, v / sp * to);
                        }
                    }
                }
            }
            FieldEvent::Caught { id, pos, .. } => {
                let _ = pos;
                let band_y = {
                    let bv = self.sim.band_view();
                    (bv.a.y + bv.b.y) * 0.5
                };
                // A ball that joins one already held carries on the same hold.
                if self.hold_id.is_none_or(|h| !self.sim.ball(h).is_some_and(|b| b.is_held())) {
                    self.held_t = 0.0;
                    self.ok_sent = false;
                }
                self.hold_id = Some(*id);
                self.memo.insert(*id, Memo::NONE);
                if self.catches() {
                    verdicts.push(self.judge.observe(&Seen::Caught { band_y, bumper_live: bl }));
                    if matches!(self.lesson.kind, Kind::Split | Kind::SplitSide) {
                        self.sim.remove_ball(*id);
                        self.hold_id = None;
                        self.serve_after_empty();
                    }
                } else {
                    // A slack band catches instead of bouncing: let the ball go and try again.
                    self.sim.remove_ball(*id);
                    self.hold_id = None;
                    self.set_hint(Hint::SpreadMore);
                    self.split_tries = self.split_tries.saturating_add(1);
                    out.wrong = true;
                    self.serve_after_empty();
                }
            }
            FieldEvent::Fired { id, power, speed, widen_rate, charge } => {
                self.memo.insert(*id, Memo { touch: Touch::Fire, ..Memo::NONE });
                self.hold_id = None;
                verdicts.push(self.judge.observe(&Seen::Fired { power: *power, speed: *speed, rate: *widen_rate, charge: *charge }));
            }
            FieldEvent::Split { parent, child, .. } => {
                let m = self.memo.get(parent).copied().unwrap_or(Memo::NONE);
                self.memo.insert(*parent, Memo { touch: Touch::Split, ..m });
                self.memo.insert(*child, Memo { touch: Touch::Split, ..m });
                if self.splits() {
                    verdicts.push(self.judge.observe(&Seen::Split { parent: *parent, child: *child }));
                } else {
                    // Thumbs pinched together split a ball: start over once the field is empty.
                    self.clear_balls();
                    self.set_hint(Hint::TooClose);
                    self.split_tries = self.split_tries.saturating_add(1);
                    out.wrong = true;
                    self.serve_after_empty();
                }
            }
            FieldEvent::Fused { .. } => verdicts.push(self.judge.observe(&Seen::Fused)),
            FieldEvent::WellBend { id } | FieldEvent::PlanetBend { id } => {
                let vel = self.sim.ball(*id).map(|b| b.vel);
                if let Some(m) = self.memo.get_mut(id) {
                    if m.is_band_touch() {
                        m.bent = true;
                        m.enter = m.enter.or(vel);
                    }
                }
            }
            FieldEvent::TargetHit { id, ball } => {
                let memo = self.memo.get(ball).copied().unwrap_or(Memo::NONE);
                let vel = self.sim.ball(*ball).map_or(Vec2::Y, |b| b.vel);
                verdicts.push(self.judge.observe(&Seen::Ring { id: *id, memo, vel }));
            }
            FieldEvent::BumperHit { id, .. } | FieldEvent::StaticBumperHit { id, .. } => {
                if let Some(m) = self.memo.get_mut(id) {
                    if m.is_band_touch() {
                        m.bumped = true;
                    }
                }
            }
            FieldEvent::Overcharged { on: true } => verdicts.push(self.judge.observe(&Seen::Overcharged)),
            FieldEvent::BandSnapped { reason, .. } => {
                verdicts.push(self.judge.observe(&Seen::Snapped { reason: *reason }));
                if self.lesson.kind == Kind::AfterSnap && self.judge.stage == 1 {
                    self.snap_serve = true;
                    self.clear_balls();
                    self.serve_in = Some(0.05);
                }
            }
            FieldEvent::Dropped { id } => {
                // A held ball was let go because a thumb lifted: it comes back.
                if self.hold_id == Some(*id) {
                    self.hold_id = None;
                }
            }
            FieldEvent::BallExited { id, via, velocity, .. } => {
                let memo = self.memo.remove(id).unwrap_or(Memo::NONE);
                match via {
                    Exit::Lane { slot, x, .. } => {
                        self.last_x_exit = *x;
                        verdicts.push(self.judge.observe(&Seen::Exited { id: *id, lane: *slot, x: *x, speed: velocity.length(), vel: *velocity, memo }));
                    }
                    Exit::Dimension { .. } => verdicts.push(self.judge.observe(&Seen::Sunk)),
                }
            }
            FieldEvent::GoalConceded { id, .. } => {
                if self.lesson.kind == Kind::Rally {
                    self.rally_misses = self.rally_misses.saturating_add(1);
                }
                let held = self.hold_id == Some(*id);
                if held {
                    self.hold_id = None;
                }
                self.memo.remove(id);
                let before = verdicts.len();
                verdicts.push(self.judge.observe(&Seen::Lost { id: *id, held }));
                if verdicts.len() > before && verdicts[before].wrong.is_none() && !(held && self.lesson.kind == Kind::SaveSink) {
                    // A plain miss: a gentle "Try again", nothing lost.
                }
                if !(held && self.lesson.kind == Kind::SaveSink) && !(self.lesson.kind == Kind::SplitSide && verdicts[before].wrong.is_some()) {
                    out.missed = true;
                    self.miss_x = Some(self.last_x);
                    verdicts.push(Verdict { wrong: Some(Hint::Retry), ..Verdict::default() });
                    if self.lesson.feed == Feed::Arrivals {
                        // The same arrival comes again.
                        self.arrival_ix = self.arrival_ix.saturating_sub(0);
                    }
                    self.serve_in = Some(RETRY_SECS);
                }
            }
            _ => {}
        }
    }

    /// Hold bookkeeping each frame.
    fn track_hold(&mut self, dt: f32, verdicts: &mut Vec<Verdict>) {
        if !self.hold_id.and_then(|id| self.sim.ball(id)).is_some_and(|b| b.is_held()) {
            return;
        }
        self.held_t += dt;
        let k = self.lesson.kind;
        if k == Kind::SaveSink && self.judge.armed() && !self.ok_sent && self.held_t >= self.lesson.thr2 {
            self.ok_sent = true;
            verdicts.push(self.judge.observe(&Seen::HeldOk));
        }
        let remove_after = match k {
            Kind::Catch => Some(REMOVE_CATCH_AFTER),
            Kind::SaveSink => Some(REMOVE_SINK_AFTER),
            Kind::Arrivals | Kind::GhostBumper | Kind::StopArrival | Kind::Survive => Some(REMOVE_CATCH_AFTER),
            _ => None,
        };
        if remove_after.is_some_and(|r| self.held_t >= r) {
            let held: Vec<BallId> = self.sim.balls().iter().filter(|b| b.is_held()).map(|b| b.id).collect();
            for id in held {
                self.sim.remove_ball(id);
                self.memo.remove(&id);
            }
            self.hold_id = None;
            self.serve_after_empty();
        }
    }

    fn serve_after_empty(&mut self) {
        if self.serve_in.is_none() {
            self.serve_in = Some(FEED_SECS);
        }
    }

    /// Turn verdicts into hints, counts and the failure bookkeeping.
    fn apply(&mut self, v: Verdict, out: &mut RunOut) {
        if v.counted {
            out.counted = true;
            self.fails = 0;
            self.wrong_streak = 0;
            if let Some(c) = v.cheer {
                self.cheer = Some((c, 1.6));
                out.cheer = Some(c);
            }
            self.hint = None;
            // The next target for the lane lessons.
            if self.lesson.kind == Kind::LaneTarget {
                let lanes = self.sim.layout().lanes.clone();
                if let Some(i) = lanes.iter().position(|s| *s == self.judge.target) {
                    self.judge.target = lanes[(i + 1) % lanes.len()];
                }
            }
            if matches!(self.lesson.feed, Feed::Arrivals) {
                self.arrival_ix += 1;
            }
            self.serve_after_empty();
        }
        if let Some(h) = v.note {
            self.set_hint(h);
        }
        if v.reset {
            self.hint = None;
        }
        if let Some(h) = v.wrong {
            self.split_tries = self.split_tries.saturating_add(1);
            out.wrong = out.wrong || h != Hint::Retry;
            self.set_hint(h);
            self.fails = self.fails.saturating_add(1);
            if h != Hint::Retry {
                self.wrong_streak += 1;
            }
            if self.wrong_streak >= REPLAY_AFTER {
                self.wrong_streak = 0;
                out.replay_demo = true;
            }
            if self.fails >= EASE_AFTER && self.ease < MAX_EASE && !self.opts.no_ease {
                self.fails = 0;
                self.ease += 1;
                self.judge.ease = self.ease;
                self.sim.set_handicap(self.lesson.setup.handicap.saturating_sub(self.ease).max(5));
                out.eased = true;
                self.set_hint(Hint::Easier);
            }
        }
        if !v.counted && v.wrong.is_none() && v.note.is_none() {
            return;
        }
        // After a wrong try the field is clear again soon.
        if v.wrong.is_some() || v.counted {
            self.serve_after_empty();
        }
    }

    /// Warning timer, serve timer, stuck balls.
    fn progress_feed(&mut self, dt: f32) {
        if let Some(w) = self.warn.as_mut() {
            w.t += dt;
            if w.t >= WARN_SECS {
                let w = *w;
                self.warn = None;
                let top = self.sim.tunables().field_h - self.sim.tunables().ball_radius;
                self.sim.spawn_ball_at(w.id, Vec2::new(w.x, top), w.vel, None);
                if w.power {
                    self.memo.insert(w.id, Memo::NONE);
                }
            }
        }
        if let Feed::Rain { first, last, over, speed } = self.lesson.feed {
            if self.finished {
                return;
            }
            self.rain_in -= dt;
            if self.rain_in <= 0.0 {
                let u = (self.t / over.max(1.0)).clamp(0.0, 1.0);
                self.rain_in = (first + (last - first) * u) * self.opts.gap_scale;
                self.drop_rain(speed * self.opts.speed_scale);
            }
            return;
        }
        if !self.sim.balls().is_empty() {
            self.ball_age += dt;
            if self.ball_age > STUCK_SECS {
                self.clear_balls();
                self.ball_age = 0.0;
            }
        } else {
            self.ball_age = 0.0;
        }
        if !self.feeding() && !self.snap_serve {
            return;
        }
        if self.sim.balls().is_empty() && self.warn.is_none() && self.serve_in.is_none() {
            self.serve_in = Some(FEED_SECS);
        }
        if let Some(f) = self.serve_in.as_mut() {
            *f -= dt;
            if *f <= 0.0 {
                self.serve_in = None;
                if self.sim.balls().is_empty() && self.warn.is_none() {
                    self.snap_serve = false;
                    self.serve();
                }
            }
        }
    }
}

/// What the screen draws from.
impl LessonRun {
    /// Where the lesson is: split, rising, alone, watch only, or watching first.
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// The player's roof now, in field units: 1.0 in the split phase, rising to 2.0 (the field's
    /// full height), then 2.0.
    pub fn ceiling(&self) -> f32 {
        self.roof()
    }

    /// How far the rise is: 0 before it starts, 0..1 during it, 1 after.
    pub fn rise(&self) -> f32 {
        match self.phase {
            Phase::Split | Phase::Watch | Phase::WatchFirst => {
                if self.lesson.format == Format::Split {
                    0.0
                } else {
                    1.0
                }
            }
            Phase::Rising => (self.rise_t / RISE_SECS).clamp(0.0, 1.0),
            Phase::Solo => 1.0,
        }
    }

    /// The demo copy, if there is one on show.
    pub fn demo_run(&self) -> Option<&LessonRun> {
        self.demo.as_deref().map(|d| &*d.run)
    }

    /// The demo copy's field (draw it solid, at the player's scale; its ceiling is 1.0 in the
    /// split phase and the field's full height otherwise).
    pub fn demo_sim(&self) -> Option<&FieldSim> {
        self.demo_run().map(|r| r.sim())
    }

    /// The demo copy's opacity: 1 in the split, fading to 0 over the first 0.6 s of the rise,
    /// 0 when there is none. (Watch and watch-first demos stay at 1.)
    pub fn demo_alpha(&self) -> f32 {
        if self.demo.is_none() {
            return 0.0;
        }
        match self.phase {
            Phase::Rising => (1.0 - self.rise_t / FADE_SECS).clamp(0.0, 1.0),
            _ => 1.0,
        }
    }

    /// Is the demo copy the only thing on screen (Watch, and the watch-first stage)?
    pub fn demo_full_screen(&self) -> bool {
        matches!(self.phase, Phase::Watch | Phase::WatchFirst)
    }

    /// The demo pilot's thumbs this frame, in field points.
    pub fn demo_thumbs(&self) -> &[Vec2] {
        self.demo.as_ref().map_or(&[], |d| &d.thumbs)
    }

    /// The demo field's events this frame (a snap, a fuse, a bounce: for flashes and sounds).
    pub fn demo_events(&self) -> &[FieldEvent] {
        self.demo.as_ref().map_or(&[], |d| &d.events)
    }

    /// Which round of the demo is playing (the Snaps lesson has three).
    pub fn demo_round(&self) -> usize {
        self.demo.as_ref().map_or(0, |d| d.round)
    }

    /// How far through the demo's loop it is, 0..1 (Watch and watch-first; 0 otherwise).
    pub fn demo_progress(&self) -> f32 {
        match (&self.demo, self.lesson.demo_secs > 0.0) {
            (Some(d), true) if self.demo_full_screen() => (d.t / self.lesson.demo_secs).clamp(0.0, 1.0),
            _ => 0.0,
        }
    }

    /// Slow motion is on: draw the SLOW MOTION tag (handicap 5 on both fields).
    pub fn slow(&self) -> bool {
        self.lesson.slow() && self.lesson.chapter != 0
    }

    /// Show the player's own field (not in Watch or the watch-first stage).
    pub fn player_shown(&self) -> bool {
        !self.demo_full_screen()
    }

    /// The teach line.
    pub fn teach_line(&self) -> &'static str {
        self.lesson.teach
    }

    /// The challenge line (a Watch lesson's second line).
    pub fn ask_line(&self) -> &'static str {
        self.lesson.ask
    }

    /// The line for before the first ball ("Two thumbs down."), while it is due.
    pub fn pre_line(&self) -> Option<&'static str> {
        (!self.go && !self.lesson.pre.is_empty()).then_some(self.lesson.pre)
    }

    /// The lit third of the Aim lesson's roof (0 left, 1 middle, 2 right), on the player's field.
    pub fn lit_third(&self) -> Option<usize> {
        (self.lesson.setup.top == Top::WallThirds).then_some(self.judge.lit)
    }

    /// The same, on the demo copy's roof.
    pub fn demo_lit_third(&self) -> Option<usize> {
        self.demo_run().and_then(|d| d.lit_third())
    }

    /// The "Nice!" beat: None until the lesson is passed, then 0..1 over [`BEAT_SECS`].
    pub fn beat(&self) -> Option<f32> {
        self.finished.then_some((self.beat_t / BEAT_SECS).clamp(0.0, 1.0))
    }

    /// The beat is over: go to the next lesson (or the chapter card).
    pub fn next_ready(&self) -> bool {
        self.finished && self.beat_t >= BEAT_SECS
    }

    /// The beat is over on the last lesson of a chapter: show the chapter-end card.
    pub fn chapter_complete(&self) -> bool {
        self.next_ready() && self.lesson.ends_chapter()
    }

    /// Steps done and steps in all: a split lesson is two (one with the demo, one alone), the
    /// others their goal. For the dots under the ask line.
    pub fn progress(&self) -> (u8, u8) {
        if self.lesson.format == Format::Split {
            let done = match self.phase {
                Phase::Split => u8::from(self.rise_in.is_some()),
                Phase::Rising | Phase::Solo => 1 + u8::from(self.judge.count >= 1),
                _ => 0,
            };
            return (done, 2);
        }
        (self.judge.count.min(self.goal()), self.goal())
    }

    /// The player's field is waiting for two thumbs before the first ball.
    pub fn waiting_for_thumbs(&self) -> bool {
        !self.go
    }
}

#[cfg(test)]
mod judge_tests {
    use super::*;
    use crate::game::academy::lesson;

    #[test]
    fn bank_and_curve_restore_a_spent_rock_on_the_next_empty_serve() {
        use crate::game::challenge::{ChallengeKind, ChallengeSpec};
        for kind in [ChallengeKind::BumperBank, ChallengeKind::Curve] {
            let spec = ChallengeSpec::new(kind);
            let mut opts = RunOpts::default();
            let at = Vec2::new(0.5, 1.25);
            opts.extras.bumpers.push(twang_core::StaticBumper::still(at, 0.05));
            let mut run = LessonRun::with_opts(spec.lesson(), 0, opts);
            for id in 20..23 {
                run.sim.spawn_ball_at(id, at - Vec2::Y * 0.09, Vec2::Y * 2.6, None);
                run.sim.step(1.0 / 120.0);
                assert_eq!(run.sim.rock_hp(0), 0);
                run.clear_balls();
                run.serve();
                assert_eq!(run.sim.rock_hp(0), 5);
                run.clear_balls();
            }
        }
    }

    #[test]
    fn academy_field_replaces_destroyed_rocks_only_after_the_burst() {
        let mut run = LessonRun::new(*lesson(8).unwrap(), 0);
        let at = BUMPERS_L27[0];
        for id in 60..63 {
            assert_eq!(run.sim.ghost_hp(2), 5);
            run.sim.spawn_ball_at(id, at - Vec2::Y * 0.04, Vec2::Y * 2.6, None);
            run.sim.step(1.0 / 120.0);
            run.clear_balls();
            run.scripts(0.0);
            assert!(!run.sim.bumpers().iter().any(|b| b.by == 2));
            for _ in 0..48 { run.sim.step(1.0 / 120.0); }
            run.scripts(0.0);
            assert_eq!(run.sim.bumpers().iter().filter(|b| b.by == 2).count(), 1);
        }
    }

    /// A detector on its own, whether or not a lesson in the table uses it today.
    fn judge(kind: Kind, goal: u8, thr: f32, thr2: f32) -> Judge {
        Judge::new(Lesson { kind, goal, thr, thr2, ..*lesson(1).unwrap() }, 0, Tunables::default())
    }
    fn bounce(width: f32, swing: f32, speed_in: f32) -> Seen {
        Seen::Bounce { width, swing, speed_in, bumper_live: false }
    }
    fn bounced(width: f32) -> Memo {
        Memo { touch: Touch::Bounce { width, swing: 0.0, speed_in: 1.0 }, ..Memo::NONE }
    }
    fn exit(lane: Slot, x: f32, speed: f32, memo: Memo) -> Seen {
        Seen::Exited { id: 1, lane, x, speed, vel: Vec2::new(0.0, speed), memo }
    }

    #[test]
    fn detectors_are_pure_functions_of_what_was_seen() {
        // 8: only fast arrivals count.
        let mut j = judge(Kind::FastBounce, 3, 1.6, 0.0);
        assert_eq!(j.observe(&bounce(0.38, 0.0, 1.2)).note, Some(Hint::SlowBall));
        assert!(j.observe(&bounce(0.38, 0.0, 1.7)).counted && j.count == 1);
        // 9: width and speed both.
        let mut j = judge(Kind::Narrow, 1, 1.8, 0.36);
        assert_eq!(j.observe(&bounce(0.5, 0.0, 2.0)).wrong, Some(Hint::TooWide));
        assert_eq!(j.observe(&exit(1, 0.5, 1.9, bounced(0.5))), Verdict::default(), "wide: already told");
        assert_eq!(j.observe(&exit(1, 0.5, 1.2, bounced(0.33))).wrong, Some(Hint::NotFastEnough));
        assert!(j.observe(&exit(1, 0.5, 1.9, bounced(0.33))).counted);
        // 12 and 13.
        let mut j = judge(Kind::Catch, 3, 0.0, 0.0);
        assert_eq!(j.observe(&bounce(0.38, 0.0, 1.0)).wrong, Some(Hint::WasBounce));
        assert!(j.observe(&Seen::Caught { band_y: 0.5, bumper_live: false }).counted);
        let mut j = judge(Kind::SaveSink, 2, 0.42, 0.5);
        assert_eq!(j.observe(&Seen::Caught { band_y: 0.7, bumper_live: false }).note, Some(Hint::StartLow), "a high catch is not the lesson");
        assert!(!j.observe(&Seen::HeldOk).counted);
        j.observe(&Seen::Caught { band_y: 0.3, bumper_live: false });
        assert!(j.observe(&Seen::HeldOk).counted);
        j.observe(&Seen::Caught { band_y: 0.3, bumper_live: false });
        assert_eq!(j.observe(&Seen::Lost { id: 1, held: true }).wrong, Some(Hint::Sank));
        // 18: a snap resets the run.
        let mut j = judge(Kind::StrongPulls, 3, 0.7, 0.0);
        // A strong pull: well over the lesson's 0.7 of `snap_rate`, still under the snap.
        let strong = 0.85 * Tunables::default().snap_rate;
        for _ in 0..2 {
            assert!(j.observe(&Seen::Fired { power: true, speed: 3.0, rate: strong, charge: 0.1 }).counted);
        }
        let v = j.observe(&Seen::Snapped { reason: SnapReason::Rate });
        assert!(v.reset && v.wrong == Some(Hint::TooFast) && j.count == 0);
        assert_eq!(j.observe(&Seen::Fired { power: false, speed: 1.6, rate: 1.0, charge: 0.1 }).note, Some(Hint::PullHarder));
        // 19 and 20: the other two snaps reset too.
        let mut j = judge(Kind::Charged, 2, 0.9, 0.0);
        j.observe(&Seen::Fired { power: false, speed: 2.0, rate: 0.7, charge: 1.0 });
        assert_eq!(j.observe(&Seen::Snapped { reason: SnapReason::Held }).wrong, Some(Hint::LetGoSooner));
        assert_eq!(j.count, 0);
        let mut j = judge(Kind::WideBounce, 3, 0.7, 0.0);
        assert!(j.observe(&bounce(0.45, 0.0, 1.0)).counted);
        assert_eq!(j.observe(&Seen::Snapped { reason: SnapReason::Stretched }).wrong, Some(Hint::NotSoWide));
        assert_eq!(j.count, 0);
        // 21: the clock runs from the snap.
        let mut j = judge(Kind::AfterSnap, 1, 3.0, 0.0);
        assert_eq!(j.observe(&bounce(0.38, 0.0, 1.0)).note, Some(Hint::SnapFirst));
        j.observe(&Seen::Snapped { reason: SnapReason::Stretched });
        let tick = |dt| Seen::Tick { dt, thumbs: 2, mid: None, state: BandState::Taut, gap: 0.5 };
        assert_eq!(j.observe(&tick(2.0)), Verdict::default());
        assert!(j.observe(&bounce(0.38, 0.0, 1.0)).counted);
        j.observe(&Seen::Snapped { reason: SnapReason::Stretched });
        assert_eq!(j.observe(&tick(3.1)).wrong, Some(Hint::BringInSoon));
        // 26, 27, 28: bent, banked, sunk.
        let mut j = judge(Kind::Wells, 2, 22.0, 0.0);
        let bent = |deg: f32| Memo { touch: Touch::Fire, bent: true, enter: Some(Vec2::Y), ..Memo::NONE }.with_exit(deg);
        assert_eq!(j.observe(&exit(1, 0.5, 1.0, bounced(0.38))).wrong, Some(Hint::Bend));
        let (m, vel) = bent(40.0);
        assert!(j.observe(&Seen::Exited { id: 1, lane: 1, x: 0.5, speed: 1.0, vel, memo: m }).counted);
        let mut j = judge(Kind::Bumpers, 2, 0.0, 0.0);
        assert_eq!(j.observe(&exit(1, 0.5, 1.0, bounced(0.38))).wrong, Some(Hint::BumperFirst));
        assert!(j.observe(&exit(1, 0.5, 1.0, Memo { bumped: true, ..bounced(0.38) })).counted);
        // Wells and bumpers: either one counts; a plain return does not.
        let mut j = judge(Kind::Field, 2, 22.0, 0.0);
        assert_eq!(j.observe(&exit(1, 0.5, 1.0, bounced(0.38))).wrong, Some(Hint::CurveIt));
        let (m, vel) = Memo { touch: Touch::Bounce { width: 0.38, swing: 0.0, speed_in: 1.0 }, bent: true, enter: Some(Vec2::Y), ..Memo::NONE }.with_exit(5.0);
        assert_eq!(j.observe(&Seen::Exited { id: 1, lane: 1, x: 0.5, speed: 1.0, vel, memo: m }).wrong, Some(Hint::CurveIt), "a graze is not a bend");
        let (m, vel) = Memo { bent: true, enter: Some(Vec2::Y), ..bounced(0.38) }.with_exit(40.0);
        assert!(j.observe(&Seen::Exited { id: 1, lane: 1, x: 0.5, speed: 1.0, vel, memo: m }).counted);
        assert!(j.observe(&exit(1, 0.5, 1.0, Memo { bumped: true, ..bounced(0.38) })).counted);
        // The Climb's bank shots: through the ring off the wall (or the bumper) counts. Straight
        // through is a wrong try off the wall, and nothing on the way up to the bumper. A shot that
        // just goes out is only told what to do.
        let ring = |memo| Seen::Ring { id: 0, vel: Vec2::Y, memo };
        let (walled, bumped) = (Memo { walled: true, ..bounced(0.38) }, Memo { bumped: true, ..bounced(0.38) });
        for (kind, yes, no, hint) in [(Kind::BankWall, walled, bumped, Hint::WallFirst), (Kind::BankBumper, bumped, walled, Hint::BumperFirst)] {
            let mut j = judge(kind, 3, 0.0, 0.0);
            assert!(j.observe(&ring(yes)).counted);
            for memo in [no, bounced(0.38)] {
                let v = j.observe(&ring(memo));
                assert_eq!(
                    (v.wrong, v.note, v.counted),
                    ((kind == Kind::BankWall).then_some(hint), None, false)
                );
            }
            let out = j.observe(&exit(1, 0.5, 1.0, bounced(0.38)));
            assert_eq!((out.note, out.wrong, out.counted), (Some(hint), None, false));
            assert_eq!(j.observe(&ring(Memo { walled: true, bumped: true, ..Memo::NONE })), Verdict::default(), "a ball nobody hit does not count");
        }
        let mut j = judge(Kind::Hole, 1, 0.0, 0.0);
        assert_eq!(j.observe(&exit(1, 0.5, 1.0, bounced(0.38))).wrong, Some(Hint::AimHole));
        assert!(j.observe(&Seen::Sunk).counted);
        // 29: the named lane only.
        let mut j = judge(Kind::LaneTarget, 2, 0.0, 0.0);
        j.target = 2;
        assert_eq!(j.observe(&exit(3, 0.9, 1.0, bounced(0.38))).wrong, Some(Hint::WrongLane { got: 3, want: 2 }));
        assert!(j.observe(&exit(2, 0.5, 1.0, bounced(0.38))).counted);
        // 30: only after the lanes change.
        let mut j = judge(Kind::LanesChange, 1, 0.0, 0.0);
        j.target = 3;
        assert_eq!(j.observe(&exit(3, 0.9, 1.0, bounced(0.38))), Verdict::default());
        j.armed_lanes = true;
        assert!(j.observe(&exit(3, 0.9, 1.0, bounced(0.38))).counted);
        // 32: only with the ghost's bumper there.
        let mut j = judge(Kind::GhostBumper, 2, 0.0, 0.0);
        assert_eq!(j.observe(&bounce(0.38, 0.0, 1.0)).note, Some(Hint::BumperGone));
        assert!(j.observe(&Seen::Bounce { width: 0.38, swing: 0.0, speed_in: 1.0, bumper_live: true }).counted);
    }

    impl Memo {
        /// A memo and an exit velocity turned `deg` degrees from the entry velocity.
        fn with_exit(self, deg: f32) -> (Memo, Vec2) {
            let a = deg.to_radians();
            (self, Vec2::new(a.sin(), a.cos()))
        }
    }

    /// Two balls held at once are both taken off when the first has been held long enough.
    #[test]
    fn a_lesson_lets_go_of_every_held_ball() {
        let mut run = LessonRun::new(*lesson(1).unwrap(), 0);
        let thumbs = twang_core::touches_for_ends(Vec2::new(0.42, 0.45), Vec2::new(0.58, 0.45), run.sim.tunables());
        for id in [901, 902] {
            run.sim.spawn_ball_at(id, Vec2::new(0.5, 0.52), Vec2::new(0.0, -1.0), None);
            for _ in 0..12 {
                run.sim.set_touches(&thumbs);
                run.sim.step(1.0 / 60.0);
            }
        }
        let held = |r: &LessonRun| r.sim.balls().iter().filter(|b| b.is_held()).count();
        assert_eq!(held(&run), 2);
        run.hold_id = Some(902);
        run.track_hold(REMOVE_CATCH_AFTER * 0.5, &mut Vec::new());
        assert_eq!(held(&run), 2);
        run.track_hold(REMOVE_CATCH_AFTER * 0.6, &mut Vec::new());
        assert_eq!(held(&run), 0);
        assert!(run.hold_id.is_none());
    }

    /// With no easing (a Climb challenge) the count of wrong tries is never reset by an ease
    /// step, so a long run of them must stop at the top of its range instead of overflowing.
    #[test]
    fn a_long_run_of_wrong_tries_saturates_the_count() {
        let mut run = LessonRun::with_opts(*lesson(1).unwrap(), 0, RunOpts { no_ease: true, ..RunOpts::default() });
        let mut out = RunOut::default();
        for _ in 0..(u8::MAX as usize + 40) {
            run.apply(Verdict::wrong(Hint::TooWide), &mut out);
        }
        assert_eq!(run.fails, u8::MAX);
        assert_eq!(run.ease, 0, "never eased");
    }

    #[test]
    fn hints_read_kindly_and_name_the_lanes() {
        let name = |s: Slot| NAMES[(s - 1) as usize].to_string();
        assert_eq!(Hint::WasBounce.text(&name), "That was a bounce. Bring your thumbs closer together to catch.");
        assert_eq!(Hint::TooWide.text(&name), "Too wide. Bring your thumbs a bit closer.");
        assert_eq!(Hint::PushUp.text(&name), "Push up as it hits.");
        assert_eq!(Hint::WrongLane { got: 3, want: 1 }.text(&name), "That went to Pixel. Aim for Nova.");
        assert!(Hint::TiltMore.text(&name).starts_with("Tilt more"));
    }
}
