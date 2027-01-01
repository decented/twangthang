//! Solo play, as data: the Climb level table, the Endless skill ramp, and
//! `solo.json` (stars, bests, medals).
//!
//! Everything here is pure (no screens, no audio) so the rules can be tested
//! without a window. The screens in `ui/screens/{solo,climb,endless,training}`
//! only draw it and call [`SoloProgress`] when something happened.
//!
//! * **Climb**: 60 levels in six sectors (see [`super::levels`]); a level unlocks when
//!   the one before it is won. Every level starts on its 3-star tier and each slip (a
//!   goal conceded, a missed ball in a challenge) drops a tier: the stars are the tier
//!   you finish on ([`stars_for`]).
//! * **Endless**: [`endless_skill`] is the bot's skill after `goals` of yours and
//!   `secs` of play; [`endless_level`] is the "Lv N" on the HUD.
//! * **Drills**: best score and medal per [`DrillKind`].

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use twang_core::{ArcadeKind, DrillKind, Medal, MAX_SKILL};

// ─── Climb ──────────────────────────────────────────────────────────────────

pub use super::levels::{boss_name, is_boss, level, levels, Level, MatchSpec, Stage, Wells, LEVEL_COUNT};

/// The six bands of the map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sector {
    Orbit,
    Nebula,
    Singularity,
    Pulsar,
    Quasar,
    EventHorizon,
}

impl Sector {
    pub const ALL: [Sector; 6] = [Sector::Orbit, Sector::Nebula, Sector::Singularity, Sector::Pulsar, Sector::Quasar, Sector::EventHorizon];

    /// The sector a level (1-based) is in: 1-10, 11-20, ... 51-60.
    pub fn of(level: usize) -> Sector {
        Sector::ALL[super::levels::sector_index(level)]
    }

    /// 0-based position in [`Sector::ALL`].
    pub fn index(self) -> usize {
        Sector::ALL.iter().position(|s| *s == self).unwrap_or(0)
    }

    pub fn name(self) -> &'static str {
        match self {
            Sector::Orbit => "ORBIT",
            Sector::Nebula => "NEBULA",
            Sector::Singularity => "SINGULARITY",
            Sector::Pulsar => "PULSAR",
            Sector::Quasar => "QUASAR",
            Sector::EventHorizon => "EVENT HORIZON",
        }
    }

    /// First level (1-based) of the sector.
    pub fn first_level(self) -> usize {
        self.index() * super::levels::SECTOR_LEN + 1
    }

    /// Last level (the boss).
    pub fn last_level(self) -> usize {
        self.first_level() + super::levels::SECTOR_LEN - 1
    }

    /// Accent colour (0xRRGGBB).
    pub fn accent(self) -> u32 {
        match self {
            Sector::Orbit => 0x22d3ee,
            Sector::Nebula => 0xc084fc,
            Sector::Singularity => 0xff6a3d,
            Sector::Pulsar => 0x34d399,
            Sector::Quasar => 0xf472b6,
            Sector::EventHorizon => 0xf1f5f9,
        }
    }

    /// The one-card intro shown the first time the sector is reached: a headline and a sentence.
    pub fn intro(self) -> (&'static str, &'static str) {
        match self {
            Sector::Orbit => ("Welcome to the Climb", "Beat the bots, one level at a time. Some levels are challenges: no opponent, a clock and a goal. Start with slow balls."),
            Sector::Nebula => ("Gravity wells", "Wells bend every ball that comes near. Some come and go, some stay where they are. Use them."),
            Sector::Singularity => ("Space rocks", "Glowing rocks now sit in the field. They bounce any ball, yours and theirs. Bank a shot off them, or blast through with a hard one."),
            Sector::Pulsar => ("More balls", "Two balls, then three, at once. Wells and rocks stay in play, and some rocks start to drift."),
            Sector::Quasar => ("Fast and moving", "Balls come in fast, and some targets move. Be early."),
            Sector::EventHorizon => ("Everything", "Wells, drifting rocks, three balls, fast play, and Ace bots. This is the end of the Climb."),
        }
    }
}

/// Stars for a *won* level that conceded `conceded` goals.
pub fn stars_for(conceded: u32) -> u8 {
    match conceded {
        0 => 3,
        1 => 2,
        _ => 1,
    }
}

// ─── Endless ────────────────────────────────────────────────────────────────

/// Bot skill at the start of Endless.
pub const ENDLESS_START: f32 = 0.1;
/// Skill gained for every goal you score.
pub const ENDLESS_PER_GOAL: f32 = 0.05;
/// Skill gained every [`ENDLESS_TICK_SECS`] of play.
pub const ENDLESS_PER_TICK: f32 = 0.02;
/// Seconds between the time-based rises.
pub const ENDLESS_TICK_SECS: f32 = 45.0;
/// Your lives in Endless.
pub const ENDLESS_LIVES: u8 = 3;

/// Bot skill after `goals` scored by the player and `secs` of play: starts at
/// [`ENDLESS_START`], `+0.05` per goal, `+0.02` per whole 45 s, capped at Ace.
pub fn endless_skill(goals: u32, secs: f32) -> f32 {
    let ticks = (secs.max(0.0) / ENDLESS_TICK_SECS).floor();
    (ENDLESS_START + ENDLESS_PER_GOAL * goals as f32 + ENDLESS_PER_TICK * ticks).min(MAX_SKILL)
}

/// The "Lv N" shown on the HUD: 1 at the start, one more for every 0.05 of skill.
pub fn endless_level(skill: f32) -> u32 {
    let steps = ((skill - ENDLESS_START) / ENDLESS_PER_GOAL + 1e-3).floor().max(0.0);
    1 + steps as u32
}

/// The level at which the bot is at full Ace.
pub fn ace_level() -> u32 {
    endless_level(MAX_SKILL)
}

// ─── Persistence ────────────────────────────────────────────────────────────

/// Best result on one Climb level.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LevelRecord {
    /// 0 = not won yet.
    pub stars: u8,
    /// Fastest win, milliseconds of match time.
    pub best_ms: Option<u32>,
}

/// Endless bests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EndlessRecord {
    pub best_score: u32,
    /// Highest "Lv N" the bot reached.
    pub peak_level: u32,
}

/// Best score and medal of one drill (medal: 0 none, 1 bronze, 2 silver, 3 gold).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DrillRecord {
    pub best: u32,
    pub medal: u8,
}

/// The file version of a `solo.json` that has none: the 30-level Climb, which is not carried over.
fn first_version() -> u32 {
    1
}

/// Everything saved in `solo.json`.
///
/// Version 2 is the 60-level Climb. An older file (version 1, or none) loads with the
/// Climb reset to a fresh start (level 1 open) and its drill medals and Endless bests kept.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoloProgress {
    #[serde(default = "first_version")]
    pub version: u32,
    /// Sectors whose intro card has been shown (bit per sector).
    pub intro_seen: u8,
    /// One record per level; always [`LEVEL_COUNT`] long after loading.
    pub climb: Vec<LevelRecord>,
    pub endless: EndlessRecord,
    /// Keyed by [`drill_key`].
    pub drills: BTreeMap<String, DrillRecord>,
    /// Legacy unversioned keys and one key per game and compatible ruleset.
    /// Saves from before the Arcade have none and load fine.
    #[serde(default)]
    pub arcade: BTreeMap<String, u32>,
    /// Legacy keys retain their original values. Trial keys include a rules suffix.
    #[serde(default)]
    pub arcade_scoring: u8,
    /// Set by [`SoloProgress::load`] when the file on disk could not be read and could not
    /// be set aside either: [`SoloProgress::save`] then refuses, so the real file is not
    /// written over. Never saved.
    #[serde(skip)]
    pub(crate) save_blocked: bool,
}

/// File-wide scoring generation. Individual variants have their own revision.
pub const ARCADE_SCORING: u8 = 3;

/// The current file version.
pub const VERSION: u32 = 2;

impl Default for SoloProgress {
    fn default() -> Self {
        SoloProgress { version: VERSION, intro_seen: 0, climb: vec![LevelRecord::default(); LEVEL_COUNT], endless: EndlessRecord::default(), drills: BTreeMap::new(), arcade: BTreeMap::new(), arcade_scoring: ARCADE_SCORING, save_blocked: false }
    }
}

/// The key of a drill in `solo.json`.
pub fn drill_key(k: DrillKind) -> &'static str {
    match k {
        DrillKind::Catch => "catch",
        DrillKind::Fire => "fire",
        DrillKind::Snap => "snap",
        DrillKind::Split => "split",
        DrillKind::Lanes => "lanes",
        DrillKind::Handicap => "handicap",
    }
}

pub fn medal_to_u8(m: Medal) -> u8 {
    match m {
        Medal::None => 0,
        Medal::Bronze => 1,
        Medal::Silver => 2,
        Medal::Gold => 3,
    }
}

pub fn medal_from_u8(n: u8) -> Medal {
    match n {
        0 => Medal::None,
        1 => Medal::Bronze,
        2 => Medal::Silver,
        _ => Medal::Gold,
    }
}

/// What a finished Climb level changed (for the result screen's celebration).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClimbOutcome {
    pub won: bool,
    /// Stars earned this time (0 for a loss).
    pub stars: u8,
    /// Best stars now saved.
    pub best_stars: u8,
    pub new_best_stars: bool,
    pub new_best_time: bool,
    pub best_ms: Option<u32>,
    /// The next level just opened.
    pub unlocked_next: Option<usize>,
}

/// What a finished Endless run changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EndlessOutcome {
    pub score: u32,
    pub peak_level: u32,
    pub new_best_score: bool,
    pub new_best_peak: bool,
    pub reached_ace: bool,
}

/// What a finished drill changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrillOutcome {
    pub score: u32,
    pub medal: Medal,
    pub best: u32,
    pub new_best: bool,
    /// A better medal than ever before.
    pub new_medal: bool,
}

/// What a finished Arcade run changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArcadeOutcome {
    pub score: u32,
    /// The best after this run.
    pub best: u32,
    /// Beat the best before it (a first run with any points counts).
    pub new_best: bool,
}

/// What loading found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadNote {
    /// Read fine, or there was no file yet.
    Ok,
    /// The file could not be read as progress; it was moved here and progress reset.
    Reset(PathBuf),
    /// The file could not be read, or did not parse and could not be moved aside. Progress
    /// starts fresh, but it is not saved: the file is left exactly as it is.
    Unreadable,
}

impl SoloProgress {
    pub const FILE: &'static str = "solo.json";

    /// Load `solo.json` from `dir`. A missing file is a fresh start. A file that reads but
    /// does not parse is moved aside (`solo.json.bad`, then `.bad.1`, ...: never over an
    /// earlier one) and replaced by a fresh start: never an error, never a crash. If it
    /// cannot be moved aside the fresh start refuses to save ([`SoloProgress::save`]), so the
    /// file is never written over. A file that exists but cannot be READ (an I/O error other
    /// than not-found) is not moved at all: it stays exactly where it is, and the fresh start
    /// refuses to save for this run.
    ///
    /// A file from a NEWER build (a higher `version`) is never read as this build's data: the
    /// progress shown is empty, with the newer version kept in memory so [`SoloProgress::save`]
    /// refuses to write over the file (as for `academy.json`).
    pub fn load(dir: &Path) -> (SoloProgress, LoadNote) {
        Self::load_with(dir, crate::platform::data_dir::set_aside)
    }

    /// [`SoloProgress::load`], with the step that sets a bad file aside passed in (so a test
    /// can make it fail).
    fn load_with(dir: &Path, set_aside: impl Fn(&Path) -> Option<PathBuf>) -> (SoloProgress, LoadNote) {
        let path = dir.join(Self::FILE);
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (SoloProgress::default(), LoadNote::Ok),
            Err(e) => {
                // Not set aside: a file that cannot be read is left exactly where it is.
                log::warn!("solo.json could not be read ({e}); progress will not be saved this run");
                return (SoloProgress { save_blocked: true, ..SoloProgress::default() }, LoadNote::Unreadable);
            }
        };
        if let Some(v) = serde_json::from_slice::<serde_json::Value>(&bytes).ok().and_then(|j| j.get("version").and_then(|v| v.as_u64())) {
            if v > VERSION as u64 {
                log::warn!("solo.json is from a newer version ({v}); showing no progress and leaving the file alone");
                return (SoloProgress { version: u32::try_from(v).unwrap_or(u32::MAX), ..SoloProgress::default() }, LoadNote::Ok);
            }
        }
        match serde_json::from_slice::<SoloProgress>(&bytes) {
            Ok(mut p) => {
                p.sanitise();
                (p, LoadNote::Ok)
            }
            Err(e) => {
                // Where it failed, never what it said: the file holds the player's own progress.
                log::warn!("solo.json is corrupt ({:?} at line {}, column {})", e.classify(), e.line(), e.column());
                Self::fresh_after_failure(&path, set_aside)
            }
        }
    }

    /// A fresh profile for a `path` that exists but could not be used: the file is set aside,
    /// or, if that fails, left where it is and the fresh profile is barred from saving.
    fn fresh_after_failure(path: &Path, set_aside: impl Fn(&Path) -> Option<PathBuf>) -> (SoloProgress, LoadNote) {
        match set_aside(path) {
            Some(kept) => {
                log::warn!("solo.json moved to {} and progress reset", kept.display());
                (SoloProgress::default(), LoadNote::Reset(kept))
            }
            None => {
                log::warn!("solo.json could not be moved aside; progress will not be saved this run");
                (SoloProgress { save_blocked: true, ..SoloProgress::default() }, LoadNote::Unreadable)
            }
        }
    }

    /// This progress is from a newer build's file: shown empty, and never saved.
    pub fn is_from_newer_version(&self) -> bool {
        self.version > VERSION
    }

    /// Load, ignoring the note.
    pub fn load_or_default(dir: &Path) -> SoloProgress {
        Self::load(dir).0
    }

    /// Write `solo.json` atomically: a temp file in the same directory, flushed,
    /// then renamed over the old one, so a crash leaves the old file or the new one.
    /// Refused (an error, nothing written) for progress that [`SoloProgress::load`] could not
    /// read and could not set aside, and for progress from a newer build's file.
    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        if self.save_blocked {
            return Err(std::io::Error::other("solo.json could not be read, so it is left as it is"));
        }
        if self.is_from_newer_version() {
            return Err(std::io::Error::other(format!("solo.json is from a newer version ({}), so it is left alone", self.version)));
        }
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        atomic_write(&dir.join(Self::FILE), &bytes)
    }

    /// Save, logging a failure (progress is never worth a crash).
    pub fn save_best_effort(&self, dir: &Path) {
        if let Err(e) = self.save(dir) {
            log::warn!("could not save solo progress: {e}");
        }
    }

    /// Clamp whatever was read into a valid shape.
    fn sanitise(&mut self) {
        if self.arcade_scoring < ARCADE_SCORING {
            self.arcade_scoring = ARCADE_SCORING;
        }
        if self.version < VERSION {
            // The 30-level Climb is not carried over: start it afresh, keep the rest.
            self.climb = vec![LevelRecord::default(); LEVEL_COUNT];
            self.intro_seen = 0;
        }
        self.climb.resize(LEVEL_COUNT, LevelRecord::default());
        self.intro_seen &= (1u8 << Sector::ALL.len()) - 1;
        for r in &mut self.climb {
            r.stars = r.stars.min(3);
        }
        for d in self.drills.values_mut() {
            d.medal = d.medal.min(3);
        }
        self.version = VERSION;
    }

    /// Has the intro card of this sector been shown?
    pub fn intro_was_seen(&self, s: Sector) -> bool {
        self.intro_seen & (1 << s.index()) != 0
    }

    /// Note that the intro card of this sector has been shown.
    pub fn mark_intro_seen(&mut self, s: Sector) {
        self.intro_seen |= 1 << s.index();
    }

    /// Record for level `n` (1-based).
    pub fn level_record(&self, n: usize) -> LevelRecord {
        self.climb.get(n.wrapping_sub(1)).copied().unwrap_or_default()
    }

    /// Level 1 is open; every other one opens when the level before it is won.
    pub fn unlocked(&self, n: usize) -> bool {
        (1..=LEVEL_COUNT).contains(&n) && (n == 1 || self.level_record(n - 1).stars >= 1)
    }

    /// The level to offer next: the first one not won yet (the last, once all are).
    pub fn current_level(&self) -> usize {
        (1..=LEVEL_COUNT).find(|&n| self.level_record(n).stars == 0).unwrap_or(LEVEL_COUNT)
    }

    /// Total stars (out of 180).
    pub fn total_stars(&self) -> u32 {
        self.climb.iter().map(|r| r.stars as u32).sum()
    }

    /// Levels won.
    pub fn levels_won(&self) -> usize {
        self.climb.iter().filter(|r| r.stars > 0).count()
    }

    /// Record a finished Climb level. A loss changes nothing.
    pub fn record_climb(&mut self, n: usize, won: bool, conceded: u32, ms: u32) -> ClimbOutcome {
        self.record_level(n, won, stars_for(conceded), ms)
    }

    /// Record a finished level that earned `stars` (a loss changes nothing).
    pub fn record_level(&mut self, n: usize, won: bool, stars: u8, ms: u32) -> ClimbOutcome {
        let before = self.level_record(n);
        if !won || !(1..=LEVEL_COUNT).contains(&n) {
            return ClimbOutcome { won: false, stars: 0, best_stars: before.stars, new_best_stars: false, new_best_time: false, best_ms: before.best_ms, unlocked_next: None };
        }
        let stars = stars.clamp(1, 3);
        let rec = &mut self.climb[n - 1];
        let new_best_stars = stars > rec.stars;
        rec.stars = rec.stars.max(stars);
        let new_best_time = rec.best_ms.is_none_or(|b| ms < b);
        if new_best_time {
            rec.best_ms = Some(ms);
        }
        ClimbOutcome {
            won: true,
            stars,
            best_stars: rec.stars,
            new_best_stars,
            new_best_time,
            best_ms: rec.best_ms,
            unlocked_next: (n < LEVEL_COUNT && before.stars == 0).then_some(n + 1),
        }
    }

    /// Record a finished Endless run.
    pub fn record_endless(&mut self, score: u32, peak_level: u32) -> EndlessOutcome {
        let e = &mut self.endless;
        let new_best_score = score > e.best_score;
        let new_best_peak = peak_level > e.peak_level;
        e.best_score = e.best_score.max(score);
        e.peak_level = e.peak_level.max(peak_level);
        EndlessOutcome { score, peak_level, new_best_score, new_best_peak, reached_ace: peak_level >= ace_level() }
    }

    /// Record a finished drill.
    pub fn record_drill(&mut self, k: DrillKind, score: u32) -> DrillOutcome {
        let medal = k.medals().map_or(Medal::None, |m| m.medal(score));
        let rec = self.drills.entry(drill_key(k).to_string()).or_default();
        let new_best = score > rec.best;
        let new_medal = medal_to_u8(medal) > rec.medal;
        rec.best = rec.best.max(score);
        rec.medal = rec.medal.max(medal_to_u8(medal));
        DrillOutcome { score, medal, best: rec.best, new_best, new_medal }
    }

    pub fn arcade_total(&self) -> u64 {
        ArcadeKind::ALL.into_iter().map(|k| u64::from(self.arcade_best(k))).sum()
    }

    pub fn previous_arcade_total(&self) -> u64 {
        ArcadeKind::ALL.into_iter().map(|k| u64::from(self.arcade.get(k.key()).copied().unwrap_or(0))).sum()
    }

    fn arcade_key(k: ArcadeKind) -> String {
        match k {
            // Keep all six unchanged boards. Retain earlier Shatter
            // and Pile Up scores outside the total for the present rock rules.
            ArcadeKind::Pegs => "shatter@5".to_owned(),
            ArcadeKind::PileUp => "pileup@7".to_owned(),
            ArcadeKind::Fog => "nebula@1".to_owned(),
            _ => format!("{}@{ARCADE_SCORING}", k.board()),
        }
    }

    /// Record a finished Arcade run.
    pub fn record_arcade(&mut self, k: ArcadeKind, score: u32) -> ArcadeOutcome {
        let best = self.arcade.entry(Self::arcade_key(k)).or_insert(0);
        let new_best = score > *best;
        *best = (*best).max(score);
        ArcadeOutcome { score, best: *best, new_best }
    }

    /// The best score in an Arcade game (0 = not played, or never scored).
    pub fn arcade_best(&self, k: ArcadeKind) -> u32 {
        self.arcade.get(&Self::arcade_key(k)).copied().unwrap_or(0)
    }

    /// Arcade games with a score on the board.
    pub fn arcade_played(&self) -> usize {
        ArcadeKind::ALL.iter().filter(|&&k| self.arcade_best(k) > 0).count()
    }

    pub fn drill(&self, k: DrillKind) -> DrillRecord {
        self.drills.get(drill_key(k)).copied().unwrap_or_default()
    }

    pub fn drill_medal(&self, k: DrillKind) -> Medal {
        medal_from_u8(self.drill(k).medal)
    }

    /// Drills with any medal.
    pub fn medals_earned(&self) -> usize {
        DrillKind::ALL.iter().filter(|&&k| self.drill(k).medal > 0).count()
    }
}

/// Write `bytes` to `path` atomically (temp file next to it, fsync, rename).
pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.tmp"));
    let r = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// "1:05.3" for a match time in milliseconds.
pub fn fmt_time(ms: u32) -> String {
    // Round to a tenth first, then split into minutes and seconds, so 59.96 s is "1:00.0"
    // and never "0:60.0".
    let tenths = (ms as u64 + 50) / 100;
    format!("{}:{:02}.{}", tenths / 600, tenths % 600 / 10, tenths % 10)
}

#[cfg(test)]
mod tests {
    use super::*;
    use twang_core::BotTuning;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("twang-solo-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn sectors_cover_the_sixty_levels() {
        assert_eq!(LEVEL_COUNT, 60);
        assert_eq!(Sector::ALL.len(), 6);
        for (i, s) in Sector::ALL.iter().enumerate() {
            assert_eq!(s.first_level(), i * 10 + 1);
            assert_eq!(s.last_level(), i * 10 + 10);
            assert_eq!((Sector::of(s.first_level()), Sector::of(s.last_level())), (*s, *s));
            assert!(is_boss(s.last_level()) && boss_name(s.last_level()).is_some());
            assert!(!s.intro().0.is_empty() && !s.intro().1.is_empty());
        }
        // Six different accents.
        let mut a: Vec<u32> = Sector::ALL.iter().map(|s| s.accent()).collect();
        a.sort();
        a.dedup();
        assert_eq!(a.len(), 6);
        // Every bot skill in the table is on the bot curve.
        for l in levels() {
            if let Some(m) = l.as_match() {
                let _ = BotTuning::at_skill(m.skill);
                assert!(m.skill <= MAX_SKILL);
            }
        }
    }

    #[test]
    fn stars_follow_goals_conceded() {
        assert_eq!([0, 1, 2, 3, 9].map(stars_for), [3, 2, 1, 1, 1]);
    }

    #[test]
    fn endless_skill_ramp() {
        assert_eq!(endless_skill(0, 0.0), 0.1);
        assert!((endless_skill(1, 0.0) - 0.15).abs() < 1e-6);
        assert!((endless_skill(10, 0.0) - 0.6).abs() < 1e-5);
        // +0.02 on each whole 45 s, not before.
        assert!((endless_skill(0, 44.9) - 0.1).abs() < 1e-6);
        assert!((endless_skill(0, 45.0) - 0.12).abs() < 1e-6);
        assert!((endless_skill(0, 90.0) - 0.14).abs() < 1e-6);
        assert!((endless_skill(2, 100.0) - 0.24).abs() < 1e-6);
        // Capped at Ace, never beyond.
        assert_eq!(endless_skill(100, 10_000.0), MAX_SKILL);
        assert_eq!(endless_skill(23, 0.0), MAX_SKILL);
        // Monotone in both arguments.
        let mut prev = 0.0;
        for g in 0..40 {
            let s = endless_skill(g, g as f32 * 20.0);
            assert!(s >= prev);
            prev = s;
        }
    }

    #[test]
    fn endless_level_counts_steps_of_five_hundredths() {
        assert_eq!(endless_level(endless_skill(0, 0.0)), 1);
        assert_eq!(endless_level(endless_skill(1, 0.0)), 2);
        assert_eq!(endless_level(endless_skill(6, 0.0)), 7);
        assert_eq!(endless_level(endless_skill(0, 45.0)), 1, "time alone is slower than goals");
        assert_eq!(endless_level(endless_skill(0, 135.0)), 2);
        assert_eq!(endless_level(MAX_SKILL), ace_level());
        assert_eq!(ace_level(), 24);
    }

    #[test]
    fn unlocking_follows_wins() {
        let mut p = SoloProgress::default();
        assert!(p.unlocked(1) && !p.unlocked(2) && !p.unlocked(30));
        assert!(!p.unlocked(0) && !p.unlocked(61));
        assert_eq!(p.current_level(), 1);
        // A loss changes nothing.
        let o = p.record_climb(1, false, 3, 20_000);
        assert!(!o.won && !p.unlocked(2));
        // A win opens the next level, once.
        let o = p.record_climb(1, true, 0, 41_000);
        assert_eq!((o.stars, o.best_stars), (3, 3));
        assert!(o.new_best_stars && o.new_best_time);
        assert_eq!(o.unlocked_next, Some(2));
        assert!(p.unlocked(2) && !p.unlocked(3));
        assert_eq!(p.current_level(), 2);
        // Winning again keeps the better stars and time.
        let o = p.record_climb(1, true, 2, 50_000);
        assert_eq!((o.stars, o.best_stars), (1, 3));
        assert!(!o.new_best_stars && !o.new_best_time);
        assert_eq!(o.best_ms, Some(41_000));
        assert_eq!(o.unlocked_next, None);
        let o = p.record_climb(1, true, 0, 39_000);
        assert!(o.new_best_time && !o.new_best_stars);
        // Skipping ahead is impossible: level 5 stays locked until 4 is won.
        assert!(!p.unlocked(5));
        for n in 2..=4 {
            p.record_climb(n, true, 1, 60_000);
        }
        assert!(p.unlocked(5));
        assert_eq!(p.total_stars(), 3 + 2 * 3);
        assert_eq!(p.levels_won(), 4);
        // The last level has nothing after it.
        let o = p.record_climb(60, true, 0, 1);
        assert_eq!(o.unlocked_next, None);
    }

    #[test]
    fn drill_records_keep_the_best_and_flag_new_medals() {
        let mut p = SoloProgress::default();
        let m = DrillKind::Catch.medals().unwrap();
        let o = p.record_drill(DrillKind::Catch, m.silver);
        assert_eq!(o.medal, Medal::Silver);
        assert!(o.new_best && o.new_medal);
        let o = p.record_drill(DrillKind::Catch, m.bronze);
        assert!(!o.new_best && !o.new_medal);
        assert_eq!(o.best, m.silver);
        assert_eq!(p.drill_medal(DrillKind::Catch), Medal::Silver);
        let o = p.record_drill(DrillKind::Catch, m.gold);
        assert!(o.new_best && o.new_medal);
        assert_eq!(p.drill_medal(DrillKind::Fire), Medal::None);
        assert_eq!(p.medals_earned(), 1);
        let o = p.record_endless(12, 9);
        assert!(o.new_best_score && o.new_best_peak && !o.reached_ace);
        let o = p.record_endless(5, 30);
        assert!(!o.new_best_score && o.new_best_peak && o.reached_ace);
        assert_eq!(p.endless, EndlessRecord { best_score: 12, peak_level: 30 });
    }

    #[test]
    fn progress_round_trips_atomically() {
        let dir = scratch("rt");
        let (p0, note) = SoloProgress::load(&dir);
        assert_eq!((p0.clone(), note), (SoloProgress::default(), LoadNote::Ok));
        let mut p = SoloProgress::default();
        p.record_climb(1, true, 0, 41_000);
        p.record_climb(2, true, 1, 52_500);
        p.record_endless(14, 12);
        p.record_drill(DrillKind::Snap, 100);
        p.save(&dir).unwrap();
        // No temp file is left behind.
        let names: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names, vec!["solo.json".to_string()]);
        let (q, note) = SoloProgress::load(&dir);
        assert_eq!(note, LoadNote::Ok);
        assert_eq!(q, p);
        // Saving again replaces it.
        let mut p2 = q.clone();
        p2.record_climb(3, true, 0, 1_000);
        p2.save(&dir).unwrap();
        assert_eq!(SoloProgress::load_or_default(&dir), p2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_corrupt_file_is_moved_aside_and_progress_reset() {
        let dir = scratch("corrupt");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("solo.json"), b"{ this is not json").unwrap();
        let (p, note) = SoloProgress::load(&dir);
        assert_eq!(p, SoloProgress::default());
        let LoadNote::Reset(aside) = note else { panic!("expected a reset") };
        assert!(aside.exists(), "the corrupt file is kept for inspection");
        assert_eq!(std::fs::read(&aside).unwrap(), b"{ this is not json");
        assert!(!dir.join("solo.json").exists());
        // The next save is a clean file, and loads without another reset.
        p.save(&dir).unwrap();
        assert_eq!(SoloProgress::load(&dir).1, LoadNote::Ok);
        // A truncated write (what a non-atomic save would leave) is also just a reset.
        std::fs::write(dir.join("solo.json"), br#"{"version":2,"climb":[{"stars":3"#).unwrap();
        assert!(matches!(SoloProgress::load(&dir).1, LoadNote::Reset(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_file_is_a_fresh_profile_that_can_be_saved() {
        let dir = scratch("missing");
        let (p, note) = SoloProgress::load(&dir);
        assert_eq!(note, LoadNote::Ok);
        assert!(!p.save_blocked);
        assert!(!dir.exists(), "loading makes nothing");
        p.save(&dir).unwrap();
        assert!(dir.join("solo.json").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Reading fails here (a directory stands where the file should be: not "missing"). A file
    /// that cannot be READ is never set aside: it is left exactly where it is and the fresh
    /// profile refuses to save for this run. (Only a file that reads but does not parse is set
    /// aside; see the corrupt-file tests.)
    #[test]
    fn an_unreadable_file_is_left_in_place_and_never_saved_over() {
        let dir = scratch("unreadable");
        std::fs::create_dir_all(dir.join("solo.json")).unwrap();
        std::fs::write(dir.join("solo.json").join("inside"), b"progress").unwrap();
        // Setting aside is never even tried for a read error.
        let (p, note) = SoloProgress::load_with(&dir, |_| panic!("a file that cannot be read is not set aside"));
        assert_eq!(note, LoadNote::Unreadable);
        assert!(p.save_blocked);
        let mut p = p;
        p.record_endless(5, 3);
        assert!(p.save(&dir).is_err());
        p.save_best_effort(&dir);
        assert!(dir.join("solo.json").is_dir(), "left exactly as it was");
        assert_eq!(std::fs::read(dir.join("solo.json").join("inside")).unwrap(), b"progress");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temp file left");
        // The same through the real loader: nothing is renamed to .bad.
        let (q, note) = SoloProgress::load(&dir);
        assert_eq!(note, LoadNote::Unreadable);
        assert!(q.save_blocked);
        assert!(dir.join("solo.json").is_dir() && !dir.join("solo.json.bad").exists());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "nothing set aside");
        // A file that reads but does not parse is set aside, and the fresh profile saves normally.
        std::fs::remove_dir_all(dir.join("solo.json")).unwrap();
        std::fs::write(dir.join("solo.json"), b"{ not json").unwrap();
        let (r, note) = SoloProgress::load(&dir);
        let LoadNote::Reset(aside) = note else { panic!("expected a reset") };
        assert_eq!(aside, dir.join("solo.json.bad"));
        assert_eq!(std::fs::read(&aside).unwrap(), b"{ not json");
        assert!(!r.save_blocked);
        r.save(&dir).unwrap();
        assert_eq!(SoloProgress::load(&dir), (r, LoadNote::Ok));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// If a corrupt file cannot be moved aside it is kept where it is (it used to be deleted).
    #[test]
    fn a_corrupt_file_that_cannot_be_moved_is_not_deleted() {
        let dir = scratch("stuck");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("solo.json"), b"{ this is not json").unwrap();
        let (p, note) = SoloProgress::load_with(&dir, |_| None);
        assert_eq!(note, LoadNote::Unreadable);
        p.save_best_effort(&dir);
        assert_eq!(std::fs::read(dir.join("solo.json")).unwrap(), b"{ this is not json");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_earlier_set_aside_file_is_never_replaced() {
        let dir = scratch("numbered");
        std::fs::create_dir_all(&dir).unwrap();
        for (n, text) in [b"{ one".as_slice(), b"{ two".as_slice(), b"{ three".as_slice()].iter().enumerate() {
            std::fs::write(dir.join("solo.json"), text).unwrap();
            assert!(matches!(SoloProgress::load(&dir).1, LoadNote::Reset(_)), "round {n}");
        }
        assert_eq!(std::fs::read(dir.join("solo.json.bad")).unwrap(), b"{ one");
        assert_eq!(std::fs::read(dir.join("solo.json.bad.1")).unwrap(), b"{ two");
        assert_eq!(std::fs::read(dir.join("solo.json.bad.2")).unwrap(), b"{ three");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file from a build newer than this one shows an empty profile and is never rewritten,
    /// whether or not it parses as ours.
    #[test]
    fn a_file_from_a_newer_build_is_left_alone() {
        let dir = scratch("future");
        std::fs::create_dir_all(&dir).unwrap();
        for text in [
            r#"{"version":3,"intro_seen":5,"climb":[{"stars":3,"best_ms":1}],"extra":{"a":1}}"#,
            r#"{"version":9,"climb":{"not":"a list"}}"#,
        ] {
            std::fs::write(dir.join("solo.json"), text).unwrap();
            let (mut p, note) = SoloProgress::load(&dir);
            assert_eq!(note, LoadNote::Ok, "not a corrupt file: nothing is moved");
            assert!(p.is_from_newer_version() && p.version > VERSION);
            assert_eq!(p.climb, vec![LevelRecord::default(); LEVEL_COUNT], "its data is not read as ours");
            p.record_climb(1, true, 0, 1_000);
            assert!(p.save(&dir).is_err());
            p.save_best_effort(&dir);
            assert_eq!(std::fs::read_to_string(dir.join("solo.json")).unwrap(), text, "not rewritten");
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "nothing set aside or left over");
        }
        // The current version is still read and saved as before.
        std::fs::write(dir.join("solo.json"), r#"{"version":2,"endless":{"best_score":4,"peak_level":2}}"#).unwrap();
        let (p, _) = SoloProgress::load(&dir);
        assert!(!p.is_from_newer_version() && p.endless.best_score == 4);
        p.save(&dir).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn odd_but_valid_files_are_made_sane() {
        let dir = scratch("sane");
        std::fs::create_dir_all(&dir).unwrap();
        // Short climb list, an impossible star count, and a medal out of range.
        std::fs::write(dir.join("solo.json"), br#"{"version":2,"climb":[{"stars":9,"best_ms":5}],"drills":{"catch":{"best":3,"medal":77}}}"#).unwrap();
        let (p, note) = SoloProgress::load(&dir);
        assert_eq!(note, LoadNote::Ok);
        assert_eq!(p.climb.len(), 60);
        assert_eq!(p.level_record(1).stars, 3);
        assert_eq!(p.drill(DrillKind::Catch).medal, 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A saved 30-level file (version 1, as the old build wrote it): the Climb starts afresh,
    /// the drill medals and the Endless bests stay.
    #[test]
    fn an_old_climb_is_reset_and_everything_else_kept() {
        let dir = scratch("old");
        std::fs::create_dir_all(&dir).unwrap();
        let mut old = String::from(r#"{"version":1,"climb":["#);
        for n in 0..30 {
            if n > 0 {
                old.push(',');
            }
            old.push_str(&format!(r#"{{"stars":{},"best_ms":{}}}"#, if n < 12 { 3 - n % 3 } else { 0 }, 40_000 + n * 100));
        }
        old.push_str(r#"],"endless":{"best_score":17,"peak_level":11},"drills":{"catch":{"best":88,"medal":2},"snap":{"best":4,"medal":1}}}"#);
        std::fs::write(dir.join("solo.json"), &old).unwrap();
        let (p, note) = SoloProgress::load(&dir);
        assert_eq!(note, LoadNote::Ok);
        assert_eq!(p.version, VERSION);
        assert_eq!(p.climb, vec![LevelRecord::default(); 60], "no stars");
        assert!(p.unlocked(1) && !p.unlocked(2), "level 1 only");
        assert_eq!(p.current_level(), 1);
        assert_eq!((p.endless.best_score, p.endless.peak_level), (17, 11));
        assert_eq!(p.drill(DrillKind::Catch), DrillRecord { best: 88, medal: 2 });
        assert_eq!(p.drill_medal(DrillKind::Snap), Medal::Bronze);
        // The same without a version at all (an even older file) and with an empty file.
        std::fs::write(dir.join("solo.json"), old.replace(r#""version":1,"#, "")).unwrap();
        let (q, _) = SoloProgress::load(&dir);
        assert_eq!(q.climb, p.climb);
        assert_eq!(q.endless, p.endless);
        // Saved again it is a version-2 file and loads unchanged, new stars included.
        let mut q = q;
        q.record_climb(1, true, 0, 1_000);
        q.save(&dir).unwrap();
        let (r, _) = SoloProgress::load(&dir);
        assert_eq!(r, q);
        assert_eq!(r.level_record(1).stars, 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn intro_cards_are_shown_once_per_sector() {
        let mut p = SoloProgress::default();
        assert!(Sector::ALL.iter().all(|s| !p.intro_was_seen(*s)));
        p.mark_intro_seen(Sector::Nebula);
        assert!(p.intro_was_seen(Sector::Nebula) && !p.intro_was_seen(Sector::Orbit));
        let dir = scratch("intro");
        p.save(&dir).unwrap();
        assert!(SoloProgress::load_or_default(&dir).intro_was_seen(Sector::Nebula));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Arcade bests: a run only moves a game's best up, each game keeps its own, and they survive a save.
    #[test]
    fn arcade_bests_round_trip_and_keep_the_better_run() {
        let mut p = SoloProgress::default();
        assert_eq!(p.arcade_best(ArcadeKind::Squeeze), 0);
        let o = p.record_arcade(ArcadeKind::Squeeze, 12);
        assert!(o.new_best && o.best == 12);
        let o = p.record_arcade(ArcadeKind::Squeeze, 9);
        assert!(!o.new_best && o.best == 12, "a worse run keeps the best");
        assert!(!p.record_arcade(ArcadeKind::Fog, 0).new_best, "a nil score is no best");
        p.record_arcade(ArcadeKind::Pegs, 31);
        assert_eq!(p.arcade_played(), 2);
        let dir = scratch("arcade");
        p.save(&dir).unwrap();
        let (q, note) = SoloProgress::load(&dir);
        assert_eq!(note, LoadNote::Ok);
        assert_eq!(q, p);
        for k in ArcadeKind::ALL {
            assert_eq!(q.arcade_best(k), p.arcade_best(k));
        }
        assert_eq!(q.arcade_best(ArcadeKind::Pegs), 31);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `solo.json` from before the Arcade has no `arcade` key: it loads with no bests, everything else kept.
    #[test]
    fn a_save_from_before_the_arcade_loads_with_no_arcade_bests() {
        let dir = scratch("pre-arcade");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("solo.json"), br#"{"version":2,"endless":{"best_score":17,"peak_level":11},"drills":{"catch":{"best":88,"medal":2}}}"#).unwrap();
        let (p, note) = SoloProgress::load(&dir);
        assert_eq!(note, LoadNote::Ok);
        assert!(p.arcade.is_empty());
        assert_eq!(p.arcade_played(), 0);
        assert_eq!(p.endless.best_score, 17);
        assert_eq!(p.drill(DrillKind::Catch).best, 88);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Both former scoring systems remain readable and separate from trial scores.
    #[test]
    fn historic_arcade_bests_survive_separately() {
        let dir = scratch("arcade-scoring");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("solo.json"), br#"{"version":2,"arcade":{"squeeze":40,"pegs":31},"endless":{"best_score":17,"peak_level":11}}"#).unwrap();
        let (mut p, note) = SoloProgress::load(&dir);
        assert_eq!(note, LoadNote::Ok);
        assert_eq!(p.previous_arcade_total(), 71);
        assert_eq!(p.arcade_total(), 0);
        assert_eq!(p.arcade_scoring, ARCADE_SCORING);
        assert_eq!(p.endless.best_score, 17, "nothing else is touched");
        // A new best under the new scoring survives a save and a load.
        p.record_arcade(ArcadeKind::Squeeze, 55);
        p.save(&dir).unwrap();
        let q = SoloProgress::load_or_default(&dir);
        assert_eq!(q.arcade_best(ArcadeKind::Squeeze), 55);
        // A file that says it is v2 keeps its bests.
        std::fs::write(dir.join("solo.json"), br#"{"version":2,"arcade_scoring":2,"arcade":{"fog":23}}"#).unwrap();
        let mut upgraded = SoloProgress::load_or_default(&dir);
        assert_eq!(upgraded.arcade_best(ArcadeKind::Fog), 0);
        assert_eq!(upgraded.previous_arcade_total(), 23);
        for k in ArcadeKind::ALL {
            upgraded.record_arcade(k, 10);
            upgraded.record_arcade(k, 7);
        }
        upgraded.record_arcade(ArcadeKind::Fog, 14);
        upgraded.save(&dir).unwrap();
        let again = SoloProgress::load_or_default(&dir);
        assert_eq!(again.arcade_total(), 84);
        assert_eq!(again.arcade["fog"], 23);
        assert_eq!(again.arcade["nebula@1"], 14);
        assert_eq!(again.arcade["shatter@5"], 10);
        assert_eq!(again.arcade["pileup@7"], 10);
        assert_eq!(q.previous_arcade_total(), 71);
        assert_eq!(SoloProgress::default().arcade_scoring, ARCADE_SCORING);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn arcade_trial_upgrade_keeps_six_bests_and_archives_both_changed_games() {
        let dir = scratch("arcade-trial-upgrade");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("solo.json"), br#"{"version":2,"arcade_scoring":3,
            "arcade":{"squeeze":236,"pileup":69,"fog":23,"pegs":55,"shatter@1":309,
            "shatter@2":77,"pileup@4":88,"shatter@3":43,"pileup@5":31,"shatter@4":61,"pileup@6":52,
            "pileup@3":16,"squeeze@3":55,"juggler@3":31,"speedball@3":7,
            "bullseye@3":38,"nebula@1":26,"orbit@3":9,"future@8":700},
            "endless":{"best_score":17,"peak_level":11}}"#).unwrap();
        let mut p = SoloProgress::load_or_default(&dir);
        assert_eq!(p.arcade_played(), 6);
        assert_eq!(p.arcade_best(ArcadeKind::Pegs), 0);
        assert_eq!(p.arcade_best(ArcadeKind::PileUp), 0);
        assert_eq!(p.arcade_total(), 166);
        let old = p.arcade.clone();
        p.record_arcade(ArcadeKind::Pegs, 20);
        p.record_arcade(ArcadeKind::PileUp, 18);
        p.record_arcade(ArcadeKind::Pegs, 19);
        p.save(&dir).unwrap();
        let q = SoloProgress::load_or_default(&dir);
        for (key, best) in old { assert_eq!(q.arcade[&key], best); }
        assert_eq!(q.arcade_total(), 204);
        // Simulate the previous writer updating only its own board keys.
        let mut back = q.clone();
        back.arcade.insert("shatter@2".into(), 90);
        back.arcade.insert("pileup@4".into(), 100);
        back.save(&dir).unwrap();
        let forward = SoloProgress::load_or_default(&dir);
        assert_eq!(forward.arcade["shatter@2"], 90);
        assert_eq!(forward.arcade["pileup@4"], 100);
        assert_eq!(forward.arcade_best(ArcadeKind::Pegs), 20);
        assert_eq!(forward.arcade_best(ArcadeKind::PileUp), 18);
        assert_eq!(forward.arcade_total(), 204);
        assert_eq!(forward.previous_arcade_total(), 383);
        assert_eq!(q.previous_arcade_total(), 383);
        assert_eq!(q.arcade_played(), 8);
        assert_eq!(q.endless.best_score, 17);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn times_format() {
        assert_eq!(fmt_time(5_300), "0:05.3");
        assert_eq!(fmt_time(65_000), "1:05.0");
        assert_eq!(fmt_time(0), "0:00.0");
        assert_eq!(fmt_time(49), "0:00.0");
        assert_eq!(fmt_time(50), "0:00.1");
        assert_eq!(fmt_time(59_949), "0:59.9");
        assert_eq!(fmt_time(59_950), "1:00.0", "never 0:60.0");
        assert_eq!(fmt_time(59_960), "1:00.0");
        assert_eq!(fmt_time(60_000), "1:00.0");
        assert_eq!(fmt_time(119_949), "1:59.9");
        assert_eq!(fmt_time(119_960), "2:00.0", "never 1:60.0");
        assert_eq!(fmt_time(600_000), "10:00.0");
        assert_eq!(fmt_time(u32::MAX), "71582:47.3");
    }
}
