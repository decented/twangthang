//! Practice mode: a real `HostAuthority` and one `ClientSession` per player,
//! connected over the in-process loopback, on a virtual clock the app owns.
//! The local player is slot 0 (the host's own player); the others are
//! `BotPlayer`s. With `autopilot`, a bot also drives the local band.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use super::rivals::{Rival, RivalHands};
use crate::util::Rng;
use twang_core::{BotController, BotTuning, Difficulty, Slot, Tunables, Vec2};
use twang_session::{
    ClientPhase, ClientSession, HostAuthority, HostConfig, HostPhase, LoopClock, LoopbackConfig, LoopbackHub, SessionEvent, Style,
};

/// Duel (1 bot) or Party (3 bots).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PracticeKind {
    Duel,
    Party,
}

impl PracticeKind {
    pub fn bots(self) -> usize {
        match self {
            PracticeKind::Duel => 1,
            PracticeKind::Party => 3,
        }
    }
}

/// Bot names (short enough for the HUD cards).
pub const BOT_NAMES: [&str; 7] = ["Nova", "Quark", "Pulsar", "Vega", "Orion", "Lyra", "Comet"];

/// Custom quick-match choices. A zero frequency disables that item; 1..=100
/// runs from rare to frequent. Difficulty is selected separately.
#[derive(Clone, Debug)]
pub struct CustomMatch {
    pub bots: u8,
    pub wells: u8,
    pub holes: u8,
    pub bumpers: u8,
}

impl Default for CustomMatch {
    fn default() -> Self {
        Self { bots: 3, wells: 50, holes: 50, bumpers: 50 }
    }
}

impl CustomMatch {
    pub fn tunables(&self, base: &Tunables) -> Tunables {
        let mut t = base.clone();
        // Stay within the session's accepted tunable range, using the same
        // seeded well/hole schedules as regular matches.
        let scale = |f: u8| 4.0_f32.powf(1.0 - 2.0 * f.clamp(1, 100) as f32 / 100.0);
        let defaults = Tunables::default();
        if self.wells == 0 {
            t.wells_per_window_min = 0;
            t.wells_per_window_max = 0;
        } else {
            t.wells_per_window_min = defaults.wells_per_window_min;
            t.wells_per_window_max = defaults.wells_per_window_max;
            t.well_first = defaults.well_first * scale(self.wells);
            t.well_gap_min = defaults.well_gap_min * scale(self.wells);
            t.well_gap_max = defaults.well_gap_max * scale(self.wells);
        }
        t.hole_life = if self.holes == 0 { 0.0 } else if base.hole_life > 0.0 { base.hole_life } else { defaults.hole_life.max(2.0 * base.hole_fade + 0.25) };
        t.hole_first = defaults.hole_first * scale(self.holes);
        t.hole_gap_min = defaults.hole_gap_min * scale(self.holes);
        t.hole_gap_max = defaults.hole_gap_max * scale(self.holes);
        t
    }
}

/// Seconds each of a custom match's random rocks is there.
const RANDOM_ROCK_SECS: f64 = 6.0;

#[derive(Clone, Copy)]
struct RandomBumpers {
    seed: u64,
    frequency: u8,
}

impl RandomBumpers {
    fn at(&self, time: f64, t: &Tunables) -> Vec<twang_core::StaticBumper> {
        let gap = 40.0 - 37.0 * self.frequency.clamp(1, 100) as f64 / 100.0;
        if time < gap {
            return Vec::new();
        }
        let cycle = gap + RANDOM_ROCK_SECS;
        let window = ((time - gap) / cycle).floor() as u64;
        if (time - gap) % cycle >= RANDOM_ROCK_SECS {
            return Vec::new();
        }
        let mut rng = Rng::new(self.seed ^ window.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        vec![twang_core::StaticBumper::still(Vec2::new(rng.range(0.2, 0.8) * t.field_w, rng.range(0.4, 0.75) * t.field_h), t.bumper_radius)]
    }

    fn update(&self, session: &mut ClientSession) {
        let Some(sim) = session.sim() else { return };
        let schedule = Self { seed: self.seed ^ session.start_info().map_or(0, |info| info.seed), ..*self };
        let bumpers = if *session.phase() == ClientPhase::Playing { schedule.at(sim.time(), sim.tunables()) } else { Vec::new() };
        if sim.extras().bumpers != bumpers {
            let mut extras = sim.extras().clone();
            extras.bumpers = bumpers;
            session.set_field_extras(extras);
        }
    }
}

/// A bot player on the continuous skill curve. The same job as
/// `twang_session::BotPlayer` (which only knows the three [`Difficulty`] presets),
/// plus [`SkillBot::set_skill`] so Endless can raise it mid-match.
pub struct SkillBot {
    bot: BotController,
    skill: f32,
    seed: u64,
    retunes: u64,
    rng: Rng,
    last: Option<u64>,
    next_bumper_try: u64,
}

impl SkillBot {
    pub fn new(skill: f32, seed: u64) -> SkillBot {
        SkillBot {
            bot: BotController::with_tuning(BotTuning::at_skill(skill), seed),
            skill,
            seed,
            retunes: 0,
            rng: Rng::new(seed ^ 0x6057),
            last: None,
            next_bumper_try: 0,
        }
    }

    pub fn skill(&self) -> f32 {
        self.skill
    }

    /// Switch to another skill now (the controller starts over: it forgets the
    /// ball it was tracking, which costs one reaction time).
    pub fn set_skill(&mut self, skill: f32) {
        if (skill - self.skill).abs() < 1e-6 {
            return;
        }
        self.skill = skill;
        self.retunes += 1;
        self.bot = BotController::with_tuning(BotTuning::at_skill(skill), self.seed.wrapping_add(self.retunes * 0x9E37));
    }

    // Only a real skill change replaces the controller. A no-op must
    // preserve even delayed observations and the current RNG position.
    fn set_match_skill(&mut self, skill: f32, field: Option<&twang_core::FieldSim>) {
        let before = self.retunes;
        self.set_skill(skill);
        if self.retunes != before {
            if let Some(sim) = field {
                self.bot.resume_live_band(sim);
            }
        }
    }

    /// Call before `session.update(now)` each frame. As a ghost, it drops a bumper
    /// on a random living field whenever it may.
    pub fn drive(&mut self, session: &mut ClientSession, now: u64) {
        let dt = self.last.map(|t| now.saturating_sub(t) as f32 / 1000.0).unwrap_or(0.0).min(0.1);
        self.last = Some(now);
        if !matches!(session.phase(), ClientPhase::Countdown | ClientPhase::Playing) {
            return;
        }
        if session.is_ghost() {
            if session.ghost_target().is_none() {
                session.cycle_ghost_target();
            }
            if now >= self.next_bumper_try && session.rock_hold(now).is_none() {
                self.next_bumper_try = now + 500;
                for _ in 0..(self.rng.next_u64() % 3) {
                    session.cycle_ghost_target();
                }
                let pos = Vec2::new(self.rng.range(0.15, 0.85), self.rng.range(0.9, 1.7));
                session.place_bumper(pos, now);
            }
            return;
        }
        if let Some(sim) = session.sim() {
            let hands = self.bot.update(sim, dt);
            session.set_touches(&hands);
        }
    }
}

struct Bot {
    session: ClientSession,
    player: SkillBot,
}

pub struct PracticeMatch {
    kind: PracticeKind,
    skill: f32,
    clock: Arc<AtomicU64>,
    /// Sub-millisecond remainder of the virtual clock.
    frac_ms: f64,
    _hub: LoopbackHub,
    host: HostAuthority,
    me: ClientSession,
    bots: Vec<Bot>,
    autopilot: Option<SkillBot>,
    rival: Option<RivalHands>,
    #[cfg(test)]
    rival_events: Vec<SessionEvent>,
    started: bool,
    /// Sim seconds fed to the local session (vs `FieldSim::time`, which only
    /// advances in whole 1/120 s steps): the render extrapolation lead.
    fed: f64,
    random_bumpers: Option<RandomBumpers>,
}

impl PracticeMatch {
    pub fn custom(config: &CustomMatch, difficulty: Difficulty, name: &str, style: impl Into<Style>, seed: u64, tunables: Tunables) -> Self {
        let mut m = Self::with_bots(config.bots.clamp(1, 7) as usize, difficulty.skill(), name, style, seed, config.tunables(&tunables));
        if config.bumpers > 0 {
            m.random_bumpers = Some(RandomBumpers { seed: seed ^ 0xB00B_1E55, frequency: config.bumpers });
        }
        m
    }

    /// Build the room and connect everyone (runs a little virtual time).
    pub fn new(kind: PracticeKind, difficulty: Difficulty, name: &str, style: impl Into<Style>, seed: u64) -> PracticeMatch {
        Self::with_tunables(kind, difficulty, name, style, seed, Tunables::default())
    }

    /// As [`PracticeMatch::new`] with custom tunables (the developer panel).
    pub fn with_tunables(kind: PracticeKind, difficulty: Difficulty, name: &str, style: impl Into<Style>, seed: u64, tunables: Tunables) -> PracticeMatch {
        Self::with_bots(kind.bots(), difficulty.skill(), name, style, seed, tunables)
    }

    /// `bots` bots at skill `skill` (see `BotTuning::at_skill`): one is a Duel, more
    /// is a Party. Solo Climb and Endless use this; `tunables.lives` is everyone's lives.
    pub fn with_bots(bots: usize, skill: f32, name: &str, style: impl Into<Style>, seed: u64, tunables: Tunables) -> PracticeMatch {
        Self::with_balls(bots, skill, name, style, seed, tunables, None)
    }

    /// As [`PracticeMatch::with_bots`] with the host's ball count
    /// ([`HostConfig::initial_balls`]; `None` = `ceil(alive / 2)`).
    #[allow(clippy::too_many_arguments)]
    pub fn with_balls(bots: usize, skill: f32, name: &str, style: impl Into<Style>, seed: u64, tunables: Tunables, initial_balls: Option<u8>) -> PracticeMatch {
        Self::build(bots, skill, name, style.into(), seed, tunables, initial_balls, None, 0)
    }

    pub fn rival(who: Rival, name: &str, style: Style, seed: u64) -> Self {
        Self::build(1, 0.5, name, style, seed, Tunables::default(), None, Some(who), 0)
    }

    #[allow(clippy::too_many_arguments)]
    fn build(bots: usize, skill: f32, name: &str, style: Style, seed: u64, tunables: Tunables,
             initial_balls: Option<u8>, rival: Option<Rival>, first_ball_to: Slot) -> Self {
        let bots = bots.clamp(1, 7);
        let kind = if bots == 1 { PracticeKind::Duel } else { PracticeKind::Party };
        let (clock, t) = LoopClock::manual();
        let hub = LoopbackHub::new(clock, seed);
        let host = HostAuthority::new(
            Box::new(hub.host()),
            // Both public constructors serve slot 0 first: no match starts with a
            // bot's serve and is won without a touch.
            HostConfig { room_name: "Practice".into(), seed: Some(seed), tunables, initial_balls, first_ball_to: Some(first_ball_to), ..HostConfig::default() },
        );
        let mut me = ClientSession::new(Box::new(hub.connect(LoopbackConfig::PERFECT)), name, style);
        // Solo practice keeps the canonical by-slot lanes (the shuffled order is for multiplayer).
        me.set_seeded_order(false);
        let mut m = PracticeMatch {
            kind,
            skill,
            clock: t,
            frac_ms: 0.0,
            _hub: hub,
            host,
            me,
            bots: Vec::new(),
            autopilot: None,
            #[cfg(test)]
            rival_events: Vec::new(),
            rival: rival.map(|r| RivalHands::new(r, seed.wrapping_add(97))),
            started: false,
            fed: 0.0,
            random_bumpers: None,
        };
        m.settle(|m| m.me.my_slot().is_some());
        // Bots ask for palette colours after the one nearest the player's (the host moves any that are too close).
        let color = style.nearest_palette();
        for i in 0..bots {
            let link = m._hub.connect(LoopbackConfig { latency_ms: 12, jitter_ms: 4, lossy_loss: 0.0 });
            let c = (color + 1 + i as u8 * if bots == 1 { 1 } else { 2 }) % 8;
            let name = rival.map(Rival::name).unwrap_or(BOT_NAMES[(seed as usize + i * 3) % BOT_NAMES.len()]);
            let mut session = ClientSession::new(Box::new(link), name, c);
            session.set_seeded_order(false);
            let player = SkillBot::new(skill, seed.wrapping_add(97 * (i as u64 + 1)));
            m.bots.push(Bot { session, player });
            m.settle(|m| m.bots[i].session.my_slot().is_some());
        }
        m
    }

    /// Give the local player's field a handicap (tenths, 5..=15). Call
    /// before [`start`](Self::start): the host fixes it at the start, and the bots
    /// stay at 1.0.
    pub fn set_my_handicap(&mut self, tenths: u8) {
        self.me.set_handicap(tenths);
        let want = self.me.handicap();
        let me = self.my_slot();
        self.settle(|m| m.host.lobby().players.iter().any(|p| p.slot == me && p.handicap == want));
    }

    /// Run virtual time in 10 ms steps until `done` (max 5 s).
    fn settle(&mut self, done: impl Fn(&PracticeMatch) -> bool) {
        for _ in 0..500 {
            if done(self) {
                return;
            }
            self.step_ms(10);
        }
        log::warn!("practice: a player did not join in time");
    }

    /// Start the match (3 s countdown).
    pub fn start(&mut self) {
        let now = self.now();
        match self.host.start(now) {
            Ok(()) => self.started = true,
            Err(e) => log::warn!("practice start failed: {e}"),
        }
    }

    /// Give every field in this practice (mine and the bots') a level's fixtures:
    /// static bumpers, target rings, fixed wells. Call before [`start`](Self::start).
    pub fn set_field_extras(&mut self, extras: &twang_core::FieldExtras) {
        self.me.set_field_extras(extras.clone());
        for b in &mut self.bots {
            b.session.set_field_extras(extras.clone());
        }
    }

    /// Live tunables (the developer sliders): every field in this practice —
    /// the player's and the bots' — and the host's checks switch at once; a
    /// rematch starts with them too.
    pub fn set_tunables(&mut self, t: Tunables) -> Result<(), String> {
        self.host.set_tunables(t.clone())?;
        self.me.set_tunables(t.clone())?;
        for b in &mut self.bots {
            b.session.set_tunables(t.clone())?;
        }
        Ok(())
    }

    /// The tunables the player's field runs (the host's before the start).
    pub fn tunables(&self) -> Option<&Tunables> {
        self.me.sim().map(|s| s.tunables())
    }

    pub fn kind(&self) -> PracticeKind {
        self.kind
    }

    /// The bots' skill now.
    pub fn skill(&self) -> f32 {
        self.skill
    }

    /// Change every bot's skill from now on (Endless raises it as you score).
    pub fn set_bot_skill(&mut self, skill: f32) {
        self.skill = skill;
        for b in &mut self.bots {
            let field = match b.session.phase() {
                ClientPhase::Playing if !b.session.is_ghost() => b.session.sim(),
                _ => None,
            };
            b.player.set_match_skill(skill, field);
        }
    }

    /// Number of bots in the room.
    pub fn bot_count(&self) -> usize {
        self.bots.len()
    }

    /// Let a bot drive the local band (screenshots, demo).
    pub fn set_autopilot(&mut self, on: bool) {
        self.autopilot = if on { Some(SkillBot::new(self.skill, 0xA070)) } else { None };
    }

    /// As [`PracticeMatch::set_autopilot`], at a given skill (the bots' skill can
    /// differ: Endless demos and tests want a player who scores).
    pub fn set_autopilot_skill(&mut self, skill: f32) {
        self.autopilot = Some(SkillBot::new(skill, 0xA070));
    }

    pub fn autopilot(&self) -> bool {
        self.autopilot.is_some()
    }

    /// Virtual time, ms.
    pub fn now(&self) -> u64 {
        self.clock.load(Ordering::Relaxed)
    }

    /// The local player's raw thumb points (field coordinates).
    pub fn set_touches(&mut self, touches: &[Vec2]) {
        if self.autopilot.is_none() {
            self.me.set_touches(touches);
        }
    }

    pub fn me(&self) -> &ClientSession {
        &self.me
    }

    pub fn me_mut(&mut self) -> &mut ClientSession {
        &mut self.me
    }

    /// Practice owns every field, including fixtures absent from network snapshots.
    pub fn field_view(&self, slot: Slot) -> Option<super::FieldView> {
        let session = if slot == self.my_slot() { &self.me } else { &self.bots.iter().find(|b| b.session.my_slot() == Some(slot))?.session };
        Some(super::FieldView::from_sim(session.sim()?, 0.0, session.incoming(self.now())))
    }

    pub fn host(&self) -> &HostAuthority {
        &self.host
    }

    pub fn my_slot(&self) -> Slot {
        self.me.my_slot().unwrap_or(0)
    }

    /// Advance the virtual clock by `dt` seconds (fractional ms carried).
    /// Returns the local player's events.
    pub fn advance(&mut self, dt: f32) -> Vec<SessionEvent> {
        self.frac_ms += (dt.max(0.0) as f64) * 1000.0;
        let whole = self.frac_ms.floor();
        self.frac_ms -= whole;
        self.step_ms(whole as u64)
    }

    fn step_ms(&mut self, ms: u64) -> Vec<SessionEvent> {
        let observed_at = self.now();
        let now = observed_at + ms;
        self.clock.store(now, Ordering::Relaxed);
        self.host.update(now);
        for b in &mut self.bots {
            if let Some(schedule) = self.random_bumpers {
                schedule.update(&mut b.session);
            }
            // The bots are always ready for a rematch: the player's own Ready starts the 3-2-1.
            if *b.session.phase() == ClientPhase::Results && !b.session.is_ready() {
                b.session.set_ready(true);
            }
            if let Some(hands) = &mut self.rival {
                if matches!(b.session.phase(), ClientPhase::Countdown | ClientPhase::Playing) {
                    if let Some(sim) = b.session.sim() {
                        let x = self.me.sim().map_or(0.5, |s| {
                            let band = s.band_view();
                            (band.a.x + band.b.x) * 0.5
                        });
                        let touches = hands.update(sim, x, observed_at, now);
                        b.session.set_touches(&touches);
                    }
                }
            } else {
                b.player.drive(&mut b.session, now);
            }
            let _events = b.session.update(now);
            #[cfg(test)]
            if self.rival.is_some() { self.rival_events.extend(_events); }
        }
        if let Some(schedule) = self.random_bumpers {
            schedule.update(&mut self.me);
        }
        if let Some(ap) = self.autopilot.as_mut() {
            ap.drive(&mut self.me, now);
        }
        let evs = self.me.update(now);
        // Every field has stepped before handoff, so player and bot receive
        // exactly the same warning window independent of update order.
        let mut exits = self.me.practice_exits();
        for bot in &mut self.bots { exits.extend(bot.session.practice_exits()); }
        for e in exits {
            if self.me.my_slot() == Some(e.to) {
                self.me.practice_arrival(e);
            } else if let Some(bot) = self.bots.iter_mut().find(|b| b.session.my_slot() == Some(e.to)) {
                bot.session.practice_arrival(e);
            }
        }
        if let Some(sim) = self.me.sim() {
            self.fed += (ms as f64 / 1000.0).min(0.1);
            let st = sim.time();
            let step = sim.tunables().sim_step as f64;
            if self.fed < st || self.fed - st > step + 1e-6 {
                self.fed = st;
            }
        }
        evs
    }

    /// Seconds the local sim is behind real time (0 .. one fixed step):
    /// the renderer extrapolates balls by this much (fixed-step sim,
    /// smooth render at any frame rate).
    pub fn render_lead(&self) -> f32 {
        let Some(sim) = self.me.sim() else { return 0.0 };
        (self.fed - sim.time()).clamp(0.0, sim.tunables().sim_step as f64) as f32
    }

    /// True once the host has published results and the local client has them.
    pub fn finished(&self) -> bool {
        self.host.phase() == HostPhase::Results && *self.me.phase() == ClientPhase::Results
    }

    pub fn started(&self) -> bool {
        self.started
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_asteroid_crossings_warn_player_and_bot_once() {
        // Two staggered host drops, one per field. Both players return theirs at
        // full speed into a fresh rock, for six points before the other field's
        // incoming chips can land. Chips fly on the way the ball was going, so it
        // has to be a rising one. Seed and place are picked for two clean hits.
        let t = Tunables {
            respawn_speed: 3.15,
            max_ball_speed: 3.2,
            power_ref_width: 0.6,
            entry_x_min: 0.45,
            entry_x_max: 0.55,
            entry_max_angle_deg: 12.0,
            ..Default::default()
        };
        assert_eq!(twang_session::sanity::tunables_ok(&t), Ok(()));
        let mut m = PracticeMatch::with_balls(1, Difficulty::Hard.skill(), "Me", 0, 11, t, Some(2));
        m.set_autopilot(true);
        let centre = Vec2::new(0.7, 1.7);
        m.set_field_extras(&twang_core::FieldExtras {
            no_schedule: true,
            must_touch: true,
            bumpers: vec![twang_core::StaticBumper::still(centre, 0.05)],
            ..Default::default()
        });
        m.start();

        let mut intact = [false; 2];
        let mut broken = [false; 2];
        let mut pending: [Vec<(f32, Vec2)>; 2] = [vec![], vec![]];
        let mut previous: [Vec<(Vec2, Vec2, f32)>; 2] = [vec![], vec![]];
        let mut received = [0; 2];
        for frame in 0..640 {
            m.advance(1.0 / 60.0);
            for (i, session) in [&m.me, &m.bots[0].session].into_iter().enumerate() {
                let Some(sim) = session.sim() else { continue };
                if sim.rock_hp(0) == 5 {
                    assert!(!broken[i]);
                    intact[i] = true;
                } else if !broken[i] {
                    assert!(intact[i]);
                    assert_eq!(sim.rock_hp(0), 0);
                    assert!(sim.rock_bursts().iter().any(|&(p, n, _)| p == centre && n == 5));
                    broken[i] = true;
                    // Project the observed fan to the divider independently
                    // of the exit queue. Rays hitting a side first stay out.
                    assert_eq!(sim.chip_views().count(), 5);
                    for chip in sim.chip_views() {
                        let v = chip.velocity;
                        if v.y <= 0.0 { continue; }
                        let flight = (2.0 - chip.pos.y) / v.y;
                        let x = chip.pos.x + flight * v.x;
                        if x > 0.0 && x < 1.0 && chip.age + flight <= (2.5 / v.length()).min(twang_core::SHARD_MAX_FLIGHT) {
                            let slope = (-v.x / v.y).clamp(-1.0, 1.0);
                            pending[1 - i].push((1.0 - x, Vec2::new(slope, -1.0).normalize()));
                        }
                    }
                    assert!(pending[1 - i].iter().any(|(x, d)| (x - 0.5).abs() > 0.001 && d.x.abs() > 0.001));
                }

                // The receipt frame may span multiple samples at zero progress.
                // A replay after expiry must consume a second expectation and fail.
                let cues: Vec<_> = sim.shard_warnings().collect();
                for (j, &(p, d, progress)) in cues.iter().enumerate() {
                    assert!(!cues[..j].iter().any(|&(q, e, _)| p == q && d == e));
                    if let Some(&(_, _, last)) = previous[i].iter().find(|&&(q, e, _)| p == q && d == e) {
                        assert!(progress >= last);
                        continue;
                    }
                    assert_eq!(progress, 0.0);
                    assert_eq!(p.y, 2.0);
                    let k = pending[i].iter().position(|&(x, dir)| {
                        (x - p.x).abs() < 0.0001 && dir.distance(d) < 0.0001
                    }).unwrap_or_else(|| panic!("unexpected cue on field {i} at frame {frame}: {p:?} {d:?}"));
                    pending[i].swap_remove(k);
                    received[i] += 1;
                }
                previous[i] = cues;
            }
        }
        assert_eq!(broken, [true, true]);
        assert!(received.iter().all(|&n| n > 0));
        assert!(pending.iter().all(Vec::is_empty));
        assert!(previous.iter().all(Vec::is_empty));
        assert_eq!(m.host().violations().1, 0);
    }

    #[test]
    fn live_retune_keeps_noop_parity_and_reseeds_each_playing_field() {
        let bytes = |bot: &BotController| serde_json::to_vec(bot).unwrap();
        for kind in [PracticeKind::Duel, PracticeKind::Party] {
            for hz in [20, 30, 60] {
                let dt = 1.0 / hz as f32;
                let mut m = PracticeMatch::new(kind, Difficulty::Hard, "Me", 0, 1070);
                m.set_bot_skill(0.93);
                for b in &m.bots {
                    let fresh = BotController::with_tuning(BotTuning::at_skill(0.93),
                        b.player.seed.wrapping_add(0x9E37));
                    assert_eq!(bytes(&b.player.bot), bytes(&fresh));
                }
                m.set_autopilot(true);
                m.start();
                for _ in 0..hz * 10 {
                    m.advance(dt);
                    if m.bots.iter().all(|b| *b.session.phase() == ClientPhase::Playing
                        && b.session.sim().is_some_and(|s| s.band_view().width > 0.0)) {
                        break;
                    }
                }
                for (i, skill) in [0.85, 1.05].into_iter().enumerate() {
                    let mut expected = Vec::new();
                    for b in &m.bots {
                        assert_eq!(*b.session.phase(), ClientPhase::Playing);
                        let sim = b.session.sim().unwrap();
                        assert!(sim.band_view().width > 0.0);
                        let seed = b.player.seed.wrapping_add((i as u64 + 2) * 0x9E37);
                        let mut fresh = BotController::with_tuning(BotTuning::at_skill(skill), seed);
                        fresh.resume_live_band(sim);
                        expected.push(bytes(&fresh));
                    }
                    m.set_bot_skill(skill);
                    for (b, want) in m.bots.iter().zip(expected) {
                        assert_eq!(bytes(&b.player.bot), want);
                    }
                    m.advance(dt);
                    let before: Vec<_> = m.bots.iter().map(|b| bytes(&b.player.bot)).collect();
                    m.set_bot_skill(skill);
                    for (b, want) in m.bots.iter().zip(before) {
                        assert_eq!(b.player.retunes, i as u64 + 2);
                        assert_eq!(bytes(&b.player.bot), want);
                    }
                }
            }
        }
    }

    #[test]
    fn custom_item_frequency_endpoints_are_valid_and_disable_items() {
        let base = Tunables::default();
        for frequency in [0, 1, 50, 100] {
            let config = CustomMatch { bots: 7, wells: frequency, holes: frequency, bumpers: frequency };
            let t = config.tunables(&base);
            assert_eq!(twang_session::sanity::tunables_ok(&t), Ok(()));
            if frequency == 0 {
                assert_eq!(t.wells_per_window_max, 0);
                assert_eq!(t.hole_life, 0.0);
                assert!(twang_core::wells_at(1, false, 50.0, &t).is_empty());
                assert!(twang_core::hole_at(1, 50.0, &t).is_none());
            }
        }
        let rare = CustomMatch { wells: 1, holes: 1, ..Default::default() }.tunables(&base);
        let frequent = CustomMatch { wells: 100, holes: 100, ..Default::default() }.tunables(&base);
        assert!(frequent.well_first < rare.well_first && frequent.well_gap_max < rare.well_gap_max);
        assert!(frequent.hole_first < rare.hole_first && frequent.hole_gap_max < rare.hole_gap_max);
    }

    #[test]
    fn random_bumpers_expire_relocate_and_use_the_selected_frequency() {
        let t = Tunables::default();
        let frequent = RandomBumpers { seed: 42, frequency: 100 };
        let rare = RandomBumpers { seed: 42, frequency: 1 };
        assert!(frequent.at(2.0, &t).is_empty());
        let first = frequent.at(4.0, &t);
        assert_eq!(first.len(), 1);
        assert_eq!(first, frequent.at(4.0, &t));
        assert!(rare.at(4.0, &t).is_empty());
        assert!(frequent.at(10.0, &t).is_empty());
        let next = frequent.at(13.0, &t);
        assert_eq!(next.len(), 1);
        assert_ne!(first[0].pos, next[0].pos);
    }

    #[test]
    fn custom_match_runs_selected_bots_and_places_bumpers_on_every_field() {
        let config = CustomMatch { bots: 7, wells: 0, holes: 0, bumpers: 100 };
        let mut m = PracticeMatch::custom(&config, Difficulty::Hard, "Me", 0, 42, Tunables { lives: 9, ..Default::default() });
        assert_eq!(m.bot_count(), 7);
        assert_eq!(m.skill(), Difficulty::Hard.skill());
        m.set_autopilot(true);
        m.start();
        for _ in 0..360 {
            m.advance(1.0 / 60.0);
        }
        let local = m.me().sim().unwrap();
        assert_eq!(local.extras().bumpers.len(), 1);
        assert_eq!(local.tunables().wells_per_window_max, 0);
        assert_eq!(local.tunables().hole_life, 0.0);
        for b in &m.bots {
            assert_eq!(b.session.sim().unwrap().extras().bumpers, local.extras().bumpers);
            assert_eq!(m.field_view(b.session.my_slot().unwrap()).unwrap().rocks, crate::game::rocks::Rock::on(b.session.sim().unwrap(), b.session.sim().unwrap().time() + m.render_lead() as f64));
        }
        assert_eq!(m.host().violations().1, 0);
    }

    #[test]
    fn party_practice_connects_four_players_and_plays() {
        let mut m = PracticeMatch::new(PracticeKind::Party, Difficulty::Normal, "Me", 0, 42);
        assert_eq!(m.host().player_count(), 4);
        assert_eq!(m.my_slot(), 0);
        m.set_autopilot(true);
        m.start();
        let mut saw_start = false;
        for _ in 0..(8 * 60) {
            for ev in m.advance(1.0 / 60.0) {
                if ev == SessionEvent::MatchStarted {
                    saw_start = true;
                }
            }
        }
        assert!(saw_start);
        assert_eq!(*m.me().phase(), ClientPhase::Playing);
        assert!(m.me().sim().is_some());
        assert_eq!(m.me().match_state().map(|s| s.players.len()), Some(4));
    }

    /// Practice runs on the real host, so a ball sunk into the dimension hole is routed
    /// the way a match routes it: accepted by the host, a copy out of the hole to every
    /// other living player, and the host sees nothing out of order.
    #[test]
    // About a third of seeds sink one in 120 s: play them in turn until one does.
    fn a_ball_sunk_in_the_dimension_hole_comes_out_for_the_other_players_in_practice() {
        for seed in 1..=20 {
            let mut m = PracticeMatch::new(PracticeKind::Party, Difficulty::Normal, "Me", 0, seed);
            m.set_autopilot(true);
            m.start();
            let mut arrivals_from_hole = 0;
            for _ in 0..(120 * 60) {
                for ev in m.advance(1.0 / 60.0) {
                    if let SessionEvent::BallArrived { ball } = ev {
                        arrivals_from_hole += twang_core::is_hole_id(ball) as u32;
                    }
                }
            }
            let c = m.host().counters();
            assert_eq!(m.host().violations().1, 0, "{:?}", m.host().violations().0);
            assert!(c.dimension_copies >= c.dimension_sinks, "every sink sends copies: {c:?}");
            if arrivals_from_hole >= 1 {
                assert!(c.dimension_sinks >= 1, "{c:?}");
                return;
            }
        }
        panic!("no copy reached the local player in any of them");
    }

    /// Solo practice (Climb, Endless, Quick match) keeps the canonical by-slot lanes, for the
    /// player and the bots: only multiplayer shuffles them.
    #[test]
    fn practice_keeps_the_canonical_lane_order() {
        for seed in 1..=8u64 {
            let mut m = PracticeMatch::new(PracticeKind::Party, Difficulty::Normal, "Me", 0, seed);
            m.start();
            for _ in 0..(5 * 60) {
                m.advance(1.0 / 60.0);
            }
            let me = m.my_slot();
            let slots = m.me().start_info().expect("started").slots.clone();
            assert_eq!(m.me().sim().expect("sim").layout().lanes, twang_session::opponents(&slots, me), "seed {seed}");
            for &s in &slots {
                assert_eq!(m.me().opponents_of(s), twang_session::opponents(&m.me().alive_slots(), s), "seed {seed} slot {s}");
            }
        }
    }

    /// Climb, Endless and Quick match: the first ball always comes to the local player, so
    /// no match starts with a bot's serve going past and is won without a touch.
    #[test]
    fn the_first_ball_always_comes_to_me() {
        for seed in 1..=12u64 {
            for bots in [1usize, 3] {
                let mut m = PracticeMatch::with_bots(bots, 0.5, "Me", 0, seed, Tunables::default());
                m.start();
                let mut first = None;
                for f in 0..(12 * 60) {
                    if m.advance(1.0 / 60.0).iter().any(|e| matches!(e, SessionEvent::BallArrived { .. })) {
                        first = Some(f as f32 / 60.0);
                        break;
                    }
                }
                // The opening ball drops in just after the 3-2-1; one that went to a bot
                // first would reach me only seconds later, after the bot's return.
                let t = first.expect("a ball reached me");
                assert!(t < 5.0, "seed {seed}, {bots} bots: my first ball came at {t:.1} s");
            }
        }
    }

    /// Quick match, Climb and Endless: my field runs my handicap and the bots stay at 1.0.
    #[test]
    fn my_field_uses_my_handicap_and_the_bots_stay_at_one() {
        let mut m = PracticeMatch::new(PracticeKind::Party, Difficulty::Normal, "Me", 0, 42);
        m.set_my_handicap(13);
        m.start();
        for _ in 0..(5 * 60) {
            m.advance(1.0 / 60.0);
        }
        assert_eq!(m.me().sim().map(|s| s.handicap()), Some(13));
        assert!(m.bots.iter().all(|b| b.session.sim().map(|s| s.handicap()) == Some(10)));
        assert!(m.me().start_info().unwrap().handicaps.iter().zip(&m.me().start_info().unwrap().slots).all(|(h, s)| *h == if *s == m.my_slot() { 13 } else { 10 }));
        // Out of range is clamped, not trusted.
        let mut m = PracticeMatch::new(PracticeKind::Duel, Difficulty::Easy, "Me", 0, 7);
        m.set_my_handicap(99);
        m.start();
        for _ in 0..(5 * 60) {
            m.advance(1.0 / 60.0);
        }
        assert_eq!(m.me().sim().map(|s| s.handicap()), Some(15));
    }

    /// My thumb offset runs on my field only: set before the start it is there when the
    /// field is built, set later it changes the field at once, and the bots keep the
    /// tunables' defaults.
    #[test]
    fn my_field_uses_my_grip_and_the_bots_keep_the_defaults() {
        use twang_core::Grip;
        let mine = Grip { inset: 0.08, lift: 0.11 };
        let mut m = PracticeMatch::new(PracticeKind::Party, Difficulty::Normal, "Me", 0, 42);
        m.me_mut().set_grip(mine);
        m.start();
        for _ in 0..(5 * 60) {
            m.advance(1.0 / 60.0);
        }
        assert_eq!(m.me().sim().map(|s| s.grip()), Some(Some(mine)));
        assert!(m.bots.iter().all(|b| b.session.sim().is_some_and(|s| s.grip().is_none())));
        let later = Grip { inset: 0.2, lift: 0.0 };
        m.me_mut().set_grip(later);
        assert_eq!(m.me().sim().map(|s| s.grip()), Some(Some(later)));
    }

    /// A hosted Duel at handicaps 8 (me) and 12 (the other player) plays to the end, the host
    /// sees nothing out of order, and the results say who played at what.
    #[test]
    fn a_hosted_duel_with_handicaps_8_and_12_runs_to_the_end_clean() {
        let mut m = PracticeMatch::new(PracticeKind::Duel, Difficulty::Normal, "Me", 2, 11);
        m.set_my_handicap(8);
        m.bots[0].session.set_handicap(12);
        m.settle(|m| m.host.lobby().players.iter().any(|p| p.handicap == 12));
        m.set_autopilot(true);
        m.start();
        let (mut t, mut applied) = (0.0, None);
        while !m.finished() && t < 900.0 {
            m.advance(0.05);
            t += 0.05;
            if applied.is_none() && *m.me().phase() == ClientPhase::Playing {
                applied = Some((m.me().sim().unwrap().handicap(), m.bots[0].session.sim().unwrap().handicap()));
            }
        }
        assert_eq!(applied, Some((8, 12)), "each phone runs its own handicap");
        assert!(m.finished(), "the duel did not finish in 15 virtual minutes");
        assert_eq!(m.host().violations().1, 0, "{:?}", m.host().violations().0);
        let mut got: Vec<(u8, u8)> = m.me().results().unwrap().standings.iter().map(|r| (r.slot, r.handicap)).collect();
        got.sort();
        assert_eq!(got, vec![(0, 8), (1, 12)]);
    }

    #[test]
    fn duel_with_all_bots_finishes() {
        let mut m = PracticeMatch::new(PracticeKind::Duel, Difficulty::Easy, "Me", 2, 7);
        m.set_autopilot(true);
        m.start();
        let mut t = 0.0;
        while !m.finished() && t < 600.0 {
            m.advance(0.05);
            t += 0.05;
        }
        assert!(m.finished(), "duel did not finish in 10 virtual minutes");
        assert!(m.me().results().is_some());
        // The bots are always ready; nothing starts until the player is.
        let mut t = 0.0;
        while t < 5.0 {
            m.advance(0.05);
            t += 0.05;
        }
        assert_eq!(*m.me().phase(), ClientPhase::Results, "the bots alone don't start a rematch");
        assert!(m.me().rematch_countdown_ms(m.now()).is_none());
        // Ready starts the 3-2-1 (a synchronised countdown on the results screen), then play begins at once.
        m.me_mut().set_ready(true);
        let mut t = 0.0;
        while m.me().rematch_countdown_ms(m.now()).is_none() && t < 2.0 {
            m.advance(0.05);
            t += 0.05;
        }
        let ms = m.me().rematch_countdown_ms(m.now()).expect("everyone ready starts the countdown");
        assert!(ms > 2_000 && ms <= 3_000, "{ms}");
        // "Not ready" cancels it.
        m.me_mut().set_ready(false);
        let mut t = 0.0;
        while m.me().rematch_countdown_ms(m.now()).is_some() && t < 2.0 {
            m.advance(0.05);
            t += 0.05;
        }
        assert!(m.me().rematch_countdown_ms(m.now()).is_none(), "cancelled");
        assert_eq!(*m.me().phase(), ClientPhase::Results);
        // Ready again: it restarts and the match begins at its end.
        m.me_mut().set_ready(true);
        let mut t = 0.0;
        while *m.me().phase() != ClientPhase::Playing && t < 10.0 {
            m.advance(0.05);
            t += 0.05;
        }
        assert_eq!(*m.me().phase(), ClientPhase::Playing, "rematch did not start");
        assert!(m.me().countdown_ms(m.now()).is_none(), "no second countdown");
        assert!(m.me().sim().is_some());
    }

    /// A real hosted Duel: the player pinches under the first ball so it splits, then
    /// lets go and every ball that comes back is conceded. Each concede costs one life,
    /// split-off halves included, and the host sees nothing out of order.
    #[test]
    fn a_split_ball_is_conceded_like_any_other_and_costs_a_life() {
        // Plenty of lives: the bot must not be knocked out first, which would end the match
        // before both halves are conceded (what happens depends on how the bot returns balls).
        let mut m = PracticeMatch::with_bots(1, 0.0, "Me", 0, 42, Tunables { lives: 9, ..Tunables::default() });
        m.start();
        let (mut splits, mut conceded) = (0, 0);
        let mut lives_at_split = None;
        let mut released = false;
        for _ in 0..(180 * 60) {
            let ball_x = m.me().sim().and_then(|s| s.balls().first().map(|b| b.pos.x));
            if !released {
                // Chase the first ball with a tight pinch, so the band overcharges under it.
                match ball_x {
                    Some(x) => {
                        let x = x.clamp(0.2, 0.8);
                        m.set_touches(&[Vec2::new(x - 0.1, 0.3), Vec2::new(x + 0.1, 0.3)]);
                    }
                    None => m.set_touches(&[]),
                }
            } else {
                m.set_touches(&[]);
            }
            for ev in m.advance(1.0 / 60.0) {
                match ev {
                    SessionEvent::Field(twang_core::FieldEvent::Split { child, .. }) => {
                        assert!(twang_core::split_id_owner(child).is_some(), "children carry the split bit");
                        splits += 1;
                        if !released {
                            released = true;
                            lives_at_split = m.me().match_state().and_then(|s| s.players.iter().find(|p| p.slot == 0).map(|p| p.lives));
                        }
                    }
                    SessionEvent::Field(twang_core::FieldEvent::GoalConceded { .. }) if released => conceded += 1,
                    _ => {}
                }
            }
            if conceded >= 2 {
                break;
            }
        }
        assert!(splits >= 1, "the pinch split a ball");
        let lives_at_split = lives_at_split.expect("lives known at the split");
        assert!(conceded >= 2, "both halves came back and were conceded (got {conceded})");
        // Let the host's lives bookkeeping catch up, then compare.
        for _ in 0..30 {
            m.advance(1.0 / 60.0);
        }
        let lives = m.me().match_state().and_then(|s| s.players.iter().find(|p| p.slot == 0).map(|p| p.lives)).unwrap();
        assert!(lives_at_split - lives >= 2, "two conceded balls cost two lives: {lives_at_split} -> {lives}");
        assert_eq!(m.host().violations().1, 0, "{:?}", m.host().violations().0);
    }

    /// Sweep of seeded Duels (pinch pilot vs a bot): the runs with a stretch of more than
    /// `thresh` s with no ball on the player's field and none on its way to it, with the
    /// ledger and both fields' balls at that moment. `STALL_SEEDS=n` widens the test's sweep.
    fn stall_sweep(seeds: std::ops::Range<u64>, skills: &[f32], max_secs: f32, thresh: f64) -> Vec<String> {
        use crate::game::pilot::{Pilot, PilotMode};
        use twang_session::BallState;
        let mut found = Vec::new();
        for &skill in skills {
            for seed in seeds.clone() {
                let mut m = PracticeMatch::with_bots(1, skill, "Me", 0, seed, Tunables::default());
                let mut pilot = Pilot::new(PilotMode::Pinch);
                m.start();
                let dt = 1.0 / 60.0;
                let mut empty_since: Option<f64> = None;
                let mut t = 0.0f64;
                let mut dumped = false;
                while !m.finished() && t < max_secs as f64 {
                    if let Some(sim) = m.me().sim() {
                        let touches = pilot.touches(sim, dt);
                        m.set_touches(&touches);
                    }
                    m.advance(dt);
                    t += dt as f64;
                    if *m.me().phase() != ClientPhase::Playing {
                        continue;
                    }
                    let mine = m.me().sim().map_or(0, |s| s.balls().len());
                    let slot = m.my_slot();
                    let ledger = m.host().ledger();
                    let incoming = ledger.iter().filter(|(_, st)| matches!(st, BallState::InTransit { to, .. } if *to == slot)).count();
                    let on_mine = ledger.iter().filter(|(_, st)| *st == BallState::OnField(slot)).count();
                    if mine == 0 && incoming == 0 && on_mine == 0 {
                        let since = *empty_since.get_or_insert(t);
                        if t - since > thresh && !dumped {
                            let fmt = |sim: Option<&twang_core::FieldSim>| {
                                sim.map(|s| s.balls().iter().map(|b| format!("#{} pos=({:.2},{:.2}) vel=({:.2},{:.2}) held={} fam={}", b.id, b.pos.x, b.pos.y, b.vel.x, b.vel.y, b.is_held(), b.family)).collect::<Vec<_>>().join("; ")).unwrap_or_default()
                            };
                            found.push(format!(
                                "skill {skill} seed {seed}: empty {:.1}s at t={t:.1}\n  ledger={:?}\n  me: {}\n  bot: {}\n  state={:?}",
                                t - since,
                                ledger,
                                fmt(m.me().sim()),
                                fmt(m.bots[0].session.sim()),
                                m.me().match_state().map(|s| s.players.iter().map(|p| (p.slot, p.lives)).collect::<Vec<_>>()),
                            ));
                            dumped = true;
                        }
                    } else {
                        empty_since = None;
                    }
                }
            }
        }
        found
    }

    /// The stall seen on the reference phone: a Duel against a bot where
    /// the player's field stayed empty for ~30 s. Cause: a bot that bounced a slow ball with its
    /// wide taut band (power `power_ref_width / width`) gave it back at a crawl, and a
    /// slow ball with `min_vertical_frac` takes tens of seconds to cross the field. The bot now
    /// narrows its band for slow balls. Seeded: these runs stalled for 30 s or more before.
    #[test]
    fn a_pinch_duel_never_leaves_the_players_field_empty_for_long() {
        let n: u64 = std::env::var("STALL_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(25);
        let secs: f64 = std::env::var("STALL_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(30.0);
        let found = stall_sweep(1..1 + n, &[0.0, 0.5, 1.0], 150.0, secs);
        assert!(found.is_empty(), "{} stalls over {secs} s:\n{}", found.len(), found.join("\n"));
    }
}

#[cfg(test)]
#[path = "rival_balance.rs"]
mod rival_balance;
