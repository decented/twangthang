//! Arcade: eight single-player high-score mini games. Each one drives a [`FieldSim`]
//! with a closed top and no opponent; the score is the speed of the ball at the back
//! wall (and whatever else the game rewards) until the first goal ends the run.
//!
//! Like the training drills, an arcade game is a pure, deterministic controller: give
//! it a seed, feed it the thumbs with [`Arcade::set_touches`], advance it with
//! [`Arcade::step`], render [`Arcade::sim`] and play sounds from [`Arcade::events`].
//!
//! Scoring: a *return* (a band bounce or a fire of any ball) arms the ball; the first
//! top-wall hit of an armed ball scores [`wall_points`] of its speed and disarms it.
//! Drops, redrops and portal births start unarmed. Returns themselves score nothing.
//!
//! Shared rules: a *return* is a band bounce or a fire of any ball; the first goal
//! conceded ends the run; a ball with no band contact for [`STALL_SECS`] is replaced
//! by a fresh drop ([`ArcadeEvent::Redropped`]); at most [`MAX_BALLS`] balls are ever
//! in play; a ball sunk in a portal comes back out as two, [`PORTAL_DELAY`] seconds later.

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
/// How far below the top wall's contact height a `WallBounce` may sit and still count as
/// the top wall (a sub-step can carry the ball past the wall before it is put back).
const TOP_TOLERANCE: f32 = 0.03;

/// The slowest a ball goes (`Tunables::min_ball_speed`, 0.8): worth 1 point at the wall.
pub const WALL_MIN_SPEED: f32 = 0.8;

/// Points for a ball hitting the back wall at `speed`: `(speed / 0.8)^2` rounded, from 1
/// to [`WALL_POINTS_MAX`]. 0.8 is 1 point, 1.2 is 2, 1.6 is 4, 2.0 is 6, 2.26 is 8,
/// 2.53 is 10.
pub fn wall_points(speed: f32) -> u32 {
    if !speed.is_finite() {
        return 1;
    }
    let r = speed / WALL_MIN_SPEED;
    ((r * r).round() as u32).clamp(1, WALL_POINTS_MAX)
}

/// Most balls in play in any game.
pub const MAX_BALLS: usize = 4;
/// Seconds between a ball sinking into a portal and two balls coming out of it.
pub const PORTAL_DELAY: f32 = 2.0;
/// Top of the touch zone (`touch_zone_frac * field_h` with the default tunables).
pub const ZONE_TOP: f32 = 0.56;
/// The fastest a game speeds a ball up to. The sim keeps every free ball at or below
/// `Tunables::max_ball_speed` (2.6), and `tests/arcade_sim.rs` checks that a ball at
/// this speed still cannot tunnel through a band, a peg, a portal or a ring at 30 and
/// 60 frames a second.
pub const SAFE_MAX_SPEED: f32 = 2.6;
/// Seconds without band contact after which a ball is replaced.
pub const STALL_SECS: f32 = 10.0;
/// Delay before the first ball.
const FIRST_DROP: f32 = 0.8;
/// Spread of the first drop around the centre.
const FIRST_SPREAD: f32 = 0.2;
/// Widest heading of a drop, in degrees off straight down (inside the entry angle).
const DROP_ANGLE_DEG: f32 = 30.0;
/// Heading of a ball out of a portal, in degrees either side of straight down.
const PORTAL_ANGLE_DEG: f32 = 30.0;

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
            ArcadeKind::Pegs => "Pegs",
            ArcadeKind::Bullseye => "Bullseye",
            ArcadeKind::Fog => "Fog",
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

    /// The kind with this [`key`](Self::key).
    pub fn from_key(key: &str) -> Option<ArcadeKind> {
        ArcadeKind::ALL.into_iter().find(|k| k.key() == key)
    }

    /// One short line for the game's card.
    pub fn rule(self) -> &'static str {
        match self {
            ArcadeKind::Squeeze => "The roof comes down. Keep it going.",
            ArcadeKind::PileUp => "Every 2 returns, something new. It all stays.",
            ArcadeKind::Juggler => "Another ball every 6 returns.",
            ArcadeKind::Speedball => "Every return is faster.",
            ArcadeKind::Pegs => "Pop every peg. Clear the board.",
            ArcadeKind::Bullseye => "Shoot through the ring.",
            ArcadeKind::Fog => "You can't see the top. Listen for it.",
            ArcadeKind::Orbit => "The wells are moving.",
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
    /// A ball dropped in (the first one, a Juggler ball or a redrop).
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
    /// Balls came out of a portal.
    PortalOut {
        /// Portal index.
        portal: u8,
        /// How many came out (one if the field was nearly full).
        balls: u8,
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
    /// A stalled ball was replaced by a fresh drop.
    Redropped {
        /// The new ball.
        id: BallId,
    },
    /// The run is over (a goal was conceded).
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
    /// True once a goal has been conceded.
    fn finished(&self) -> bool;
    /// Seconds of play so far.
    fn elapsed(&self) -> f32;
    /// Balls waiting to come out of portals: `(portal index, seconds left)`.
    fn pending_portals(&self) -> &[(u8, f32)] {
        &[]
    }
    /// Fog: the height above which the field is hidden. `None` in every other game.
    fn fog_y(&self) -> Option<f32> {
        None
    }
}

/// A sunk ball waiting to come back out as two.
struct Pending {
    portal: u8,
    left: f32,
    speed: f32,
}

/// The machinery every game shares: the field, the score, ball feeding, the anti-stall
/// timer and portal re-emission.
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
    next_id: BallId,
    first_drop: f32,
    /// Seconds since each ball last touched the band.
    ages: Vec<(BallId, f32)>,
    pending: Vec<Pending>,
    pending_view: Vec<(u8, f32)>,
    /// Balls that a return has armed and the back wall has not yet cashed.
    armed: Vec<BallId>,
}

impl Core {
    pub fn new(seed: u64, salt: u64, tunables: Tunables) -> Core {
        let layout = FieldLayout::new(Mode::Duel, Vec::new());
        let mut sim = FieldSim::new(layout, tunables, 0);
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
            next_id: 1,
            first_drop: FIRST_DROP,
            ages: Vec::new(),
            pending: Vec::new(),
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
            self.score += points;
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

    /// A `WallBounce`: if it is the top wall and the ball is armed, cash it.
    fn wall_hit(&mut self, id: BallId, pos: Vec2) {
        let reach = self.top() - self.sim.tunables().ball_radius - TOP_TOLERANCE;
        let going_down = self.sim.ball(id).is_some_and(|b| b.vel.y < 0.0);
        if pos.y < reach || !going_down || !self.disarm(id) {
            return;
        }
        let speed = self.speed_of(id);
        let points = wall_points(speed);
        self.score_points(points, pos, speed);
    }

    /// Drop a ball from the top at `x`, heading `angle` radians off straight down.
    fn drop_at(&mut self, x: f32, angle: f32) -> BallId {
        let id = self.next_id;
        self.next_id += 1;
        let speed = self.sim.tunables().respawn_speed;
        self.sim.spawn_ball(BallEntry::drop_in(id, x, angle, speed));
        self.ages.push((id, 0.0));
        self.events.push(ArcadeEvent::Spawned { id });
        id
    }

    fn drop_angle(&mut self) -> f32 {
        let a = DROP_ANGLE_DEG.to_radians();
        self.rng.gen_range(-a..=a)
    }

    /// Drop a fresh ball at a seeded x. Returns false (and does nothing) at the ball cap.
    pub fn drop_ball(&mut self) -> bool {
        if self.balls_in_play() >= MAX_BALLS {
            return false;
        }
        let x = self.rng.gen_range(0.2..=0.8);
        let angle = self.drop_angle();
        self.drop_at(x, angle);
        true
    }

    /// Make sure a ball is moving at least `speed` (capped at [`SAFE_MAX_SPEED`]),
    /// keeping its heading. A ball already faster is left alone. This is how the
    /// ramping games speed up for good: a wide band cannot slow the game back down.
    pub fn raise_speed(&mut self, id: BallId, speed: f32) {
        if let Some(b) = self.sim.ball(id) {
            if b.vel.length() < speed {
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
    fn begin(&mut self, dt: f32) -> Option<Vec<FieldEvent>> {
        self.events.clear();
        if self.finished {
            return None;
        }
        let dt = dt.max(0.0);
        if self.first_drop > 0.0 {
            self.first_drop -= dt;
            if self.first_drop <= 0.0 {
                let spread = self.rng.gen_range(-FIRST_SPREAD..=FIRST_SPREAD);
                let angle = self.drop_angle();
                self.drop_at(0.5 + spread, angle);
            }
        }
        let fe = self.sim.step(dt);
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
        // Out at a gentle speed whatever went in, so a pair is readable: between the drop
        // speed and a quarter above it.
        let base = self.sim.tunables().respawn_speed;
        let speed = speed.clamp(base, base * 1.25).min(SAFE_MAX_SPEED);
        self.pending.push(Pending {
            portal,
            left: PORTAL_DELAY,
            speed,
        });
        self.refresh_pending_view();
    }

    fn refresh_pending_view(&mut self) {
        self.pending_view.clear();
        self.pending_view
            .extend(self.pending.iter().map(|p| (p.portal, p.left)));
    }

    pub fn pending_portals(&self) -> &[(u8, f32)] {
        &self.pending_view
    }

    fn over(&mut self) {
        self.finished = true;
        self.events.push(ArcadeEvent::Over);
    }

    /// End of a step: redrop stalled balls, run the portal timers.
    fn after(&mut self, dt: f32) {
        let held: Vec<BallId> = self
            .sim
            .balls()
            .iter()
            .filter(|b| b.is_held())
            .map(|b| b.id)
            .collect();
        let mut stalled = Vec::new();
        for (id, age) in &mut self.ages {
            if held.contains(id) {
                *age = 0.0;
            } else {
                *age += dt;
                if *age >= STALL_SECS {
                    stalled.push(*id);
                }
            }
        }
        for id in stalled {
            self.ages.retain(|(b, _)| *b != id);
            self.disarm(id);
            self.sim.remove_ball(id);
            let x = self.rng.gen_range(0.2..=0.8);
            let angle = self.drop_angle();
            let new = self.drop_at(x, angle);
            // `drop_at` pushed Spawned; a redrop is announced as its own event too.
            self.events.push(ArcadeEvent::Redropped { id: new });
        }
        // Portals.
        if !self.pending.is_empty() {
            let mut i = 0;
            while i < self.pending.len() {
                self.pending[i].left = (self.pending[i].left - dt).max(0.0);
                // A full field keeps the portal waiting rather than losing the ball.
                if self.pending[i].left <= 0.0 && self.balls_in_play() < MAX_BALLS {
                    let Pending { portal, speed, .. } = self.pending.remove(i);
                    self.emit(portal, speed);
                } else {
                    i += 1;
                }
            }
            self.refresh_pending_view();
        }
    }

    /// Two balls out of `portal` at `speed`, 30 degrees either side of straight down
    /// (one if that would pass [`MAX_BALLS`]).
    fn emit(&mut self, portal: u8, speed: f32) {
        let room = MAX_BALLS.saturating_sub(self.balls_in_play());
        let n = room.min(2);
        let a = PORTAL_ANGLE_DEG.to_radians();
        let mut out = 0u8;
        for k in 0..n {
            let ang = if k == 0 { -a } else { a };
            let vel = Vec2::new(ang.sin(), -ang.cos()) * speed;
            let id = self.next_id;
            self.next_id += 1;
            if self.sim.spawn_from_portal(id, portal, vel) {
                self.ages.push((id, 0.0));
                out += 1;
            }
        }
        if out > 0 {
            self.events
                .push(ArcadeEvent::PortalOut { portal, balls: out });
        }
    }

    /// Nothing left to play with (no ball, none coming): drop one.
    fn keep_fed(&mut self) {
        if self.first_drop <= 0.0 && self.sim.balls().is_empty() && self.pending.is_empty() {
            self.drop_ball();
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
        if xr.0 > xr.1 || yr.0 > yr.1 {
            return None;
        }
        for _ in 0..40 {
            let p = Vec2::new(
                self.rng.gen_range(xr.0..=xr.1),
                self.rng.gen_range(yr.0..=yr.1),
            );
            if (p.x - 0.5).abs() < 0.10 && p.y > ceiling - 0.3 {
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
    let Some(fe) = g.core().begin(dt) else {
        return;
    };
    for ev in fe {
        g.core().events.push(ArcadeEvent::Field(ev.clone()));
        match ev {
            FieldEvent::BandBounce { id, .. } | FieldEvent::Fired { id, .. } => {
                g.core().returned(id);
                g.on_return(id);
            }
            FieldEvent::WallBounce { id, pos } => {
                g.core().wall_hit(id, pos);
                g.on_field(&ev);
            }
            FieldEvent::Caught { id, .. } => g.core().touch(id),
            FieldEvent::PortalSunk {
                portal,
                ball,
                speed,
            } => g.core().portal_sunk(portal, ball, speed),
            FieldEvent::GoalConceded { .. } => {
                g.core().over();
                return;
            }
            _ => g.on_field(&ev),
        }
    }
    g.core().after(dt);
    g.core().keep_fed();
    g.tick(dt);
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
    fn wall_points_follow_the_speed_squared() {
        for (speed, want) in [
            (0.8, 1),
            (1.2, 2),
            (1.6, 4),
            (2.0, 6),
            (2.26, 8),
            (2.53, 10),
            (2.6, 10),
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
        assert_eq!(got[0].0, 6, "2.0 is worth 6: {got:?}");
        assert!((got[0].1 - 2.0).abs() < 0.05, "{got:?}");
        assert_eq!(g.core.score, 6);
        assert!(!g.core.armed.contains(&7));
        // Back up to the roof with no band in between: nothing.
        g.core.sim.set_ball_velocity(7, Vec2::new(0.0, 2.0));
        let again = run(&mut g, 1.2);
        assert!(again.is_empty(), "{again:?}");
        assert_eq!(g.core.score, 6);
        // A return arms it again.
        g.core.returned(7);
        assert_eq!(g.core.returns, 1);
        assert_eq!(g.core.score, 6, "a return itself scores nothing");
        g.core.sim.set_ball_velocity(7, Vec2::new(0.0, 1.2));
        let third = run(&mut g, 1.5);
        assert_eq!(third.iter().map(|s| s.0).collect::<Vec<_>>(), vec![2]);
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
    fn a_ball_coming_out_of_a_portal_or_a_redrop_is_not_armed() {
        let mut c = core();
        c.extras.portals.push(Portal::new(Vec2::new(0.3, 1.2)));
        c.apply();
        c.armed.push(9);
        c.portal_sunk(0, 9, 1.4);
        assert!(c.armed.is_empty());
        c.after(PORTAL_DELAY + 0.01);
        assert_eq!(c.sim.balls().len(), 2);
        assert!(c.armed.is_empty());
    }

    fn core() -> Core {
        Core::new(1, 0, Tunables::default())
    }

    #[test]
    fn a_stalled_ball_is_replaced_without_losing_points() {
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
        c.events.clear();
        c.after(0.2);
        assert!(c.sim.ball(50).is_none());
        assert_eq!(c.sim.balls().len(), 1, "same number of balls in play");
        assert_eq!(c.score, 7);
        assert!(c
            .events
            .iter()
            .any(|e| matches!(e, ArcadeEvent::Redropped { .. })));
    }

    #[test]
    fn a_sunk_ball_comes_out_as_two_after_two_seconds() {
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
        assert_eq!(c.sim.balls().len(), 2);
        assert!(c.events.contains(&ArcadeEvent::PortalOut {
            portal: 0,
            balls: 2
        }));
        let mut xs = Vec::new();
        for b in c.sim.balls() {
            assert_eq!(b.pos, Vec2::new(0.3, 1.2));
            // Sunk at 1.4, out at the gentle cap: 1.25 x the drop speed (0.8).
            assert!((b.vel.length() - 1.0).abs() < 1e-4, "{:?}", b.vel);
            let deg = b.vel.x.atan2(-b.vel.y).to_degrees();
            assert!((deg.abs() - 30.0).abs() < 0.1, "heading {deg}");
            xs.push(b.vel.x);
        }
        assert!(xs[0] * xs[1] < 0.0, "one either side");
    }

    #[test]
    fn a_portal_never_passes_the_ball_cap_and_comes_out_at_least_at_drop_speed() {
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
        assert_eq!(c.sim.balls().len(), MAX_BALLS);
        assert!(c.events.contains(&ArcadeEvent::PortalOut {
            portal: 0,
            balls: 1
        }));
        let b = c.sim.balls().last().unwrap();
        assert!(b.vel.length() >= c.sim.tunables().respawn_speed - 1e-4);
        // Nothing lost when the field is full: it waits.
        c.portal_sunk(0, 99, 1.0);
        c.after(PORTAL_DELAY + 0.5);
        assert_eq!(c.sim.balls().len(), MAX_BALLS);
        assert_eq!(c.pending_portals(), &[(0, 0.0)]);
        c.sim.remove_ball(10);
        c.after(0.01);
        assert!(c.pending_portals().is_empty());
        assert_eq!(c.sim.balls().len(), MAX_BALLS);
    }
}
