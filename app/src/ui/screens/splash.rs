//! Splash: the wordmark, plucked by the band, ~1.2 s.

use super::{home::HomeScreen, Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::render::color::{Rgba, StyleColors};
use crate::render::{Canvas, FrameParams};
use crate::ui::{theme, widgets};
use egui::{Align2, Pos2};
use twang_core::Vec2;

pub const SPLASH_SECS: f32 = 1.2;

pub struct SplashScreen {
    t: f32,
    plucked: bool,
}

impl Default for SplashScreen {
    fn default() -> Self {
        Self::new()
    }
}

impl SplashScreen {
    pub fn new() -> SplashScreen {
        SplashScreen { t: 0.0, plucked: false }
    }

    fn band_y(ctx: &Ctx) -> f32 {
        ctx.viewport.screen.y * 0.46
    }

    /// String displacement at `s` (0..1 along) for time `t`: a decaying pluck.
    fn displacement(s: f32, t: f32) -> f32 {
        let pluck_at = 0.25;
        if t < pluck_at {
            // Being pulled down before release.
            let k = t / pluck_at;
            return 22.0 * k * k * (std::f32::consts::PI * s).sin();
        }
        let tt = t - pluck_at;
        let amp = 22.0 * (-tt * 3.5).exp();
        amp * (std::f32::consts::PI * s).sin() * (tt * 38.0).cos() + amp * 0.3 * (2.0 * std::f32::consts::PI * s).sin() * (tt * 61.0).sin()
    }
}

impl Screen for SplashScreen {
    fn holds_link_prompts(&self) -> bool {
        true
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::Splash
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        self.t += ctx.dt;
        if !self.plucked && self.t >= 0.25 {
            self.plucked = true;
            ctx.audio.play(Sfx::Twang(0.55));
        }
        let skip = !ctx.thumbs.take_taps().is_empty();
        if self.t >= SPLASH_SECS || skip {
            return Transition::To(Box::new(HomeScreen::new()));
        }
        Transition::None
    }

    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let w = ctx.viewport.screen.x;
        let y = Self::band_y(ctx);
        let (x0, x1) = (w * 0.12, w * 0.88);
        let n = 40;
        let pts: Vec<Vec2> = (0..=n)
            .map(|i| {
                let s = i as f32 / n as f32;
                Vec2::new(x0 + (x1 - x0) * s, y + Self::displacement(s, self.t))
            })
            .collect();
        let c = ctx.profile.style.mid_rgba();
        let fade_in = (self.t / 0.2).min(1.0);
        canvas.glow_polyline(&pts, 14.0, c.intensity(0.4 * fade_in));
        canvas.polyline(&pts, 2.2, c.whiten(0.5).intensity(3.0 * fade_in), 1.0);
        for e in [pts[0], pts[n]] {
            canvas.glow(e, 22.0, c.intensity(0.6 * fade_in));
            canvas.ring(e, 7.0, 2.5, c.whiten(0.3).intensity(2.0 * fade_in), 1.0);
        }
        // Halo behind the wordmark.
        canvas.glow(Vec2::new(w * 0.5, y - 70.0), 150.0, Rgba::hex(0x7c3aed).intensity(0.12 * fade_in));
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let p = egui.layer_painter(egui::LayerId::background());
        let w = ctx.viewport.screen.x;
        let y = Self::band_y(ctx);
        let a = (self.t / 0.25).min(1.0);
        // The wordmark jolts as the band releases.
        let jolt = if self.t > 0.25 { (-(self.t - 0.25) * 9.0).exp() * ((self.t - 0.25) * 50.0).sin() * 5.0 } else { 0.0 };
        let col = theme::TEXT.gamma_multiply(a);
        widgets::spaced_text(&p, Pos2::new(w * 0.5, y - 96.0 - jolt), "TWANG", theme::title(58.0), col, 4.0);
        widgets::spaced_text(&p, Pos2::new(w * 0.5, y - 40.0 + jolt), "THANG", theme::title(58.0), col, 4.0);
        p.text(Pos2::new(w * 0.5, y + 56.0), Align2::CENTER_CENTER, "decented", theme::ui_medium(13.0), theme::TEXT_FAINT.gamma_multiply(a));
        Transition::None
    }

    fn frame_params(&self) -> FrameParams {
        FrameParams { bloom: 1.1, ..FrameParams::default() }
    }
}
