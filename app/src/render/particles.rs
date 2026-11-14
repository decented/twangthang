//! Pooled CPU particle system (~2k particles), in field coordinates.

use super::{Canvas, Rgba};
use crate::util::Rng;
use twang_core::Vec2;

/// Pool size (about 2k).
pub const POOL: usize = 2048;

#[derive(Clone, Copy, Debug)]
pub struct Particle {
    pub pos: Vec2,
    pub vel: Vec2,
    /// Seconds left.
    pub life: f32,
    pub max_life: f32,
    /// Radius in field units.
    pub size: f32,
    pub color: Rgba,
    /// Velocity damping per second.
    pub drag: f32,
    /// Acceleration (field units/s^2, y up).
    pub accel: Vec2,
    /// Stretch along velocity (0 = round spark).
    pub streak: f32,
}

impl Default for Particle {
    fn default() -> Self {
        Particle {
            pos: Vec2::ZERO,
            vel: Vec2::ZERO,
            life: 0.5,
            max_life: 0.5,
            size: 0.006,
            color: Rgba::WHITE,
            drag: 2.0,
            accel: Vec2::ZERO,
            streak: 0.0,
        }
    }
}

/// Burst description.
#[derive(Clone, Copy, Debug)]
pub struct Burst {
    pub count: usize,
    pub speed: (f32, f32),
    /// Mean direction and half-spread in radians (`None` = all directions).
    pub dir: Option<(Vec2, f32)>,
    pub life: (f32, f32),
    pub size: (f32, f32),
    pub color: Rgba,
    pub drag: f32,
    pub accel: Vec2,
    pub streak: f32,
}

impl Default for Burst {
    fn default() -> Self {
        Burst {
            count: 16,
            speed: (0.2, 0.8),
            dir: None,
            life: (0.25, 0.6),
            size: (0.004, 0.009),
            color: Rgba::WHITE,
            drag: 3.0,
            accel: Vec2::ZERO,
            streak: 0.03,
        }
    }
}

pub struct Particles {
    items: Vec<Particle>,
    next: usize,
    rng: Rng,
}

impl Default for Particles {
    fn default() -> Self {
        Self::new(1)
    }
}

impl Particles {
    pub fn new(seed: u64) -> Particles {
        Particles { items: Vec::with_capacity(POOL), next: 0, rng: Rng::new(seed) }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.next = 0;
    }

    pub fn rng(&mut self) -> &mut Rng {
        &mut self.rng
    }

    /// Add one particle; when the pool is full the oldest slot is reused.
    pub fn emit(&mut self, p: Particle) {
        if self.items.len() < POOL {
            self.items.push(p);
        } else {
            self.items[self.next] = p;
            self.next = (self.next + 1) % POOL;
        }
    }

    pub fn burst(&mut self, pos: Vec2, b: &Burst) {
        for _ in 0..b.count {
            let ang = match b.dir {
                Some((d, spread)) => d.y.atan2(d.x) + self.rng.signed() * spread,
                None => self.rng.f32() * std::f32::consts::TAU,
            };
            let sp = self.rng.range(b.speed.0, b.speed.1);
            let life = self.rng.range(b.life.0, b.life.1);
            let p = Particle {
                pos,
                vel: Vec2::new(ang.cos(), ang.sin()) * sp,
                life,
                max_life: life,
                size: self.rng.range(b.size.0, b.size.1),
                color: b.color,
                drag: b.drag,
                accel: b.accel,
                streak: b.streak,
            };
            self.emit(p);
        }
    }

    pub fn update(&mut self, dt: f32) {
        for p in &mut self.items {
            p.life -= dt;
            p.vel += p.accel * dt;
            p.vel *= (-p.drag * dt).exp();
            p.pos += p.vel * dt;
        }
        // Compact (keep order roughly stable for the ring index).
        let before = self.items.len();
        self.items.retain(|p| p.life > 0.0);
        if self.items.len() != before {
            self.next = 0;
        }
    }

    /// Draw additively. `xf` maps field → screen points, `scale` = points per unit.
    pub fn draw(&self, canvas: &mut Canvas, xf: impl Fn(Vec2) -> Vec2, scale: f32) {
        for p in &self.items {
            let t = (p.life / p.max_life).clamp(0.0, 1.0);
            let fade = t * t * (3.0 - 2.0 * t);
            let r = (p.size * scale * (0.4 + 0.6 * t)).max(0.6);
            let c = p.color.alpha(p.color.0[3] * fade);
            let a = xf(p.pos);
            if p.streak > 0.0 {
                let tail = xf(p.pos - p.vel * p.streak);
                canvas.capsule(a, tail, r, c, 1.0);
            } else {
                canvas.soft_circle(a, r, r * 0.8, c, 1.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_is_bounded_and_particles_expire() {
        let mut ps = Particles::new(3);
        for _ in 0..(POOL / 100 + 30) {
            ps.burst(Vec2::new(0.5, 1.0), &Burst { count: 100, ..Burst::default() });
        }
        assert_eq!(ps.len(), POOL);
        for _ in 0..120 {
            ps.update(1.0 / 60.0);
        }
        assert!(ps.is_empty());
    }
}
