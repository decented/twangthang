//! Custom-painted egui widgets in the neon style. Screens lay widgets out
//! with explicit rects (so the GPU layer can put glows behind them).

use super::theme;
use crate::platform::Rect;
use crate::render::color::{Style, StyleColors};
use crate::render::{Canvas, Rgba};
use egui::{Align2, Color32, CornerRadius, FontId, Pos2, Sense, Stroke, StrokeKind};
use twang_core::Vec2;

/// Test-only record of "this text was drawn inside that box", so a layout test
/// can assert that no label spills out of its button.
#[cfg(test)]
pub(crate) mod audit {
    use std::cell::RefCell;
    thread_local! {
        pub static BOXED: RefCell<Vec<(String, egui::Rect, egui::Rect)>> = const { RefCell::new(Vec::new()) };
    }
    pub fn take() -> Vec<(String, egui::Rect, egui::Rect)> {
        BOXED.with(|b| std::mem::take(&mut *b.borrow_mut()))
    }
}

/// Note that `text` (a label) was drawn covering `text_rect` inside `boxed`
/// (tests check it never spills out; free in release builds).
#[inline]
pub fn contained(label: &str, boxed: egui::Rect, text_rect: egui::Rect) {
    #[cfg(test)]
    audit::BOXED.with(|b| b.borrow_mut().push((label.to_string(), boxed, text_rect)));
    #[cfg(not(test))]
    let _ = (label, boxed, text_rect);
}

/// A full-screen interactive area for a screen's widgets.
pub fn screen_area(ctx: &egui::Context, id: &str, add: impl FnOnce(&mut egui::Ui)) {
    let rect = ctx.content_rect();
    egui::Area::new(egui::Id::new(id))
        .fixed_pos(Pos2::ZERO)
        .order(egui::Order::Middle)
        .interactable(true)
        .show(ctx, |ui| {
            ui.set_min_size(rect.size());
            add(ui);
        });
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ButtonStyle {
    /// Filled with the accent colour.
    Primary(Color32),
    /// Dark glass with a coloured edge.
    Secondary(Color32),
    /// Quiet, text only with a faint edge.
    Ghost,
}

/// Paint text with a soft dark shadow (readable over glows).
pub fn shadow_text(painter: &egui::Painter, pos: Pos2, anchor: Align2, text: &str, font: FontId, color: Color32) -> egui::Rect {
    let shadow = Color32::from_rgba_premultiplied(0, 0, 0, 150);
    for (dx, dy) in [(0.0, 1.5), (1.0, 1.0), (-1.0, 1.0)] {
        painter.text(pos + egui::vec2(dx, dy), anchor, text, font.clone(), shadow);
    }
    painter.text(pos, anchor, text, font, color)
}

/// Width of `text` set with letter `spacing` (as [`spaced_text`] lays it out).
pub fn spaced_width(painter: &egui::Painter, text: &str, font: &FontId, spacing: f32) -> f32 {
    let n = text.chars().count();
    let glyphs: f32 = text.chars().map(|c| painter.layout_no_wrap(c.to_string(), font.clone(), Color32::WHITE).size().x).sum();
    glyphs + spacing * n.saturating_sub(1) as f32
}

/// Text with letter spacing (egui has none): lays out per glyph, centred on
/// `center`. Never wider than the screen less a 12 pt margin each side: it
/// tightens its spacing, then its size (to 60 %), to fit. Returns the rect it
/// covers.
pub fn spaced_text(painter: &egui::Painter, center: Pos2, text: &str, font: FontId, color: Color32, spacing: f32) -> egui::Rect {
    let max_w = painter.ctx().content_rect().width() - 24.0;
    let family = font.family.clone();
    spaced_fit(painter, center, text, move |s| FontId::new(s, family.clone()), font.size, font.size * 0.6, spacing, color, max_w.max(60.0))
}

/// [`spaced_text`] with no fitting at all.
fn spaced_raw(painter: &egui::Painter, center: Pos2, text: &str, font: FontId, color: Color32, spacing: f32) -> egui::Rect {
    let glyphs: Vec<(String, f32)> = text
        .chars()
        .map(|c| {
            let s = c.to_string();
            let w = painter.layout_no_wrap(s.clone(), font.clone(), color).size().x;
            (s, w)
        })
        .collect();
    let total: f32 = glyphs.iter().map(|(_, w)| w).sum::<f32>() + spacing * (glyphs.len().saturating_sub(1)) as f32;
    let mut x = center.x - total * 0.5;
    for (s, w) in glyphs {
        painter.text(Pos2::new(x, center.y), Align2::LEFT_CENTER, s, font.clone(), color);
        x += w + spacing;
    }
    egui::Rect::from_center_size(center, egui::vec2(total, font.size * 1.2))
}

/// Phones this narrow (or narrower) get the tighter layouts: a 360 dp phone
/// (the reference phone at 480 dpi) is narrow, a 412 dp phone is not.
pub const NARROW_BELOW: f32 = 400.0;

/// Is a screen `width` points wide a narrow phone?
pub fn narrow(width: f32) -> bool {
    width < NARROW_BELOW
}

/// `text`, cut with "…" to fit `max_w` (the last resort when shrinking or
/// choosing a shorter wording is not enough).
pub fn fit_text(p: &egui::Painter, text: &str, font: FontId, max_w: f32) -> String {
    if p.layout_no_wrap(text.to_string(), font.clone(), Color32::WHITE).size().x <= max_w {
        return text.to_string();
    }
    let mut s: Vec<char> = text.chars().collect();
    while !s.is_empty() {
        s.pop();
        let t: String = s.iter().collect::<String>() + "…";
        if p.layout_no_wrap(t.clone(), font.clone(), Color32::WHITE).size().x <= max_w {
            return t;
        }
    }
    "…".into()
}

/// The largest font size from `size` down to `min` (in half-point steps) at
/// which `text` fits `max_w` on one line, as a font built by `font`. If even
/// `min` is too wide it is returned anyway: cut the text with [`fit_text`].
pub fn fit_size(p: &egui::Painter, text: &str, font: impl Fn(f32) -> FontId, size: f32, min: f32, max_w: f32) -> f32 {
    let mut s = size;
    while s > min && p.layout_no_wrap(text.to_string(), font(s), Color32::WHITE).size().x > max_w {
        s -= 0.5;
    }
    s.max(min.min(size))
}

/// [`fit_size`], then cut with "…" if it still does not fit: the font and the
/// text to draw.
pub fn fit_line(p: &egui::Painter, text: &str, font: impl Fn(f32) -> FontId, size: f32, min: f32, max_w: f32) -> (FontId, String) {
    let f = font(fit_size(p, text, &font, size, min, max_w));
    let t = fit_text(p, text, f.clone(), max_w);
    (f, t)
}

/// The first of `choices` (longest wording first) that fits `max_w`, else the
/// last one cut to fit.
pub fn fit_choice(p: &egui::Painter, choices: &[&str], font: FontId, max_w: f32) -> String {
    for c in choices {
        if p.layout_no_wrap((*c).to_string(), font.clone(), Color32::WHITE).size().x <= max_w {
            return (*c).to_string();
        }
    }
    fit_text(p, choices.last().copied().unwrap_or(""), font, max_w)
}

/// `choices` (longest first) as left-centred text at `pos`: the first that fits
/// `max_w`, else the last cut with "…". Returns the rect it covers.
pub fn text_choice(p: &egui::Painter, pos: Pos2, choices: &[&str], font: FontId, color: Color32, max_w: f32) -> egui::Rect {
    let t = fit_choice(p, choices, font.clone(), max_w);
    p.text(pos, Align2::LEFT_CENTER, t, font, color)
}

/// Letter-spaced text that always fits `max_w`: the size and then the spacing
/// come down (to `min` points and a quarter of `spacing`) before the text is
/// cut. Returns the rect it covers.
#[allow(clippy::too_many_arguments)]
pub fn spaced_fit(p: &egui::Painter, center: Pos2, text: &str, font: impl Fn(f32) -> FontId, size: f32, min: f32, spacing: f32, color: Color32, max_w: f32) -> egui::Rect {
    let mut sz = size;
    let mut sp = spacing;
    while spaced_width(p, text, &font(sz), sp) > max_w {
        if sp > spacing * 0.25 {
            sp = (sp - 0.2).max(spacing * 0.25);
        } else if sz > min {
            sz -= 0.5;
        } else {
            break;
        }
    }
    let f = font(sz);
    let mut shown = text.to_string();
    if spaced_width(p, &shown, &f, sp) > max_w {
        // Last resort: cut it, counting the letter spacing.
        let mut chars: Vec<char> = text.chars().collect();
        while !chars.is_empty() {
            chars.pop();
            shown = chars.iter().collect::<String>() + "…";
            if spaced_width(p, &shown, &f, sp) <= max_w {
                break;
            }
        }
    }
    spaced_raw(p, center, &shown, f, color, sp)
}

/// A header title between the Back button and whatever sits on the right:
/// centred on the screen if it fits there, else centred in the space between
/// `left` and `right` (x edges, points), shrunk (down to 70 % of `size`) to fit.
/// Returns the rect it covers.
#[allow(clippy::too_many_arguments)]
pub fn header_title(p: &egui::Painter, screen_w: f32, y: f32, text: &str, size: f32, spacing: f32, left: f32, right: f32) -> egui::Rect {
    let gap = 8.0;
    let (lo, hi) = (left + gap, right - gap);
    let span = (hi - lo).max(40.0);
    let font = theme::title;
    let mut sz = size;
    let mut sp = spacing;
    while spaced_width(p, text, &font(sz), sp) > span && sz > size * 0.7 {
        sz -= 0.5;
        sp = spacing * sz / size;
    }
    let w = spaced_width(p, text, &font(sz), sp);
    let mut cx = screen_w * 0.5;
    if cx - w * 0.5 < lo || cx + w * 0.5 > hi {
        cx = (lo + hi) * 0.5;
    }
    spaced_fit(p, Pos2::new(cx, y), text, font, sz, sz * 0.8, sp, theme::TEXT, span)
}

/// The badge on a mode on trial. The word is set here only.
pub const TRIAL_BADGE: &str = "EXPERIMENTAL";

/// The badge's text and pill size, set a little smaller where `max_w` is tight.
fn trial_badge_layout(p: &egui::Painter, max_w: f32) -> (std::sync::Arc<egui::Galley>, egui::Vec2) {
    let size = fit_size(p, TRIAL_BADGE, theme::ui_bold, 10.5, 8.5, max_w - 12.0);
    let text = p.layout_no_wrap(TRIAL_BADGE.to_string(), theme::ui_bold(size), theme::GOLD);
    let pill = text.size() + egui::vec2(12.0, 5.0);
    (text, pill)
}

/// Size of the [`trial_badge`] pill.
pub fn trial_badge_size(p: &egui::Painter, max_w: f32) -> egui::Vec2 {
    trial_badge_layout(p, max_w).1
}

/// [`TRIAL_BADGE`] in a small pill centred on `center`. Returns the pill's rect.
pub fn trial_badge(p: &egui::Painter, center: Pos2, max_w: f32) -> egui::Rect {
    let (text, size) = trial_badge_layout(p, max_w);
    let r = egui::Rect::from_center_size(center, size);
    p.rect(r, CornerRadius::same((r.height() * 0.5) as u8), theme::GOLD.gamma_multiply(0.12), Stroke::new(1.0_f32, theme::GOLD.gamma_multiply(0.75)), StrokeKind::Inside);
    let at = r.center() - text.size() * 0.5;
    contained(TRIAL_BADGE, r, egui::Rect::from_min_size(at, text.size()));
    p.galley(at, text, theme::GOLD);
    r
}

/// A big custom button. Returns the response (check `.clicked()`).
pub fn neon_button(ui: &mut egui::Ui, rect: egui::Rect, id: &str, label: &str, sub: Option<&str>, style: ButtonStyle, enabled: bool) -> egui::Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let resp = ui.interact(rect, ui.id().with(id), sense);
    let hot = enabled && (resp.hovered() || resp.is_pointer_button_down_on());
    let pressed = resp.is_pointer_button_down_on();
    let r = if pressed { rect.shrink(1.5) } else { rect };
    let p = ui.painter();
    let radius = CornerRadius::same(14);
    let (fill, edge, text) = match style {
        ButtonStyle::Primary(c) => {
            let f = if hot { c } else { c.gamma_multiply(0.92) };
            (f, Color32::from_white_alpha(if hot { 140 } else { 70 }), Color32::from_rgb(6, 10, 24))
        }
        ButtonStyle::Secondary(c) => (
            Color32::from_rgba_premultiplied(10, 13, 32, if hot { 235 } else { 215 }),
            if hot { c } else { c.gamma_multiply(0.7) },
            theme::TEXT,
        ),
        ButtonStyle::Ghost => (Color32::from_rgba_premultiplied(8, 10, 24, 150), theme::PANEL_EDGE, theme::TEXT_DIM),
    };
    let (fill, edge, text) = if enabled { (fill, edge, text) } else { (fill.gamma_multiply(0.5), edge.gamma_multiply(0.5), theme::TEXT_FAINT) };
    p.rect(r, radius, fill, Stroke::new(1.5_f32, edge), StrokeKind::Inside);
    // Top sheen.
    let sheen = egui::Rect::from_min_max(r.min + egui::vec2(3.0, 2.0), egui::pos2(r.max.x - 3.0, r.min.y + r.height() * 0.45));
    p.rect_filled(sheen, CornerRadius { nw: 12, ne: 12, sw: 4, se: 4 }, Color32::from_white_alpha(if matches!(style, ButtonStyle::Primary(_)) { 26 } else { 8 }));
    let size = (r.height() * 0.36).clamp(15.0, 22.0);
    let max_w = rect.width() - 20.0;
    let upper = label.to_uppercase();
    let text_rect = match sub {
        Some(s) => {
            let c = r.center();
            let tr = spaced_fit(p, Pos2::new(c.x, c.y - size * 0.42), &upper, theme::ui_bold, size, 11.0, 1.6, text, max_w);
            let (sf, st) = fit_line(p, s, theme::body, size * 0.62, 9.0, max_w);
            let sr = p.text(Pos2::new(c.x, c.y + size * 0.72), Align2::CENTER_CENTER, st, sf, if matches!(style, ButtonStyle::Primary(_)) { text.gamma_multiply(0.8) } else { theme::TEXT_DIM });
            tr.union(sr)
        }
        None => spaced_fit(p, r.center(), &upper, theme::ui_bold, size, 11.0, 1.6, text, max_w),
    };
    // A scrolling button can extend behind a fixed footer. Audit only what
    // its painter actually shows, so hidden rows do not overlap footer text.
    #[cfg(test)]
    {
        let clip = p.clip_rect();
        if rect.intersects(clip) && text_rect.intersects(clip) {
            contained(label, rect.intersect(clip), text_rect.intersect(clip));
        }
    }
    #[cfg(not(test))]
    let _ = text_rect;
    resp
}

/// A rectangle filled left to right from `a` to `b` (a plain fill when they match).
pub fn gradient_rect(p: &egui::Painter, r: egui::Rect, a: Color32, b: Color32) {
    if a == b {
        p.rect_filled(r, 0.0, a);
        return;
    }
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(r.left_top(), a);
    mesh.colored_vertex(r.right_top(), b);
    mesh.colored_vertex(r.right_bottom(), b);
    mesh.colored_vertex(r.left_bottom(), a);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    p.add(egui::Shape::mesh(mesh));
}

/// A strip in a player's style: A at the left end, B at the right, with the ends rounded.
pub fn style_strip(p: &egui::Painter, r: egui::Rect, style: &Style) {
    if style.is_solid() {
        p.rect_filled(r, r.height() * 0.5, style.a_egui());
        return;
    }
    // Round the two ends with discs of their own colour, and run the gradient between.
    let h = r.height();
    let rad = h * 0.5;
    p.circle_filled(Pos2::new(r.left() + rad, r.center().y), rad, style.a_egui());
    p.circle_filled(Pos2::new(r.right() - rad, r.center().y), rad, style.b_egui());
    gradient_rect(p, egui::Rect::from_min_max(Pos2::new(r.left() + rad, r.top()), Pos2::new(r.right() - rad, r.bottom())), style.a_egui(), style.b_egui());
}

/// A disc in a player's style (A at its left edge, B at its right): a lobby chip, a results dot.
pub fn style_disc(p: &egui::Painter, c: Pos2, radius: f32, style: &Style) {
    if style.is_solid() {
        p.circle_filled(c, radius, style.a_egui());
        return;
    }
    const SIDES: usize = 36;
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(c, style.mid_egui());
    for i in 0..SIDES {
        let ang = std::f32::consts::TAU * i as f32 / SIDES as f32;
        let pt = c + egui::vec2(ang.cos(), ang.sin()) * radius;
        let t = ((pt.x - c.x) / radius * 0.5 + 0.5).clamp(0.0, 1.0);
        mesh.colored_vertex(pt, lerp_color(style.a_egui(), style.b_egui(), t));
    }
    for i in 0..SIDES {
        mesh.add_triangle(0, 1 + i as u32, 1 + ((i + 1) % SIDES) as u32);
    }
    p.add(egui::Shape::mesh(mesh));
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t + 0.5) as u8;
    Color32::from_rgba_unmultiplied(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()), l(a.a(), b.a()))
}

/// The "Custom" swatch: a small hue wheel.
pub fn hue_wheel_dot(p: &egui::Painter, c: Pos2, radius: f32) {
    const SIDES: usize = 36;
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(c, Color32::from_gray(235));
    for i in 0..SIDES {
        let h = 360.0 * i as f32 / SIDES as f32;
        let ang = h.to_radians();
        let [r, g, b] = crate::ui::colour_picker::Hsv { h, s: 1.0, v: 0.22 }.rgb();
        mesh.colored_vertex(c + egui::vec2(ang.cos(), ang.sin()) * radius, Color32::from_rgb(r, g, b));
    }
    for i in 0..SIDES {
        mesh.add_triangle(0, 1 + i as u32, 1 + ((i + 1) % SIDES) as u32);
    }
    p.add(egui::Shape::mesh(mesh));
}

/// An outline round a disc in a player's style: the arc from the top runs A on the left
/// to B on the right.
pub fn style_ring(p: &egui::Painter, c: Pos2, radius: f32, width: f32, style: &Style, alpha: f32) {
    if style.is_solid() {
        p.circle_stroke(c, radius, Stroke::new(width, style.a_egui().gamma_multiply(alpha)));
        return;
    }
    const SIDES: usize = 36;
    for i in 0..SIDES {
        let (a0, a1) = (std::f32::consts::TAU * i as f32 / SIDES as f32, std::f32::consts::TAU * (i + 1) as f32 / SIDES as f32);
        let mid = (a0 + a1) * 0.5;
        let t = (mid.cos() * 0.5 + 0.5).clamp(0.0, 1.0);
        let pts = [c + egui::vec2(a0.cos(), a0.sin()) * radius, c + egui::vec2(a1.cos(), a1.sin()) * radius];
        p.line_segment(pts, Stroke::new(width, lerp_color(style.a_egui(), style.b_egui(), t).gamma_multiply(alpha)));
    }
}

/// Glow under a button (GPU layer), matching [`neon_button`]'s rect.
pub fn button_glow(canvas: &mut Canvas, rect: Rect, color: Rgba, strength: f32) {
    let c = rect.center();
    let half = rect.size() * 0.5;
    canvas.soft_rect(c, half + Vec2::splat(6.0), 18.0, 16.0, color.intensity(0.35 * strength).alpha(1.0), 1.0);
}

/// Convert a platform rect to egui.
pub fn er(r: Rect) -> egui::Rect {
    r.to_egui()
}

/// Rect from centre and size.
pub fn rect_cs(center: Vec2, size: Vec2) -> Rect {
    Rect { min: center - size * 0.5, max: center + size * 0.5 }
}

/// Room a screen's bottom action bar normally takes above the safe area: the
/// biggest bar button (64 pt) sits 66 pt up, so its top is 98 pt from the edge.
pub const ACTION_BAR_H: f32 = 100.0;
/// Space between a toast and the bar below it.
pub const TOAST_GAP: f32 = 12.0;
/// Where [`toast_above`] leaves the toast's rect for a test or a screenshot.
pub const TOAST_RECT_ID: &str = "toast-rect";

/// The top of the default bottom action bar, inside the safe area.
pub fn default_bar_top(vp: &crate::platform::Viewport) -> f32 {
    vp.screen.y - vp.insets.bottom - ACTION_BAR_H
}

/// Where a toast of `size` goes: centred, its bottom edge `TOAST_GAP` above
/// `bar_top` (the top of the screen's bottom action bar), never above the
/// top safe area.
pub fn toast_rect(vp: &crate::platform::Viewport, bar_top: f32, size: egui::Vec2) -> egui::Rect {
    let bottom = (bar_top - TOAST_GAP).max(vp.insets.top + size.y);
    egui::Rect::from_min_size(Pos2::new((vp.screen.x - size.x) * 0.5, bottom - size.y), size)
}

/// A pill toast above the bottom action bar (fades out over its last 0.3 s).
pub fn toast(ctx: &egui::Context, vp: &crate::platform::Viewport, msg: &str, left: f32) -> egui::Rect {
    toast_above(ctx, vp, default_bar_top(vp), msg, left)
}

/// The layer toasts are painted on (painted only: no Area).
pub fn toast_layer() -> egui::LayerId {
    egui::LayerId::new(egui::Order::Foreground, egui::Id::new("toast"))
}

/// A pill toast whose bottom edge sits above `bar_top`: the top of whatever
/// action bar this screen has along the bottom (its START / Join / Sign in
/// buttons), so the toast never covers a button.
pub fn toast_above(ctx: &egui::Context, vp: &crate::platform::Viewport, bar_top: f32, msg: &str, left: f32) -> egui::Rect {
    let a = (left.min(0.3) / 0.3).clamp(0.0, 1.0);
    let p = ctx.layer_painter(toast_layer());
    let max_w = vp.screen.x - 48.0;
    let galley = p.layout(msg.to_string(), theme::ui_medium(14.0), theme::TEXT.gamma_multiply(a), max_w - 32.0);
    let r = toast_rect(vp, bar_top, galley.size() + egui::vec2(32.0, 18.0));
    p.rect(r, 18.0, theme::PANEL.gamma_multiply(a), Stroke::new(1.0_f32, theme::ACCENT.gamma_multiply(0.6 * a)), StrokeKind::Inside);
    p.galley(r.center() - galley.size() * 0.5, galley, theme::TEXT);
    ctx.data_mut(|d| d.insert_temp(egui::Id::new(TOAST_RECT_ID), r));
    r
}

/// "Join invite ABCDEF?" over whatever screen is showing: a dimmed scrim that
/// takes every tap, a card, Join and Not now. `Some(true)` = join,
/// `Some(false)` = not now. Never acts by itself. `note` is an extra line
/// under the question ("You'll leave this game.").
pub fn link_prompt(ctx: &egui::Context, screen: Vec2, code: &str, note: Option<&str>) -> Option<bool> {
    invite_question(ctx, screen, &format!("Join invite {code}?"), note)
}

pub fn invite_question(ctx: &egui::Context, screen: Vec2, question: &str, note: Option<&str>) -> Option<bool> {
    let full = egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(screen.x, screen.y));
    let mut answer = None;
    egui::Area::new(egui::Id::new("link-prompt")).fixed_pos(Pos2::ZERO).order(egui::Order::Foreground).interactable(true).show(ctx, |ui| {
        ui.set_min_size(full.size());
        // The scrim: nothing underneath can be tapped.
        ui.allocate_rect(full, Sense::click_and_drag());
        let p = ui.painter().clone();
        p.rect_filled(full, 0.0, Color32::from_rgba_premultiplied(2, 3, 10, 200));
        let cw = (screen.x - 48.0).min(360.0);
        let extra = if note.is_some() { 24.0 } else { 0.0 };
        let card = egui::Rect::from_center_size(Pos2::new(screen.x * 0.5, screen.y * 0.42), egui::vec2(cw, 214.0 + extra));
        p.rect(card, 18.0, Color32::from_rgba_premultiplied(14, 18, 44, 250), Stroke::new(1.5_f32, theme::ACCENT.gamma_multiply(0.85)), StrokeKind::Inside);
        spaced_text(&p, Pos2::new(card.center().x, card.min.y + 36.0), "INVITE", theme::title(22.0), theme::TEXT, 3.0);
        let question = fit_text(&p, question, theme::ui_bold(18.0), cw - 28.0);
        p.text(Pos2::new(card.center().x, card.min.y + 74.0), Align2::CENTER_CENTER, question, theme::ui_bold(18.0), theme::TEXT);
        if let Some(note) = note {
            p.text(Pos2::new(card.center().x, card.min.y + 100.0), Align2::CENTER_CENTER, note, theme::ui_medium(14.0), theme::TEXT_DIM);
        }
        let join = egui::Rect::from_center_size(Pos2::new(card.center().x, card.min.y + 126.0 + extra), egui::vec2(cw - 40.0, 48.0));
        let later = egui::Rect::from_center_size(Pos2::new(card.center().x, card.min.y + 182.0 + extra), egui::vec2(cw - 40.0, 38.0));
        if neon_button(ui, join, "link-join", "Join", None, ButtonStyle::Primary(theme::ACCENT), true).clicked() {
            answer = Some(true);
        }
        if neon_button(ui, later, "link-later", "Not now", None, ButtonStyle::Ghost, true).clicked() {
            answer = Some(false);
        }
    });
    answer
}

/// "Alex invited you — Join?" card with Join and dismiss. `Some(true)` =
/// join, `Some(false)` = dismiss.
pub fn invite_banner(ui: &mut egui::Ui, r: egui::Rect, name: &str, sub: &str) -> Option<bool> {
    invite_banner_action(ui, r, name, sub, "Join")
}

pub fn invite_banner_action(ui: &mut egui::Ui, r: egui::Rect, name: &str, sub: &str, action: &str) -> Option<bool> {
    let p = ui.painter().clone();
    p.rect(r, 16.0, Color32::from_rgba_premultiplied(14, 18, 44, 245), Stroke::new(1.5_f32, theme::ACCENT.gamma_multiply(0.85)), StrokeKind::Inside);
    let orb = Pos2::new(r.min.x + 28.0, r.center().y);
    p.circle_filled(orb, 15.0, theme::ACCENT.gamma_multiply(0.25));
    p.circle_stroke(orb, 15.0, Stroke::new(1.5_f32, theme::ACCENT));
    let initial: String = name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
    p.text(orb, Align2::CENTER_CENTER, initial, theme::ui_bold(15.0), theme::TEXT);
    let join = egui::Rect::from_min_size(Pos2::new(r.max.x - 128.0, r.center().y - 19.0), egui::vec2(78.0, 38.0));
    let close = egui::Rect::from_center_size(Pos2::new(r.max.x - 26.0, r.center().y), egui::vec2(34.0, 34.0));
    let text_w = join.min.x - (orb.x + 24.0) - 8.0;
    // One line each: a long name (a bare key) is cut with "…" so the line never
    // wraps up over the card's top edge (seen on the reference phone).
    let suffix = " invited you";
    let suffix_w = p.layout_no_wrap(suffix.to_string(), theme::ui_bold(15.0), theme::TEXT).size().x;
    let title = fit_text(&p, name, theme::ui_bold(15.0), (text_w - suffix_w).max(30.0)) + suffix;
    p.text(Pos2::new(orb.x + 24.0, r.center().y - 3.0), Align2::LEFT_BOTTOM, title, theme::ui_bold(15.0), theme::TEXT);
    let sub_line = fit_text(&p, &format!("Join? · {sub}"), theme::body(12.5), text_w);
    p.text(Pos2::new(orb.x + 24.0, r.center().y + 2.0), Align2::LEFT_TOP, sub_line, theme::body(12.5), theme::TEXT_DIM);
    let mut out = None;
    if neon_button(ui, join, "invite-join", action, None, ButtonStyle::Primary(theme::ACCENT), true).clicked() {
        out = Some(true);
    }
    let resp = ui.interact(close, ui.id().with("invite-x"), Sense::click());
    let c = if resp.hovered() { theme::TEXT } else { theme::TEXT_FAINT };
    let k = 6.0;
    p.line_segment([close.center() + egui::vec2(-k, -k), close.center() + egui::vec2(k, k)], Stroke::new(2.0_f32, c));
    p.line_segment([close.center() + egui::vec2(-k, k), close.center() + egui::vec2(k, -k)], Stroke::new(2.0_f32, c));
    if resp.clicked() {
        out = Some(false);
    }
    out
}

/// A QR code for `data`, dark modules on a light tile (what phone cameras
/// read best), fitted into `r`. Returns false if `data` can't be encoded.
pub fn qr(p: &egui::Painter, r: egui::Rect, data: &str) -> bool {
    let Ok(code) = qrcode::QrCode::with_error_correction_level(data.as_bytes(), qrcode::EcLevel::L) else { return false };
    let n = code.width();
    let colors = code.to_colors();
    let quiet = 2.0;
    let side = r.width().min(r.height());
    let module = (side / (n as f32 + quiet * 2.0)).floor().max(1.0);
    let used = module * (n as f32 + quiet * 2.0);
    let origin = r.center() - egui::vec2(used, used) * 0.5;
    p.rect_filled(egui::Rect::from_min_size(origin, egui::vec2(used, used)), 8.0, Color32::from_rgb(0xF2, 0xF4, 0xFF));
    let dark = Color32::from_rgb(0x07, 0x08, 0x18);
    for y in 0..n {
        let mut x = 0;
        while x < n {
            if colors[y * n + x] == qrcode::Color::Dark {
                let start = x;
                while x < n && colors[y * n + x] == qrcode::Color::Dark {
                    x += 1;
                }
                let min = origin + egui::vec2((start as f32 + quiet) * module, (y as f32 + quiet) * module);
                p.rect_filled(egui::Rect::from_min_size(min, egui::vec2((x - start) as f32 * module, module)), 0.0, dark);
            } else {
                x += 1;
            }
        }
    }
    true
}

/// Where a switch sits. `Indeterminate` is for a setting that could not be
/// confirmed: it is neither on nor off, and is never drawn as either.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchState {
    Off,
    On,
    Indeterminate,
}

impl SwitchState {
    pub fn from_on(on: bool) -> SwitchState {
        if on { SwitchState::On } else { SwitchState::Off }
    }
}

/// How a switch is painted: the track, its outline, which side the thumb sits
/// on (-1 left, 0 centre, 1 right) and the thumb. Pure, so tests can check
/// what a state looks like without a frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SwitchLook {
    pub fill: Color32,
    pub edge: Color32,
    pub thumb_side: f32,
    pub thumb: Color32,
}

pub fn switch_look(state: SwitchState, enabled: bool, color: Color32) -> SwitchLook {
    let k = if enabled { 1.0 } else { 0.45 };
    let dark = Color32::from_rgba_premultiplied(20, 24, 50, 255);
    match state {
        SwitchState::On => SwitchLook { fill: color.gamma_multiply(0.85 * k), edge: color.gamma_multiply(k), thumb_side: 1.0, thumb: Color32::from_rgb(6, 10, 24) },
        SwitchState::Off => SwitchLook { fill: dark, edge: theme::PANEL_EDGE.gamma_multiply(k), thumb_side: -1.0, thumb: theme::TEXT_DIM.gamma_multiply(k) },
        // Dim track, red outline, thumb in the middle: not on, not off.
        SwitchState::Indeterminate => SwitchLook { fill: dark, edge: theme::DANGER.gamma_multiply(k), thumb_side: 0.0, thumb: theme::TEXT_DIM.gamma_multiply(k) },
    }
}

/// A switch. Returns the response (`clicked()` toggles).
pub fn switch(ui: &mut egui::Ui, r: egui::Rect, id: &str, on: bool, enabled: bool, color: Color32) -> egui::Response {
    switch3(ui, r, id, SwitchState::from_on(on), enabled, color)
}

/// A switch with an indeterminate position. Returns the response.
pub fn switch3(ui: &mut egui::Ui, r: egui::Rect, id: &str, state: SwitchState, enabled: bool, color: Color32) -> egui::Response {
    let resp = ui.interact(r, ui.id().with(id), if enabled { Sense::click() } else { Sense::hover() });
    let p = ui.painter();
    let track = egui::Rect::from_center_size(r.center(), egui::vec2(48.0, 28.0));
    let look = switch_look(state, enabled, color);
    p.rect(track, 14.0, look.fill, Stroke::new(1.2_f32, look.edge), StrokeKind::Inside);
    let knob = Pos2::new(track.center().x + look.thumb_side * (track.width() * 0.5 - 14.0), track.center().y);
    p.circle_filled(knob, 10.5, look.thumb);
    resp
}

/// The small "verified persona" mark: a check in a ring.
pub fn verified_mark(p: &egui::Painter, c: Pos2, r: f32) {
    p.circle_filled(c, r, theme::ACCENT);
    let s = Stroke::new((r * 0.28).max(1.4), Color32::from_rgb(6, 10, 24));
    p.line_segment([c + egui::vec2(-r * 0.45, r * 0.02), c + egui::vec2(-r * 0.1, r * 0.38)], s);
    p.line_segment([c + egui::vec2(-r * 0.1, r * 0.38), c + egui::vec2(r * 0.48, -r * 0.34)], s);
}

/// A rotating arc (busy indicator).
pub fn spinner(p: &egui::Painter, c: Pos2, r: f32, t: f32, color: Color32) {
    let n = 18;
    let start = t * 5.0;
    let pts: Vec<Pos2> = (0..=n).map(|i| {
        let a = start + i as f32 / n as f32 * 4.4;
        c + egui::vec2(a.cos() * r, a.sin() * r)
    }).collect();
    p.add(egui::Shape::line(pts, Stroke::new(2.4_f32, color)));
}

/// Signal bars for a round-trip time (4 bars: <40, <80, <150 ms, else 1).
pub fn rtt_bars(p: &egui::Painter, left_bottom: Pos2, rtt_ms: Option<u32>, color: Color32) {
    let lit = match rtt_ms {
        None => 0,
        Some(ms) if ms < 40 => 4,
        Some(ms) if ms < 80 => 3,
        Some(ms) if ms < 150 => 2,
        Some(_) => 1,
    };
    for i in 0..4 {
        let h = 4.0 + i as f32 * 3.0;
        let r = egui::Rect::from_min_max(left_bottom + egui::vec2(i as f32 * 5.0, -h), left_bottom + egui::vec2(i as f32 * 5.0 + 3.0, 0.0));
        p.rect_filled(r, 1.0, if i < lit { color } else { theme::PANEL_EDGE });
    }
}

/// Where the standard Back button sits (a little narrower on a narrow phone).
pub fn back_rect(vp: &crate::platform::Viewport) -> Rect {
    let w = if narrow(vp.screen.x) { 88.0 } else { 96.0 };
    Rect::from_min_size(Vec2::new(14.0, vp.insets.top + 6.0), Vec2::new(w, 38.0))
}

/// The standard "‹ Back" button at the top left. True when pressed.
pub fn back_button(ui: &mut egui::Ui, vp: &crate::platform::Viewport, label: &str) -> bool {
    let r = back_rect(vp);
    // System Back is not handled here: the engine routes it to `Screen::back`.
    neon_button(ui, r.to_egui(), "back", label, None, ButtonStyle::Ghost, true).clicked()
}

/// A small upper-case section label.
pub fn section(p: &egui::Painter, pos: Pos2, text: &str) {
    spaced_text_left(p, pos, text, theme::ui_bold(11.5), theme::TEXT_DIM, 1.4);
}

/// Left-anchored letter-spaced text.
pub fn spaced_text_left(painter: &egui::Painter, left_center: Pos2, text: &str, font: FontId, color: Color32, spacing: f32) {
    let mut x = left_center.x;
    for c in text.chars() {
        let s = c.to_string();
        let w = painter.layout_no_wrap(s.clone(), font.clone(), color).size().x;
        painter.text(Pos2::new(x, left_center.y), Align2::LEFT_CENTER, s, font.clone(), color);
        x += w + spacing;
    }
}

/// A panel card.
pub fn card(p: &egui::Painter, r: egui::Rect, edge: Color32) {
    p.rect(r, 16.0, Color32::from_rgba_premultiplied(9, 11, 28, 215), Stroke::new(1.0_f32, edge), StrokeKind::Inside);
}

/// Wrapped text, each line centred on `center_x`, top at `y`. Returns its height.
pub fn centered_text(p: &egui::Painter, center_x: f32, y: f32, text: &str, font: FontId, color: Color32, max_w: f32) -> f32 {
    let mut job = egui::text::LayoutJob::simple(text.to_string(), font, color, max_w);
    job.halign = egui::Align::Center;
    let g = p.layout_job(job);
    let h = g.size().y;
    p.galley(Pos2::new(center_x, y), g, color);
    h
}

/// An "×" drawn with strokes (the bundled fonts have no glyph for it).
pub fn cross(p: &egui::Painter, c: Pos2, k: f32, color: Color32) {
    let s = Stroke::new(2.0_f32, color);
    p.line_segment([c + egui::vec2(-k, -k), c + egui::vec2(k, k)], s);
    p.line_segment([c + egui::vec2(-k, k), c + egui::vec2(k, -k)], s);
}

/// A fixed region of the screen with a vertical scroll area inside.
pub fn scroll_region(ctx: &egui::Context, id: &str, rect: egui::Rect, add: impl FnOnce(&mut egui::Ui)) {
    // Every frame on top of its order: a screen's `screen_area` covers the
    // whole screen in the same order, a press on it (the header, its Back)
    // raises it, and egui keeps that order when both reappear, so without
    // this the region lost every touch for the rest of the process (the
    // 0.2.0 "Settings freezes" bug). Both wanting the top in one frame keeps
    // the region where it is: above.
    ctx.move_to_top(egui::LayerId::new(egui::Order::Middle, egui::Id::new(id)));
    egui::Area::new(egui::Id::new(id))
        .fixed_pos(rect.min)
        .order(egui::Order::Middle)
        .constrain(false)
        .show(ctx, |ui| {
            ui.set_min_size(rect.size());
            ui.set_max_size(rect.size());
            egui::ScrollArea::vertical().id_salt(id).auto_shrink([false, false]).max_height(rect.height()).show(ui, add);
        });
}

/// A Wi-Fi glyph (dot + three arcs), `c` = the dot.
pub fn wifi_icon(p: &egui::Painter, c: Pos2, color: Color32, t: f32) {
    p.circle_filled(c, 3.0, color);
    for k in 1..=3 {
        let r = 6.0 * k as f32;
        let a = 0.25 + 0.75 * ((t * 2.0 - k as f32 * 0.35).sin() * 0.5 + 0.5);
        let pts: Vec<Pos2> = (0..=12)
            .map(|i| {
                let ang = -std::f32::consts::FRAC_PI_2 + (i as f32 / 12.0 - 0.5) * 1.6;
                c + egui::vec2(ang.cos() * r, ang.sin() * r)
            })
            .collect();
        p.add(egui::Shape::line(pts, Stroke::new(2.2_f32, color.gamma_multiply(a))));
    }
}
