//! The CPU side of the 2D renderer: a list of instanced SDF shapes.
//!
//! Every shape is one instance of a unit quad; the fragment shader evaluates
//! the shape's signed distance. Colours are linear and premultiplied in the
//! shader; `additive` blends between alpha-over (0) and pure additive (1)
//! with one premultiplied blend state, so draw order is kept.
//!
//! Coordinates are logical screen points (y down).

use super::color::Rgba;
use bytemuck::{Pod, Zeroable};
use twang_core::Vec2;

/// Shape kinds understood by `shapes.wgsl`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Kind {
    /// Filled disc: `a` centre, `radius`.
    Circle = 0,
    /// Ring: `a` centre, `radius`, `thick` line width.
    Ring = 1,
    /// Capsule (thick segment) from `a` to `b`, `radius` half-width.
    /// `thick > 0.5` gives flat (butt) caps so polyline joints don't double up.
    Capsule = 2,
    /// Soft glow around the segment `a`..`b` (a point if equal): gaussian of
    /// `radius`. `thick > 0.5` gives flat caps (as Capsule).
    Glow = 3,
    /// Filled rounded rectangle: `a` centre, `b` half-size, `radius` corner.
    RoundRect = 4,
    /// Rounded-rectangle outline of width `thick`.
    RoundRectLine = 5,
    /// Shaded sphere (planets): `a` centre, `radius`; colour is the rim/lit tint.
    Sphere = 6,
    /// Accretion disc: `a` centre, `radius` outer, `thick` = spin phase (radians).
    Disc = 7,
    /// Hexagon outline: `a` centre, `radius`, `thick` line width.
    Hex = 8,
    /// Disc in two colours split along a direction (a ball in a two-colour style):
    /// `a` centre, `b` the unit direction of travel, `radius`, `thick` the width of the
    /// soft blend across the middle as a fraction of the diameter. `color` is on the left
    /// of travel, `color_b` on the right.
    TwoTone = 9,
    /// A dark, angular rock with a glowing rim: `a` centre, `radius`, `b` = (turn in
    /// radians, shape seed), `thick` how bright the rim is (1 = normal). `color` is the fire
    /// on the left of it, `color_b` on the right. `soft` is no softness here, to keep the
    /// instance as it is: 0 to 4 is how many hits crack a whole rock, and 5 + n + f is piece
    /// n (0 to 4) of a broken one about its own pivot, `f` (0..1) of the way from just
    /// broken to apart and cooled.
    Rock = 10,
    /// Small plain asteroid chip, for a miniature field. `b` carries angle and facet variation.
    Chip = 11,
}

/// One GPU instance (std430-compatible, 64 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct Instance {
    pub a: [f32; 2],
    pub b: [f32; 2],
    pub color: [f32; 4],
    pub radius: f32,
    pub thick: f32,
    /// Edge softness in points (0 = a crisp, 1-pixel anti-aliased edge).
    pub soft: f32,
    pub additive: f32,
    pub kind: u32,
    /// The second colour (RGB, linear) of a [`Kind::TwoTone`] shape; unused otherwise.
    pub color_b: [f32; 3],
}

/// A frame's worth of shapes, drawn in order.
#[derive(Default)]
pub struct Canvas {
    pub items: Vec<Instance>,
    // Non-overlapping spans in submission order. Keep the per-instance
    // format unchanged, including on older GL adapters.
    pub(super) clips: Vec<Clip>,
}

pub(super) struct Clip {
    pub start: usize,
    pub end: usize,
    min: Vec2,
    max: Vec2,
}

impl Clip {
    // The shader maps logical positions through screen, not rounded ppp.
    // Round inwards so even fractional phone scales stay within the field.
    pub fn pixels(&self, screen: Vec2, size: (u32, u32)) -> Option<(u32, u32, u32, u32)> {
        let extent = Vec2::new(size.0 as f32, size.1 as f32);
        let scale = extent / screen;
        let lo = (self.min * scale).ceil().clamp(Vec2::ZERO, extent);
        let hi = (self.max * scale).floor().clamp(Vec2::ZERO, extent);
        if hi.x <= lo.x || hi.y <= lo.y { return None; }
        Some((lo.x as u32, lo.y as u32, (hi.x - lo.x) as u32, (hi.y - lo.y) as u32))
    }
}

impl Canvas {
    pub fn new() -> Self {
        Canvas { items: Vec::with_capacity(4096), clips: Vec::new() }
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.clips.clear();
    }

    /// Restrict a newly appended run of shapes to a logical rectangle.
    pub(crate) fn clip_since(&mut self, start: usize, min: Vec2, max: Vec2) {
        let end = self.len();
        if start == end { return; }
        debug_assert!(start < end);
        if let Some(last) = self.clips.last_mut() {
            debug_assert!(last.end <= start);
            if last.end == start && last.min == min && last.max == max {
                last.end = end;
                return;
            }
        }
        self.clips.push(Clip { start, end, min, max });
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Fade every shape drawn since `start` (a [`len`](Self::len) taken before) by `k` in
    /// 0..=1: colour and alpha both, so additive light fades as well as laid-over paint.
    pub fn fade_since(&mut self, start: usize, k: f32) {
        let k = k.clamp(0.0, 1.0);
        for it in self.items.iter_mut().skip(start) {
            for c in &mut it.color {
                *c *= k;
            }
            for c in &mut it.color_b {
                *c *= k;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push(&mut self, kind: Kind, a: Vec2, b: Vec2, radius: f32, thick: f32, soft: f32, color: Rgba, additive: f32) {
        if color.0[3] <= 0.0 {
            return;
        }
        self.items.push(Instance {
            a: a.into(),
            b: b.into(),
            color: color.0,
            radius,
            thick,
            soft,
            additive,
            kind: kind as u32,
            color_b: [0.0; 3],
        });
    }

    /// Filled disc (alpha-over).
    pub fn circle(&mut self, c: Vec2, r: f32, color: Rgba) {
        self.push(Kind::Circle, c, c, r, 0.0, 0.0, color, 0.0);
    }

    /// Filled disc, additive (light).
    pub fn circle_add(&mut self, c: Vec2, r: f32, color: Rgba) {
        self.push(Kind::Circle, c, c, r, 0.0, 0.0, color, 1.0);
    }

    /// Disc with a soft edge of `soft` points.
    pub fn soft_circle(&mut self, c: Vec2, r: f32, soft: f32, color: Rgba, additive: f32) {
        self.push(Kind::Circle, c, c, r, 0.0, soft, color, additive);
    }

    pub fn ring(&mut self, c: Vec2, r: f32, thick: f32, color: Rgba, additive: f32) {
        self.push(Kind::Ring, c, c, r, thick, 0.0, color, additive);
    }

    pub fn capsule(&mut self, a: Vec2, b: Vec2, r: f32, color: Rgba, additive: f32) {
        self.push(Kind::Capsule, a, b, r, 0.0, 0.0, color, additive);
    }

    pub fn soft_capsule(&mut self, a: Vec2, b: Vec2, r: f32, soft: f32, color: Rgba, additive: f32) {
        self.push(Kind::Capsule, a, b, r, 0.0, soft, color, additive);
    }

    /// Additive gaussian glow of falloff `r` around a point.
    pub fn glow(&mut self, c: Vec2, r: f32, color: Rgba) {
        self.push(Kind::Glow, c, c, r, 0.0, 0.0, color, 1.0);
    }

    /// Additive glow around a segment.
    pub fn glow_line(&mut self, a: Vec2, b: Vec2, r: f32, color: Rgba) {
        self.push(Kind::Glow, a, b, r, 0.0, 0.0, color, 1.0);
    }

    pub fn round_rect(&mut self, center: Vec2, half: Vec2, corner: f32, color: Rgba) {
        self.push(Kind::RoundRect, center, half, corner, 0.0, 0.0, color, 0.0);
    }

    pub fn round_rect_line(&mut self, center: Vec2, half: Vec2, corner: f32, thick: f32, color: Rgba, additive: f32) {
        self.push(Kind::RoundRectLine, center, half, corner, thick, 0.0, color, additive);
    }

    /// Soft rounded rect (shadows, vignettes).
    pub fn soft_rect(&mut self, center: Vec2, half: Vec2, corner: f32, soft: f32, color: Rgba, additive: f32) {
        self.push(Kind::RoundRect, center, half, corner, 0.0, soft, color, additive);
    }

    /// Shaded sphere with rim light.
    pub fn sphere(&mut self, c: Vec2, r: f32, color: Rgba) {
        self.push(Kind::Sphere, c, c, r, 0.0, 0.0, color, 0.0);
    }

    /// Rotating accretion disc (additive).
    pub fn disc(&mut self, c: Vec2, r: f32, phase: f32, color: Rgba) {
        self.push(Kind::Disc, c, c, r, phase, 0.0, color, 1.0);
    }

    pub fn hex(&mut self, c: Vec2, r: f32, thick: f32, color: Rgba, additive: f32) {
        self.push(Kind::Hex, c, c, r, thick, 0.0, color, additive);
    }

    /// A disc in two colours split along the unit direction `dir`: `left` on the left of
    /// that direction (y down on screen), `right` on the right, blended softly across
    /// `blend` (a fraction of the diameter) in the middle.
    #[allow(clippy::too_many_arguments)]
    pub fn two_tone(&mut self, c: Vec2, r: f32, soft: f32, dir: Vec2, blend: f32, left: Rgba, right: Rgba, additive: f32) {
        self.push(Kind::TwoTone, c, dir, r, blend, soft, left, additive);
        if let Some(last) = self.items.last_mut() {
            last.color_b = [right.0[0], right.0[1], right.0[2]];
        }
    }

    pub(crate) fn chip(&mut self, c: Vec2, radius: f32, angle: f32, facet: f32, color: Rgba) {
        self.push(Kind::Chip, c, Vec2::new(angle, facet), radius, 0.0, 0.0, color, 0.0);
    }

    /// A rock with a glowing rim, cracked by `hits` of them (see [`Kind::Rock`]).
    #[allow(clippy::too_many_arguments)]
    pub fn rock(
        &mut self,
        c: Vec2,
        r: f32,
        turn: f32,
        seed: f32,
        heat: f32,
        hits: u8,
        left: Rgba,
        right: Rgba,
    ) {
        self.stone(c, r, turn, seed, heat, hits.min(4) as f32, left, right);
    }

    /// Piece `cell` (0 to 4) of the same rock, its pivot at `c`. `apart` in 0..=1 takes it
    /// from just broken, when the five rebuild the cracked rock, to a cooled one in flight.
    #[allow(clippy::too_many_arguments)]
    pub fn rock_piece(
        &mut self,
        c: Vec2,
        r: f32,
        turn: f32,
        seed: f32,
        heat: f32,
        cell: u8,
        apart: f32,
        left: Rgba,
        right: Rgba,
    ) {
        // Short of 1, which would be the next piece.
        let part = 5.0 + cell.min(4) as f32 + apart.clamp(0.0, 0.999);
        self.stone(c, r, turn, seed, heat, part, left, right);
    }

    #[allow(clippy::too_many_arguments)]
    fn stone(&mut self, c: Vec2, r: f32, turn: f32, seed: f32, heat: f32, part: f32, left: Rgba, right: Rgba) {
        let before = self.len();
        self.push(Kind::Rock, c, Vec2::new(turn, seed), r, heat, part, left, 0.0);
        if let Some(last) = self.items.get_mut(before) {
            last.color_b = [right.0[0], right.0[1], right.0[2]];
        }
    }

    /// Like [`Canvas::polyline`], with the colour chosen per segment from its midpoint.
    pub fn polyline_graded(&mut self, pts: &[Vec2], r: f32, color: impl Fn(Vec2) -> Rgba, additive: f32) {
        for w in pts.windows(2) {
            self.push(Kind::Capsule, w[0], w[1], r, 1.0, 0.0, color((w[0] + w[1]) * 0.5), additive);
        }
    }

    /// Like [`Canvas::glow_polyline`], with the colour chosen per segment from its midpoint.
    pub fn glow_polyline_graded(&mut self, pts: &[Vec2], r: f32, color: impl Fn(Vec2) -> Rgba) {
        for w in pts.windows(2) {
            self.push(Kind::Glow, w[0], w[1], r, 1.0, 0.0, color((w[0] + w[1]) * 0.5), 1.0);
        }
    }

    /// A polyline of flat-capped segments with round ends (band beams).
    /// Flat joints add up exactly, so additive lines have no beads.
    pub fn polyline(&mut self, pts: &[Vec2], r: f32, color: Rgba, additive: f32) {
        for w in pts.windows(2) {
            self.push(Kind::Capsule, w[0], w[1], r, 1.0, 0.0, color, additive);
        }
    }

    /// A glow along a polyline (flat joints, no beads).
    pub fn glow_polyline(&mut self, pts: &[Vec2], r: f32, color: Rgba) {
        for w in pts.windows(2) {
            self.push(Kind::Glow, w[0], w[1], r, 1.0, 0.0, color, 1.0);
        }
    }

    /// A polyline whose colour and radius vary along it (trails). Each
    /// segment is subdivided so the radius steps are invisible.
    pub fn tapered(&mut self, pts: &[Vec2], radius: impl Fn(f32) -> f32, color: impl Fn(f32) -> Rgba, additive: f32) {
        let n = pts.len();
        if n < 2 {
            return;
        }
        const SUB: usize = 4;
        let total = ((n - 1) * SUB) as f32;
        for i in 0..n - 1 {
            for k in 0..SUB {
                let a = pts[i].lerp(pts[i + 1], k as f32 / SUB as f32);
                let b = pts[i].lerp(pts[i + 1], (k + 1) as f32 / SUB as f32);
                let t = ((i * SUB + k) as f32 + 0.5) / total;
                self.push(Kind::Capsule, a, b, radius(t), 1.0, 0.0, color(t), additive);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asteroid_scissors_round_inward_and_do_not_leak_between_draws() {
        let mut c = Canvas::new();
        let screen = Vec2::new(320.0, 480.0);
        let min = Vec2::new(77.5, 150.0);
        let max = Vec2::new(242.5, 480.0);
        c.circle(Vec2::ZERO, 1.0, Rgba::WHITE);
        c.glow(min, 15.0, Rgba::WHITE);
        c.clip_since(1, min, max);
        c.ring(min, 12.0, 1.8, Rgba::WHITE, 1.0);
        c.clip_since(2, min, max);
        c.circle(max, 2.0, Rgba::WHITE);
        c.clip_since(4, min, max);
        assert_eq!(c.clips.len(), 1);
        let clip = &c.clips[0];
        assert_eq!((clip.start, clip.end), (1, 3));
        assert_eq!(clip.pixels(screen, (320, 480)), Some((78, 150, 164, 330)));
        assert_eq!(clip.pixels(screen, (840, 1260)), Some((204, 394, 432, 866)));
        c.clear();
        assert!(c.clips.is_empty());
    }

    #[test]
    fn instance_is_64_bytes_and_invisible_shapes_are_skipped() {
        assert_eq!(std::mem::size_of::<Instance>(), 64);
        let mut c = Canvas::new();
        c.circle(Vec2::ZERO, 1.0, Rgba::WHITE.alpha(0.0));
        assert!(c.is_empty());
        c.polyline(&[Vec2::ZERO, Vec2::X, Vec2::Y], 1.0, Rgba::WHITE, 1.0);
        assert_eq!(c.len(), 2);
    }
}
