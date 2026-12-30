//! The Academy: four chapters of
//! short lessons that take a complete beginner to every move a pro uses.
//!
//! A lesson is watched and then done, in slow motion. Most lessons are a split screen: another
//! player's field in the top half (the demo, a copy of the lesson played by the scripted pilot,
//! drawn solid in a cooler tint, not a ghost over your own field) and yours in the bottom half. After
//! the first success the top half fades and your roof rises: you do one alone. The Wells, Split and
//! Lanes lessons show the demo full screen first, and the Snaps and Hole cards are only watched.
//!
//! The curriculum is the table in [`crate::game::academy`]; the fields, the ball feed, the
//! detectors, the demo copy and the phases are [`LessonRun`]. This file is the screens: the map of
//! chapters, a chapter's lessons, a lesson being played, and the chapter end cards.
//!
//! The field is the real one (`FieldSim`) with the player's own grip. A miss costs nothing: the
//! next ball comes. Lifting the thumbs pauses the lesson. Skip and system Back leave at any time.
//! Reached from Home (How to play) and the Training list, and offered once after first-launch
//! sign-in (see [`AcademyScreen::offer`]).

use super::climb::ClimbMapScreen;
use super::game::GameScreen;
use super::home::HomeScreen;
use super::training::{DrillScreen, TrainingScreen};
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::{Audio, Sfx};
use crate::game::academy::{chapter, chapter_lessons, lesson, AcademyProgress, Kind, Lesson, Link, Top, CHAPTERS};
use crate::game::academy_pilot::{AcademyPilot, Skill};
use crate::game::academy_run::{Hint, LessonRun, Phase, NAMES, OTHER};
use crate::game::{FieldView, GameScene, PracticeKind, StyledRoster};
use crate::haptics::{NoHaptics, Pulse};
use crate::platform::{Rect, Viewport};
use crate::render::color::{self, Rgba, StyleColors};
use crate::render::{Canvas, FrameParams};
use crate::ui::hud;
use crate::ui::theme;
use crate::ui::widgets::{self, rect_cs, ButtonStyle};
use egui::{Align2, Color32, Pos2, Stroke, StrokeKind};
use twang_core::{Difficulty, DrillKind, FieldEvent, Slot, Vec2};
use twang_session::SessionEvent;

/// The slim strip above a lesson's field: chapter, lesson dots and Skip. Everything else (the
/// labels, the teach line, the ask line) is drawn over the two halves.
const BAR_H: f32 = 40.0;
/// Field y of the thumb circles: low in the touch zone.
const CIRCLE_Y: f32 = 0.22;
/// Band width the circles ask for (taut, short of a stretch).
const BAND_WIDTH: f32 = 0.38;
/// The divider's dark band, points tall (the roof bar itself is 2 points).
const DIVIDER_H: f32 = 10.0;
/// The backdrop's base colour, for the strip and the demo's own backing.
const SPACE: u32 = color::SPACE_HEX;
/// The line that tells a player their saved progress is from a newer build.
pub const FUTURE_NOTE: &str = "Progress from a newer version of Twang Thang isn't saved here.";

/// What the buttons do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcademyAction {
    /// Leave (the corner button, system Back): from a lesson to the map, from the map to where it was opened.
    Skip,
    /// The first-launch offer: start Chapter 1.
    Begin,
    /// The map's big button: the first unfinished lesson.
    Continue,
    /// A chapter row.
    OpenChapter(u8),
    /// A lesson row.
    OpenLesson(u8),
    /// A chapter end card: on to the first unfinished lesson.
    NextChapter,
    /// A chapter end card: leave the Academy.
    Done,
    /// A chapter end card: the matching Training drill.
    Drill(DrillKind),
    /// The final card: a practice game.
    Practice,
    /// The final card: Climb.
    Climb,
    /// The final card: Training.
    Training,
}

/// Where Skip and Back go from the map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Training,
    Home,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum View {
    /// The first-launch card.
    Offer,
    /// The chapters.
    Map,
    /// One chapter's lessons.
    Chapter(u8),
    /// A lesson being played.
    Lesson,
    /// A chapter's end card (the final card for the last chapter).
    ChapterEnd(u8),
}

/// Where a lesson is, as the tests and the staged shots see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Beat {
    /// Only the demo is on screen (a watch-only card, or the full-screen look before the player's turn).
    Watch,
    /// The player's field is live (the split, the rise, or alone).
    Play,
    /// The challenge is met: the "Nice!" beat, then the next lesson.
    Done,
}

/// A lesson being played.
struct LessonState {
    lesson: Lesson,
    run: LessonRun,
    pilot: Option<AcademyPilot>,
    paused: bool,
    /// The teach line pulses for this many seconds (the lesson eased off or asked to be seen again).
    pulse_t: f32,
    thumbs_field: Vec<Vec2>,
    view: Option<FieldView>,
    /// The demo copy's field, scene and colours: its own, never the player's.
    demo_view: Option<FieldView>,
    demo_scene: GameScene,
    demo_roster: StyledRoster,
    /// Seconds since the demo's band last snapped (staging).
    demo_snap_t: f32,
    /// A haptic tick and a chime are due.
    tick: bool,
    miss_fx: Option<(f32, f32)>,
    roster_for: u8,
    /// The pass has been recorded.
    recorded: bool,
}

pub struct AcademyScreen {
    origin: Origin,
    pub view: View,
    /// Opened by the first-launch offer: leaving goes Home, not to the map.
    quick: bool,
    progress: Option<AcademyProgress>,
    scene: GameScene,
    roster: StyledRoster,
    /// The demo's events make no sound here.
    quiet: Audio,
    t: f32,
    st: Option<LessonState>,
    /// A scripted pilot for the next lessons (tests, staged shots).
    pilot_skill: Option<Skill>,
    /// Every lesson is played by its own scripted right action (tests).
    own_pilots: bool,
}

impl Default for AcademyScreen {
    fn default() -> Self {
        Self::new()
    }
}

impl AcademyScreen {
    /// From the Training list: Back returns there.
    pub fn new() -> AcademyScreen {
        AcademyScreen { origin: Origin::Training, view: View::Map, quick: false, progress: None, scene: GameScene::new(0x7070), roster: StyledRoster::default(), quiet: Audio::silent(), t: 0.0, st: None, pilot_skill: None, own_pilots: false }
    }

    /// Opened from Home: Back returns there.
    pub fn from_home() -> AcademyScreen {
        let mut s = Self::new();
        s.origin = Origin::Home;
        s
    }

    /// The first-launch card: a big "How to play" and a smaller Skip. Offers Chapter 1 only.
    pub fn offer() -> AcademyScreen {
        let mut s = Self::from_home();
        s.view = View::Offer;
        s
    }

    /// Open straight on a lesson (screenshots, tests). Its predecessors need not be done.
    pub fn at_lesson(id: u8) -> AcademyScreen {
        let mut s = Self::new();
        s.start_lesson(id);
        s
    }

    /// Open on a chapter's end card (screenshots, tests).
    pub fn at_chapter_end(ch: u8) -> AcademyScreen {
        let mut s = Self::new();
        s.view = View::ChapterEnd(ch);
        s
    }

    /// Start with this progress instead of the saved one (screenshots, tests).
    pub fn with_progress(mut self, p: AcademyProgress) -> AcademyScreen {
        self.progress = Some(p);
        self
    }

    /// A scripted pilot plays the lessons (staged shots, tests): the thumbs never lift.
    pub fn with_pilot(mut self, skill: Skill) -> AcademyScreen {
        self.pilot_skill = Some(skill);
        if let Some(st) = self.st.as_mut() {
            st.pilot = Some(AcademyPilot::new(skill));
        }
        self
    }

    /// Every lesson is played by its own scripted right action, one after the other (tests).
    pub fn with_own_pilots(mut self) -> AcademyScreen {
        self.own_pilots = true;
        if let Some(st) = self.st.as_mut() {
            st.pilot = Some(AcademyPilot::new(st.lesson.skill));
        }
        self
    }

    // ─── Queries (tests, staging) ──────────────────────────────────────────

    pub fn is_offer(&self) -> bool {
        self.view == View::Offer
    }

    /// The lesson being played.
    pub fn lesson_id(&self) -> Option<u8> {
        (self.view == View::Lesson).then(|| self.st.as_ref().map(|s| s.lesson.id)).flatten()
    }

    pub fn beat(&self) -> Option<Beat> {
        self.st.as_ref().map(|s| {
            if s.run.passed() {
                Beat::Done
            } else if s.run.demo_full_screen() {
                Beat::Watch
            } else {
                Beat::Play
            }
        })
    }

    /// Everything is frozen waiting for the thumbs.
    pub fn is_paused(&self) -> bool {
        self.st.as_ref().is_some_and(|s| s.paused)
    }

    /// The "Nice!" beat is showing.
    pub fn in_done_beat(&self) -> bool {
        self.beat() == Some(Beat::Done)
    }

    pub fn ball_count(&self) -> usize {
        self.st.as_ref().map_or(0, |s| s.run.sim().balls().len())
    }

    pub fn lowest_ball(&self) -> Option<(Vec2, Vec2)> {
        self.st.as_ref().and_then(|s| s.run.lowest_ball())
    }

    /// The challenge counter (progress, goal).
    pub fn counter(&self) -> Option<(u8, u8)> {
        self.st.as_ref().map(|s| (s.run.count(), s.run.goal()))
    }

    pub fn run(&self) -> Option<&LessonRun> {
        self.st.as_ref().map(|s| &s.run)
    }

    /// The hint on show (a wrong try, a slack band).
    pub fn hint(&self) -> Option<Hint> {
        self.st.as_ref().and_then(|s| s.run.hint())
    }

    /// Is a demo copy of the lesson on show (above the player's field, or full screen)?
    pub fn demo_playing(&self) -> bool {
        self.st.as_ref().is_some_and(|s| s.run.demo_sim().is_some())
    }

    /// The demo's band snapped in the last `secs` seconds (staging).
    pub fn demo_snapped_within(&self, secs: f32) -> bool {
        self.st.as_ref().is_some_and(|s| s.demo_snap_t < secs)
    }

    /// Seconds since the lesson opened (staging).
    pub fn elapsed(&self) -> f32 {
        self.t
    }

    /// Seconds in the lesson (staging).
    pub fn lesson_secs(&self) -> f32 {
        self.st.as_ref().map_or(0.0, |s| s.run.t)
    }

    /// The thumb offset on the lesson's field (tests).
    #[cfg(test)]
    pub fn sim_grip(&self) -> Option<twang_core::Grip> {
        self.st.as_ref().and_then(|s| s.run.sim().grip())
    }

    /// The progress (tests).
    pub fn progress(&self) -> Option<&AcademyProgress> {
        self.progress.as_ref()
    }

    /// The one small line on the map when the saved progress is from a newer build (and is
    /// therefore shown empty and never written).
    pub fn future_note(&self) -> Option<&'static str> {
        self.progress.as_ref().is_some_and(|p| p.is_from_newer_version()).then_some(FUTURE_NOTE)
    }

    // ─── Moving between views ──────────────────────────────────────────────

    fn start_lesson(&mut self, id: u8) {
        let Some(l) = lesson(id) else { return };
        let l = *l;
        self.view = View::Lesson;
        self.t = 0.0;
        self.st = Some(LessonState {
            lesson: l,
            run: LessonRun::new(l, 0),
            pilot: if self.own_pilots { Some(AcademyPilot::new(l.skill)) } else { self.pilot_skill.map(AcademyPilot::new) },
            paused: false,
            pulse_t: 0.0,
            thumbs_field: Vec::new(),
            view: None,
            demo_view: None,
            demo_scene: GameScene::new(0xD3_30),
            demo_roster: StyledRoster::default(),
            demo_snap_t: 99.0,
            tick: false,
            miss_fx: None,
            roster_for: 0,
            recorded: false,
        });
    }

    fn unlocked(&self, id: u8) -> bool {
        self.progress.as_ref().is_some_and(|p| p.unlocked(id))
    }

    fn leave(&self, ctx: &mut Ctx) -> Transition {
        ctx.audio.set_hum(None);
        match self.origin {
            Origin::Training => Transition::To(Box::new(TrainingScreen::new())),
            Origin::Home => Transition::To(Box::new(HomeScreen::new())),
        }
    }

    pub fn act(&mut self, a: AcademyAction, ctx: &mut Ctx) -> Transition {
        if self.progress.is_none() {
            self.progress = Some(AcademyProgress::load(ctx.data_dir));
        }
        match a {
            AcademyAction::Skip => {
                ctx.audio.set_hum(None);
                match self.view {
                    View::Offer => self.leave(ctx),
                    View::Map => self.leave(ctx),
                    View::Chapter(_) => {
                        self.view = View::Map;
                        Transition::None
                    }
                    View::Lesson | View::ChapterEnd(_) => {
                        if self.quick {
                            return self.leave(ctx);
                        }
                        self.st = None;
                        self.view = View::Map;
                        Transition::None
                    }
                }
            }
            AcademyAction::Begin => {
                self.quick = true;
                self.start_lesson(1);
                Transition::None
            }
            AcademyAction::Continue => {
                let p = self.progress.clone().unwrap_or_default();
                if p.chapter_done(CHAPTERS.len() as u8) {
                    self.view = View::ChapterEnd(CHAPTERS.len() as u8);
                } else {
                    self.start_lesson(p.current());
                }
                Transition::None
            }
            AcademyAction::OpenChapter(ch) => {
                if self.progress.as_ref().is_some_and(|p| p.chapter_unlocked(ch)) {
                    self.view = View::Chapter(ch);
                }
                Transition::None
            }
            AcademyAction::OpenLesson(id) => {
                if self.unlocked(id) {
                    self.start_lesson(id);
                }
                Transition::None
            }
            AcademyAction::NextChapter => {
                // The first lesson still to do: never one the player has already done.
                let p = self.progress.clone().unwrap_or_default();
                self.st = None;
                if p.chapter_done(CHAPTERS.len() as u8) {
                    self.view = View::Map;
                } else {
                    self.start_lesson(p.current());
                }
                Transition::None
            }
            AcademyAction::Done => self.leave(ctx),
            AcademyAction::Drill(k) => {
                ctx.audio.set_hum(None);
                Transition::To(Box::new(DrillScreen::new(k)))
            }
            AcademyAction::Practice => {
                ctx.audio.set_hum(None);
                Transition::To(Box::new(GameScreen::new(PracticeKind::Duel, Difficulty::Easy, ctx.profile, ctx.opts)))
            }
            AcademyAction::Climb => {
                ctx.audio.set_hum(None);
                Transition::To(Box::new(ClimbMapScreen::new()))
            }
            AcademyAction::Training => {
                ctx.audio.set_hum(None);
                Transition::To(Box::new(TrainingScreen::new()))
            }
        }
    }

    /// Mark a lesson done and save.
    fn complete(&mut self, id: u8, ctx: &mut Ctx) {
        if let Some(p) = self.progress.as_mut() {
            p.complete(id);
            p.save(ctx.data_dir);
        }
    }

    /// The "Nice!" beat is over: the chapter's card after its last lesson, else the first lesson
    /// still to do in this chapter (so nobody replays one they have done), else the card.
    fn after_lesson(&mut self, id: u8, ctx: &mut Ctx) {
        ctx.audio.set_hum(None);
        let Some(l) = lesson(id).copied() else { return };
        self.st = None;
        if l.ends_chapter() {
            self.view = View::ChapterEnd(l.chapter);
            return;
        }
        let p = self.progress.clone().unwrap_or_default();
        let next = p.current();
        if next > id && lesson(next).is_some_and(|n| n.chapter == l.chapter) {
            self.start_lesson(next);
        } else {
            self.view = View::ChapterEnd(l.chapter);
        }
    }
}

// ─── Per-frame logic ────────────────────────────────────────────────────────

/// The demo's player colour: a cool palette entry that is not the player's own.
fn cool_style(nearest: u8) -> crate::render::color::Style {
    let i = [7u8, 4, 0].into_iter().find(|i| *i != nearest).unwrap_or(7);
    crate::render::color::Style::palette(i)
}

impl AcademyScreen {
    fn roster_for(&self, l: &Lesson, ctx: &Ctx) -> StyledRoster {
        let me = ctx.profile.style;
        let nearest = me.nearest_palette();
        let mut players = vec![(0, ctx.online.play_name(&ctx.profile.name), me)];
        if l.setup.top == Top::Lanes3 {
            for (i, n) in NAMES.iter().enumerate() {
                players.push((i as Slot + 1, n.to_string(), crate::render::color::Style::palette((nearest + 1 + i as u8) % 8)));
            }
        } else {
            players.push((OTHER, "Other player".to_string(), crate::render::color::Style::palette((nearest + 1) % 8)));
            players.push((2, NAMES[1].to_string(), crate::render::color::Style::palette((nearest + 2) % 8)));
            players.push((3, NAMES[2].to_string(), crate::render::color::Style::palette((nearest + 3) % 8)));
        }
        StyledRoster { players }
    }

    fn update_lesson(&mut self, dt: f32, ctx: &mut Ctx) {
        let roster = match self.st.as_ref() {
            Some(st) if st.roster_for != st.lesson.id => Some(self.roster_for(&st.lesson, ctx)),
            _ => None,
        };
        if let (Some(r), Some(st)) = (roster, self.st.as_mut()) {
            let mut demo = r.clone();
            if let Some(me) = demo.players.first_mut() {
                me.2 = cool_style(ctx.profile.style.nearest_palette());
            }
            st.demo_roster = demo;
            self.roster = r;
            st.roster_for = st.lesson.id;
        }
        let Some(st) = self.st.as_mut() else { return };
        let vp = ctx.viewport;
        self.t += dt;
        // My thumb offset runs on my field (a pilot drives with the defaults).
        if st.pilot.is_none() {
            st.run.sim_mut().set_grip(ctx.profile.grip());
        }
        let thumbs: Vec<Vec2> = match st.pilot.as_mut() {
            Some(p) => p.touches(st.run.sim(), st.run.aim_point(), dt),
            None => ctx.thumbs.field_points(st.run.sim().shard_hazard()).into_iter().map(|p| vp.to_field(p)).collect(),
        };
        let two = thumbs.len() >= 2;
        let phase = st.run.phase();
        // Thumbs up freezes the whole lesson (both fields): nothing is missed while looking away. The
        // Catch lesson's own gate ("Two thumbs down.") covers the start, and the rise and the full-screen
        // looks need no thumbs.
        // Keep the field advancing while a dodge is clearing live shards.
        st.paused = st.pilot.is_none() && !two && !st.run.sim().shard_hazard() && matches!(phase, Phase::Split | Phase::Solo) && !st.run.waiting_for_thumbs() && !st.run.passed();
        st.thumbs_field = thumbs;
        st.pulse_t = (st.pulse_t - dt).max(0.0);
        st.demo_snap_t += dt;
        if !st.paused {
            let out = st.run.step(dt, &st.thumbs_field);
            let incoming = st.run.incoming();
            st.view = Some(FieldView::from_sim(st.run.sim(), 0.0, incoming));
            st.demo_view = st.run.demo_sim().map(|s| FieldView::from_sim(s, 0.0, Vec::new()));
            let kind = st.lesson.kind;
            let catches = matches!(kind, Kind::Catch | Kind::SaveSink | Kind::FireOut | Kind::Power | Kind::FireLit | Kind::Charged | Kind::Split | Kind::SplitSide);
            let splits = matches!(kind, Kind::Split | Kind::SplitSide | Kind::Energise);
            for ev in &out.events {
                // A miss is no punishment here: no red flash, shake or buzz.
                let quiet = match ev {
                    FieldEvent::GoalConceded { .. } => true,
                    FieldEvent::Caught { .. } => !catches,
                    FieldEvent::Split { .. } => !splits,
                    _ => false,
                };
                if !quiet {
                    self.scene.on_event(&SessionEvent::Field(ev.clone()), st.view.as_ref(), &self.roster, ctx.audio, ctx.haptics);
                }
            }
            // The demo's field has its own effects (shatter, particles, the snap label) and no sound.
            let mut none = NoHaptics::default();
            for ev in st.run.demo_events() {
                if matches!(ev, FieldEvent::BandSnapped { .. }) {
                    st.demo_snap_t = 0.0;
                }
                st.demo_scene.on_event(&SessionEvent::Field(ev.clone()), st.demo_view.as_ref(), &st.demo_roster, &self.quiet, &mut none);
            }
            if out.missed {
                st.miss_fx = Some((st.run.miss_x.unwrap_or(0.5), 0.0));
            }
            if out.counted {
                st.tick = true;
            }
            if out.replay_demo || out.eased {
                st.pulse_t = 2.0;
            }
            if st.run.passed() && !st.recorded {
                st.recorded = true;
                st.tick = true;
                let id = st.lesson.id;
                self.complete(id, ctx);
            }
            let Some(st) = self.st.as_mut() else { return };
            if st.run.next_ready() {
                let id = st.lesson.id;
                self.after_lesson(id, ctx);
                return;
            }
        }
        self.finish_frame(dt, ctx);
    }

    /// Timers, the tick, the hum and the scenes.
    fn finish_frame(&mut self, dt: f32, ctx: &mut Ctx) {
        let Some(st) = self.st.as_mut() else { return };
        if let Some((_, t)) = st.miss_fx.as_mut() {
            *t += dt;
        }
        if st.miss_fx.is_some_and(|(_, t)| t > 0.8) {
            st.miss_fx = None;
        }
        if std::mem::take(&mut st.tick) {
            ctx.haptics.pulse(Pulse::Catch);
            ctx.audio.play(Sfx::Beat { go: false });
        }
        if st.view.is_none() {
            let incoming = st.run.incoming();
            st.view = Some(FieldView::from_sim(st.run.sim(), 0.0, incoming));
        }
        // The scene shown last publishes the snap label: the demo's, when it is the only field on screen.
        st.demo_scene.update(dt, st.demo_view.as_ref(), &st.demo_roster);
        let player = st.run.player_shown();
        if player {
            ctx.audio.set_band(st.view.as_ref().and_then(|v| v.band.as_ref()));
            self.scene.update(dt, st.view.as_ref(), &self.roster);
            ctx.backdrop.speed01 = self.scene.speed01;
        } else {
            ctx.audio.set_band(None);
            ctx.backdrop.speed01 = st.demo_scene.speed01;
        }
    }
}

impl Screen for AcademyScreen {
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::Academy
    }

    /// System Back is Skip.
    fn back(&mut self, ctx: &mut Ctx) -> Transition {
        self.act(AcademyAction::Skip, ctx)
    }

    fn hud_height(&self) -> f32 {
        match self.view {
            View::Lesson => BAR_H,
            _ => 0.0,
        }
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        let dt = ctx.dt.clamp(0.0, 0.1);
        ctx.thumbs.take_taps();
        if self.progress.is_none() {
            self.progress = Some(AcademyProgress::load(ctx.data_dir));
        }
        if self.roster.players.is_empty() {
            self.roster = StyledRoster { players: vec![(0, ctx.online.play_name(&ctx.profile.name), ctx.profile.style)] };
        }
        match self.view {
            View::Lesson => self.update_lesson(dt, ctx),
            _ => {
                self.t += dt;
                self.scene.update(dt, None, &self.roster);
                ctx.backdrop.speed01 = self.scene.speed01;
            }
        }
        Transition::None
    }

    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let vp = ctx.viewport;
        match self.view {
            View::Offer => {
                let c = vp.screen * 0.5;
                canvas.glow(Vec2::new(c.x, c.y - 60.0), 200.0, ctx.profile.style.mid_rgba().intensity(0.14));
                canvas.glow(Vec2::new(c.x, c.y + 90.0), 140.0, Rgba::hex(0x22d3ee).intensity(0.08));
            }
            View::Map | View::Chapter(_) => {
                let w = vp.screen.x;
                canvas.glow(Vec2::new(w * 0.5, vp.insets.top + 90.0), 150.0, Rgba::hex(0x22d3ee).intensity(0.08));
            }
            View::ChapterEnd(ch) => {
                let c = vp.screen * 0.5;
                let col = if ch == CHAPTERS.len() as u8 { Rgba::hex(0xfbbf24) } else { color::player(2) };
                canvas.glow(Vec2::new(c.x, c.y - 70.0), 190.0, col.intensity(0.14));
            }
            View::Lesson => self.draw_lesson(ctx, canvas),
        }
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let mut act = None;
        match self.view {
            View::Offer => self.ui_offer(egui, ctx, &mut act),
            View::Map => self.ui_map(egui, ctx, &mut act),
            View::Chapter(ch) => self.ui_chapter(egui, ctx, ch, &mut act),
            View::ChapterEnd(ch) => self.ui_chapter_end(egui, ctx, ch, &mut act),
            View::Lesson => self.ui_lesson(egui, ctx, &mut act),
        }
        match act {
            Some(a) => {
                ctx.audio.play(Sfx::UiTick);
                self.act(a, ctx)
            }
            None => Transition::None,
        }
    }

    fn frame_params(&self) -> FrameParams {
        FrameParams { flash: self.scene.flash_params(), ..FrameParams::default() }
    }
}

// ─── Screens: offer, map, chapter, chapter end ──────────────────────────────

/// Centred, wrapped text with a soft shadow. Returns the rect it covers.
fn big_text(p: &egui::Painter, at: Pos2, text: &str, size: f32, color: Color32, max_w: f32) -> egui::Rect {
    let mut job = egui::text::LayoutJob::simple(text.to_string(), theme::ui_bold(size), color, max_w);
    job.halign = egui::Align::Center;
    let g = p.layout_job(job);
    let top_left = Pos2::new(at.x, at.y - g.size().y * 0.5);
    let mut shadow = egui::text::LayoutJob::simple(text.to_string(), theme::ui_bold(size), Color32::from_rgba_premultiplied(0, 0, 0, 170), max_w);
    shadow.halign = egui::Align::Center;
    p.galley(top_left + egui::vec2(0.0, 1.5), p.layout_job(shadow), Color32::BLACK);
    p.galley(top_left, g.clone(), color);
    g.rect.translate(top_left.to_vec2())
}

/// A row of progress dots: filled for done, ringed for not yet.
fn dots(p: &egui::Painter, center: Pos2, n: usize, done: impl Fn(usize) -> bool, live: Option<usize>, gap: f32) {
    let x0 = center.x - gap * (n as f32 - 1.0) * 0.5;
    for i in 0..n {
        let c = Pos2::new(x0 + i as f32 * gap, center.y);
        if done(i) {
            p.circle_filled(c, if gap < 12.0 { 3.6 } else { 5.5 }, color::player_egui(2));
        } else if live == Some(i) {
            p.circle_filled(c, 7.0, theme::ACCENT);
        } else {
            p.circle_stroke(c, if gap < 12.0 { 3.4 } else { 5.0 }, Stroke::new(1.4_f32, theme::PANEL_EDGE.gamma_multiply(1.8)));
        }
    }
}

/// A small padlock.
fn lock_icon(p: &egui::Painter, c: Pos2, col: Color32) {
    let body = egui::Rect::from_center_size(c + egui::vec2(0.0, 3.0), egui::vec2(14.0, 10.0));
    p.rect_filled(body, 2.0, col);
    p.rect_stroke(egui::Rect::from_center_size(c + egui::vec2(0.0, -4.0), egui::vec2(8.0, 10.0)), 4.0, Stroke::new(1.8_f32, col), StrokeKind::Middle);
}

/// Rows that fit the screen: `n` rows between `top` and the bottom.
fn row_rects(ctx: &Ctx, top: f32, n: usize, max_h: f32, gap: f32) -> Vec<egui::Rect> {
    let vp = &ctx.viewport;
    let w = vp.screen.x;
    let cw = (w - 32.0).min(400.0);
    let bottom = vp.screen.y - vp.insets.bottom.max(16.0) - 14.0;
    let rh = ((bottom - top - gap * (n as f32 - 1.0)) / n as f32).clamp(38.0, max_h);
    (0..n).map(|i| rect_cs(Vec2::new(w * 0.5, top + rh * 0.5 + i as f32 * (rh + gap)), Vec2::new(cw, rh)).to_egui()).collect()
}

impl AcademyScreen {
    fn ui_offer(&self, egui: &egui::Context, ctx: &Ctx, act: &mut Option<AcademyAction>) {
        let vp = ctx.viewport;
        let w = vp.screen.x;
        let c = vp.screen * 0.5;
        let p = egui.layer_painter(egui::LayerId::background());
        widgets::spaced_text(&p, Pos2::new(c.x, c.y - 190.0), "WELCOME", theme::title(34.0), ctx.profile.style.text_egui(), 4.0);
        big_text(&p, Pos2::new(c.x, c.y - 120.0), "New here? Learn how to play in about a minute.", 25.0, theme::TEXT, w - 56.0);
        widgets::screen_area(egui, "academy-offer", |ui| {
            let b1 = rect_cs(Vec2::new(c.x, c.y - 10.0), Vec2::new((w - 56.0).min(340.0), 72.0)).to_egui();
            let b2 = rect_cs(Vec2::new(c.x, c.y + 70.0), Vec2::new(150.0, 46.0)).to_egui();
            if widgets::neon_button(ui, b1, "begin", "How to play", None, ButtonStyle::Primary(theme::ACCENT), true).clicked() {
                *act = Some(AcademyAction::Begin);
            }
            if widgets::neon_button(ui, b2, "skip", "Skip", None, ButtonStyle::Ghost, true).clicked() {
                *act = Some(AcademyAction::Skip);
            }
        });
    }

    fn ui_map(&mut self, egui: &egui::Context, ctx: &Ctx, act: &mut Option<AcademyAction>) {
        let vp = ctx.viewport;
        let w = vp.screen.x;
        let top = vp.insets.top;
        let compact = vp.screen.y < 760.0;
        let p = egui.layer_painter(egui::LayerId::background());
        let title_y = top + if compact { 62.0 } else { 80.0 };
        widgets::spaced_text(&p, Pos2::new(w * 0.5, title_y), "ACADEMY", theme::title(32.0), theme::TEXT, 3.0);
        p.text(Pos2::new(w * 0.5, title_y + 28.0), Align2::CENTER_CENTER, "Every move, step by step.", theme::ui_medium(14.5), theme::TEXT_DIM);
        let none = AcademyProgress::default();
        let prog = self.progress.as_ref().unwrap_or(&none);
        let cont_h = if compact { 56.0 } else { 68.0 };
        let cont = rect_cs(Vec2::new(w * 0.5, title_y + 56.0 + cont_h * 0.5), Vec2::new((w - 32.0).min(400.0), cont_h)).to_egui();
        // Progress from a newer build is shown empty and never saved: one small line says so.
        let note = self.future_note();
        let note_h = if note.is_some() { 30.0 } else { 0.0 };
        if let Some(n) = note {
            big_text(&p, Pos2::new(w * 0.5, cont.max.y + 6.0 + note_h * 0.5), n, 11.5, theme::GOLD, w - 40.0);
        }
        let rows = row_rects(ctx, cont.max.y + 12.0 + note_h, CHAPTERS.len(), 70.0, 8.0);
        let all_done = prog.chapter_done(CHAPTERS.len() as u8);
        let next = lesson(prog.current());
        let sub = if all_done { "You've done them all".to_string() } else { next.map(|l| format!("Lesson {}: {}", l.id, l.title)).unwrap_or_default() };
        widgets::screen_area(egui, "academy-map", |ui| {
            if widgets::back_button(ui, &vp, "‹ Back") {
                *act = Some(AcademyAction::Skip);
            }
            let label = if all_done { "Review" } else if prog.done.is_empty() { "Start" } else { "Continue" };
            if widgets::neon_button(ui, cont, "continue", label, Some(&sub), ButtonStyle::Primary(theme::ACCENT), true).clicked() {
                *act = Some(AcademyAction::Continue);
            }
            for (i, (c, r)) in CHAPTERS.iter().zip(&rows).enumerate() {
                let open = prog.chapter_unlocked(c.id);
                let (done, total) = prog.chapter_ticks(c.id);
                let sub = if open { format!("{done} of {total}") } else { "Locked".to_string() };
                let accent = if prog.chapter_done(c.id) { color::player_egui(2) } else { theme::ACCENT };
                let label = format!("{}  {}", i + 1, c.name);
                if widgets::neon_button(ui, *r, &format!("ch{}", c.id), &label, Some(&sub), ButtonStyle::Secondary(accent), open).clicked() {
                    *act = Some(AcademyAction::OpenChapter(c.id));
                }
                let ids: Vec<u8> = chapter_lessons(c.id).map(|l| l.id).collect();
                // Ticks on the right: a dot per lesson, a padlock when locked.
                if open {
                    // Beside the "2 of 4" line under the name.
                    let n = ids.len() as f32;
                    dots(ui.painter(), Pos2::new(r.center().x + 44.0 + n * 5.0, r.center().y + r.height() * 0.2), ids.len(), |k| prog.is_done(ids[k]), None, 10.0);
                } else {
                    lock_icon(ui.painter(), Pos2::new(r.min.x + 24.0, r.center().y), theme::TEXT_FAINT);
                }
            }
        });
    }

    fn ui_chapter(&mut self, egui: &egui::Context, ctx: &Ctx, ch: u8, act: &mut Option<AcademyAction>) {
        let vp = ctx.viewport;
        let w = vp.screen.x;
        let top = vp.insets.top;
        let compact = vp.screen.y < 760.0;
        let p = egui.layer_painter(egui::LayerId::background());
        let title_y = top + if compact { 62.0 } else { 80.0 };
        let name = chapter(ch).map_or("", |c| c.name);
        widgets::spaced_text(&p, Pos2::new(w * 0.5, title_y), &name.to_uppercase(), theme::title(24.0), theme::TEXT, 2.0);
        let none = AcademyProgress::default();
        let prog = self.progress.as_ref().unwrap_or(&none);
        let lessons: Vec<&Lesson> = chapter_lessons(ch).collect();
        let rows = row_rects(ctx, title_y + 34.0, lessons.len(), 66.0, 9.0);
        widgets::screen_area(egui, "academy-chapter", |ui| {
            if widgets::back_button(ui, &vp, "‹ Back") {
                *act = Some(AcademyAction::Skip);
            }
            for (l, r) in lessons.iter().zip(&rows) {
                let open = prog.unlocked(l.id);
                let done = prog.is_done(l.id);
                let accent = if done { color::player_egui(2) } else { theme::ACCENT };
                if widgets::neon_button(ui, *r, &format!("l{}", l.id), &format!("{}  {}", l.id, l.title), None, ButtonStyle::Secondary(accent), open).clicked() {
                    *act = Some(AcademyAction::OpenLesson(l.id));
                }
                let c = Pos2::new(r.max.x - 24.0, r.center().y);
                if done {
                    ui.painter().circle_filled(c, 8.0, color::player_egui(2));
                    ui.painter().line_segment([c + egui::vec2(-3.5, 0.5), c + egui::vec2(-1.0, 3.5)], Stroke::new(2.0_f32, Color32::BLACK));
                    ui.painter().line_segment([c + egui::vec2(-1.0, 3.5), c + egui::vec2(4.0, -3.0)], Stroke::new(2.0_f32, Color32::BLACK));
                } else if !open {
                    lock_icon(ui.painter(), c, theme::TEXT_FAINT);
                }
            }
        });
    }


    fn ui_chapter_end(&mut self, egui: &egui::Context, ctx: &Ctx, ch: u8, act: &mut Option<AcademyAction>) {
        let vp = ctx.viewport;
        let (w, h) = (vp.screen.x, vp.screen.y);
        let cx = w * 0.5;
        let p = egui.layer_painter(egui::LayerId::background());
        let last = ch == CHAPTERS.len() as u8;
        let Some(chap) = chapter(ch) else { return };
        let cw = (w - 40.0).min(380.0);
        let top = vp.insets.top;
        // The one big button sits in the bottom third, where a thumb rests; the links are above it.
        let main_h = 60.0;
        let main_y = h * 0.78;
        let main_top = main_y - main_h * 0.5;
        let mut links: Vec<(String, String, ButtonStyle, AcademyAction)> = Vec::new();
        if last {
            links.push(("climb".into(), "Climb".into(), ButtonStyle::Primary(theme::GOLD), AcademyAction::Climb));
            links.push(("practice".into(), "Practice game".into(), ButtonStyle::Primary(theme::ACCENT), AcademyAction::Practice));
            links.push(("training".into(), "Training".into(), ButtonStyle::Secondary(color::player_egui(2)), AcademyAction::Training));
        } else {
            match chap.link {
                Link::Drills(ds) => {
                    for d in ds {
                        let name = crate::game::drill_run::info(*d).name;
                        links.push((format!("drill{d:?}"), format!("Practise: {name}"), ButtonStyle::Secondary(color::player_egui(2)), AcademyAction::Drill(*d)));
                    }
                }
                Link::Practice => links.push(("practice".into(), "Practice game".into(), ButtonStyle::Secondary(color::player_egui(2)), AcademyAction::Practice)),
                Link::None => {}
            }
        }
        let n = links.len();
        let gap = 7.0;
        let y_title = top + 34.0;
        let text_top = if last { y_title + 26.0 } else { y_title + 56.0 };
        let link_h = if n == 0 { 0.0 } else { ((main_top - 12.0 - (text_top + 62.0) - gap * (n as f32 - 1.0)) / n as f32).clamp(34.0, 50.0) };
        let links_h = if n == 0 { 0.0 } else { n as f32 * link_h + gap * (n as f32 - 1.0) };
        let links_top = main_top - 12.0 - links_h;
        if last {
            widgets::spaced_text(&p, Pos2::new(cx, y_title), "YOU'RE READY!", theme::title(28.0), theme::GOLD, 3.0);
        } else {
            widgets::spaced_text(&p, Pos2::new(cx, y_title), &format!("CHAPTER {ch} DONE"), theme::title(24.0), color::player_egui(2), 3.0);
            big_text(&p, Pos2::new(cx, y_title + 30.0), chap.name, 20.0, theme::TEXT_DIM, cw);
        }
        // What was learnt: the biggest size that fits between the title and the links.
        let region = (links_top - 8.0) - text_top;
        let size = fit_size(&p, chap.learnt, &[22.0, 20.0, 18.0, 16.5, 15.0, 14.0, 13.0], cw, region);
        big_text(&p, Pos2::new(cx, text_top + region * 0.5), chap.learnt, size, theme::TEXT, cw);
        widgets::screen_area(egui, "academy-end", |ui| {
            for (i, (id, label, style, a)) in links.iter().enumerate() {
                let r = rect_cs(Vec2::new(cx, links_top + link_h * 0.5 + i as f32 * (link_h + gap)), Vec2::new(cw, link_h)).to_egui();
                if widgets::neon_button(ui, r, id, label, None, *style, true).clicked() {
                    *act = Some(*a);
                }
            }
            let main = rect_cs(Vec2::new(cx, main_y), Vec2::new(cw, main_h)).to_egui();
            if last {
                if widgets::neon_button(ui, main, "done", "Done", None, ButtonStyle::Primary(theme::ACCENT), true).clicked() {
                    *act = Some(AcademyAction::Done);
                }
            } else {
                if widgets::neon_button(ui, main, "next", "Next", None, ButtonStyle::Primary(theme::ACCENT), true).clicked() {
                    *act = Some(AcademyAction::NextChapter);
                }
                let done = rect_cs(Vec2::new(cx, main_y + main_h * 0.5 + 8.0 + 18.0), Vec2::new(120.0, 36.0)).to_egui();
                if widgets::neon_button(ui, done, "done", "Done", None, ButtonStyle::Ghost, true).clicked() {
                    *act = Some(AcademyAction::Done);
                }
            }
        });
    }
}

/// A soft dark plate behind wrapped, centred text (where `big_text` will put it), so a bright ball
/// passing under the words does not wash them out.
fn plate(p: &egui::Painter, at: Pos2, text: &str, size: f32, max_w: f32, alpha: f32) {
    let mut job = egui::text::LayoutJob::simple(text.to_string(), theme::ui_bold(size), theme::TEXT, max_w);
    job.halign = egui::Align::Center;
    let g = p.layout_job(job);
    let r = egui::Rect::from_center_size(at, g.size() + egui::vec2(16.0, 6.0));
    p.rect_filled(r, 9.0, Color32::from_rgba_unmultiplied(3, 4, 12, (150.0 * alpha.clamp(0.0, 1.0)) as u8));
}

/// The biggest of `sizes` at which `text` wraps to at most `max_h` points tall in `max_w`.
fn fit_size(p: &egui::Painter, text: &str, sizes: &[f32], max_w: f32, max_h: f32) -> f32 {
    let mut size = sizes[sizes.len() - 1];
    for s in sizes.iter().copied() {
        size = s;
        let mut job = egui::text::LayoutJob::simple(text.to_string(), theme::ui_bold(s), theme::TEXT, max_w);
        job.halign = egui::Align::Center;
        if p.layout_job(job).size().y <= max_h {
            break;
        }
    }
    size
}

// ─── The lesson screen ──────────────────────────────────────────────────────

/// Screen y of field height `unit` (the field's x is irrelevant to y).
fn fy(vp: &Viewport, unit: f32) -> f32 {
    vp.to_screen(Vec2::new(0.5, unit)).y
}

/// The viewport the demo copy is drawn in while it is the top half: the field moved up by half its
/// height, so the demo's y 0..1 is the screen's upper half at the player's own scale, its goal line
/// on the midline.
fn demo_viewport(vp: &Viewport) -> Viewport {
    let half = vp.field.height() * 0.5;
    let up = Vec2::new(0.0, half);
    Viewport { field: Rect { min: vp.field.min - up, max: vp.field.max - up }, ..*vp }
}

impl AcademyScreen {
    fn ui_lesson(&mut self, egui: &egui::Context, ctx: &Ctx, act: &mut Option<AcademyAction>) {
        let vp = ctx.viewport;
        let Some(st) = self.st.as_ref() else { return };
        let p = egui.layer_painter(egui::LayerId::background());
        self.ui_strip(&p, &vp, st);
        self.ui_field_text(&p, &vp, st);
        let strip_mid = vp.hud.max.y - BAR_H * 0.5;
        widgets::screen_area(egui, "academy-lesson", |ui| {
            let skip = egui::Rect::from_center_size(Pos2::new(vp.screen.x - 10.0 - 34.0, strip_mid), egui::vec2(68.0, 30.0));
            if widgets::neon_button(ui, skip, "skip", "Skip", None, ButtonStyle::Ghost, true).clicked() {
                *act = Some(AcademyAction::Skip);
            }
        });
    }

    /// The strip above the field: the chapter, and a dot per lesson of it.
    fn ui_strip(&self, p: &egui::Painter, vp: &Viewport, st: &LessonState) {
        let l = st.lesson;
        let y = vp.hud.max.y - BAR_H * 0.5;
        let ids: Vec<u8> = chapter_lessons(l.chapter).map(|x| x.id).collect();
        let done = self.progress.as_ref();
        let live = ids.iter().position(|i| *i == l.id);
        let passed = st.run.passed();
        dots(p, Pos2::new(vp.screen.x * 0.5, y), ids.len(), |k| done.is_some_and(|d| d.is_done(ids[k])) || passed && ids[k] == l.id, live, 18.0);
        let cname = chapter(l.chapter).map_or("", |c| c.name).to_uppercase();
        p.text(Pos2::new(12.0, y), Align2::LEFT_CENTER, cname, theme::ui_medium(10.0), theme::TEXT_FAINT);
    }

    /// Everything written over the two halves: the labels, the teach line, the ask line and its dots,
    /// the hints, "Nice!". Positions follow the player's roof, so they sit under the divider while the
    /// demo is up and at the top once the roof has risen.
    fn ui_field_text(&self, p: &egui::Painter, vp: &Viewport, st: &LessonState) {
        let run = &st.run;
        let l = st.lesson;
        let (w, top) = (vp.screen.x, vp.field.min.y);
        let (fx0, fx1) = (vp.field.min.x, vp.field.max.x);
        let cx = w * 0.5;
        let text_w = (w - 24.0).min(320.0);
        let phase = run.phase();
        let watching = run.demo_full_screen();
        let demo_a = run.demo_alpha();
        let roof = fy(vp, run.ceiling());
        let lanes = st.view.as_ref().is_some_and(|v| v.layout.lanes.len() > 1) || st.demo_view.as_ref().is_some_and(|v| v.layout.lanes.len() > 1);
        let fade = |c: Color32, a: f32| c.gamma_multiply(a.clamp(0.0, 1.0));
        // Snap labels and lane names belong to the field being shown.
        {
            let (v, scene, roster, vpp) = if watching {
                (st.demo_view.as_ref(), &st.demo_scene, &st.demo_roster, *vp)
            } else {
                (st.view.as_ref(), &self.scene, &self.roster, *vp)
            };
            if let Some(v) = v {
                let off = scene.offset();
                if v.layout.lanes.len() > 1 {
                    hud::lane_labels(p, v, roster, &|f| vpp.to_screen(f) + off);
                } else {
                    hud::band_notices(p, v, &|f| vpp.to_screen(f) + off);
                }
            }
        }
        // Row 1: WATCH at the left, the SLOW MOTION tag at the right.
        // (The lane names run along the top in the Lanes lesson: everything moves down below them.)
        let pad = if lanes { vp.scale() * 0.13 + 10.0 } else { 0.0 };
        let row1 = top + 12.0 + pad;
        if st.run.demo_sim().is_some() && demo_a > 0.02 {
            let col = st.demo_roster.style(0).text_egui();
            p.text(Pos2::new(fx0 + 10.0, row1), Align2::LEFT_CENTER, "WATCH", theme::ui_bold(11.5), fade(col, demo_a));
        }
        if run.slow() {
            let a = 0.72 + 0.28 * (self.t * 2.4).sin();
            let font = theme::ui_bold(10.5);
            let gal = p.layout_no_wrap("SLOW MOTION".into(), font.clone(), theme::GOLD);
            let (pw, ph) = (gal.size().x + 16.0, 18.0);
            let rect = egui::Rect::from_min_size(Pos2::new(fx1 - 8.0 - pw, row1 - ph * 0.5), egui::vec2(pw, ph));
            p.rect(rect, ph * 0.5, Color32::from_rgba_unmultiplied(40, 30, 6, 200), Stroke::new(1.2_f32, fade(theme::GOLD, a)), StrokeKind::Inside);
            p.text(rect.center(), Align2::CENTER_CENTER, "SLOW MOTION", font, fade(theme::GOLD, a));
        }
        // YOU, under the divider, while the demo is still up.
        if matches!(phase, Phase::Split | Phase::Rising) && demo_a > 0.02 {
            p.text(Pos2::new(fx0 + 10.0, roof + 15.0), Align2::LEFT_CENTER, "YOU", theme::ui_bold(11.5), fade(self.roster.style(0).text_egui(), demo_a));
        }
        // The teach line, over the top half while the demo plays.
        let mut stack = top + 24.0 + pad;
        if st.run.demo_sim().is_some() && demo_a > 0.02 {
            let teach = run.teach_line();
            let size = fit_size(p, teach, &[16.0, 15.0, 14.0, 13.0], text_w, 2.0 * 20.0);
            let col = if st.pulse_t > 0.0 { theme::ACCENT } else { theme::TEXT };
            plate(p, Pos2::new(cx, stack + 20.0), teach, size, text_w, demo_a);
            let r = big_text(p, Pos2::new(cx, stack + 20.0), teach, size, fade(col, demo_a), text_w);
            stack = r.max.y + 6.0;
        }
        // The ask line: under the divider in the split, under the teach line when only watching, at
        // the top once alone. In Lanes it names the lane to aim for.
        let (done_steps, steps) = run.progress();
        let ask_y = if watching { stack + 8.0 } else { roof + 36.0 + pad };
        if !l.ask.is_empty() && !matches!(phase, Phase::WatchFirst) {
            let target = run.target_lane();
            let (text, col) = match target {
                Some(t) => (format!("Send it to {}", self.roster.name(t)), self.roster.style(t).text_egui()),
                None => (run.ask_line().to_string(), theme::GOLD),
            };
            let show_dots = phase != Phase::Watch && steps > 1;
            let shown = if run.passed() { steps } else { done_steps };
            ask_line(p, Pos2::new(cx, ask_y), &text, col, show_dots.then_some((steps as usize, shown as usize)));
        }
        // Before the first ball: put the thumbs down. Then hints, the pause, "Nice!".
        let mid_unit = 0.74 + 0.46 * (run.ceiling() - 1.0).clamp(0.0, 1.0);
        let mid = Pos2::new(cx, fy(vp, mid_unit));
        if st.paused {
            let first = run.t < 0.5;
            big_text(p, mid, if first { "Thumbs down to start" } else { "Put your thumbs back" }, 24.0, theme::GOLD, text_w);
            return;
        }
        if let Some(line) = run.pre_line() {
            big_text(p, mid, line, 26.0, theme::TEXT, text_w);
        } else if let Some(h) = run.hint() {
            let txt = h.text(&|s| self.roster.name(s).to_string());
            let size = fit_size(p, &txt, &[20.0, 18.0, 16.0, 14.5], text_w, 62.0);
            big_text(p, mid, &txt, size, theme::GOLD, text_w);
        }
        if let (Some(u), false) = (run.beat(), phase == Phase::Watch) {
            let pop = 1.0 + 0.25 * (1.0 - (u / 0.25).min(1.0));
            let y = fy(vp, 1.0 + 0.45 * run.ceiling().min(2.0) - 0.15);
            big_text(p, Pos2::new(cx, y), "Nice!", 44.0 * pop, color::player_egui(2), text_w);
            if let Some(c) = run.cheer() {
                big_text(p, Pos2::new(cx, y + 40.0), c, 20.0, theme::TEXT, text_w);
            }
        }
    }
}

/// "Catch a ball  ● ○": the ask line, with a dot per step when there is more than one.
fn ask_line(p: &egui::Painter, at: Pos2, text: &str, col: Color32, dots: Option<(usize, usize)>) {
    let font = theme::ui_bold(14.5);
    let gal = p.layout_no_wrap(text.to_string(), font.clone(), col);
    let dots_w = dots.map_or(0.0, |(n, _)| n as f32 * 17.0 + 6.0);
    let x0 = at.x - (gal.size().x + dots_w) * 0.5;
    // A soft shadow keeps it readable over the field.
    p.text(Pos2::new(x0, at.y + 1.2), Align2::LEFT_CENTER, text, font.clone(), Color32::from_rgba_premultiplied(0, 0, 0, 170));
    p.text(Pos2::new(x0, at.y), Align2::LEFT_CENTER, text, font, col);
    if let Some((n, done)) = dots {
        for i in 0..n {
            let c = Pos2::new(x0 + gal.size().x + 14.0 + i as f32 * 17.0, at.y);
            if i < done {
                p.circle_filled(c, 5.5, color::player_egui(2));
            } else {
                p.circle_stroke(c, 5.0, Stroke::new(1.6_f32, theme::TEXT_DIM));
            }
        }
    }
}

// ─── Lesson drawing ─────────────────────────────────────────────────────────

impl AcademyScreen {
    fn draw_lesson(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let vp = ctx.viewport;
        let Some(mut st) = self.st.take() else { return };
        let my = ctx.profile.style.mid_rgba();
        let pulse = 0.5 + 0.5 * (self.t * 3.2).sin();
        let run_phase = st.run.phase();
        // The player's field.
        if st.run.player_shown() {
            if let Some(v) = st.view.take() {
                self.scene.draw(canvas, &vp, &v, &self.roster, &st.thumbs_field);
                st.view = Some(v);
            }
            self.draw_player_extras(canvas, &vp, &st, my, pulse);
        }
        // The demo: another player's field, solid, in a cooler tint.
        if let (Some(dv), true) = (st.demo_view.take(), st.run.demo_sim().is_some()) {
            self.draw_demo(canvas, &vp, &mut st, &dv, pulse);
            st.demo_view = Some(dv);
        }
        // The strip above the field hides whatever the demo's tall frame spills up there.
        if st.run.player_shown() {
            let h = vp.hud.max.y;
            canvas.round_rect(Vec2::new(vp.screen.x * 0.5, h * 0.5), Vec2::new(vp.screen.x * 0.5, h * 0.5), 0.0, Rgba::hex(SPACE).alpha(0.97));
        }
        // The divider is the player's roof, sliding up and away as it rises.
        if matches!(run_phase, Phase::Split | Phase::Rising) {
            self.draw_divider(canvas, &vp, &st, my);
        }
        // A pause: the player's half dimmed, with the circles to go back to.
        if st.paused {
            let (a, b) = (vp.to_screen(Vec2::new(0.0, 0.0)), vp.to_screen(Vec2::new(1.0, st.run.ceiling())));
            canvas.round_rect((a + b) * 0.5, (b - a).abs() * 0.5, 0.0, Rgba([0.0, 0.0, 0.03, 0.55]));
            self.draw_circles(canvas, &vp, my, 1.2);
        } else if st.run.waiting_for_thumbs() {
            self.draw_circles(canvas, &vp, my, 1.0);
        }
        self.st = Some(st);
    }

    /// The player's roof when it is below the top of the field, the lit third of Aim, and the puff
    /// where a ball got past.
    fn draw_player_extras(&self, canvas: &mut Canvas, vp: &Viewport, st: &LessonState, my: Rgba, pulse: f32) {
        let k = vp.scale();
        let to = |f: Vec2| vp.to_screen(f);
        let roof = st.run.ceiling();
        let field_h = st.run.sim().tunables().field_h;
        // The dead space above a rising roof is dimmed as the demo fades from it.
        if roof < field_h - 1e-3 && matches!(st.run.phase(), Phase::Rising) {
            let (a, b) = (to(Vec2::new(0.0, field_h)), to(Vec2::new(1.0, roof)));
            canvas.round_rect((a + b) * 0.5, (b - a).abs() * 0.5, 0.0, Rgba([0.004, 0.005, 0.018, 0.6 * (1.0 - st.run.demo_alpha())]));
        }
        if st.lesson.setup.top == Top::WallThirds {
            if let Some(span) = st.run.lit_span() {
                draw_thirds(canvas, &to, k, roof, span, pulse);
            }
        } else if roof < field_h - 1e-3 {
            draw_roof_bar(canvas, to(Vec2::new(0.0, roof)), to(Vec2::new(1.0, roof)), my);
        }
        if let Some(t) = st.run.target_lane() {
            let lanes = &st.run.sim().layout().lanes;
            if let Some(i) = lanes.iter().position(|s| *s == t) {
                let (lo, hi) = st.run.sim().layout().lane_span(i, 1.0);
                let col = self.roster.rgba(t);
                let (a, b) = (to(Vec2::new(lo + 0.012, roof)), to(Vec2::new(hi - 0.012, roof)));
                canvas.glow((a + b) * 0.5 + Vec2::new(0.0, 14.0), (hi - lo) * k * 0.9, col.intensity(0.3 + 0.25 * pulse));
                for dy in [18.0, 32.0] {
                    let c = (a + b) * 0.5 + Vec2::new(0.0, dy);
                    canvas.polyline(&[c + Vec2::new(-8.0, 5.0), c, c + Vec2::new(8.0, 5.0)], 1.5, col.intensity(0.95 - dy * 0.012), 1.0);
                }
            }
        }
        if let Some((x, t)) = st.miss_fx {
            let a = (1.0 - t / 0.8).max(0.0);
            canvas.glow(to(Vec2::new(x, 0.02)), k * (0.12 + 0.2 * t), Rgba::hex(0x9aa3c7).intensity(0.5 * a));
        }
    }

    /// The demo copy: in the top half (or the whole field while it is all there is), solid.
    fn draw_demo(&self, canvas: &mut Canvas, vp: &Viewport, st: &mut LessonState, dv: &FieldView, pulse: f32) {
        let full = st.run.demo_full_screen();
        let dvp = if full { *vp } else { demo_viewport(vp) };
        let alpha = st.run.demo_alpha();
        let k = vp.scale();
        let to = |f: Vec2| dvp.to_screen(f);
        let col = st.demo_roster.rgba(0);
        if !full {
            // Its own backing, so it reads as another screen and not as the player's sky.
            let (a, b) = (vp.to_screen(Vec2::new(0.0, vp.field.height() / k)), vp.to_screen(Vec2::new(1.0, st.run.ceiling())));
            canvas.round_rect((a + b) * 0.5, (b - a).abs() * 0.5, 0.0, Rgba::hex(SPACE).alpha(0.9 * alpha));
        }
        let start = canvas.len();
        st.demo_scene.draw(canvas, &dvp, dv, &st.demo_roster, st.run.demo_thumbs());
        // Thumbs as soft discs.
        for t in st.run.demo_thumbs() {
            let c = to(Vec2::new(t.x.clamp(0.0, 1.0), t.y.clamp(0.0, dv.touch_zone)));
            canvas.soft_circle(c, k * 0.05, 6.0, col.intensity(0.4).alpha(0.8), 1.0);
            canvas.ring(c, k * 0.034, 1.6, col.whiten(0.4).intensity(1.6), 1.0);
        }
        // Its roof, and the lit third of Aim.
        if let Some(d) = st.run.demo_run() {
            let roof = d.ceiling();
            let field_h = d.sim().tunables().field_h;
            if d.lesson.setup.top == Top::WallThirds {
                if let Some(span) = d.lit_span() {
                    draw_thirds(canvas, &to, k, roof, span, pulse);
                }
            } else if roof < field_h - 1e-3 {
                draw_roof_bar(canvas, to(Vec2::new(0.0, roof)), to(Vec2::new(1.0, roof)), col);
            }
            if let Some(t) = d.target_lane() {
                if let Some(i) = d.sim().layout().lanes.iter().position(|s| *s == t) {
                    let (lo, hi) = d.sim().layout().lane_span(i, 1.0);
                    let c = self.roster.rgba(t);
                    let (a, b) = (to(Vec2::new(lo + 0.012, roof)), to(Vec2::new(hi - 0.012, roof)));
                    canvas.glow((a + b) * 0.5 + Vec2::new(0.0, 14.0), (hi - lo) * k * 0.9, c.intensity(0.3 + 0.25 * pulse));
                }
            }
        }
        canvas.fade_since(start, alpha);
    }

    /// The divider: the player's roof as a 2 point bar on a darker band across the screen, so the
    /// demo's field is never read as the player's. It rises with the roof and fades as it goes.
    fn draw_divider(&self, canvas: &mut Canvas, vp: &Viewport, st: &LessonState, my: Rgba) {
        let y = fy(vp, st.run.ceiling());
        let keep = 1.0 - st.run.rise();
        let w = vp.screen.x;
        canvas.round_rect(Vec2::new(w * 0.5, y), Vec2::new(w * 0.5, DIVIDER_H * 0.5), 0.0, Rgba([0.003, 0.004, 0.012, 0.94 * keep]));
        canvas.glow_line(Vec2::new(vp.field.min.x, y), Vec2::new(vp.field.max.x, y), 7.0, my.intensity(0.3 * keep));
        canvas.capsule(Vec2::new(0.0, y), Vec2::new(w, y), 1.0, my.whiten(0.45).intensity(1.7).alpha(keep), 1.0);
    }

    /// The pulsing circles to put the thumbs on.
    fn draw_circles(&self, canvas: &mut Canvas, vp: &Viewport, col: Rgba, strength: f32) {
        let k = vp.scale();
        let s = (BAND_WIDTH + 2.0 * 0.15).min(0.8);
        for (i, c) in [Vec2::new(0.5 - s * 0.5, CIRCLE_Y), Vec2::new(0.5 + s * 0.5, CIRCLE_Y)].iter().enumerate() {
            let s = vp.to_screen(*c);
            let pulse = 1.0 + 0.22 * (self.t * 3.4 + i as f32 * 1.3).sin();
            canvas.soft_circle(s, k * 0.05, 8.0, col.intensity(0.16 * strength).alpha(0.7), 1.0);
            canvas.ring(s, k * 0.05 * pulse, 3.0, col.whiten(0.3).intensity(1.8 * strength), 1.0);
            canvas.ring(s, k * 0.03, 1.5, col.whiten(0.5).intensity(1.2 * strength), 1.0);
            canvas.glow(s, k * 0.11, col.intensity(0.4 * strength));
        }
    }
}

/// A roof as a glowing bar.
fn draw_roof_bar(canvas: &mut Canvas, a: Vec2, b: Vec2, col: Rgba) {
    canvas.glow_line(a, b, 7.0, col.intensity(0.25));
    canvas.capsule(a, b, 1.0, col.whiten(0.3).intensity(1.6), 1.0);
}

/// A closed roof drawn as three target thirds at field height `roof`: all dim, the lit one bright with
/// a glow. `span` is the lit part, 0..1 along the roof.
fn draw_thirds(canvas: &mut Canvas, to: &dyn Fn(Vec2) -> Vec2, k: f32, roof: f32, span: (f32, f32), pulse: f32) {
    let acc = Rgba::hex(0xa3e635);
    for i in 0..3 {
        let (a, b) = (i as f32 / 3.0 + 0.012, (i as f32 + 1.0) / 3.0 - 0.012);
        let (pa, pb) = (to(Vec2::new(a, roof)) + Vec2::new(0.0, 2.0), to(Vec2::new(b, roof)) + Vec2::new(0.0, 2.0));
        let lit = (a + b) * 0.5 > span.0 && (a + b) * 0.5 < span.1;
        if lit {
            let c = (pa + pb) * 0.5;
            canvas.glow(c + Vec2::new(0.0, 4.0), (b - a) * k * 0.6, acc.intensity(0.22 + 0.2 * pulse));
            canvas.capsule(pa, pb, 3.2, acc.whiten(0.3).intensity(1.7 + 1.2 * pulse), 1.0);
        } else {
            canvas.capsule(pa, pb, 1.8, acc.intensity(0.35), 1.0);
        }
    }
}
