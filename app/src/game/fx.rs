//! Screen-level juice: shake, flash, visual slow-mo, camera kick.

use crate::util::Rng;
use twang_core::Vec2;

/// Screen shake: a fixed amplitude (points) for a fixed time, decaying.
#[derive(Clone, Debug)]
pub struct Shake {
    amp: f32,
    left: f32,
    dur: f32,
    rng: Rng,
    offset: Vec2,
}

impl Default for Shake {
    fn default() -> Self {
        Shake { amp: 0.0, left: 0.0, dur: 1.0, rng: Rng::new(77), offset: Vec2::ZERO }
    }
}

impl Shake {
    /// Goal shake: 8 px for 250 ms.
    pub fn start(&mut self, amp: f32, secs: f32) {
        if amp >= self.amp * (self.left / self.dur.max(1e-3)) {
            self.amp = amp;
            self.left = secs;
            self.dur = secs.max(1e-3);
        }
    }

    pub fn update(&mut self, dt: f32) {
        self.left = (self.left - dt).max(0.0);
        if self.left > 0.0 {
            let k = self.amp * (self.left / self.dur);
            self.offset = Vec2::new(self.rng.signed(), self.rng.signed()) * k;
        } else {
            self.offset = Vec2::ZERO;
        }
    }

    pub fn offset(&self) -> Vec2 {
        self.offset
    }

    pub fn active(&self) -> bool {
        self.left > 0.0
    }
}

/// A fading timer (flashes, slow-mo windows, pulses). Value 1 → 0.
#[derive(Clone, Copy, Debug, Default)]
pub struct Fade {
    left: f32,
    dur: f32,
}

impl Fade {
    pub fn start(&mut self, secs: f32) {
        self.left = secs;
        self.dur = secs.max(1e-3);
    }

    pub fn update(&mut self, dt: f32) {
        self.left = (self.left - dt).max(0.0);
    }

    /// 1 at start, 0 when done.
    pub fn value(&self) -> f32 {
        if self.dur <= 0.0 {
            0.0
        } else {
            (self.left / self.dur).clamp(0.0, 1.0)
        }
    }

    pub fn active(&self) -> bool {
        self.left > 0.0
    }
}

/// Visual slow-mo: while active, effects run at `scale` speed (the sim does not).
#[derive(Clone, Copy, Debug, Default)]
pub struct SlowMo {
    t: Fade,
}

impl SlowMo {
    pub const SCALE: f32 = 0.25;

    /// 150 ms local slow-mo on a conceded goal.
    pub fn start(&mut self, secs: f32) {
        self.t.start(secs);
    }

    /// Effect-time multiplier for this frame.
    pub fn scale(&self) -> f32 {
        if self.t.active() {
            Self::SCALE
        } else {
            1.0
        }
    }

    pub fn update(&mut self, real_dt: f32) {
        self.t.update(real_dt);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shake_is_bounded_and_ends() {
        let mut s = Shake::default();
        s.start(8.0, 0.25);
        let mut max: f32 = 0.0;
        for _ in 0..10 {
            s.update(1.0 / 60.0);
            max = max.max(s.offset().x.abs()).max(s.offset().y.abs());
        }
        assert!(max <= 8.0 && max > 0.5);
        for _ in 0..20 {
            s.update(1.0 / 60.0);
        }
        assert_eq!(s.offset(), Vec2::ZERO);
        assert!(!s.active());
    }

    #[test]
    fn slowmo_scales_then_releases() {
        let mut m = SlowMo::default();
        assert_eq!(m.scale(), 1.0);
        m.start(0.15);
        assert_eq!(m.scale(), SlowMo::SCALE);
        m.update(0.2);
        assert_eq!(m.scale(), 1.0);
    }
}
