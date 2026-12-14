//! The Academy's lesson table.
//! This table is the source of truth for the curriculum: one row per lesson, with its
//! teach text, the field it is played on, the ball feed, the challenge (a detector in
//! [`super::academy_run`]), the scripted right action ([`super::academy_pilot::Skill`])
//! that drives both the demo copy and the tests, and its [`Format`] (split screen,
//! alone, watch first, watch only).
//!
//! Progress (which lessons are done) lives in `academy.json` beside `solo.json`.

use super::academy_pilot::{Mode, Skill};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;
use twang_core::DrillKind;

/// What a lesson's challenge looks for. The detectors are in `academy_run::Judge`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Two thumbs down for a moment.
    Thumbs,
    /// Slide the band.
    Slide,
    /// The first bounce.
    Bounce,
    /// A ball out of the top.
    OutTop,
    /// An incoming ball, stopped.
    StopArrival,
    /// Watch, then press the button.
    Ack,
    /// Bounce fast balls.
    FastBounce,
    /// A fast shot off a short, taut band.
    Narrow,
    /// Bounces with an upward swing.
    Swing,
    /// A bounce out through the lit top segment (a closed top: the ball's roof hit).
    TiltOut,
    /// Catch balls.
    Catch,
    /// Catch low, then save the ball from sinking.
    SaveSink,
    /// Catch and fire out of the top (a closed top: the fired ball reaches the roof).
    FireOut,
    /// One power shot.
    Power,
    /// Catch and fire through the lit segment.
    FireLit,
    /// Fire with a full charge.
    Charged,
    /// Strong pulls that don't snap.
    StrongPulls,
    /// Bounce with a wide band that doesn't snap.
    WideBounce,
    /// Snap, then re-form and bounce within a few seconds.
    AfterSnap,
    /// Overcharge the band.
    Energise,
    /// Split balls.
    Split,
    /// Both halves of a split out through the top, on the lit side.
    SplitSide,
    /// A shot bent by the well, out of the top.
    Wells,
    /// A shot banked off a bumper, out of the top.
    Bumpers,
    /// A return bent round the well or banked off a bumper (either counts).
    Field,
    /// A ball into the open dimension hole.
    Hole,
    /// A ball to the named lane.
    LaneTarget,
    /// Wait for a player to go out, then send a ball to the named lane.
    LanesChange,
    /// Climb challenge: send balls through the target rings.
    Targets,
    /// Bounces in a row without a miss (a miss starts over).
    Rally,
    /// Climb challenge: stay alive while balls rain in (the count is whole seconds).
    Survive,
    /// Climb challenge: a ring hit counts only after a well bent the ball or a bumper banked it.
    Curve,
    /// Climb challenge: a ring hit counts only after the ball came off a side wall.
    BankWall,
    /// Climb challenge: a ring hit counts only after the ball came off a bumper.
    BankBumper,
    /// Stop balls arriving from other players.
    Arrivals,
    /// Stop or bounce balls while the ghost's bumper is there.
    GhostBumper,
}

/// What the top edge is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Top {
    /// A wall: a ball that reaches it comes back.
    Wall,
    /// A wall drawn as three target thirds, one lit (the Aim lesson).
    WallThirds,
    /// One open lane, to "the other player".
    Open,
    /// One open lane drawn as three target segments, one lit.
    Thirds,
    /// One open lane drawn as two halves, one lit.
    Halves,
    /// Three lanes, one per named practice player.
    Lanes3,
    /// One open lane drawn as `n` (odd, 3 to 9) target segments, one lit (Climb precision).
    Segments(u8),
}

impl Top {
    /// Is the top a closed wall (a ball that reaches it comes back)?
    pub fn is_roof(self) -> bool {
        matches!(self, Top::Wall | Top::WallThirds)
    }
}

/// How the field is set up for a lesson.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Setup {
    /// Ball time scale in tenths (5 = 50% speed, the slowest: slow motion).
    pub handicap: u8,
    /// The top edge.
    pub top: Top,
    /// A gravity well (a fixed planet) in the middle of the field.
    pub well: bool,
    /// A bumper dropped by a stand-in ghost (re-dropped when it expires).
    pub bumpers: bool,
    /// The dimension hole, opening early and often.
    pub hole: bool,
    /// A stand-in ghost drops a bumper now and then.
    pub ghost: bool,
}

/// How balls are fed in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Feed {
    /// No balls.
    None,
    /// One ball at a time at this speed, aimed near the band.
    Serve { speed: f32, warn: bool },
    /// One ball at a time, `from` + `step` x (balls served so far), up to `to`.
    Ramp { from: f32, step: f32, to: f32 },
    /// A ball comes in when the band snaps (After a snap).
    OnSnap { speed: f32 },
    /// Balls sent by the practice players, in turn, each with a warning.
    Arrivals,
    /// Balls rain in whatever is on the field: one every `first` seconds at the start,
    /// every `last` seconds `over` seconds later (Climb survive), at `speed`.
    Rain { first: f32, last: f32, over: f32, speed: f32 },
}

/// How a lesson is laid out on the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// The player's field alone (the Rally, and the Climb challenges).
    Solo,
    /// Split screen: the demo above the player's field (ceiling 1.0), then the ceiling rises and
    /// the player does one alone.
    Split,
    /// The demo plays full screen for one loop, then the player's full-height field.
    WatchThenDo,
    /// The demo only, full height, one loop. No challenge.
    Watch,
}

/// One lesson.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lesson {
    /// 1-based, in order across the whole Academy.
    pub id: u8,
    /// Chapter, 1-based.
    pub chapter: u8,
    pub title: &'static str,
    /// The teach line (9 words at most).
    pub teach: &'static str,
    /// The challenge line, before its counter (6 words at most). A Watch lesson's second line.
    pub ask: &'static str,
    /// A line for before the first ball ("Two thumbs down."). Empty: the first ball comes at once.
    pub pre: &'static str,
    pub kind: Kind,
    /// How many times the challenge must be met (alone: in Split lessons it is one in the split
    /// and one alone, whatever this says).
    pub goal: u8,
    /// The challenge's main threshold (speed, width, swing, charge: see its detector).
    pub thr: f32,
    /// A second threshold.
    pub thr2: f32,
    pub setup: Setup,
    pub feed: Feed,
    /// The right action, driving the demo and the tests.
    pub skill: Skill,
    /// What the demo does, round by round, when it differs from `skill` (the Snaps lesson).
    pub demo: &'static [Skill],
    /// Seconds one loop of the demo runs (Watch and WatchThenDo): all of its rounds.
    pub demo_secs: f32,
    pub format: Format,
}

/// What a chapter end card links to besides Next and Done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    None,
    /// The matching Training drill(s).
    Drills(&'static [DrillKind]),
    /// A practice game.
    Practice,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chapter {
    pub id: u8,
    pub name: &'static str,
    /// What was learnt, in one line (the chapter card).
    pub learnt: &'static str,
    pub link: Link,
}

pub const CHAPTERS: [Chapter; 4] = [
    Chapter { id: 1, name: "Control", learnt: "Close thumbs catch, a solid line returns it, and a tilt aims it.", link: Link::None },
    Chapter { id: 2, name: "Catch and fire", learnt: "You can catch, hold, charge and fire a ball, and keep the band from snapping.", link: Link::Drills(&[DrillKind::Catch, DrillKind::Fire, DrillKind::Snap]) },
    Chapter { id: 3, name: "The field", learnt: "Wells bend a shot, bumpers bank it, a split makes two, and the hole sends it to everyone.", link: Link::Drills(&[DrillKind::Split]) },
    Chapter {
        id: 4,
        name: "Playing with others",
        learnt: "Each lane is a player. Balls come in from the top; a red arrow is a POWER ball. Miss one, lose a life. Players who are out drop bumpers.",
        link: Link::Practice,
    },
];

/// Slow motion (handicap 5) with a closed top: chapters 1 to 3.
const SLOW: Setup = Setup { handicap: 5, top: Top::Wall, well: false, bumpers: false, hole: false, ghost: false };
/// Chapter 4 runs at 80%, no tag.
const LANES: Setup = Setup { handicap: 8, top: Top::Lanes3, well: false, bumpers: false, hole: false, ghost: false };

pub(crate) const NO_SKILL: Skill = Skill::track(0.38, 0.5);
/// Climb's lessons are built from this (`..Lesson::BASE`).
pub const BASE: Lesson = Lesson {
    id: 0,
    chapter: 1,
    title: "",
    teach: "",
    ask: "",
    pre: "",
    kind: Kind::Ack,
    goal: 1,
    thr: 0.0,
    thr2: 0.0,
    setup: SLOW,
    feed: Feed::None,
    skill: NO_SKILL,
    demo: &[],
    demo_secs: 0.0,
    format: Format::Split,
};

/// The Snaps lesson's three rounds: a pull too fast, a hold too long, a stretch too wide.
const SNAP_ROUNDS: [Skill; 3] = [Skill::catcher(0.3).firing(5.0), Skill::catcher(1.0), Skill::snapper().waiting(1.0)];

/// A plain serve.
const SERVE: Feed = Feed::Serve { speed: 0.9, warn: false };

/// Ids the screen treats specially (the lesson table is the source of truth for the rest).
pub const L_CATCH: u8 = 1;
pub const L_RALLY: u8 = 4;
/// "Snaps": watch only, three rounds.
pub const L_SNAPS: u8 = 7;
/// "The hole": watch only.
pub const L_HOLE: u8 = 10;
/// The last lesson (Lanes).
pub const L_LANES: u8 = 11;

/// All 11 lessons.
pub const LESSONS: [Lesson; 11] = [
    // ── Chapter 1: Control ───────────────────────────────────────────────────
    Lesson { id: 1, chapter: 1, title: "Catch", teach: "Thumbs close: a soft band. It catches.", ask: "Catch a ball", pre: "Two thumbs down.", kind: Kind::Catch, setup: SLOW, feed: SERVE, skill: Skill::catcher(0.5), format: Format::Split, ..BASE },
    Lesson { id: 2, chapter: 1, title: "Return", teach: "Thumbs apart: a solid line. It bounces back.", ask: "Bounce a ball back", kind: Kind::Bounce, setup: SLOW, feed: SERVE, skill: Skill::track(0.38, 0.5), format: Format::Split, ..BASE },
    Lesson { id: 3, chapter: 1, title: "Aim", teach: "One thumb higher tilts it. Aim for the light.", ask: "Hit the lit third", kind: Kind::TiltOut, setup: Setup { top: Top::WallThirds, ..SLOW }, feed: SERVE, skill: Skill::track(0.38, 0.4).aimed(), format: Format::Split, ..BASE },
    Lesson { id: 4, chapter: 1, title: "Rally", teach: "Keep it going. Three in a row.", ask: "Three in a row", kind: Kind::Rally, goal: 3, setup: SLOW, feed: SERVE, skill: Skill::track(0.38, 0.5), format: Format::Solo, ..BASE },
    // ── Chapter 2: Catch and fire ────────────────────────────────────────────
    Lesson { id: 5, chapter: 2, title: "Fire", teach: "Catch it, then pull apart to fire.", ask: "Catch, then fire", kind: Kind::FireOut, setup: SLOW, feed: SERVE, skill: Skill::catcher(0.4).firing(0.7), format: Format::Split, ..BASE },
    Lesson { id: 6, chapter: 2, title: "Charge", teach: "Hold it a moment. It glows, then fire.", ask: "Fire a charged shot", kind: Kind::Charged, thr: 0.9, setup: SLOW, feed: SERVE, skill: Skill::catcher(1.55).firing(0.7), format: Format::Split, ..BASE },
    Lesson { id: 7, chapter: 2, title: "Snaps", teach: "Too fast, too long or too wide: it snaps.", ask: "Bring thumbs in to fix it", kind: Kind::StrongPulls, thr: 0.7, setup: SLOW, feed: Feed::Serve { speed: 2.2, warn: false }, skill: Skill::snapper(), demo: &SNAP_ROUNDS, demo_secs: 13.5, format: Format::Watch, ..BASE },
    // ── Chapter 3: The field ─────────────────────────────────────────────────
    Lesson { id: 8, chapter: 3, title: "Wells and bumpers", teach: "Wells bend the ball. Bumpers bounce it.", ask: "Bend it or bank it", kind: Kind::Field, thr: 22.0, setup: Setup { well: true, bumpers: true, ..SLOW }, feed: SERVE, skill: Skill::track(0.38, 0.5).aimed(), demo_secs: 7.6, format: Format::WatchThenDo, ..BASE },
    Lesson { id: 9, chapter: 3, title: "Split", teach: "Pinch and hold till it crackles, then hit.", ask: "Split a ball", kind: Kind::Split, setup: SLOW, feed: SERVE, skill: Skill::pinch(), demo_secs: 5.0, format: Format::WatchThenDo, ..BASE },
    Lesson { id: 10, chapter: 3, title: "The hole", teach: "In the hole, out on everyone else's screen.", ask: "", kind: Kind::Hole, setup: Setup { hole: true, top: Top::Open, ..SLOW }, feed: SERVE, skill: Skill::track(0.38, 0.5).aimed(), demo_secs: 8.4, format: Format::Watch, ..BASE },
    // ── Chapter 4: Playing with others ───────────────────────────────────────
    Lesson { id: 11, chapter: 4, title: "Lanes", teach: "Each lane at the top is a player.", ask: "Send balls to the named player", kind: Kind::LaneTarget, goal: 2, setup: LANES, feed: SERVE, skill: Skill::track(0.38, 0.5).aimed(), demo_secs: 6.0, format: Format::WatchThenDo, ..BASE },
];

/// The lesson with this id (1-based).
pub fn lesson(id: u8) -> Option<&'static Lesson> {
    LESSONS.get((id as usize).wrapping_sub(1))
}

/// The lessons of chapter `ch` (1-based).
pub fn chapter_lessons(ch: u8) -> impl Iterator<Item = &'static Lesson> {
    LESSONS.iter().filter(move |l| l.chapter == ch)
}

/// The chapter record.
pub fn chapter(ch: u8) -> Option<&'static Chapter> {
    CHAPTERS.get((ch as usize).wrapping_sub(1))
}

impl Lesson {
    /// Is this a watch-only lesson (no field challenge)?
    pub fn is_ack(&self) -> bool {
        self.format == Format::Watch
    }

    /// Does a demo copy of the lesson play (above the player's field, or full screen first)?
    pub fn has_demo(&self) -> bool {
        self.format != Format::Solo
    }

    /// Does the lesson run in slow motion (handicap 5, the SLOW MOTION tag)?
    pub fn slow(&self) -> bool {
        self.setup.handicap <= 5
    }

    /// The first lesson of the chapter after this one's, if any.
    pub fn next(&self) -> Option<&'static Lesson> {
        lesson(self.id + 1)
    }

    /// True when this is the last lesson of its chapter.
    pub fn ends_chapter(&self) -> bool {
        self.next().is_none_or(|n| n.chapter != self.chapter)
    }

    /// The scripted pilot's mode (tests).
    pub fn pilot_mode(&self) -> Mode {
        self.skill.mode
    }

    /// The demo's skills, one per round (the lesson's own right action when it has no others).
    pub fn demo_rounds(&self) -> Vec<Skill> {
        if self.demo.is_empty() {
            vec![self.skill]
        } else {
            self.demo.to_vec()
        }
    }
}

/// The version of `academy.json` this build writes.
pub const PROGRESS_VERSION: u32 = 3;

/// Progress files before lesson ids were renumbered (0.8.0 and 0.8.1) have no version, or 1.
fn legacy_version() -> u32 {
    1
}

/// The Academy was tightened in 0.8.2 (33 lessons became 23). Each v2 lesson, with the old
/// lessons (0.8.0 and 0.8.1 ids) it replaces: a v2 lesson is done when any of them was.
/// Old lessons unlock in order, so the done set stays a prefix.
const FROM_V1: [&[u8]; 23] = [
    &[1], &[2], &[3, 4], &[5], &[6, 7],
    &[8, 9], &[10], &[11],
    &[12], &[13], &[14, 15, 16], &[17],
    &[18], &[19, 20], &[21],
    &[22, 23, 24], &[25],
    &[26], &[27], &[28],
    &[29, 30], &[31, 32], &[33],
];

/// Academy 3 (0.8.4) cut 23 lessons to 11. Each new lesson, with the 0.8.2 (v2) lessons that
/// cover it: a new lesson is done when any of them was. v2 ids: 1 Thumbs, 2 Slide, 3 Bounce it
/// out, 4 Stop a ball, 5 Lives, 6 Narrow, 7 Swing, 8 Aim with tilt, 9 Catch, 10 Don't drop,
/// 11 Fire, 12 Charge, 13 Too fast, 14 Two more snaps, 15 After a snap, 16 Energise and split,
/// 17 They join back, 18 Wells, 19 Bumpers, 20 Hole, 21 Lanes, 22 Arrivals, 23 Ghosts.
const FROM_V2: [&[u8]; 11] = [
    &[9],            // 1 Catch
    &[3],            // 2 Return
    &[8],            // 3 Aim
    &[4],            // 4 Rally
    &[11],           // 5 Fire
    &[12],           // 6 Charge
    &[13, 14, 15],   // 7 Snaps
    &[18, 19],       // 8 Wells and bumpers
    &[16, 17],       // 9 Split
    &[20],           // 10 The hole
    &[21, 22, 23],   // 11 Lanes
];

/// A finished v2 chapter also finishes the new lessons that replace it (the old chapter 1 is
/// the new Control chapter, so its Aim comes with it). Index = v2 chapter - 1.
const CH_FROM_V2: [&[u8]; 7] = [
    &[1, 2, 3, 4], // Basics -> Control
    &[2, 3],       // Bouncing like a pro -> Return, Aim
    &[1, 5, 6],    // Catch and fire -> Catch, Fire, Charge
    &[7],          // Don't snap -> Snaps
    &[9],          // Energise and split -> Split
    &[8, 10],      // The battlefield -> Wells and bumpers, The hole
    &[11],         // Playing with others -> Lanes
];

/// The v2 lessons of each v2 chapter (ids), for [`CH_FROM_V2`].
const V2_CHAPTERS: [&[u8]; 7] = [
    &[1, 2, 3, 4, 5],
    &[6, 7, 8],
    &[9, 10, 11, 12],
    &[13, 14, 15],
    &[16, 17],
    &[18, 19, 20],
    &[21, 22, 23],
];

/// Which lessons are done. Saved as `academy.json` in the data dir.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AcademyProgress {
    /// 3 = the Academy 3 lesson ids (0.8.4). 2 = 0.8.2, 1 (or none) = 0.8.0 and 0.8.1: older
    /// files are migrated by [`AcademyProgress::load`]; a newer one is left alone.
    #[serde(default = "legacy_version")]
    pub version: u32,
    /// Ids of finished lessons.
    pub done: BTreeSet<u8>,
    /// Set by [`AcademyProgress::load`] when the file on disk could not be read and could not
    /// be set aside either: [`AcademyProgress::save`] then refuses. Never saved.
    #[serde(skip)]
    pub(crate) save_blocked: bool,
}

impl Default for AcademyProgress {
    fn default() -> Self {
        AcademyProgress { version: PROGRESS_VERSION, done: BTreeSet::new(), save_blocked: false }
    }
}

impl AcademyProgress {
    pub const FILE: &'static str = "academy.json";

    /// Load `academy.json`. A missing file is a fresh start. A file that reads but does not
    /// parse is moved aside (`academy.json.bad`, then `.bad.1`, ...: never over an earlier
    /// one) and replaced by a fresh start; if it cannot be moved, the fresh start refuses to
    /// save, so the file is never written over. A file that exists but cannot be READ (an I/O
    /// error other than not-found) is not moved at all: it stays exactly where it is, and the
    /// fresh start refuses to save for this run. A file from an older build is translated to
    /// the current lesson ids: what was finished stays finished.
    ///
    /// A file from a NEWER build is never read as this build's ids (they may mean other
    /// lessons, or the schema may not even parse): the `version` is read first, on its own, and
    /// the progress shown is empty, with the newer version kept in memory so [`save`] refuses
    /// to write over the file.
    ///
    /// [`save`]: AcademyProgress::save
    pub fn load(dir: &Path) -> AcademyProgress {
        Self::load_with(dir, crate::platform::data_dir::set_aside)
    }

    /// [`AcademyProgress::load`], with the step that sets a bad file aside passed in (so a test
    /// can make it fail).
    fn load_with(dir: &Path, set_aside: impl Fn(&Path) -> Option<std::path::PathBuf>) -> AcademyProgress {
        let path = dir.join(Self::FILE);
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return AcademyProgress::default(),
            Err(e) => {
                // Not set aside: a file that cannot be read is left exactly where it is.
                log::warn!("academy.json could not be read ({e}); progress will not be saved this run");
                return AcademyProgress { save_blocked: true, ..AcademyProgress::default() };
            }
        };
        if let Some(v) = serde_json::from_slice::<serde_json::Value>(&bytes).ok().and_then(|j| j.get("version").and_then(|v| v.as_u64())) {
            if v > PROGRESS_VERSION as u64 {
                log::warn!("academy.json is from a newer version ({v}); showing no progress and leaving the file alone");
                return AcademyProgress { version: u32::try_from(v).unwrap_or(u32::MAX), ..AcademyProgress::default() };
            }
        }
        match serde_json::from_slice::<AcademyProgress>(&bytes) {
            Ok(p) => p.migrated(),
            Err(e) => {
                // Where it failed, never what it said.
                log::warn!("academy.json is corrupt ({:?} at line {}, column {})", e.classify(), e.line(), e.column());
                Self::fresh_after_failure(&path, set_aside)
            }
        }
    }

    /// A fresh start for a `path` that exists but could not be used: the file is set aside, or,
    /// if that fails, left where it is and the fresh start is barred from saving.
    fn fresh_after_failure(path: &Path, set_aside: impl Fn(&Path) -> Option<std::path::PathBuf>) -> AcademyProgress {
        if set_aside(path).is_some() {
            log::warn!("academy.json set aside and progress reset");
            AcademyProgress::default()
        } else {
            log::warn!("academy.json could not be moved aside; progress will not be saved this run");
            AcademyProgress { save_blocked: true, ..AcademyProgress::default() }
        }
    }

    /// This progress is from a newer build's file: shown empty, and never saved.
    pub fn is_from_newer_version(&self) -> bool {
        self.version > PROGRESS_VERSION
    }

    /// This progress in the current lesson ids (v1 goes v1 -> v2 -> v3). A file from a newer
    /// build is returned as it is: its ids mean something else, so none are dropped or renamed.
    pub fn migrated(mut self) -> AcademyProgress {
        if self.is_from_newer_version() {
            return self;
        }
        if self.version < 2 {
            let old = std::mem::take(&mut self.done);
            self.done = FROM_V1.iter().enumerate().filter(|(_, from)| from.iter().any(|id| old.contains(id))).map(|(i, _)| i as u8 + 1).collect();
            self.version = 2;
        }
        if self.version < 3 {
            let old = std::mem::take(&mut self.done);
            let mut new: BTreeSet<u8> = FROM_V2.iter().enumerate().filter(|(_, from)| from.iter().any(|id| old.contains(id))).map(|(i, _)| i as u8 + 1).collect();
            for (c, ids) in V2_CHAPTERS.iter().enumerate() {
                if ids.iter().all(|id| old.contains(id)) {
                    new.extend(CH_FROM_V2[c].iter().copied());
                }
            }
            self.done = new;
            self.version = 3;
        }
        self.done.retain(|id| lesson(*id).is_some());
        self
    }

    /// Save atomically; progress is never worth a crash, so failures are logged. A progress
    /// read from a newer build's file is never written back over it.
    pub fn save(&self, dir: &Path) {
        if self.save_blocked {
            log::warn!("academy.json could not be read; leaving it alone");
            return;
        }
        if self.is_from_newer_version() {
            log::warn!("academy.json is from a newer version ({}); leaving it alone", self.version);
            return;
        }
        let Ok(bytes) = serde_json::to_vec_pretty(self) else { return };
        if let Err(e) = super::solo::atomic_write(&dir.join(Self::FILE), &bytes) {
            log::warn!("could not save academy progress: {e}");
        }
    }

    pub fn is_done(&self, id: u8) -> bool {
        self.done.contains(&id)
    }

    /// Lessons open in order: every lesson before this one is done (so within a
    /// chapter in order, and each chapter once the one before it is finished).
    pub fn unlocked(&self, id: u8) -> bool {
        lesson(id).is_some() && (1..id).all(|i| self.is_done(i))
    }

    /// Mark a lesson done. Returns true when it was new.
    pub fn complete(&mut self, id: u8) -> bool {
        lesson(id).is_some() && self.done.insert(id)
    }

    /// The first lesson not done yet (the last one, once all are).
    pub fn current(&self) -> u8 {
        (1..=LESSONS.len() as u8).find(|i| !self.is_done(*i)).unwrap_or(LESSONS.len() as u8)
    }

    /// Chapter `ch` can be entered: the one before it is finished.
    pub fn chapter_unlocked(&self, ch: u8) -> bool {
        chapter_lessons(ch).next().is_some_and(|l| self.unlocked(l.id))
    }

    /// Every lesson of the chapter is done.
    pub fn chapter_done(&self, ch: u8) -> bool {
        chapter_lessons(ch).all(|l| self.is_done(l.id))
    }

    /// Lessons of chapter `ch` done, and how many it has.
    pub fn chapter_ticks(&self, ch: u8) -> (usize, usize) {
        let total = chapter_lessons(ch).count();
        (chapter_lessons(ch).filter(|l| self.is_done(l.id)).count(), total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(s: &str) -> usize {
        s.split_whitespace().count()
    }

    /// A fresh scratch dir for one test.
    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("twang-academy-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Write `json` as `academy.json` in `dir` and load it.
    fn load(dir: &std::path::Path, json: &str) -> AcademyProgress {
        std::fs::write(dir.join(AcademyProgress::FILE), json).unwrap();
        AcademyProgress::load(dir)
    }

    fn ids(p: &AcademyProgress) -> Vec<u8> {
        p.done.iter().copied().collect()
    }

    fn v2(done: &[u8]) -> String {
        let ids: Vec<String> = done.iter().map(|i| i.to_string()).collect();
        format!("{{\"version\":2,\"done\":[{}]}}", ids.join(","))
    }

    #[test]
    fn the_table_is_in_order_and_complete() {
        assert_eq!(LESSONS.len(), 11);
        assert_eq!(CHAPTERS.len(), 4);
        for (i, l) in LESSONS.iter().enumerate() {
            assert_eq!(l.id as usize, i + 1, "ids run 1..");
            assert!(chapter(l.chapter).is_some());
            assert!(!l.title.is_empty() && !l.teach.is_empty(), "lesson {}", l.id);
            assert!(words(l.teach) <= 9, "lesson {}: teach line over nine words", l.id);
            assert!(words(l.ask) <= 6, "lesson {}: ask line over six words", l.id);
            assert!(l.is_ack() || !l.ask.is_empty(), "lesson {} has a challenge line", l.id);
            assert!(l.format == Format::Solo || l.has_demo());
            // Watch and watch-first lessons say how long a loop of the demo runs.
            if matches!(l.format, Format::Watch | Format::WatchThenDo) {
                assert!(l.demo_secs >= 4.0, "lesson {}", l.id);
            }
        }
        // Chapters are contiguous and in order, and none is empty.
        let mut last = 1;
        for l in &LESSONS {
            assert!(l.chapter == last || l.chapter == last + 1);
            last = l.chapter;
        }
        for c in &CHAPTERS {
            assert!(chapter_lessons(c.id).count() >= 1);
            assert!(chapter_lessons(c.id).last().unwrap().ends_chapter());
        }
        // Only Snaps and The hole are watch only.
        let acks: Vec<u8> = LESSONS.iter().filter(|l| l.is_ack()).map(|l| l.id).collect();
        assert_eq!(acks, vec![L_SNAPS, L_HOLE]);
        // Chapters 1 to 3 are slow motion (handicap 5, the floor); chapter 4 is not.
        assert!(LESSONS.iter().all(|l| l.slow() == (l.chapter <= 3)));
        assert!(LESSONS.iter().filter(|l| l.chapter <= 3).all(|l| l.setup.handicap == 5));
        assert_eq!(lesson(L_LANES).unwrap().setup.handicap, 8);
        // The split lessons: the first four of chapter 1 bar the Rally, Fire and Charge.
        let split: Vec<u8> = LESSONS.iter().filter(|l| l.format == Format::Split).map(|l| l.id).collect();
        assert_eq!(split, vec![1, 2, 3, 5, 6]);
        // The chapter 4 card carries the arrivals, lives and ghosts lines.
        let c4 = chapter(4).unwrap().learnt;
        assert!(c4.contains("POWER") && c4.contains("lose a life") && c4.contains("drop bumpers"));
    }

    #[test]
    fn lessons_unlock_in_order_and_chapters_in_order() {
        let mut p = AcademyProgress::default();
        assert!(p.unlocked(1) && !p.unlocked(2));
        assert!(p.chapter_unlocked(1) && !p.chapter_unlocked(2));
        assert_eq!(p.current(), 1);
        for id in 1..=4 {
            assert!(p.complete(id));
        }
        assert!(!p.complete(4), "a repeat is not new");
        assert!(p.chapter_done(1) && p.chapter_unlocked(2) && p.unlocked(5) && !p.unlocked(6));
        assert!(!p.chapter_unlocked(3));
        assert_eq!(p.current(), 5);
        // A gap locks everything after it, whatever else is done.
        p.done.insert(8);
        assert!(p.unlocked(5) && !p.unlocked(8));
        assert!(!p.unlocked(9) && !p.chapter_unlocked(3));
        assert_eq!(p.chapter_ticks(1), (4, 4));
        assert!(!p.complete(12), "there is no lesson 12");
    }

    /// A v2 save (the 23-lesson Academy of 0.8.2) keeps what it had finished, in the new ids.
    #[test]
    fn a_v2_save_keeps_what_was_finished() {
        let dir = scratch("v2");
        // Chapter 1 (Basics) done: the new chapter 1 is done, and no more.
        let p = load(&dir, &v2(&[1, 2, 3, 4, 5]));
        assert_eq!(p.version, 3);
        assert!(p.chapter_done(1) && !p.is_done(5), "{:?}", p.done);
        assert_eq!(p.current(), 5);
        // Chapters 1 and 2 done, then chapter 3 up to Don't drop it: lands on Fire.
        let p = load(&dir, &v2(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]));
        assert!(p.chapter_done(1) && p.is_done(1), "{:?}", p.done);
        assert_eq!(p.current(), 5, "resumes at Fire, not before: {:?}", p.done);
        // Mid chapter 3 further on (Fire done, Charge not): lands on Charge.
        let p = load(&dir, &v2(&(1..=11).collect::<Vec<u8>>()));
        assert_eq!(ids(&p), vec![1, 2, 3, 4, 5]);
        assert_eq!(p.current(), 6);
        // Chapters 1 to 4 done (through After a snap): Catch, Fire, Charge and Snaps.
        let p = load(&dir, &v2(&(1..=15).collect::<Vec<u8>>()));
        assert_eq!(ids(&p), vec![1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(p.current(), 8);
        // One part of a merge is enough: old Wells alone is the new Wells and bumpers.
        let p = load(&dir, &v2(&[18]));
        assert_eq!(ids(&p), vec![8]);
        // Split was taught before the wells: finished and kept, though it now comes after them.
        let p = load(&dir, &v2(&(1..=17).collect::<Vec<u8>>()));
        assert_eq!(ids(&p), vec![1, 2, 3, 4, 5, 6, 7, 9]);
        assert_eq!(p.current(), 8, "the player is sent to the lesson they have not done");
        // Everything done is everything done, and the chapters finish one by one.
        let p = load(&dir, &v2(&(1..=23).collect::<Vec<u8>>()));
        assert!((1..=4).all(|c| p.chapter_done(c)) && p.done.len() == LESSONS.len());
        // Each old chapter, finished on its own, finishes the lessons that replace it, and nothing it
        // does not cover: (old chapters done, new lessons done).
        for (upto, want) in [(5u8, vec![1, 2, 3, 4]), (8, vec![1, 2, 3, 4]), (12, vec![1, 2, 3, 4, 5, 6]), (15, vec![1, 2, 3, 4, 5, 6, 7]), (20, vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10])] {
            let p = load(&dir, &v2(&(1..=upto).collect::<Vec<u8>>()));
            assert_eq!(ids(&p), want, "v2 chapters up to lesson {upto}");
        }
        // Saved again it is in the new ids, version 3, and loads as it is.
        p.save(&dir);
        let q = AcademyProgress::load(&dir);
        assert_eq!(q, p);
        assert_eq!(q.version, 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An empty v2 save, and one with ids that don't exist, are safe.
    #[test]
    fn a_v2_save_with_nothing_or_junk_loads() {
        let dir = scratch("v2-junk");
        let p = load(&dir, &v2(&[]));
        assert!(p.done.is_empty() && p.version == 3 && p.current() == 1);
        let p = load(&dir, &v2(&[99, 200]));
        assert!(p.done.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An `academy.json` written by 0.8.0 or 0.8.1 (33 lessons) goes v1 -> v2 -> v3 and keeps what it had.
    #[test]
    fn a_v1_save_still_loads_through_both_steps() {
        let dir = scratch("v1");
        let json = |ids: Vec<u8>| {
            let ids: Vec<String> = ids.iter().map(|i| i.to_string()).collect();
            format!("{{\"version\":1,\"done\":[{}]}}", ids.join(","))
        };
        // Chapters 1 and 2 finished, and chapter 3 up to old 14 "Fire" (15 "Pull faster" not yet).
        let p = load(&dir, &json((1..=14).collect()));
        assert_eq!(p.version, 3);
        assert!(p.chapter_done(1), "{:?}", p.done);
        assert!(p.is_done(5), "Fire stays finished: {:?}", p.done);
        assert!(!p.is_done(6) && p.current() == 6, "resumes at Charge: {:?}", p.done);
        // A file with no version at all is the old format too.
        let p = load(&dir, "{\"done\":[1,2,3,4,5,6,7]}");
        assert_eq!(p.version, 3);
        assert!(p.chapter_done(1), "old chapter 1 is the new one: {:?}", p.done);
        // The whole old Academy is the whole new one.
        let p = load(&dir, &json((1..=33).collect()));
        assert!((1..=4).all(|c| p.chapter_done(c)) && p.done.len() == LESSONS.len(), "{:?}", p.done);
        // Saved again, it is in the new ids and loads as it is.
        p.save(&dir);
        assert_eq!(AcademyProgress::load(&dir), p);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file from a build newer than this one is not touched: the progress shown is empty (its ids
    /// are not read as ours), the file is never rewritten, whether or not it parses as ours.
    #[test]
    fn a_file_from_a_future_version_is_left_alone() {
        let dir = scratch("future");
        let text = "{\"version\":4,\"done\":[1,2,3,40,99],\"extra\":{\"a\":1}}";
        let p = load(&dir, text);
        assert_eq!(p.version, 4, "the newer version is kept in memory");
        assert!(p.done.is_empty() && p.current() == 1, "its ids are not read as v3 ids: {:?}", p.done);
        assert!(p.is_from_newer_version());
        // Saving does not overwrite it.
        let mut p = p;
        p.complete(1);
        p.save(&dir);
        assert_eq!(std::fs::read_to_string(dir.join(AcademyProgress::FILE)).unwrap(), text);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A newer schema that today's struct cannot parse (`done` is a map) is still frozen, not "corrupt".
    #[test]
    fn a_future_file_whose_schema_does_not_parse_is_not_overwritten() {
        let dir = scratch("future-schema");
        let text = "{\"version\":5,\"done\":{\"catch\":true,\"return\":false}}";
        let p = load(&dir, text);
        assert!(p.is_from_newer_version() && p.done.is_empty());
        let mut p = p;
        p.complete(1);
        p.save(&dir);
        assert_eq!(std::fs::read_to_string(dir.join(AcademyProgress::FILE)).unwrap(), text, "not rewritten");
        // Genuine junk (not JSON, or no version) is still a fresh start that may be saved over.
        let p = load(&dir, "not json");
        assert!(!p.is_from_newer_version() && p.version == PROGRESS_VERSION);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file that exists but cannot be READ is never moved and never saved over: it is left
    /// exactly where it is and the save is refused for this run.
    #[test]
    fn an_unreadable_file_is_left_in_place_and_never_saved_over() {
        let dir = scratch("unreadable");
        let file = dir.join(AcademyProgress::FILE);
        // Reading fails (a directory stands where the file should be): not "missing".
        std::fs::create_dir_all(&file).unwrap();
        std::fs::write(file.join("inside"), b"progress").unwrap();
        // Setting aside is never even tried for a read error.
        let mut p = AcademyProgress::load_with(&dir, |_| panic!("a file that cannot be read is not set aside"));
        assert!(p.save_blocked);
        p.complete(1);
        p.save(&dir);
        assert_eq!(std::fs::read(file.join("inside")).unwrap(), b"progress", "left as it was");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "nothing written beside it");
        // The same through the real loader: nothing is renamed to .bad.
        let p = AcademyProgress::load(&dir);
        assert!(p.save_blocked);
        assert!(file.is_dir() && !dir.join("academy.json.bad").exists());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "nothing set aside");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file that reads but does not parse is never saved over: set aside when it can be
    /// (and then a save works), left alone and the save refused when it cannot.
    #[test]
    fn a_corrupt_file_is_set_aside_or_left_alone() {
        let dir = scratch("corrupt");
        let file = dir.join(AcademyProgress::FILE);
        std::fs::create_dir_all(&dir).unwrap();
        // A corrupt file which cannot be moved is kept as it is; one which can is kept under the next free .bad name.
        std::fs::write(&file, b"not json").unwrap();
        let p = AcademyProgress::load_with(&dir, |_| None);
        assert!(p.save_blocked);
        p.save(&dir);
        assert_eq!(std::fs::read(&file).unwrap(), b"not json");
        let mut p = AcademyProgress::load(&dir);
        assert!(!p.save_blocked);
        assert!(!file.exists());
        assert_eq!(std::fs::read(dir.join("academy.json.bad")).unwrap(), b"not json");
        p.complete(1);
        p.save(&dir);
        assert_eq!(ids(&AcademyProgress::load(&dir)), vec![1]);
        std::fs::write(&file, b"not json either").unwrap();
        let _ = AcademyProgress::load(&dir);
        assert_eq!(std::fs::read(dir.join("academy.json.bad")).unwrap(), b"not json", "the earlier .bad is not replaced");
        assert_eq!(std::fs::read(dir.join("academy.json.bad.1")).unwrap(), b"not json either");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn progress_saves_resumes_and_old_or_corrupt_files_load() {
        let dir = scratch("basic");
        assert_eq!(AcademyProgress::load(&dir), AcademyProgress::default());
        let mut p = AcademyProgress::default();
        for id in [1, 2, 3, 99] {
            p.done.insert(id);
        }
        p.save(&dir);
        let q = AcademyProgress::load(&dir);
        assert_eq!(ids(&q), vec![1, 2, 3], "unknown ids are dropped");
        assert_eq!(q.current(), 4, "resumes at the first unfinished lesson");
        // An older file with fewer fields loads (serde defaults): no version is the v1 format, empty.
        std::fs::write(dir.join(AcademyProgress::FILE), b"{}").unwrap();
        assert_eq!(AcademyProgress::load(&dir), AcademyProgress::default());
        std::fs::write(dir.join(AcademyProgress::FILE), b"not json").unwrap();
        assert_eq!(AcademyProgress::load(&dir), AcademyProgress::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
