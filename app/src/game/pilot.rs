//! A scripted thumb driver for staging specific moments (screenshot
//! verification, demos, a future tutorial): track the ball with a taut band,
//! catch and hold it, or catch it and pull apart fast enough to warn.

use twang_core::{touches_for_ends, BandState, FieldSim, Vec2};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PilotMode {
    /// Wide band under the ball: bounces.
    Taut,
    /// Narrow band under the ball; once caught, keep holding.
    Hold,
    /// Catch with a very narrow band, then widen fast (near-snap warning).
    NearSnap,
    /// Band held wide at ~95% of `max_width` (inside the stretch warning, short of the snap).
    Stretch,
    /// Thumbs pinched ~0.2 apart under the lowest incoming ball and held, so the
    /// band overcharges and splits what it hits (dev knob `pilot=pinch`).
    Pinch,
    /// Thumbs ~0.4 apart (outside `overcharge_gap`, inside `min_width + 2 * band_offset`
    /// = 0.5): a plain taut band at `min_width` (dev knob `pilot=tight`).
    Tight,
    /// No thumbs at all (concede, become a ghost).
    Idle,
}

impl PilotMode {
    /// The dev-knob spelling (`pilot=pinch|taut|hold|nearsnap`).
    pub fn from_knob(s: &str) -> Option<PilotMode> {
        match s {
            "pinch" => Some(PilotMode::Pinch),
            "stretch" => Some(PilotMode::Stretch),
            "tight" => Some(PilotMode::Tight),
            "taut" => Some(PilotMode::Taut),
            "hold" => Some(PilotMode::Hold),
            "nearsnap" => Some(PilotMode::NearSnap),
            _ => None,
        }
    }
}

/// Gap between the two pinched thumbs, field units (inside `overcharge_gap`).
const PINCH_GAP: f32 = 0.2;
/// Gap between the thumbs of [`PilotMode::Tight`].
const TIGHT_GAP: f32 = 0.4;
/// How wide [`PilotMode::Stretch`] holds the band, as a fraction of `max_width`.
const STRETCH_FRAC: f32 = 0.95;
/// How fast the pinched pair may slide, field units per second.
const PINCH_SLEW: f32 = 2.0;

pub struct Pilot {
    pub mode: PilotMode,
    width: f32,
    center: f32,
    held_for: f32,
}

/// Band height (field units): where the band ends sit. The thumbs are `band_lift`
/// below that (0.45 with the default 0.05), inside the touch zone (0.56).
const BAND_Y: f32 = 0.5;

impl Pilot {
    pub fn new(mode: PilotMode) -> Pilot {
        Pilot { mode, width: 0.2, center: 0.5, held_for: 0.0 }
    }

    /// Thumb points for this frame.
    pub fn touches(&mut self, sim: &FieldSim, dt: f32) -> Vec<Vec2> {
        let t = sim.tunables();
        if self.mode == PilotMode::Idle {
            return Vec::new();
        }
        let band_y = BAND_Y;
        // Track the lowest ball that is coming down (or any ball).
        let target = sim
            .balls()
            .iter()
            .filter(|b| !b.is_held())
            .min_by(|a, b| {
                let ka = if a.vel.y < 0.0 { a.pos.y } else { a.pos.y + 10.0 };
                let kb = if b.vel.y < 0.0 { b.pos.y } else { b.pos.y + 10.0 };
                ka.total_cmp(&kb)
            })
            .map(|b| {
                // Predict x at the band height with wall reflections.
                let tt = if b.vel.y < -1e-3 { ((b.pos.y - band_y) / -b.vel.y).max(0.0) } else { 0.0 };
                let mut x = b.pos.x + b.vel.x * tt;
                let (lo, hi) = (t.ball_radius, 1.0 - t.ball_radius);
                for _ in 0..4 {
                    if x < lo {
                        x = 2.0 * lo - x;
                    }
                    if x > hi {
                        x = 2.0 * hi - x;
                    }
                }
                x
            });
        let state = sim.band_state();
        let holding = state == BandState::Holding;
        if holding {
            self.held_for += dt;
        } else {
            self.held_for = 0.0;
        }
        let want_w = match self.mode {
            PilotMode::Taut => 0.5,
            PilotMode::Hold => 0.14,
            PilotMode::NearSnap => {
                if holding && self.held_for > 0.35 {
                    // Pull apart at ~95% of the snap rate (inside the warning zone).
                    (self.width + t.snap_rate * 0.95 * dt).min(t.max_width)
                } else {
                    0.04
                }
            }
            PilotMode::Stretch => t.max_width * STRETCH_FRAC,
            PilotMode::Pinch | PilotMode::Tight | PilotMode::Idle => 0.0,
        };
        if matches!(self.mode, PilotMode::Pinch | PilotMode::Tight) {
            // Held pinch: the touch points, not the band ends, are `gap` apart.
            let gap = if self.mode == PilotMode::Pinch { PINCH_GAP } else { TIGHT_GAP };
            if let Some(x) = target {
                let want = x.clamp(gap * 0.5, 1.0 - gap * 0.5);
                let step = PINCH_SLEW * dt;
                self.center += (want - self.center).clamp(-step, step);
            }
            let h = gap * 0.5;
            let y = BAND_Y - t.band_lift;
            return vec![Vec2::new(self.center - h, y), Vec2::new(self.center + h, y)];
        }
        self.width = want_w.max(t.min_width);
        if !holding {
            if let Some(x) = target {
                self.center = x.clamp(self.width * 0.5 + 0.02, 0.98 - self.width * 0.5);
            }
        }
        let h = self.width * 0.5;
        touches_for_ends(Vec2::new(self.center - h, BAND_Y), Vec2::new(self.center + h, BAND_Y), t).to_vec()
    }
}
