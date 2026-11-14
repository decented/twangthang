//! Endless: how a run starts, and its result card.
//!
//! The match itself is [`SoloGameScreen`] in Endless mode. The result card
//! counts the score up, flags a new best (with sparks and a pluck), and says how
//! high the bot got ("Lv 9", or "Ace" if you took it all the way).

use super::solo::SoloScreen;
use super::solo_game::{EndlessRun, SoloGameScreen};
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::game::celebrate::Sparkles;
use crate::game::solo::{ace_level, fmt_time, EndlessOutcome, SoloProgress};
use crate::haptics::Pulse;
use crate::render::color::Rgba;
use crate::render::Canvas;
use crate::ui::theme;
use crate::ui::widgets::{self, ButtonStyle};
use egui::{Align2, Color32, Pos2};
use std::path::Path;
use twang_core::Vec2;

/// A fresh Endless run for this player.
pub fn start_endless(ctx: &Ctx) -> Transition {
    Transition::To(Box::new(endless_for(ctx)))
}

pub fn endless_for(ctx: &Ctx) -> SoloGameScreen {
    let name = ctx.online.play_name(&ctx.profile.name);
    SoloGameScreen::endless(&name, ctx.profile.style, ctx.profile.handicap, ctx.online.dev.tunables.clone(), ctx.opts)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndlessResultAction {
    Again,
    Solo,
}

/// Seconds the score takes to count up.
const COUNT_SECS: f32 = 0.9;

pub struct EndlessResultScreen {
    pub run: EndlessRun,
    pub outcome: EndlessOutcome,
    /// The best score before this run (to show "best 12").
    before_best: u32,
    t: f32,
    sparkles: Sparkles,
    celebrated: bool,
}

impl EndlessResultScreen {
    /// Record the run in `solo.json` and show it.
    pub fn new(run: EndlessRun, data_dir: &Path) -> EndlessResultScreen {
        Self::with_save(run, data_dir, true)
    }

    /// [`Self::new`], saving only if `save`: a run on changed rules (the developer
    /// panel's tunables) is shown, but not kept as a best.
    pub fn with_save(run: EndlessRun, data_dir: &Path, save: bool) -> EndlessResultScreen {
        let (mut progress, _) = SoloProgress::load(data_dir);
        let before_best = progress.endless.best_score;
        let outcome = progress.record_endless(run.score, run.peak_level);
        if save {
            progress.save_best_effort(data_dir);
        }
        EndlessResultScreen { run, outcome, before_best, t: 0.0, sparkles: Sparkles::new(run.score as u64 ^ 0xE1D1), celebrated: false }
    }

    pub fn act(&mut self, a: EndlessResultAction, ctx: &mut Ctx) -> Transition {
        match a {
            EndlessResultAction::Again => start_endless(ctx),
            EndlessResultAction::Solo => Transition::To(Box::new(SoloScreen::new())),
        }
    }

    fn buttons(ctx: &Ctx) -> [(EndlessResultAction, crate::platform::Rect); 2] {
        let vp = &ctx.viewport;
        let w = vp.screen.x;
        let bw = (w - 48.0).min(340.0);
        let bottom = vp.screen.y - vp.insets.bottom - 24.0;
        [
            (EndlessResultAction::Again, widgets::rect_cs(Vec2::new(w * 0.5, bottom - 44.0 - 12.0 - 32.0), Vec2::new(bw, 64.0))),
            (EndlessResultAction::Solo, widgets::rect_cs(Vec2::new(w * 0.5, bottom - 22.0), Vec2::new(bw, 44.0))),
        ]
    }

    fn score_y(ctx: &Ctx) -> f32 {
        ctx.viewport.insets.top + 215.0
    }

    fn counted(&self) -> u32 {
        let k = (self.t / COUNT_SECS).clamp(0.0, 1.0);
        let eased = 1.0 - (1.0 - k) * (1.0 - k);
        (self.run.score as f32 * eased).round() as u32
    }
}

impl Screen for EndlessResultScreen {
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::SoloResult
    }

    fn back(&mut self, ctx: &mut Ctx) -> Transition {
        self.act(EndlessResultAction::Solo, ctx)
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        let dt = ctx.dt.clamp(0.0, 0.1);
        let before = self.t;
        self.t += dt;
        ctx.thumbs.take_taps();
        let w = ctx.viewport.screen.x;
        let y = Self::score_y(ctx);
        // A tick while the number climbs.
        if before < COUNT_SECS && self.t < COUNT_SECS + dt && ((before * 14.0) as u32) != ((self.t * 14.0) as u32) && self.run.score > 0 {
            ctx.audio.play(Sfx::UiTick);
        }
        if !self.celebrated && self.t >= COUNT_SECS {
            self.celebrated = true;
            if self.outcome.new_best_score && self.run.score > 0 {
                self.sparkles.burst(Vec2::new(w * 0.5, y), Rgba::hex(0xfbbf24), 40);
                self.sparkles.shower(Vec2::new(w * 0.5, y - 120.0), w - 40.0, &[Rgba::hex(0xfbbf24), Rgba::hex(0xff8a3d)]);
                ctx.audio.play(Sfx::Fire { power: true, tension: 0.9 });
                ctx.haptics.pulse(Pulse::PowerFire);
            } else if self.outcome.reached_ace {
                self.sparkles.burst(Vec2::new(w * 0.5, y + 70.0), Rgba::hex(0xff4d5e), 30);
                ctx.audio.play(Sfx::Chirp);
            } else {
                ctx.audio.play(Sfx::Twang(0.3));
            }
        }
        self.sparkles.update(dt);
        Transition::None
    }

    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let w = ctx.viewport.screen.x;
        let y = Self::score_y(ctx);
        let hot = if self.outcome.new_best_score && self.run.score > 0 { Rgba::hex(0xfbbf24) } else { Rgba::hex(0xff8a3d) };
        canvas.glow(Vec2::new(w * 0.5, y), 210.0, hot.intensity(0.1 + 0.05 * (self.t * 2.0).sin()));
        canvas.ring(Vec2::new(w * 0.5, y), 92.0, 1.4, hot.intensity(0.5), 1.0);
        canvas.ring(Vec2::new(w * 0.5, y), 100.0, 0.8, hot.intensity(0.25), 1.0);
        self.sparkles.draw(canvas);
        for (a, r) in Self::buttons(ctx) {
            widgets::button_glow(canvas, r, if a == EndlessResultAction::Again { Rgba::hex(0xa3e635) } else { Rgba::hex(0x6d7cff) }, if a == EndlessResultAction::Again { 1.0 } else { 0.12 });
        }
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let vp = ctx.viewport;
        let w = vp.screen.x;
        let p = egui.layer_painter(egui::LayerId::background());
        let top = vp.insets.top;
        widgets::spaced_text(&p, Pos2::new(w * 0.5, top + 70.0), "RUN OVER", theme::title(30.0), theme::TEXT, 3.0);
        p.text(Pos2::new(w * 0.5, top + 100.0), Align2::CENTER_CENTER, "Endless", theme::ui_medium(15.0), Color32::from_rgb(0xff, 0x8a, 0x3d));
        let y = Self::score_y(ctx);
        widgets::shadow_text(&p, Pos2::new(w * 0.5, y - 6.0), Align2::CENTER_CENTER, &self.counted().to_string(), theme::title(76.0), theme::TEXT);
        p.text(Pos2::new(w * 0.5, y + 40.0), Align2::CENTER_CENTER, if self.run.score == 1 { "GOAL" } else { "GOALS" }, theme::ui_bold(13.0), theme::TEXT_DIM);
        let shown = self.t >= COUNT_SECS;
        let mut ly = y + 118.0;
        if shown {
            if self.outcome.new_best_score && self.run.score > 0 {
                widgets::spaced_text(&p, Pos2::new(w * 0.5, ly), "NEW BEST", theme::title(20.0), theme::GOLD, 3.0);
            } else {
                p.text(Pos2::new(w * 0.5, ly), Align2::CENTER_CENTER, format!("Best {}", self.before_best.max(self.run.score)), theme::ui_bold(16.0), theme::TEXT_DIM);
            }
            ly += 34.0;
            let lvl = self.run.peak_level;
            let ace = lvl >= ace_level();
            let (text, col) = if ace { ("You reached Ace!".to_string(), theme::DANGER) } else { (format!("The bot reached Lv {lvl}"), theme::TEXT) };
            p.text(Pos2::new(w * 0.5, ly), Align2::CENTER_CENTER, text, theme::ui_bold(16.0), col);
            ly += 26.0;
            let mut line = format!("{} survived", fmt_time((self.run.secs * 1000.0) as u32));
            if self.outcome.new_best_peak && self.outcome.peak_level > 1 {
                line.push_str("  ·  highest level yet");
            }
            p.text(Pos2::new(w * 0.5, ly), Align2::CENTER_CENTER, line, theme::ui_medium(13.5), theme::TEXT_DIM);
        }
        let mut act = None;
        widgets::screen_area(egui, "endless-result", |ui| {
            for (a, r) in Self::buttons(ctx) {
                let (label, style) = match a {
                    EndlessResultAction::Again => ("Go again", ButtonStyle::Primary(Color32::from_rgb(0xa3, 0xe6, 0x35))),
                    EndlessResultAction::Solo => ("Back to solo", ButtonStyle::Ghost),
                };
                if widgets::neon_button(ui, r.to_egui(), &format!("{a:?}"), label, None, style, true).clicked() {
                    act = Some(a);
                }
            }
        });
        if let Some(a) = act {
            ctx.audio.play(Sfx::UiTick);
            return self.act(a, ctx);
        }
        Transition::None
    }
}
