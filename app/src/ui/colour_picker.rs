//! The colour picker: a hue ring with a saturation/brightness square, a
//! "Two colours" toggle, End A / End B chips, and a live preview of the band and ball.
//!
//! Every colour it offers is inside the brightness floor (OKLCH lightness >= 0.62,
//! chroma >= 0.06): the square maps to lightness 0.62..0.95 and chroma from the floor
//! up to the sRGB edge, so there is no near-black and no grey to pick. It is an egui
//! overlay that covers its screen; Save returns the chosen [`Style`], Cancel (or
//! Back) returns nothing.

use super::theme;
use super::widgets::{self, ButtonStyle};
use crate::platform::Viewport;
use crate::render::color::{Style, StyleColors};
use egui::{Align2, Color32, Pos2, Stroke};
use twang_session::style::{clamp_rgb, from_oklch, max_chroma, oklch, MIN_CHROMA, MIN_LIGHTNESS};

/// The brightest lightness the square reaches (the bottom of it is the floor).
const L_TOP: f32 = 0.95;

/// One end's colour as the picker holds it: hue in degrees, then saturation and brightness
/// in 0..1 (saturation 0 is the chroma floor; brightness 0 is the lightness floor).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hsv {
    pub h: f32,
    pub s: f32,
    pub v: f32,
}

impl Hsv {
    /// The sRGB colour; always inside the floor.
    pub fn rgb(self) -> [u8; 3] {
        let l = MIN_LIGHTNESS + (L_TOP - MIN_LIGHTNESS) * self.v.clamp(0.0, 1.0);
        let room = (max_chroma(l, self.h) - MIN_CHROMA).max(0.0);
        clamp_rgb(from_oklch(l, MIN_CHROMA + self.s.clamp(0.0, 1.0) * room, self.h))
    }

    /// Where an existing colour sits on the ring and square.
    pub fn of(rgb: [u8; 3]) -> Hsv {
        let [l, c, h] = oklch(clamp_rgb(rgb));
        let v = ((l - MIN_LIGHTNESS) / (L_TOP - MIN_LIGHTNESS)).clamp(0.0, 1.0);
        let room = max_chroma(l.min(L_TOP), h) - MIN_CHROMA;
        let s = if room > 1e-4 { ((c - MIN_CHROMA) / room).clamp(0.0, 1.0) } else { 0.0 };
        Hsv { h, s, v }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Drag {
    Ring,
    Square,
}

/// What the player did with the picker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Save(Style),
    Cancel,
}

pub struct ColourPicker {
    two: bool,
    ends: [Hsv; 2],
    /// 0 = End A, 1 = End B: the one the wheel is editing.
    editing: usize,
    drag: Option<Drag>,
    t: f32,
}

/// Where everything sits, for a screen of this size.
#[derive(Clone, Copy, Debug)]
pub struct Geo {
    pub panel: egui::Rect,
    pub title: Pos2,
    pub preview: egui::Rect,
    pub toggle: egui::Rect,
    pub chips: [egui::Rect; 2],
    pub ring_c: Pos2,
    pub ring_out: f32,
    pub ring_in: f32,
    pub square: egui::Rect,
    pub save: egui::Rect,
    pub cancel: egui::Rect,
}

impl ColourPicker {
    /// Open on `style`: two colours if its ends differ.
    pub fn new(style: Style) -> ColourPicker {
        let a = Hsv::of(style.a);
        let mut b = Hsv::of(style.b);
        if style.is_solid() {
            // A second colour to start from if "Two colours" is turned on: a contrasting hue.
            b = Hsv { h: (a.h + 150.0) % 360.0, s: a.s.max(0.6), v: a.v.max(0.45) };
        }
        ColourPicker { two: !style.is_solid(), ends: [a, b], editing: 0, drag: None, t: 0.0 }
    }

    /// What Save would keep.
    pub fn style(&self) -> Style {
        let a = self.ends[0].rgb();
        if self.two {
            Style::two(a, self.ends[1].rgb())
        } else {
            Style::solid(a)
        }
    }

    pub fn is_two(&self) -> bool {
        self.two
    }

    pub fn editing(&self) -> usize {
        self.editing
    }

    pub fn set_two(&mut self, on: bool) {
        self.two = on;
        if !on {
            self.editing = 0;
        }
    }

    pub fn edit(&mut self, end: usize) {
        if self.two {
            self.editing = end.min(1);
        }
    }

    pub fn set_hue(&mut self, h: f32) {
        self.ends[self.editing].h = h.rem_euclid(360.0);
    }

    pub fn set_square(&mut self, s: f32, v: f32) {
        let e = &mut self.ends[self.editing];
        e.s = s.clamp(0.0, 1.0);
        e.v = v.clamp(0.0, 1.0);
    }

    pub fn tick(&mut self, dt: f32) {
        self.t += dt;
    }

    pub fn geo(vp: &Viewport) -> Geo {
        let (w, h) = (vp.screen.x, vp.screen.y);
        let m = 16.0;
        let top = vp.insets.top + 10.0;
        let panel = egui::Rect::from_min_max(Pos2::ZERO, Pos2::new(w, h));
        let title = Pos2::new(w * 0.5, top + 14.0);
        let preview_h = (h * 0.17).clamp(84.0, 118.0);
        let preview = egui::Rect::from_min_size(Pos2::new(m, top + 36.0), egui::vec2(w - 2.0 * m, preview_h));
        let toggle = egui::Rect::from_min_size(Pos2::new(m, preview.max.y + 8.0), egui::vec2(w - 2.0 * m, 40.0));
        let cw = (w - 2.0 * m - 10.0) * 0.5;
        let chip_y = toggle.max.y + 4.0;
        let chips = [
            egui::Rect::from_min_size(Pos2::new(m, chip_y), egui::vec2(cw, 40.0)),
            egui::Rect::from_min_size(Pos2::new(m + cw + 10.0, chip_y), egui::vec2(cw, 40.0)),
        ];
        let bottom = h - vp.insets.bottom - 14.0;
        let btn_h = 46.0;
        let bw = (w - 2.0 * m - 12.0) * 0.5;
        let cancel = egui::Rect::from_min_size(Pos2::new(m, bottom - btn_h), egui::vec2(bw, btn_h));
        let save = egui::Rect::from_min_size(Pos2::new(m + bw + 12.0, bottom - btn_h), egui::vec2(bw, btn_h));
        let wheel_top = chips[0].max.y + 10.0;
        let wheel_bottom = cancel.min.y - 10.0;
        let ring_out = ((wheel_bottom - wheel_top) * 0.5).min((w - 2.0 * m) * 0.5).clamp(52.0, 120.0);
        let ring_c = Pos2::new(w * 0.5, (wheel_top + wheel_bottom) * 0.5);
        let ring_in = ring_out * 0.8;
        let half = ring_in * 0.68;
        let square = egui::Rect::from_center_size(ring_c, egui::vec2(half * 2.0, half * 2.0));
        Geo { panel, title, preview, toggle, chips, ring_c, ring_out, ring_in, square, save, cancel }
    }

    /// Draw the picker over the whole screen and handle input.
    pub fn show(&mut self, egui: &egui::Context, vp: &Viewport) -> Option<Outcome> {
        let g = Self::geo(vp);
        let mut out = None;
        let rect = egui.content_rect();
        // Above the screen it covers, so nothing underneath takes the touches.
        egui::Area::new(egui::Id::new("colour-picker")).fixed_pos(Pos2::ZERO).order(egui::Order::Foreground).interactable(true).show(egui, |ui| {
            ui.set_min_size(rect.size());
            let p = ui.painter().clone();
            p.rect_filled(g.panel, 0.0, Color32::from_rgb(5, 6, 15));
            widgets::spaced_text(&p, g.title, "YOUR COLOUR", theme::title(20.0), theme::TEXT, 2.5);
            paint_preview(&p, g.preview, &self.style(), self.t);

            // Two colours.
            p.text(Pos2::new(g.toggle.min.x + 4.0, g.toggle.center().y), Align2::LEFT_CENTER, "Two colours", theme::ui_bold(15.0), theme::TEXT);
            let sw = egui::Rect::from_center_size(Pos2::new(g.toggle.max.x - 30.0, g.toggle.center().y), egui::vec2(52.0, 30.0));
            if widgets::switch(ui, sw, "picker-two", self.two, true, self.style().mid_egui()).clicked() {
                let on = !self.two;
                self.set_two(on);
            }
            // End A / End B.
            if self.two {
                for (i, r) in g.chips.iter().enumerate() {
                    let sel = self.editing == i;
                    let col = Color32::from_rgb(self.ends[i].rgb()[0], self.ends[i].rgb()[1], self.ends[i].rgb()[2]);
                    p.rect(*r, 12.0, Color32::from_rgba_premultiplied(10, 12, 30, 220), Stroke::new(if sel { 2.0_f32 } else { 1.0_f32 }, if sel { col } else { theme::PANEL_EDGE }), egui::StrokeKind::Inside);
                    p.circle_filled(Pos2::new(r.min.x + 22.0, r.center().y), 10.0, col);
                    p.text(Pos2::new(r.min.x + 42.0, r.center().y), Align2::LEFT_CENTER, if i == 0 { "End A" } else { "End B" }, theme::ui_bold(14.0), if sel { theme::TEXT } else { theme::TEXT_DIM });
                    let resp = ui.interact(*r, ui.id().with(("picker-end", i)), egui::Sense::click());
                    if resp.clicked() {
                        self.edit(i);
                    }
                }
            } else {
                p.text(Pos2::new(g.toggle.min.x + 4.0, g.chips[0].center().y), Align2::LEFT_CENTER, "One colour, all along the band.", theme::body(13.0), theme::TEXT_DIM);
            }

            // The wheel.
            self.paint_wheel(&p, &g);
            let bbox = egui::Rect::from_center_size(g.ring_c, egui::vec2(g.ring_out * 2.0 + 12.0, g.ring_out * 2.0 + 12.0));
            let resp = ui.interact(bbox, ui.id().with("picker-wheel"), egui::Sense::click_and_drag());
            if let Some(pos) = resp.interact_pointer_pos() {
                self.touch(&g, pos);
            } else {
                self.drag = None;
            }

            if widgets::neon_button(ui, g.cancel, "picker-cancel", "Cancel", None, ButtonStyle::Secondary(theme::ACCENT), true).clicked() {
                out = Some(Outcome::Cancel);
            }
            if widgets::neon_button(ui, g.save, "picker-save", "Save", None, ButtonStyle::Primary(self.style().mid_egui()), true).clicked() {
                out = Some(Outcome::Save(self.style()));
            }
        });
        out
    }

    /// A press or drag at `pos`: on the ring it sets the hue, in the square the saturation and brightness.
    pub fn touch(&mut self, g: &Geo, pos: Pos2) {
        let d = pos - g.ring_c;
        let dist = d.length();
        let target = match self.drag {
            Some(t) => t,
            None => {
                if dist >= g.ring_in - 6.0 && dist <= g.ring_out + 10.0 {
                    Drag::Ring
                } else if g.square.expand(8.0).contains(pos) {
                    Drag::Square
                } else {
                    return;
                }
            }
        };
        self.drag = Some(target);
        match target {
            Drag::Ring => self.set_hue(d.y.atan2(d.x).to_degrees()),
            Drag::Square => {
                let s = (pos.x - g.square.min.x) / g.square.width();
                let v = 1.0 - (pos.y - g.square.min.y) / g.square.height();
                self.set_square(s, v);
            }
        }
    }

    fn paint_wheel(&self, p: &egui::Painter, g: &Geo) {
        const SEGS: usize = 96;
        let mut ring = egui::Mesh::default();
        for i in 0..=SEGS {
            let h = 360.0 * i as f32 / SEGS as f32;
            let a = h.to_radians();
            let col = rgb32(Hsv { h, s: 1.0, v: 0.22 }.rgb());
            ring.colored_vertex(g.ring_c + egui::vec2(a.cos(), a.sin()) * g.ring_in, col);
            ring.colored_vertex(g.ring_c + egui::vec2(a.cos(), a.sin()) * g.ring_out, col);
        }
        for i in 0..SEGS as u32 {
            let k = i * 2;
            ring.add_triangle(k, k + 1, k + 2);
            ring.add_triangle(k + 1, k + 3, k + 2);
        }
        p.add(egui::Shape::mesh(ring));

        let e = self.ends[self.editing];
        const N: usize = 16;
        let mut sq = egui::Mesh::default();
        for yi in 0..=N {
            for xi in 0..=N {
                let (s, v) = (xi as f32 / N as f32, 1.0 - yi as f32 / N as f32);
                let pos = Pos2::new(g.square.min.x + g.square.width() * s, g.square.min.y + g.square.height() * (1.0 - v));
                sq.colored_vertex(pos, rgb32(Hsv { h: e.h, s, v }.rgb()));
            }
        }
        for yi in 0..N as u32 {
            for xi in 0..N as u32 {
                let i = yi * (N as u32 + 1) + xi;
                sq.add_triangle(i, i + 1, i + N as u32 + 1);
                sq.add_triangle(i + 1, i + N as u32 + 2, i + N as u32 + 1);
            }
        }
        p.add(egui::Shape::mesh(sq));
        p.rect_stroke(g.square, 0.0, Stroke::new(1.0_f32, Color32::from_white_alpha(40)), egui::StrokeKind::Outside);

        // Handles.
        let a = e.h.to_radians();
        let hp = g.ring_c + egui::vec2(a.cos(), a.sin()) * (g.ring_in + g.ring_out) * 0.5;
        let cur = rgb32(e.rgb());
        p.circle_filled(hp, 9.0, cur);
        p.circle_stroke(hp, 10.0, Stroke::new(2.0_f32, Color32::WHITE));
        let sp = Pos2::new(g.square.min.x + g.square.width() * e.s, g.square.min.y + g.square.height() * (1.0 - e.v));
        p.circle_filled(sp, 8.0, cur);
        p.circle_stroke(sp, 9.0, Stroke::new(2.0_f32, Color32::WHITE));
    }
}

fn rgb32(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t + 0.5) as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

fn brighten(c: Color32, k: f32) -> Color32 {
    mix(c, Color32::WHITE, k)
}

/// A ball in a style, as the game draws it: half A, half B, split along `dir` (A on the
/// left of travel, y down), soft across the middle, with a white-hot core.
pub fn paint_ball(p: &egui::Painter, c: Pos2, r: f32, style: &Style, dir: egui::Vec2) {
    let (a, b) = (style.a_egui(), style.b_egui());
    // Glow.
    for i in 0..10 {
        let k = 2.4 - 1.3 * i as f32 / 9.0;
        p.circle_filled(c, r * k, style.mid_egui().gamma_multiply(0.05));
    }
    let n = egui::vec2(dir.y, -dir.x);
    let half_blend = 0.3;
    const RINGS: usize = 7;
    const SEGS: usize = 48;
    let mut mesh = egui::Mesh::default();
    let shade = |pos: egui::Vec2| {
        let side = (pos.dot(n) / r).clamp(-1.0, 1.0);
        // 1 on the left of travel (A) down to 0 on the right (B).
        let t = 1.0 - smooth((side + half_blend) / (2.0 * half_blend));
        brighten(mix(b, a, t), 0.25)
    };
    mesh.colored_vertex(c, shade(egui::Vec2::ZERO));
    for ri in 1..=RINGS {
        let rr = r * ri as f32 / RINGS as f32;
        for si in 0..SEGS {
            let ang = std::f32::consts::TAU * si as f32 / SEGS as f32;
            let off = egui::vec2(ang.cos(), ang.sin()) * rr;
            mesh.colored_vertex(c + off, shade(off));
        }
    }
    let idx = |ri: usize, si: usize| -> u32 { 1 + ((ri - 1) * SEGS + si % SEGS) as u32 };
    for si in 0..SEGS {
        mesh.add_triangle(0, idx(1, si), idx(1, si + 1));
    }
    for ri in 1..RINGS {
        for si in 0..SEGS {
            mesh.add_triangle(idx(ri, si), idx(ri + 1, si), idx(ri + 1, si + 1));
            mesh.add_triangle(idx(ri, si), idx(ri + 1, si + 1), idx(ri, si + 1));
        }
    }
    p.add(egui::Shape::mesh(mesh));
    // The white-hot core stays.
    p.circle_filled(c, r * 0.25, Color32::from_rgba_unmultiplied(255, 248, 235, 235));
}

fn smooth(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// The band and a ball in flight on a small field, in `style`.
pub fn paint_preview(p: &egui::Painter, r: egui::Rect, style: &Style, t: f32) {
    p.rect_filled(r, 12.0, Color32::from_rgb(8, 9, 22));
    p.rect_stroke(r, 12.0, Stroke::new(1.0_f32, theme::PANEL_EDGE), egui::StrokeKind::Inside);
    let inner = r.shrink2(egui::vec2(18.0, 10.0));
    // The band: a sagging line from A (left) to B (right), glowing, with an emitter at each end.
    let (ax, bx) = (inner.min.x + 6.0, inner.max.x - 6.0);
    let by = inner.max.y - 14.0;
    let sag = 8.0 + 2.0 * (t * 2.2).sin();
    const N: usize = 40;
    let pt = |i: usize| {
        let s = i as f32 / N as f32;
        Pos2::new(ax + (bx - ax) * s, by + sag * (std::f32::consts::PI * s).sin())
    };
    for i in 0..N {
        let col = mix(style.a_egui(), style.b_egui(), (i as f32 + 0.5) / N as f32);
        let (q0, q1) = (pt(i), pt(i + 1));
        p.line_segment([q0, q1], Stroke::new(11.0_f32, col.gamma_multiply(0.12)));
        p.line_segment([q0, q1], Stroke::new(6.0_f32, col.gamma_multiply(0.30)));
        p.line_segment([q0, q1], Stroke::new(2.6_f32, brighten(col, 0.45)));
    }
    for (x, col) in [(ax, style.a_egui()), (bx, style.b_egui())] {
        p.circle_filled(Pos2::new(x, by), 5.5, Color32::from_rgb(4, 5, 12));
        p.circle_stroke(Pos2::new(x, by), 6.0, Stroke::new(2.0_f32, brighten(col, 0.3)));
    }
    // The ball, heading up and to the right, with a trail behind it.
    let dir = egui::vec2(0.55, -0.83).normalized();
    let bob = (t * 1.3).sin() * 0.18;
    let bc = Pos2::new(inner.center().x + inner.width() * 0.12 * bob, inner.min.y + inner.height() * 0.38);
    let radius = (inner.height() * 0.25).clamp(10.0, 18.0);
    let trail = style.mid_egui();
    for k in 1..=8 {
        let f = k as f32 / 8.0;
        let pos = bc - dir * (radius * 4.5 * f);
        p.circle_filled(pos, radius * (0.6 - 0.45 * f).max(0.1), trail.gamma_multiply(0.5 * (1.0 - f)));
    }
    paint_ball(p, bc, radius, style, dir);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::Insets;
    use twang_core::Vec2;
    use twang_session::style::PALETTE_HEX;

    #[test]
    fn every_point_of_the_wheel_is_inside_the_floor() {
        for hi in 0..24 {
            for si in 0..=6 {
                for vi in 0..=6 {
                    let c = Hsv { h: hi as f32 * 15.0, s: si as f32 / 6.0, v: vi as f32 / 6.0 }.rgb();
                    let [l, ch, _] = oklch(c);
                    assert!(l >= MIN_LIGHTNESS - 0.0005 && ch >= MIN_CHROMA - 0.0005, "{c:?}: L {l} C {ch}");
                }
            }
        }
    }

    #[test]
    fn a_palette_colour_round_trips_closely() {
        for hex in PALETTE_HEX {
            let rgb = [(hex >> 16) as u8, (hex >> 8) as u8, hex as u8];
            let back = Hsv::of(rgb).rgb();
            let (p, q) = (twang_session::style::oklab(rgb), twang_session::style::oklab(back));
            let d = ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)).sqrt();
            assert!(d < 0.03, "{rgb:?} -> {back:?} is {d} away");
        }
    }

    #[test]
    fn two_colours_off_means_one_colour_and_on_gives_two() {
        let mut pk = ColourPicker::new(Style::palette(0));
        assert!(!pk.is_two());
        assert!(pk.style().is_solid());
        pk.set_two(true);
        pk.edit(1);
        pk.set_hue(300.0);
        assert!(!pk.style().is_solid());
        assert!(pk.style().is_readable());
        pk.set_two(false);
        assert!(pk.style().is_solid());
        assert_eq!(pk.editing(), 0);
        // A two-colour style opens with the toggle on.
        let s = Style::two([255, 140, 60], [150, 120, 255]);
        let pk = ColourPicker::new(s);
        assert!(pk.is_two());
        assert!(pk.style().is_readable());
    }

    #[test]
    fn touches_pick_the_ring_then_the_square_and_keep_the_target_while_dragging() {
        let vp = Viewport::new(Vec2::new(320.0, 640.0), 2.0, Insets::phone_default(), 0.0);
        let g = ColourPicker::geo(&vp);
        let mut pk = ColourPicker::new(Style::palette(0));
        // On the ring, straight right of the centre: hue 0.
        pk.touch(&g, g.ring_c + egui::vec2((g.ring_in + g.ring_out) * 0.5, 0.0));
        assert!((pk.ends[0].h - 0.0).abs() < 1.0 || (pk.ends[0].h - 360.0).abs() < 1.0);
        // Still dragging the ring even if the finger strays over the square.
        pk.touch(&g, g.ring_c + egui::vec2(0.0, (g.ring_in + g.ring_out) * 0.5));
        assert!((pk.ends[0].h - 90.0).abs() < 1.0);
        pk.drag = None;
        // In the square (its true corner is inside the ring's touch slack): near the top
        // right is the most saturated and bright.
        pk.touch(&g, Pos2::new(g.square.max.x - 10.0, g.square.min.y + 10.0));
        assert!(pk.ends[0].s > 0.85 && pk.ends[0].v > 0.85, "{:?}", pk.ends[0]);
        pk.drag = None;
        // Elsewhere does nothing.
        let before = pk.ends[0];
        pk.touch(&g, Pos2::new(2.0, 2.0));
        assert_eq!(pk.ends[0], before);
    }

    #[test]
    fn the_layout_fits_320_wide() {
        for h in [568.0, 640.0, 740.0, 900.0] {
            let vp = Viewport::new(Vec2::new(320.0, h), 2.0, Insets::phone_default(), 0.0);
            let g = ColourPicker::geo(&vp);
            for r in [g.preview, g.toggle, g.chips[0], g.chips[1], g.save, g.cancel] {
                assert!(r.min.x >= 0.0 && r.max.x <= 320.0, "{r:?} at {h}");
                assert!(r.max.y <= h, "{r:?} at {h}");
            }
            assert!(g.ring_c.x - g.ring_out >= 0.0 && g.ring_c.x + g.ring_out <= 320.0);
            assert!(g.ring_c.y - g.ring_out >= g.chips[0].max.y, "wheel under the chips at {h}");
            assert!(g.ring_c.y + g.ring_out <= g.cancel.min.y, "wheel above the buttons at {h}");
            assert!(g.save.min.x >= g.cancel.max.x);
        }
    }
}
