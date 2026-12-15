//! Climb: the level map and the result card.
//!
//! The map is a long neon path, level 1 at the bottom and level 60 at the top,
//! in six sector bands (Orbit, Nebula, Singularity, Pulsar, Quasar, Event Horizon).
//! Drag or wheel to scroll; tap a level for its card. Level `n` opens when `n - 1` is
//! won. Matches are round nodes, challenges are diamonds, bosses are big hexagons. The
//! first time a sector is reached, a one-card intro says what is new. The result card
//! counts the stars in one at a time, each with a spark burst and a rising pluck.

use super::solo::SoloScreen;
use super::challenge::ChallengeScreen;
use super::solo_game::{ClimbRun, SoloGameScreen};
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::cli::Options;
use crate::game::celebrate::{glow_star, paint_star, Sparkles};
use crate::game::levels::Wells;
use crate::game::solo::{self, fmt_time, ClimbOutcome, Sector, SoloProgress, LEVEL_COUNT};
use crate::haptics::Pulse;
use crate::render::color::Rgba;
use crate::render::Canvas;
use crate::ui::theme;
use crate::ui::widgets::{self, ButtonStyle};
use egui::{Align2, Color32, Pos2, Stroke, StrokeKind};
use std::path::Path;
use twang_core::Vec2;

// ─── Map geometry ───────────────────────────────────────────────────────────

/// Vertical distance between neighbouring levels (points).
const STEP: f32 = 84.0;
/// Extra room between sectors.
const SECTOR_GAP: f32 = 96.0;
/// Level 1's height above the bottom of the content.
const BOTTOM_PAD: f32 = 130.0;
/// Room above the last level.
const TOP_PAD: f32 = 190.0;
const NODE_R: f32 = 25.0;
const BOSS_R: f32 = 34.0;
/// The map starts below this much header (under the safe area).
const HEADER_H: f32 = 64.0;
const SHEET_H: f32 = 296.0;

/// Height of level `n` above the bottom of the content (points).
pub fn y_up(n: usize) -> f32 {
    let i = n.clamp(1, LEVEL_COUNT) - 1;
    BOTTOM_PAD + i as f32 * STEP + (i / 10) as f32 * SECTOR_GAP
}

/// Total content height.
pub fn content_h() -> f32 {
    y_up(LEVEL_COUNT) + TOP_PAD
}

/// Horizontal position of level `n` on a screen `w` wide: a gentle weave, with the
/// bosses in the middle.
pub fn node_x(n: usize, w: f32) -> f32 {
    if solo::is_boss(n) {
        return w * 0.5;
    }
    w * 0.5 + (n as f32 * 1.15).sin() * (w * 0.5 - 70.0).min(130.0)
}

/// Left-aligned text that wraps inside `max_w`; returns its height.
fn wrap_left(p: &egui::Painter, x: f32, y: f32, text: &str, font: egui::FontId, color: Color32, max_w: f32) -> f32 {
    let g = p.layout(text.to_string(), font, color, max_w);
    let h = g.size().y;
    p.galley(Pos2::new(x, y - 7.0), g, color);
    h
}

/// A node's outline: a ring for a match, a diamond (a bit bigger, so it holds the number) for a challenge.
fn node_outline(canvas: &mut Canvas, c: Vec2, r: f32, w: f32, col: Rgba, diamond: bool) {
    if !diamond {
        canvas.ring(c, r, w, col, 1.0);
        return;
    }
    let d = r * 1.22;
    let pts = [c + Vec2::new(0.0, -d), c + Vec2::new(d, 0.0), c + Vec2::new(0.0, d), c + Vec2::new(-d, 0.0)];
    for i in 0..4 {
        canvas.capsule(pts[i], pts[(i + 1) % 4], w * 0.5, col, 1.0);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClimbAction {
    /// A tap on a level node.
    Select(usize),
    /// The card's PLAY button.
    Play(usize),
    CloseCard,
    Back,
}

pub struct ClimbMapScreen {
    t: f32,
    progress: Option<SoloProgress>,
    /// Scroll position: how far the content has moved down from level 1 at the bottom.
    pub scroll: f32,
    vel: f32,
    selected: Option<usize>,
    toast: Option<(String, f32)>,
    /// Level to centre on when the map opens.
    focus: Option<usize>,
    placed: bool,
    /// The sector whose intro card is up.
    intro: Option<Sector>,
    /// Progress came from `solo.json` (and may be saved), not from a test or a screenshot.
    from_disk: bool,
}

impl Default for ClimbMapScreen {
    fn default() -> Self {
        Self::new()
    }
}

fn hex_color32(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

impl ClimbMapScreen {
    /// The map, centred on the next level to play.
    pub fn new() -> ClimbMapScreen {
        ClimbMapScreen { t: 0.0, progress: None, scroll: 0.0, vel: 0.0, selected: None, toast: None, focus: None, placed: false, intro: None, from_disk: false }
    }

    /// The map centred on level `n` (after a match).
    pub fn focused(n: usize) -> ClimbMapScreen {
        ClimbMapScreen { focus: Some(n), ..ClimbMapScreen::new() }
    }

    /// Progress to show (tests and screenshots).
    pub fn with_progress(mut self, p: SoloProgress) -> ClimbMapScreen {
        self.progress = Some(p);
        self
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// The sector whose intro card is up, if any.
    pub fn intro(&self) -> Option<Sector> {
        self.intro
    }

    /// Open level `n`'s card at once (screenshots).
    pub fn with_selected(mut self, n: usize) -> ClimbMapScreen {
        self.selected = Some(n);
        self.focus = Some(n);
        self
    }

    /// Put the scroll on level `n` now (screenshots).
    pub fn scroll_to(&mut self, n: usize) {
        self.focus = Some(n);
        self.placed = false;
    }

    pub fn toast_text(&self) -> Option<&str> {
        self.toast.as_ref().map(|(m, _)| m.as_str())
    }

    fn prog(&self) -> SoloProgress {
        self.progress.clone().unwrap_or_default()
    }

    pub fn act(&mut self, a: ClimbAction, ctx: &mut Ctx) -> Transition {
        match a {
            ClimbAction::Select(n) => {
                if self.prog().unlocked(n) {
                    self.selected = Some(n);
                } else {
                    self.selected = None;
                    self.toast = Some((format!("Win level {} to open level {n}", n - 1), 2.4));
                }
                Transition::None
            }
            ClimbAction::CloseCard => {
                self.selected = None;
                Transition::None
            }
            ClimbAction::Play(n) => {
                if !self.prog().unlocked(n) {
                    return Transition::None;
                }
                Transition::To(climb_for(ctx, n, true))
            }
            ClimbAction::Back => Transition::To(Box::new(SoloScreen::new())),
        }
    }

    fn max_scroll(vp_h: f32, area_top: f32) -> f32 {
        (content_h() - vp_h + area_top).max(0.0)
    }

    /// Screen y of level `n`.
    pub fn node_y(&self, n: usize, vp_h: f32) -> f32 {
        vp_h - y_up(n) + self.scroll
    }

    fn area_top(ctx: &Ctx) -> f32 {
        ctx.viewport.insets.top + HEADER_H
    }

    fn sheet_rect(ctx: &Ctx) -> egui::Rect {
        let vp = &ctx.viewport;
        let w = vp.screen.x;
        let h = SHEET_H + vp.insets.bottom;
        egui::Rect::from_min_max(Pos2::new(10.0, vp.screen.y - h - 8.0), Pos2::new(w - 10.0, vp.screen.y - 8.0))
    }
}

/// A Climb level, ready to play, for this player: a match, or a challenge. `brief`: say what it
/// asks for first (a retry does not need telling).
pub fn climb_for(ctx: &Ctx, n: usize, brief: bool) -> Box<dyn Screen> {
    let name = ctx.online.play_name(&ctx.profile.name);
    if solo::level(n).is_challenge() {
        let s = ChallengeScreen::new(n, &name, ctx.profile.style, ctx.opts);
        Box::new(if brief { s.briefed() } else { s })
    } else {
        let s = SoloGameScreen::climb(n, &name, ctx.profile.style, ctx.profile.handicap, ctx.online.dev.tunables.clone(), ctx.opts);
        Box::new(if brief { s.briefed() } else { s })
    }
}

/// "1 bot", "3 bots" (a challenge has none).
fn bots_text(n: usize) -> String {
    match solo::level(n).as_match() {
        Some(m) if m.bots == 1 => "1 bot".to_string(),
        Some(m) => format!("{} bots", m.bots),
        None => "No opponent".to_string(),
    }
}

/// What is on the field of a match, in a few words ("2 balls, fixed wells, 2 rocks").
pub(super) fn field_text(n: usize) -> String {
    let Some(m) = solo::level(n).as_match() else { return String::new() };
    let mut v: Vec<String> = Vec::new();
    let balls = m.balls_in_play();
    if balls > 1 {
        v.push(format!("{balls} balls"));
    }
    match &m.wells {
        Wells::None => {}
        Wells::ComeAndGo => v.push("wells come and go".into()),
        Wells::Fixed(p) => v.push(if p.len() == 1 { "a fixed well".into() } else { format!("{} fixed wells", p.len()) }),
    }
    let moving = m.bumpers.iter().filter(|b| b.moves()).count();
    match (m.bumpers.len(), moving) {
        (0, _) => {}
        (1, 0) => v.push("a rock".into()),
        (1, _) => v.push("a drifting rock".into()),
        (k, 0) => v.push(format!("{k} rocks")),
        (k, d) if d == k => v.push(format!("{k} drifting rocks")),
        (k, d) => v.push(format!("{k} rocks, {d} of them drifting")),
    }
    if m.ball_speed >= 1.1 {
        v.push("fast balls".into());
    }
    v.join(", ")
}

/// A word for how good the bots are.
fn skill_word(s: f32) -> &'static str {
    match s {
        s if s < 0.2 => "Beginner",
        s if s < 0.45 => "Easy",
        s if s < 0.7 => "Fair",
        s if s < 0.95 => "Sharp",
        s if s < 1.1 => "Hard",
        s if s < 1.2 => "Brutal",
        _ => "Ace",
    }
}

impl Screen for ClimbMapScreen {
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::ClimbMap
    }

    /// Back closes an open level card first, then leaves for the Solo hub.
    fn back(&mut self, ctx: &mut Ctx) -> Transition {
        if self.intro.take().is_some() {
            return Transition::None;
        }
        if self.selected.is_some() {
            return self.act(ClimbAction::CloseCard, ctx);
        }
        self.act(ClimbAction::Back, ctx)
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        let dt = ctx.dt.clamp(0.0, 0.1);
        self.t += dt;
        ctx.thumbs.take_taps();
        if self.progress.is_none() {
            self.progress = Some(SoloProgress::load_or_default(ctx.data_dir));
            self.from_disk = true;
        }
        if !self.placed {
            // The first time a sector is reached, one card says what is new.
            let sector = Sector::of(self.focus.unwrap_or_else(|| self.prog().current_level()));
            if !self.prog().intro_was_seen(sector) {
                self.intro = Some(sector);
                if let Some(p) = self.progress.as_mut() {
                    p.mark_intro_seen(sector);
                    if self.from_disk {
                        p.save_best_effort(ctx.data_dir);
                    }
                }
            }
        }
        let h = ctx.viewport.screen.y;
        let top = Self::area_top(ctx);
        let max = Self::max_scroll(h, top);
        if !self.placed {
            self.placed = true;
            let n = self.focus.unwrap_or_else(|| self.prog().current_level());
            // Put the level a little above the middle of the visible map.
            self.scroll = (h * 0.5 - h + y_up(n)).clamp(0.0, max);
        }
        // Coast after a flick, and stay inside the content.
        if self.vel.abs() > 1.0 {
            self.scroll += self.vel * dt;
            self.vel *= (-4.0 * dt).exp();
        } else {
            self.vel = 0.0;
        }
        if self.scroll < 0.0 || self.scroll > max {
            self.scroll = self.scroll.clamp(0.0, max);
            self.vel = 0.0;
        }
        if let Some((_, left)) = self.toast.as_mut() {
            *left -= dt;
            if *left <= 0.0 {
                self.toast = None;
            }
        }
        Transition::None
    }

    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let vp = &ctx.viewport;
        let (w, h) = (vp.screen.x, vp.screen.y);
        let p = self.prog();
        let cur = p.current_level();
        // Sector bands, with a little scenery each.
        for s in Sector::ALL {
            let a = s.first_level();
            let b = a + 9;
            let y_lo = self.node_y(a, h) + 72.0;
            let y_hi = self.node_y(b, h) - 70.0;
            let col = Rgba::hex(s.accent());
            let reached = p.unlocked(a);
            let k = if reached { 1.0 } else { 0.45 };
            let centre = Vec2::new(w * 0.5, (y_lo + y_hi) * 0.5);
            let half = Vec2::new(w * 0.5 + 10.0, (y_lo - y_hi) * 0.5);
            if centre.y + half.y > 0.0 && centre.y - half.y < h {
                canvas.soft_rect(centre, half, 24.0, 40.0, col.intensity(0.07 * k), 1.0);
                canvas.capsule(Vec2::new(0.0, y_lo + 6.0), Vec2::new(w, y_lo + 6.0), 0.8, col.intensity(0.45 * k), 1.0);
                match s {
                    Sector::Orbit => {
                        // Orbit rings round a planet near the middle of the band.
                        let c = Vec2::new(w * 0.78, centre.y);
                        canvas.sphere(c, 17.0, col.intensity(0.8 * k));
                        canvas.ring(c, 34.0, 1.0, col.intensity(0.35 * k), 1.0);
                        canvas.ring(c, 52.0, 1.0, col.intensity(0.2 * k), 1.0);
                        let ang = self.t * 0.5;
                        canvas.circle_add(c + Vec2::new(ang.cos(), ang.sin()) * 34.0, 2.6, col.whiten(0.5).intensity(2.0 * k));
                    }
                    Sector::Nebula => {
                        for (i, (dx, dy, r)) in [(0.2, -0.25, 110.0), (0.8, 0.1, 90.0), (0.35, 0.3, 80.0)].iter().enumerate() {
                            let c = Vec2::new(w * dx, centre.y + dy * (y_lo - y_hi));
                            canvas.glow(c, *r, col.intensity((0.1 + 0.03 * (self.t * 0.6 + i as f32).sin()) * k));
                        }
                    }
                    Sector::Singularity => {
                        // An accretion disc at the top of the climb.
                        let c = Vec2::new(w * 0.5, y_hi - 30.0);
                        canvas.glow(c, 120.0, col.intensity(0.2 * k));
                        for i in 0..3 {
                            canvas.ring(c, 44.0 + i as f32 * 14.0, 1.4, col.intensity((0.7 - 0.2 * i as f32) * k), 1.0);
                        }
                        canvas.circle(c, 30.0, Rgba::hex(0x000000));
                    }
                    Sector::Pulsar => {
                        // Rings spreading from a star at the side, like a pulse.
                        let c = Vec2::new(w * 0.22, centre.y);
                        canvas.sphere(c, 11.0, col.intensity(0.9 * k));
                        for i in 0..3 {
                            let ph = (self.t * 0.35 + i as f32 / 3.0).fract();
                            canvas.ring(c, 14.0 + ph * 120.0, 1.3, col.intensity((1.0 - ph) * 0.6 * k), 1.0);
                        }
                    }
                    Sector::Quasar => {
                        // Twin jets of light along the band.
                        let c = Vec2::new(w * 0.8, centre.y);
                        canvas.glow(c, 46.0, col.intensity(0.5 * k));
                        for dir in [-1.0f32, 1.0] {
                            let tip = c + Vec2::new(0.0, dir * (half.y * 0.8));
                            canvas.capsule(c, tip, 1.6, col.intensity(0.45 * k), 1.0);
                            canvas.glow_line(c, tip, 10.0, col.intensity(0.12 * k));
                        }
                        canvas.circle_add(c, 5.0, col.whiten(0.5).intensity(2.0 * k));
                    }
                    Sector::EventHorizon => {
                        // The edge: a bright ring round a black disc at the top.
                        let c = Vec2::new(w * 0.5, y_hi - 36.0);
                        canvas.glow(c, 150.0, col.intensity(0.22 * k));
                        canvas.ring(c, 52.0, 2.2, col.intensity(1.3 * k), 1.0);
                        canvas.ring(c, 62.0 + 3.0 * (self.t * 1.2).sin(), 1.0, col.intensity(0.5 * k), 1.0);
                        canvas.circle(c, 46.0, Rgba::hex(0x000000));
                    }
                }
            }
        }
        // The path: bright up to the level you are on, dim beyond.
        let pts: Vec<Vec2> = (1..=LEVEL_COUNT).map(|n| Vec2::new(node_x(n, w), self.node_y(n, h))).collect();
        let lit = cur.min(LEVEL_COUNT);
        if lit >= 2 {
            canvas.glow_polyline(&pts[..lit], 7.0, Rgba::hex(0x22d3ee).intensity(0.13));
            canvas.polyline(&pts[..lit], 1.6, Rgba::hex(0x7dd3fc).intensity(1.6), 1.0);
        }
        if lit < LEVEL_COUNT {
            canvas.polyline(&pts[lit - 1..], 1.2, Rgba::hex(0x5e668c).intensity(0.7), 1.0);
        }
        // Level nodes.
        for n in 1..=LEVEL_COUNT {
            let c = pts[n - 1];
            if c.y < -60.0 || c.y > h + 60.0 {
                continue;
            }
            let rec = p.level_record(n);
            let unlocked = p.unlocked(n);
            let boss = solo::is_boss(n);
            let diamond = solo::level(n).is_challenge();
            let col = Rgba::hex(Sector::of(n).accent());
            let r = if boss { BOSS_R } else { NODE_R };
            let current = n == cur && unlocked;
            if rec.stars > 0 {
                canvas.glow(c, r * 2.2, col.intensity(0.3));
                canvas.circle_add(c, r, col.intensity(0.5));
                node_outline(canvas, c, r, 2.2, col.whiten(0.4).intensity(2.0), diamond);
                for i in 0..rec.stars as usize {
                    let sc = c + Vec2::new((i as f32 - 1.0) * 17.0, r + 15.0);
                    glow_star(canvas, sc, 7.0, 1.0, 1.0, Rgba::hex(0xfbbf24));
                }
            } else if unlocked {
                let pulse = 0.75 + 0.25 * (self.t * 3.0).sin();
                canvas.glow(c, r * (2.2 + 0.4 * pulse), col.intensity(0.45));
                canvas.circle_add(c, r, col.intensity(0.18));
                node_outline(canvas, c, r + 3.0 * pulse, 2.0, col.whiten(0.3).intensity(2.4), diamond);
                node_outline(canvas, c, r, 2.0, col.intensity(1.6), diamond);
            } else {
                canvas.circle(c, r, Rgba([0.02, 0.025, 0.06, 0.9]));
                node_outline(canvas, c, r, 1.4, Rgba::hex(0x5e668c).intensity(0.6), diamond);
                // A padlock: body and shackle.
                canvas.round_rect(c + Vec2::new(0.0, 5.0), Vec2::new(8.0, 6.0), 2.0, Rgba::hex(0x5e668c).intensity(0.9));
                canvas.ring(c + Vec2::new(0.0, -3.0), 5.0, 1.6, Rgba::hex(0x5e668c).intensity(0.9), 1.0);
            }
            if boss {
                canvas.hex(c, r + 9.0, 1.6, col.intensity(if unlocked { 1.4 } else { 0.35 }), 1.0);
                if unlocked {
                    canvas.hex(c, r + 15.0, 1.0, col.intensity(0.5 + 0.3 * (self.t * 2.0).sin()), 1.0);
                }
            }
            if current {
                // A bobbing marker above the level to play.
                let m = c + Vec2::new(0.0, -r - 18.0 + 3.0 * (self.t * 4.0).sin());
                canvas.glow(m, 10.0, col.intensity(0.6));
                canvas.circle_add(m, 3.0, Rgba::WHITE.intensity(2.5));
            }
        }
        // Selected level's halo.
        if let Some(n) = self.selected {
            let c = pts[n - 1];
            canvas.ring(c, (if solo::is_boss(n) { BOSS_R } else { NODE_R }) + 9.0, 1.5, Rgba::WHITE.intensity(1.4), 1.0);
        }
        // Header scrim so the title stays readable over the path.
        let top = Self::area_top(ctx);
        canvas.soft_rect(Vec2::new(w * 0.5, 0.0), Vec2::new(w * 0.5 + 20.0, top - 8.0), 0.0, 20.0, Rgba([0.01, 0.012, 0.035, 0.96]), 0.0);
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let vp = ctx.viewport;
        let (w, h) = (vp.screen.x, vp.screen.y);
        if let Some(sector) = self.intro {
            if self.intro_card(egui, ctx, sector) {
                self.intro = None;
            }
            return Transition::None;
        }
        let p = self.prog();
        let top = Self::area_top(ctx);
        let layer = egui.layer_painter(egui::LayerId::background());
        // Sector titles and level numbers sit under the egui widgets, over the canvas.
        for s in Sector::ALL {
            let y = self.node_y(s.first_level(), h) + 58.0;
            if y > top - 20.0 && y < h + 30.0 {
                let reached = p.unlocked(s.first_level());
                let col = hex_color32(s.accent()).gamma_multiply(if reached { 1.0 } else { 0.5 });
                widgets::spaced_text_left(&layer, Pos2::new(18.0, y), s.name(), theme::title(21.0), col, 3.0);
                layer.text(Pos2::new(w - 18.0, y), Align2::RIGHT_CENTER, format!("LEVELS {}-{}", s.first_level(), s.first_level() + 9), theme::ui_bold(11.0), theme::TEXT_FAINT);
            }
        }
        for n in 1..=LEVEL_COUNT {
            let c = Pos2::new(node_x(n, w), self.node_y(n, h));
            if c.y < top - 40.0 || c.y > h + 40.0 {
                continue;
            }
            let unlocked = p.unlocked(n);
            if unlocked {
                layer.text(c + egui::vec2(0.0, 1.0), Align2::CENTER_CENTER, theme::digits(&n.to_string()), theme::numbers(if solo::is_boss(n) { 20.0 } else { 17.0 }), Color32::WHITE);
                let r = if solo::is_boss(n) { BOSS_R } else { NODE_R };
                let stars = p.level_record(n).stars as usize;
                if stars > 0 {
                    for i in 0..3 {
                        paint_star(&layer, c + egui::vec2((i as f32 - 1.0) * 17.0, r + 15.0), 7.5, i < stars, theme::GOLD);
                    }
                }
            }
            if solo::is_boss(n) {
                let name = solo::boss_name(n).unwrap_or("").to_uppercase();
                layer.text(c + egui::vec2(0.0, -BOSS_R - 24.0), Align2::CENTER_CENTER, name, theme::ui_bold(10.5), hex_color32(Sector::of(n).accent()).gamma_multiply(if unlocked { 1.0 } else { 0.5 }));
            }
        }
        // Header.
        widgets::spaced_text(&layer, Pos2::new(w * 0.5, vp.insets.top + 25.0), "CLIMB", theme::title(24.0), theme::TEXT, 3.0);
        let stars = format!("{} / {}", p.total_stars(), LEVEL_COUNT * 3);
        layer.text(Pos2::new(w - 40.0, vp.insets.top + 25.0), Align2::RIGHT_CENTER, stars, theme::numbers(13.0), theme::GOLD);
        // A small star beside the count (drawn with strokes: the fonts have no star glyph).
        paint_star(&layer, Pos2::new(w - 25.0, vp.insets.top + 25.0), 9.0, true, theme::GOLD);

        let mut act = None;
        let sheet = self.selected.map(|_| Self::sheet_rect(ctx));
        widgets::screen_area(egui, "climb-map", |ui| {
            // The scrollable map under everything else.
            let map = egui::Rect::from_min_max(Pos2::new(0.0, top), Pos2::new(w, h));
            let resp = ui.interact(map, ui.id().with("map"), egui::Sense::click_and_drag());
            if resp.dragged() {
                let dy = resp.drag_delta().y;
                self.scroll += dy;
                self.vel = dy / ctx.dt.max(1.0 / 240.0);
            }
            let wheel = ui.input(|i| i.smooth_scroll_delta.y);
            if wheel != 0.0 {
                self.scroll += wheel;
                self.vel = 0.0;
            }
            if resp.clicked() {
                if let Some(pos) = resp.interact_pointer_pos() {
                    let on_sheet = sheet.is_some_and(|s| s.contains(pos));
                    if !on_sheet {
                        let hit = (1..=LEVEL_COUNT)
                            .map(|n| (n, (Pos2::new(node_x(n, w), self.node_y(n, h)) - pos).length(), if solo::is_boss(n) { BOSS_R } else { NODE_R }))
                            .filter(|(_, d, r)| *d <= r + 12.0)
                            .min_by(|a, b| a.1.total_cmp(&b.1));
                        match hit {
                            Some((n, ..)) => act = Some(ClimbAction::Select(n)),
                            None if self.selected.is_some() => act = Some(ClimbAction::CloseCard),
                            None => {}
                        }
                    }
                }
            }
            if widgets::back_button(ui, &vp, "‹ Back") {
                act = Some(ClimbAction::Back);
            }
            if let (Some(n), Some(s)) = (self.selected, sheet) {
                self.level_card(ui, s, n, &p, &mut act);
            }
        });
        if let Some(a) = act {
            ctx.audio.play(Sfx::UiTick);
            return self.act(a, ctx);
        }
        if let Some((msg, left)) = &self.toast {
            let bar = if sheet.is_some() { Self::sheet_rect(ctx).min.y } else { widgets::default_bar_top(&vp) };
            widgets::toast_above(egui, &vp, bar, msg, *left);
        }
        Transition::None
    }
}

impl ClimbMapScreen {
    /// The one-card intro of a sector. True once it has been dismissed.
    fn intro_card(&self, egui: &egui::Context, ctx: &Ctx, sector: Sector) -> bool {
        let vp = ctx.viewport;
        let (w, h) = (vp.screen.x, vp.screen.y);
        let accent = hex_color32(sector.accent());
        let p = egui.layer_painter(egui::LayerId::background());
        p.rect_filled(egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(w, h)), 0.0, Color32::from_rgba_premultiplied(3, 4, 12, 215));
        let (title, text) = sector.intro();
        let cw = (w - 40.0).min(380.0);
        let card = egui::Rect::from_center_size(Pos2::new(w * 0.5, h * 0.45), egui::vec2(cw, 300.0));
        p.rect(card, 22.0, Color32::from_rgba_premultiplied(7, 9, 24, 250), Stroke::new(1.5_f32, accent), StrokeKind::Inside);
        widgets::spaced_text(&p, Pos2::new(card.center().x, card.min.y + 34.0), sector.name(), theme::title(22.0), accent, 3.0);
        widgets::centered_text(&p, card.center().x, card.min.y + 70.0, title, theme::title(20.0), theme::TEXT, cw - 40.0);
        widgets::centered_text(&p, card.center().x, card.min.y + 108.0, text, theme::body(14.5), theme::TEXT_DIM, cw - 48.0);
        let mut done = false;
        widgets::screen_area(egui, "climb-intro", |ui| {
            let btn = egui::Rect::from_center_size(Pos2::new(card.center().x, card.max.y - 44.0), egui::vec2(cw - 48.0, 52.0));
            if widgets::neon_button(ui, btn, "intro-ok", "Got it", None, ButtonStyle::Primary(accent), true).clicked() {
                done = true;
            }
        });
        done
    }

    /// The bottom card for a selected level.
    fn level_card(&self, ui: &mut egui::Ui, r: egui::Rect, n: usize, p: &SoloProgress, act: &mut Option<ClimbAction>) {
        let sector = Sector::of(n);
        let accent = hex_color32(sector.accent());
        let lv = solo::level(n);
        let rec = p.level_record(n);
        let painter = ui.painter().clone();
        painter.rect(r, 20.0, Color32::from_rgba_premultiplied(7, 9, 24, 245), Stroke::new(1.5_f32, accent), StrokeKind::Inside);
        let title = match (solo::boss_name(n), lv.as_challenge()) {
            (Some(b), _) => format!("BOSS · {}", b.to_uppercase()),
            (None, Some(c)) => format!("LEVEL {n} · {}", c.kind.name().to_uppercase()),
            (None, None) => format!("LEVEL {n}"),
        };
        widgets::spaced_text_left(&painter, Pos2::new(r.min.x + 20.0, r.min.y + 28.0), &title, theme::title(19.0), theme::TEXT, 2.0);
        let kind_line = match lv.as_challenge() {
            Some(_) => format!("{} · challenge", sector.name()),
            None => format!("{} · {}", sector.name(), bots_text(n)),
        };
        painter.text(Pos2::new(r.min.x + 20.0, r.min.y + 52.0), Align2::LEFT_CENTER, kind_line, theme::ui_medium(13.5), accent);
        // What it asks, or what is in the match.
        let line2 = match &lv.stage {
            solo::Stage::Match(m) => {
                let f = field_text(n);
                let lives = if m.bot_lives < m.lives { format!("you {} lives, bot {}", m.lives, if m.bot_lives == 1 { "1 life".to_string() } else { format!("{} lives", m.bot_lives) }) } else { format!("{} lives each", m.lives) };
                let base = format!("{} · {lives}", skill_word(m.skill));
                if f.is_empty() {
                    base
                } else {
                    format!("{base} · {f}")
                }
            }
            solo::Stage::Challenge(c) => c.goal_line(),
        };
        let mut y = r.min.y + 70.0 + wrap_left(&painter, r.min.x + 20.0, r.min.y + 70.0, &line2, theme::body(13.0), theme::TEXT_DIM, r.width() - 40.0) + 10.0;
        // Stars (drawn as strokes) and the best time.
        for i in 0..3 {
            let c = Pos2::new(r.max.x - 94.0 + i as f32 * 30.0, r.min.y + 34.0);
            paint_star(&painter, c, 12.0, i < rec.stars as usize, theme::GOLD);
        }
        let best = match rec.best_ms {
            Some(ms) => format!("Best {}", fmt_time(ms)),
            None => "Not won yet".to_string(),
        };
        painter.text(Pos2::new(r.max.x - 20.0, r.min.y + 60.0), Align2::RIGHT_CENTER, best, theme::ui_medium(13.0), theme::TEXT_DIM);
        if !lv.new.is_empty() {
            y += wrap_left(&painter, r.min.x + 20.0, y, lv.new, theme::body(12.5), accent, r.width() - 40.0) + 4.0;
        }
        y += wrap_left(&painter, r.min.x + 20.0, y, "3 stars: no slips. Each slip costs a star and eases it a little.", theme::body(12.0), theme::TEXT_FAINT, r.width() - 40.0) + 4.0;
        if let Some(c) = lv.as_challenge() {
            wrap_left(&painter, r.min.x + 20.0, y, &format!("How: {}", c.kind.how()), theme::body(11.5), theme::TEXT_FAINT, r.width() - 40.0);
        }
        let play = egui::Rect::from_center_size(Pos2::new(r.center().x, r.max.y - 36.0), egui::vec2(r.width() - 40.0, 52.0));
        if widgets::neon_button(ui, play, "play-level", if rec.stars > 0 { "Play again" } else { "Play" }, None, ButtonStyle::Primary(accent), true).clicked() {
            *act = Some(ClimbAction::Play(n));
        }
    }
}

// ─── Result card ────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClimbResultAction {
    Next,
    Retry,
    Map,
}

/// Seconds before the first star, and between stars.
const STAR_AT: f32 = 0.7;
const STAR_EVERY: f32 = 0.55;

pub struct ClimbResultScreen {
    pub run: ClimbRun,
    pub outcome: ClimbOutcome,
    t: f32,
    /// Stars revealed so far.
    revealed: u8,
    sparkles: Sparkles,
    /// The last Sfx/haptic beat for the summary line.
    summary_shown: bool,
    boss: bool,
    last_level: bool,
}

impl ClimbResultScreen {
    /// Record the result in `solo.json` (atomically) and show it.
    pub fn new(run: ClimbRun, data_dir: &Path, opts: &Options) -> ClimbResultScreen {
        Self::with_save(run, data_dir, opts, true)
    }

    /// [`Self::new`], saving only if `save`: a run on changed rules (the developer
    /// panel's tunables) is shown, but not kept as progress.
    pub fn with_save(run: ClimbRun, data_dir: &Path, _opts: &Options, save: bool) -> ClimbResultScreen {
        let (mut progress, _) = SoloProgress::load(data_dir);
        let outcome = progress.record_level(run.level, run.won, run.stars, run.ms);
        if run.won && save {
            progress.save_best_effort(data_dir);
        }
        ClimbResultScreen {
            run,
            outcome,
            t: 0.0,
            revealed: 0,
            sparkles: Sparkles::new(run.ms as u64 ^ 0xC11B),
            summary_shown: false,
            boss: solo::is_boss(run.level),
            last_level: run.level >= LEVEL_COUNT,
        }
    }

    /// Stars shown so far (tests).
    pub fn revealed(&self) -> u8 {
        self.revealed
    }

    pub fn act(&mut self, a: ClimbResultAction, ctx: &mut Ctx) -> Transition {
        match a {
            ClimbResultAction::Retry => Transition::To(climb_for(ctx, self.run.level, false)),
            ClimbResultAction::Next => {
                if self.run.won && self.run.level < LEVEL_COUNT {
                    let next = self.run.level + 1;
                    // A new sector shows its intro card first: that is on the map.
                    if Sector::of(next) != Sector::of(self.run.level) && !SoloProgress::load_or_default(ctx.data_dir).intro_was_seen(Sector::of(next)) {
                        return Transition::To(Box::new(ClimbMapScreen::focused(next)));
                    }
                    Transition::To(climb_for(ctx, next, true))
                } else {
                    Transition::None
                }
            }
            ClimbResultAction::Map => Transition::To(Box::new(ClimbMapScreen::focused(if self.run.won { (self.run.level + 1).min(LEVEL_COUNT) } else { self.run.level }))),
        }
    }

    fn star_pos(&self, i: usize, w: f32, y: f32) -> Vec2 {
        Vec2::new(w * 0.5 + (i as f32 - 1.0) * 84.0, y - if i == 1 { 14.0 } else { 0.0 })
    }

    fn stars_y(ctx: &Ctx) -> f32 {
        ctx.viewport.insets.top + 250.0
    }
}

impl Screen for ClimbResultScreen {
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::SoloResult
    }

    /// Back goes to the map.
    fn back(&mut self, ctx: &mut Ctx) -> Transition {
        self.act(ClimbResultAction::Map, ctx)
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        let dt = ctx.dt.clamp(0.0, 0.1);
        self.t += dt;
        ctx.thumbs.take_taps();
        let w = ctx.viewport.screen.x;
        let y = Self::stars_y(ctx);
        // Reveal the earned stars one by one.
        while self.revealed < self.outcome.stars && self.t >= STAR_AT + self.revealed as f32 * STAR_EVERY {
            let i = self.revealed as usize;
            let c = self.star_pos(i, w, y);
            self.sparkles.burst(c, Rgba::hex(0xfbbf24), 26);
            ctx.audio.play(Sfx::Twang(0.25 + 0.3 * i as f32));
            ctx.haptics.pulse(Pulse::Catch);
            self.revealed += 1;
            if self.revealed == self.outcome.stars && self.outcome.stars == 3 {
                // Flawless: a shower and the power zap.
                self.sparkles.shower(Vec2::new(w * 0.5, y - 150.0), w - 40.0, &[Rgba::hex(0xfbbf24), Rgba::hex(0x22d3ee), Rgba::hex(0xf472b6)]);
                ctx.audio.play(Sfx::Fire { power: true, tension: 0.9 });
                ctx.haptics.pulse(Pulse::PowerFire);
            }
        }
        if self.run.won && !self.summary_shown && self.revealed >= self.outcome.stars && self.t > STAR_AT + self.outcome.stars as f32 * STAR_EVERY {
            self.summary_shown = true;
            if self.outcome.unlocked_next.is_some() || self.outcome.new_best_time {
                ctx.audio.play(Sfx::Chirp);
            }
        }
        if !self.run.won && self.t < dt * 1.5 {
            ctx.audio.play(Sfx::Snap);
        }
        self.sparkles.update(dt);
        Transition::None
    }

    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let w = ctx.viewport.screen.x;
        let y = Self::stars_y(ctx);
        let sector = Sector::of(self.run.level);
        let accent = Rgba::hex(sector.accent());
        let tint = if self.run.won { accent } else { Rgba::hex(0xff4d5e) };
        canvas.glow(Vec2::new(w * 0.5, y - 20.0), 220.0, tint.intensity(0.12 + 0.06 * (self.t * 2.0).sin()));
        if self.run.won {
            for i in 0..3usize {
                let c = self.star_pos(i, w, y);
                let earned = (i as u8) < self.outcome.stars;
                let shown = earned && (i as u8) < self.revealed;
                let age = self.t - (STAR_AT + i as f32 * STAR_EVERY);
                // A quick overshoot when the star lands.
                let pop = if shown { 1.0 + 0.55 * (-age * 7.0).exp() * (age * 14.0).cos().max(0.0) } else { 1.0 };
                glow_star(canvas, c, if i == 1 { 40.0 } else { 33.0 }, if shown { 1.0 } else { 0.0 }, pop, Rgba::hex(0xfbbf24));
            }
        } else {
            // A cracked, dim ring for a loss.
            let c = Vec2::new(w * 0.5, y);
            canvas.ring(c, 44.0, 2.0, Rgba::hex(0xff4d5e).intensity(0.8), 1.0);
            canvas.capsule(c + Vec2::new(-14.0, -30.0), c + Vec2::new(4.0, -4.0), 1.4, Rgba::hex(0xff4d5e).intensity(1.6), 1.0);
            canvas.capsule(c + Vec2::new(4.0, -4.0), c + Vec2::new(-4.0, 12.0), 1.4, Rgba::hex(0xff4d5e).intensity(1.6), 1.0);
            canvas.capsule(c + Vec2::new(-4.0, 12.0), c + Vec2::new(16.0, 32.0), 1.4, Rgba::hex(0xff4d5e).intensity(1.6), 1.0);
        }
        self.sparkles.draw(canvas);
        let l = self.buttons(ctx);
        for (a, r) in &l {
            let (c, k) = match a {
                ClimbResultAction::Next => (Rgba::hex(0xa3e635), 1.0),
                ClimbResultAction::Retry => (if self.run.won { Rgba::hex(0xfbbf24) } else { Rgba::hex(0xa3e635) }, if self.run.won { 0.35 } else { 1.0 }),
                ClimbResultAction::Map => (Rgba::hex(0x6d7cff), 0.12),
            };
            widgets::button_glow(canvas, *r, c, k);
        }
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let vp = ctx.viewport;
        let w = vp.screen.x;
        let p = egui.layer_painter(egui::LayerId::background());
        let top = vp.insets.top;
        let sector = Sector::of(self.run.level);
        let accent = hex_color32(sector.accent());
        let (title, col) = if self.run.won {
            if self.last_level {
                ("THE CLIMB IS DONE", theme::GOLD)
            } else if self.run.challenge.is_some() {
                ("CHALLENGE CLEARED", theme::TEXT)
            } else if self.boss {
                ("BOSS DEFEATED", theme::GOLD)
            } else {
                ("LEVEL CLEARED", theme::TEXT)
            }
        } else {
            (if self.run.challenge.is_some() { "NOT QUITE" } else { "DEFEATED" }, theme::DANGER)
        };
        let enter = (self.t / 0.35).min(1.0);
        widgets::spaced_text(&p, Pos2::new(w * 0.5, top + 70.0), title, theme::title(if title.len() > 14 { 24.0 } else { 30.0 }), col.gamma_multiply(enter), 3.0);
        let sub = match solo::boss_name(self.run.level) {
            Some(b) => format!("{} · {}", sector.name(), b),
            None => format!("{} · Level {}", sector.name(), self.run.level),
        };
        p.text(Pos2::new(w * 0.5, top + 100.0), Align2::CENTER_CENTER, sub, theme::ui_medium(15.0), accent);

        let y = Self::stars_y(ctx);
        // The stars themselves, with a quick overshoot as each lands.
        if self.run.won {
            for i in 0..3usize {
                let c = self.star_pos(i, w, y);
                let shown = (i as u8) < self.outcome.stars && (i as u8) < self.revealed;
                let age = self.t - (STAR_AT + i as f32 * STAR_EVERY);
                let pop = if shown { 1.0 + 0.55 * (-age * 7.0).exp() * (age * 14.0).cos().max(0.0) } else { 1.0 };
                paint_star(&p, Pos2::new(c.x, c.y), (if i == 1 { 40.0 } else { 33.0 }) * pop, shown, theme::GOLD);
            }
        }
        // Under the stars: what happened.
        let mut ly = y + 78.0;
        if self.run.won {
            let conceded = match (self.run.challenge.is_some(), self.run.conceded) {
                (false, 0) => "Flawless: no goals conceded".to_string(),
                (false, 1) => "Conceded 1 goal".to_string(),
                (false, n) => format!("Conceded {n} goals"),
                (true, 0) => "Flawless: no slips".to_string(),
                (true, 1) => "1 slip".to_string(),
                (true, n) => format!("{n} slips"),
            };
            p.text(Pos2::new(w * 0.5, ly), Align2::CENTER_CENTER, conceded, theme::ui_bold(16.0), theme::TEXT);
            ly += 28.0;
            let time = fmt_time(self.run.ms);
            let tline = if self.outcome.new_best_time && self.t > STAR_AT + self.outcome.stars as f32 * STAR_EVERY {
                format!("{time}  ·  NEW BEST TIME")
            } else {
                match self.outcome.best_ms {
                    Some(b) if b != self.run.ms => format!("{time}  ·  best {}", fmt_time(b)),
                    _ => time,
                }
            };
            let tcol = if self.outcome.new_best_time { theme::GOLD } else { theme::TEXT_DIM };
            p.text(Pos2::new(w * 0.5, ly), Align2::CENTER_CENTER, tline, theme::ui_medium(14.5), tcol);
            ly += 28.0;
            if self.revealed >= self.outcome.stars {
                if let Some(n) = self.outcome.unlocked_next {
                    p.text(Pos2::new(w * 0.5, ly), Align2::CENTER_CENTER, format!("Level {n} unlocked"), theme::ui_bold(15.0), color_a3e635());
                } else if self.outcome.new_best_stars && self.outcome.best_stars > 1 {
                    p.text(Pos2::new(w * 0.5, ly), Align2::CENTER_CENTER, "More stars than ever", theme::ui_bold(15.0), color_a3e635());
                }
            }
        } else {
            let what = match self.run.challenge {
                Some(crate::game::challenge::ChallengeKind::Survive) | None => "Out of lives",
                Some(_) => "Out of time",
            };
            p.text(Pos2::new(w * 0.5, ly), Align2::CENTER_CENTER, what, theme::ui_bold(16.0), theme::TEXT);
            let hint = match (self.run.challenge, solo::level(self.run.level).as_match()) {
                (Some(k), _) => k.how(),
                (None, Some(m)) if m.skill >= 0.9 => "The bots here read a power shot well. Make them wait for it.",
                (None, Some(m)) if m.skill >= 0.4 => "Catch more: a held ball can be aimed.",
                _ => "Keep your band wide and bounce them back.",
            };
            widgets::centered_text(&p, w * 0.5, ly + 20.0, hint, theme::body(13.5), theme::TEXT_DIM, (w - 64.0).min(320.0));
        }

        let l = self.buttons(ctx);
        let mut act = None;
        widgets::screen_area(egui, "climb-result", |ui| {
            for (a, r) in &l {
                let (label, style) = match a {
                    ClimbResultAction::Next => (format!("Level {}", self.run.level + 1), ButtonStyle::Primary(color_a3e635())),
                    ClimbResultAction::Retry => ("Retry".to_string(), if self.run.won { ButtonStyle::Secondary(theme::GOLD) } else { ButtonStyle::Primary(color_a3e635()) }),
                    ClimbResultAction::Map => ("Back to the map".to_string(), ButtonStyle::Ghost),
                };
                if widgets::neon_button(ui, r.to_egui(), &format!("{a:?}"), &label, None, style, true).clicked() {
                    act = Some(*a);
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

fn color_a3e635() -> Color32 {
    Color32::from_rgb(0xa3, 0xe6, 0x35)
}

impl ClimbResultScreen {
    fn buttons(&self, ctx: &Ctx) -> Vec<(ClimbResultAction, crate::platform::Rect)> {
        let vp = &ctx.viewport;
        let w = vp.screen.x;
        let bw = (w - 48.0).min(340.0);
        let bottom = vp.screen.y - vp.insets.bottom - 24.0;
        let mut v = Vec::new();
        let next = self.run.won && !self.last_level;
        let mut y = bottom - 44.0 * 0.5;
        v.push((ClimbResultAction::Map, widgets::rect_cs(Vec2::new(w * 0.5, y), Vec2::new(bw, 44.0))));
        y -= 44.0 * 0.5 + 12.0 + 26.0;
        v.push((ClimbResultAction::Retry, widgets::rect_cs(Vec2::new(w * 0.5, y), Vec2::new(bw, if next { 50.0 } else { 56.0 }))));
        if next {
            y -= 25.0 + 12.0 + 32.0;
            v.push((ClimbResultAction::Next, widgets::rect_cs(Vec2::new(w * 0.5, y), Vec2::new(bw, 64.0))));
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_map_runs_bottom_to_top_in_six_bands() {
        for n in 1..LEVEL_COUNT {
            assert!(y_up(n + 1) > y_up(n));
        }
        // A gap before each new sector.
        for first in [11, 21, 31, 41, 51] {
            assert!(y_up(first) - y_up(first - 1) > STEP);
        }
        assert!((y_up(2) - y_up(1) - STEP).abs() < 1e-3);
        assert!(content_h() > y_up(60));
        // Nodes stay on a phone-width screen; bosses are centred.
        for w in [320.0, 360.0, 412.0, 450.0, 600.0] {
            for n in 1..=LEVEL_COUNT {
                let x = node_x(n, w);
                assert!(x > 40.0 && x < w - 40.0, "level {n} at x={x} on w={w}");
            }
            for boss in [10, 20, 30, 40, 50, 60] {
                assert_eq!(node_x(boss, w), w * 0.5);
            }
        }
    }

    #[test]
    fn words_for_skill_cover_the_climb() {
        assert_eq!(skill_word(solo::level(1).as_match().unwrap().skill), "Beginner");
        assert_eq!(skill_word(solo::level(59).as_match().unwrap().skill), "Ace");
        assert_eq!(bots_text(1), "1 bot");
        assert!(bots_text(10).starts_with("2 bots"));
        assert_eq!(bots_text(3), "No opponent", "level 3 is a challenge");
        assert_eq!(field_text(1), "");
        assert!(field_text(55).contains("3 balls") && field_text(55).contains("rocks"));
    }
}
