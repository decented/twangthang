//! In-game HUD: a status row (your lives as orbs, the match timer,
//! your score) and a row of opponent cards (colour, name, lives, score and a
//! live mini-field from their snapshots). GPU parts go to the canvas, text
//! to egui; both use the same [`HudLayout`].

use super::theme;
use super::widgets::shadow_text;
use crate::game::{FieldView, Looks};
use crate::platform::{Rect, Viewport};
use crate::render::color::{self, Rgba, StyleColors};
use crate::render::Canvas;
use egui::{Align2, Color32, Pos2};
use twang_core::{BandState, Slot, Vec2};
use twang_session::Style;

/// HUD strip height under the safe-area inset (points).
pub const HUD_H: f32 = 118.0;
const STATUS_H: f32 = 34.0;
const PAD: f32 = 10.0;
const GAP: f32 = 7.0;

/// One opponent's card.
pub struct OppCard {
    pub slot: Slot,
    pub alive: bool,
    pub lives: u8,
    pub score: u32,
    /// Live field picture (None until the first snapshot).
    pub view: Option<FieldView>,
    /// Ghost mode: this is the field being watched.
    pub watched: bool,
}

pub struct HudData {
    pub me: Slot,
    pub my_lives: u8,
    pub max_lives: u8,
    pub my_score: u32,
    pub alive: bool,
    /// Match time in ms (None before the start).
    pub time_ms: Option<u64>,
    pub sudden_death: bool,
    /// 1 → 0 after a life was lost (orb shatter).
    pub life_lost: f32,
    pub opponents: Vec<OppCard>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HudLayout {
    pub status: Rect,
    pub cards: Vec<Rect>,
}

impl HudLayout {
    /// Lay out the status row and `n` cards inside the viewport's HUD strip.
    pub fn new(vp: &Viewport, n: usize) -> HudLayout {
        let hud = vp.hud;
        let w = vp.screen.x;
        let status = Rect { min: Vec2::new(PAD, hud.min.y), max: Vec2::new(w - PAD, hud.min.y + STATUS_H) };
        let top = status.max.y + 4.0;
        let avail_h = (hud.max.y - top - 8.0).max(30.0);
        let rows = if n >= 5 { 2 } else { 1 };
        let cols = n.div_ceil(rows).max(1);
        let card_h = ((avail_h - GAP * (rows as f32 - 1.0)) / rows as f32).min(84.0);
        let card_w = ((w - 2.0 * PAD - GAP * (cols as f32 - 1.0)) / cols as f32).min(if n == 1 { 230.0 } else { 170.0 });
        let mut cards = Vec::with_capacity(n);
        for i in 0..n {
            let row = i / cols;
            let in_row = if row + 1 == rows { n - row * cols } else { cols };
            let col = i % cols;
            let row_w = in_row as f32 * card_w + GAP * (in_row as f32 - 1.0);
            let x0 = (w - row_w) * 0.5 + col as f32 * (card_w + GAP);
            let y0 = top + row as f32 * (card_h + GAP);
            cards.push(Rect::from_min_size(Vec2::new(x0, y0), Vec2::new(card_w, card_h)));
        }
        HudLayout { status, cards }
    }

    /// The mini-field rect inside a card (1:2, left side).
    pub fn mini_field(card: Rect) -> Rect {
        let h = card.height() - 10.0;
        let w = h * 0.5;
        Rect::from_min_size(card.min + Vec2::new(5.0, 5.0), Vec2::new(w, h))
    }

    /// Which card (if any) contains a point.
    pub fn card_at(&self, p: Vec2) -> Option<usize> {
        self.cards.iter().position(|c| c.contains(p))
    }
}

pub(crate) fn orb(canvas: &mut Canvas, c: Vec2, r: f32, col: Rgba, full: bool, shatter: f32) {
    if full {
        canvas.glow(c, r * 2.2, col.intensity(0.3));
        canvas.circle_add(c, r, col.intensity(0.75));
        canvas.soft_circle(c - Vec2::new(r * 0.28, r * 0.28), r * 0.32, r * 0.2, col.whiten(0.7).intensity(0.9), 1.0);
    } else {
        canvas.ring(c, r, 1.3, col.intensity(0.35), 1.0);
        if shatter > 0.0 {
            // Shards flying out of the orb that was just lost.
            let t = 1.0 - shatter;
            for k in 0..7 {
                let a = k as f32 * 0.9 + 0.4;
                let d = Vec2::new(a.cos(), a.sin()) * (r * 0.8 + t * 22.0) + Vec2::new(0.0, t * t * 18.0);
                canvas.capsule(c + d, c + d * 0.82, 1.4, col.whiten(0.5).intensity(2.5 * shatter), 1.0);
            }
            canvas.glow(c, r * 4.0 * (1.0 + t), Rgba::hex(color::DANGER_HEX).intensity(1.2 * shatter));
        }
    }
}

/// Whether the "GHOST" label fits beside the life orbs without touching the timer pill.
fn ghost_beside_orbs(status: Rect, max_lives: u8) -> bool {
    status.min.x + 4.0 + max_lives as f32 * 24.0 + 44.0 + 6.0 < status.center().x - 46.0
}

/// GPU half of the HUD.
pub fn draw(canvas: &mut Canvas, layout: &HudLayout, d: &HudData, roster: &dyn Looks, time: f32) {
    let my = roster.style(d.me);
    // My lives.
    let s = layout.status;
    let cy = s.center().y;
    for i in 0..d.max_lives {
        if !d.alive && !ghost_beside_orbs(s, d.max_lives) {
            break;
        }
        let c = Vec2::new(s.min.x + 12.0 + i as f32 * 24.0, cy);
        let full = i < d.my_lives;
        let shatter = if i == d.my_lives { d.life_lost } else { 0.0 };
        let t = if d.max_lives > 1 { i as f32 / (d.max_lives - 1) as f32 } else { 0.0 };
        orb(canvas, c, 7.5, my.at(t), full && d.alive, shatter);
    }
    // Timer pill.
    let pill = Vec2::new(s.center().x, cy);
    let warn = if d.sudden_death { Rgba::hex(color::DANGER_HEX) } else { Rgba::rgb(0.5, 0.55, 1.0) };
    canvas.round_rect(pill, Vec2::new(46.0, 14.0), 14.0, Rgba([0.01, 0.012, 0.035, 0.85]));
    let pulse = if d.sudden_death { 0.6 + 0.4 * (time * 6.0).sin() } else { 0.5 };
    canvas.round_rect_line(pill, Vec2::new(46.0, 14.0), 14.0, 1.2, warn.intensity(pulse), 1.0);

    for (card, r) in d.opponents.iter().zip(&layout.cards) {
        let look = roster.style(card.slot);
        let col = look.mid_rgba();
        let dim = if card.alive { 1.0 } else { 0.35 };
        let c = r.center();
        let half = r.size() * 0.5;
        if card.watched {
            canvas.soft_rect(c, half + Vec2::splat(3.0), 14.0, 10.0, col.intensity(0.3), 1.0);
        }
        canvas.soft_rect(c + Vec2::new(0.0, 3.0), half, 12.0, 8.0, Rgba([0.0, 0.0, 0.0, 0.5]), 0.0);
        canvas.round_rect(c, half, 12.0, Rgba([0.012, 0.015, 0.04, 0.95]));
        let (edge_k, edge_w) = if card.watched { (2.2, 2.0) } else { (0.55 * dim, 1.2) };
        if look.is_solid() {
            canvas.round_rect_line(c, half, 12.0, edge_w, col.intensity(edge_k), 1.0);
        } else {
            // A two-colour player's outline runs from their A colour on the left to B on the right.
            gradient_outline(canvas, *r, 12.0, edge_w * 0.5, &look, edge_k);
        }
        // Colour tab.
        // It runs from the player's A colour on the left to their B colour on the right.
        let (tab_a, tab_b) = (Vec2::new(r.min.x + 14.0, r.min.y + 1.5), Vec2::new(r.max.x - 14.0, r.min.y + 1.5));
        const TAB_STEPS: usize = 6;
        for k in 0..TAB_STEPS {
            let (t0, t1) = (k as f32 / TAB_STEPS as f32, (k + 1) as f32 / TAB_STEPS as f32);
            canvas.polyline(&[tab_a.lerp(tab_b, t0), tab_a.lerp(tab_b, t1)], if look.is_solid() { 1.2 } else { 1.8 }, look.at((t0 + t1) * 0.5).intensity(1.4 * dim), 1.0);
        }
        // Mini-field.
        let mf = HudLayout::mini_field(*r);
        draw_mini_field(canvas, mf, card.view.as_ref(), roster, col, dim, time);
        // Lives orbs.
        let text_x = mf.max.x + 8.0;
        let orb_y = r.min.y + r.height() * 0.62;
        let small = r.height() < 60.0;
        let orb_r = if small { 3.5 } else { 4.5 };
        let ox = if small { r.max.x - 8.0 - orb_r * 2.0 * d.max_lives as f32 } else { text_x + orb_r };
        let oy = if small { r.min.y + r.height() * 0.68 } else { orb_y };
        for i in 0..d.max_lives {
            if !card.alive {
                break;
            }
            let p = Vec2::new(ox + i as f32 * (orb_r * 2.0 + 4.0), oy);
            let t = if d.max_lives > 1 { i as f32 / (d.max_lives - 1) as f32 } else { 0.0 };
            orb(canvas, p, orb_r, look.at(t), card.alive && i < card.lives, 0.0);
        }
    }
}

/// Field point to screen point in an opponent's mini-field `r`. The whole drawing is
/// rotated 180 degrees, so the opponent's goal (field y = 0) is at the TOP of the
/// thumbnail, facing your own goal at the bottom of the screen, and their x runs right
/// to left. Everything drawn in the thumbnail goes through this one map.
pub fn mini_map(r: Rect, p: Vec2) -> Vec2 {
    let k = r.width();
    Vec2::new(r.max.x - p.x * k, r.min.y + p.y * k)
}

/// A live miniature of a field, rotated 180 degrees (see [`mini_map`]).
pub fn draw_mini_field(canvas: &mut Canvas, r: Rect, v: Option<&FieldView>, roster: &dyn Looks, col: Rgba, dim: f32, time: f32) {
    let c = r.center();
    canvas.round_rect(c, r.size() * 0.5, 4.0, Rgba([0.0, 0.0, 0.0, 0.75]));
    canvas.round_rect_line(c, r.size() * 0.5, 4.0, 1.0, col.intensity(0.35 * dim), 1.0);
    let Some(v) = v else { return };
    let map = |p: Vec2| mini_map(r, p);
    // The lanes along the field's top edge (the bottom of the thumbnail), one strip
    // per opponent in that player's colour, then the gravity wells and the dimension hole
    // (the same look as on the field, small).
    let n = v.layout.lanes.len();
    for (i, &slot) in v.layout.lanes.iter().enumerate() {
        let (lo, hi) = v.layout.lane_span(i, 1.0);
        let lc = roster.rgba(slot);
        let y = 1.97;
        canvas.capsule(map(Vec2::new(lo + 0.015, y)), map(Vec2::new(hi - 0.015, y)), 1.3, lc.intensity(1.6 * dim), 1.0);
        canvas.glow_line(map(Vec2::new(lo + 0.015, y)), map(Vec2::new(hi - 0.015, y)), 4.0, lc.intensity(0.3 * dim));
        if i > 0 && n > 1 {
            canvas.capsule(map(Vec2::new(lo, 2.0)), map(Vec2::new(lo, 1.9)), 0.4, Rgba::WHITE.intensity(0.35 * dim), 1.0);
        }
    }
    let k_px = r.width();
    for w in &v.wells {
        let k = crate::game::scene::obstacle_scale(w.fade);
        let c = map(w.pos);
        let tint = crate::game::scene::well_tint();
        canvas.ring(c, w.influence * k_px * k, 0.7, tint.intensity(1.2 * dim * k).alpha(0.4), 1.0);
        canvas.glow(c, (w.radius * k_px * 2.2).max(5.0) * k, tint.intensity(0.7 * dim * k));
        canvas.circle_add(c, (w.radius * k_px * k).max(2.4 * k), tint.whiten(0.35).intensity(1.7 * dim * k));
    }
    if let Some(h) = &v.hole {
        let k = crate::game::scene::obstacle_scale(h.fade);
        let c = map(h.pos);
        let (violet, teal) = (crate::game::scene::hole_violet(), crate::game::scene::hole_teal());
        let rr = (0.095 * k_px * k).max(2.0 * k);
        canvas.glow(c, rr * 1.8, violet.intensity(0.4 * dim * k));
        canvas.ring(c, rr, 1.3, violet.intensity(1.6 * dim * k), 1.0);
        canvas.ring(c, rr * 0.6, 1.0, teal.intensity(1.8 * dim * k), 1.0);
        canvas.circle_add(c, rr * 0.2, Rgba::WHITE.intensity(0.8 * dim * k));
    }
    for pl in &v.layout.planets {
        canvas.circle_add(map(pl.pos), 2.0, Rgba::hex(0x8b7bff).intensity(0.7 * dim));
    }
    let rock_start = canvas.len();
    for ((b, &hp), &placement) in v.bumpers.iter().zip(&v.ghost_hp).zip(&v.ghost_placement) {
        let col = roster.rgba(b.by).intensity(dim);
        crate::game::rocks::draw_body(canvas, map(b.pos), (v.ghost_radius * k_px).max(2.5),
            crate::game::rocks::ghost_look(placement), col, col, 0.0, 0.0, 1.0, hp);
    }
    for b in &v.rocks {
        let col = b.tint().intensity(dim);
        crate::game::rocks::draw_body(canvas, map(b.pos), (b.radius * k_px).max(2.4),
            b.look, col, col, 0.0, 0.0, 1.0, b.hp);
    }
    crate::game::rocks::draw_effects(canvas, v, map, k_px, dim);
    crate::game::rocks::draw_chips(canvas, v, map, dim, roster);
    canvas.clip_since(rock_start, r.min, r.max);
    if let Some(b) = &v.band {
        if matches!(b.state, BandState::Slack | BandState::Taut | BandState::Holding | BandState::Overcharged) {
            let pts: Vec<Vec2> = b.points.iter().step_by(4).chain(b.points.last()).map(|p| map(*p)).collect();
            if b.state == BandState::Overcharged {
                // Overcharged: a white-hot line with a glow.
                let hot = Rgba::rgb(0.6, 0.88, 1.0).whiten(0.6);
                canvas.glow_polyline(&pts, 4.0, hot.intensity(0.5 * dim));
                canvas.polyline(&pts, 1.1, hot.intensity(3.0 * dim), 1.0);
            } else {
                canvas.polyline(&pts, 0.8, col.intensity(1.8 * dim), 1.0);
            }
        }
    }
    for b in &v.balls {
        let p = map(b.pos);
        canvas.glow(p, 5.0, Rgba::WHITE.intensity(0.6));
        canvas.circle_add(p, 1.8, Rgba::WHITE.intensity(2.5));
    }
    // Shield line.
    let shimmer = 0.6 + 0.2 * (time * 3.0).sin();
    canvas.capsule(map(Vec2::new(0.02, 0.0)), map(Vec2::new(0.98, 0.0)), 0.7, col.intensity(shimmer * dim), 1.0);
}

/// Text half of the HUD.
pub fn text(painter: &egui::Painter, layout: &HudLayout, d: &HudData, roster: &dyn Looks) {
    let s = layout.status;
    let cy = s.center().y;
    let timer = d.time_ms.map(|ms| format!("{}:{:02}", ms / 60_000, (ms / 1000) % 60)).unwrap_or_else(|| "0:00".into());
    let tcol = if d.sudden_death { theme::DANGER } else { theme::TEXT };
    painter.text(Pos2::new(s.center().x, cy + 1.0), Align2::CENTER_CENTER, theme::digits(&timer), theme::numbers(17.0), tcol);
    if d.sudden_death {
        painter.text(Pos2::new(s.center().x, cy + 21.0), Align2::CENTER_CENTER, "SUDDEN DEATH", theme::ui_bold(9.5), theme::DANGER);
    }
    // Score, right-aligned.
    let rx = s.max.x - 4.0;
    let score = d.my_score.to_string();
    painter.text(Pos2::new(rx, cy + 1.0), Align2::RIGHT_CENTER, &score, theme::stat(22.0), theme::TEXT);
    let w = painter.layout_no_wrap(score, theme::stat(22.0), theme::TEXT).size().x;
    painter.text(Pos2::new(rx - w - 6.0, cy + 2.0), Align2::RIGHT_CENTER, "SCORE", theme::ui_bold(10.0), theme::TEXT_DIM);
    if !d.alive {
        // A ghost has no lives left: where the timer pill leaves no room beside the orbs, the label takes their place.
        let x = if ghost_beside_orbs(s, d.max_lives) { s.min.x + 4.0 + d.max_lives as f32 * 24.0 } else { s.min.x + 4.0 };
        painter.text(Pos2::new(x, cy), Align2::LEFT_CENTER, "GHOST", theme::ui_bold(11.0), theme::TEXT_DIM);
    }

    for (card, r) in d.opponents.iter().zip(&layout.cards) {
        let look = roster.style(card.slot);
        let mf = HudLayout::mini_field(*r);
        let small = r.height() < 60.0;
        let x = mf.max.x + 8.0;
        let name_size = if small { 11.0 } else { 13.5 };
        let max_w = r.max.x - x - 6.0;
        let name = fit(painter, roster.name(card.slot), theme::ui_bold(name_size), max_w);
        let ncol = if card.alive { theme::TEXT } else { theme::TEXT_FAINT };
        painter.text(Pos2::new(x, r.min.y + if small { 12.0 } else { 17.0 }), Align2::LEFT_CENTER, name, theme::ui_bold(name_size), ncol);
        if !card.alive {
            painter.text(Pos2::new(x, r.min.y + r.height() * 0.68), Align2::LEFT_CENTER, "OUT", theme::ui_bold(10.0), theme::DANGER.gamma_multiply(0.8));
        } else if !small {
            gradient_text(painter, Pos2::new(r.max.x - 8.0, r.max.y - 13.0), Align2::RIGHT_CENTER, &card.score.to_string(), theme::stat(16.0), &look);
        }
        // The score takes the right of the bottom line; "WATCHING" only where it fits beside it.
        let fits = {
            let w = |t: &str, f: egui::FontId| painter.layout_no_wrap(t.to_string(), f, Color32::WHITE).size().x;
            x + w("WATCHING", theme::ui_bold(9.5)) + 6.0 + w(&card.score.to_string(), theme::stat(16.0)) <= r.max.x - 8.0
        };
        if card.watched && !small && (fits || !card.alive) {
            gradient_text(painter, Pos2::new(x, r.max.y - 13.0), Align2::LEFT_CENTER, "WATCHING", theme::ui_bold(9.5), &look);
        }
    }
}

/// The outline of a rounded card `r` (corner radius `corner`), drawn as a gradient
/// from the style's A colour at the card's left edge to B at its right.
fn gradient_outline(canvas: &mut Canvas, r: Rect, corner: f32, radius: f32, look: &Style, intensity: f32) {
    use std::f32::consts::FRAC_PI_2;
    const ARC: usize = 5;
    let k = corner.min(r.width() * 0.5).min(r.height() * 0.5);
    // Four corner centres, walked clockwise from the top-left, each corner as an arc.
    let corners = [
        (Vec2::new(r.min.x + k, r.min.y + k), 2.0),
        (Vec2::new(r.max.x - k, r.min.y + k), 3.0),
        (Vec2::new(r.max.x - k, r.max.y - k), 0.0),
        (Vec2::new(r.min.x + k, r.max.y - k), 1.0),
    ];
    let mut pts = Vec::with_capacity(4 * (ARC + 1) + 1);
    for (c, quarter) in corners {
        for j in 0..=ARC {
            let a = (quarter + j as f32 / ARC as f32) * FRAC_PI_2;
            pts.push(c + Vec2::new(a.cos(), a.sin()) * k);
        }
    }
    pts.push(pts[0]);
    let w = r.width().max(1.0);
    canvas.polyline_graded(&pts, radius, |p| look.at((p.x - r.min.x) / w).intensity(intensity), 1.0);
}

/// Text coloured letter by letter from the style's A colour to B (one colour for a
/// solid style). Every letter is one of the style's own colours, mixed in between, so
/// it keeps the brightness floor every style is held to.
fn gradient_text(painter: &egui::Painter, at: Pos2, anchor: Align2, text: &str, font: egui::FontId, look: &Style) {
    if look.is_solid() || text.chars().count() < 2 {
        painter.text(at, anchor, text, font, look.text_egui());
        return;
    }
    let n = text.chars().count();
    let mut job = egui::text::LayoutJob::default();
    for (i, ch) in text.chars().enumerate() {
        let col = look.at(i as f32 / (n - 1) as f32).to_egui();
        job.append(&ch.to_string(), 0.0, egui::TextFormat { font_id: font.clone(), color: col, ..Default::default() });
    }
    let galley = painter.layout_job(job);
    let rect = anchor.anchor_size(at, galley.size());
    painter.galley(rect.min, galley, Color32::WHITE);
}

/// Truncate text with an ellipsis to fit `max_w`.
fn fit(painter: &egui::Painter, s: &str, font: egui::FontId, max_w: f32) -> String {
    let w = |t: &str| painter.layout_no_wrap(t.to_string(), font.clone(), Color32::WHITE).size().x;
    if w(s) <= max_w {
        return s.to_string();
    }
    let mut chars: Vec<char> = s.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let t: String = chars.iter().collect::<String>() + "…";
        if w(&t) <= max_w {
            return t;
        }
    }
    String::new()
}

/// The lane names along the top edge of the field being played (text half of the
/// lanes: the glowing strips are drawn by the scene). `to_screen` maps field to
/// screen points. Names are cut to fit the lane.
pub fn lane_labels(painter: &egui::Painter, v: &FieldView, roster: &dyn Looks, to_screen: &dyn Fn(Vec2) -> Vec2) {
    let n = v.layout.lanes.len();
    for (i, &slot) in v.layout.lanes.iter().enumerate() {
        let (lo, hi) = v.layout.lane_span(i, 1.0);
        let width_px = (to_screen(Vec2::new(hi, 2.0)).x - to_screen(Vec2::new(lo, 2.0)).x).abs();
        let size = if n > 4 { 10.5 } else { 12.5 };
        let name = fit(painter, roster.name(slot), theme::ui_bold(size), (width_px - 6.0).max(12.0));
        let at = to_screen(Vec2::new((lo + hi) * 0.5, 1.87));
        field_label(painter, at, &name, size, roster.style(slot).text_egui());
    }
    band_notices(painter, v, to_screen);
}

/// The band's own words: why it just snapped (the scene's label, for [`crate::game::scene::NOTICE_SECS`]),
/// and, once it has snapped and the cooldown has run out while the thumbs still ask for
/// too wide a band, "Bring your thumbs closer". Part of [`lane_labels`]; the tutorial,
/// which has no lanes, calls it on its own.
pub fn band_notices(painter: &egui::Painter, v: &FieldView, to_screen: &dyn Fn(Vec2) -> Vec2) {
    if let Some(n) = crate::game::scene::current_notice() {
        field_label(painter, to_screen(n.pos), n.text, 19.0, theme::DANGER.gamma_multiply(n.alpha));
    }
    if let Some(b) = v.band.as_ref().filter(|b| b.too_wide) {
        let mid = (b.a + b.b) * 0.5;
        // A slow pulse so it reads as a prompt, not a fault.
        let a = 0.75 + 0.25 * (painter.ctx().input(|i| i.time) as f32 * 4.0).sin();
        field_label(painter, to_screen(Vec2::new(mid.x, mid.y - 0.1)), "Bring your thumbs closer", 15.0, theme::GOLD.gamma_multiply(a));
    }
}

/// Label helper for in-field text (well names, warnings) with a shadow.
pub fn field_label(painter: &egui::Painter, at: Vec2, text: &str, size: f32, color: Color32) {
    shadow_text(painter, Pos2::new(at.x, at.y), Align2::CENTER_CENTER, text, theme::ui_bold(size), color);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::Insets;

    #[test]
    fn opponent_thumbnails_are_rotated_180_so_their_goal_is_at_the_top() {
        let vp = Viewport::new(Vec2::new(450.0, 900.0), 2.0, Insets::phone_default(), HUD_H);
        let l = HudLayout::new(&vp, 3);
        for card in &l.cards {
            let mf = HudLayout::mini_field(*card);
            // A ball just above the opponent's goal line (field y ~ 0) is drawn near the top.
            let near_goal = mini_map(mf, Vec2::new(0.5, 0.05));
            assert!(near_goal.y < mf.min.y + 0.1 * mf.height(), "{near_goal:?} in {mf:?}");
            // A ball at the far end (their top edge) is drawn near the bottom.
            let far = mini_map(mf, Vec2::new(0.5, 1.95));
            assert!(far.y > mf.max.y - 0.1 * mf.height(), "{far:?} in {mf:?}");
            // The goal line spans the top edge; the whole field maps into the rect.
            assert!((mini_map(mf, Vec2::new(0.0, 0.0)).y - mf.min.y).abs() < 1e-4);
            assert!((mini_map(mf, Vec2::new(1.0, 2.0)).y - mf.max.y).abs() < 1e-4);
            // x is mirrored too: a full 180 degree turn, not just a vertical flip.
            assert!((mini_map(mf, Vec2::new(0.0, 0.0)).x - mf.max.x).abs() < 1e-4);
            assert!((mini_map(mf, Vec2::new(1.0, 2.0)).x - mf.min.x).abs() < 1e-4);
        }
    }

    #[test]
    fn cards_fit_inside_the_hud_without_overlap() {
        let vp = Viewport::new(Vec2::new(450.0, 900.0), 2.0, Insets::phone_default(), HUD_H);
        for n in 1..=7 {
            let l = HudLayout::new(&vp, n);
            assert_eq!(l.cards.len(), n);
            for (i, c) in l.cards.iter().enumerate() {
                assert!(c.min.x >= 0.0 && c.max.x <= 450.0, "n={n} card {i} off screen: {c:?}");
                assert!(c.min.y >= vp.hud.min.y && c.max.y <= vp.field.min.y + 0.5, "n={n} card {i} outside hud: {c:?}");
                for d in &l.cards[i + 1..] {
                    let overlap = c.min.x < d.max.x && d.min.x < c.max.x && c.min.y < d.max.y && d.min.y < c.max.y;
                    assert!(!overlap, "n={n}: {c:?} overlaps {d:?}");
                }
                let mf = HudLayout::mini_field(*c);
                assert!((mf.height() - 2.0 * mf.width()).abs() < 1e-3);
            }
        }
    }

    /// The colour text on a card: a two-colour player's text (the score, WATCHING) is
    /// every mix of their two colours, and each end is held above the brightness floor,
    /// so even the dullest allowed pair stays legible on the card's near-black panel.
    #[test]
    fn two_colour_card_text_stays_legible_on_the_card() {
        fn lin(c: u8) -> f32 {
            let c = c as f32 / 255.0;
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        }
        let y = |c: Color32| 0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b());
        // The card's panel is (0.012, 0.015, 0.04) in linear light over a darker field.
        let panel = 0.2126 * 0.012 + 0.7152 * 0.015 + 0.0722 * 0.04;
        let ratio = |c: Color32| (y(c) + 0.05) / (panel + 0.05);
        let pal: Vec<Style> = (0..8).map(Style::palette).collect();
        // The dullest colours a client may send: pulled to the floor.
        let floor = [Style::solid([0, 0, 0]).clamped(), Style::two([10, 10, 80], [80, 10, 10]).clamped(), Style::two([0, 90, 0], [0, 0, 120]).clamped()];
        let mut worst = f32::MAX;
        let mut worst_palette = f32::MAX;
        for a in pal.iter().chain(&floor) {
            for b in pal.iter().chain(&floor) {
                let st = Style::two(a.a, b.b);
                for t in [0.0, 0.25, 0.5, 0.75, 1.0] {
                    worst = worst.min(ratio(st.at(t).to_egui()));
                }
                worst = worst.min(ratio(st.text_egui()));
                if pal.contains(a) && pal.contains(b) {
                    worst_palette = worst_palette.min(ratio(st.at(0.5).to_egui()));
                }
            }
        }
        // Any allowed pair, mixed anywhere between: at least 4:1 (the floor itself; the 16 pt
        // score is large text, 3:1). The palette colours, and their mixes, clear 4.5:1.
        assert!(worst >= 4.0, "worst contrast of tab text on the card is {worst:.2}:1");
        assert!(worst_palette >= 4.5, "worst palette mix {worst_palette:.2}:1");
    }
}
