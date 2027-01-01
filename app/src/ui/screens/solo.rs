//! The Solo hub (PLAY SOLO on Home): Climb, Endless, Training, Arcade, Rivals and Quick match.
//!
//! Each card shows where you are (level reached and stars, best Endless score,
//! medals earned). Progress is read from `solo.json` when the screen opens and
//! nothing is ever written from here.

use super::arcade::ArcadeScreen;
use super::climb::ClimbMapScreen;
use super::endless::start_endless;
use super::home::HomeScreen;
use super::practice_setup::PracticeSetupScreen;
use super::training::TrainingScreen;
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::game::solo::{SoloProgress, LEVEL_COUNT};
use crate::platform::Rect;
use crate::render::color::Rgba;
use twang_core::DrillKind;
use crate::render::Canvas;
use crate::ui::theme;
use crate::ui::widgets::{self, rect_cs, ButtonStyle};
use egui::{Align2, Color32, Pos2};
use twang_core::Vec2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoloAction {
    Climb,
    Endless,
    Training,
    Arcade,
    Rivals,
    Quick,
    Back,
}

pub struct SoloScreen {
    t: f32,
    progress: Option<SoloProgress>,
}

impl Default for SoloScreen {
    fn default() -> Self {
        Self::new()
    }
}

const CARDS: [(SoloAction, &str, u32); 6] = [
    (SoloAction::Climb, "Climb", 0x22d3ee),
    (SoloAction::Endless, "Endless", 0xff8a3d),
    (SoloAction::Training, "Training", 0xa3e635),
    (SoloAction::Arcade, "Arcade", 0xf472b6),
    (SoloAction::Rivals, "Rivals", 0x34d399),
    (SoloAction::Quick, "Quick match", 0x6d7cff),
];

const CARD_ICONS: [Icon; 6] = [Icon::Climb, Icon::Endless, Icon::Target, Icon::Arcade, Icon::Split, Icon::Band];

struct Layout {
    title_y: f32,
    cards: [Rect; 6],
}

impl SoloScreen {
    pub fn new() -> SoloScreen {
        SoloScreen { t: 0.0, progress: None }
    }

    /// Progress to show (tests and screenshots set it directly).
    pub fn with_progress(mut self, p: SoloProgress) -> SoloScreen {
        self.progress = Some(p);
        self
    }

    pub fn act(&mut self, a: SoloAction, ctx: &mut Ctx) -> Transition {
        match a {
            SoloAction::Climb => Transition::To(Box::new(ClimbMapScreen::new())),
            SoloAction::Endless => start_endless(ctx),
            SoloAction::Training => Transition::To(Box::new(TrainingScreen::new())),
            SoloAction::Arcade => Transition::To(Box::new(ArcadeScreen::new())),
            SoloAction::Rivals => Transition::To(Box::new(super::rivals::RivalsScreen::new())),
            SoloAction::Quick => Transition::To(Box::new(PracticeSetupScreen::new())),
            SoloAction::Back => Transition::To(Box::new(HomeScreen::new())),
        }
    }

    /// The six cards share the height left under the title: they shrink (and so does the
    /// gap) on short phones, down to 52 points each, so all of them are always on screen.
    fn layout(ctx: &Ctx) -> Layout {
        let vp = &ctx.viewport;
        let w = vp.screen.x;
        let top = vp.insets.top;
        let cw = (w - 40.0).min(390.0);
        let n = CARDS.len() as f32;
        let compact = vp.screen.y < 760.0;
        let title_y = top + if compact { 70.0 } else { 92.0 };
        let tiny = vp.screen.y - top - vp.insets.bottom.max(16.0) < 520.0;
        let y0 = title_y + if tiny { 28.0 } else { 58.0 };
        // Clear of the gesture bar even where the inset reads zero.
        let bottom = vp.screen.y - vp.insets.bottom.max(16.0) - if compact { 12.0 } else { 20.0 };
        let gap = if tiny { 4.0 } else if compact { 8.0 } else { 14.0 };
        let ch = ((bottom - y0 - gap * (n - 1.0)) / n).clamp(52.0, 112.0);
        let cards = [0, 1, 2, 3, 4, 5].map(|i| rect_cs(Vec2::new(w * 0.5, y0 + ch * 0.5 + i as f32 * (ch + gap)), Vec2::new(cw, ch)));
        Layout { title_y, cards }
    }

    /// The two lines under a card's name.
    fn blurb(&self, a: SoloAction) -> (String, String) {
        let none = SoloProgress::default();
        let p = self.progress.as_ref().unwrap_or(&none);
        match a {
            SoloAction::Climb => {
                let sub = if p.levels_won() == 0 { "60 levels · 6 sectors".to_string() } else { format!("Level {} of {LEVEL_COUNT}", p.current_level()) };
                (sub, format!("{} / {} stars", p.total_stars(), LEVEL_COUNT * 3))
            }
            SoloAction::Endless => {
                let e = p.endless;
                if e.best_score == 0 {
                    ("The bot gets better as you score".to_string(), "3 lives".to_string())
                } else {
                    (format!("Best {} · Lv {}", e.best_score, e.peak_level), "3 lives".to_string())
                }
            }
            SoloAction::Training => {
                // The counts are the real ones: every drill, and the drills that award medals (the Handicap challenge has none).
                let drills = DrillKind::ALL.len();
                let medal_drills = DrillKind::ALL.iter().filter(|k| k.medals().is_some()).count();
                (format!("How to play and {drills} drills"), format!("{} / {medal_drills} medals", p.medals_earned()))
            }
            SoloAction::Arcade => {
                let total = p.arcade_total();
                ("8 high-score games".to_string(), format!("Total {total}"))
            }
            SoloAction::Rivals => ("Three computer opponents".to_string(), "Wall, Sniper and Rusher".to_string()),
            SoloAction::Quick => ("A practice match vs bots".to_string(), "You pick the skill".to_string()),
            SoloAction::Back => (String::new(), String::new()),
        }
    }
}

impl Screen for SoloScreen {
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::Solo
    }

    /// System Back is the on-screen Back: up to Home.
    fn back(&mut self, ctx: &mut Ctx) -> Transition {
        self.act(SoloAction::Back, ctx)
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
        canvas.glow(Vec2::new(w * 0.5, l.title_y + 10.0), 150.0, Rgba::hex(0x22d3ee).intensity(0.1));
        for (i, (_, _, hex)) in CARDS.iter().enumerate() {
            widgets::button_glow(canvas, l.cards[i], Rgba::hex(*hex), if i == 0 { 0.9 } else { 0.35 });
            canvas.glow(Vec2::new(l.cards[i].min.x + 38.0, l.cards[i].center().y), 34.0, Rgba::hex(*hex).intensity(0.22));
        }
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let l = Self::layout(ctx);
        let w = ctx.viewport.screen.x;
        let p = egui.layer_painter(egui::LayerId::background());
        widgets::spaced_text(&p, Pos2::new(w * 0.5, l.title_y), "SOLO", theme::title(36.0), theme::TEXT, 4.0);
        if l.cards[0].min.y > l.title_y + 45.0 {
            p.text(Pos2::new(w * 0.5, l.title_y + 32.0), Align2::CENTER_CENTER, "Play on your own, get sharper", theme::ui_medium(15.0), theme::TEXT_DIM);
        }
        let mut act = None;
        let vp = ctx.viewport;
        widgets::screen_area(egui, "solo", |ui| {
            if widgets::back_button(ui, &vp, "‹ Back") {
                act = Some(SoloAction::Back);
            }
            for (i, (a, name, hex)) in CARDS.iter().enumerate() {
                let r = l.cards[i].to_egui();
                let (sub1, sub2) = self.blurb(*a);
                let c = Color32::from_rgb((*hex >> 16) as u8, (*hex >> 8) as u8, *hex as u8);
                let style = if i == 0 { ButtonStyle::Primary(c) } else { ButtonStyle::Secondary(c) };
                // The button carries the name and the first line; the second
                // line is drawn in its own corner.
                if widgets::neon_button(ui, r, name, name, Some(&sub1), style, true).clicked() {
                    act = Some(*a);
                }
                if *a == SoloAction::Rivals {
                    // Beside the card's name, on the same line.
                    let size = (r.height() * 0.36).clamp(15.0, 22.0);
                    let name_w = widgets::spaced_width(ui.painter(), &name.to_uppercase(), &theme::ui_bold(size), 1.6);
                    let left = r.center().x + name_w * 0.5 + 6.0;
                    let room = r.max.x - 6.0 - left;
                    let x = left + widgets::trial_badge_size(ui.painter(), room).x * 0.5;
                    widgets::trial_badge(ui.painter(), Pos2::new(x, r.center().y - size * 0.42), room);
                }
                let ic = if i == 0 { Color32::from_rgb(6, 10, 24) } else { c };
                paint_icon(ui.painter(), Pos2::new(r.min.x + 38.0, r.center().y), CARD_ICONS[i], ic, self.t);
                let tint = if i == 0 { Color32::from_rgb(6, 10, 24).gamma_multiply(0.8) } else { c.gamma_multiply(0.9) };
                if r.height() >= 80.0 {
                    ui.painter().text(Pos2::new(r.max.x - 14.0, r.min.y + 14.0), Align2::RIGHT_CENTER, sub2, theme::ui_bold(11.5), tint);
                } else {
                    // Short cards: the second line shares the first one's row, if there is room clear of it.
                    let size = (r.height() * 0.36).clamp(15.0, 22.0);
                    let w1 = ui.painter().layout_no_wrap(sub1.clone(), theme::body((size * 0.62).max(9.0)), tint).size().x;
                    let w2 = ui.painter().layout_no_wrap(sub2.clone(), theme::ui_bold(10.5), tint).size().x;
                    if r.center().x + w1 * 0.5 + 12.0 < r.max.x - 14.0 - w2 {
                        ui.painter().text(Pos2::new(r.max.x - 14.0, r.center().y + size * 0.72), Align2::RIGHT_CENTER, sub2, theme::ui_bold(10.5), tint);
                    }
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

/// Little pictures for the cards, drawn with egui shapes (so they sit on top of
/// the button fill). `t` animates them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Climb,
    Endless,
    Target,
    Arcade,
    Band,
    Thumbs,
    Catch,
    Fire,
    Snap,
    Split,
    Lanes,
    Handicap,
}

fn glow_line(p: &egui::Painter, pts: Vec<Pos2>, w: f32, col: Color32) {
    p.add(egui::Shape::line(pts.clone(), egui::Stroke::new(w * 3.2, col.gamma_multiply(0.16))));
    p.add(egui::Shape::line(pts, egui::Stroke::new(w, col)));
}

fn ball(p: &egui::Painter, c: Pos2, r: f32) {
    p.circle_filled(c, r * 2.4, Color32::from_white_alpha(28));
    p.circle_filled(c, r, Color32::WHITE);
}

fn band_pts(c: Pos2, half: f32, sag: f32, dy: f32) -> Vec<Pos2> {
    (0..=14)
        .map(|i| {
            let u = i as f32 / 14.0;
            Pos2::new(c.x - half + 2.0 * half * u, c.y + dy + sag * (std::f32::consts::PI * u).sin())
        })
        .collect()
}

/// Paint `icon` centred on `c`, about 52 points across, in `col`.
pub fn paint_icon(p: &egui::Painter, c: Pos2, icon: Icon, col: Color32, t: f32) {
    let v = |x: f32, y: f32| Pos2::new(c.x + x, c.y + y);
    match icon {
        Icon::Climb => {
            for i in 0..3 {
                let h = 10.0 + i as f32 * 9.0;
                let x = -20.0 + i as f32 * 13.0;
                p.rect_filled(egui::Rect::from_min_max(v(x, 18.0 - h), v(x + 9.0, 18.0)), 2.0, col.gamma_multiply(0.55 + 0.2 * i as f32));
            }
            crate::game::celebrate::paint_star(p, v(14.0, -17.0 + 1.5 * (t * 3.0).sin()), 9.0, true, col);
        }
        Icon::Endless => {
            let pt = |u: f32| {
                let d = 1.0 + u.sin().powi(2);
                v(25.0 * u.cos() / d, 19.0 * u.sin() * u.cos() / d)
            };
            let pts: Vec<Pos2> = (0..=56).map(|i| pt(i as f32 / 56.0 * std::f32::consts::TAU)).collect();
            glow_line(p, pts, 2.2, col);
            ball(p, pt(t * 1.6), 3.2);
        }
        Icon::Target => {
            for (i, r) in [22.0, 14.0, 6.0].iter().enumerate() {
                p.circle_stroke(c, *r, egui::Stroke::new(2.0_f32, col.gamma_multiply(1.0 - 0.18 * i as f32)));
            }
            p.circle_filled(c, 2.6, col);
        }
        Icon::Arcade => {
            // A roof coming down on a ball bouncing over a peg.
            let roof = -20.0 + 3.0 * (t * 0.9).sin().abs();
            glow_line(p, vec![v(-22.0, roof), v(22.0, roof)], 2.2, col);
            for dx in [-17.0, 0.0, 17.0] {
                p.line_segment([v(dx - 3.0, roof + 4.0), v(dx, roof + 8.0)], egui::Stroke::new(1.4_f32, col.gamma_multiply(0.7)));
                p.line_segment([v(dx + 3.0, roof + 4.0), v(dx, roof + 8.0)], egui::Stroke::new(1.4_f32, col.gamma_multiply(0.7)));
            }
            p.circle_stroke(v(10.0, -2.0), 5.0, egui::Stroke::new(2.0_f32, col));
            glow_line(p, band_pts(c, 18.0, 4.0, 19.0), 2.0, col);
            ball(p, v(-8.0 + 16.0 * (t * 1.3).sin(), 4.0 - 9.0 * (t * 4.0).cos().abs()), 3.2);
        }
        Icon::Band => {
            glow_line(p, band_pts(c, 22.0, 6.0, 12.0), 2.2, col);
            ball(p, v(0.0, 2.0 - 9.0 * (t * 3.0).sin().abs()), 3.4);
        }
        Icon::Thumbs => {
            for dx in [-16.0, 16.0] {
                p.circle_stroke(v(dx, 12.0), 7.0, egui::Stroke::new(2.0_f32, col));
            }
            glow_line(p, band_pts(v(0.0, 0.0), 16.0, 6.0, 8.0), 2.0, col);
            ball(p, v(0.0, -10.0 - 4.0 * (t * 4.0).sin().abs()), 3.2);
        }
        Icon::Catch => {
            glow_line(p, band_pts(c, 18.0, 8.0, 8.0), 2.2, col);
            ball(p, v(0.0, 4.0 - 10.0 * (t * 2.0).sin().abs()), 3.8);
        }
        Icon::Fire => {
            for dx in [-16.0, 0.0, 16.0] {
                p.line_segment([v(dx - 5.0, -20.0), v(dx + 5.0, -20.0)], egui::Stroke::new(3.0_f32, col));
            }
            let k = (t * 1.3).fract();
            p.line_segment([v(0.0, 18.0 - 36.0 * k), v(0.0, 25.0 - 36.0 * k)], egui::Stroke::new(3.0_f32, Color32::WHITE));
        }
        Icon::Snap => {
            let pts: Vec<Pos2> = (0..=18)
                .map(|i| {
                    let a = std::f32::consts::PI * (1.0 + i as f32 / 18.0);
                    v(a.cos() * 22.0, a.sin() * 22.0 + 14.0)
                })
                .collect();
            glow_line(p, pts, 2.2, col);
            let a = std::f32::consts::PI * (1.0 + 0.5 + 0.42 * (t * 2.0).sin());
            p.line_segment([v(0.0, 14.0), v(a.cos() * 17.0, a.sin() * 17.0 + 14.0)], egui::Stroke::new(2.4_f32, Color32::WHITE));
            p.circle_filled(v(0.0, 14.0), 2.6, Color32::WHITE);
        }
        Icon::Split => {
            // A pinched band, and a ball breaking into two halves that fly apart.
            glow_line(p, band_pts(c, 9.0, 0.0, 16.0), 2.6, Color32::WHITE);
            let k = (t * 0.9).fract();
            let (dx, dy) = (4.0 + 15.0 * k, -2.0 - 22.0 * k);
            if k < 0.12 {
                ball(p, v(0.0, 10.0), 3.8);
            } else {
                ball(p, v(-dx, dy + 8.0), 3.0);
                ball(p, v(dx, dy + 8.0), 3.0);
            }
            glow_line(p, vec![v(-6.0, 3.0), v(-14.0, -9.0)], 1.6, col);
            glow_line(p, vec![v(6.0, 3.0), v(14.0, -9.0)], 1.6, col);
        }
        Icon::Lanes => {
            // Three lanes along the top, the middle one lit; a shot heads for it.
            let cols = [Color32::from_rgb(34, 211, 238), col, Color32::from_rgb(244, 114, 182)];
            for (i, lc) in cols.iter().enumerate() {
                let x = -18.0 + 18.0 * i as f32;
                let lit = i == 1;
                p.line_segment([v(x - 7.0, -19.0), v(x + 7.0, -19.0)], egui::Stroke::new(if lit { 4.0_f32 } else { 3.0 }, lc.gamma_multiply(if lit { 1.0_f32 } else { 0.45 })));
            }
            let k = (t * 1.1).fract();
            p.line_segment([v(0.0, 20.0 - 36.0 * k), v(0.0, 26.0 - 36.0 * k)], egui::Stroke::new(3.0_f32, Color32::WHITE));
        }
        Icon::Handicap => {
            // Up and down by a tenth: two arrows over a baseline.
            let up = (t * 1.5).sin() > 0.0;
            let arrow = |x: f32, dir: f32, c: Color32| {
                glow_line(p, vec![v(x, 12.0 * -dir), v(x, 12.0 * dir)], 2.2, c);
                glow_line(p, vec![v(x - 6.0, 12.0 * dir - 7.0 * dir), v(x, 12.0 * dir), v(x + 6.0, 12.0 * dir - 7.0 * dir)], 2.2, c);
            };
            arrow(-11.0, -1.0, if up { col } else { col.gamma_multiply(0.45) });
            arrow(11.0, 1.0, if up { col.gamma_multiply(0.45) } else { col });
            p.line_segment([v(-22.0, 21.0), v(22.0, 21.0)], egui::Stroke::new(1.6_f32, Color32::from_white_alpha(120)));
        }
    }
}
