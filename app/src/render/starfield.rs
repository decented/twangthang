//! Three-layer parallax starfield that drifts and streaks with ball speed.

use super::{Canvas, Rgba};
use crate::util::Rng;
use twang_core::Vec2;

struct Star {
    /// Normalised screen position (0..1).
    pos: Vec2,
    size: f32,
    bright: f32,
    twinkle: f32,
    tint: f32,
}

pub struct Starfield {
    layers: [Vec<Star>; 3],
    time: f32,
    /// Smoothed streak amount (0..1).
    streak: f32,
}

const SPEED: [f32; 3] = [0.004, 0.010, 0.022];
const COUNT: [usize; 3] = [90, 55, 28];

impl Starfield {
    pub fn new(seed: u64) -> Starfield {
        let mut rng = Rng::new(seed);
        let mk = |n: usize, layer: usize, rng: &mut Rng| -> Vec<Star> {
            (0..n)
                .map(|_| Star {
                    pos: Vec2::new(rng.f32(), rng.f32()),
                    size: rng.range(0.5, 1.0) * (0.55 + layer as f32 * 0.4),
                    bright: rng.range(0.25, 1.0) * (0.45 + layer as f32 * 0.3),
                    twinkle: rng.range(0.0, std::f32::consts::TAU),
                    tint: rng.f32(),
                })
                .collect()
        };
        Starfield { layers: [mk(COUNT[0], 0, &mut rng), mk(COUNT[1], 1, &mut rng), mk(COUNT[2], 2, &mut rng)], time: 0.0, streak: 0.0 }
    }

    /// Advance; `speed01` is the fastest ball's speed relative to max (0..1).
    pub fn update(&mut self, dt: f32, speed01: f32) {
        self.time += dt;
        self.streak += (speed01.clamp(0.0, 1.0) - self.streak) * crate::util::smooth(3.0, dt);
        let boost = 1.0 + self.streak * 2.5;
        for (i, layer) in self.layers.iter_mut().enumerate() {
            for s in layer.iter_mut() {
                s.pos.y += SPEED[i] * boost * dt;
                if s.pos.y > 1.02 {
                    s.pos.y -= 1.04;
                }
            }
        }
    }

    pub fn draw(&self, canvas: &mut Canvas, screen: Vec2) {
        for (i, layer) in self.layers.iter().enumerate() {
            let k = (self.streak - 0.35).max(0.0) / 0.65;
            let streak_len = k * k * (1.5 + 3.5 * i as f32);
            for s in layer {
                let p = Vec2::new(s.pos.x * screen.x, s.pos.y * screen.y);
                let tw = 0.75 + 0.25 * (self.time * (1.3 + s.tint * 2.0) + s.twinkle).sin();
                let warm = Rgba::rgb(1.0, 0.85, 0.75);
                let cool = Rgba::rgb(0.7, 0.85, 1.0);
                let c = cool.lerp(warm, s.tint).intensity(s.bright * tw * 0.9);
                if streak_len > 1.5 {
                    canvas.capsule(p, p - Vec2::new(0.0, streak_len), s.size * 0.6, c.alpha(0.8), 1.0);
                } else {
                    canvas.soft_circle(p, s.size, s.size * 0.7, c, 1.0);
                }
                if i == 2 && s.bright > 1.0 {
                    canvas.glow(p, s.size * 5.0, c.intensity(0.15));
                }
            }
        }
    }
}
