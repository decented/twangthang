//! Eight fixed-step Arcade trials. Only Juggler ends at the first loss.
//! A split is never a return. Travelling balls still belong to the run.

mod bullseye;
mod fog;
mod juggler;
mod orbit;
mod pegs;
mod pileup;
mod speedball;
mod squeeze;

pub use bullseye::Bullseye;
pub use fog::Fog;
pub use juggler::Juggler;
pub use orbit::Orbit;
pub use pegs::Pegs;
pub use pileup::PileUp;
pub use speedball::Speedball;
pub use squeeze::Squeeze;

use crate::layout::{rng_from, BallEntry, BallId, FieldLayout, Mode};
use crate::sim::{FieldEvent, FieldSim, Grip};
use crate::statics::FieldExtras;
use crate::tunables::Tunables;
use glam::Vec2;
use rand::Rng;
use rand_pcg::Pcg64Mcg;

/// Most points one wall hit (or one peg) is worth.
pub const WALL_POINTS_MAX: u32 = 10;
/// The slowest a ball goes (`Tunables::min_ball_speed`, 0.8): worth 1 point at the wall.
pub const WALL_MIN_SPEED: f32 = 0.8;

/// Linear trial scale. Reserve the final point for a full drive.
pub fn wall_points(speed: f32) -> u32 {
    if !speed.is_finite() {
        return 1;
    }
    if speed >= 4.799 {
        WALL_POINTS_MAX
    } else {
        1 + (((speed - WALL_MIN_SPEED) * 2.25).floor() as u32).min(8)
    }
}

/// Most balls in play in any game.
pub const MAX_BALLS: usize = crate::layout::SPLIT_N_MAX as usize + 1;
/// Seconds between a ball sinking into a portal and its single reappearance.
pub const PORTAL_DELAY: f32 = 2.0;
/// Top of the touch zone (`touch_zone_frac * field_h` with the default tunables).
pub const ZONE_TOP: f32 = 0.56;
/// Ceiling for rising speed floors. Stronger shots retain their power.
pub const SAFE_MAX_SPEED: f32 = 2.6;
/// Seconds without band contact after which a ball with no clear way down is turned
/// towards the band.
pub const STALL_SECS: f32 = 10.0;
/// How fast that turn starts, in radians a second.
const STEER_RATE: f32 = 1.5;
/// How much faster it gets with each further second, so that nothing holds a ball for ever.
const STEER_GROWTH: f32 = 0.5;
/// The fastest it gets.
const STEER_MAX: f32 = 12.0;
/// Delay before the first ball.
const FIRST_DROP: f32 = 0.8;
/// Spread of the first drop around the centre.
const FIRST_SPREAD: f32 = 0.2;
/// Widest heading of a drop, in degrees off straight down (inside the entry angle).
const DROP_ANGLE_DEG: f32 = 30.0;
/// Which game.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ArcadeKind {
    /// [`Squeeze`].
    Squeeze,
    /// [`PileUp`].
    PileUp,
    /// [`Juggler`].
    Juggler,
    /// [`Speedball`].
    Speedball,
    /// [`Pegs`].
    Pegs,
    /// [`Bullseye`].
    Bullseye,
    /// [`Fog`].
    Fog,
    /// [`Orbit`].
    Orbit,
}

impl ArcadeKind {
    /// Every game, in menu order.
    pub const ALL: [ArcadeKind; 8] = [
        ArcadeKind::Squeeze,
        ArcadeKind::PileUp,
        ArcadeKind::Juggler,
        ArcadeKind::Speedball,
        ArcadeKind::Pegs,
        ArcadeKind::Bullseye,
        ArcadeKind::Fog,
        ArcadeKind::Orbit,
    ];

    /// Short display name.
    pub fn name(self) -> &'static str {
        match self {
            ArcadeKind::Squeeze => "Squeeze",
            ArcadeKind::PileUp => "Pile-up",
            ArcadeKind::Juggler => "Juggler",
            ArcadeKind::Speedball => "Speedball",
            ArcadeKind::Pegs => "Shatter",
            ArcadeKind::Bullseye => "Bullseye",
            ArcadeKind::Fog => "Nebula Drift",
            ArcadeKind::Orbit => "Orbit",
        }
    }

    /// A stable lowercase id, for saving bests and naming scenes. Never changes.
    pub fn key(self) -> &'static str {
        match self {
            ArcadeKind::Squeeze => "squeeze",
            ArcadeKind::PileUp => "pileup",
            ArcadeKind::Juggler => "juggler",
            ArcadeKind::Speedball => "speedball",
            ArcadeKind::Pegs => "pegs",
            ArcadeKind::Bullseye => "bullseye",
            ArcadeKind::Fog => "fog",
            ArcadeKind::Orbit => "orbit",
        }
    }

    /// Scoreboard identifier independent of historical scene and CLI names.
    pub fn board(self) -> &'static str {
        match self {
            Self::Fog => "nebula",
            Self::Pegs => "shatter",
            _ => self.key(),
        }
    }

    /// The kind with this [`key`](Self::key).
    pub fn from_key(key: &str) -> Option<ArcadeKind> {
        ArcadeKind::ALL.into_iter().find(|k| k.key() == key)
    }

    /// One short line for the game's card.
    pub fn rule(self) -> &'static str {
        match self {
            ArcadeKind::Squeeze => "The roof comes down. Keep it going.",
            ArcadeKind::PileUp => "Score on rocks and the roof.",
            ArcadeKind::Juggler => "Pinch to split. Lose one and it’s over.",
            ArcadeKind::Speedball => "Every return is faster.",
            ArcadeKind::Pegs => "Only rocks and cleared waves score.",
            ArcadeKind::Bullseye => "Hit the wormhole for triple points.",
            ArcadeKind::Fog => "Watch the ball emerge from the stars.",
            ArcadeKind::Orbit => "Close passes feed and split the wells.",
        }
    }

    /// A fresh game of this kind.
    pub fn create(self, seed: u64) -> Box<dyn Arcade> {
        self.create_with(seed, Tunables::default())
    }

    /// A fresh game of this kind with explicit tunables.
    pub fn create_with(self, seed: u64, tunables: Tunables) -> Box<dyn Arcade> {
        match self {
            ArcadeKind::Squeeze => Box::new(Squeeze::with_tunables(seed, tunables)),
            ArcadeKind::PileUp => Box::new(PileUp::with_tunables(seed, tunables)),
            ArcadeKind::Juggler => Box::new(Juggler::with_tunables(seed, tunables)),
            ArcadeKind::Speedball => Box::new(Speedball::with_tunables(seed, tunables)),
            ArcadeKind::Pegs => Box::new(Pegs::with_tunables(seed, tunables)),
            ArcadeKind::Bullseye => Box::new(Bullseye::with_tunables(seed, tunables)),
            ArcadeKind::Fog => Box::new(Fog::with_tunables(seed, tunables)),
            ArcadeKind::Orbit => Box::new(Orbit::with_tunables(seed, tunables)),
        }
    }
}

/// A thing a game adds to the field ([`ArcadeEvent::Added`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fixture {
    /// A gravity well.
    Well,
    /// A bumper.
    Bumper,
    /// A portal.
    Portal,
}

/// Something a game reports for the app's sound, haptics and popups. Cleared at the
/// start of every [`Arcade::step`].
#[derive(Clone, Debug, PartialEq)]
pub enum ArcadeEvent {
    /// A raw event from the underlying [`FieldSim`].
    Field(FieldEvent),
    /// A ball dropped in.
    Spawned {
        /// Ball id.
        id: BallId,
    },
    /// Points were scored.
    Scored {
        /// Points gained.
        points: u32,
        /// Score after.
        total: u32,
        /// Where: the wall hit, the peg or the ring.
        pos: Vec2,
        /// The ball's speed at the hit.
        speed: f32,
    },
    /// A fixture was added to the field.
    Added {
        /// What.
        what: Fixture,
        /// Where.
        pos: Vec2,
    },
    /// The entry disappears immediately, so retain its position for the effect.
    Collapsed {
        /// Centre of the consumed entrance.
        pos: Vec2,
    },
    /// One ball returned at the warned position.
    PortalOut {
        /// Portal index.
        portal: u8,
        /// Actual release position.
        pos: Vec2,
        /// Always one in Arcade.
        balls: u8,
    },
    /// Accepted direct asteroid impact, identified before slots can compact.
    RockHit {
        /// Position at impact.
        pos: Vec2,
    },
    /// A peg popped.
    Popped {
        /// Where it was.
        pos: Vec2,
    },
    /// The Bullseye ring jumped to a new place.
    RingMoved {
        /// Its new centre (at the moment it jumped).
        pos: Vec2,
    },
    /// Every peg is gone and a new board is up.
    BoardCleared,
    /// The mode has reached its loss condition.
    Over,
}

/// What every arcade game offers the app.
pub trait Arcade {
    /// Which game this is.
    fn kind(&self) -> ArcadeKind;
    /// Feed the current thumb positions (see [`FieldSim::set_touches`]).
    fn set_touches(&mut self, touches: &[Vec2]);
    /// Advance by `dt` seconds. Does nothing once [`finished`](Self::finished).
    fn step(&mut self, dt: f32);
    /// The field to render.
    fn sim(&self) -> &FieldSim;
    /// Set the field's handicap (tenths, clamped to 5..=15) now, mid-run if need be.
    fn set_handicap(&mut self, tenths: u8);
    /// Set the player's thumb offset on the field (see [`FieldSim::set_grip`]).
    fn set_grip(&mut self, grip: Grip);
    /// Current score.
    fn score(&self) -> u32;
    /// Returns so far (band bounces plus fires, any ball). A stat; they score nothing.
    fn returns(&self) -> u32;
    /// Events of the most recent [`step`](Self::step).
    fn events(&self) -> &[ArcadeEvent];
    /// True when the mode’s final concession has been resolved.
    fn finished(&self) -> bool;
    /// Seconds of play so far.
    fn elapsed(&self) -> f32;
    /// Balls waiting to come out of portals: `(portal index, seconds left)`.
    fn pending_portals(&self) -> &[(u8, f32)] {
        &[]
    }
    /// Shared Speedball speed factor before display rounding.
    fn multiplier(&self) -> f32 {
        1.0
    }
    /// Locked exit centre, velocity and seconds remaining.
    fn warnings(&self) -> Vec<(Vec2, Vec2, f32)> {
        vec![]
    }
    /// Shatter silhouettes without colliders.
    fn approaching(&self) -> Vec<(Vec2, f32)> {
        vec![]
    }
    /// Shatter wave, starting at one.
    fn wave(&self) -> u32 {
        0
    }
    /// Shatter points from individual rocks and wave bonuses.
    fn breakdown(&self) -> Option<(u32, u32)> {
        None
    }
    /// Orbit masses in the same order as the fixed wells.
    fn masses(&self) -> &[f32] {
        &[]
    }
    /// The opaque edge of Nebula Drift.
    fn fog_y(&self) -> Option<f32> {
        None
    }
}

// A permanent escape route even if Pile-up packs the rest of the upper half.
// The reserved disc contains a launch in every direction, including its margin.
const EXIT_PAD: Vec2 = Vec2::new(0.5, 1.03);
const EXIT_RUN: f32 = 0.14;
const EXIT_MARGIN: f32 = 0.11;

#[derive(Clone, Copy)]
struct Flight {
    start: Vec2,
    delta: Vec2,
}

impl Flight {
    fn new(start: Vec2, vel: Vec2) -> Self {
        Self { start, delta: vel.normalize_or_zero() * EXIT_RUN }
    }

    fn distance(self, p: Vec2) -> f32 {
        let u = ((p - self.start).dot(self.delta) / self.delta.length_squared().max(1e-8)).clamp(0.0, 1.0);
        (self.start + self.delta * u).distance(p)
    }

    fn separated(self, other: Self) -> bool {
        // Each complete segment fits in a disc of radius EXIT_RUN / 2.
        let mid = |f: Self| f.start + 0.5 * f.delta;
        mid(self).distance(mid(other)) > EXIT_RUN + 0.12
    }
}

/// The outgoing velocity stays locked throughout the warning.
struct Pending {
    portal: u8,
    left: f32,
    id: BallId,
    pos: Vec2,
    vel: Vec2,
}

/// The machinery every game shares: the field, the score, ball feeding, the turn back to
/// the band of a ball that has been away too long, and portal re-emission.
pub(crate) struct Core {
    pub sim: FieldSim,
    /// The fixtures the game wants on the field; push them to the sim with [`Core::apply`].
    pub extras: FieldExtras,
    pub rng: Pcg64Mcg,
    pub elapsed: f32,
    pub score: u32,
    pub returns: u32,
    pub events: Vec<ArcadeEvent>,
    pub finished: bool,
    accumulator: f64,
    population: usize,
    scale: f32,
    floor: f32,
    straight: bool,
    next_id: BallId,
    first_drop: f32,
    /// Seconds since each ball last touched the band.
    ages: Vec<(BallId, f32)>,
    pending: Vec<Pending>,
    // Only announced exits have a countdown. Preserve the identity and direction
    // of every capture that still needs a free route, in capture order.
    waiting: std::collections::VecDeque<(u8, BallId, Vec2)>,
    launches: Vec<(BallId, Flight)>,
    pending_view: Vec<(u8, f32)>,
    /// Balls that a return has armed and the back wall has not yet cashed.
    armed: Vec<BallId>,
}

impl Core {
    pub fn new(seed: u64, salt: u64, tunables: Tunables) -> Core {
        let layout = FieldLayout::new(Mode::Duel, Vec::new());
        let mut sim = FieldSim::new(layout, tunables, 0);
        if matches!(salt, 2 | 5) {
            sim.enable_local_asteroids(seed);
        }
        sim.arcade = Some(crate::sim::ArcadePhysics::default());
        let extras = FieldExtras {
            no_schedule: true,
            ..FieldExtras::default()
        };
        sim.set_extras(extras.clone());
        Core {
            sim,
            extras,
            rng: rng_from(seed, 0xA4C_0000 + salt),
            elapsed: 0.0,
            score: 0,
            returns: 0,
            events: Vec::new(),
            finished: false,
            accumulator: 0.0,
            population: 1,
            scale: 1.0,
            floor: 0.0,
            straight: salt == 5,
            next_id: 1,
            first_drop: FIRST_DROP,
            ages: Vec::new(),
            pending: Vec::new(),
            waiting: std::collections::VecDeque::new(),
            launches: Vec::new(),
            pending_view: Vec::new(),
            armed: Vec::new(),
        }
    }

    /// Push the wanted fixtures to the sim.
    pub fn apply(&mut self) {
        self.sim.set_extras(self.extras.clone());
    }

    /// Height of the top wall right now.
    pub fn top(&self) -> f32 {
        self.extras
            .ceiling
            .unwrap_or(self.sim.tunables().field_h)
            .min(self.sim.tunables().field_h)
    }

    /// Balls in play.
    pub fn balls_in_play(&self) -> usize {
        self.sim.balls().len()
    }

    /// Add `points` to the score and announce them at `pos` for a ball at `speed`.
    pub fn score_points(&mut self, points: u32, pos: Vec2, speed: f32) {
        if points > 0 {
            self.score = self.score.saturating_add(points);
            self.events.push(ArcadeEvent::Scored {
                points,
                total: self.score,
                pos,
                speed,
            });
        }
    }

    /// A ball's speed now (0 if it is gone).
    pub fn speed_of(&self, id: BallId) -> f32 {
        self.sim.ball(id).map_or(0.0, |b| b.vel.length())
    }

    /// Disarm a ball. True if it was armed.
    pub fn disarm(&mut self, id: BallId) -> bool {
        let n = self.armed.len();
        self.armed.retain(|b| *b != id);
        self.armed.len() != n
    }

    fn wall_hit(&mut self, kind: ArcadeKind, id: BallId, pos: Vec2) {
        let Some(&(_, speed)) = self
            .sim
            .arcade
            .as_ref()
            .unwrap()
            .roofs
            .iter()
            .find(|(b, _)| *b == id)
        else {
            return;
        };
        if kind == ArcadeKind::Pegs {
            // A return through the centre lane can repeat forever. Only the
            // destructive collision path in Shatter earns points.
            self.disarm(id);
            return;
        }
        if kind == ArcadeKind::PileUp {
            self.score_points(wall_points(speed), pos, speed);
        } else if self.disarm(id) {
            let factor = if kind == ArcadeKind::Juggler {
                self.population.saturating_sub(1) as u32
            } else {
                1
            };
            self.score_points(
                factor.saturating_mul(wall_points(speed / self.scale)),
                pos,
                speed,
            );
        }
    }
    fn incoming(&self, id: BallId, index: u8) -> f32 {
        self.sim
            .arcade
            .as_ref()
            .unwrap()
            .impacts
            .iter()
            .find(|(b, i, _)| (*b, *i) == (id, index))
            .map_or(0.0, |v| v.2)
    }

    /// Drop a ball from the top at `x`, heading `angle` radians off straight down.
    fn drop_at(&mut self, x: f32, angle: f32) -> BallId {
        let id = self.next_id;
        self.next_id += 1;
        let speed = self.sim.tunables().respawn_speed;
        self.sim.spawn_ball(BallEntry::drop_in(id, x, angle, speed));
        self.raise_speed(id, self.floor);
        self.ages.push((id, 0.0));
        self.events.push(ArcadeEvent::Spawned { id });
        id
    }

    fn drop_angle(&mut self) -> f32 {
        let a = DROP_ANGLE_DEG.to_radians();
        self.rng.gen_range(-a..=a)
    }

    /// Make sure a ball is moving at least `speed` (capped at [`SAFE_MAX_SPEED`]),
    /// keeping its heading. A ball already faster is left alone. This is how the
    /// ramping games speed up for good: a wide band cannot slow the game back down.
    pub fn raise_speed(&mut self, id: BallId, speed: f32) {
        if let Some(b) = self.sim.ball(id) {
            if b.vel.length() < speed.min(SAFE_MAX_SPEED) {
                self.set_speed(id, speed);
            }
        }
    }

    /// Set a ball's speed to `speed` (capped at [`SAFE_MAX_SPEED`]), keeping its heading.
    pub fn set_speed(&mut self, id: BallId, speed: f32) {
        if let Some(b) = self.sim.ball(id) {
            let v = b.vel.normalize_or_zero() * speed.min(SAFE_MAX_SPEED);
            self.sim.set_ball_velocity(id, v);
        }
    }

    /// Start a step: clear events, drop the first ball when due, advance the sim.
    /// `None` once finished.
    fn begin(&mut self, dt: f32, first: bool, fraction: f32) -> Option<Vec<FieldEvent>> {
        if self.finished {
            return None;
        }
        let dt = dt.max(0.0);
        if self.first_drop > 0.0 {
            self.first_drop -= dt;
            if self.first_drop <= 0.0 {
                let spread = self.rng.gen_range(-FIRST_SPREAD..=FIRST_SPREAD);
                let angle = self.drop_angle();
                if self.straight {
                    self.drop_at(0.5, 0.0);
                } else {
                    self.drop_at(0.5 + spread, angle);
                }
            }
        }
        self.population = (self.balls_in_play() + self.in_transit()).max(1);
        let a = self.sim.arcade.as_mut().unwrap();

        a.roofs.clear();
        a.impacts.clear();
        let fe = self.sim.arcade_step(first, fraction);
        self.elapsed += dt;
        Some(fe)
    }

    fn touch(&mut self, id: BallId) {
        if let Some(a) = self.ages.iter_mut().find(|(b, _)| *b == id) {
            a.1 = 0.0;
        }
    }

    fn returned(&mut self, id: BallId) {
        self.touch(id);
        self.returns += 1;
        if !self.armed.contains(&id) {
            self.armed.push(id);
        }
    }

    fn portal_sunk(&mut self, portal: u8, ball: BallId, speed: f32) {
        self.ages.retain(|(b, _)| *b != ball);
        self.disarm(ball);
        let angle = self.rng.gen_range(0.0..std::f32::consts::TAU);
        let vel = Vec2::from_angle(angle) * speed.max(self.sim.tunables().min_ball_speed);
        self.waiting.push_back((portal, ball, vel));
        if self.waiting.len() == 1 {
            self.reserve_next();
        }
        self.refresh_pending_view();
    }

    fn reserved(&self) -> impl Iterator<Item = Flight> + '_ {
        self.pending.iter().map(|p| Flight::new(p.pos, p.vel))
            .chain(self.launches.iter().map(|(_, f)| *f))
    }

    fn route_clear(&self, path: Flight, margin: f32) -> bool {
        let radius = self.sim.tunables().ball_radius;
        self.extras.bumpers.iter().all(|b| path.distance(b.pos) > margin.max(b.radius + radius))
            && self.extras.portals.iter().all(|p| path.distance(p.pos) > margin.max(p.radius + radius))
            && self.extras.wells.iter().all(|w| path.distance(w.pos) > margin)
            && self.sim.balls().iter().all(|b| path.distance(b.pos) > margin.max(2.0 * radius))
    }

    fn reserve_next(&mut self) {
        let Some(&(portal, id, vel)) = self.waiting.front() else { return };
        let arrow = vel * 0.09;
        let x0 = 0.10 + (-arrow.x).clamp(0.0, 0.60);
        let x1 = 0.90 - arrow.x.clamp(0.0, 0.60);
        let y1 = 1.88 - arrow.y.clamp(0.0, 0.60);
        let mut best = None;
        let mut margin = EXIT_MARGIN;
        for _ in 0..128 {
            let pos = Vec2::new(self.rng.gen_range(x0..x1), self.rng.gen_range(1.03..y1));
            let path = Flight::new(pos, vel);
            let end = pos + path.delta;
            let r = self.sim.tunables().ball_radius;
            if end.x < r || end.x > 1.0 - r || end.y > self.top() - r
                || !self.reserved().all(|other| path.separated(other))
                || !self.route_clear(path, margin) {
                continue;
            }
            best = Some(pos);
            if self.route_clear(path, 0.20) {
                break;
            }
            // Prefer more room when several tight spots are usable.
            margin = self.extras.bumpers.iter().map(|b| b.pos)
                .chain(self.extras.portals.iter().map(|p| p.pos))
                .chain(self.extras.wells.iter().map(|w| w.pos))
                .chain(self.sim.balls().iter().map(|b| b.pos))
                .map(|q| path.distance(q)).fold(0.20, f32::min);
        }
        let pos = best.unwrap_or(EXIT_PAD);
        let path = Flight::new(pos, vel);
        if !self.route_clear(path, EXIT_MARGIN) || !self.reserved().all(|other| path.separated(other)) {
            return;
        }
        self.waiting.pop_front();
        self.pending.push(Pending { portal, id, left: PORTAL_DELAY, pos, vel });
    }

    fn in_transit(&self) -> usize {
        self.pending.len() + self.waiting.len()
    }

    fn refresh_pending_view(&mut self) {
        self.pending_view.clear();
        self.pending_view
            .extend(self.pending.iter().map(|p| (p.portal, p.left)));
        self.pending_view.extend(self.waiting.iter().map(|(portal, _, _)| (*portal, PORTAL_DELAY)));
    }

    pub fn pending_portals(&self) -> &[(u8, f32)] {
        &self.pending_view
    }

    fn over(&mut self) {
        self.finished = true;
        self.events.push(ArcadeEvent::Over);
    }

    /// Whether a ball at `from` going along `dir` gets below every rock and well.
    fn falls_clear(&self, from: Vec2, dir: Vec2) -> bool {
        let t = self.sim.tunables();
        let r = t.ball_radius;
        let pull = self.extras.influence(t);
        let below = self.extras.bumpers.iter().map(|b| (b.pos, b.radius + r))
            .chain(self.extras.wells.iter().map(|w| (w.pos, pull)))
            .filter(|(p, reach)| p.y - reach < from.y);
        if dir.y >= 0.0 {
            return false;
        }
        let mut lowest = from.y;
        for (p, reach) in below {
            let along = (p - from).dot(dir).max(0.0);
            if p.distance(from + dir * along) < reach {
                return false;
            }
            lowest = lowest.min(p.y - reach);
        }
        // A side wall on the way would turn it into something not looked at here.
        let x = from.x + dir.x * ((lowest - from.y) / dir.y);
        lowest == from.y || (r..=t.field_w - r).contains(&x)
    }

    /// Turn `id`, `over` seconds past the limit, a little towards the band: along the clear
    /// line nearest to the band, or straight at it where there is none. Nothing to do for a
    /// ball already on its way down. Returns whether it turned.
    fn steer(&mut self, id: BallId, over: f32, dt: f32) -> bool {
        let Some((pos, vel)) = self.sim.ball(id).map(|b| (b.pos, b.vel)) else { return false };
        let steep = -vel.y >= self.sim.tunables().min_vertical_frac * vel.length();
        if steep && self.falls_clear(pos, vel.normalize_or_zero()) {
            return false;
        }
        let view = self.sim.band_view();
        let band = if view.points.is_empty() { Vec2::new(0.5 * self.sim.tunables().field_w, 0.3) } else { 0.5 * (view.a + view.b) };
        let down = |off: f32| Vec2::from_angle(-std::f32::consts::FRAC_PI_2 + off);
        let want = (band - pos).normalize_or(-Vec2::Y);
        let heading = (-12..=12).map(|i| down(i as f32 * 0.08))
            .filter(|d| self.falls_clear(pos, *d))
            .max_by(|a, b| a.dot(want).total_cmp(&b.dot(want)))
            .unwrap_or(want);
        let rate = (STEER_RATE + STEER_GROWTH * over).min(STEER_MAX);
        self.sim.turn_ball(id, heading, rate * dt);
        true
    }

    /// End of a step: turn back balls that have been away too long, run the portal timers.
    fn after(&mut self, dt: f32) {
        let held: Vec<BallId> = self
            .sim
            .balls()
            .iter()
            .filter(|b| b.is_held())
            .map(|b| b.id)
            .collect();
        self.sim
            .arcade
            .as_mut()
            .unwrap()
            .outbound
            .retain(|id| self.ages.iter().any(|(b, _)| b == id));
        let mut stalled = Vec::new();
        for (id, age) in &mut self.ages {
            if held.contains(id) {
                *age = 0.0;
            } else {
                *age += dt;
                if *age >= STALL_SECS {
                    stalled.push((*id, *age - STALL_SECS));
                }
            }
        }
        stalled.retain(|&(id, over)| self.steer(id, over, dt));
        self.sim.arcade.as_mut().unwrap().steered = stalled.into_iter().map(|(id, _)| id).collect();
        // Keep later placements clear until the ball has flown out of its reservation.
        let sim = &self.sim;
        self.launches.retain(|(id, f)| sim.ball(*id).is_some_and(|b| b.pos.distance(f.start) < EXIT_RUN));
        // Portals.
        if !self.pending.is_empty() {
            let mut i = 0;
            while i < self.pending.len() {
                self.pending[i].left = (self.pending[i].left - dt).max(0.0);
                // A passing ball can cross the warning. Hold the locked exit until clear.
                let path = Flight::new(self.pending[i].pos, self.pending[i].vel);
                if self.pending[i].left <= 0.0 && self.route_clear(path, EXIT_MARGIN) {
                    let Pending {
                        portal,
                        id,
                        pos,
                        vel,
                        ..
                    } = self.pending.remove(i);
                    self.launches.push((id, path));
                    self.sim.spawn_ball_at(id, pos, vel, None);
                    self.sim.arcade.as_mut().unwrap().outbound.push(id);
                    self.ages.push((id, 0.0));
                    self.events.push(ArcadeEvent::PortalOut {
                        portal,
                        pos,
                        balls: 1,
                    });
                } else {
                    i += 1;
                }
            }
            self.refresh_pending_view();
        }
        if !self.waiting.is_empty() {
            // No timer is consumed until a complete warning can be shown.
            self.reserve_next();
            self.refresh_pending_view();
        }
    }

    /// A seeded spot for a new fixture, per the shared placement rule (up to 40 tries):
    /// x in [0.12, 0.88], y in [`ZONE_TOP` + 0.45, ceiling - 0.15] (well clear of the band,
    /// so a bend or a bounce leaves time to react), at least 0.22 from
    /// every `others` point and 0.18 from every ball, and clear of the drop column.
    pub fn place(&mut self, others: &[Vec2], ceiling: f32) -> Option<Vec2> {
        self.place_in(
            (0.12, 0.88),
            (ZONE_TOP + 0.45, ceiling - 0.15),
            others,
            ceiling,
        )
    }

    /// [`place`](Self::place) within a narrower box.
    pub fn place_in(
        &mut self,
        xr: (f32, f32),
        yr: (f32, f32),
        others: &[Vec2],
        ceiling: f32,
    ) -> Option<Vec2> {
        self.place_where(xr, yr, others, ceiling, |_| true)
    }

    fn place_where(
        &mut self,
        xr: (f32, f32),
        yr: (f32, f32),
        others: &[Vec2],
        ceiling: f32,
        allowed: impl Fn(Vec2) -> bool,
    ) -> Option<Vec2> {
        if xr.0 > xr.1 || yr.0 > yr.1 {
            return None;
        }
        for _ in 0..40 {
            let p = Vec2::new(
                self.rng.gen_range(xr.0..=xr.1),
                self.rng.gen_range(yr.0..=yr.1),
            );
            if !allowed(p) || ((p.x - 0.5).abs() < 0.10 && p.y > ceiling - 0.3) {
                continue;
            }
            if self.reserved().any(|f| f.start.distance(p) < 0.24 || f.distance(p) <= EXIT_MARGIN) {
                continue;
            }
            if others.iter().any(|o| o.distance(p) < 0.22) {
                continue;
            }
            if self.sim.balls().iter().any(|b| b.pos.distance(p) < 0.18) {
                continue;
            }
            return Some(p);
        }
        None
    }
}

/// What a game gives the shared driver. Methods have access to the game's own
/// [`Core`] through `core()`.
pub(crate) trait Rules {
    const KIND: ArcadeKind;
    fn core(&mut self) -> &mut Core;
    /// A return by `ball` was just counted.
    fn on_return(&mut self, _ball: BallId) {}
    /// Any other field event.
    fn on_field(&mut self, _ev: &FieldEvent) {}
    /// End of every step.
    fn tick(&mut self, _dt: f32) {}
}

/// One step of any game.
pub(crate) fn drive<G: Rules>(g: &mut G, dt: f32) {
    g.core().events.clear();
    if !dt.is_finite() || g.core().finished {
        return;
    }
    g.core().accumulator += dt.max(0.0) as f64;
    let frame = g.core().accumulator;
    let mut first = true;
    while !g.core().finished {
        let h = g.core().sim.tunables().sim_step as f64;
        if !h.is_finite() || h <= 0.0 || g.core().accumulator + h * 1e-5 < h {
            break;
        }
        g.core().accumulator = (g.core().accumulator - h).max(0.0);
        let remaining = g.core().accumulator;
        let fraction = if remaining < h {
            1.0
        } else {
            ((frame - remaining) / frame) as f32
        };
        advance(g, h as f32, first, fraction);
        first = false;
    }
}
fn advance<G: Rules>(g: &mut G, dt: f32, first: bool, fraction: f32) {
    let mut lost = false;
    let mut collapsed = vec![];
    let Some(fe) = g.core().begin(dt, first, fraction) else {
        return;
    };
    let shot: Vec<BallId> = fe.iter().filter_map(|e| match e {
        FieldEvent::Fired { id, .. } => Some(*id),
        _ => None,
    }).collect();
    for ev in fe {
        if let FieldEvent::WallBounce { id, .. }
        | FieldEvent::BandBounce { id, .. }
        | FieldEvent::StaticBumperHit { id, .. }
        | FieldEvent::Caught { id, .. }
        | FieldEvent::GoalConceded { id, .. }
        | FieldEvent::PortalSunk { ball: id, .. } = ev
        {
            g.core()
                .sim
                .arcade
                .as_mut()
                .unwrap()
                .outbound
                .retain(|b| *b != id);
        }
        // Destructible modes rebuild slots before rendering. Their effects
        // carry immutable hit positions instead of stale indices.
        if !matches!(G::KIND, ArcadeKind::Pegs | ArcadeKind::PileUp)
            || !matches!(ev, FieldEvent::StaticBumperHit { .. })
        {
            g.core().events.push(ArcadeEvent::Field(ev.clone()));
        }
        match ev {
            FieldEvent::BandBounce { id, .. } | FieldEvent::Fired { id, .. } => {
                g.core().returned(id);
                g.on_return(id);
            }
            FieldEvent::WallBounce { id, pos } => {
                g.core().wall_hit(G::KIND, id, pos);
                g.on_field(&ev);
            }
            FieldEvent::Caught { id, .. } => g.core().touch(id),
            FieldEvent::PortalSunk {
                portal,
                ball,
                speed,
            } => {
                let pos = g.core().extras.portals[portal as usize].pos;
                g.core().events.push(ArcadeEvent::Collapsed { pos });
                g.on_field(&ev);
                g.core().portal_sunk(portal, ball, speed);
                collapsed.push(portal);
            }
            FieldEvent::Split { parent, child, .. } => {
                let floor = g.core().floor;
                for id in [parent, child] {
                    g.core().raise_speed(id, floor);
                }
                g.core().touch(parent);
                g.core().disarm(parent);
                g.core().ages.push((child, 0.0));
                g.on_field(&ev);
            }
            FieldEvent::GoalConceded { id, .. } => {
                lost = true;
                g.core().ages.retain(|(b, _)| *b != id);
                g.core().disarm(id);
            }
            _ => g.on_field(&ev),
        }
    }
    // Each return may have raised the speed a little more: balls fired together stay level.
    if shot.len() > 1 {
        let top = shot.iter().map(|id| g.core().speed_of(*id)).fold(0.0, f32::max);
        for id in shot {
            if g.core().speed_of(id) + 1e-3 < top {
                g.core().raise_speed(id, top);
            }
        }
    }
    collapsed.sort_unstable();
    for i in collapsed.into_iter().rev() {
        g.core().extras.portals.remove(i as usize);
        g.core().apply();
    }
    g.core().after(dt);
    g.tick(dt);
    if lost
        && (G::KIND == ArcadeKind::Juggler
            || (g.core().balls_in_play() == 0 && g.core().in_transit() == 0))
    {
        g.core().over();
    }
}

/// `impl Arcade for $game` from its `Rules` impl; extra methods go in the braces.
macro_rules! arcade_impl {
    ($game:ty { $($extra:tt)* }) => {
        impl $crate::arcade::Arcade for $game {
            fn kind(&self) -> $crate::arcade::ArcadeKind {
                <$game as $crate::arcade::Rules>::KIND
            }
            fn set_touches(&mut self, touches: &[glam::Vec2]) {
                self.core.sim.set_touches(touches);
            }
            fn step(&mut self, dt: f32) {
                $crate::arcade::drive(self, dt);
            }
            fn sim(&self) -> &$crate::sim::FieldSim {
                &self.core.sim
            }
            fn set_handicap(&mut self, tenths: u8) {
                self.core.sim.set_handicap(tenths);
            }
            fn set_grip(&mut self, grip: $crate::sim::Grip) {
                self.core.sim.set_grip(grip);
            }
            fn warnings(&self)->Vec<(glam::Vec2,glam::Vec2,f32)> {
                self.core.pending.iter().map(|p|(p.pos,p.vel,p.left)).collect()
            }
            fn multiplier(&self)->f32 {self.core.scale}
            fn score(&self) -> u32 {
                self.core.score
            }
            fn returns(&self) -> u32 {
                self.core.returns
            }
            fn events(&self) -> &[$crate::arcade::ArcadeEvent] {
                &self.core.events
            }
            fn finished(&self) -> bool {
                self.core.finished
            }
            fn elapsed(&self) -> f32 {
                self.core.elapsed
            }
            $($extra)*
        }
    };
}
pub(crate) use arcade_impl;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::statics::Portal;

    /// A game with no rules of its own, to drive the shared machinery.
    struct Plain {
        core: Core,
    }

    impl Rules for Plain {
        const KIND: ArcadeKind = ArcadeKind::Squeeze;
        fn core(&mut self) -> &mut Core {
            &mut self.core
        }
    }

    fn plain() -> Plain {
        let mut core = Core::new(1, 0, Tunables::default());
        core.first_drop = 0.0;
        // Something on the field so the game is not re-fed mid-test.
        core.sim
            .spawn_ball_at(99, Vec2::new(0.9, 0.05), Vec2::new(0.0, 0.0), None);
        core.sim.remove_ball(99);
        Plain { core }
    }

    fn scored(g: &Plain) -> Vec<(u32, f32)> {
        g.core
            .events
            .iter()
            .filter_map(|e| match e {
                ArcadeEvent::Scored { points, speed, .. } => Some((*points, *speed)),
                _ => None,
            })
            .collect()
    }

    /// Run `secs` of play, returning every Scored (points, speed) seen.
    fn run(g: &mut Plain, secs: f32) -> Vec<(u32, f32)> {
        let mut all = Vec::new();
        for _ in 0..(secs * 120.0) as usize {
            drive(g, 1.0 / 120.0);
            all.extend(scored(g));
        }
        all
    }

    #[test]
    fn wall_points_follow_the_linear_scale() {
        for (speed, want) in [
            (0.8, 1),
            (1.2, 1),
            (1.6, 2),
            (2.0, 3),
            (2.6, 5),
            (3.2, 6),
            (4.0, 8),
            (4.4, 9),
            (4.799, 10),
            (0.1, 1),
            (9.0, WALL_POINTS_MAX),
        ] {
            assert_eq!(wall_points(speed), want, "speed {speed}");
        }
        assert_eq!(WALL_POINTS_MAX, 10);
        assert_eq!(WALL_MIN_SPEED, Tunables::default().min_ball_speed);
    }

    #[test]
    fn an_armed_ball_scores_once_at_the_roof_and_not_again_until_it_returns() {
        let mut g = plain();
        g.core
            .sim
            .spawn_ball_at(7, Vec2::new(0.5, 1.7), Vec2::new(0.0, 2.0), None);
        g.core.armed.push(7);
        let got = run(&mut g, 0.6);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].0, 3, "2.0 is worth 3: {got:?}");
        assert!((got[0].1 - 2.0).abs() < 0.05, "{got:?}");
        assert_eq!(g.core.score, 3);
        assert!(!g.core.armed.contains(&7));
        // Back up to the roof with no band in between: nothing.
        g.core.sim.set_ball_velocity(7, Vec2::new(0.0, 2.0));
        let again = run(&mut g, 1.2);
        assert!(again.is_empty(), "{again:?}");
        assert_eq!(g.core.score, 3);
        // A return arms it again.
        g.core.returned(7);
        assert_eq!(g.core.returns, 1);
        assert_eq!(g.core.score, 3, "a return itself scores nothing");
        g.core.sim.set_ball_velocity(7, Vec2::new(0.0, 1.2));
        let third = run(&mut g, 1.5);
        assert_eq!(third.iter().map(|s| s.0).collect::<Vec<_>>(), vec![1]);
    }

    #[test]
    fn a_drop_scores_nothing_at_the_roof_and_side_walls_never_score() {
        let mut g = plain();
        g.core
            .sim
            .spawn_ball_at(3, Vec2::new(0.5, 1.7), Vec2::new(0.0, 1.5), None);
        assert!(run(&mut g, 0.6).is_empty());
        assert_eq!(g.core.score, 0);
        // An armed ball bouncing between the side walls scores nothing and stays armed.
        let mut g = plain();
        g.core
            .sim
            .spawn_ball_at(4, Vec2::new(0.5, 1.0), Vec2::new(2.0, 0.8), None);
        g.core.armed.push(4);
        let mut walls = 0;
        for _ in 0..108 {
            drive(&mut g, 1.0 / 120.0);
            walls += g
                .core
                .events
                .iter()
                .filter(|e| matches!(e, ArcadeEvent::Field(FieldEvent::WallBounce { .. })))
                .count();
        }
        assert!(walls >= 2, "only {walls} wall bounces");
        assert_eq!(g.core.score, 0);
        assert!(g.core.armed.contains(&4));
    }

    #[test]
    fn a_ball_coming_out_of_a_portal_is_not_armed() {
        let mut c = core();
        c.extras.portals.push(Portal::new(Vec2::new(0.3, 1.2)));
        c.apply();
        c.armed.push(9);
        c.portal_sunk(0, 9, 1.4);
        assert!(c.armed.is_empty());
        c.after(PORTAL_DELAY + 0.01);
        assert_eq!(c.sim.balls().len(), 1);
        assert!(c.armed.is_empty());
    }

    fn core() -> Core {
        Core::new(1, 0, Tunables::default())
    }

    #[test]
    fn a_ball_away_too_long_is_turned_towards_the_band_and_stays_the_same_ball() {
        let mut c = core();
        c.sim
            .spawn_ball_at(50, Vec2::new(0.5, 1.5), Vec2::new(0.0, -0.8), None);
        c.ages.push((50, 0.0));
        c.score = 7;
        c.after(STALL_SECS - 1.0);
        assert!(c.sim.ball(50).is_some());
        c.touch(50);
        c.after(STALL_SECS - 0.1);
        assert!(
            c.sim.ball(50).is_some(),
            "touching the band resets the clock"
        );
        c.sim.remove_ball(50);
        c.sim.spawn_ball_at(50, Vec2::new(0.5, 1.5), Vec2::new(0.8, 0.1), None);
        c.events.clear();
        for tick in 0..240 {
            let before = c.sim.ball(50).unwrap().clone();
            c.after(1.0 / 120.0);
            let b = c.sim.ball(50).unwrap();
            assert_eq!(b.pos, before.pos, "turned, never moved");
            assert!((b.vel.length() - before.vel.length()).abs() < 1e-5);
            assert!(b.vel.angle_to(before.vel).abs() < 0.05, "a little at a time: {tick}");
        }
        let b = c.sim.ball(50).unwrap();
        assert!(-b.vel.y > 0.44 * b.vel.length(), "on its way down: {}", b.vel);
        assert_eq!((c.sim.balls().len(), c.score), (1, 7));
        assert!(c.events.is_empty());
    }

    /// Straight up and down between two rocks that don't break never ends by itself.
    #[test]
    fn an_endless_loop_ends_at_the_same_speed() {
        let mut c = core();
        c.first_drop = 1000.0;
        c.extras.bumpers = [1.2, 1.7].map(|y| crate::statics::StaticBumper::still(Vec2::new(0.5, y), 0.05)).to_vec();
        c.apply();
        c.sim.spawn_ball_at(50, Vec2::new(0.5, 1.45), Vec2::new(0.0, 1.1), None);
        c.ages.push((50, 0.0));
        let mut last = c.sim.ball(50).unwrap().pos;
        for tick in 0..120 * 25 {
            c.sim.step(1.0 / 120.0);
            let b = c.sim.ball(50).expect("the same ball");
            assert!((b.vel.length() - 1.1).abs() < 1e-4, "{tick}: {}", b.vel.length());
            assert!(b.pos.distance(last) < 0.02);
            last = b.pos;
            if last.y < 0.6 {
                assert!(tick as f32 / 120.0 > STALL_SECS, "it was going round: {tick}");
                return;
            }
            c.after(1.0 / 120.0);
        }
        panic!("still going round at {last}");
    }

    #[test]
    fn exhausted_search_waits_in_order_then_gives_each_ball_its_full_warning() {
        let mut c = core();
        // Even the former y=1.04 fallback is covered by the row at y=1.10.
        for x in 1..=9 {
            for y in 11..=19 {
                let p = Vec2::new(x as f32 / 10.0, y as f32 / 10.0);
                c.extras.bumpers.push(crate::statics::StaticBumper::still(p, 0.05));
            }
        }
        c.portal_sunk(0, 71, 1.4);
        c.portal_sunk(1, 72, 1.8);
        let velocities: Vec<_> = c.waiting.iter().map(|p| p.2).collect();
        c.after(PORTAL_DELAY * 2.0);
        assert!(c.pending.is_empty() && c.sim.balls().is_empty());
        assert_eq!(c.pending_portals(), &[(0, PORTAL_DELAY), (1, PORTAL_DELAY)]);
        // A real Pile-up board keeps this disc free, regardless of fixture count.
        c.extras.bumpers.retain(|b| b.pos.distance(EXIT_PAD) > EXIT_RUN + EXIT_MARGIN);
        c.after(0.01);
        assert_eq!(c.pending[0].id, 71);
        assert_eq!(c.pending[0].left, PORTAL_DELAY);
        assert_eq!(c.pending[0].vel, velocities[0]);
        let mut announced = [None, None];
        let mut returned = [false, false];
        for step in 0..=500 {
            for p in &c.pending {
                let i = (p.id - 71) as usize;
                let locked = (p.pos, p.vel);
                if let Some((_, original)) = announced[i] {
                    assert_eq!(locked, original);
                } else {
                    assert_eq!(p.left, PORTAL_DELAY);
                    assert_eq!(p.vel, velocities[i]);
                    assert!(c.route_clear(Flight::new(p.pos, p.vel), EXIT_MARGIN));
                    announced[i] = Some((step, locked));
                }
            }
            for (i, id) in [71, 72].into_iter().enumerate() {
                if let Some(b) = c.sim.ball(id) {
                    let (start, locked) = announced[i].expect("missing preview");
                    assert!(step - start >= 200);
                    assert_eq!((b.pos, b.vel), locked);
                    assert!(!returned[i]);
                    returned[i] = true;
                    c.sim.remove_ball(id);
                }
            }
            if returned == [true, true] { break; }
            c.after(0.01);
        }
        assert_eq!(returned, [true, true]);
        assert!(c.pending_portals().is_empty());
        assert_eq!(c.events.iter().filter(|e| matches!(e, ArcadeEvent::PortalOut { balls: 1, .. })).count(), 2);
    }

    #[test]
    fn locked_flight_survives_crossing_ball_and_blocks_later_fixtures() {
        let mut c = core();
        c.portal_sunk(0, 9, 1.4);
        let (pos, vel) = (c.pending[0].pos, c.pending[0].vel);
        let flight = Flight::new(pos, vel);
        let ahead = pos + flight.delta;
        // Greater than a ball diameter from the mouth, on the launch path.
        c.sim.spawn_ball_at(12, ahead, Vec2::X, None);
        c.after(PORTAL_DELAY + 0.01);
        assert_eq!((c.pending[0].pos, c.pending[0].vel, c.pending[0].left), (pos, vel, 0.0));
        assert!(c.sim.ball(9).is_none());
        c.sim.remove_ball(12);
        // Even a fixture beyond the old 0.24 centre exclusion can hit the path.
        let edge = pos + vel.normalize() * 0.245;
        assert!(c.place_in((edge.x, edge.x), (edge.y, edge.y), &[], 3.0).is_none());
        c.after(0.01);
        assert_eq!((c.sim.ball(9).unwrap().pos, c.sim.ball(9).unwrap().vel), (pos, vel));
        assert!(c.place_in((edge.x, edge.x), (edge.y, edge.y), &[], 3.0).is_none());
        assert!(c.pending_portals().is_empty());
        assert_eq!(c.sim.balls().len(), 1);
    }

    #[test]
    fn concurrent_warnings_have_disjoint_paths() {
        let mut c = core();
        for id in 1..=8 {
            c.portal_sunk(0, id, 2.0);
        }
        assert!(c.pending.len() >= 2);
        assert_eq!(c.pending_portals().len(), 8);
        let paths: Vec<_> = c.reserved().collect();
        for (i, path) in paths.iter().enumerate() {
            assert!(paths[i + 1..].iter().all(|other| path.separated(*other)));
        }
    }

    #[test]
    fn a_sunk_ball_returns_once_after_two_seconds() {
        let mut c = core();
        c.extras.portals.push(Portal::new(Vec2::new(0.3, 1.2)));
        c.apply();
        c.portal_sunk(0, 9, 1.4);
        assert_eq!(c.pending_portals(), &[(0, PORTAL_DELAY)]);
        c.after(1.5);
        assert_eq!(c.sim.balls().len(), 0);
        assert!((c.pending_portals()[0].1 - 0.5).abs() < 1e-5);
        c.after(0.6);
        assert!(c.pending_portals().is_empty());
        assert_eq!(c.sim.balls().len(), 1);
        assert!(c.events.iter().any(|e| matches!(
            e,
            ArcadeEvent::PortalOut {
                portal: 0,
                balls: 1,
                ..
            }
        )));
        let b = c.sim.ball(9).unwrap();
        assert!(b.pos.y > 1.0);
        assert!((b.vel.length() - 1.4).abs() < 1e-4);
    }

    #[test]
    fn a_portal_keeps_the_population_and_respects_minimum_speed() {
        let mut c = core();
        c.extras.portals.push(Portal::new(Vec2::new(0.3, 1.2)));
        c.apply();
        for i in 0..3 {
            c.sim.spawn_ball_at(
                10 + i,
                Vec2::new(0.2 + 0.2 * i as f32, 1.6),
                Vec2::new(0.0, -0.8),
                None,
            );
        }
        c.portal_sunk(0, 9, 0.1);
        c.after(PORTAL_DELAY + 0.01);
        assert_eq!(c.sim.balls().len(), 4);
        assert!(c.events.iter().any(|e| matches!(
            e,
            ArcadeEvent::PortalOut {
                portal: 0,
                balls: 1,
                ..
            }
        )));
        let b = c.sim.balls().last().unwrap();
        assert!(b.vel.length() >= c.sim.tunables().respawn_speed - 1e-4);
        // A fifth ball can also return without a four-ball cap.
        c.portal_sunk(0, 99, 1.0);
        c.after(PORTAL_DELAY + 0.5);
        assert!(c.pending.is_empty());
        assert_eq!(c.sim.balls().len(), 5);
    }

    #[test]
    fn split_does_not_return_score_or_fuse() {
        let mut g = plain();
        let y = 0.3 - g.core.sim.tunables().band_lift;
        g.core
            .sim
            .set_touches(&[Vec2::new(0.4, y), Vec2::new(0.6, y)]);
        drive(&mut g, 0.5);
        g.core
            .sim
            .spawn_ball_at(7, Vec2::new(0.5, 0.5), -Vec2::Y * 0.9, None);
        drive(&mut g, 0.4);
        assert_eq!(g.core.sim.balls().len(), 2);
        assert_eq!((g.core.returns, g.core.score), (0, 0));
        let a = g.core.sim.balls()[0].clone();
        let b = g.core.sim.balls()[1].clone();
        for (id, x, dir) in [(a.id, 0.47, 1.0), (b.id, 0.53, -1.0)] {
            g.core.sim.spawn_ball_at_family(
                id,
                a.family,
                Vec2::new(x, 1.0),
                Vec2::new(dir, 0.3),
                false,
                None,
            );
        }
        drive(&mut g, 0.02);
        assert_eq!(g.core.sim.balls().len(), 2);
    }

    #[test]
    fn loss_and_two_portal_entries_resolve_together() {
        let mut g = plain();
        for (id, x) in [(1, 0.25), (2, 0.75)] {
            let p = Vec2::new(x, 1.35);
            g.core.extras.portals.push(Portal::new(p));
            g.core.sim.spawn_ball_at(id, p, Vec2::Y * 2.0, None);
        }
        g.core.apply();
        g.core
            .sim
            .spawn_ball_at(3, Vec2::new(0.5, 0.001), -Vec2::Y, None);
        drive(&mut g, 1.0 / 120.0);
        assert!(!g.core.finished);
        assert!(g.core.extras.portals.is_empty());
        assert_eq!(g.core.pending.len(), 2);
        assert!(g.core.sim.balls().is_empty());
        let locked: Vec<_> = g
            .core
            .pending
            .iter()
            .map(|p| (p.id, p.pos, p.vel))
            .collect();
        drive(&mut g, 1.0);
        for (p, expected) in g.core.pending.iter().zip(&locked) {
            assert_eq!((p.id, p.pos, p.vel), *expected);
            assert!(p.pos.y >= 1.0 && p.pos.y < 2.0);
        }
        drive(&mut g, 1.01);
        assert_eq!(g.core.sim.balls().len(), 2);
        for (id, _, v) in locked {
            assert!((g.core.sim.ball(id).unwrap().vel - v).length() < 0.001);
        }
    }

    #[test]
    fn simultaneous_entries_at_one_entrance_only_take_one_ball() {
        let mut g = plain();
        let p = Vec2::new(0.3, 1.4);
        g.core.extras.portals.push(Portal::new(p));
        g.core.apply();
        for id in [1, 2] {
            g.core.sim.spawn_ball_at(id, p, Vec2::Y, None);
        }
        drive(&mut g, 0.01);
        assert_eq!(g.core.sim.balls().len(), 1);
        assert_eq!(g.core.pending.len(), 1);
        assert!(g.core.extras.portals.is_empty());
    }

    #[test]
    fn a_held_ball_survives_another_balls_concession() {
        let mut g = plain();
        g.core
            .sim
            .set_touches(&[Vec2::new(0.27, 0.25), Vec2::new(0.73, 0.25)]);
        drive(&mut g, 0.1);
        g.core
            .sim
            .spawn_ball_at(12, Vec2::new(0.5, 0.5), -Vec2::Y, None);
        drive(&mut g, 0.25);
        assert!(g.core.sim.ball(12).unwrap().is_held());
        g.core
            .sim
            .spawn_ball_at(13, Vec2::new(0.9, 0.001), -Vec2::Y, None);
        drive(&mut g, 0.02);
        assert!(!g.core.finished);
        assert!(g.core.sim.ball(12).unwrap().is_held());
        assert!(g.core.sim.ball(13).is_none());
    }

    /// Three balls fired together are three returns, all counted at the one speed, even where each
    /// return raises the pace.
    #[test]
    fn balls_fired_together_each_count_and_leave_level() {
        for returns in [0, 30] {
            let mut g = Fog::new(1);
            g.core().first_drop = 0.0;
            g.core().returns = returns;
            let hands = |w: f32| {
                let half = Vec2::new(w * 0.5, 0.0);
                crate::touches_for_ends(Vec2::new(0.5, 0.5) - half, Vec2::new(0.5, 0.5) + half, &Tunables::default())
            };
            g.core().sim.set_touches(&hands(0.18));
            drive(&mut g, 0.02);
            for id in 21..=23 {
                g.core().sim.spawn_ball_at(id, Vec2::new(0.5, 0.56), -Vec2::Y, None);
                drive(&mut g, 0.1);
            }
            assert_eq!(g.core().sim.balls().iter().filter(|b| b.is_held()).count(), 3);
            assert_eq!(g.core().returns, returns, "a catch is not a return yet");
            let mut w = 0.18;
            while g.core().returns == returns && w < 0.4 {
                w += 0.01;
                g.core().sim.set_touches(&hands(w));
                drive(&mut g, 0.01);
            }
            assert_eq!(g.core().returns, returns + 3);
            let v: Vec<f32> = (21..=23).map(|id| g.core().speed_of(id)).collect();
            assert!(v.iter().all(|s| (s - v[0]).abs() < 2e-3), "{v:?}");
        }
    }

    #[test]
    fn full_circle_exit_directions_have_no_vertical_clamp() {
        let mut quadrants = [0usize; 4];
        let mut horizontal = false;
        for seed in 0..256 {
            let mut c = Core::new(seed, 2, Tunables::default());
            c.first_drop = 0.0;
            c.portal_sunk(0, 8, 4.8);
            let v = c.pending[0].vel;
            let p = c.pending[0].pos;
            assert!(p.y > 1.0 && p.y < 2.0);
            quadrants[usize::from(v.x >= 0.0) + 2 * usize::from(v.y >= 0.0)] += 1;
            horizontal |= v.y.abs() < 0.08;
            c.after(PORTAL_DELAY);
            let mut g = Plain { core: c };
            drive(&mut g, 1.0 / 120.0);
            let b = g.core.sim.ball(8).unwrap();
            assert!((b.vel - v).length() < 0.0001);
            assert!((b.pos - p - v / 120.0).length() < 0.0001);
        }
        assert!(horizontal);
        assert!(
            quadrants.iter().all(|n| (35..95).contains(n)),
            "{quadrants:?}"
        );
    }
}
