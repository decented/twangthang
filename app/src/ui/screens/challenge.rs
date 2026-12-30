//! A Climb challenge level on screen: a skill task with no opponent. The field and the
//! rules are [`crate::game::challenge::ChallengeRun`] (the Academy's machinery); this
//! screen is the HUD strip (the goal in one line, the counter, the clock, the stars still
//! to be had, the "How" hint), the countdown, the pause menu and the hand-over to the
//! Climb result card.

use super::briefing::Briefing;
use super::climb::{ClimbMapScreen, ClimbResultScreen};
use super::solo_game::seed_of;
use super::solo_game::ClimbRun;
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::cli::Options;
use crate::game::academy_pilot::AcademyPilot;
use crate::game::celebrate::paint_star;
use crate::game::challenge::{ChallengeKind, ChallengeRun, ChallengeSpec, Standing, SURVIVE_LIVES};
use crate::game::rocks;
use crate::game::solo::{self, Sector};
use crate::game::{FieldView, GameScene, StyledRoster};
use crate::haptics::Pulse;
use crate::render::color::{Rgba, Style};
use crate::render::{Canvas, FrameParams};
use crate::ui::hud::{self, HUD_H};
use crate::ui::{theme, widgets};
use egui::{Align2, Color32, Pos2};
use twang_core::{FieldEvent, Vec2};
use twang_session::SessionEvent;

/// Seconds of "3, 2, 1" before it starts.
const COUNTDOWN: f32 = 3.0;
/// Seconds the "cleared / failed" banner shows before the result card.
const OVER_HOLD: f32 = 2.0;
/// Seconds the "a little easier now" note shows.
const EASIER_SECS: f32 = 2.6;

fn hex_color32(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// The height of the strip's par line.
const PAR_LINE_H: f32 = 20.0;

/// Seconds as m:ss, rounded up.
fn clock_text(secs: f32) -> String {
    let s = secs.ceil().max(0.0) as u32;
    format!("{}:{:02}", s / 60, s % 60)
}

/// A challenge level being played.
pub struct ChallengeScreen {
    level: usize,
    run: ChallengeRun,
    scene: GameScene,
    roster: StyledRoster,
    pilot: Option<AcademyPilot>,
    view: Option<FieldView>,
    thumbs_field: Vec<Vec2>,
    t: f32,
    countdown: f32,
    /// The card that says what to do, until Start is tapped.
    brief: Option<Briefing>,
    paused: bool,
    over: Option<(Standing, f32)>,
    easier: f32,
    go_flash: f32,
    last_beat: Option<u32>,
    name: String,
    style: Style,
}

impl ChallengeScreen {
    /// Level `n` (a challenge level), for this player.
    pub fn new(n: usize, name: &str, style: impl Into<Style>, opts: &Options) -> ChallengeScreen {
        let mut spec: ChallengeSpec = solo::level(n).as_challenge().cloned().expect("level is not a challenge");
        rocks::dress(&mut spec.extras, seed_of(opts));
        Self::with_spec(n, spec, name, style, opts)
    }

    /// As [`ChallengeScreen::new`] with an explicit spec (tests and screenshots).
    pub fn with_spec(n: usize, spec: ChallengeSpec, name: &str, style: impl Into<Style>, opts: &Options) -> ChallengeScreen {
        let run = ChallengeRun::new(spec);
        let mut scene = GameScene::new(0xC4A1 ^ n as u64);
        scene.set_accent(Sector::of(n).accent());
        let style: Style = style.into();
        // The other field's player takes a palette colour that is not the player's.
        let other = if style == Style::palette(1) { Style::palette(2) } else { Style::palette(1) };
        ChallengeScreen {
            level: n,
            pilot: opts.autoplay.then(|| run.pilot()),
            run,
            scene,
            roster: StyledRoster { players: vec![(0, name.to_string(), style), (1, "Other player".to_string(), other)] },
            view: None,
            thumbs_field: Vec::new(),
            t: 0.0,
            countdown: COUNTDOWN,
            brief: None,
            paused: false,
            over: None,
            easier: 0.0,
            go_flash: 0.0,
            last_beat: None,
            name: name.to_string(),
            style,
        }
    }

    /// Hold everything behind a card that says what the level asks for, until Start is tapped
    /// (not when a script plays).
    pub fn briefed(mut self) -> ChallengeScreen {
        self.brief = self.pilot.is_none().then(|| Briefing::of(self.level));
        self
    }

    /// Is the card still up?
    pub fn briefing(&self) -> bool {
        self.brief.is_some()
    }

    /// The level number.
    pub fn level(&self) -> usize {
        self.level
    }

    /// The challenge run (tests).
    pub fn run(&self) -> &ChallengeRun {
        &self.run
    }

    /// How it ended, once it has.
    pub fn ending(&self) -> Option<Standing> {
        self.over.map(|(s, _)| s)
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    pub fn set_paused(&mut self, on: bool) {
        self.paused = on;
    }

    pub fn counting_down(&self) -> bool {
        self.countdown > 0.0
    }

    /// Skip the 3-2-1 (tests, screenshots).
    pub fn skip_countdown(&mut self) {
        self.countdown = 0.0;
    }

    /// The same level again.
    pub fn restart(&self, opts: &Options) -> ChallengeScreen {
        ChallengeScreen::new(self.level, &self.name, self.style, opts)
    }

    fn accent(&self) -> Color32 {
        hex_color32(Sector::of(self.level).accent())
    }

    fn build_view(&self) -> FieldView {
        FieldView::from_sim(self.run.run().sim(), 0.0, Vec::new())
    }

    fn result(&self, ctx: &Ctx) -> Transition {
        let (end, _) = self.over.unwrap_or((Standing::TimedOut, 0.0));
        let won = end == Standing::Passed;
        let run = ClimbRun {
            level: self.level,
            won,
            conceded: self.run.slips as u32,
            ms: (self.run.elapsed * 1000.0) as u32,
            stars: if won { self.run.stars() } else { 0 },
            challenge: Some(self.run.spec.kind),
        };
        Transition::To(Box::new(ClimbResultScreen::new(run, ctx.data_dir, ctx.opts)))
    }
}

impl Screen for ChallengeScreen {
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::Game
    }

    fn hud_height(&self) -> f32 {
        // One more line for the par clock.
        if self.run.spec.par > 0.0 {
            HUD_H + PAR_LINE_H
        } else {
            HUD_H
        }
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        let dt = ctx.dt.clamp(0.0, 0.1);
        self.t += dt;
        let vp = ctx.viewport;
        if self.pilot.is_none() {
            self.run.sim_mut().set_grip(ctx.profile.grip());
        }
        if self.brief.is_some() {
            ctx.thumbs.take_taps();
            self.view = Some(self.build_view());
            return Transition::None;
        }
        if self.paused {
            ctx.audio.set_hum(None);
            ctx.thumbs.take_taps();
            self.thumbs_field.clear();
            return Transition::None;
        }
        let thumbs: Vec<Vec2> = match self.pilot.as_mut() {
            Some(p) => p.touches(self.run.run().sim(), self.run.aim_point(), dt),
            None => {
                let _ = ctx.thumbs.take_taps();
                ctx.thumbs.field_points(self.run.run().sim().shard_hazard()).into_iter().map(|p| vp.to_field(p)).collect()
            }
        };
        self.thumbs_field.clone_from(&thumbs);
        self.easier = (self.easier - dt).max(0.0);
        self.go_flash = (self.go_flash - dt * 1.6).max(0.0);
        if self.countdown > 0.0 {
            let before = self.countdown;
            self.countdown = (self.countdown - dt).max(0.0);
            let n = self.countdown.ceil() as u32;
            if n >= 1 && self.last_beat != Some(n) {
                self.last_beat = Some(n);
                ctx.audio.play(Sfx::Count { n: n as u8 });
            }
            if before > 0.0 && self.countdown == 0.0 {
                ctx.audio.play(Sfx::Go);
                self.go_flash = 1.0;
            }
            // The field is there to move the band on; nothing is served yet.
            self.run.sim_mut().set_touches(&thumbs);
        } else if self.over.is_none() {
            let out = self.run.step(dt, &thumbs);
            let evs = out.events;
            if out.slipped {
                self.easier = EASIER_SECS;
            }
            if out.counted {
                ctx.haptics.pulse(Pulse::Catch);
            }
            // Once it is decided a ball that drops is nobody's loss.
            let survive = self.run.spec.kind == ChallengeKind::Survive && self.run.standing() == Standing::Running;
            self.view = Some(self.build_view());
            for ev in &evs {
                // Missing is a slip, not a disaster: only Survive (lives) makes a fuss.
                let quiet = matches!(ev, FieldEvent::GoalConceded { .. }) && !survive;
                if !quiet {
                    self.scene.on_event(&SessionEvent::Field(ev.clone()), self.view.as_ref(), &self.roster, ctx.audio, ctx.haptics);
                }
            }
            // The winning ball flies on out of the field before the banner comes up.
            if self.run.settled() {
                self.over = Some((self.run.standing(), 0.0));
                ctx.audio.set_hum(None);
                if self.run.standing() == Standing::Passed {
                    ctx.audio.play(Sfx::Go);
                    ctx.haptics.pulse(Pulse::PowerFire);
                } else {
                    ctx.audio.play(Sfx::Snap);
                }
            }
        } else if let Some((_, held)) = self.over.as_mut() {
            *held += dt;
            // The field goes on behind the banner.
            self.run.step(dt, &thumbs);
            self.view = Some(self.build_view());
        }
        if self.view.is_none() || self.countdown > 0.0 {
            self.view = Some(self.build_view());
        }
        let band = self.view.as_ref().and_then(|v| v.band.as_ref()).filter(|_| self.over.is_none());
        ctx.audio.set_band(band);
        self.scene.update(dt, self.view.as_ref(), &self.roster);
        ctx.backdrop.speed01 = self.scene.speed01;
        if let Some((_, held)) = self.over {
            if held >= OVER_HOLD {
                return self.result(ctx);
            }
        }
        Transition::None
    }

    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let vp = ctx.viewport;
        let Some(v) = self.view.take() else { return };
        self.scene.draw(canvas, &vp, &v, &self.roster, &self.thumbs_field);
        let accent = Rgba::hex(Sector::of(self.level).accent());
        let k = vp.scale();
        let pulse = 0.5 + 0.5 * (self.t * 3.2).sin();
        let p = |f: Vec2| vp.to_screen(f);
        // Targets and curve rings that are done stay lit.
        if matches!(self.run.spec.kind, ChallengeKind::Targets) {
            for (id, pos, r) in &v.rings {
                if self.run.ring_done(*id) {
                    canvas.circle_add(p(*pos), k * *r, accent.intensity(0.45));
                    canvas.ring(p(*pos), k * *r, 3.0, Rgba::WHITE.intensity(1.6), 1.0);
                }
            }
        }
        // Off the wall: the stretch of both side walls a bank shot comes off.
        if self.run.spec.kind == ChallengeKind::WallBank {
            for x in [0.0, 1.0] {
                let (a, b) = (p(Vec2::new(x, 0.85)), p(Vec2::new(x, 1.45)));
                canvas.glow_line(a, b, k * 0.06, accent.intensity(0.35 + 0.3 * pulse));
                canvas.capsule(a, b, 3.0, accent.whiten(0.4).intensity(1.8), 1.0);
            }
        }
        // Precision: the lit gap along the top edge, and the marks between the segments.
        if let Some((lo, hi)) = self.run.run().lit_span() {
            let n = self.run.run().judge.lit_n();
            for i in 1..n {
                let x = i as f32 / n as f32;
                canvas.capsule(p(Vec2::new(x, 2.0)), p(Vec2::new(x, 1.93)), 1.0, accent.intensity(0.7), 1.0);
            }
            let a = p(Vec2::new(lo + 0.008, 2.0));
            let b = p(Vec2::new(hi - 0.008, 2.0));
            canvas.glow_line(a, b, k * 0.07, accent.intensity(0.4 + 0.3 * pulse));
            canvas.capsule(a, b, 3.0, accent.whiten(0.4).intensity(2.0), 1.0);
        }
        self.view = Some(v);
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        if let Some(b) = &self.brief {
            if b.show(egui, ctx) {
                ctx.audio.play(Sfx::UiTick);
                self.brief = None;
            }
            return Transition::None;
        }
        let vp = ctx.viewport;
        let w = vp.screen.x;
        let p = egui.layer_painter(egui::LayerId::background());
        let accent = self.accent();
        let spec = &self.run.spec;
        let center = vp.field.center();
        let off = self.scene.offset();
        // ── The strip: sector and level, stars and clock, the goal, the counter, the How hint.
        let top = vp.hud.min.y;
        let sector = Sector::of(self.level);
        widgets::spaced_text_left(&p, Pos2::new(16.0, top + 14.0), &format!("{} · {}", sector.name(), spec.kind.name().to_uppercase()), theme::ui_bold(11.5), accent, 1.6);
        // Stars still to be had.
        let stars = self.run.stars() as usize;
        for i in 0..stars {
            paint_star(&p, Pos2::new(w - 18.0 - i as f32 * 17.0, top + 14.0), 6.5, true, theme::GOLD);
        }
        let clock = if spec.kind == ChallengeKind::Survive { format!("{:.0} s to go", self.run.secs_left().ceil()) } else { format!("{:.0} s", self.run.secs_left().ceil()) };
        p.text(Pos2::new(w - 18.0 - stars as f32 * 17.0 - 8.0, top + 14.0), Align2::RIGHT_CENTER, clock, theme::numbers(13.0), theme::TEXT);
        let gh = widgets::centered_text(&p, w * 0.5, top + 28.0, &spec.goal_line(), theme::ui_bold(14.0), theme::TEXT, w - 28.0);
        // The counter: dots for a handful, a bar for more.
        let goal = self.run.goal() as usize;
        let count = (self.run.count() as usize).min(goal);
        let cy = top + 32.0 + gh + 10.0;
        if goal <= 8 {
            for i in 0..goal {
                let c = Pos2::new(w * 0.5 + (i as f32 - (goal as f32 - 1.0) * 0.5) * 17.0, cy);
                if i < count {
                    p.circle_filled(c, 5.5, accent);
                } else {
                    p.circle_stroke(c, 5.0, egui::Stroke::new(1.6_f32, theme::TEXT_DIM));
                }
            }
        } else {
            let bw = (w - 120.0).min(260.0);
            let r = egui::Rect::from_center_size(Pos2::new(w * 0.5, cy), egui::vec2(bw, 8.0));
            p.rect_filled(r, 4.0, Color32::from_rgba_premultiplied(40, 44, 70, 200));
            let fill = egui::Rect::from_min_size(r.min, egui::vec2(bw * count as f32 / goal as f32, 8.0));
            p.rect_filled(fill, 4.0, accent);
            p.text(Pos2::new(r.max.x + 8.0, cy), Align2::LEFT_CENTER, format!("{count}/{goal}"), theme::numbers(12.0), theme::TEXT_DIM);
        }
        if spec.kind == ChallengeKind::Survive {
            for i in 0..SURVIVE_LIVES {
                let c = Pos2::new(24.0 + i as f32 * 18.0, cy);
                if i < self.run.lives() {
                    p.circle_filled(c, 6.0, color_orb());
                } else {
                    p.circle_stroke(c, 5.5, egui::Stroke::new(1.4_f32, theme::TEXT_DIM));
                }
            }
        }
        widgets::centered_text(&p, w * 0.5, cy + 12.0, &format!("How: {}", spec.kind.how()), theme::body(11.5), theme::TEXT_DIM, w - 28.0);
        // The par clock: the time that keeps the stars still to be had.
        if spec.par > 0.0 {
            let y = vp.hud.max.y - PAR_LINE_H * 0.5 - 2.0;
            let (n, text) = match self.run.par() {
                Some(par) => (self.run.stars() as usize, format!("under {}", clock_text(par))),
                None => (1, "no par now: just finish".to_string()),
            };
            let sw = 13.0;
            let tw = 7.0 * text.len() as f32 * 0.8;
            let x0 = w * 0.5 - (n as f32 * sw + 6.0 + tw) * 0.5;
            for i in 0..n {
                paint_star(&p, Pos2::new(x0 + sw * 0.5 + i as f32 * sw, y), 5.0, true, theme::GOLD);
            }
            p.text(Pos2::new(x0 + n as f32 * sw + 6.0, y), Align2::LEFT_CENTER, text, theme::numbers(12.0), theme::GOLD);
        }

        // ── Over the field.
        if let Some(v) = &self.view {
            hud::band_notices(&p, v, &|f| vp.to_screen(f) + off);
        }
        if self.countdown > 0.0 {
            let n = self.countdown.ceil().clamp(1.0, 3.0) as u32;
            let frac = self.countdown.fract();
            let frac = if frac == 0.0 { 1.0 } else { frac };
            let a = (0.35 + frac).min(1.0);
            widgets::shadow_text(&p, Pos2::new(center.x, center.y - 30.0), Align2::CENTER_CENTER, &n.to_string(), theme::title(110.0 * (1.0 + 0.25 * frac * frac)), theme::TEXT.gamma_multiply(a));
            p.text(Pos2::new(center.x, center.y + 50.0), Align2::CENTER_CENTER, format!("LEVEL {}", self.level), theme::ui_bold(16.0), theme::TEXT_DIM);
        } else if self.go_flash > 0.0 {
            let a = self.go_flash;
            widgets::shadow_text(&p, Pos2::new(center.x, center.y - 30.0), Align2::CENTER_CENTER, "GO!", theme::title(96.0 * (1.0 + (1.0 - a) * 0.3)), theme::GOLD.gamma_multiply(a));
        }
        if self.easier > 0.0 && self.over.is_none() {
            let a = (self.easier / 0.6).min(1.0);
            widgets::shadow_text(&p, Pos2::new(center.x, vp.field.min.y + 22.0), Align2::CENTER_CENTER, "A little easier now", theme::ui_bold(14.0), theme::GOLD.gamma_multiply(a));
        }
        if let (Some(h), None) = (self.run.run().hint(), self.over) {
            let txt = h.text(&|_| "the other player".to_string());
            widgets::centered_text(&p, center.x, vp.to_screen(Vec2::new(0.5, 1.36)).y, &txt, theme::ui_bold(18.0), theme::GOLD, w - 48.0);
        }
        // The banner when it is over.
        if let Some((end, held)) = self.over {
            let a = (held / 0.3).min(1.0);
            let (title, col) = match end {
                Standing::Passed => ("CHALLENGE CLEARED", theme::GOLD),
                Standing::TimedOut => ("OUT OF TIME", theme::DANGER),
                Standing::OutOfLives => ("OUT OF LIVES", theme::DANGER),
                Standing::Running => ("", theme::TEXT),
            };
            let r = egui::Rect::from_center_size(Pos2::new(center.x, center.y), egui::vec2(w, 120.0));
            p.rect_filled(r, 0.0, Color32::from_rgba_premultiplied(3, 4, 12, (200.0 * a) as u8));
            widgets::spaced_text(&p, Pos2::new(center.x, center.y - 8.0), title, theme::title(30.0), col.gamma_multiply(a), 3.0);
            if end == Standing::Passed {
                for i in 0..self.run.stars() as usize {
                    paint_star(&p, Pos2::new(center.x + (i as f32 - (self.run.stars() as f32 - 1.0) * 0.5) * 30.0, center.y + 34.0), 11.0, true, theme::GOLD.gamma_multiply(a));
                }
            } else {
                p.text(Pos2::new(center.x, center.y + 30.0), Align2::CENTER_CENTER, "Try again", theme::ui_bold(16.0), theme::TEXT_DIM.gamma_multiply(a));
            }
        }
        if self.paused {
            return self.pause_menu(egui, ctx);
        }
        Transition::None
    }

    /// System Back opens the pause menu; Back again resumes.
    fn back(&mut self, _ctx: &mut Ctx) -> Transition {
        if self.brief.is_some() {
            return Transition::To(Box::new(ClimbMapScreen::focused(self.level)));
        }
        self.paused = !self.paused;
        Transition::None
    }

    fn holds_link_prompts(&self) -> bool {
        true
    }

    fn release(&mut self, ctx: &mut Ctx) {
        ctx.audio.set_hum(None);
    }

    fn frame_params(&self) -> FrameParams {
        FrameParams { flash: self.scene.flash_params(), ..FrameParams::default() }
    }
}

fn color_orb() -> Color32 {
    crate::render::color::player_egui(2)
}

impl ChallengeScreen {
    fn pause_menu(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let vp = ctx.viewport;
        let p = egui.layer_painter(egui::LayerId::background());
        p.rect_filled(egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(vp.screen.x, vp.screen.y)), 0.0, Color32::from_rgba_premultiplied(3, 4, 12, 225));
        let cx = vp.screen.x * 0.5;
        let cy = vp.screen.y * 0.42;
        widgets::spaced_text(&p, Pos2::new(cx, cy - 96.0), "PAUSED", theme::title(30.0), theme::TEXT, 3.0);
        let bw = (vp.screen.x - 64.0).min(320.0);
        let resume = egui::Rect::from_center_size(Pos2::new(cx, cy + 20.0), egui::vec2(bw, 56.0));
        let restart = egui::Rect::from_center_size(Pos2::new(cx, cy + 90.0), egui::vec2(bw, 46.0));
        let leave = egui::Rect::from_center_size(Pos2::new(cx, cy + 148.0), egui::vec2(bw, 46.0));
        let mut out = Transition::None;
        widgets::screen_area(egui, "challenge-pause", |ui| {
            if widgets::neon_button(ui, resume, "resume", "Resume", None, widgets::ButtonStyle::Primary(theme::ACCENT), true).clicked() {
                self.paused = false;
            }
            if widgets::neon_button(ui, restart, "restart", "Restart", None, widgets::ButtonStyle::Secondary(theme::GOLD), true).clicked() {
                ctx.audio.set_hum(None);
                out = Transition::To(Box::new(self.restart(ctx.opts)));
            }
            if widgets::neon_button(ui, leave, "leave", "Back to the map", None, widgets::ButtonStyle::Secondary(theme::DANGER), true).clicked() {
                ctx.audio.set_hum(None);
                out = Transition::To(Box::new(ClimbMapScreen::focused(self.level)));
            }
        });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::solo::SoloProgress;
    use crate::ui::screens::test_support::{temp_dir, Harness};

    fn harness(autoplay: bool) -> Harness {
        let mut h = Harness::new();
        h.data_dir = temp_dir("challenge");
        h.opts.autoplay = autoplay;
        h
    }

    /// Run `s` on a virtual clock until it hands over (or `secs` pass).
    fn run(s: &mut ChallengeScreen, h: &mut Harness, secs: f32) -> Option<Box<dyn Screen>> {
        let dt = 1.0 / 30.0;
        let mut t = 0.0;
        while t < secs {
            if let Transition::To(n) = s.update(&mut h.ctx(dt, 0.0)) {
                return Some(n);
            }
            t += dt;
        }
        None
    }

    #[test]
    fn a_challenge_counts_down_then_plays_and_a_clean_run_saves_three_stars() {
        let mut h = harness(true);
        let mut s = ChallengeScreen::new(6, "Me", 0, &h.opts.clone());
        assert_eq!(s.level(), 6);
        assert!(s.counting_down());
        // The countdown holds the field: nothing is served, the clock does not run.
        for _ in 0..60 {
            assert!(s.update(&mut h.ctx(1.0 / 30.0, 0.0)).is_none());
        }
        assert!(s.counting_down() && s.run().elapsed == 0.0 && s.run().run().sim().balls().is_empty());
        let next = run(&mut s, &mut h, 120.0).expect("the pilot finishes level 6");
        assert_eq!(next.kind(), ScreenKind::SoloResult);
        assert_eq!(s.ending(), Some(Standing::Passed));
        let p = SoloProgress::load_or_default(&h.data_dir);
        assert_eq!(p.level_record(6).stars, s.run().stars(), "the tier it ended on");
        assert_eq!(s.run().stars(), 3, "no slips");
        let _ = std::fs::remove_dir_all(&h.data_dir);
    }

    #[test]
    fn running_out_of_time_saves_nothing() {
        let mut h = harness(false);
        let mut s = ChallengeScreen::new(8, "Me", 0, &h.opts.clone());
        let next = run(&mut s, &mut h, 200.0).expect("an idle player runs out of time");
        assert_eq!(next.kind(), ScreenKind::SoloResult);
        assert_eq!(s.ending(), Some(Standing::TimedOut));
        assert_eq!(SoloProgress::load_or_default(&h.data_dir), SoloProgress::default());
        let _ = std::fs::remove_dir_all(&h.data_dir);
    }

    #[test]
    fn back_pauses_and_the_menu_restarts_or_leaves() {
        let mut h = harness(false);
        let mut s = ChallengeScreen::new(3, "Me", 0, &h.opts.clone());
        s.skip_countdown();
        for _ in 0..30 {
            let _ = s.update(&mut h.ctx(1.0 / 30.0, 0.0));
        }
        let t0 = s.run().elapsed;
        assert!(s.back(&mut h.ctx(0.0, 0.0)).is_none() && s.paused());
        for _ in 0..60 {
            let _ = s.update(&mut h.ctx(1.0 / 30.0, 0.0));
        }
        assert_eq!(s.run().elapsed, t0, "the clock waits behind the menu");
        assert!(s.back(&mut h.ctx(0.0, 0.0)).is_none() && !s.paused());
        let again = s.restart(&h.opts);
        assert_eq!((again.level(), again.run().elapsed), (3, 0.0));
        assert!(s.hud_height() >= HUD_H);
        let _ = std::fs::remove_dir_all(&h.data_dir);
    }

    #[test]
    fn a_slip_shows_the_stars_left_and_the_easier_note() {
        let mut h = harness(false);
        let mut s = ChallengeScreen::new(8, "Me", 0, &h.opts.clone());
        s.skip_countdown();
        assert_eq!(s.run().stars(), 3);
        let mut t = 0.0;
        while s.run().slips == 0 && t < 60.0 {
            let _ = s.update(&mut h.ctx(1.0 / 30.0, 0.0));
            t += 1.0 / 30.0;
        }
        assert_eq!((s.run().slips, s.run().stars()), (1, 2));
        assert!(s.easier > 0.0, "the note is up");
        let _ = std::fs::remove_dir_all(&h.data_dir);
    }

    /// The par clock is a slip like a lost ball: past it the stars still to be had drop by one
    /// and the HUD says "A little easier now"; and the stars saved are the tier it finishes on.
    #[test]
    fn passing_par_eases_the_challenge_and_the_stars_saved_are_the_tier_it_ended_on() {
        let mut h = harness(true);
        let mut spec = solo::level(3).as_challenge().unwrap().clone();
        spec.goal = 12;
        spec.secs = 200.0;
        spec.par = 8.0;
        let mut s = ChallengeScreen::with_spec(3, spec, "Me", 0, &h.opts.clone());
        s.skip_countdown();
        assert_eq!((s.run().stars(), s.run().par()), (3, Some(8.0)));
        assert!(s.hud_height() > HUD_H, "the par line has room");
        let mut t = 0.0;
        while s.run().par_slips == 0 && t < 30.0 {
            assert_eq!(s.run().stars(), 3, "inside the par");
            assert_eq!(s.easier, 0.0);
            let _ = s.update(&mut h.ctx(1.0 / 30.0, 0.0));
            t += 1.0 / 30.0;
        }
        assert_eq!((s.run().par_slips, s.run().misses, s.run().stars()), (1, 0, 2), "a slip, though no ball was lost");
        assert!(s.easier > 0.0, "A little easier now");
        assert!((s.run().par().unwrap() - 8.0 * (1.0 + crate::game::challenge::PAR_STEP)).abs() < 1e-3);
        let next = run(&mut s, &mut h, 300.0).expect("the pilot finishes");
        assert_eq!(next.kind(), ScreenKind::SoloResult);
        assert_eq!(s.ending(), Some(Standing::Passed));
        let stars = s.run().stars();
        assert_eq!(stars, 3 - s.run().slips.min(2));
        assert!(stars < 3);
        assert_eq!(SoloProgress::load_or_default(&h.data_dir).level_record(3).stars, stars, "the stars saved are the tier it finished on");
        let _ = std::fs::remove_dir_all(&h.data_dir);
    }

    /// The card says what to do and holds the challenge until Start; Back leaves for the map. A
    /// retry goes straight to the countdown, and so does a scripted run.
    #[test]
    fn the_briefing_holds_the_challenge_until_start() {
        let mut h = harness(false);
        let mut s = ChallengeScreen::new(23, "Me", 0, &h.opts.clone()).briefed();
        assert!(s.briefing());
        assert!(run(&mut s, &mut h, 10.0).is_none());
        assert!(s.briefing() && s.counting_down() && s.countdown == COUNTDOWN, "nothing runs behind the card");
        assert!(!s.paused());
        let Transition::To(map) = s.back(&mut h.ctx(0.0, 0.0)) else { panic!("Back leaves") };
        assert_eq!(map.kind(), ScreenKind::ClimbMap);
        s.brief = None;
        let _ = run(&mut s, &mut h, 1.0);
        assert!(s.countdown < COUNTDOWN);
        assert!(!s.restart(&h.opts).briefing());
        let auto = harness(true);
        assert!(!ChallengeScreen::new(23, "Me", 0, &auto.opts).briefed().briefing());
        let _ = std::fs::remove_dir_all(&h.data_dir);
    }
}
