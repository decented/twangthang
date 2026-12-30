//! Arcade: the list of eight high-score games (Solo > Arcade).
//!
//! One row per game: its name, its rule in one line, and your best score ("-" until
//! you have one). Tap a row to play. The rows shrink to fit short phones, so all
//! eight are always on screen together. Bests are read from `solo.json` when the
//! screen opens; nothing is written from here.

use super::arcade_run::ArcadeRunScreen;
use super::solo::SoloScreen;
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::game::solo::SoloProgress;
use crate::platform::Rect;
use crate::render::color::Rgba;
use crate::render::Canvas;
use crate::ui::theme;
use crate::ui::widgets::{self, rect_cs};
use egui::{Align2, Color32, CornerRadius, Pos2, Stroke, StrokeKind};
use twang_core::{ArcadeKind, Vec2};

/// The colour of a game (0xRRGGBB): its row, its bars and bumpers, its result card.
pub fn accent(k: ArcadeKind) -> u32 {
    match k {
        ArcadeKind::Squeeze => 0xff4d6d,
        ArcadeKind::PileUp => 0xa78bfa,
        ArcadeKind::Juggler => 0x22d3ee,
        ArcadeKind::Speedball => 0xff8a3d,
        ArcadeKind::Pegs => 0xf472b6,
        ArcadeKind::Bullseye => 0xfbbf24,
        ArcadeKind::Fog => 0x93a4c8,
        ArcadeKind::Orbit => 0x34d399,
    }
}

pub fn color32(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArcadeAction {
    Play(ArcadeKind),
    Back,
}

pub struct ArcadeScreen {
    t: f32,
    progress: Option<SoloProgress>,
}

/// Where the list goes.
pub struct ListLayout {
    pub title_y: f32,
    /// Show the line under the title (not on the shortest phones).
    pub subtitle: bool,
    pub rows: Vec<(ArcadeKind, Rect)>,
}

impl Default for ArcadeScreen {
    fn default() -> Self {
        Self::new()
    }
}

impl ArcadeScreen {
    pub fn new() -> ArcadeScreen {
        ArcadeScreen { t: 0.0, progress: None }
    }

    /// Bests to show (tests and screenshots set them directly).
    pub fn with_progress(mut self, p: SoloProgress) -> ArcadeScreen {
        self.progress = Some(p);
        self
    }

    pub fn act(&mut self, a: ArcadeAction) -> Transition {
        match a {
            ArcadeAction::Play(k) => Transition::To(Box::new(ArcadeRunScreen::new(k))),
            ArcadeAction::Back => Transition::To(Box::new(SoloScreen::new())),
        }
    }

    /// The rows shrink (and the title crowds up) until all eight fit.
    pub fn layout(ctx: &Ctx) -> ListLayout {
        let vp = &ctx.viewport;
        let w = vp.screen.x;
        let top = vp.insets.top;
        let cw = (w - 32.0).min(390.0);
        let tiny = vp.screen.y < 600.0;
        let compact = vp.screen.y < 760.0;
        let title_y = top + if tiny { 62.0 } else if compact { 70.0 } else { 88.0 };
        let y0 = title_y + if tiny { 39.0 } else if compact { 46.0 } else { 52.0 };
        let bottom = vp.screen.y - vp.insets.bottom.max(12.0) - if tiny { 8.0 } else { 20.0 };
        let n = ArcadeKind::ALL.len();
        let gap = if tiny { 5.0 } else if compact { 7.0 } else { 10.0 };
        let rh = ((bottom - y0 - gap * (n as f32 - 1.0)) / n as f32).clamp(36.0, 74.0);
        let rows = ArcadeKind::ALL.iter().enumerate().map(|(i, k)| (*k, rect_cs(Vec2::new(w * 0.5, y0 + rh * 0.5 + i as f32 * (rh + gap)), Vec2::new(cw, rh)))).collect();
        ListLayout { title_y, subtitle: !tiny, rows }
    }
}

impl Screen for ArcadeScreen {
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::Arcade
    }

    fn back(&mut self, _ctx: &mut Ctx) -> Transition {
        self.act(ArcadeAction::Back)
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
        canvas.glow(Vec2::new(w * 0.5, l.title_y + 8.0), 140.0, Rgba::hex(0xf472b6).intensity(0.09));
        for (k, r) in &l.rows {
            let col = Rgba::hex(accent(*k));
            widgets::button_glow(canvas, *r, col, 0.3);
            canvas.glow(Vec2::new(r.min.x + 22.0, r.center().y), 22.0, col.intensity(0.2));
        }
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let l = Self::layout(ctx);
        let w = ctx.viewport.screen.x;
        let p = egui.layer_painter(egui::LayerId::background());
        let none = SoloProgress::default();
        let prog = self.progress.as_ref().unwrap_or(&none);
        let total = prog.arcade_total();
        let old = prog.previous_arcade_total();
        widgets::spaced_text(&p, Pos2::new(w * 0.5, l.title_y), "ARCADE", theme::title(if l.subtitle { 30.0 } else { 22.0 }), theme::TEXT, 3.0);
        let summary = if old > 0 { format!("New total {total}   ·   Previous rules {old}") } else { format!("Arcade total {total}") };
        let (font, line) = widgets::fit_line(&p, &summary, theme::ui_medium, 13.0, 9.0, w - 28.0);
        p.text(Pos2::new(w * 0.5, l.title_y + if l.subtitle { 28.0 } else { 20.0 }), Align2::CENTER_CENTER, line, font, theme::TEXT);
        let vp = ctx.viewport;
        let mut act = None;
        widgets::screen_area(egui, "arcade", |ui| {
            if widgets::back_button(ui, &vp, "‹ Back") {
                act = Some(ArcadeAction::Back);
            }
            for (k, r) in &l.rows {
                let er = r.to_egui();
                let c = color32(accent(*k));
                let resp = ui.interact(er, ui.id().with(k.key()), egui::Sense::click());
                let hot = resp.hovered() || resp.is_pointer_button_down_on();
                let pr = if resp.is_pointer_button_down_on() { er.shrink(1.5) } else { er };
                let pt = ui.painter();
                pt.rect(pr, CornerRadius::same(12), Color32::from_rgba_premultiplied(10, 13, 32, if hot { 235 } else { 215 }), Stroke::new(1.4_f32, if hot { c } else { c.gamma_multiply(0.7) }), StrokeKind::Inside);
                // The accent bar on the left edge.
                pt.rect_filled(egui::Rect::from_min_max(Pos2::new(pr.min.x + 7.0, pr.min.y + 9.0), Pos2::new(pr.min.x + 10.0, pr.max.y - 9.0)), 1.5, c);
                let best = prog.arcade_best(*k);
                let best_txt = if best > 0 { best.to_string() } else { "-".to_string() };
                let right = pr.max.x - 14.0;
                let best_font = theme::stat(if pr.height() < 46.0 { 17.0 } else { 20.0 });
                let previous = prog.arcade.get(k.key()).copied().unwrap_or(0);
                let score_y = pr.center().y - if previous > 0 { 6.0 } else { 0.0 };
                let mut br = pt.text(Pos2::new(right, score_y), Align2::RIGHT_CENTER, &best_txt, best_font, if best > 0 { theme::TEXT } else { theme::TEXT_FAINT });
                if previous > 0 {
                    br = br.union(pt.text(Pos2::new(right, pr.center().y + 10.0), Align2::RIGHT_CENTER, format!("Old {previous}"), theme::ui_medium(9.0), theme::TEXT_DIM));
                }
                let left = pr.min.x + 20.0;
                let max_w = (br.min.x - 10.0 - left).max(60.0);
                let small = pr.height() < 46.0;
                let name_y = pr.center().y - if small { 8.0 } else { 10.0 };
                let nr = pt.text(Pos2::new(left, name_y), Align2::LEFT_CENTER, k.name().to_uppercase(), theme::ui_bold(if small { 13.0 } else { 15.0 }), c);
                let (f, s) = widgets::fit_line(pt, k.rule(), theme::body, if small { 11.0 } else { 12.0 }, 8.5, max_w);
                let rr = pt.text(Pos2::new(left, name_y + if small { 15.0 } else { 18.0 }), Align2::LEFT_CENTER, s, f, theme::TEXT_DIM);
                widgets::contained(k.name(), er, nr.union(rr).union(br));
                if resp.clicked() {
                    act = Some(ArcadeAction::Play(*k));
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
