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
    /// A dark, angular rock with glowing cracks: `a` centre, `radius`, `b` = (turn in
    /// radians, shape seed), `thick` how hot the cracks are (1 = normal). `color` is the fire
    /// on the left of it, `color_b` on the right.
    Rock = 10,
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
}

impl Canvas {
    pub fn new() -> Self {
        Canvas { items: Vec::with_capacity(4096) }
    }

    pub fn clear(&mut self) {
        self.items.clear();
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

    /// A rock with glowing cracks (see [`Kind::Rock`]).
    #[allow(clippy::too_many_arguments)]
    pub fn rock(
        &mut self,
        c: Vec2,
        r: f32,
        turn: f32,
        seed: f32,
        heat: f32,
        left: Rgba,
        right: Rgba,
    ) {
        self.push(
            Kind::Rock,
            c,
            Vec2::new(turn, seed),
            r,
            heat,
            0.0,
            left,
            0.0,
        );
        if let Some(last) = self.items.last_mut() {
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
    fn instance_is_64_bytes_and_invisible_shapes_are_skipped() {
        assert_eq!(std::mem::size_of::<Instance>(), 64);
        let mut c = Canvas::new();
        c.circle(Vec2::ZERO, 1.0, Rgba::WHITE.alpha(0.0));
        assert!(c.is_empty());
        c.polyline(&[Vec2::ZERO, Vec2::X, Vec2::Y], 1.0, Rgba::WHITE, 1.0);
        assert_eq!(c.len(), 2);
    }
}
