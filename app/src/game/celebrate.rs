//! Star and medal drawing, and the little firework that goes with a reveal.
//!
//! Everything is in screen points (not field units): the result cards of Climb,
//! Endless and the drills draw on the plain canvas, with no field behind them.
//! The particles are the game's own (`render::particles`), so a reveal looks like
//! the rest of the effects; the sounds are the existing synth bank (a rising
//! `Twang` per star, a power `Fire` zap for a medal).

use crate::render::color::Rgba;
use crate::render::particles::{Burst, Particles};
use crate::render::Canvas;
use egui::Color32;
use twang_core::{Medal, Vec2};

/// Points per particle size unit: the particle sizes below are in points / this.
const SCALE: f32 = 100.0;

/// A small pool of screen-space sparks.
pub struct Sparkles {
    parts: Particles,
}

impl Sparkles {
    pub fn new(seed: u64) -> Sparkles {
        Sparkles { parts: Particles::new(seed) }
    }

    pub fn len(&self) -> usize {
        self.parts.len()
    }

    pub fn clear(&mut self) {
        self.parts.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    /// A ring of sparks flying out from `at`.
    pub fn burst(&mut self, at: Vec2, color: Rgba, count: usize) {
        self.parts.burst(
            at,
            &Burst {
                count,
                speed: (70.0, 300.0),
                life: (0.5, 1.1),
                size: (0.025, 0.055),
                color: color.whiten(0.25).intensity(2.6),
                drag: 2.6,
                accel: Vec2::new(0.0, 120.0),
                streak: 0.03,
                ..Burst::default()
            },
        );
    }

    /// Sparks raining down from a point above `at` (the big finish).
    pub fn shower(&mut self, at: Vec2, width: f32, colors: &[Rgba]) {
        for i in 0..36 {
            let c = colors[i % colors.len().max(1)];
            let x = at.x + (self.parts.rng().f32() - 0.5) * width;
            self.parts.burst(
                Vec2::new(x, at.y),
                &Burst {
                    count: 2,
                    speed: (20.0, 120.0),
                    dir: Some((Vec2::new(0.0, 1.0), 1.4)),
                    life: (0.9, 1.7),
                    size: (0.02, 0.045),
                    color: c.whiten(0.2).intensity(2.2),
                    drag: 0.9,
                    accel: Vec2::new(0.0, 260.0),
                    streak: 0.025,
                },
            );
        }
    }

    pub fn update(&mut self, dt: f32) {
        self.parts.update(dt);
    }

    pub fn draw(&self, canvas: &mut Canvas) {
        self.parts.draw(canvas, |p| p, SCALE);
    }
}

/// The ten vertices of a five-point star, point up.
pub fn star_points(c: Vec2, r: f32, rot: f32) -> Vec<Vec2> {
    (0..=10)
        .map(|i| {
            let k = i % 10;
            let rad = if k % 2 == 0 { r } else { r * 0.46 };
            let a = -std::f32::consts::FRAC_PI_2 + rot + k as f32 * std::f32::consts::PI / 5.0;
            c + Vec2::new(a.cos(), a.sin()) * rad
        })
        .collect()
}

/// A neon star. `fill` is 0 for an empty slot (dim outline) up to 1 for a lit one;
/// `pop` scales it (1.0 at rest, more during the reveal).
pub fn draw_star(canvas: &mut Canvas, c: Vec2, r: f32, fill: f32, pop: f32, color: Rgba) {
    let r = r * pop;
    let outline = star_points(c, r, 0.0);
    if fill > 0.01 {
        canvas.glow(c, r * 2.0, color.intensity(0.4 * fill));
        for p in outline.iter().step_by(2).take(5) {
            canvas.capsule(c, c + (*p - c) * 0.86, r * 0.26, color.intensity(0.9 * fill), 1.0);
        }
        canvas.circle_add(c, r * 0.58, color.intensity(0.9 * fill));
        canvas.polyline(&outline, 1.8, color.whiten(0.55).intensity(2.4 * fill), 1.0);
    } else {
        canvas.polyline(&outline, 1.3, color.intensity(0.28), 1.0);
    }
}

/// A crisp star for the egui layer: a lit one is filled (the pentagon in the middle
/// and the five tips, each convex so egui fills them right) with a bright outline;
/// an unlit one is a dim outline.
pub fn paint_star(p: &egui::Painter, c: egui::Pos2, r: f32, lit: bool, color: Color32) {
    let pts: Vec<egui::Pos2> = star_points(Vec2::new(c.x, c.y), r, 0.0).iter().map(|v| egui::Pos2::new(v.x, v.y)).collect();
    if lit {
        let fill = color.gamma_multiply(0.85);
        // Tips are the even vertices, the dips the odd ones.
        for k in 0..5 {
            let tip = pts[2 * k];
            let a = pts[(2 * k + 9) % 10];
            let b = pts[2 * k + 1];
            p.add(egui::Shape::convex_polygon(vec![a, tip, b, c], fill, egui::Stroke::NONE));
        }
        let inner: Vec<egui::Pos2> = (0..5).map(|k| pts[2 * k + 1]).collect();
        p.add(egui::Shape::convex_polygon(inner, fill, egui::Stroke::NONE));
        p.add(egui::Shape::line(pts, egui::Stroke::new((r * 0.11).max(1.4), color)));
    } else {
        p.add(egui::Shape::line(pts, egui::Stroke::new((r * 0.09).max(1.1), Color32::from_rgb(0x3a, 0x40, 0x6c))));
    }
}

/// The soft glow behind a lit star, on the canvas. `pop` scales it.
pub fn glow_star(canvas: &mut Canvas, c: Vec2, r: f32, fill: f32, pop: f32, color: Rgba) {
    if fill > 0.01 {
        canvas.glow(c, r * 2.2 * pop, color.intensity(0.42 * fill));
    }
}

/// Bronze, silver and gold as (GPU colour, egui colour).
pub fn medal_color(m: Medal) -> (Rgba, Color32) {
    match m {
        Medal::None => (Rgba::hex(0x5e668c), Color32::from_rgb(0x5E, 0x66, 0x8C)),
        Medal::Bronze => (Rgba::hex(0xd98a4a), Color32::from_rgb(0xd9, 0x8a, 0x4a)),
        Medal::Silver => (Rgba::hex(0xd5def2), Color32::from_rgb(0xd5, 0xde, 0xf2)),
        Medal::Gold => (Rgba::hex(0xfbbf24), Color32::from_rgb(0xfb, 0xbf, 0x24)),
    }
}

pub fn medal_name(m: Medal) -> &'static str {
    match m {
        Medal::None => "NO MEDAL",
        Medal::Bronze => "BRONZE",
        Medal::Silver => "SILVER",
        Medal::Gold => "GOLD",
    }
}

/// A medal: ribbon, rim and a star in the middle. `t` animates the shine; `pop`
/// scales it for the reveal.
pub fn draw_medal(canvas: &mut Canvas, c: Vec2, r: f32, m: Medal, pop: f32, t: f32) {
    let (col, _) = medal_color(m);
    let r = r * pop;
    if m == Medal::None {
        canvas.ring(c, r, 2.0, col.intensity(0.6), 1.0);
        canvas.ring(c, r * 0.72, 1.2, col.intensity(0.35), 1.0);
        return;
    }
    // Ribbon tails.
    let rib = Rgba::hex(0x22d3ee);
    canvas.capsule(c + Vec2::new(-r * 0.5, -r * 1.55), c + Vec2::new(-r * 0.22, -r * 0.55), r * 0.13, rib.intensity(0.7), 1.0);
    canvas.capsule(c + Vec2::new(r * 0.5, -r * 1.55), c + Vec2::new(r * 0.22, -r * 0.55), r * 0.13, rib.intensity(0.7), 1.0);
    canvas.glow(c, r * 2.6, col.intensity(0.45));
    canvas.circle_add(c, r, col.intensity(0.55));
    canvas.ring(c, r, 3.0, col.whiten(0.4).intensity(2.2), 1.0);
    canvas.ring(c, r * 0.76, 1.4, col.whiten(0.5).intensity(1.4), 1.0);
    let pts = star_points(c, r * 0.5, 0.0);
    for p in pts.iter().step_by(2).take(5) {
        canvas.capsule(c, c + (*p - c) * 0.8, r * 0.13, col.whiten(0.5).intensity(1.6), 1.0);
    }
    canvas.polyline(&pts, 1.6, col.whiten(0.7).intensity(2.6), 1.0);
    // A glint sweeping across the face.
    let sweep = ((t * 0.7).fract() * 2.4 - 0.7) * r;
    canvas.capsule(c + Vec2::new(sweep - r * 0.25, -r * 0.7), c + Vec2::new(sweep + r * 0.25, r * 0.7), r * 0.07, Rgba::WHITE.intensity(0.35), 1.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stars_have_ten_vertices_and_close() {
        let p = star_points(Vec2::new(10.0, 10.0), 20.0, 0.0);
        assert_eq!(p.len(), 11);
        assert!((p[0] - p[10]).length() < 1e-3);
        // Point up: the first vertex is above the centre (screen y grows downward).
        assert!(p[0].y < 10.0);
    }

    #[test]
    fn a_burst_makes_sparks_that_die_out() {
        let mut s = Sparkles::new(1);
        assert!(s.is_empty());
        s.burst(Vec2::new(100.0, 100.0), Rgba::hex(0xfbbf24), 30);
        s.shower(Vec2::new(200.0, 50.0), 300.0, &[Rgba::hex(0xfbbf24), Rgba::hex(0x22d3ee)]);
        assert!(s.len() >= 30);
        let mut canvas = Canvas::new();
        s.draw(&mut canvas);
        assert!(!canvas.is_empty());
        for _ in 0..200 {
            s.update(1.0 / 60.0);
        }
        assert!(s.is_empty());
    }

    #[test]
    fn medals_are_drawn_for_every_rank() {
        for m in [Medal::None, Medal::Bronze, Medal::Silver, Medal::Gold] {
            let mut canvas = Canvas::new();
            draw_medal(&mut canvas, Vec2::new(50.0, 50.0), 30.0, m, 1.0, 0.3);
            assert!(!canvas.is_empty(), "{m:?}");
        }
        assert!(medal_color(Medal::Gold).1 != medal_color(Medal::Silver).1);
    }
}
