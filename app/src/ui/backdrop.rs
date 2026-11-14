//! The space backdrop shared by every screen: the parallax starfield (the
//! nebula itself is drawn by the renderer's background pass).

use crate::render::starfield::Starfield;
use crate::render::Canvas;
use twang_core::Vec2;

pub struct Backdrop {
    stars: Starfield,
    /// 0..1: how fast the fastest ball is going (streaks the stars).
    pub speed01: f32,
}

impl Backdrop {
    pub fn new(seed: u64) -> Backdrop {
        Backdrop { stars: Starfield::new(seed), speed01: 0.0 }
    }

    pub fn update(&mut self, dt: f32) {
        self.stars.update(dt, self.speed01);
    }

    pub fn draw(&self, canvas: &mut Canvas, screen: Vec2) {
        self.stars.draw(canvas, screen);
    }
}
