//! An armed wormhole hit pays triple and transports the ball.
use super::{arcade_impl, ArcadeEvent, Core, Rules, ZONE_TOP};
use crate::sim::FieldEvent;
use crate::statics::{RingPath, TargetRing};
use crate::tunables::Tunables;
use glam::Vec2;
use rand::Rng;

/// A pass through the ring by an armed ball is worth this many times the wall points.
pub const HIT_MULT: u32 = 3;
/// Radius of the first ring.
pub const START_RADIUS: f32 = 0.12;
/// Smallest the ring gets.
pub const MIN_RADIUS: f32 = 0.06;
/// The ring shrinks to this fraction of its radius on every hit.
pub const SHRINK: f32 = 0.93;
/// Ball speed gain per return (a ratchet: after the n-th return the ball is moving at
/// least `respawn_speed * SPEED_GAIN^n`). Not in the first version: without it nothing
/// escalated and a bot that never missed a slow ball played for ever.
pub const SPEED_GAIN: f32 = 1.02;
/// Hits after which the ring starts moving on a line.
pub const LINE_FROM: u32 = 5;
/// Hits after which the ring moves on a circle.
pub const CIRCLE_FROM: u32 = 10;
/// Length of the line path.
pub const LINE_LEN: f32 = 0.3;
/// Seconds per there-and-back on the line.
pub const LINE_PERIOD: f32 = 5.0;
/// Radius of the circle path.
pub const CIRCLE_RADIUS: f32 = 0.15;
/// Seconds per lap on the circle.
pub const CIRCLE_PERIOD: f32 = 6.0;

/// The Bullseye game.
pub struct Bullseye {
    core: Core,
    scored_entry: bool,
    hits: u32,
    radius: f32,
}

impl Bullseye {
    /// A new game with default tunables.
    pub fn new(seed: u64) -> Bullseye {
        Bullseye::with_tunables(seed, Tunables::default())
    }

    /// A new game with explicit tunables.
    pub fn with_tunables(seed: u64, tunables: Tunables) -> Bullseye {
        let mut g = Bullseye {
            core: Core::new(seed, 6, tunables),
            scored_entry: false,
            hits: 0,
            radius: START_RADIUS,
        };
        g.place_ring(true);
        g
    }

    /// Rings passed so far.
    pub fn hits(&self) -> u32 {
        self.hits
    }

    /// Where the ring is now and how big: `(centre, radius)`.
    pub fn ring(&self) -> (Vec2, f32) {
        self.core
            .sim
            .rings_at(self.core.sim.time())
            .first()
            .map_or((Vec2::ZERO, self.radius), |r| (r.1, r.2))
    }

    fn place_ring(&mut self, first: bool) {
        let top = self.core.top();
        let ring = if self.hits >= CIRCLE_FROM {
            let r = CIRCLE_RADIUS;
            let c = self.core.place_in(
                (0.12 + r, 0.88 - r),
                (ZONE_TOP + 0.25 + r, top - 0.15 - r),
                &[],
                top,
            );
            let c = c.unwrap_or(Vec2::new(0.5, 1.3));
            TargetRing {
                id: 0,
                pos: c + Vec2::new(r, 0.0),
                radius: self.radius,
                path: RingPath::Circle {
                    radius: r,
                    period: CIRCLE_PERIOD,
                },
            }
        } else if self.hits >= LINE_FROM {
            let horizontal = self.core.rng.gen_bool(0.5);
            let (xr, yr) = if horizontal {
                ((0.12, 0.88 - LINE_LEN), (ZONE_TOP + 0.25, top - 0.15))
            } else {
                ((0.12, 0.88), (ZONE_TOP + 0.25, top - 0.15 - LINE_LEN))
            };
            let p = self
                .core
                .place_in(xr, yr, &[], top)
                .unwrap_or(Vec2::new(0.4, 1.2));
            let to = p + if horizontal {
                Vec2::new(LINE_LEN, 0.0)
            } else {
                Vec2::new(0.0, LINE_LEN)
            };
            TargetRing {
                id: 0,
                pos: p,
                radius: self.radius,
                path: RingPath::Line {
                    to,
                    period: LINE_PERIOD,
                },
            }
        } else {
            let p = if first {
                self.core.place_in((0.2, 0.8), (1.2, 1.7), &[], top)
            } else {
                self.core.place(&[], top)
            };
            TargetRing::still(0, p.unwrap_or(Vec2::new(0.5, 1.4)), self.radius)
        };
        self.core.extras.rings = vec![ring];
        self.core.apply();
    }
}

impl Rules for Bullseye {
    const KIND: super::ArcadeKind = super::ArcadeKind::Bullseye;
    fn core(&mut self) -> &mut Core {
        &mut self.core
    }
    fn on_return(&mut self, ball: crate::layout::BallId) {
        let ramp =
            self.core.sim.tunables().respawn_speed * SPEED_GAIN.powi(self.core.returns as i32);
        self.core.floor = ramp.min(super::SAFE_MAX_SPEED);
        self.core.raise_speed(ball, ramp);
    }
    fn on_field(&mut self, ev: &FieldEvent) {
        if let FieldEvent::TargetHit { id: 0, ball } = ev {
            if self.core.extras.rings.is_empty() {
                return;
            }
            let speed = self.core.speed_of(*ball);
            let at = self.ring().0;
            self.scored_entry = self.core.disarm(*ball);
            if self.scored_entry {
                self.hits += 1;
                self.radius = (self.radius * SHRINK).max(MIN_RADIUS);
                self.core
                    .score_points(HIT_MULT * super::wall_points(speed), at, speed);
            }
            self.core.events.push(ArcadeEvent::Collapsed { pos: at });
            self.core.sim.remove_ball(*ball);
            self.core.extras.rings.clear();
            self.core.apply();
            self.core.portal_sunk(0, *ball, speed);
        }
    }
    fn tick(&mut self, _: f32) {
        if self.core.in_transit() == 0
            && self.core.launches.is_empty()
            && self.core.extras.rings.is_empty() {
            self.place_ring(false);
            let pos = self.ring().0;
            if self
                .core
                .sim
                .balls()
                .iter()
                .any(|b| b.pos.distance(pos) < self.radius + 0.10)
            {
                self.core.extras.rings.clear();
                self.core.apply();
                return;
            }
            if self.scored_entry {
                self.core.events.push(ArcadeEvent::RingMoved { pos });
            }
        }
    }
}

arcade_impl!(Bullseye { fn pending_portals(&self)->&[(u8,f32)] {self.core.pending_portals()} });

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arcade::{wall_points, Arcade};

    /// Fire a ball straight up through the ring at `speed`; `(score, hits)`.
    fn pass(armed: bool, speed: f32) -> (u32, u32) {
        let mut g = Bullseye::new(2);
        g.core.first_drop = 100.0;
        let (c, _) = g.ring();
        g.core
            .sim
            .spawn_ball_at(5, c - Vec2::new(0.0, 0.2), Vec2::new(0.0, speed), None);
        if armed {
            g.core.armed.push(5);
        }
        for _ in 0..60 {
            g.step(1.0 / 120.0);
        }
        (g.score(), g.hits())
    }

    #[test]
    fn an_armed_pass_scores_three_times_the_wall_points_and_disarms() {
        let (score, hits) = pass(true, 1.6);
        assert_eq!(score, 3 * wall_points(1.6));
        assert_eq!(hits, 1);
        let (fast, _) = pass(true, 2.4);
        assert_eq!(fast, 3 * wall_points(2.4));
        assert!(fast > score);
    }

    #[test]
    fn an_unarmed_pass_transports_without_scoring_or_advancing() {
        let mut g = Bullseye::new(2);
        g.core.first_drop = 100.0;
        let p = g.ring().0;
        g.core.sim.spawn_ball_at(5, p, Vec2::Y, None);
        g.step(0.02);
        assert_eq!((g.score(), g.hits()), (0, 0));
        assert_eq!(g.warnings().len(), 1);
    }
}

#[cfg(test)]
mod transit_tests {
    use super::*;
    use crate::arcade::Arcade;

    #[test]
    fn one_entrance_one_winner_and_no_automatic_second_hit() {
        let mut g = Bullseye::new(7);
        g.core.first_drop = 100.0;
        let p = g.ring().0;
        for id in [3, 4] {
            g.core.sim.spawn_ball_at(id, p, Vec2::Y * 2.0, None);
            g.core.armed.push(id);
        }
        g.step(0.01);
        assert_eq!(g.hits(), 1);
        assert_eq!(g.warnings().len(), 1);
        assert_eq!(g.sim().balls().len(), 1);
        assert!(g.sim().extras().rings.is_empty());
        g.step(2.0);
        assert!(!g.finished());
        assert!(g.sim().ball(3).is_some());
        assert_eq!(g.hits(), 1);
    }

    #[test]
    fn entrance_follows_the_designed_paths() {
        let mut g = Bullseye::new(8);
        for hits in [0, 5, 10] {
            g.hits = hits;
            g.place_ring(false);
            assert!(matches!(
                (hits, g.core.extras.rings[0].path),
                (0, RingPath::Still) | (5, RingPath::Line { .. }) | (10, RingPath::Circle { .. })
            ));
        }
    }
}
