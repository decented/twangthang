//! Rivals limits. Real Duels through [`PracticeMatch`], played by the Normal
//! bot alone, then by the same bot doing what the card about that rival says.

use super::*;
use crate::platform::{Insets, Rect, Viewport};
use crate::ui::hud::{mini_map, HudLayout, HUD_H};
use std::collections::{BTreeMap, VecDeque};
use twang_core::{BallId, BandState, FieldEvent, FieldSim};

/// The tactic waits this long for everything it reads off the screen.
const SEE_MS: u64 = 200;
/// Two looks this far apart give the way a ball is going.
const LOOK_MS: u64 = 100;
/// The Normal bot's own hands: how it eases into a tilt, and its fastest thumb
/// (moving with the band while that widens for a shot).
const TILT_EASE: f32 = 12.0;
const THUMB: f32 = 3.4;

/// The open part of the rival's line in the opponent card, as the player sees it:
/// the far field turned round.
#[derive(Clone, Copy, Debug)]
struct Gap {
    from: f32,
    to: f32,
    y: f32,
}

/// What one frame showed.
struct Sight {
    at: u64,
    gap: Option<Gap>,
    ball: Option<Vec2>,
    held: bool,
}

/// Which side of the rival a player sends the ball to.
#[derive(Clone, Copy, PartialEq)]
enum Aim {
    /// Wherever a level band sends it.
    Level,
    /// The wider gap, when there is one.
    Wider,
    /// The far side of it, or either side when it stands in the middle.
    Far,
    /// One side to draw it over. Once it is seen to stand off to a side, the other.
    Draw,
    /// Left and right in turn, without looking.
    Turns,
}

/// Off the middle by this much of the field's width, a rival stands to one side.
const TO_ONE_SIDE: f32 = 0.1;

// Same source, rotation and visible states as the opponent card, in whole
// points. Nothing when the ball's glow hides an end. Two sides within 4 points
// look alike. `side` is the player's own pick for this ball (true for left).
fn card_gap(m: &PracticeMatch, r: Rect, aim: Aim, side: bool) -> Option<Gap> {
    let v = m.field_view(1)?;
    let pixel = |p| (mini_map(r, p) - r.min).round();
    let b = v.band?;
    if !matches!(b.state, BandState::Slack | BandState::Taut | BandState::Holding | BandState::Overcharged) {
        return None;
    }
    let ends = [pixel(*b.points.first()?), pixel(*b.points.last()?)];
    if v.balls.iter().any(|ball| ends.iter().any(|&p| pixel(ball.pos).distance(p) <= 5.0)) {
        return None;
    }
    let w = r.width();
    let (l, right) = (ends[0].x.min(ends[1].x), ends[0].x.max(ends[1].x));
    let lean = l + right - w;
    let left = match aim {
        Aim::Level => return None,
        Aim::Wider if lean.abs() < 4.0 => return None,
        Aim::Far if lean.abs() < 4.0 => side,
        Aim::Draw if lean.abs() < 2.0 * TO_ONE_SIDE * w => side,
        Aim::Turns => side,
        _ => lean > 0.0,
    };
    // "One side" is that half of the field, wherever the rival stands.
    let halves = matches!(aim, Aim::Draw | Aim::Turns);
    let (from, to) = match (left, halves) {
        (true, false) => (0.0, l),
        (false, false) => (right, w),
        (true, true) => (0.0, w * 0.5),
        (false, true) => (w * 0.5, w),
    };
    if to - from < 7.0 { return None; }
    Some(Gap { from: from / w, to: to / w, y: (ends[0].y + ends[1].y) * 0.5 / w })
}

/// What a player does: the bot's own numbers, and where it aims.
#[derive(Clone, Copy)]
struct Plan {
    tuning: BotTuning,
    aim: Aim,
}

fn normal() -> Plan {
    Plan { tuning: Difficulty::Normal.tuning(), aim: Aim::Level }
}

/// The card's words, on top of the Normal bot's hands, eyes and aim.
fn counter(who: Rival) -> Plan {
    let aim = match who {
        // "Aim for the wider gap."
        Rival::Wall => Aim::Wider,
        // "Aim far away from it."
        Rival::Sniper => Aim::Far,
        // "Draw it to one side, then shoot the other way."
        Rival::Rusher => Aim::Draw,
    };
    Plan { aim, ..normal() }
}

/// The Normal bot, playing to a plan.
struct Player {
    bot: BotController,
    plan: Plan,
    rng: Rng,
    spot: f32,
    side: bool,
    angle: f32,
    sights: VecDeque<Sight>,
    last: Option<u64>,
    thumbs: Option<[Vec2; 2]>,
}

impl Player {
    fn new(plan: Plan, seed: u64) -> Self {
        Self {
            bot: BotController::with_tuning(plan.tuning, seed),
            plan,
            rng: Rng::new(seed ^ 0xA1B),
            spot: 0.5,
            side: false,
            angle: 0.0,
            sights: VecDeque::new(),
            last: None,
            thumbs: None,
        }
    }

    // The tilt that sends the ball at the open side, from old looks only.
    fn tilt(&mut self, now: u64, band_y: f32, r: f32) -> Option<f32> {
        let seen = self.sights.iter().rposition(|s| s.at + SEE_MS <= now)?;
        let s = &self.sights[seen];
        let (gap, ball) = (s.gap?, s.ball?);
        // Half the gap to choose from, as the bot picks a spot in a lane: the middle
        // half, or the half by the side wall for "far away".
        let spot = match self.plan.aim == Aim::Far {
            false => self.spot,
            true if gap.from == 0.0 => self.spot - 0.25,
            true => self.spot + 0.25,
        };
        let x = (gap.from + (gap.to - gap.from) * spot).clamp(r, 1.0 - r);
        if s.held {
            return Some((x - ball.x).atan2(4.0 - ball.y - gap.y));
        }
        let before = self.sights.iter().take(seen).rfind(|o| o.at + LOOK_MS <= s.at)?;
        let was = before.ball.filter(|_| !before.held)?;
        let d = ball - was;
        if d.y > -0.01 || ball.y < band_y { return None; }
        // On to the band, folding back at a side.
        let raw = ball.x + d.x * (ball.y - band_y) / -d.y;
        let hit = if raw < r { 2.0 * r - raw } else if raw > 1.0 - r { 2.0 * (1.0 - r) - raw } else { raw };
        let way = (if hit == raw { d.x } else { -d.x }).atan2(-d.y);
        let out = (x - hit).atan2(4.0 - band_y - gap.y);
        Some((out - way) * 0.5)
    }

    fn touches(&mut self, m: &PracticeMatch, card: Rect, vp: &Viewport, now: u64, next: u64) -> Option<[Vec2; 2]> {
        let s = m.me().sim().filter(|_| matches!(m.me().phase(), ClientPhase::Countdown | ClientPhase::Playing))?;
        let dt = self.last.map_or(0.0, |t| (next - t) as f32 / 1000.0);
        self.last = Some(next);
        let t = s.tunables();
        let raw = self.bot.update(s, dt);
        if self.plan.aim == Aim::Level { return Some(raw); }
        let ball = match s.balls() {
            [b] => Some(vp.to_field(vp.to_screen(b.pos).round())),
            _ => None,
        };
        let held = s.band_state() == BandState::Holding;
        // A new spot for each ball that comes into view.
        if ball.is_some() && self.sights.back().is_none_or(|s| s.ball.is_none()) {
            self.spot = self.rng.range(0.25, 0.75);
            self.side = if self.plan.aim == Aim::Turns { !self.side } else { self.rng.next_u64() & 1 == 0 };
        }
        let gap = card_gap(m, card, self.plan.aim, self.side);
        self.sights.push_back(Sight { at: now, gap, ball, held });
        while self.sights.len() > 2 && self.sights[1].at + SEE_MS + 2 * LOOK_MS < now { self.sights.pop_front(); }

        // Keep the bot's width and place. Turn about the middle of the band.
        let axis = (raw[1] - raw[0]).normalize_or_zero();
        let lift = Vec2::Y * t.band_lift;
        let a = raw[0] + axis * raw[0].x.clamp(0.0, t.band_offset) + lift;
        let b = raw[1] - axis * (t.field_w - raw[1].x).clamp(0.0, t.band_offset) + lift;
        let level = (-axis.y).atan2(axis.x);
        let want = self.tilt(now, self.plan.tuning.band_y, t.ball_radius).map_or(level, |w| w.clamp(-0.5, 0.5));
        self.angle += (want - self.angle) * (dt * TILT_EASE).min(1.0);
        let half = Vec2::from_angle(-self.angle) * (a.distance(b) * 0.5);
        let reach = half.y.abs() + self.angle.sin().abs() * t.band_offset;
        let mut c = (a + b) * 0.5;
        c.x = c.x.clamp(t.band_x_min + half.x, t.band_x_max - half.x);
        c.y = c.y.min(t.touch_zone_height() + t.band_lift - reach).max(t.band_lift + reach);
        let mut out = twang_core::touches_for_ends(c - half, c + half, t);
        if let Some(prev) = self.thumbs {
            for (p, q) in out.iter_mut().zip(prev) { *p = q + (*p - q).clamp_length_max(THUMB * dt); }
        }
        self.thumbs = Some(out);
        Some(out)
    }
}

/// Sums over many Duels of one player against one rival.
#[derive(Clone, Copy, Default, Debug)]
struct Tally {
    // On the rival's own line.
    caught: u32,
    reached: u32,
    returned: u32,
    speed: f64,
    // Balls the player sent over and goals from them, by kind: see [`kind_of`].
    sent: [u32; 3],
    goals: [u32; 3],
    serves: [u32; 2],
    serves_lost: [u32; 2],
    lost: u32,
    seconds: f64,
}

impl Tally {
    fn add(&mut self, o: &Tally) {
        self.caught += o.caught;
        self.reached += o.reached;
        self.returned += o.returned;
        self.speed += o.speed;
        for i in 0..3 {
            self.sent[i] += o.sent[i];
            self.goals[i] += o.goals[i];
        }
        for i in 0..2 {
            self.serves[i] += o.serves[i];
            self.serves_lost[i] += o.serves_lost[i];
        }
        self.lost += o.lost;
        self.seconds += o.seconds;
    }

    fn sent(&self) -> u32 { self.sent.iter().sum() }

    fn share(&self) -> f64 { f64::from(self.sent[ASKED]) / f64::from(self.sent().max(1)) }
}

const ASKED: usize = 0;
const WIDER: usize = 1;
const OTHER: usize = 2;

// The ball the card asks for, another ball into the wider gap, or neither. Judged on
// the rival's own field as the ball comes in, by the ball and band that are drawn there.
fn kind_of(who: Rival, sim: &FieldSim, pos: Vec2, vel: Vec2) -> usize {
    let t = sim.tunables();
    let b = sim.band_view();
    let y = (b.a.y + b.b.y) * 0.5;
    // Folded back at the sides, as it will be.
    let r = t.ball_radius;
    let span = t.field_w - 2.0 * r;
    let m = (pos.x - r + vel.x * (pos.y - y) / -vel.y).rem_euclid(2.0 * span);
    let x = r + m.min(2.0 * span - m);
    let (left, right) = (b.a.x - r, b.b.x + r);
    let lean = (b.a.x + b.b.x - t.field_w) * 0.5;
    let wider = if lean > 0.0 { x < left } else { x > right };
    let asked = match who {
        Rival::Wall => wider,
        Rival::Sniper => !(left..=right).contains(&x),
        Rival::Rusher => wider && lean.abs() >= TO_ONE_SIDE,
    };
    if asked { ASKED } else if wider { WIDER } else { OTHER }
}

fn duel(who: Rival, seed: u64, hz: u64, plan: Plan) -> (bool, Tally) {
    let (w, h) = if hz == 30 { (320.0, 480.0) } else { (390.0, 844.0) };
    let vp = Viewport::new(Vec2::new(w, h), 1.0, Insets::ZERO, HUD_H);
    let card = HudLayout::mini_field(HudLayout::new(&vp, 1).cards[0]);
    let mut m = PracticeMatch::rival(who, "Me", 2u8.into(), seed);
    let mut player = Player::new(plan, seed ^ 0xA070);
    m.start();
    let mut n = Tally::default();
    // What each ball in play on the rival's field is: a serve, or a kind of shot.
    let mut kinds: BTreeMap<BallId, Option<usize>> = BTreeMap::new();
    let mut served: [Vec<BallId>; 2] = Default::default();
    let begun = m.now();
    let mut frame = 0u64;
    while !m.finished() && m.now() < 600_000 {
        frame += 1;
        let ms = frame * 1000 / hz - (frame - 1) * 1000 / hz;
        let now = m.now();
        if let Some(touches) = player.touches(&m, card, &vp, now, now + ms) { m.set_touches(&touches); }
        m.rival_events.clear();
        let mine = m.step_ms(ms);
        let theirs = std::mem::take(&mut m.rival_events);
        for (i, (events, sim)) in [(&mine, m.me.sim()), (&theirs, m.bots[0].session.sim())].into_iter().enumerate() {
            let Some(sim) = sim else { continue };
            for e in events {
                match e {
                    SessionEvent::BallArrived { ball } => {
                        let Some(b) = sim.ball(*ball) else { continue };
                        served[i].retain(|id| id != ball);
                        if b.last_hitter.is_none() {
                            n.serves[i] += 1;
                            served[i].push(*ball);
                        }
                        if i == 1 {
                            let kind = (b.last_hitter == Some(0)).then(|| kind_of(who, sim, b.pos, b.vel));
                            if let Some(k) = kind { n.sent[k] += 1; }
                            kinds.insert(*ball, kind);
                        }
                    }
                    SessionEvent::Field(FieldEvent::Caught { .. }) if i == 1 => {
                        n.caught += 1;
                        n.reached += 1;
                    }
                    SessionEvent::Field(FieldEvent::BandBounce { speed, .. }) if i == 1 => {
                        n.reached += 1;
                        n.returned += 1;
                        n.speed += f64::from(*speed);
                    }
                    SessionEvent::Field(FieldEvent::Fired { speed, .. }) if i == 1 => {
                        n.returned += 1;
                        n.speed += f64::from(*speed);
                    }
                    SessionEvent::Field(FieldEvent::BallExited { id, .. }) => served[i].retain(|s| s != id),
                    SessionEvent::Field(FieldEvent::GoalConceded { id, .. }) => {
                        n.serves_lost[i] += u32::from(served[i].contains(id));
                        if i == 0 {
                            n.lost += 1;
                        } else if let Some(Some(k)) = kinds.remove(id) {
                            n.goals[k] += 1;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    assert!(m.finished(), "{who:?} seed {seed} at {hz} Hz hit the ten minute bound");
    n.seconds = (m.now() - begun) as f64 / 1000.0;
    let winner = m.me().results().unwrap().winner.expect("decisive duel");
    (winner == m.my_slot(), n)
}

/// Duels in order of seed: whether the player won, and the counts.
type Games = Vec<(bool, Tally)>;

fn games(who: Rival, hz: u64, first: u64, count: u64, plan: Plan) -> Games {
    const THREADS: u64 = 6;
    let parts: Vec<Games> = std::thread::scope(|scope| {
        let parts: Vec<_> = (0..THREADS).map(|k| scope.spawn(move || {
            (first..first + count).skip(k as usize).step_by(THREADS as usize).map(|seed| duel(who, seed, hz, plan)).collect()
        })).collect();
        parts.into_iter().map(|p| p.join().expect("duel thread")).collect()
    });
    (0..count as usize).map(|i| parts[i % THREADS as usize][i / THREADS as usize]).collect()
}

fn total(g: &[(bool, Tally)]) -> Tally {
    let mut sum = Tally::default();
    for (_, t) in g { sum.add(t); }
    sum
}

fn wins(g: &Games) -> f64 { g.iter().filter(|g| g.0).count() as f64 / g.len() as f64 }

/// What changed from one player to the other on each seed.
fn gains(from: &Games, to: &Games) -> Vec<f64> {
    from.iter().zip(to).map(|(a, b)| f64::from(u8::from(b.0)) - f64::from(u8::from(a.0))).collect()
}

/// A mean and half of its 95% range.
fn mean(v: &[f64]) -> (f64, f64) {
    let n = v.len() as f64;
    let m = v.iter().sum::<f64>() / n;
    let var = v.iter().map(|x| (x - m).powi(2)).sum::<f64>() / (n - 1.0);
    (m, 1.96 * (var / n).sqrt())
}

fn per(a: u32, b: u32) -> f64 { f64::from(a) / f64::from(b.max(1)) }

fn describe(name: &str, g: &Games) {
    let t = total(g);
    let kinds = ["as asked", "wider gap", "other"].into_iter().enumerate()
        .map(|(i, k)| format!("{k} {} let in {:.3}", t.sent[i], per(t.goals[i], t.sent[i]))).collect::<Vec<_>>().join(", ");
    eprintln!("    {name}: won {:.3}, catches {:.3} speed {:.3}, sent: {kinds}; serves lost rival {:.3} player {:.3}, returns let in {:.3} of {}, mean {:.0} s",
        wins(g), per(t.caught, t.reached), t.speed / f64::from(t.returned),
        per(t.serves_lost[1], t.serves[1]), per(t.serves_lost[0], t.serves[0]),
        per(t.lost - t.serves_lost[0], t.reached), t.reached, t.seconds / g.len() as f64);
}

/// R1 to R4 for some rivals at both frame rates. The limits are fixed.
fn measure(rivals: &[Rival], first: u64, count: u64) -> bool {
    let n = count as f64;
    let mut passed = true;
    for hz in [30, 60] {
        let wall = games(Rival::Wall, hz, first, count, normal());
        // R2 takes the first 200 Duels against the Normal bot.
        let pace_of = |g: &Games| { let t = total(&g[..g.len().min(200)]); (per(t.caught, t.reached), t.speed / f64::from(t.returned)) };
        for &who in rivals {
            passed &= reactions(who, hz);
            let plain = if who == Rival::Wall { wall.clone() } else { games(who, hz, first, count, normal()) };
            let told = games(who, hz, first, count, counter(who));
            let (catches, speed) = pace_of(&plain);
            let pace = speed / pace_of(&wall).1;
            let r2 = if who == Rival::Sniper { catches >= 0.5 } else { catches <= 0.15 }
                && (who != Rival::Rusher || pace >= 1.25);
            let (gain, margin) = mean(&gains(&plain, &told));
            // The advice must also show in the balls it sends.
            let followed = total(&told).share() > total(&plain).share();
            let r3 = gain >= 0.15 && gain - margin > 0.05 && followed;
            let rate = 1.0 - wins(&plain);
            let spread = 1.96 * (rate * (1.0 - rate) / n).sqrt();
            let r4 = (0.45..=0.75).contains(&rate);
            eprintln!("{who:?} {hz} Hz seeds {first}..={} | R2 {r2} catches {catches:.3} speed {speed:.3} = {pace:.2} x Wall | R3 {r3} player {:.3} -> {:.3} gain {gain:+.3} [{:+.3}, {:+.3}] | R4 {r4} rival wins {rate:.3} [{:.3}, {:.3}]",
                first + count - 1, wins(&plain), wins(&told), gain - margin, gain + margin, rate - spread, rate + spread);
            describe("Normal", &plain);
            describe("told", &told);
            passed &= r2 && r3 && r4;
            if who != Rival::Rusher { continue; }

            // The same play must gain clearly more here than against Wall: the 95%
            // range of the difference, seed by seed, stays above nothing.
            let on_wall = gains(&wall, &games(Rival::Wall, hz, first, count, counter(who)));
            let more: Vec<f64> = gains(&plain, &told).iter().zip(&on_wall).map(|(r, w)| r - w).collect();
            let ((w, wm), (d, dm)) = (mean(&on_wall), mean(&more));
            passed &= d - dm > 0.0;
            eprintln!("    same advice against Wall: gain {w:+.3} [{:+.3}, {:+.3}], so {d:+.3} [{:+.3}, {:+.3}] more against Rusher", w - wm, w + wm, d - dm, d + dm);
            // A ball into the wider gap isn't enough until Rusher is drawn.
            let t = total(&told);
            passed &= per(t.goals[WIDER], t.sent[WIDER]) < 0.5 * per(t.goals[ASKED], t.sent[ASKED]);
            let never = Plan { tuning: BotTuning { catch_chance: 0.0, ..normal().tuning }, ..normal() };
            for (name, plan) in [("wider gap only", Plan { aim: Aim::Wider, ..normal() }), ("never catching", never), ("taking turns", Plan { aim: Aim::Turns, ..normal() })] {
                let g = games(who, hz, first, count, plan);
                let (gain, margin) = mean(&gains(&plain, &g));
                describe(&format!("{name}, gain {gain:+.3} [{:+.3}, {:+.3}]", gain - margin, gain + margin), &g);
            }
        }
    }
    passed
}

#[test]
#[ignore = "development seeds only"]
fn rivals_development_limits() {
    assert!(measure(&[Rival::Wall, Rival::Sniper], 40_001, 2_000), "one or more Rivals limits missed");
}

#[test]
#[ignore = "development seeds only"]
fn rivals_rusher_development_limits() {
    assert!(measure(&[Rival::Rusher], 40_001, 2_000), "one or more Rivals limits missed");
}

#[test]
#[ignore = "the one confirmation, after freezing: seeds 801 to 1,200"]
fn rivals_frozen_confirmation() {
    assert!(measure(&[Rival::Rusher], 801, 400), "one or more Rivals limits missed");
}

// Same host, transports, session order and physics as a playable Rival
// Duel. Serve directly to the computer so the opening speed is known.
fn served(who: Rival, seed: u64, speed: f32) -> PracticeMatch {
    let t = Tunables { respawn_speed: speed, ..Tunables::default() };
    let mut m = PracticeMatch::build(1, 0.5, "Me", 2u8.into(), seed, t, None, Some(who), 1);
    m.start();
    assert!(m.started());
    m
}

// Milliseconds from the frame that first shows a ball at this speed to the
// first frame in which the rival's line has moved.
fn first_motion(who: Rival, hz: u64, speed: f32) -> u64 {
    let mut m = served(who, 17, speed);
    let mut visible = None;
    for _ in 0..8 * hz {
        m.advance(1.0 / hz as f32);
        let Some(sim) = m.bots[0].session.sim() else { continue };
        let band = sim.band_view();
        if let Some((then, a, b, width)) = visible {
            if band.a.distance(a) > 1e-5 || band.b.distance(b) > 1e-5 || band.width < width - 1e-5 {
                return m.now() - then;
            }
        } else if let Some(ball) = sim.balls().first() {
            assert!((ball.vel.length() - speed).abs() < 0.001);
            assert!(band.width > 0.0);
            visible = Some((m.now(), band.a, band.b, band.width));
        }
    }
    panic!("no visible {who:?} response at {speed}, {hz} Hz")
}

/// R1: never under 200 ms, and 220 to 320 ms at the starting speed.
fn reactions(who: Rival, hz: u64) -> bool {
    let t = Tunables::default();
    let ms = [t.respawn_speed, t.base_ball_speed, t.max_ball_speed].map(|v| first_motion(who, hz, v));
    let r1 = ms.iter().all(|&n| n >= 200) && ms[..2].iter().all(|n| (220..=320).contains(n));
    eprintln!("{who:?} {hz} Hz | R1 {r1} first move after {ms:?} ms at speeds {}, {} and {}", t.respawn_speed, t.base_ball_speed, t.max_ball_speed);
    r1
}

#[test]
fn rivals_visible_spawn_to_first_motion_in_practice() {
    for hz in [30, 60] {
        for who in Rival::ALL { assert!(reactions(who, hz)); }
    }
}

// Keep the player's band on one side. Measure where the first charged
// shot actually crosses the receiving field, after the mirrored transfer.
fn sniper_landing(seed: u64, hz: usize, x: f32) -> Option<f32> {
    let mut m = served(Rival::Sniper, seed, Tunables::default().respawn_speed);
    let mut caught = false;
    let mut first = None;
    for _ in 0..10 * hz {
        m.set_touches(&[Vec2::new(x - 0.20, 0.25), Vec2::new(x + 0.20, 0.25)]);
        m.advance(1.0 / hz as f32);
        if let Some(sim) = m.bots[0].session.sim() {
            if let Some(b) = sim.balls().first() {
                if *first.get_or_insert(b.id) != b.id {
                    assert!(!caught, "lost the first caught ball at seed {seed}");
                    return None;
                }
                caught |= b.is_held();
            }
        }
        if let Some(sim) = m.me().sim() {
            if let Some(b) = sim.balls().first() {
                if !caught { return None; }
                assert_eq!(first, Some(b.id), "unexpected replacement at seed {seed}");
                assert_eq!(b.last_hitter, Some(1));
                assert!(b.power);
                if b.pos.y <= 0.55 { return Some(b.pos.x); }
            }
        }
    }
    assert!(!caught, "caught ball failed to reach player, seed {seed} at {hz} Hz");
    None
}

#[test]
fn rivals_sniper_targets_the_mirrored_gap_in_practice() {
    for hz in [30, 60] {
        let mut pairs = 0;
        for seed in 1..=12 {
            let left = sniper_landing(seed, hz, 0.25);
            let right = sniper_landing(seed, hz, 0.75);
            assert_eq!(left.is_some(), right.is_some(), "asymmetric catch at seed {seed}");
            if let (Some(l), Some(r)) = (left, right) {
                eprintln!("Sniper {hz} Hz seed {seed} player left -> {l:.3}, player right -> {r:.3}");
                assert!(l > 0.5 && r < 0.5, "gap missed at {hz} Hz seed {seed}: {l}, {r}");
                pairs += 1;
            }
        }
        assert!(pairs > 0, "no mirrored catches at {hz} Hz");
    }
}

