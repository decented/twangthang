//! Training: the list (How to Play and six drills) and the drill screen.
//!
//! A drill goes intro card, 3-2-1, sixty seconds (ninety for the Handicap
//! challenge), result card, all on one screen.
//! The drill logic is `twang_core`'s pure controllers (held in
//! [`AnyDrill`]); this file draws the field, the drill's own HUD (the streak for
//! Catch, the target zones for Fire, the widen-rate meter against the snap line
//! for Snap, the three lanes for Lanes, the level for the Handicap challenge) and
//! the medal reveal (or, for the challenge, the handicap on offer).

use super::solo::{paint_icon, Icon, SoloScreen};
use super::academy::AcademyScreen;
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::cli::Options;
use crate::game::celebrate::{draw_medal, medal_color, medal_name, Sparkles};
use crate::game::drill_run::{info, AnyDrill};
use crate::game::pilot::Pilot;
use crate::game::solo::{medal_from_u8, SoloProgress};
use crate::game::{FieldView, GameScene, StyledRoster};
use crate::haptics::Pulse;
use crate::platform::Rect;
use crate::render::color::{self, Rgba};
use crate::render::{Canvas, FrameParams};
use crate::ui::hud::HUD_H;
use crate::ui::widgets::{self, rect_cs, ButtonStyle};
use crate::ui::theme;
use egui::{Align2, Color32, Pos2, Stroke, StrokeKind};
use twang_core::{BandState, BotController, DrillEvent, DrillKind, FieldEvent, Medal, Tunables, Vec2, DRILL_SECS};
use twang_session::SessionEvent;

fn hex32(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

// ─── The list ───────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrainingAction {
    HowToPlay,
    Drill(DrillKind),
    Back,
}

pub struct TrainingScreen {
    t: f32,
    progress: Option<SoloProgress>,
}

/// Where the list's rows go. They shrink to fit short phones: How to play and all
/// the drills are always on screen together.
pub struct ListLayout {
    pub title_y: f32,
    pub rows: Vec<(TrainingAction, Rect)>,
}

impl Default for TrainingScreen {
    fn default() -> Self {
        Self::new()
    }
}

impl TrainingScreen {
    pub fn new() -> TrainingScreen {
        TrainingScreen { t: 0.0, progress: None }
    }

    pub fn with_progress(mut self, p: SoloProgress) -> TrainingScreen {
        self.progress = Some(p);
        self
    }

    pub fn act(&mut self, a: TrainingAction) -> Transition {
        match a {
            TrainingAction::HowToPlay => Transition::To(Box::new(AcademyScreen::new())),
            TrainingAction::Drill(k) => Transition::To(Box::new(DrillScreen::new(k))),
            TrainingAction::Back => Transition::To(Box::new(SoloScreen::new())),
        }
    }

    pub fn layout(ctx: &Ctx) -> ListLayout {
        let vp = &ctx.viewport;
        let w = vp.screen.x;
        let top = vp.insets.top;
        let cw = (w - 40.0).min(390.0);
        let compact = vp.screen.y < 760.0;
        let title_y = top + if compact { 70.0 } else { 88.0 };
        let y0 = title_y + if compact { 46.0 } else { 52.0 };
        // Clear of the gesture bar even where the inset reads zero (a 360 dp phone).
        let bottom = vp.screen.y - vp.insets.bottom.max(16.0) - 20.0;
        let n = DrillKind::ALL.len() + 1;
        let gap = if compact { 8.0 } else { 11.0 };
        let rh = ((bottom - y0 - gap * (n as f32 - 1.0)) / n as f32).clamp(54.0, 84.0);
        let actions = std::iter::once(TrainingAction::HowToPlay).chain(DrillKind::ALL.iter().map(|k| TrainingAction::Drill(*k)));
        let rows = actions.enumerate().map(|(i, a)| (a, rect_cs(Vec2::new(w * 0.5, y0 + rh * 0.5 + i as f32 * (rh + gap)), Vec2::new(cw, rh)))).collect();
        ListLayout { title_y, rows }
    }
}

impl Screen for TrainingScreen {
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::Training
    }

    fn back(&mut self, _ctx: &mut Ctx) -> Transition {
        self.act(TrainingAction::Back)
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        self.t += ctx.dt;
        if self.progress.is_none() {
            self.progress = Some(SoloProgress::load_or_default(ctx.data_dir));
        }
        ctx.thumbs.take_taps();
        Transition::None
    }

    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let l = Self::layout(ctx);
        let w = ctx.viewport.screen.x;
        canvas.glow(Vec2::new(w * 0.5, l.title_y + 8.0), 140.0, Rgba::hex(0xa3e635).intensity(0.08));
        for (a, r) in &l.rows {
            let hex = match a {
                TrainingAction::Drill(k) => info(*k).accent,
                _ => 0x22d3ee,
            };
            let col = Rgba::hex(hex);
            widgets::button_glow(canvas, *r, col, 0.3);
            canvas.glow(Vec2::new(r.min.x + 38.0, r.center().y), 30.0, col.intensity(0.2));
        }
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let l = Self::layout(ctx);
        let w = ctx.viewport.screen.x;
        let p = egui.layer_painter(egui::LayerId::background());
        widgets::spaced_text(&p, Pos2::new(w * 0.5, l.title_y), "TRAINING", theme::title(32.0), theme::TEXT, 3.0);
        p.text(Pos2::new(w * 0.5, l.title_y + 30.0), Align2::CENTER_CENTER, "Short drills. Earn the medals.", theme::ui_medium(14.5), theme::TEXT_DIM);
        let none = SoloProgress::default();
        let prog = self.progress.as_ref().unwrap_or(&none);
        let vp = ctx.viewport;
        let mut act = None;
        widgets::screen_area(egui, "training", |ui| {
            if widgets::back_button(ui, &vp, "‹ Back") {
                act = Some(TrainingAction::Back);
            }
            for (a, r) in &l.rows {
                let er = r.to_egui();
                let (name, sub, hex) = match a {
                    TrainingAction::HowToPlay => ("Academy".to_string(), "Chapters of short lessons, from the basics up".to_string(), 0x22d3ee),
                    TrainingAction::Drill(k) => (info(*k).name.to_string(), info(*k).tagline.to_string(), info(*k).accent),
                    TrainingAction::Back => continue,
                };
                let c = hex32(hex);
                let resp = widgets::neon_button(ui, er, &format!("{a:?}"), &name, Some(&sub), ButtonStyle::Secondary(c), true);
                if resp.clicked() {
                    act = Some(*a);
                }
                let icon = match a {
                    TrainingAction::HowToPlay => Icon::Thumbs,
                    TrainingAction::Drill(DrillKind::Catch) => Icon::Catch,
                    TrainingAction::Drill(DrillKind::Fire) => Icon::Fire,
                    TrainingAction::Drill(DrillKind::Snap) => Icon::Snap,
                    TrainingAction::Drill(DrillKind::Split) => Icon::Split,
                    TrainingAction::Drill(DrillKind::Lanes) => Icon::Lanes,
                    TrainingAction::Drill(DrillKind::Handicap) => Icon::Handicap,
                    TrainingAction::Back => continue,
                };
                paint_icon(ui.painter(), Pos2::new(er.min.x + 38.0, er.center().y), icon, c, self.t);
                if let TrainingAction::Drill(k) = a {
                    if k.medals().is_none() {
                        // The challenge has no medal: show the handicap it set.
                        ui.painter().text(Pos2::new(er.max.x - 28.0, er.center().y), Align2::CENTER_CENTER, crate::util::handicap_text(ctx.profile.handicap), theme::numbers(13.0), theme::TEXT_DIM);
                        continue;
                    }
                    let rec = prog.drill(*k);
                    let m = medal_from_u8(rec.medal);
                    let (_, mc) = medal_color(m);
                    let mc_pos = Pos2::new(er.max.x - 26.0, er.center().y - er.height() * 0.07);
                    ui.painter().circle(mc_pos, 11.0, if m == Medal::None { Color32::TRANSPARENT } else { mc.gamma_multiply(0.45) }, Stroke::new(2.0_f32, mc));
                    let txt = if rec.best > 0 { format!("{}", rec.best) } else { "-".to_string() };
                    ui.painter().text(Pos2::new(er.max.x - 26.0, er.center().y + er.height() * 0.26), Align2::CENTER_CENTER, txt, theme::numbers(11.5), theme::TEXT_DIM);
                }
            }
        });
        if let Some(a) = act {
            ctx.audio.play(Sfx::UiTick);
            return self.act(a);
        }
        Transition::None
    }
}

// ─── The drill ──────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    /// The card: what to do, why it matters.
    Intro,
    /// 3-2-1; the drill waits.
    Countdown,
    Run,
    Result,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrillAction {
    Start,
    /// The Handicap challenge's result card: save it as my handicap.
    SetHandicap,
    Retry,
    Resume,
    Training,
}

/// Seconds of the 3-2-1.
const COUNTDOWN_SECS: f32 = 3.0;
/// Seconds the result score takes to count up, and when the medal lands.
const COUNT_UP: f32 = 0.9;
const MEDAL_AT: f32 = 1.2;

struct Popup {
    text: String,
    age: f32,
    color: Color32,
    at: Vec2,
}

pub struct DrillScreen {
    kind: DrillKind,
    drill: AnyDrill,
    scene: GameScene,
    roster: StyledRoster,
    view: Option<FieldView>,
    thumbs_field: Vec<Vec2>,
    pub phase: Phase,
    phase_t: f32,
    t: f32,
    paused: bool,
    pilot: Option<Pilot>,
    bot: Option<BotController>,
    popups: Vec<Popup>,
    /// Fire: targets flash when one is hit.
    target_flash: f32,
    /// Catch: the streak number flashes on a score, and dims on a miss.
    streak_flash: f32,
    miss_flash: f32,
    /// Snap: the last fire's points, for the meter.
    last_fire: Option<(u32, f32)>,
    last_beat: Option<u32>,
    seed: u64,
    sparkles: Sparkles,
    /// Set when the minute ends: what the result card shows.
    pub outcome: Option<crate::game::solo::DrillOutcome>,
    before_best: u32,
    /// Handicap challenge: the handicap on offer when the time is up (tenths).
    handicap_result: Option<u8>,
    /// Handicap challenge: it was saved as my handicap.
    handicap_saved: bool,
    /// Handicap challenge: the level just moved up (+1) or down (-1), fading.
    level_flash: f32,
    /// Handicap challenge: the level last shown (tenths).
    last_level: u8,
    medal_shown: bool,
    stats: super::game::SceneStats,
}

impl DrillScreen {
    pub fn new(kind: DrillKind) -> DrillScreen {
        Self::with_seed(kind, std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1))
    }

    pub fn with_seed(kind: DrillKind, seed: u64) -> DrillScreen {
        DrillScreen {
            kind,
            drill: AnyDrill::new(kind, seed, Tunables::default()),
            scene: GameScene::new(seed ^ 0xD81),
            roster: StyledRoster::default(),
            view: None,
            thumbs_field: Vec::new(),
            phase: Phase::Intro,
            phase_t: 0.0,
            t: 0.0,
            paused: false,
            pilot: None,
            bot: None,
            popups: Vec::new(),
            target_flash: 0.0,
            streak_flash: 0.0,
            miss_flash: 0.0,
            last_fire: None,
            last_beat: None,
            seed,
            sparkles: Sparkles::new(seed ^ 0x5A),
            outcome: None,
            before_best: 0,
            handicap_result: None,
            handicap_saved: false,
            level_flash: 0.0,
            last_level: twang_core::HandicapDrill::START,
            medal_shown: false,
            stats: Default::default(),
        }
    }

    /// Skip the intro card (screenshots, tests, Retry).
    pub fn started(mut self) -> DrillScreen {
        self.start();
        self
    }

    /// Let a bot play (`--autoplay`, tests).
    pub fn autoplay(mut self) -> DrillScreen {
        self.bot = Some(crate::game::drill_run::demo_bot(self.seed));
        self
    }

    pub fn with_pilot(mut self, p: Pilot) -> DrillScreen {
        self.pilot = Some(p);
        self
    }

    pub fn kind_of_drill(&self) -> DrillKind {
        self.kind
    }

    pub fn drill(&self) -> &AnyDrill {
        &self.drill
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    /// The Handicap challenge's result on offer, in tenths (None until the time is up).
    pub fn handicap_result(&self) -> Option<u8> {
        self.handicap_result
    }

    /// The challenge's result was saved as the profile handicap.
    pub fn handicap_saved(&self) -> bool {
        self.handicap_saved
    }

    /// Test hook: change the result on offer.
    #[cfg(test)]
    pub fn offer_handicap_for_test(&mut self, tenths: u8) {
        self.handicap_result = Some(tenths);
    }

    /// Seconds since the result card appeared (0 before).
    pub fn result_age(&self) -> f32 {
        if self.phase == Phase::Result {
            self.phase_t
        } else {
            0.0
        }
    }

    fn start(&mut self) {
        if self.phase == Phase::Intro {
            self.phase = Phase::Countdown;
            self.phase_t = 0.0;
        }
    }

    pub fn act(&mut self, a: DrillAction, ctx: &mut Ctx) -> Transition {
        match a {
            DrillAction::Start => {
                self.start();
                Transition::None
            }
            DrillAction::SetHandicap => {
                if let Some(n) = self.handicap_result {
                    ctx.profile.handicap = twang_core::clamp_handicap(n);
                    ctx.profile.save(ctx.data_dir);
                    self.handicap_saved = true;
                    ctx.audio.play(Sfx::Chirp);
                }
                Transition::None
            }
            DrillAction::Resume => {
                self.paused = false;
                Transition::None
            }
            DrillAction::Retry => {
                let mut s = DrillScreen::new(self.kind).started();
                if ctx.opts.autoplay || self.bot.is_some() {
                    s = s.autoplay();
                }
                Transition::To(Box::new(s))
            }
            DrillAction::Training => {
                ctx.audio.set_hum(None);
                Transition::To(Box::new(TrainingScreen::new()))
            }
        }
    }

    fn finish(&mut self, ctx: &mut Ctx) {
        if let Some(h) = self.drill.handicap() {
            // The challenge has no score or medal to keep: the result is a handicap on offer.
            self.handicap_result = Some(h.result());
        } else {
            let score = self.drill.drill().score();
            let (mut progress, _) = SoloProgress::load(ctx.data_dir);
            self.before_best = progress.drill(self.kind).best;
            let outcome = progress.record_drill(self.kind, score);
            progress.save_best_effort(ctx.data_dir);
            self.outcome = Some(outcome);
        }
        self.phase = Phase::Result;
        self.phase_t = 0.0;
        self.sparkles.clear();
        ctx.audio.set_hum(None);
        ctx.audio.play(Sfx::Go);
    }

    /// Field coordinates → screen points, with the shake offset.
    fn fp(&self, ctx: &Ctx, p: Vec2) -> Vec2 {
        ctx.viewport.to_screen(p) + self.scene.offset()
    }

    fn handle_input(&mut self, ctx: &mut Ctx) {
        let vp = ctx.viewport;
        let _ = ctx.thumbs.take_taps();
        let dt = ctx.dt.clamp(0.0, 0.1);
        let touches = if let Some(b) = self.bot.as_mut() {
            b.update(self.drill.drill().sim(), dt).to_vec()
        } else if let Some(pl) = self.pilot.as_mut() {
            pl.touches(self.drill.drill().sim(), dt)
        } else {
            ctx.thumbs.points().into_iter().map(|p| vp.to_field(p)).collect()
        };
        self.thumbs_field = touches.clone();
        self.drill.drill_mut().set_touches(&touches);
    }

    fn react(&mut self, ctx: &mut Ctx) {
        let evs: Vec<DrillEvent> = self.drill.drill().events().to_vec();
        for ev in evs {
            match ev {
                DrillEvent::Field(fe) => {
                    if let FieldEvent::Fired { speed, .. } = &fe {
                        if self.kind == DrillKind::Snap {
                            self.last_fire = Some((twang_core::fire_points(*speed, &Tunables::default()), 1.6));
                        }
                    }
                    self.scene.on_event(&SessionEvent::Field(fe), self.view.as_ref(), &self.roster, ctx.audio, ctx.haptics);
                }
                DrillEvent::Spawned { .. } => {}
                DrillEvent::Scored { points, streak } => {
                    ctx.audio.play(Sfx::Chirp);
                    self.target_flash = 1.0;
                    self.streak_flash = 1.0;
                    let at = match self.kind {
                        DrillKind::Fire | DrillKind::Lanes => Vec2::new(0.5, 1.7),
                        _ => Vec2::new(0.5, 1.3),
                    };
                    let big = matches!(self.kind, DrillKind::Catch) && streak > 0 && streak % 5 == 0;
                    let text = if big { format!("x{streak}") } else { format!("+{points}") };
                    // The challenge shows its level changes instead of points.
                    if self.kind != DrillKind::Handicap {
                        self.popups.push(Popup { text, age: 0.0, color: if big { theme::GOLD } else { hex32(info(self.kind).accent) }, at });
                    }
                    if big {
                        ctx.audio.play(Sfx::Twang(0.6));
                    }
                }
                DrillEvent::Miss => {
                    self.miss_flash = 1.0;
                }
                DrillEvent::Penalty { points } => {
                    self.popups.push(Popup { text: format!("-{points}"), age: 0.0, color: theme::DANGER, at: Vec2::new(0.5, 1.2) });
                }
                DrillEvent::Level { tenths } => {
                    let up = tenths > self.last_level;
                    if tenths != self.last_level {
                        self.level_flash = if up { 1.0 } else { -1.0 };
                        let col = if up { hex32(info(self.kind).accent) } else { theme::DANGER };
                        self.popups.push(Popup { text: crate::util::handicap_text(tenths), age: 0.0, color: col, at: Vec2::new(0.5, 1.2) });
                        ctx.audio.play(if up { Sfx::Chirp } else { Sfx::UiTick });
                    }
                    self.last_level = tenths;
                }
                DrillEvent::Finished => {}
            }
        }
    }
}

impl Screen for DrillScreen {
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::Drill
    }

    fn hud_height(&self) -> f32 {
        HUD_H
    }

    /// Back: the intro and result cards leave for the list; a run opens its pause menu.
    fn back(&mut self, ctx: &mut Ctx) -> Transition {
        match self.phase {
            Phase::Intro | Phase::Result => self.act(DrillAction::Training, ctx),
            Phase::Countdown | Phase::Run => {
                self.paused = !self.paused;
                Transition::None
            }
        }
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        let dt = ctx.dt.clamp(0.0, 0.1);
        self.t += dt;
        // My thumb offset runs on my field (a pilot or the demo bot drives with the defaults).
        if self.pilot.is_none() && self.bot.is_none() {
            self.drill.drill_mut().set_grip(ctx.profile.grip());
        }
        if self.roster.players.is_empty() {
            self.roster = StyledRoster { players: vec![(0, ctx.online.play_name(&ctx.profile.name), ctx.profile.style)] };
        }
        if self.paused {
            ctx.audio.set_hum(None);
            ctx.thumbs.take_taps();
            return Transition::None;
        }
        self.phase_t += dt;
        for p in &mut self.popups {
            p.age += dt;
        }
        self.popups.retain(|p| p.age < 1.2);
        self.target_flash = (self.target_flash - dt * 3.0).max(0.0);
        self.streak_flash = (self.streak_flash - dt * 2.5).max(0.0);
        self.miss_flash = (self.miss_flash - dt * 2.0).max(0.0);
        self.level_flash -= self.level_flash.signum() * (dt * 2.0).min(self.level_flash.abs());
        if let Some((_, left)) = self.last_fire.as_mut() {
            *left -= dt;
        }
        if self.last_fire.is_some_and(|(_, l)| l <= 0.0) {
            self.last_fire = None;
        }
        match self.phase {
            Phase::Intro => {
                ctx.thumbs.take_taps();
            }
            Phase::Countdown => {
                self.handle_input(ctx);
                let n = (COUNTDOWN_SECS - self.phase_t).ceil().max(0.0) as u32;
                if n >= 1 && self.last_beat != Some(n) {
                    self.last_beat = Some(n);
                    ctx.audio.play(Sfx::Count { n: n as u8 });
                }
                if self.phase_t >= COUNTDOWN_SECS {
                    self.phase = Phase::Run;
                    self.phase_t = 0.0;
                    ctx.audio.play(Sfx::Go);
                }
                self.view = Some(FieldView::from_sim(self.drill.drill().sim(), 0.0, Vec::new()));
            }
            Phase::Run => {
                self.handle_input(ctx);
                self.drill.drill_mut().step(dt);
                self.view = Some(FieldView::from_sim(self.drill.drill().sim(), 0.0, Vec::new()));
                self.react(ctx);
                // Hums: near-snap while a ball is held, overcharge while charging.
                let holding = self.view.as_ref().and_then(|v| v.band.as_ref()).filter(|b| b.state == BandState::Holding);
                ctx.audio.set_band(self.view.as_ref().and_then(|v| v.band.as_ref()));
                if let Some(v) = &self.view {
                    self.stats.max_ball_speed = v.balls.iter().map(|b| b.vel.length()).fold(0.0, f32::max);
                    self.stats.held_for = if holding.is_some() { self.stats.held_for + dt } else { 0.0 };
                }
                if self.drill.drill().finished() {
                    self.finish(ctx);
                }
            }
            Phase::Result => {
                ctx.thumbs.take_taps();
                if !self.medal_shown && self.phase_t >= MEDAL_AT {
                    self.medal_shown = true;
                    if self.kind == DrillKind::Handicap {
                        let c = Vec2::new(ctx.viewport.screen.x * 0.5, Self::medal_y(ctx));
                        self.sparkles.burst(c, self.accent(), 36);
                        ctx.audio.play(Sfx::Chirp);
                    }
                    if let Some(o) = self.outcome {
                        let w = ctx.viewport.screen.x;
                        let c = Vec2::new(w * 0.5, Self::medal_y(ctx));
                        let (col, _) = medal_color(o.medal);
                        match o.medal {
                            Medal::None => ctx.audio.play(Sfx::Twang(0.15)),
                            m => {
                                self.sparkles.burst(c, col, if m == Medal::Gold { 60 } else { 36 });
                                if m == Medal::Gold || o.new_best {
                                    self.sparkles.shower(c - Vec2::new(0.0, 140.0), w - 40.0, &[col, Rgba::hex(0x22d3ee), Rgba::hex(0xf472b6)]);
                                }
                                let tension = match m {
                                    Medal::Bronze => 0.4,
                                    Medal::Silver => 0.65,
                                    _ => 0.95,
                                };
                                ctx.audio.play(Sfx::Fire { power: true, tension });
                                ctx.haptics.pulse(Pulse::PowerFire);
                            }
                        }
                    }
                }
                self.sparkles.update(dt);
            }
        }
        self.scene.update(dt, self.view.as_ref(), &self.roster);
        ctx.backdrop.speed01 = self.scene.speed01;
        Transition::None
    }

    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let vp = ctx.viewport;
        if self.phase != Phase::Result {
            if let Some(v) = self.view.take() {
                self.scene.draw(canvas, &vp, &v, &self.roster, &self.thumbs_field);
                self.view = Some(v);
            } else {
                let v = FieldView::from_sim(self.drill.drill().sim(), 0.0, Vec::new());
                self.scene.draw(canvas, &vp, &v, &self.roster, &[]);
            }
            self.draw_field_extras(ctx, canvas);
            if self.phase != Phase::Intro {
                self.draw_hud(ctx, canvas);
            }
        } else {
            self.draw_result(ctx, canvas);
        }
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let mut out = Transition::None;
        match self.phase {
            Phase::Intro => out = self.ui_intro(egui, ctx),
            Phase::Countdown | Phase::Run => {
                self.ui_hud(egui, ctx);
                if self.paused {
                    out = self.ui_pause(egui, ctx);
                }
            }
            Phase::Result => out = self.ui_result(egui, ctx),
        }
        out
    }

    fn frame_params(&self) -> FrameParams {
        FrameParams { flash: self.scene.flash_params(), ..FrameParams::default() }
    }

    fn stage_stats(&self) -> Option<super::game::SceneStats> {
        Some(self.stats)
    }

    fn release(&mut self, ctx: &mut Ctx) {
        ctx.audio.set_hum(None);
    }
}

// ─── Drawing the drill ──────────────────────────────────────────────────────

/// Which medals the score has reached so far (for the progress bar).
fn medal_ticks(m: &twang_core::Medals) -> [(Medal, u32); 3] {
    [(Medal::Bronze, m.bronze), (Medal::Silver, m.silver), (Medal::Gold, m.gold)]
}

/// The colour of lane `i` (from the left) in the Lanes drill.
fn lane_color(i: usize) -> Rgba {
    Rgba::hex([0x22d3ee, 0xa3e635, 0xf472b6][i % 3])
}

impl DrillScreen {
    fn accent(&self) -> Rgba {
        Rgba::hex(info(self.kind).accent)
    }

    /// Fire's targets and the Lanes drill's three lanes (the lit one bright), over the field.
    fn draw_field_extras(&self, ctx: &Ctx, canvas: &mut Canvas) {
        let vp = ctx.viewport;
        let k = vp.scale();
        let acc = self.accent();
        if let Some(targets) = self.drill.targets() {
            let moving = self.drill.elapsed() >= twang_core::TARGETS_MOVE_AT;
            for t in targets {
                let a = self.fp(ctx, Vec2::new(t.x - t.half_width, 2.0));
                let b = self.fp(ctx, Vec2::new(t.x + t.half_width, 2.0));
                let flash = self.target_flash;
                let pulse = 0.7 + 0.3 * (self.t * 4.0).sin();
                let c = (a + b) * 0.5;
                canvas.glow(c + Vec2::new(0.0, 10.0), t.half_width * k * 1.6, acc.intensity(0.28 + 0.6 * flash));
                canvas.capsule(a + Vec2::new(0.0, 3.0), b + Vec2::new(0.0, 3.0), 3.2, acc.whiten(0.3 + 0.5 * flash).intensity((1.6 + 1.4 * flash) * pulse), 1.0);
                // Chevrons pointing up into the target.
                for dy in [16.0, 28.0] {
                    let p = c + Vec2::new(0.0, dy);
                    canvas.polyline(&[p + Vec2::new(-7.0, 5.0), p, p + Vec2::new(7.0, 5.0)], 1.3, acc.intensity(0.9 - dy * 0.018), 1.0);
                }
                if moving {
                    canvas.glow(c, 6.0, Rgba::WHITE.intensity(0.2));
                }
            }
        }
        if let Some((lit, spans)) = self.drill.lanes() {
            for (i, (lo, hi)) in spans.iter().enumerate() {
                let col = lane_color(i);
                let a = self.fp(ctx, Vec2::new(lo + 0.012, 2.0));
                let b = self.fp(ctx, Vec2::new(hi - 0.012, 2.0));
                let c = (a + b) * 0.5;
                if i == lit {
                    let flash = self.target_flash;
                    let pulse = 0.7 + 0.3 * (self.t * 4.0).sin();
                    canvas.glow(c + Vec2::new(0.0, 12.0), (hi - lo) * k * 0.9, col.intensity(0.3 + 0.6 * flash));
                    canvas.capsule(a + Vec2::new(0.0, 3.0), b + Vec2::new(0.0, 3.0), 3.4, col.whiten(0.3 + 0.5 * flash).intensity((1.7 + 1.4 * flash) * pulse), 1.0);
                    for dy in [16.0, 28.0, 40.0] {
                        let p = c + Vec2::new(0.0, dy);
                        canvas.polyline(&[p + Vec2::new(-8.0, 5.0), p, p + Vec2::new(8.0, 5.0)], 1.4, col.intensity(0.95 - dy * 0.014), 1.0);
                    }
                } else {
                    canvas.capsule(a + Vec2::new(0.0, 3.0), b + Vec2::new(0.0, 3.0), 2.0, col.intensity(0.4), 1.0);
                }
            }
        }
        // Popups ride up from where they happened.
        let _ = k;
    }

    fn hud_rect(ctx: &Ctx) -> Rect {
        ctx.viewport.hud
    }

    /// The GPU half of the drill HUD: score progress, and the drill's gauge.
    fn draw_hud(&self, ctx: &Ctx, canvas: &mut Canvas) {
        let hud = Self::hud_rect(ctx);
        let w = ctx.viewport.screen.x;
        let acc = self.accent();
        let d = self.drill.drill();
        // Timer pill.
        let pill = Vec2::new(w * 0.5, hud.min.y + 17.0);
        let left = d.time_left();
        let warn = if left <= 10.0 && self.phase == Phase::Run { Rgba::hex(color::DANGER_HEX) } else { Rgba::rgb(0.5, 0.55, 1.0) };
        canvas.round_rect(pill, Vec2::new(46.0, 14.0), 14.0, Rgba([0.01, 0.012, 0.035, 0.85]));
        canvas.round_rect_line(pill, Vec2::new(46.0, 14.0), 14.0, 1.2, warn.intensity(0.6), 1.0);
        // Medal progress bar along the bottom of the strip.
        let bar_y = hud.max.y - 12.0;
        let (x0, x1) = (16.0, w - 16.0);
        canvas.capsule(Vec2::new(x0, bar_y), Vec2::new(x1, bar_y), 2.5, Rgba([0.05, 0.06, 0.12, 1.0]), 0.0);
        if let Some(medals) = self.kind.medals() {
            // Score towards gold, with a tick per medal.
            let gold = medals.gold.max(1) as f32;
            let frac = (d.score() as f32 / gold).clamp(0.0, 1.0);
            if frac > 0.0 {
                canvas.capsule(Vec2::new(x0, bar_y), Vec2::new(x0 + (x1 - x0) * frac, bar_y), 2.5, acc.intensity(1.5), 1.0);
            }
            for (m, thr) in medal_ticks(&medals) {
                let x = x0 + (x1 - x0) * (thr as f32 / gold).clamp(0.0, 1.0);
                let (mc, _) = medal_color(m);
                let got = d.score() >= thr;
                canvas.circle_add(Vec2::new(x, bar_y), if got { 5.0 } else { 3.6 }, mc.intensity(if got { 2.2 } else { 0.7 }));
                if got {
                    canvas.glow(Vec2::new(x, bar_y), 12.0, mc.intensity(0.5));
                }
            }
        } else {
            // No medals: the bar is the clock.
            let frac = (self.drill.elapsed() / self.kind.secs()).clamp(0.0, 1.0);
            if frac > 0.0 {
                canvas.capsule(Vec2::new(x0, bar_y), Vec2::new(x0 + (x1 - x0) * frac, bar_y), 2.5, acc.intensity(1.2), 1.0);
            }
        }
        // The drill's own gauge in the middle band of the strip.
        let mid = hud.min.y + 66.0;
        match self.kind {
            DrillKind::Catch => {
                // Drop-speed gauge: how fast the next ball comes.
                let speed = self.drill.drop_speed().unwrap_or(0.0);
                let k = ((speed - 0.7) / (2.4 - 0.7)).clamp(0.0, 1.0);
                let (gx0, gx1) = (w - 16.0 - 120.0, w - 16.0);
                canvas.capsule(Vec2::new(gx0, mid + 10.0), Vec2::new(gx1, mid + 10.0), 2.0, Rgba([0.05, 0.06, 0.12, 1.0]), 0.0);
                canvas.capsule(Vec2::new(gx0, mid + 10.0), Vec2::new(gx0 + (gx1 - gx0) * k, mid + 10.0), 2.0, acc.lerp(Rgba::hex(0xff4d5e), k).intensity(1.6), 1.0);
                // A flame behind the streak number.
                let sx = 16.0 + 40.0;
                let streak = d.streak();
                if streak > 0 {
                    canvas.glow(Vec2::new(sx, mid), 36.0 + 3.0 * (streak.min(20) as f32), acc.intensity(0.12 + 0.35 * self.streak_flash));
                }
                if self.miss_flash > 0.0 {
                    canvas.glow(Vec2::new(sx, mid), 40.0, Rgba::hex(color::DANGER_HEX).intensity(0.4 * self.miss_flash));
                }
            }
            DrillKind::Snap => {
                if let Some((rate, snap)) = self.drill.snap_meter() {
                    let (gx0, gx1) = (16.0, w - 16.0 - 74.0);
                    let top = (snap * 1.2).max(1e-3);
                    let at = |v: f32| gx0 + (gx1 - gx0) * (v / top).clamp(0.0, 1.0);
                    let y = mid - 4.0;
                    canvas.round_rect(Vec2::new((gx0 + gx1) * 0.5, y), Vec2::new((gx1 - gx0) * 0.5, 7.0), 4.0, Rgba([0.03, 0.035, 0.08, 1.0]));
                    canvas.round_rect_line(Vec2::new((gx0 + gx1) * 0.5, y), Vec2::new((gx1 - gx0) * 0.5, 7.0), 4.0, 1.0, Rgba::hex(0x2a305c), 1.0);
                    // The warning zone (near the snap line) and the line itself.
                    let near = snap * Tunables::default().near_snap_frac;
                    canvas.capsule(Vec2::new(at(near), y), Vec2::new(at(snap), y), 6.0, Rgba::hex(0xffb020).intensity(0.22), 1.0);
                    canvas.capsule(Vec2::new(at(snap), y - 11.0), Vec2::new(at(snap), y + 11.0), 1.6, Rgba::hex(color::DANGER_HEX).intensity(2.4), 1.0);
                    // The live widen rate.
                    let k = (rate / snap).clamp(0.0, 1.2);
                    let col = if k > 0.95 { Rgba::hex(color::DANGER_HEX) } else if k > Tunables::default().near_snap_frac { Rgba::hex(0xffb020) } else { acc };
                    if rate > 0.02 {
                        canvas.capsule(Vec2::new(gx0 + 4.0, y), Vec2::new(at(rate).max(gx0 + 5.0), y), 4.0, col.intensity(1.8), 1.0);
                        canvas.glow(Vec2::new(at(rate), y), 14.0, col.intensity(0.5));
                    }
                }
            }
            DrillKind::Handicap => {
                // Three pips: clean returns banked at this level.
                if let Some(h) = self.drill.handicap() {
                    for i in 0..twang_core::HandicapDrill::RETURNS_PER_LEVEL {
                        let at = Vec2::new(16.0 + 96.0 + i as f32 * 20.0, mid + 12.0);
                        let on = i < h.returns_at_level();
                        canvas.circle_add(at, if on { 5.5 } else { 4.0 }, if on { acc.intensity(2.0) } else { Rgba::hex(0x5e668c).intensity(0.6) });
                        if on {
                            canvas.glow(at, 12.0, acc.intensity(0.45));
                        }
                    }
                }
            }
            DrillKind::Fire | DrillKind::Split | DrillKind::Lanes => {}
        }
    }

    fn ui_hud(&self, egui: &egui::Context, ctx: &Ctx) {
        let vp = ctx.viewport;
        let w = vp.screen.x;
        let hud = Self::hud_rect(ctx);
        let p = egui.layer_painter(egui::LayerId::background());
        let d = self.drill.drill();
        let inf = info(self.kind);
        let acc = hex32(inf.accent);
        // Row 1: name, timer, score.
        let cy = hud.min.y + 17.0;
        widgets::spaced_text_left(&p, Pos2::new(14.0, cy), &inf.name.to_uppercase(), theme::ui_bold(12.5), acc, 1.6);
        let secs = d.time_left().ceil() as u32;
        let timer = format!("{}:{:02}", secs / 60, secs % 60);
        let tcol = if d.time_left() <= 10.0 && self.phase == Phase::Run { theme::DANGER } else { theme::TEXT };
        p.text(Pos2::new(w * 0.5, cy + 1.0), Align2::CENTER_CENTER, theme::digits(&timer), theme::numbers(17.0), tcol);
        let score = d.score().to_string();
        p.text(Pos2::new(w - 14.0, cy + 1.0), Align2::RIGHT_CENTER, &score, theme::stat(22.0), theme::TEXT);
        let sw = p.layout_no_wrap(score, theme::stat(22.0), theme::TEXT).size().x;
        let score_label = if self.kind == DrillKind::Handicap { "RETURNS" } else { "SCORE" };
        p.text(Pos2::new(w - 14.0 - sw - 6.0, cy + 2.0), Align2::RIGHT_CENTER, score_label, theme::ui_bold(10.0), theme::TEXT_DIM);
        // Row 2: the drill's own readout.
        let mid = hud.min.y + 66.0;
        match self.kind {
            DrillKind::Catch => {
                let streak = d.streak();
                let pop = 1.0 + 0.35 * self.streak_flash;
                let scol = if self.miss_flash > 0.3 { theme::DANGER } else if streak >= 5 { theme::GOLD } else { theme::TEXT };
                p.text(Pos2::new(16.0 + 40.0, mid - 2.0), Align2::CENTER_CENTER, streak.to_string(), theme::title(34.0 * pop), scol);
                p.text(Pos2::new(16.0 + 40.0, mid + 24.0), Align2::CENTER_CENTER, "STREAK", theme::ui_bold(10.0), theme::TEXT_DIM);
                p.text(Pos2::new(16.0 + 88.0, mid + 4.0), Align2::LEFT_CENTER, format!("best {}", d.best_streak()), theme::ui_medium(12.5), theme::TEXT_DIM);
                p.text(Pos2::new(w - 16.0, mid - 6.0), Align2::RIGHT_CENTER, "DROP SPEED", theme::ui_bold(10.0), theme::TEXT_DIM);
            }
            DrillKind::Fire => {
                let moving = self.drill.elapsed() >= twang_core::TARGETS_MOVE_AT;
                let line1 = if moving { "Targets are moving" } else { "Power shots only" };
                let line2 = if moving { "Lead them: aim a little ahead" } else { "Targets start moving at 0:20" };
                p.text(Pos2::new(16.0, mid - 6.0), Align2::LEFT_CENTER, line1, theme::ui_bold(15.0), if moving { theme::GOLD } else { theme::TEXT });
                p.text(Pos2::new(16.0, mid + 16.0), Align2::LEFT_CENTER, line2, theme::body(12.5), theme::TEXT_DIM);
                p.text(Pos2::new(w - 16.0, mid - 6.0), Align2::RIGHT_CENTER, format!("streak {}", d.streak()), theme::numbers(13.0), theme::TEXT);
                p.text(Pos2::new(w - 16.0, mid + 16.0), Align2::RIGHT_CENTER, format!("best {}", d.best_streak()), theme::body(12.0), theme::TEXT_DIM);
            }
            DrillKind::Snap => {
                if let Some((rate, snap)) = self.drill.snap_meter() {
                    let (gx0, gx1) = (16.0, w - 16.0 - 74.0);
                    let top = (snap * 1.2).max(1e-3);
                    let x = gx0 + (gx1 - gx0) * (snap / top);
                    p.text(Pos2::new(gx0, mid - 22.0), Align2::LEFT_CENTER, "WIDEN RATE", theme::ui_bold(10.0), theme::TEXT_DIM);
                    p.text(Pos2::new(x, mid - 22.0), Align2::CENTER_CENTER, "SNAP", theme::ui_bold(10.0), theme::DANGER);
                    p.text(Pos2::new(w - 16.0, mid - 4.0), Align2::RIGHT_CENTER, format!("{rate:.1} / {snap:.1}"), theme::numbers(12.5), if rate > snap * 0.95 { theme::DANGER } else { theme::TEXT });
                    let (txt, col) = match self.last_fire {
                        Some((pts, _)) => (format!("last fire: {pts} points"), theme::TEXT),
                        None => ("Fire hard. Stay under the line.".to_string(), theme::TEXT_DIM),
                    };
                    p.text(Pos2::new(16.0, mid + 18.0), Align2::LEFT_CENTER, txt, theme::body(12.5), col);
                }
            }
            DrillKind::Split => {
                let ready = self.view.as_ref().and_then(|v| v.band.as_ref()).is_some_and(|b| b.state == BandState::Overcharged);
                let (line1, line2) = if ready { ("Overcharged", "Let the ball hit the band") } else { ("Pinch and hold", "Till the band glows white") };
                p.text(Pos2::new(16.0, mid - 6.0), Align2::LEFT_CENTER, line1, theme::ui_bold(15.0), if ready { theme::GOLD } else { theme::TEXT });
                p.text(Pos2::new(16.0, mid + 16.0), Align2::LEFT_CENTER, line2, theme::body(12.5), theme::TEXT_DIM);
                p.text(Pos2::new(w - 16.0, mid - 6.0), Align2::RIGHT_CENTER, format!("streak {}", d.streak()), theme::numbers(13.0), theme::TEXT);
                p.text(Pos2::new(w - 16.0, mid + 16.0), Align2::RIGHT_CENTER, format!("best {}", d.best_streak()), theme::body(12.0), theme::TEXT_DIM);
            }
            DrillKind::Lanes => {
                p.text(Pos2::new(16.0, mid - 6.0), Align2::LEFT_CENTER, "Fire out the lit lane", theme::ui_bold(15.0), theme::TEXT);
                p.text(Pos2::new(16.0, mid + 16.0), Align2::LEFT_CENTER, "The other two do not count", theme::body(12.5), theme::TEXT_DIM);
                p.text(Pos2::new(w - 16.0, mid - 6.0), Align2::RIGHT_CENTER, format!("streak {}", d.streak()), theme::numbers(13.0), theme::TEXT);
                p.text(Pos2::new(w - 16.0, mid + 16.0), Align2::RIGHT_CENTER, format!("best {}", d.best_streak()), theme::body(12.0), theme::TEXT_DIM);
            }
            DrillKind::Handicap => {
                if let Some(h) = self.drill.handicap() {
                    // The live level, big; red when it just dropped, bright when it just rose.
                    let pop = 1.0 + 0.3 * self.level_flash.abs();
                    let lcol = if self.level_flash < -0.3 { theme::DANGER } else if self.level_flash > 0.3 { acc } else { theme::TEXT };
                    p.text(Pos2::new(16.0 + 44.0, mid - 2.0), Align2::CENTER_CENTER, crate::util::handicap_text(h.level()), theme::title(30.0 * pop), lcol);
                    p.text(Pos2::new(16.0 + 44.0, mid + 24.0), Align2::CENTER_CENTER, "HANDICAP", theme::ui_bold(10.0), theme::TEXT_DIM);
                    let more = twang_core::HandicapDrill::RETURNS_PER_LEVEL - h.returns_at_level();
                    p.text(Pos2::new(16.0 + 96.0 - 8.0, mid - 12.0), Align2::LEFT_CENTER, format!("{more} more to go up"), theme::ui_medium(12.0), theme::TEXT_DIM);
                    p.text(Pos2::new(w - 16.0, mid - 12.0), Align2::RIGHT_CENTER, "BEST HELD", theme::ui_bold(10.0), theme::TEXT_DIM);
                    p.text(Pos2::new(w - 16.0, mid + 10.0), Align2::RIGHT_CENTER, crate::util::handicap_text(h.result()), theme::numbers(16.0), theme::TEXT);
                }
            }
        }
        // Popups.
        for pop in &self.popups {
            let k = (pop.age / 1.2).clamp(0.0, 1.0);
            let a = (1.0 - k * k).clamp(0.0, 1.0);
            let s = self.fp(ctx, pop.at);
            let size = if pop.text.starts_with('x') { 36.0 } else { 28.0 };
            widgets::shadow_text(&p, Pos2::new(s.x, s.y - k * 40.0), Align2::CENTER_CENTER, &pop.text, theme::title(size), pop.color.gamma_multiply(a));
        }
        // Countdown / GO.
        let center = vp.field.center();
        if self.phase == Phase::Countdown {
            let left = COUNTDOWN_SECS - self.phase_t;
            let n = left.ceil().clamp(1.0, 3.0) as u32;
            let frac = left.fract();
            let pop = 1.0 + 0.25 * frac * frac;
            let a = (0.35 + frac).min(1.0);
            widgets::shadow_text(&p, Pos2::new(center.x, center.y - 30.0), Align2::CENTER_CENTER, &n.to_string(), theme::title(110.0 * pop), theme::TEXT.gamma_multiply(a));
            p.text(Pos2::new(center.x, center.y + 50.0), Align2::CENTER_CENTER, "GET READY", theme::ui_bold(16.0), theme::TEXT_DIM);
        } else if self.phase == Phase::Run && self.phase_t < 0.7 {
            let a = 1.0 - self.phase_t / 0.7;
            widgets::shadow_text(&p, Pos2::new(center.x, center.y - 30.0), Align2::CENTER_CENTER, "GO!", theme::title(96.0 * (1.0 + (1.0 - a) * 0.3)), color::player_egui(2).gamma_multiply(a));
        }
    }

    fn ui_pause(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let vp = ctx.viewport;
        let p = egui.layer_painter(egui::LayerId::background());
        p.rect_filled(egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(vp.screen.x, vp.screen.y)), 0.0, Color32::from_rgba_premultiplied(3, 4, 12, 225));
        let cx = vp.screen.x * 0.5;
        let cy = vp.screen.y * 0.42;
        widgets::spaced_text(&p, Pos2::new(cx, cy - 96.0), "PAUSED", theme::title(30.0), theme::TEXT, 3.0);
        widgets::centered_text(&p, cx, cy - 64.0, "The clock waits for you.", theme::body(14.0), theme::TEXT_DIM, (vp.screen.x - 64.0).min(320.0));
        let bw = (vp.screen.x - 64.0).min(320.0);
        let resume = egui::Rect::from_center_size(Pos2::new(cx, cy + 20.0), egui::vec2(bw, 56.0));
        let restart = egui::Rect::from_center_size(Pos2::new(cx, cy + 90.0), egui::vec2(bw, 46.0));
        let leave = egui::Rect::from_center_size(Pos2::new(cx, cy + 148.0), egui::vec2(bw, 46.0));
        let mut act = None;
        widgets::screen_area(egui, "drill-pause", |ui| {
            if widgets::neon_button(ui, resume, "resume", "Resume", None, ButtonStyle::Primary(theme::ACCENT), true).clicked() {
                act = Some(DrillAction::Resume);
            }
            if widgets::neon_button(ui, restart, "restart", "Restart", None, ButtonStyle::Secondary(theme::GOLD), true).clicked() {
                act = Some(DrillAction::Retry);
            }
            if widgets::neon_button(ui, leave, "leave", "Back to training", None, ButtonStyle::Secondary(theme::DANGER), true).clicked() {
                act = Some(DrillAction::Training);
            }
        });
        match act {
            Some(a) => self.act(a, ctx),
            None => Transition::None,
        }
    }

    // ─── Intro ──────────────────────────────────────────────────────────────

    fn ui_intro(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let vp = ctx.viewport;
        let w = vp.screen.x;
        let p = egui.layer_painter(egui::LayerId::background());
        let inf = info(self.kind);
        let acc = hex32(inf.accent);
        p.rect_filled(egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(w, vp.screen.y)), 0.0, Color32::from_rgba_premultiplied(3, 4, 12, 200));
        let cw = (w - 32.0).min(400.0);
        let tx = (w - cw) * 0.5 + 22.0;
        let tw = cw - 44.0;
        // Lay the paragraphs out first, so the card fits them.
        let g_what = p.layout(inf.what.to_string(), theme::ui_medium(15.0), theme::TEXT, tw);
        let g_why = p.layout(inf.why.to_string(), theme::body(14.0), theme::TEXT_DIM, tw);
        let g_score = p.layout(inf.scoring.to_string(), theme::body(14.0), theme::TEXT_DIM, tw);
        let best = SoloProgress::load_or_default(ctx.data_dir).drill(self.kind);
        let inner = 52.0 + 34.0 + (24.0 + g_what.size().y) + (14.0 + 24.0 + g_why.size().y) + (14.0 + 24.0 + g_score.size().y) + 20.0 + 44.0;
        let btn_h = 60.0;
        let ch = inner + 24.0 + btn_h + 20.0;
        let top = (vp.insets.top + 74.0).max((vp.screen.y - ch) * 0.42);
        let card = egui::Rect::from_min_size(Pos2::new((w - cw) * 0.5, top), egui::vec2(cw, ch));
        p.rect(card, 22.0, Color32::from_rgba_premultiplied(7, 9, 24, 245), Stroke::new(1.6_f32, acc), StrokeKind::Inside);
        let mut y = card.min.y + 30.0;
        widgets::spaced_text(&p, Pos2::new(card.center().x, y), &inf.name.to_uppercase(), theme::title(25.0), theme::TEXT, 2.5);
        y += 30.0;
        p.text(Pos2::new(card.center().x, y), Align2::CENTER_CENTER, inf.tagline, theme::ui_bold(15.0), acc);
        y += 28.0;
        widgets::section(&p, Pos2::new(tx, y), "WHAT TO DO");
        y += 14.0;
        let h = g_what.size().y;
        p.galley(Pos2::new(tx, y), g_what, theme::TEXT);
        y += h + 14.0;
        widgets::section(&p, Pos2::new(tx, y), "WHY IT MATTERS");
        y += 14.0;
        let h = g_why.size().y;
        p.galley(Pos2::new(tx, y), g_why, theme::TEXT_DIM);
        y += h + 14.0;
        widgets::section(&p, Pos2::new(tx, y), "SCORING");
        y += 14.0;
        let h = g_score.size().y;
        p.galley(Pos2::new(tx, y), g_score, theme::TEXT_DIM);
        y += h + 22.0;
        // Medal thresholds (the challenge has none: it shows the handicap you have now).
        if let Some(m) = self.kind.medals() {
            for (i, (medal, thr)) in medal_ticks(&m).iter().enumerate() {
                let cx = card.center().x + (i as f32 - 1.0) * (tw / 3.0);
                let (_, mc) = medal_color(*medal);
                let got = best.best >= *thr;
                p.circle(Pos2::new(cx - 22.0, y + 14.0), 9.0, if got { mc.gamma_multiply(0.5) } else { Color32::TRANSPARENT }, Stroke::new(2.0_f32, mc));
                p.text(Pos2::new(cx - 6.0, y + 14.0), Align2::LEFT_CENTER, thr.to_string(), theme::numbers(14.0), if got { theme::TEXT } else { theme::TEXT_DIM });
            }
            p.text(Pos2::new(card.center().x, y + 40.0), Align2::CENTER_CENTER, if best.best > 0 { format!("Your best: {}", best.best) } else { "No score yet".to_string() }, theme::ui_medium(12.5), theme::TEXT_FAINT);
        } else {
            p.text(Pos2::new(card.center().x, y + 14.0), Align2::CENTER_CENTER, "No medals, just your number", theme::ui_medium(13.0), theme::TEXT_DIM);
            p.text(Pos2::new(card.center().x, y + 40.0), Align2::CENTER_CENTER, format!("Your handicap now: {}", crate::util::handicap_text(ctx.profile.handicap)), theme::ui_medium(12.5), theme::TEXT_FAINT);
        }
        let start = egui::Rect::from_center_size(Pos2::new(card.center().x, card.max.y - 20.0 - btn_h * 0.5), egui::vec2(cw - 44.0, btn_h));
        let mut act = None;
        widgets::screen_area(egui, "drill-intro", |ui| {
            if widgets::back_button(ui, &vp, "‹ Back") {
                act = Some(DrillAction::Training);
            }
            if widgets::neon_button(ui, start, "start", "Start", Some(&format!("{} seconds", self.kind.secs() as u32)), ButtonStyle::Primary(acc), true).clicked() {
                act = Some(DrillAction::Start);
            }
        });
        match act {
            Some(a) => {
                ctx.audio.play(Sfx::UiTick);
                self.act(a, ctx)
            }
            None => Transition::None,
        }
    }

    // ─── Result ─────────────────────────────────────────────────────────────

    fn medal_y(ctx: &Ctx) -> f32 {
        ctx.viewport.insets.top + 205.0
    }

    fn result_buttons(ctx: &Ctx) -> [(DrillAction, Rect); 2] {
        let vp = &ctx.viewport;
        let w = vp.screen.x;
        let bw = (w - 48.0).min(340.0);
        let bottom = vp.screen.y - vp.insets.bottom - 24.0;
        [
            (DrillAction::Retry, rect_cs(Vec2::new(w * 0.5, bottom - 44.0 - 12.0 - 32.0), Vec2::new(bw, 64.0))),
            (DrillAction::Training, rect_cs(Vec2::new(w * 0.5, bottom - 22.0), Vec2::new(bw, 44.0))),
        ]
    }

    fn draw_result(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let w = ctx.viewport.screen.x;
        if self.kind == DrillKind::Handicap {
            // No medal: a glow and sparkles behind the number.
            let c = Vec2::new(w * 0.5, Self::medal_y(ctx));
            let acc = self.accent();
            canvas.glow(c, 230.0, acc.intensity(0.1 + 0.05 * (self.t * 2.0).sin()));
            self.sparkles.draw(canvas);
            for (i, (_, r)) in Self::result_buttons(ctx).iter().enumerate() {
                widgets::button_glow(canvas, *r, if i == 0 { acc } else { Rgba::hex(0x6d7cff) }, if i == 0 { 1.0 } else { 0.12 });
            }
            return;
        }
        let Some(o) = self.outcome else { return };
        let c = Vec2::new(w * 0.5, Self::medal_y(ctx));
        let (col, _) = medal_color(o.medal);
        let acc = self.accent();
        let tint = if o.medal == Medal::None { acc } else { col };
        canvas.glow(c, 230.0, tint.intensity(0.1 + 0.05 * (self.t * 2.0).sin()));
        if self.phase_t >= MEDAL_AT {
            let age = self.phase_t - MEDAL_AT;
            let pop = 1.0 + 0.6 * (-age * 6.0).exp() * (age * 12.0).cos().max(0.0);
            draw_medal(canvas, c, 56.0, o.medal, pop, self.t);
        } else {
            // Waiting for the medal: an empty rim.
            canvas.ring(c, 56.0, 1.6, Rgba::hex(0x5e668c).intensity(0.5), 1.0);
        }
        self.sparkles.draw(canvas);
        for (a, r) in Self::result_buttons(ctx) {
            widgets::button_glow(canvas, r, if a == DrillAction::Retry { acc } else { Rgba::hex(0x6d7cff) }, if a == DrillAction::Retry { 1.0 } else { 0.12 });
        }
    }

    /// The Handicap challenge's result: "Your handicap: ×N", and to keep it or not.
    fn ui_result_handicap(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let vp = ctx.viewport;
        let w = vp.screen.x;
        let p = egui.layer_painter(egui::LayerId::background());
        let acc = hex32(info(self.kind).accent);
        let top = vp.insets.top;
        let result = self.handicap_result.unwrap_or(twang_core::HANDICAP_MIN);
        widgets::spaced_text(&p, Pos2::new(w * 0.5, top + 52.0), "TIME UP", theme::title(30.0), theme::TEXT, 3.0);
        p.text(Pos2::new(w * 0.5, top + 82.0), Align2::CENTER_CENTER, "Handicap challenge", theme::ui_medium(15.0), acc);
        // The number counts up from 0.5 to the result.
        let k = (self.phase_t / COUNT_UP).clamp(0.0, 1.0);
        let shown = twang_core::HANDICAP_MIN + ((result - twang_core::HANDICAP_MIN) as f32 * (1.0 - (1.0 - k) * (1.0 - k))).round() as u8;
        let y = Self::medal_y(ctx) + 4.0;
        let line = format!("Your handicap: {}", crate::util::handicap_text(shown));
        let size = widgets::fit_size(&p, &line, theme::title, 40.0, 22.0, w - 32.0);
        widgets::shadow_text(&p, Pos2::new(w * 0.5, y), Align2::CENTER_CENTER, &line, theme::title(size), theme::TEXT);
        let tw = (w - 48.0).min(340.0);
        let mut ly = y + 40.0;
        ly += widgets::centered_text(&p, w * 0.5, ly, "The highest level you held for 3 returns.", theme::body(14.0), theme::TEXT_DIM, tw);
        if self.phase_t >= MEDAL_AT {
            ly += 8.0;
            if self.handicap_saved {
                widgets::centered_text(&p, w * 0.5, ly, "Saved. It is your handicap in every lobby, practice and solo game.", theme::ui_bold(14.0), theme::GOLD, tw);
            } else {
                widgets::centered_text(&p, w * 0.5, ly, &format!("Now: {}. Make it yours?", crate::util::handicap_text(ctx.profile.handicap)), theme::ui_medium(14.0), theme::TEXT, tw);
            }
        }
        let mut act = None;
        let saved = self.handicap_saved;
        widgets::screen_area(egui, "drill-result", |ui| {
            for (i, (a, r)) in Self::result_buttons(ctx).into_iter().enumerate() {
                // Before saving: Set as my handicap / Not now. After: Try again / Back.
                let (action, label, style) = match (i, saved) {
                    (0, false) => (DrillAction::SetHandicap, "Set as my handicap", ButtonStyle::Primary(acc)),
                    (1, false) => (DrillAction::Training, "Not now", ButtonStyle::Ghost),
                    (0, true) => (DrillAction::Retry, "Try again", ButtonStyle::Primary(acc)),
                    _ => (DrillAction::Training, "Back to training", ButtonStyle::Ghost),
                };
                if widgets::neon_button(ui, r.to_egui(), &format!("{a:?}{saved}"), label, None, style, true).clicked() {
                    act = Some(action);
                }
            }
        });
        match act {
            Some(a) => {
                ctx.audio.play(Sfx::UiTick);
                self.act(a, ctx)
            }
            None => Transition::None,
        }
    }

    fn ui_result(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        if self.kind == DrillKind::Handicap {
            return self.ui_result_handicap(egui, ctx);
        }
        let vp = ctx.viewport;
        let w = vp.screen.x;
        let p = egui.layer_painter(egui::LayerId::background());
        let inf = info(self.kind);
        let acc = hex32(inf.accent);
        let top = vp.insets.top;
        let Some(o) = self.outcome else { return Transition::None };
        widgets::spaced_text(&p, Pos2::new(w * 0.5, top + 52.0), "TIME UP", theme::title(30.0), theme::TEXT, 3.0);
        p.text(Pos2::new(w * 0.5, top + 82.0), Align2::CENTER_CENTER, inf.name, theme::ui_medium(15.0), acc);
        // The score counts up.
        let k = (self.phase_t / COUNT_UP).clamp(0.0, 1.0);
        let shown = (o.score as f32 * (1.0 - (1.0 - k) * (1.0 - k))).round() as u32;
        let y = Self::medal_y(ctx) + 112.0;
        widgets::shadow_text(&p, Pos2::new(w * 0.5, y), Align2::CENTER_CENTER, &shown.to_string(), theme::title(64.0), theme::TEXT);
        p.text(Pos2::new(w * 0.5, y + 38.0), Align2::CENTER_CENTER, "POINTS", theme::ui_bold(12.5), theme::TEXT_DIM);
        let mut ly = y + 74.0;
        if self.phase_t >= MEDAL_AT {
            let (_, mc) = medal_color(o.medal);
            let title = if o.medal == Medal::None { "NO MEDAL YET".to_string() } else { format!("{} MEDAL", medal_name(o.medal)) };
            widgets::spaced_text(&p, Pos2::new(w * 0.5, ly), &title, theme::title(22.0), mc, 3.0);
            ly += 30.0;
            let m = self.kind.medals().expect("a medal drill");
            let next = match o.medal {
                Medal::None => Some((m.bronze, "bronze")),
                Medal::Bronze => Some((m.silver, "silver")),
                Medal::Silver => Some((m.gold, "gold")),
                Medal::Gold => None,
            };
            let line = if o.new_medal {
                "A new medal for your collection".to_string()
            } else if o.new_best {
                format!("New best! (was {})", self.before_best)
            } else {
                format!("Your best: {}", o.best)
            };
            p.text(Pos2::new(w * 0.5, ly), Align2::CENTER_CENTER, line, theme::ui_bold(15.0), if o.new_best || o.new_medal { theme::GOLD } else { theme::TEXT_DIM });
            ly += 26.0;
            if let Some((thr, name)) = next {
                p.text(Pos2::new(w * 0.5, ly), Align2::CENTER_CENTER, format!("{} more for {name}", thr.saturating_sub(o.score)), theme::body(13.5), theme::TEXT_DIM);
            } else {
                p.text(Pos2::new(w * 0.5, ly), Align2::CENTER_CENTER, "Top medal. Nothing left to prove here.", theme::body(13.5), theme::TEXT_DIM);
            }
            ly += 22.0;
            let _ = ly;
        }
        let mut act = None;
        widgets::screen_area(egui, "drill-result", |ui| {
            for (a, r) in Self::result_buttons(ctx) {
                let (label, style) = match a {
                    DrillAction::Retry => ("Try again", ButtonStyle::Primary(acc)),
                    _ => ("Back to training", ButtonStyle::Ghost),
                };
                if widgets::neon_button(ui, r.to_egui(), &format!("{a:?}"), label, None, style, true).clicked() {
                    act = Some(a);
                }
            }
        });
        match act {
            Some(a) => {
                ctx.audio.play(Sfx::UiTick);
                self.act(a, ctx)
            }
            None => Transition::None,
        }
    }
}

/// Convenience for the screenshot tool and `--autoplay`: a drill running with a bot.
pub fn demo_drill(kind: DrillKind, opts: &Options) -> DrillScreen {
    let mut s = DrillScreen::with_seed(kind, opts.seed.unwrap_or(7)).started();
    if opts.autoplay || opts.pilot.is_none() {
        s = s.autoplay();
    }
    s
}

/// 60 s as an integer, for tests.
pub const DRILL_LEN: f32 = DRILL_SECS;
