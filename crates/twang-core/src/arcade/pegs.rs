//! Shatter uses the former Pegs menu slot. Every wave has a deterministic layout.
use super::{arcade_impl, ArcadeEvent, Core, Rules};
use crate::sim::FieldEvent;
use crate::statics::StaticBumper;
use crate::tunables::Tunables;
use glam::Vec2;
use std::f32::consts::TAU;

const CLEAR_BONUS: u32 = 10;
const VANISH: Vec2 = Vec2::new(0.5, 1.5);

struct Rock {
    centre: Vec2,
    radius: f32,
    orbit: Option<(Vec2, f32)>,
    active: bool,
    broken: bool,
}

impl Rock {
    fn at(&self, wave: u32, elapsed: f32) -> Vec2 {
        let period = match wave {
            1..=30 => 12.0,
            31..=40 => 10.0,
            _ => 8.0,
        };
        let angle = elapsed * TAU / period;
        let offset = match self.orbit {
            Some((axes, phase)) => axes * Vec2::from_angle(angle + phase),
            None if wave > 20 => Vec2::new(0.03 * angle.sin(), 0.0),
            None => Vec2::ZERO,
        };
        self.centre + offset
    }
}

fn layout(wave: u32) -> Vec<Rock> {
    let mut rocks = vec![];
    let mut add = |x: f32, y: f32, size: u8, orbit: Option<(Vec2, f32)>| {
        let size = if wave > 10 {
            size.saturating_sub(1)
        } else {
            size
        };
        rocks.push(Rock {
            centre: Vec2::new(x, y - if wave > 10 { 0.10 } else { 0.0 }),
            radius: 0.035 + size as f32 * 0.010,
            orbit,
            active: false,
            broken: false,
        });
    };
    let wall = [0.10, 0.233, 0.367, 0.50, 0.633, 0.767, 0.90];
    match (wave - 1) % 10 + 1 {
        1 => {
            for x in [0.2, 0.8] {
                add(x, 1.30, 2, None);
                add(x, 1.70, 2, None);
                add(if x < 0.5 { 0.33 } else { 0.67 }, 1.50, 2, None);
            }
        }
        2 => {
            for y in [1.35, 1.65] {
                for x in [0.15, 0.35, 0.65, 0.85] {
                    add(x, y, 2, None);
                }
            }
        }
        3 => {
            for (x, y) in [
                (0.12, 1.25),
                (0.20, 1.47),
                (0.34, 1.64),
                (0.50, 1.72),
                (0.66, 1.64),
                (0.80, 1.47),
                (0.88, 1.25),
                (0.50, 1.40),
            ] {
                add(x, y, 1, None);
            }
        }
        4 => {
            for x in [0.34, 0.66] {
                for y in [1.65, 1.20] {
                    add(x, y, 1, None);
                }
            }
            for x in [0.20, 0.80] {
                for y in [1.52, 1.33] {
                    add(x, y, 1, None);
                }
            }
            add(0.50, 1.75, 1, None);
            add(0.50, 1.46, 1, None);
        }
        5 => {
            for y in [1.15, 1.65] {
                for x in [0.25, 0.50, 0.75] {
                    add(x, y, 1, None);
                }
            }
            for x in [0.14, 0.38, 0.62, 0.86] {
                add(x, 1.40, 1, None);
            }
        }
        6 => {
            for x in wall {
                add(x, 1.30, 1, None);
            }
            for x in [0.18, 0.34, 0.50, 0.66, 0.82] {
                add(x, 1.60, 1, None);
            }
        }
        7 => {
            for y in [1.20, 1.52] {
                for (i, x) in [0.12, 0.27, 0.42, 0.58, 0.73, 0.88].into_iter().enumerate() {
                    add(x, y + 0.12 * (i % 2) as f32, 0, None);
                }
            }
        }
        8 => {
            for y in [1.25, 1.45, 1.65] {
                for x in [0.10, 0.25, 0.75, 0.90] {
                    add(x, y, 0, None);
                }
            }
            for phase in [0.0, TAU / 2.0] {
                add(0.50, 1.45, 1, Some((Vec2::new(0.09, 0.20), phase)));
            }
        }
        9 => {
            for y in [1.25, 1.55] {
                for x in wall {
                    add(x, y, 1, None);
                }
            }
        }
        _ => {
            for i in 0..12 {
                let p = Vec2::new(0.50, 1.48) + 0.255 * Vec2::from_angle(TAU * i as f32 / 12.0);
                add(p.x, p.y, 0, None);
            }
            for i in 0..4 {
                add(
                    0.50,
                    1.48,
                    1,
                    Some((Vec2::splat(0.10), TAU * i as f32 / 4.0)),
                );
            }
        }
    }
    rocks
}

/// The Shatter trial, retaining the original Pegs entry point.
pub struct Pegs {
    core: Core,
    wave: u32,
    age: f32,
    rocks: Vec<Rock>,
    slots: Vec<usize>,
    last_hit: Option<(Vec2, f32)>,
    rock_points: u32,
}

impl Pegs {
    /// Start the opening wave with the standard field.
    pub fn new(seed: u64) -> Self {
        Self::with_tunables(seed, Tunables::default())
    }
    /// Start with the supplied physics configuration.
    pub fn with_tunables(seed: u64, tunables: Tunables) -> Self {
        Self {
            core: Core::new(seed, 5, tunables),
            wave: 1,
            age: 0.5,
            rocks: layout(1),
            slots: vec![],
            last_hit: None,
            rock_points: 0,
        }
    }
    /// Remaining asteroids, including those still approaching.
    pub fn pegs_left(&self) -> usize {
        self.rocks.iter().filter(|r| !r.broken).count()
    }
    /// Zero-based layout index in the ten-wave cycle.
    pub fn pattern(&self) -> usize {
        ((self.wave - 1) % 10) as usize
    }

    fn sync(&mut self) {
        self.core.extras.bumpers.clear();
        self.slots.clear();
        if self.age >= 2.0 {
            for (i, r) in self.rocks.iter_mut().enumerate() {
                if r.broken {
                    continue;
                }
                let p = r.at(self.wave, self.age - 2.0);
                if !r.active {
                    // Delay only this rock if the next 150 ms of a flight crosses it.
                    let radius = r.radius + self.core.sim.tunables().ball_radius;
                    if self.core.sim.balls().iter().any(|b| {
                        let t = ((p - b.pos).dot(b.vel) / b.vel.length_squared().max(1e-6))
                            .clamp(0.0, 0.15);
                        (b.pos + t * b.vel).distance(p) <= radius
                    }) {
                        continue;
                    }
                    r.active = true;
                }
                let mut rock = StaticBumper::still(p, r.radius);
                rock.look = 1 + i as u32 + 17 * self.wave;
                self.core.extras.bumpers.push(rock);
                self.slots.push(i);
            }
        }
        self.core.sim.arcade.as_mut().unwrap().shatter_slots.clone_from(&self.slots);
        self.core.apply();
    }
}

impl Rules for Pegs {
    const KIND: super::ArcadeKind = super::ArcadeKind::Pegs;
    fn core(&mut self) -> &mut Core {
        &mut self.core
    }
    fn on_field(&mut self, ev: &FieldEvent) {
        if let FieldEvent::StaticBumperHit { id, bumper } = *ev {
            let pos = self.core.extras.bumpers[bumper as usize].pos;
            let speed = self.core.incoming(id, bumper);
            self.core.events.push(ArcadeEvent::RockHit { pos });
            let points = super::wall_points(speed);
            self.rock_points += points;
            self.core.score_points(points, pos, speed);
            self.last_hit = Some((pos, speed));
        }
    }
    fn tick(&mut self, dt: f32) {
        self.age += dt;
        // Resolve destruction once after all contacts, including fragment-only
        // finishes. Fragment damage never enters the direct scoring path.
        let mut last_break = Vec2::ZERO;
        for (i, &slot) in self.slots.iter().enumerate() {
            if self.core.sim.rock_hp(i) == 0 {
                self.rocks[slot].broken = true;
                let pos = self.core.extras.bumpers[i].pos;
                self.core.events.push(ArcadeEvent::Popped { pos });
                last_break = pos;
            }
        }
        let direct = self.last_hit.take();
        if self.pegs_left() == 0 {
            let (pos, speed) = direct.unwrap_or((last_break, 0.0));
            self.core.score_points(CLEAR_BONUS, pos, speed);
            self.core.events.push(ArcadeEvent::BoardCleared);
            self.wave += 1;
            self.age = 0.0;
            self.rocks = layout(self.wave);
        }
        self.sync();
    }
}

arcade_impl!(Pegs {
    fn wave(&self)->u32 {self.wave}
    fn breakdown(&self) -> Option<(u32, u32)> {
        Some((self.rock_points, (self.wave - 1) * CLEAR_BONUS))
    }
    fn approaching(&self)->Vec<(Vec2,f32)>{
        if self.age<0.5{return vec![]}
        let u=((self.age-0.5)/1.5).min(1.0);
        let t=0.125+0.875*u*u/(u*u+2.5*(1.0-u).powi(2));
        self.rocks.iter().filter(|r|!r.active&&!r.broken).map(|r|{
            (VANISH.lerp(r.at(self.wave,(self.age-2.0).max(0.0)),t),r.radius*t)
        }).collect()
    }
});

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arcade::{wall_points, Arcade};
    #[test]
    fn waves_are_repeatable_and_the_opening_lane_is_clear() {
        for (i, n) in [6, 8, 8, 10, 10, 12, 12, 14, 14, 16]
            .into_iter()
            .enumerate()
        {
            for cycle in 0..5 {
                assert_eq!(layout(1 + i as u32 + 10 * cycle).len(), n);
            }
        }
        let mut g = Pegs::new(1);
        g.step(1.0);
        assert_eq!(g.approaching().len(), 6);
        assert!(g.sim().extras().bumpers.is_empty());
        g.step(1.0);
        assert_eq!(g.sim().extras().bumpers.len(), 6);
        assert_eq!(g.score(), 0);
    }
    #[test]
    fn even_a_full_drive_through_an_open_lane_pays_nothing() {
        let mut g = Pegs::new(1);
        g.core.first_drop = 0.0;
        g.age = 2.0;
        g.sync();
        g.core
            .sim
            .spawn_ball_at(5, Vec2::new(0.5, 1.1), Vec2::Y * 4.8, None);
        g.core.armed.push(5);
        g.step(0.22);
        assert!(g.sim().ball(5).unwrap().vel.y < 0.0);
        assert_eq!(g.score(), 0);
        assert_eq!(g.breakdown(), Some((0, 0)));
        assert!(!g.core.armed.contains(&5));
    }

    #[test]
    fn fragment_finishing_the_wave_pays_only_one_bonus() {
        let mut g = Pegs::new(0);
        g.core.first_drop = 0.0;
        g.age = 2.0;
        g.rocks.truncate(2);
        let source = Vec2::new(0.25, 1.25);
        // Straight on from the ball that breaks the first: the middle fragment
        // always hits it and the other four always miss.
        let target = source + Vec2::new(0.0, 0.2);
        g.rocks[0].centre = source;
        g.rocks[1].centre = target;
        g.sync();
        let h = 1.0 / 120.0;
        g.core.sim.spawn_ball_at(7, target - Vec2::Y * 0.10, Vec2::Y * 2.4, None);
        g.step(h);
        assert_eq!(g.sim().rock_hp(1), 1);
        g.core.sim.remove_ball(7);
        g.core.sim.spawn_ball_at(8, source - Vec2::Y * 0.10, Vec2::Y * 3.2, None);
        g.step(h);
        assert_eq!(g.sim().fragments().count(), 5);
        assert_eq!(g.breakdown(), Some((10, 0)));
        g.step(0.25);
        assert_eq!(g.wave(), 2);
        assert_eq!(g.breakdown(), Some((10, CLEAR_BONUS)));
        let awards: Vec<_> = g.events().iter().filter_map(|e| match e {
            ArcadeEvent::Scored { points, pos, speed, .. } => Some((*points, *pos, *speed)),
            _ => None,
        }).collect();
        assert_eq!(awards, vec![(CLEAR_BONUS, target, 0.0)]);
        assert!(!g.events().iter().any(|e| matches!(e, ArcadeEvent::RockHit { .. })));
        assert_eq!(g.events().iter().filter(|e| matches!(e, ArcadeEvent::BoardCleared)).count(), 1);
        assert_eq!(g.events().iter().filter(|e| matches!(e, ArcadeEvent::Popped { pos } if *pos == target)).count(), 1);
        g.step(0.15);
        assert_eq!(g.score(), 10 + CLEAR_BONUS);
        assert!(!g.events().iter().any(|e| matches!(e, ArcadeEvent::BoardCleared | ArcadeEvent::Scored { .. })));
    }

    #[test]
    fn same_step_partial_hits_sum_to_five_and_only_then_award_the_wave() {
        let mut g = Pegs::new(12);
        g.core.first_drop = 0.0;
        g.age = 2.0;
        g.rocks.truncate(1);
        g.sync();
        let pos = g.core.extras.bumpers[0].pos;
        for (id, speed) in [(7, 1.6), (8, 2.0), (9, 4.8)] {
            g.core.sim.spawn_ball_at(id, pos - Vec2::Y * 0.091, Vec2::Y * speed, None);
        }
        g.step(1.0 / 120.0);
        assert_eq!(g.breakdown(), Some((5, CLEAR_BONUS)));
        assert_eq!(g.wave(), 2);
        assert_eq!(g.events().iter().filter(|e| matches!(e, ArcadeEvent::Popped { .. })).count(), 1);
        assert_eq!(g.sim().fragments().count(), 0);
        assert!(g.sim().ball(9).unwrap().vel.y > 0.0);
    }

    #[test]
    fn compacted_slots_never_redirect_a_break_to_the_survivor() {
        let mut g = Pegs::new(3);
        g.core.first_drop = 0.0;
        g.age = 2.0;
        g.rocks.truncate(2);
        g.sync();
        let first = g.core.extras.bumpers[0].pos;
        let second = g.core.extras.bumpers[1].pos;
        for (id, at) in [(5, first), (6, second)] {
            g.core.sim.spawn_ball_at(id, at - Vec2::Y * 0.10, Vec2::Y * 2.6, None);
            g.step(0.05);
            let pops: Vec<_> = g.events().iter().filter_map(|e| match e {
                ArcadeEvent::Popped { pos } => Some(*pos),
                _ => None,
            }).collect();
            assert_eq!(pops, vec![at]);
            assert!(!g.events().iter().any(|e| matches!(e,
                ArcadeEvent::Field(FieldEvent::StaticBumperHit { .. }))));
            let awards: Vec<_> = g.events().iter().filter_map(|e| match e {
                ArcadeEvent::Scored { points, pos, .. } => Some((*points, *pos)),
                _ => None,
            }).collect();
            if id == 5 {
                assert_eq!(g.core.extras.bumpers.len(), 1);
                assert_eq!(g.core.extras.bumpers[0].pos, second);
                assert_eq!(awards, vec![(wall_points(2.6), first)]);
                assert_eq!(g.wave(), 1);
            } else {
                assert_eq!(awards, vec![(wall_points(2.6), second), (CLEAR_BONUS, second)]);
                assert_eq!(g.events().iter().filter(|e| matches!(e, ArcadeEvent::BoardCleared)).count(), 1);
                assert!(g.core.extras.bumpers.is_empty());
                assert_eq!(g.wave(), 2);
            }
        }
    }

    #[test]
    fn only_one_of_two_simultaneous_hits_breaks_the_rock() {
        let mut g = Pegs::new(3);
        g.core.first_drop = 100.0;
        g.age = 2.0;
        g.rocks.truncate(1);
        g.sync();
        for id in [5, 6] {
            g.core
                .sim
                .spawn_ball_at(id, Vec2::new(0.2, 1.20), Vec2::Y * 2.6, None);
        }
        g.step(0.05);
        assert_eq!(g.score(), wall_points(2.6) + CLEAR_BONUS);
        assert_eq!(g.breakdown(), Some((wall_points(2.6), CLEAR_BONUS)));
        assert_eq!(g.wave(), 2);
        assert_eq!(g.sim().balls().len(), 2);
        assert!(g.sim().extras().bumpers.is_empty());
    }
}
