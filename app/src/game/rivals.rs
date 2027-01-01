//! Local Duel opponents. Only completed wins and losses leave the match.
use super::solo::atomic_write;
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, io, path::Path};
use twang_core::{BandState, BotController, BotTuning, FieldSim, Vec2};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rival {
    Wall,
    Sniper,
    Rusher,
}

impl Rival {
    pub const ALL: [Self; 3] = [Self::Wall, Self::Sniper, Self::Rusher];

    pub fn name(self) -> &'static str {
        match self {
            Self::Wall => "Wall",
            Self::Sniper => "Sniper",
            Self::Rusher => "Rusher",
        }
    }

    pub fn habit(self) -> &'static str {
        match self {
            Self::Wall => "Wide band, soft returns",
            Self::Sniper => "Charges and aims for gaps",
            Self::Rusher => "High band, fast returns",
        }
    }

    pub fn counter(self) -> &'static str {
        match self {
            Self::Wall => "Watch Wall. Aim for the wider gap.",
            Self::Sniper => "Play fast. Pinch to split (advanced).",
            Self::Rusher => "Slow it down or aim wide.",
        }
    }

    pub fn tuning(self) -> BotTuning {
        let hard = BotTuning::at_skill(1.0);
        match self {
            Self::Wall => BotTuning {
                reaction_base: 0.20, reaction_per_speed: 0.06, aim_error_base: 0.04,
                aim_error_per_speed: 0.18,
                hand_speed: 3.4, catch_chance: 0.05, catch_max_speed: 1.2,
                fire_delay: 0.3, fire_rate: 1.6, taut_width: 0.50, band_y: 0.42, ..hard
            },
            Self::Sniper => BotTuning {
                reaction_base: 0.20, reaction_per_speed: 0.10, aim_error_base: 0.03,
                hand_speed: 2.6, catch_chance: 0.80, catch_max_speed: 1.8,
                fire_delay: 0.9, fire_rate: 2.6, taut_width: 0.44, band_y: 0.48, ..hard
            },
            Self::Rusher => BotTuning {
                reaction_base: 0.20, reaction_per_speed: 0.06, aim_error_base: 0.06,
                hand_speed: 4.0, catch_chance: 0.10, catch_max_speed: 1.5,
                fire_delay: 0.2, fire_rate: 2.4, taut_width: 0.34, band_y: 0.54, ..hard
            },
        }
    }
}

#[derive(Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub wins: u32,
    pub losses: u32,
}

#[derive(Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(deny_unknown_fields)]
pub struct Records {
    wall: Record,
    sniper: Record,
    rusher: Record,
}

impl Records {
    pub fn get(&self, who: Rival) -> Record {
        match who {
            Rival::Wall => self.wall,
            Rival::Sniper => self.sniper,
            Rival::Rusher => self.rusher,
        }
    }

    pub fn load(dir: &Path) -> io::Result<Self> {
        match std::fs::read(dir.join("rivals.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }

    pub fn with_result(mut self, who: Rival, won: bool) -> Self {
        let row = match who {
            Rival::Wall => &mut self.wall,
            Rival::Sniper => &mut self.sniper,
            Rival::Rusher => &mut self.rusher,
        };
        let value = if won { &mut row.wins } else { &mut row.losses };
        *value = value.saturating_add(1);
        self
    }

    pub fn record(dir: &Path, who: Rival, won: bool) -> io::Result<Self> {
        // A corrupt or newer file stays intact. Never open solo.json here.
        let next = Self::load(dir)?.with_result(who, won);
        atomic_write(&dir.join("rivals.json"), &serde_json::to_vec(&next).map_err(io::Error::other)?)?;
        Ok(next)
    }
}

// All distances use field units. These limits affect only the proposed
// local thumb path. The normal reaction queue still delays the entire pose.
#[derive(Clone, Copy, Debug)]
pub(super) enum Movement {
    Wall { slide: f32, recenter: f32, guard_lane: bool },
    Sniper { slide: f32, follow_seconds: f32, ready: Option<f32> },
    Rusher { stride: f32, lean_after: f32 },
}

impl Rival {
    pub(super) fn movement(self) -> Movement {
        match self {
            Self::Wall => Movement::Wall { slide: 0.40, recenter: 0.04, guard_lane: true },
            Self::Sniper => Movement::Sniper { slide: 0.72, follow_seconds: 2.5, ready: Some(0.20) },
            Self::Rusher => Movement::Rusher { stride: 0.15, lean_after: 0.55 },
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Observation {
    approaching: bool,
    holding: bool,
    outbound: Option<f32>,
}

#[cfg_attr(test, derive(Clone))]
#[derive(Default)]
struct Stance {
    // Offset of the centre of the band from the middle of the field.
    offset: f32,
    lateral_speed: f32,
    #[cfg(test)]
    instant: bool,
    follow: f32,
    chase: f32,
    direction: f32,
    lane: Option<f32>,
    spread: Option<f32>,
}

impl Stance {
    fn track(&mut self, motion: Movement, dt: f32, requested: f32, approaching: bool, holding: bool) -> f32 {
        let (goal, rate) = match motion {
            // Stay planted after covering a lane. Moving a wide guard to
            // the opposite side takes time, especially after a quick return.
            Movement::Wall { slide, recenter, guard_lane } => {
                if holding { (self.offset, 0.0) }
                else if approaching { (requested, slide) }
                else if let Some(lane) = self.lane.filter(|_| guard_lane) { (lane, slide) }
                else { (0.0, recenter) }
            }
            // During follow-through keep the shooting stance. Sideways
            // movement builds back up as the hands return to neutral.
            Movement::Sniper { slide, follow_seconds, .. } => {
                if holding {
                    self.follow = follow_seconds;
                    (self.offset, 0.0)
                } else {
                    self.follow = (self.follow - dt).max(0.0);
                    let recovery = 1.0 - self.follow / follow_seconds;
                    let rate = slide * (0.15 + 0.85 * recovery);
                    if approaching { (requested, rate) } else { (0.0, rate * 0.08) }
                }
            }
            // Rusher presses high. A prolonged approach carries the first
            // lunge beyond its mark. Reset when the ball leaves or is held.
            Movement::Rusher { stride, lean_after } => {
                if approaching && !holding {
                    if self.direction == 0.0 && requested.abs() > 0.01 {
                        self.direction = requested.signum();
                    }
                    self.chase += dt;
                } else {
                    self.chase = 0.0;
                    self.direction = 0.0;
                }
                let carry = stride * (self.chase - lean_after).max(0.0);
                (requested + self.direction * carry, 4.0)
            }
        };
        if let Movement::Wall { slide, .. } = motion {
            #[cfg(test)]
            if self.instant {
                self.offset += (goal - self.offset).clamp(-rate * dt, rate * dt);
                return self.offset;
            }
            // Both hands travel together. A quarter second to reach cruise
            // also means a quarter second to stop after a full-speed swing.
            // Ease into nearby targets to avoid hunting around a steady lane.
            let change = slide * dt / 0.25;
            let wanted = ((goal - self.offset) / 0.08).clamp(-rate, rate);
            self.lateral_speed += (wanted - self.lateral_speed).clamp(-change, change);
            self.offset += self.lateral_speed * dt;
        } else {
            self.offset += (goal - self.offset).clamp(-rate * dt, rate * dt);
        }
        self.offset
    }

    fn pose(&mut self, motion: Movement, dt: f32, hands: [Vec2; 2], t: &twang_core::Tunables, seen: Observation) -> [Vec2; 2] {
        let Observation { approaching, holding, outbound } = seen;
        if let Movement::Wall { guard_lane: true, .. } = motion {
            if approaching {
                self.lane = None;
            } else if outbound.is_some() {
                self.lane = outbound;
            }
        }
        // Recover the controller's band centre, accounting for shrinking
        // thumb insets by the walls. Translate both ends equally so the
        // player's normal catch, charge and fire rules remain in force.
        let axis = (hands[1] - hands[0]).normalize_or_zero();
        let lift = Vec2::Y * t.band_lift;
        let left = hands[0] + lift + axis * hands[0].x.clamp(0.0, t.band_offset);
        let right = hands[1] + lift - axis * (t.field_w - hands[1].x).clamp(0.0, t.band_offset);
        let requested = (left.x + right.x - t.field_w) * 0.5;
        let offset = self.track(motion, dt, requested, approaching, holding);
        if let Movement::Sniper { ready: Some(ready), .. } = motion {
            let spread = self.spread.get_or_insert(ready);
            // Start poised for a catch. Open for a bounce only after the
            // same queued reaction as lateral movement. Never limit a fire.
            if holding {
                *spread = left.distance(right);
            } else {
                let want = if approaching { left.distance(right) } else { ready };
                let step = dt * 0.60;
                *spread += (want - *spread).clamp(-step, step);
                let half = 0.5 * *spread;
                let x = (offset + t.field_w * 0.5).clamp(t.band_x_min + half, t.band_x_max - half);
                self.offset = x - t.field_w * 0.5;
                let c = Vec2::new(x, (left.y + right.y) * 0.5);
                return twang_core::touches_for_ends(c - Vec2::X * half, c + Vec2::X * half, t);
            }
        }
        let dx = (offset - requested).clamp(t.band_x_min - left.x, t.band_x_max - right.x);
        if (requested + dx - offset).abs() > 1e-6 {
            self.lateral_speed = 0.0;
        }
        self.offset = requested + dx;
        if dx.abs() < 1e-6 { return hands; }
        let shift = Vec2::X * dx;
        twang_core::touches_for_ends(left + shift, right + shift, t)
    }
}

// Delay both thumbs together. The stock controller delays lateral tracking
// only, which would let a rival start narrowing for a catch immediately.
#[cfg_attr(test, derive(Clone))]
pub(super) struct RivalHands {
    rival: Rival,
    controller: BotController,
    pub(super) movement: Movement,
    stance: Stance,
    #[cfg(test)]
    historical: bool,
    queue: VecDeque<(u64, [Vec2; 2], Observation)>,
    seen: Observation,
    last: Option<u64>,
    target: [Vec2; 2],
    applied: [Vec2; 2],
    aim: Option<f32>,
}

impl RivalHands {
    pub fn new(rival: Rival, seed: u64) -> Self {
        let p = rival.tuning();
        let controller = BotController::with_tuning(BotTuning {
            reaction_base: 0.0, reaction_per_speed: 0.0, ..p
        }, seed);
        Self {
            #[cfg(test)]
            historical: false,
            rival, controller, movement: rival.movement(), stance: Stance::default(), queue: VecDeque::new(), seen: Observation::default(), last: None, target: [Vec2::ZERO; 2], applied: [Vec2::ZERO; 2], aim: None }
    }

    // Rebuild the original controller before its first observation. Keep
    // the current delayed hands, stance and inertia for both arms.
    #[cfg(test)]
    pub(super) fn use_archived_wall_accuracy(&mut self, seed: u64) {
        assert_eq!(self.rival, Rival::Wall);
        assert!(self.last.is_none() && self.queue.is_empty() && !self.historical);
        let hard = BotTuning::at_skill(1.0);
        assert_eq!(hard.aim_error_per_speed, 0.155);
        self.controller = BotController::with_tuning(BotTuning {
            reaction_base: 0.0, reaction_per_speed: 0.0,
            aim_error_per_speed: hard.aim_error_per_speed, ..self.rival.tuning()
        }, seed);
    }

    // Reproduce the archived 313739b3 pipeline, including integration
    // before the reaction queue. Never selected in an ordinary duel.
    #[cfg(test)]
    pub(super) fn use_historical_wall(&mut self) {
        assert_eq!(self.rival, Rival::Wall);
        assert!(self.last.is_none());
        self.historical = true;
        self.stance.instant = true;
    }

    #[cfg(test)]
    pub(super) fn follow_remaining(&self) -> f32 {
        self.stance.follow
    }

    fn delay_ms(&self, speed: f32) -> u64 {
        let p = self.rival.tuning();
        ((p.reaction_base + p.reaction_per_speed * speed) * 1000.0).ceil() as u64
    }

    pub fn update(&mut self, sim: &FieldSim, opponent_x: f32, observed_at: u64, now: u64) -> [Vec2; 2] {
        let dt = self.last.map_or(0.0, |last| now.saturating_sub(last) as f32 / 1000.0).min(0.1);
        if self.last == Some(now) { return self.applied; }
        let p = self.rival.tuning();
        let t = sim.tunables();
        if self.last.is_none() {
            // Use the stock width and thumb clamps even before the first
            // queued pose. Only the disposable copy sees this empty field.
            // The real controller still samples the live field once below.
            let empty = FieldSim::new(sim.layout().clone(), t.clone(), sim.owner());
            let neutral = self.controller.clone().update(&empty, 0.0);
            self.applied = Stance::default().pose(self.movement, 0.0, neutral, t, Observation::default());
            self.target = self.applied;
        }
        self.last = Some(now);
        let mut hands = self.controller.update(sim, dt);
        let speed = sim.balls().iter().filter(|b| !b.is_held() && b.vel.y < 0.0)
            .map(|b| b.vel.length()).fold(0.0, f32::max);
        let mut seen = Observation {
            approaching: speed > 0.0,
            holding: sim.band_state() == BandState::Holding,
            outbound: None,
        };
        if self.rival == Rival::Wall {
            seen.outbound = sim.balls().iter()
                .filter(|b| !b.is_held() && b.vel.y > 0.0)
                .max_by(|a, b| a.pos.y.total_cmp(&b.pos.y))
                .map(|b| b.pos.x - t.field_w * 0.5);
            #[cfg(test)]
            if self.historical {
                hands = self.stance.pose(self.movement, dt, hands, t, seen);
            }
        } else {
            hands = self.stance.pose(self.movement, dt, hands, t, seen);
        }
        if self.rival == Rival::Sniper && sim.band_view().state == BandState::Holding {
            // Duel entries rotate 180 degrees. Pick the far side once at
            // catch time, so moving during the charge can defeat the shot.
            let target = *self.aim.get_or_insert(if opponent_x < t.field_w * 0.5 { 0.18 } else { 0.82 });
            let c = (hands[0] + hands[1]) * 0.5;
            let angle = ((target * t.field_w - c.x) / (2.0 * (t.field_h - p.band_y))).atan();
            let half = Vec2::from_angle(-angle) * (hands[1] - hands[0]).length() * 0.5;
            hands = [c - half, c + half];
        } else {
            self.aim = None;
        }
        // This is the last completed field frame. Start the clock when
        // the ball became visible, before the next session update consumes
        // these touches. Charging another frame here costs 33 ms at 30 Hz.
        let due = observed_at.saturating_add(self.delay_ms(speed));
        self.queue.push_back((due, hands, seen));
        while self.queue.front().is_some_and(|(at, ..)| *at <= now) {
            let (_, target, observation) = self.queue.pop_front().unwrap();
            self.target = target;
            self.seen = observation;
        }
        // Integrate Wall once per displayed frame from the last due sample.
        // Draining several observations cannot skip the braking phase.
        #[cfg(test)]
        let integrate = self.rival == Rival::Wall && !self.historical;
        #[cfg(not(test))]
        let integrate = self.rival == Rival::Wall;
        let target = if integrate {
            self.stance.pose(self.movement, dt, self.target, t, self.seen)
        } else {
            self.target
        };
        // Shorter delays after a fast ball can free several frames at once.
        // A thumb can translate with the band and add half of its widening.
        let step = dt * (p.hand_speed + 0.5 * p.fire_rate.max(p.width_rate));
        for (hand, target) in self.applied.iter_mut().zip(target) {
            *hand += (target - *hand).clamp_length_max(step);
        }
        self.applied
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use twang_core::{FieldLayout, Mode, Tunables};

    // A moving start isolates acceleration from the change in queue order.
    // Replay the same already-due thumb requests into a second physics
    // field from the first incoming request. No second controller or draw.
    #[test]
    fn rivals_wall_moving_reversal_replay() {
        use twang_core::FieldEvent;
        fn middle(sim: &FieldSim) -> f32 {
            let b = sim.band_view();
            (b.a.x + b.b.x) * 0.5
        }
        fn step(sim: &mut FieldSim, touches: [Vec2; 2], dt: f32) -> Option<bool> {
            sim.set_touches(&touches);
            sim.step(dt).into_iter().find_map(|e| match e {
                FieldEvent::BandBounce { .. } | FieldEvent::Caught { .. } => Some(true),
                FieldEvent::GoalConceded { .. } => Some(false),
                _ => None,
            })
        }
        for hz in [30u64, 60] {
            for side in [-1.0, 1.0] {
                let t = Tunables::default();
                let mut field = FieldSim::new(FieldLayout::new(Mode::Duel, vec![1]), t.clone(), 0);
                let mut hands = RivalHands::new(Rival::Wall, 1001);
                field.spawn_ball_at(1, Vec2::new(0.5 + side * 0.22, 1.75), Vec2::Y, Some(0));
                let mut replay = None;
                let (mut hit, mut instant_hit) = (None, None);
                let (mut start, mut carry, mut peak_delta) = (0.0, 0.0f32, 0.0f32);
                for frame in 1..=2 * hz {
                    let now = frame * 1000 / hz;
                    let prev = (frame - 1) * 1000 / hz;
                    let dt = (now - prev) as f32 / 1000.0;
                    let prior = hands.stance.clone();
                    let touches = hands.update(&field, 0.5, prev, now);
                    if hands.seen.approaching && replay.is_none() {
                        assert!(prior.lateral_speed * side > 0.39);
                        start = middle(&field);
                        let mut instant = prior;
                        instant.instant = true;
                        replay = Some((field.clone(), instant));
                    }
                    if let Some((other, instant)) = &mut replay {
                        if instant_hit.is_none() {
                            let pose = instant.pose(hands.movement, dt, hands.target, &t, hands.seen);
                            instant_hit = step(other, pose, dt);
                        }
                    }
                    if hit.is_none() { hit = step(&mut field, touches, dt); }
                    if let Some((other, _)) = &replay {
                        if hit.is_none() && instant_hit.is_none() {
                            carry = carry.max((middle(&field) - start) * side);
                            peak_delta = peak_delta.max((middle(&field) - middle(other)) * side);
                        }
                    }
                    if frame == hz / 5 {
                        field.spawn_ball_at(2, Vec2::new(0.5 - side * 0.24, 1.97), -Vec2::Y * 2.0, Some(1));
                    }
                    if hit.is_some() && instant_hit.is_some() { break; }
                }
                eprintln!("Wall moving {hz}Hz side={side} start={start} carry={carry} peak_delta={peak_delta} brake_hit={hit:?} instantaneous_hit={instant_hit:?}");
                assert!(hit.is_some() && instant_hit.is_some());
                assert!(carry > 0.03 && peak_delta > carry);
            }
        }
    }

    // Two real Duel fields with a fixed transit delay. Branch only after
    // the catch, retaining the complete physics, reaction queue and RNG.
    #[test]
    fn rivals_wall_crosscourt_and_centre() {
        use twang_core::{touches_for_ends, BallEntry, Exit, FieldEvent};
        fn transfer(event: FieldEvent) -> Option<BallEntry> {
            if let FieldEvent::BallExited { id, via: Exit::Lane { x, .. }, velocity, power, last_hitter, .. } = event {
                Some(BallEntry::arriving(id, 1.0 - x, velocity, power, last_hitter))
            } else {
                None
            }
        }
        fn centre(sim: &FieldSim) -> f32 {
            let band = sim.band_view();
            (band.a.x + band.b.x) * 0.5
        }
        let t = Tunables::default();
        let mut failures = Vec::new();
        for hz in [30u64, 60] {
            let dt = 1.0 / hz as f32;
            let ms = |frame: u64| frame * 1000 / hz;
            let transit = (t.transit_min_ms as u64 * hz + 999) / 1000;
            for side in [-1.0, 1.0] {
                let mut guard = RivalHands::new(Rival::Wall, 1001);
                let mut home = FieldSim::new(FieldLayout::new(Mode::Duel, vec![1]), t.clone(), 0);
                let mut away = FieldSim::new(FieldLayout::new(Mode::Duel, vec![0]), t.clone(), 1);
                let x = 0.5 + side * 0.17;
                home.spawn_ball_at(7, Vec2::new(x, 0.65), Vec2::Y * 0.9, Some(0));
                let c = Vec2::new(1.0 - x, 0.5);
                let mut pending = None;
                let mut frame = 0;
                while away.band_view().held_ball.is_none() {
                    assert!(frame < 6 * hz, "player missed setup");
                    frame += 1;
                    home.set_touches(&guard.update(&home, c.x, ms(frame - 1), ms(frame)));
                    for entry in home.step(dt).into_iter().filter_map(transfer) {
                        pending = Some((frame + transit, entry));
                    }
                    away.set_touches(&touches_for_ends(c - Vec2::X * 0.08, c + Vec2::X * 0.08, &t));
                    away.step(dt);
                    if pending.as_ref().is_some_and(|(due, _)| *due == frame) {
                        away.spawn_ball(pending.take().unwrap().1);
                    }
                }
                assert!((centre(&home) - 0.5) * side > 0.14);
                let mut flights = Vec::new();
                for (label, hard, gap) in [("soft", false, true), ("hard", true, true), ("middle", true, false)] {
                    let (mut wall, mut player, mut hands) = (home.clone(), away.clone(), guard.clone());
                    let target = if gap { 0.5 - side * 0.24 } else { 0.5 };
                    let angle = ((1.0 - target - c.x) / (2.0 * (t.field_h - c.y))).atan();
                    let axis = Vec2::from_angle(-angle);
                    let (wait, rate) = if hard { (1.15, 2.6) } else { (0.10, 0.45) };
                    let mut shot = None;
                    let mut fired = None;
                    let mut arrival = None;
                    let mut contact = None;
                    let mut travel = 0.0;
                    let mut peak_speed = 0.0f32;
                    for k in 1..=8 * hz {
                        let now = frame + k;
                        let width = (0.16 + rate * (k as f32 * dt - wait).max(0.0)).min(0.42);
                        let half = axis * (width * 0.5);
                        player.set_touches(&touches_for_ends(c - half, c + half, &t));
                        for event in player.step(dt) {
                            match event {
                                FieldEvent::Fired { speed, charge, .. } => fired = Some((now, speed, charge)),
                                other => if let Some(entry) = transfer(other) { shot = Some((now + transit, entry)); },
                            }
                        }
                        let before = centre(&wall);
                        wall.set_touches(&hands.update(&wall, c.x, ms(now - 1), ms(now)));
                        for event in wall.step(dt) {
                            match event {
                                FieldEvent::Caught { .. } | FieldEvent::BandBounce { .. } => contact = Some(true),
                                FieldEvent::GoalConceded { .. } => contact = Some(false),
                                _ => {}
                            }
                        }
                        if arrival.is_some() {
                            let dx = (centre(&wall) - before).abs();
                            travel += dx;
                            peak_speed = peak_speed.max(dx / dt);
                        }
                        if shot.as_ref().is_some_and(|(due, _)| *due == now) {
                            wall.spawn_ball(shot.take().unwrap().1);
                            arrival = Some((now, centre(&wall)));
                        }
                        if let Some(hit) = contact {
                            let (start, speed, charge) = fired.unwrap();
                            let (visible, from) = arrival.unwrap();
                            let flight = ms(now - start);
                            let local = ms(now - visible);
                            let end = centre(&wall);
                            eprintln!("Wall {hz}Hz side={side} {label} speed={speed} charge={charge} flight_ms={flight} visible_ms={local} x={from}->{end} travel={travel} peak={peak_speed} hit={hit}");
                            flights.push((flight, speed, charge));
                            if hit != (!hard || !gap) { failures.push((hz, side, label)); }
                            break;
                        }
                    }
                    assert!(contact.is_some(), "unresolved {label} at {hz}Hz");
                }
                assert!(flights[1].0 < flights[0].0 && flights[1].1 > flights[0].1);
                assert!(flights[1].2 >= 0.75 && flights[0].2 < 0.75);
            }
        }
        assert!(failures.is_empty(), "unexpected contacts {failures:?}");
    }

    #[test]
    fn rivals_wall_follows_visible_return_then_holds_its_lane() {
        for side in [-1.0, 1.0] {
            let mut sim = FieldSim::new(FieldLayout::new(Mode::Duel, vec![1]), Tunables::default(), 0);
            let mut hands = RivalHands::new(Rival::Wall, 13);
            let initial = hands.update(&sim, 0.5, 0, 0);
            sim.spawn_ball_at(7, Vec2::new(0.5 + side * 0.25, 1.5), Vec2::Y, Some(0));
            for ms in (10..=1000).step_by(10) {
                if ms == 110 { sim.remove_ball(7); }
                let pose = hands.update(&sim, 0.5, ms, ms);
                if ms < 210 { assert_eq!(pose, initial); }
                if ms == 1000 {
                    let offset = (pose[0].x + pose[1].x - 1.0) * 0.5;
                    assert!(offset * side > 0.1);
                }
            }
            sim.spawn_ball_at(8, Vec2::new(0.5, 1.7), -Vec2::Y, Some(1));
            hands.update(&sim, 0.5, 1010, 1010);
            assert!(hands.stance.lane.is_some());
            for ms in (1020..=1310).step_by(10) {
                hands.update(&sim, 0.5, ms, ms);
            }
            assert!(hands.stance.lane.is_none());
        }
    }

    #[test]
    fn rivals_sniper_waits_then_opens_gradually_for_a_fast_ball() {
        let mut sim = FieldSim::new(FieldLayout::new(Mode::Duel, vec![1]), Tunables::default(), 0);
        let mut hands = RivalHands::new(Rival::Sniper, 13);
        let initial = hands.update(&sim, 0.5, 0, 0);
        sim.spawn_ball_at(3, Vec2::new(0.5, 1.7), -Vec2::Y * 2.6, Some(1));
        let due = 10 + hands.delay_ms(2.6);
        for ms in (10..=800).step_by(10) {
            let pose = hands.update(&sim, 0.5, ms, ms);
            if ms < due { assert_eq!(pose, initial); }
            if ms >= due && ms < due + 10 {
                let change = pose[1].distance(pose[0]) - initial[1].distance(initial[0]);
                assert!(change > 0.0 && change < 0.02, "opening step {change}");
            }
        }
        assert!(hands.stance.spread.unwrap() > 0.35);
    }

    #[test]
    fn rivals_recover_from_commitment_without_instant_reversals() {
        let dt = 1.0 / 60.0;
        for hz in [30, 60] {
            let step = 1.0 / hz as f32;
            for side in [-1.0, 1.0] {
                let mut wall = Stance::default();
                let guard = Rival::Wall.movement();
                for _ in 0..hz / 3 { wall.track(guard, step, side * 0.24, true, false); }
                let planted = wall.offset * side;
                assert!((wall.lateral_speed * side - 0.40).abs() < 1e-5);
                let mut peak = planted;
                for _ in 0..hz {
                    let before = wall.lateral_speed;
                    let x = wall.track(guard, step, -side * 0.24, true, false);
                    peak = peak.max(x * side);
                    assert!((wall.lateral_speed - before).abs() <= 1.6 * step + 1e-5);
                    assert!(wall.lateral_speed.abs() <= 0.40001);
                }
                assert!(peak > planted + 0.03 && wall.offset * side < 0.0);
            }
        }

        let mut sniper = Stance::default();
        let shot = Rival::Sniper.movement();
        sniper.track(shot, dt, 0.0, false, true);
        let first = sniper.track(shot, dt, 0.2, true, false);
        assert!(first > 0.0);
        for _ in 0..300 { sniper.track(shot, dt, 0.0, false, false); }
        let recovered = sniper.track(shot, dt, 0.2, true, false);
        assert!(recovered > first);
    }

    #[test]
    fn rivals_rusher_carries_a_long_lunge_on_either_side_then_resets() {
        for side in [-1.0, 1.0] {
            let mut stance = Stance::default();
            let motion = Rival::Rusher.movement();
            for _ in 0..30 { stance.track(motion, 1.0 / 60.0, 0.08 * side, true, false); }
            let early = stance.offset * side;
            for _ in 0..60 { stance.track(motion, 1.0 / 60.0, 0.08 * side, true, false); }
            assert!(stance.offset * side > early);
            stance.track(motion, 1.0 / 60.0, 0.0, false, false);
            assert_eq!((stance.direction, stance.chase), (0.0, 0.0));
        }
    }

    #[test]
    fn rivals_neutral_pose_stays_fixed_at_both_frame_rates() {
        for hz in [30_u64, 60] {
            for (who, width) in [(Rival::Wall, 0.48), (Rival::Sniper, 0.20), (Rival::Rusher, 0.34)] {
                let mut sim = FieldSim::new(FieldLayout::new(Mode::Duel, vec![1]), Tunables::default(), 0);
                let mut hands = RivalHands::new(who, 13);
                let initial = hands.update(&sim, 0.5, 0, 0);
                for frame in 1..=hz * 2 {
                    let then = (frame - 1) * 1000 / hz;
                    let now = frame * 1000 / hz;
                    let pose = hands.update(&sim, 0.5, then, now);
                    assert_eq!(pose, initial, "{who:?} at {hz} Hz, frame {frame}");
                    sim.set_touches(&pose);
                    sim.step((now - then) as f32 / 1000.0);
                    assert!((sim.band_view().width - width).abs() < 1e-5);
                }
                eprintln!("{who:?} at {hz} Hz requested {} idle width {}", who.tuning().taut_width, sim.band_view().width);
            }
        }
    }

    #[test]
    fn rivals_first_frame_threat_cannot_change_neutral_pose_or_consume_an_extra_draw() {
        for who in Rival::ALL {
            let mut sim = FieldSim::new(FieldLayout::new(Mode::Duel, vec![1]), Tunables::default(), 0);
            let mut hands = RivalHands::new(who, 13);
            let mut control = hands.controller.clone();
            let stock = control.clone().update(&sim, 0.0);
            let neutral = if who == Rival::Sniper {
                let center = Vec2::new(0.5, who.tuning().band_y);
                twang_core::touches_for_ends(center - Vec2::X * 0.10, center + Vec2::X * 0.10, sim.tunables())
            } else { stock };
            sim.spawn_ball_at(5, Vec2::new(0.85, 1.7), -Vec2::Y * 0.9, None);
            control.update(&sim, 0.0);
            assert_eq!(hands.update(&sim, 0.5, 0, 0), neutral);
            // Compare all state, including the seeded generator and tracking plan.
            assert_eq!(serde_json::to_vec(&hands.controller).unwrap(), serde_json::to_vec(&control).unwrap());
        }
    }

    #[test]
    fn rivals_delay_both_thumbs_at_spawn_and_at_speed() {
        for who in Rival::ALL {
            let t = Tunables::default();
            for speed in [0.1, t.base_ball_speed, 2.6, 4.8] {
                let mut hands = RivalHands::new(who, 13);
                let delay = hands.delay_ms(speed);
                assert!(delay >= 200);
                if speed == t.base_ball_speed { assert!((220..=320).contains(&delay)); }
                let mut sim = FieldSim::new(FieldLayout::new(Mode::Duel, vec![1]), t.clone(), 0);
                let initial = hands.update(&sim, 0.5, 0, 0);
                sim.spawn_ball_at(5, Vec2::new(0.85, 1.7), -Vec2::Y * speed, None);
                for ms in (10..10 + delay).step_by(10) {
                    assert_eq!(hands.update(&sim, 0.5, ms, ms), initial, "{who:?} at {speed}, {ms} ms");
                }
                assert_ne!(hands.update(&sim, 0.5, delay + 20, delay + 20), initial);
            }
        }
    }
}
