//! Pegs: pop every peg, clear the board.
//!
//! A board of [`START_PEGS`] pegs (static bumpers of radius [`PEG_RADIUS`]) in one of
//! four patterns (rows, diamond, arc, zig-zag), y in 1.05..1.85. A ball hitting a peg
//! pops it for [`wall_points`](super::wall_points) of the ball's speed, armed or not.
//! Clearing the board scores +10 and puts up a new one with 2 more pegs (up to
//! [`MAX_PEGS`]) in the next pattern. The back-wall rule applies as in every game.

use super::{arcade_impl, ArcadeEvent, Core, Rules};
use crate::sim::FieldEvent;
use crate::statics::StaticBumper;
use crate::tunables::Tunables;
use glam::Vec2;
use rand::Rng;
use std::f32::consts::PI;

/// Pegs on the first board.
pub const START_PEGS: usize = 12;
/// Most pegs on a board.
pub const MAX_PEGS: usize = 20;
/// Radius of a peg.
pub const PEG_RADIUS: f32 = 0.035;
/// Bonus for clearing a board.
pub const CLEAR_BONUS: u32 = 10;
/// Number of patterns.
pub const PATTERNS: usize = 4;

/// The Pegs game.
pub struct Pegs {
    core: Core,
    /// Each peg of the board: its place, `None` once popped.
    pegs: Vec<Option<Vec2>>,
    /// For each bumper in the sim, which peg it is.
    slots: Vec<usize>,
    pattern: usize,
    count: usize,
    dirty: bool,
    /// Where the last peg was and how fast the ball hit it.
    last_pop: (Vec2, f32),
}

impl Pegs {
    /// A new game with default tunables.
    pub fn new(seed: u64) -> Pegs {
        Pegs::with_tunables(seed, Tunables::default())
    }

    /// A new game with explicit tunables.
    pub fn with_tunables(seed: u64, tunables: Tunables) -> Pegs {
        let mut core = Core::new(seed, 5, tunables);
        let pattern = core.rng.gen_range(0..PATTERNS);
        let mut g = Pegs {
            core,
            pegs: Vec::new(),
            slots: Vec::new(),
            pattern,
            count: START_PEGS,
            dirty: false,
            last_pop: (Vec2::new(0.5, 1.4), 0.0),
        };
        g.new_board();
        g
    }

    /// Pegs still standing.
    pub fn pegs_left(&self) -> usize {
        self.pegs.iter().flatten().count()
    }

    /// Which pattern the current board uses (0 rows, 1 diamond, 2 arc, 3 zig-zag).
    pub fn pattern(&self) -> usize {
        self.pattern
    }

    fn new_board(&mut self) {
        self.pegs = pattern_points(self.pattern, self.count)
            .into_iter()
            .map(Some)
            .collect();
        self.sync();
    }

    /// Rebuild the sim's bumpers from the pegs left.
    fn sync(&mut self) {
        self.slots.clear();
        self.core.extras.bumpers.clear();
        for (i, p) in self.pegs.iter().enumerate() {
            if let Some(pos) = p {
                self.slots.push(i);
                self.core.extras.bumpers.push(StaticBumper {
                    pos: *pos,
                    radius: PEG_RADIUS,
                });
            }
        }
        self.core.apply();
        self.dirty = false;
    }
}

/// `n` peg positions in a pattern, all inside x 0.15..0.85, y 1.05..1.85, none in the
/// drop column near the top.
pub fn pattern_points(pattern: usize, n: usize) -> Vec<Vec2> {
    let mut pts: Vec<Vec2> = Vec::with_capacity(n);
    match pattern % PATTERNS {
        0 => {
            // Rows, alternate rows shifted.
            let rows = if n <= 15 { 3 } else { 4 };
            for r in 0..rows {
                let c = n / rows + usize::from(r < n % rows);
                let y = 1.10 + 0.60 * r as f32 / (rows - 1) as f32;
                for i in 0..c {
                    let (x0, x1) = if r % 2 == 0 {
                        (0.20, 0.80)
                    } else {
                        (0.26, 0.74)
                    };
                    let x = if c == 1 {
                        0.5
                    } else {
                        x0 + (x1 - x0) * i as f32 / (c - 1) as f32
                    };
                    pts.push(Vec2::new(x, y));
                }
            }
        }
        1 => {
            // A diamond outline round (0.5, 1.45).
            let (cx, cy, hw, hh) = (0.5, 1.45, 0.30, 0.33);
            let corners = [(cx, cy + hh), (cx + hw, cy), (cx, cy - hh), (cx - hw, cy)];
            for i in 0..n {
                let s = i as f32 / n as f32 * 4.0;
                let e = (s as usize).min(3);
                let f = s - e as f32;
                let (a, b) = (corners[e], corners[(e + 1) % 4]);
                pts.push(Vec2::new(a.0 + (b.0 - a.0) * f, a.1 + (b.1 - a.1) * f));
            }
        }
        2 => {
            // A rainbow arc (two when the board is big).
            let outer = if n > 14 { n * 11 / 20 } else { n };
            let arc = |pts: &mut Vec<Vec2>, k: usize, rx: f32, ry: f32| {
                for i in 0..k {
                    let a = (10.0 + 160.0 * (i as f32 + 0.5) / k as f32) * PI / 180.0;
                    pts.push(Vec2::new(0.5 + rx * a.cos(), 1.05 + ry * a.sin()));
                }
            };
            arc(&mut pts, outer, 0.34, 0.70);
            arc(&mut pts, n - outer, 0.20, 0.42);
        }
        _ => {
            // A zig-zag line.
            let v = [
                Vec2::new(0.2, 1.1),
                Vec2::new(0.8, 1.3),
                Vec2::new(0.2, 1.5),
                Vec2::new(0.8, 1.7),
            ];
            let seg = |i: usize| v[i + 1] - v[i];
            let total: f32 = (0..3).map(|i| seg(i).length()).sum();
            for i in 0..n {
                let mut d = total * i as f32 / (n.max(2) - 1) as f32;
                let mut s = 0;
                while s < 2 && d > seg(s).length() {
                    d -= seg(s).length();
                    s += 1;
                }
                pts.push(v[s] + seg(s) * (d / seg(s).length()).min(1.0));
            }
        }
    }
    for p in &mut pts {
        if (p.x - 0.5).abs() < 0.10 && p.y > 1.70 {
            p.y = 1.70;
        }
    }
    pts
}

impl Rules for Pegs {
    const KIND: super::ArcadeKind = super::ArcadeKind::Pegs;
    fn core(&mut self) -> &mut Core {
        &mut self.core
    }
    fn on_field(&mut self, ev: &FieldEvent) {
        if let FieldEvent::StaticBumperHit { id, bumper } = ev {
            let Some(&slot) = self.slots.get(*bumper as usize) else {
                return;
            };
            if let Some(pos) = self.pegs[slot].take() {
                self.dirty = true;
                self.core.events.push(ArcadeEvent::Popped { pos });
                // The peg has already sped the ball up; the speed at the hit is before that.
                let gain = self.core.sim.tunables().bumper_gain.max(1.0);
                let speed = self.core.speed_of(*id) / gain;
                let points = super::wall_points(speed);
                self.core.score_points(points, pos, speed);
                self.last_pop = (pos, speed);
            }
        }
    }
    fn tick(&mut self, _dt: f32) {
        if !self.dirty {
            return;
        }
        if self.pegs.iter().all(Option::is_none) {
            let (pos, speed) = self.last_pop;
            self.core.score_points(CLEAR_BONUS, pos, speed);
            self.core.events.push(ArcadeEvent::BoardCleared);
            self.count = (self.count + 2).min(MAX_PEGS);
            self.pattern = (self.pattern + 1) % PATTERNS;
            self.new_board();
        } else {
            self.sync();
        }
    }
}

arcade_impl!(Pegs {});

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arcade::{wall_points, Arcade};

    /// Shoot a ball straight up at the first peg at `speed`; the points of the pop.
    fn pop_at(speed: f32) -> (u32, u32) {
        let mut g = Pegs::new(3);
        g.core.first_drop = 100.0;
        let peg = g.pegs.iter().flatten().next().copied().unwrap();
        g.core.sim.spawn_ball_at(
            5,
            peg - Vec2::new(0.0, 0.2),
            Vec2::new(0.0, speed),
            None,
        );
        for _ in 0..90 {
            g.step(1.0 / 120.0);
            let pts: Vec<u32> = g
                .events()
                .iter()
                .filter_map(|e| match e {
                    ArcadeEvent::Scored { points, .. } => Some(*points),
                    _ => None,
                })
                .collect();
            if g.events().iter().any(|e| matches!(e, ArcadeEvent::Popped { .. })) {
                // Armed or not makes no difference to a pop.
                return (pts[0], g.score());
            }
        }
        panic!("no pop at {speed}");
    }

    #[test]
    fn a_pop_is_worth_the_ball_speed_armed_or_not() {
        let (slow, _) = pop_at(0.8);
        let (mid, _) = pop_at(1.6);
        let (fast, _) = pop_at(2.4);
        assert_eq!(slow, wall_points(0.8));
        assert_eq!(mid, wall_points(1.6));
        assert_eq!(fast, wall_points(2.4));
        assert!(slow < mid && mid < fast, "{slow} {mid} {fast}");
    }

    #[test]
    fn clearing_the_board_is_worth_ten() {
        assert_eq!(CLEAR_BONUS, 10);
    }
}
