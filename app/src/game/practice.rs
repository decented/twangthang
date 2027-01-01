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
        let cycle = gap + t.bumper_lifetime as f64;
        let window = ((time - gap) / cycle).floor() as u64;
        if (time - gap) % cycle >= t.bumper_lifetime as f64 {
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
            if now >= self.next_bumper_try && session.bumper_cooldown_ms(now) == 0 {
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
            let hands = self.bot.match_touches(sim, dt);
            session.set_touches(hands.as_ref().map_or(&[][..], |pair| &pair[..]));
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
    rival_sample: RivalSample,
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
            rival_sample: RivalSample::default(),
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
            if self.rival.is_some() {
                self.rival_sample.observe(&_events, b.session.sim());
                self.rival_sample.serves[1].observe(&_events, b.session.sim());
                if let Some(frame) = &mut self.rival_sample.diagnostic_frame {
                    *frame = _events;
                }
            }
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
        #[cfg(test)]
        if self.rival.is_some() {
            self.rival_sample.player_shots(&evs);
            self.rival_sample.serves[0].observe(&evs, self.me.sim());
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
    // Seed 1: a bot sinks a ball into the hole in this 120 s (band zones moved the fixed-seed trajectories; about a third of seeds sink one).
    fn a_ball_sunk_in_the_dimension_hole_comes_out_for_the_other_players_in_practice() {
        let mut m = PracticeMatch::new(PracticeKind::Party, Difficulty::Normal, "Me", 0, 1);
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
        assert!(c.dimension_sinks >= 1, "a bot sinks a ball into the first hole: {c:?}");
        assert!(c.dimension_copies >= c.dimension_sinks, "every sink sends copies: {c:?}");
        assert!(arrivals_from_hole >= 1, "a copy reached the local player");
        assert_eq!(m.host().violations().1, 0, "{:?}", m.host().violations().0);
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

// Read actual band movement, independently of the bot's intended target.
// Sample at 60 Hz until contact or the first crossing under the band.
#[cfg(test)]
#[derive(Default)]
struct WallTrace {
    last: Option<f32>,
    active: std::collections::BTreeMap<twang_core::BallId, WallApproach>,
    all: WallCounts,
    charged: WallCounts,
}

#[cfg(test)]
struct WallApproach {
    start: f32,
    hard: bool,
    direction: f32,
    reversed: bool,
}

#[cfg(test)]
#[derive(Default, Debug)]
struct WallCounts {
    resolved: u64,
    opposite: u64,
    reversed: u64,
    both: u64,
    missed_opposite: u64,
}

#[cfg(test)]
impl WallTrace {
    fn resolve(&mut self, id: twang_core::BallId, x: f32, missed: bool) {
        let Some(a) = self.active.remove(&id) else { return };
        // Exclude near-centre starts and finishes from a lane switch.
        let opposite = a.start.abs() >= 0.05 && (x - 0.5) * a.start.signum() <= -0.05;
        for count in std::iter::once(&mut self.all).chain(a.hard.then_some(&mut self.charged)) {
            count.resolved += 1;
            count.opposite += u64::from(opposite);
            count.reversed += u64::from(a.reversed);
            count.both += u64::from(opposite && a.reversed);
            count.missed_opposite += u64::from(opposite && missed);
        }
    }

    fn frame(&mut self, sim: &twang_core::FieldSim, events: &[SessionEvent],
             charged: &std::collections::BTreeSet<twang_core::BallId>) {
        use twang_core::FieldEvent;
        let band = sim.band_view();
        let c = (band.a + band.b) * 0.5;
        let dx = c.x - self.last.replace(c.x).unwrap_or(c.x);
        // Require visible motion in both directions, ignoring sub-pixel drift.
        let dir = if dx.abs() >= 0.001 { dx.signum() } else { 0.0 };
        if dir != 0.0 {
            for a in self.active.values_mut() {
                a.reversed |= dir * a.direction < 0.0;
                a.direction = dir;
            }
        }
        for event in events {
            match event {
                SessionEvent::BallArrived { ball } => {
                    self.active.remove(ball);
                    if let Some(b) = sim.ball(*ball).filter(|b| b.last_hitter == Some(0)) {
                        let hard = charged.contains(ball) && b.vel.length() > Rival::Sniper.tuning().catch_max_speed;
                        self.active.insert(*ball, WallApproach {
                            start: c.x - 0.5, hard, direction: dir, reversed: false,
                        });
                    }
                }
                SessionEvent::Field(FieldEvent::Caught { id, pos, .. } | FieldEvent::BandBounce { id, pos, .. }) =>
                    self.resolve(*id, pos.x, false),
                SessionEvent::Field(FieldEvent::GoalConceded { id, .. } | FieldEvent::BallExited { id, .. }) => {
                    self.active.remove(id);
                }
                _ => {}
            }
        }
        for b in sim.balls() {
            if !b.is_held() && b.vel.y < 0.0 && b.pos.y <= c.y { self.resolve(b.id, b.pos.x, true); }
        }
    }
}

// Only compiled into the test harness. Count contacts on the rival's own
// field, including catches that do not lead to a successful launch.
#[cfg(test)]
#[derive(Default)]
struct RivalSample {
    serves: [Serves; 2],
    diagnostic_frame: Option<Vec<SessionEvent>>,
    wall_trace: Option<WallTrace>,
    caught: u64,
    reached: u64,
    returned: u64,
    speed: f64,
    charged: std::collections::BTreeSet<twang_core::BallId>,
    shots: Shots,
}

// Count visible host serves on each receiving field. After a handoff
// the same id is a return, so a later miss cannot count against that serve.
#[cfg(test)]
#[derive(Default, Debug)]
struct Serves {
    active: std::collections::BTreeSet<twang_core::BallId>,
    delivered: usize,
    lost: usize,
    unobserved: usize,
}

#[cfg(test)]
impl Serves {
    fn observe(&mut self, events: &[SessionEvent], sim: Option<&twang_core::FieldSim>) {
        use twang_core::FieldEvent;
        for ev in events {
            match ev {
                SessionEvent::BallArrived { ball } => {
                    self.active.remove(ball);
                    match sim.and_then(|field| field.ball(*ball)) {
                        Some(b) if b.last_hitter.is_none() => {
                            self.delivered += 1;
                            self.active.insert(*ball);
                        }
                        None => self.unobserved += 1,
                        _ => {}
                    }
                }
                SessionEvent::Field(FieldEvent::BallExited { id, .. }) => { self.active.remove(id); }
                SessionEvent::Field(FieldEvent::GoalConceded { id, .. }) => {
                    self.lost += usize::from(self.active.remove(id));
                }
                _ => {}
            }
        }
    }

    fn rate(&self) -> f64 { self.lost as f64 / self.delivered as f64 }
}

// Definitions fixed before the first run. Fast exceeds Sniper's catch limit.
// Slow is below the midpoint of the speed floor and serve speed. A hard charged shot needs both a
// measured 75% charge at launch and a fast arrival with the same id.
#[cfg(test)]
#[derive(Default, Debug)]
struct Shots {
    received: u64,
    fast: u64,
    slow: u64,
    hard_charged: u64,
    missing: u64,
}

#[cfg(test)]
impl Shots {
    fn incoming(&mut self, speed: f32, charged: bool, t: &Tunables) {
        self.received += 1;
        let fast = speed > Rival::Sniper.tuning().catch_max_speed;
        self.fast += u64::from(fast);
        self.slow += u64::from(speed < (t.min_ball_speed + t.base_ball_speed) * 0.5);
        self.hard_charged += u64::from(fast && charged);
    }

    fn relevant(&self, who: Rival) -> u64 {
        match who {
            Rival::Wall => self.hard_charged,
            Rival::Sniper => self.fast,
            Rival::Rusher => self.slow,
        }
    }
}

#[cfg(test)]
impl RivalSample {
    fn player_shots(&mut self, events: &[SessionEvent]) {
        use twang_core::FieldEvent;
        for event in events {
            match event {
                SessionEvent::BallArrived { ball: id }
                | SessionEvent::Field(FieldEvent::BandBounce { id, .. } | FieldEvent::GoalConceded { id, .. }) => {
                    self.charged.remove(id);
                }
                SessionEvent::Field(FieldEvent::Fired { id, charge, .. }) => {
                    self.charged.remove(id);
                    if *charge >= 0.75 { self.charged.insert(*id); }
                }
                _ => {}
            }
        }
    }

    fn observe(&mut self, events: &[SessionEvent], sim: Option<&twang_core::FieldSim>) {
        use twang_core::FieldEvent;
        if let (Some(trace), Some(field)) = (&mut self.wall_trace, sim) {
            trace.frame(field, events, &self.charged);
        }
        for event in events {
            if let SessionEvent::BallArrived { ball } = event {
                let charged = self.charged.remove(ball);
                // Ignore fresh serves and self-returns. Never infer charge for
                // a copy with a different id. Count unavailable observations.
                if let Some((field, b)) = sim.and_then(|s| s.ball(*ball).map(|b| (s, b))) {
                    if b.last_hitter == Some(0) {
                        self.shots.incoming(b.vel.length(), charged, field.tunables());
                    }
                } else {
                    self.shots.missing += 1;
                }
            }
            let SessionEvent::Field(ev) = event else { continue };
            match ev {
                FieldEvent::Caught { .. } => {
                    self.reached += 1;
                    self.caught += 1;
                }
                FieldEvent::BandBounce { speed, .. } | FieldEvent::Fired { speed, .. } => {
                    if matches!(ev, FieldEvent::BandBounce { .. }) { self.reached += 1; }
                    self.returned += 1;
                    self.speed += f64::from(*speed);
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod rival_balance {
    use super::*;
    use crate::game::rivals::Movement;

    // Same host, transports, session order and physics as a playable Rival
    // Duel. Serve directly to the computer so the opening speed is known.
    fn served(who: Rival, seed: u64, speed: f32) -> PracticeMatch {
        let t = Tunables { respawn_speed: speed, ..Tunables::default() };
        let mut m = PracticeMatch::build(1, 0.5, "Me", 2u8.into(), seed, t, None, Some(who), 1);
        m.start();
        assert!(m.started());
        m
    }

    #[test]
    fn rivals_visible_spawn_to_first_motion_in_practice() {
        let t = Tunables::default();
        for hz in [30, 60] {
            for who in Rival::ALL {
                for speed in [t.respawn_speed, t.base_ball_speed, t.max_ball_speed] {
                    let mut m = served(who, 17, speed);
                    let mut visible = None;
                    let mut elapsed = None;
                    for _ in 0..8 * hz {
                        m.advance(1.0 / hz as f32);
                        let Some(sim) = m.bots[0].session.sim() else { continue };
                        let band = sim.band_view();
                        if let Some((then, a, b, width)) = visible {
                            if band.a.distance(a) > 1e-5 || band.b.distance(b) > 1e-5 || band.width < width - 1e-5 {
                                elapsed = Some(m.now() - then);
                                break;
                            }
                        } else if let Some(ball) = sim.balls().first() {
                            assert!((ball.vel.length() - speed).abs() < 0.001);
                            assert!(band.width > 0.0);
                            visible = Some((m.now(), band.a, band.b, band.width));
                        }
                    }
                    let ms = elapsed.unwrap_or_else(|| panic!("no visible {who:?} response at {speed}, {hz} Hz"));
                    eprintln!("{who:?} {speed} at {hz} Hz: first visible response {ms} ms");
                    assert!(ms >= 200);
                    if speed <= t.base_ball_speed {
                        assert!((220..=320).contains(&ms));
                    }
                }
            }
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

    #[derive(Default, Debug)]
    struct Arm {
        serves: [Serves; 2],
        shots: Shots,
        exposed_matches: u64,
        exposed_wins: u64,
    }

    impl Arm {
        fn add(&mut self, who: Rival, sample: &RivalSample, won: bool) {
            for (all, game) in self.serves.iter_mut().zip(&sample.serves) {
                all.lost += game.lost;
                all.delivered += game.delivered;
                all.unobserved += game.unobserved;
            }
            let s = &sample.shots;
            self.shots.received += s.received;
            self.shots.fast += s.fast;
            self.shots.slow += s.slow;
            self.shots.hard_charged += s.hard_charged;
            self.shots.missing += s.missing;
            if s.relevant(who) > 0 {
                self.exposed_matches += 1;
                self.exposed_wins += u64::from(won);
            }
        }

        fn share(&self, who: Rival) -> f64 {
            self.shots.relevant(who) as f64 / self.shots.received as f64
        }
    }

    #[test]
    fn rivals_serve_denominator_excludes_returns_and_duplicate_goals() {
        use twang_core::{FieldEvent, FieldLayout, FieldSim, Mode};
        let mut sim = FieldSim::new(FieldLayout::new(Mode::Duel, vec![1]), Tunables::default(), 0);
        let mut serves = Serves::default();
        for (id, hitter) in [(1, None), (2, None), (1, Some(1))] {
            sim.spawn_ball_at(id, Vec2::new(0.5, 1.7), -Vec2::Y, hitter);
            serves.observe(&[SessionEvent::BallArrived { ball: id }], Some(&sim));
        }
        for id in [1, 2, 2] {
            serves.observe(&[SessionEvent::Field(FieldEvent::GoalConceded { id, last_hitter: None })], Some(&sim));
        }
        assert_eq!((serves.delivered, serves.lost, serves.unobserved), (2, 1, 0));
        assert_eq!(serves.rate(), 0.5);
    }

    #[test]
    fn rivals_shots_use_observed_speed_and_charge() {
        let mut shots = Shots::default();
        for (speed, charged) in [(0.826, false), (1.8, true), (1.81, false), (2.3, true), (0.8, false)] {
            shots.incoming(speed, charged, &Tunables::default());
        }
        assert_eq!(shots.received, 5);
        assert_eq!(shots.fast, 2);
        assert_eq!(shots.slow, 2);
        assert_eq!(shots.hard_charged, 1);
    }

    // Exercise one proposed counter per opponent, keeping Normal's hand
    // speed, error and reaction settings. These are proxies for tactics.
    fn counter(rival: Rival) -> BotTuning {
        let normal = Difficulty::Normal.tuning();
        match rival {
            Rival::Wall => BotTuning { catch_chance: 1.0, catch_max_speed: 1.8, fire_delay: 0.9, fire_rate: 2.6, ..normal },
            // Pull a caught ball quickly. A narrow bounce alone can still be too slow.
            Rival::Sniper => BotTuning { catch_chance: 1.0, catch_max_speed: 1.8, fire_delay: 0.0, fire_rate: 2.6, ..normal },
            Rival::Rusher => BotTuning { catch_chance: 0.0, taut_width: 0.55, ..normal },
        }
    }

    #[test]
    fn rivals_soft_counter_reports_effective_idle_width() {
        use twang_core::{FieldLayout, FieldSim, Mode};
        let mut sim = FieldSim::new(FieldLayout::new(Mode::Duel, vec![1]), Tunables::default(), 0);
        let tuning = counter(Rival::Rusher);
        let mut bot = BotController::with_tuning(tuning, 13);
        let pose = bot.update(&sim, 0.0);
        sim.set_touches(&pose);
        sim.step(1.0 / 60.0);
        let width = sim.band_view().width;
        eprintln!("Rusher soft counter requested {} idle width {width}", tuning.taut_width);
        assert!((width - 0.48).abs() < 1e-5);
    }

    fn matchup(who: Rival, seed: u64, tuning: BotTuning, movement: Movement) -> PracticeMatch {
        let mut m = PracticeMatch::rival(who, "Me", 2u8.into(), seed);
        m.rival.as_mut().unwrap().movement = movement;
        let mut player = SkillBot::new(0.5, seed ^ 0xA070);
        player.bot = BotController::with_tuning(tuning, player.seed);
        m.autopilot = Some(player);
        m.start();
        m
    }

    // Pinching is a feasibility control, not a player-frequency estimate.
    // Count a window only when a different inbound ball is actually visible
    // on Sniper's own field during a hold. Count each hold at most once.
    #[test]
    #[ignore = "development only: 100 Normal and 100 deliberate pinch Duels"]
    fn rivals_sniper_second_ball_windows() {
        use twang_core::FieldEvent;
        for pinch in [false, true] {
            let (mut splits, mut split_games, mut holds, mut windows, mut games) = (0, 0, 0, 0, 0);
            let (mut arrivals, mut during, mut ticks, mut goals) = (0, 0, 0, 0);
            for seed in 1001..=1100 {
                let mut m = if pinch {
                    let mut m = PracticeMatch::rival(Rival::Sniper, "Me", 2u8.into(), seed);
                    m.start();
                    m
                } else {
                    matchup(Rival::Sniper, seed, Difficulty::Normal.tuning(), Rival::Sniper.movement())
                };
                m.rival_sample.diagnostic_frame = Some(Vec::new());
                let (mut split, mut exposed, mut counted) = (false, false, false);
                let mut held = None;
                while !m.finished() && m.now() < 600_000 {
                    if pinch {
                        let x = m.me().sim().and_then(|s| s.balls().first()).map(|b| b.pos.x.clamp(0.2, 0.8));
                        if let Some(x) = x {
                            m.set_touches(&[Vec2::new(x - 0.1, 0.3), Vec2::new(x + 0.1, 0.3)]);
                        } else {
                            m.set_touches(&[]);
                        }
                    }
                    for event in m.advance(1.0 / 60.0) {
                        if matches!(event, SessionEvent::Field(FieldEvent::Split { .. })) {
                            splits += 1;
                            split = true;
                        }
                    }
                    for event in m.rival_sample.diagnostic_frame.as_ref().unwrap() {
                        match event {
                            SessionEvent::BallArrived { ball } => {
                                arrivals += 1;
                                if held.is_some_and(|id| id != *ball) { during += 1; }
                            }
                            SessionEvent::Field(FieldEvent::Caught { id, .. }) => {
                                holds += 1;
                                held = Some(*id);
                                counted = false;
                            }
                            SessionEvent::Field(FieldEvent::Fired { .. }) => held = None,
                            SessionEvent::Field(FieldEvent::GoalConceded { id, .. })
                                if counted && held.is_some_and(|other| other != *id) => goals += 1,
                            _ => {}
                        }
                    }
                    let field = m.bots[0].session.sim();
                    held = field.and_then(|s| s.band_view().held_ball);
                    if let (Some(sim), Some(id)) = (field, held) {
                        if sim.balls().iter().any(|b| b.id != id && !b.is_held() && b.vel.y < 0.0) {
                            ticks += 1;
                            exposed = true;
                            if !counted {
                                windows += 1;
                                counted = true;
                            }
                        }
                    }
                }
                assert!(m.finished(), "Sniper pinch={pinch} seed={seed} timed out");
                if split { split_games += 1; }
                if exposed { games += 1; }
            }
            eprintln!("Sniper pinch={pinch} splits={splits} split_games={split_games}/100 arrivals_during_hold={during}/{arrivals} exposed_holds={windows}/{holds} exposed_games={games}/100 overlap_frames_60hz={ticks} other_goals_during_exposed_hold={goals}");
        }
    }

    #[test]
    #[ignore = "development only: matched pre/post Wall, 400 Duels"]
    fn rivals_wall_matched_inertia() {
        let who = Rival::Wall;
        let mut outcomes = [[false; 2]; 100];
        for historical in [true, false] {
            let mut arms = [Arm::default(), Arm::default()];
            let mut traces = [WallTrace::default(), WallTrace::default()];
            let mut wins = [0u32; 2];
            let mut changed = 0u32;
            let mut flips = [[0u32; 2]; 2];
            for (index, seed) in (1001..=1100).enumerate() {
                let mut pair = [false; 2];
                for (i, tuning) in [Difficulty::Normal.tuning(), counter(who)].into_iter().enumerate() {
                    let mut m = matchup(who, seed, tuning, who.movement());
                    if historical { m.rival.as_mut().unwrap().use_historical_wall(); }
                    let mut trace = std::mem::take(&mut traces[i]);
                    trace.last = None;
                    trace.active.clear();
                    m.rival_sample.wall_trace = Some(trace);
                    while !m.finished() && m.now() < 600_000 { m.advance(1.0 / 60.0); }
                    assert!(m.finished(), "timeout {seed}");
                    let won = m.me().results().unwrap().winner.expect("decisive duel") == m.my_slot();
                    traces[i] = m.rival_sample.wall_trace.take().unwrap();
                    arms[i].add(who, &m.rival_sample, won);
                    pair[i] = won;
                    wins[i] += u32::from(won);
                    if historical {
                        outcomes[index][i] = won;
                    } else if won != outcomes[index][i] {
                        flips[i][usize::from(won)] += 1;
                    }
                }
                changed += u32::from(pair[0] != pair[1]);
            }
            for (i, trace) in traces.iter().enumerate() {
                let arm = &arms[i];
                eprintln!("historical={historical} tactic={} {arm:?} all={:?}/{} hard={:?}/{}",
                    i == 1, trace.all, arm.shots.received, trace.charged, arm.shots.hard_charged);
            }
            let gain = (f64::from(wins[1]) - f64::from(wins[0])) / 100.0;
            let margin = 1.96 * ((f64::from(changed) - 100.0 * gain * gain) / 9900.0).sqrt();
            let exposed = arms[1].share(who) > arms[0].share(who)
                && arms[1].exposed_matches > arms[0].exposed_matches;
            let r3 = exposed && gain >= 0.15 && gain - margin > 0.05;
            let rival_wins = 100 - wins[0];
            let r4 = (45..=75).contains(&rival_wins);
            eprintln!("historical={historical} player={wins:?} R3={r3} exposure={exposed} gain={gain:.3} paired 95% [{:.3},{:.3}] R4={r4} Wall={rival_wins}/100 post [lost,gained]={flips:?}",
                gain - margin, gain + margin);
            if historical { assert_eq!(wins, [15, 21], "archived control diverged"); }
        }
    }

    #[test]
    #[ignore = "development only: 200 archived Wall Duels then 200 candidate Duels"]
    fn rivals_wall_matched_accuracy() {
        let who = Rival::Wall;
        let mut baseline = [[false; 2]; 100];
        for archived in [true, false] {
            let mut arms = [Arm::default(), Arm::default()];
            let mut wins = [0u32; 2];
            let mut changes = [[0u32; 2]; 2];
            let mut discordant = 0u32;
            for (index, seed) in (1001..=1100).enumerate() {
                let mut pair = [false; 2];
                for (i, tuning) in [Difficulty::Normal.tuning(), counter(who)].into_iter().enumerate() {
                    let mut m = matchup(who, seed, tuning, who.movement());
                    if archived {
                        m.rival.as_mut().unwrap().use_archived_wall_accuracy(seed.wrapping_add(97));
                    }
                    while !m.finished() && m.now() < 600_000 { m.advance(1.0 / 60.0); }
                    assert!(m.finished(), "timeout seed={seed} archived={archived} arm={i}");
                    let won = m.me().results().unwrap().winner.expect("decisive duel") == m.my_slot();
                    arms[i].add(who, &m.rival_sample, won);
                    pair[i] = won;
                    wins[i] += u32::from(won);
                    if archived {
                        baseline[index][i] = won;
                    } else if baseline[index][i] != won {
                        changes[i][usize::from(won)] += 1;
                    }
                }
                discordant += u32::from(pair[0] != pair[1]);
            }
            for (label, arm) in ["Normal", "full"].into_iter().zip(&arms) {
                eprintln!("archived={archived} {label} {arm:?} hard share={:.4}", arm.share(who));
                for (side, s) in ["player", "Wall"].into_iter().zip(&arm.serves) {
                    eprintln!("{side} serve losses {}/{} rate={:.4} unobserved={}",
                        s.lost, s.delivered, s.rate(), s.unobserved);
                }
            }
            let gain = (f64::from(wins[1]) - f64::from(wins[0])) / 100.0;
            let margin = 1.96 * ((f64::from(discordant) - 100.0 * gain * gain) / 9900.0).sqrt();
            let exposure = arms[1].share(who) > arms[0].share(who)
                && arms[1].exposed_matches > arms[0].exposed_matches;
            let r3 = exposure && gain >= 0.15 && gain - margin > 0.05;
            let wall = 100 - wins[0];
            let r4 = (45..=75).contains(&wall);
            eprintln!("archived={archived} player wins={wins:?} R3={r3} exposure={exposure} gain={gain:.3} paired 95% [{:.3},{:.3}] R4={r4} Wall={wall}/100",
                gain - margin, gain + margin);
            if archived {
                // Stop before constructing any candidate duel on a mismatch.
                assert_eq!(wins, [24, 25]);
                assert_eq!([arms[0].shots.received, arms[1].shots.received], [999, 366]);
                assert_eq!(arms[1].shots.hard_charged, 264);
                assert_eq!(who.tuning().aim_error_per_speed, 0.18);
            } else {
                eprintln!("paired player [lost, gained] Normal/full={changes:?}");
            }
        }
    }

    // Preview-only aim. Keep rendering, input policy and outcome accounting
    // separate: the policy never receives a ball id or an opponent simulation.
    mod preview_aim {
        use super::*;
        use crate::platform::{Insets, Rect, Thumbs, TouchPhase, Viewport};
        use crate::ui::hud::{mini_map, HudLayout, HUD_H};
        use std::collections::BTreeMap;
        use twang_core::{BallId, BandState, FieldEvent, FieldSim};

        #[derive(Clone, Copy, Debug)]
        struct Gap {
            left: bool,
            width: f32,
            y: f32,
        }

        #[derive(Default)]
        struct Picture {
            gap: Option<Gap>,
            ball_y: Option<f32>,
            clear: bool,
        }

        // Same source, rotation, visible states and first/last polyline
        // vertices as OppCard. Treat border, ball glow and ties conservatively.
        fn picture(m: &PracticeMatch, r: Rect) -> Picture {
            let mut result = Picture::default();
            let Some(v) = m.field_view(1) else { return result };
            result.clear = v.balls.is_empty();
            let pixel = |p| (mini_map(r, p) - r.min).round();
            if let [ball] = v.balls.as_slice() { result.ball_y = Some(pixel(ball.pos).y); }
            let Some(b) = v.band else { return result };
            if !matches!(b.state, BandState::Slack | BandState::Taut | BandState::Holding | BandState::Overcharged) {
                return result;
            }
            let (Some(a), Some(z)) = (b.points.first(), b.points.last()) else { return result };
            let ends = [pixel(*a), pixel(*z)];
            if ends.iter().any(|&p| p.x < 1.0 || p.x > r.width() - 1.0
                || v.balls.iter().any(|ball| pixel(ball.pos).distance(p) <= 5.0)) { return result; }
            let left = ends[0].x.min(ends[1].x);
            let right = r.width() - ends[0].x.max(ends[1].x);
            if left.max(right) >= 7.0 && (left - right).abs() >= 4.0 {
                result.gap = Some(Gap { left: left > right, width: left.max(right) / r.width(), y: (ends[0].y + ends[1].y) * 0.5 / r.width() });
            }
            result
        }

        #[derive(Default, Debug)]
        struct Stats {
            wins: u32, catches: u32, true_returns: u32, returns: u32, eligible: u32, games: u32,
            launches: u32, reached: u32, crossed: u32, exposed_games: u32, goals: u32,
            wrong_serve: u32, drops: u32, snaps: u32, late: u32, conceded: u32,
            // Indices: Normal, turning, settled, widening, unwinding.
            requested: [f32; 5], delivered: [f32; 5], limited: [u32; 5],
            shadow_delivered: [f32; 5], shadow_requested: [f32; 5],
            at_edge: u32, mismatch_at_edge: u32, mismatch_limited: u32,
            pending: u32, early: u32, speed_diff: u32, charge_diff: u32, rate_diff: u32,
            max_speed_delta: f32, max_charge_delta: f32, max_rate_delta: f32,
            mismatches: u32, peak_hand: f32, peak_tilt_rate: f32, serve_losses: usize, serves: usize,
        }

        // The caller supplies only the quantized local held-ball position
        // and the gap seen at the catch, 250 ms ago. The card already
        // rotates the far field into the player's frame.
        fn aim(gap: Gap, ball: Vec2) -> Option<f32> {
            let x = if gap.left { gap.width * 0.5 } else { 1.0 - gap.width * 0.5 };
            let angle = (x - ball.x).atan2(4.0 - ball.y - gap.y);
            (angle.abs() <= 0.30).then_some(angle)
        }

        // Preserve the stock width and midpoint, including shrinking
        // insets near the walls. Rotate gradually and unwind after firing.
        #[derive(Clone, Default)]
        struct GripPath {
            angle: Option<f32>,
            previous: Option<[Vec2; 2]>,
            thumbs: Thumbs,
            // Only the archived reproduction may bypass the Normal limit.
            historical: bool,
            phase: usize,
            edge: bool,
            limited: bool,
        }

        impl GripPath {
            fn input(&mut self, raw: [Vec2; 2], target: Option<f32>, dt: f32, t: &Tunables,
                     vp: &Viewport, stats: &mut Stats) -> [Vec2; 2] {
                let steering = self.angle.is_some() || target.is_some();
                self.edge = false;
                self.limited = false;
                self.phase = if steering { 4 } else { 0 };
                let mut out = raw;
                let d = raw[1] - raw[0];
                let axis = d.normalize_or_zero();
                let base = (-axis.y).atan2(axis.x);
                if steering {
                    let last = self.angle.unwrap_or(base);
                    let turn = (target.unwrap_or(base) - last).clamp(-1.6 * dt, 1.6 * dt);
                    let angle = last + turn;
                    stats.peak_tilt_rate = stats.peak_tilt_rate.max(turn.abs() / dt);
                    self.angle = (target.is_some() || (angle - base).abs() > 1e-5).then_some(angle);
                    let a = raw[0] + axis * raw[0].x.min(t.band_offset) + Vec2::Y * t.band_lift;
                    let b = raw[1] - axis * (1.0 - raw[1].x).min(t.band_offset) + Vec2::Y * t.band_lift;
                    let mut mid = (a + b) * 0.5;
                    // A tilted stock shot can fit closer to the side than
                    // the straight comparator. Give both the same room for
                    // the full chord before converting to physical thumbs.
                    let radius = a.distance(b) * 0.5;
                    if target.is_some() {
                        self.phase = if 2.0 * radius > Difficulty::Normal.tuning().catch_width + 0.001 {
                            3
                        } else if turn.abs() > 1e-5 { 1 } else { 2 };
                        self.edge = mid.x - radius < t.band_x_min - 1e-6 || mid.x + radius > t.band_x_max + 1e-6;
                        if !self.historical {
                            mid.x = mid.x.clamp(t.band_x_min + radius, t.band_x_max - radius);
                        }
                    }
                    let half = Vec2::from_angle(-angle) * (a.distance(b) * 0.5);
                    out = twang_core::touches_for_ends(mid - half, mid + half, t);
                }
                self.thumbs.set_screen(vp.screen);
                self.thumbs.advance_clock(f64::from(dt));
                for (i, p) in out.iter_mut().enumerate() {
                    if let Some(prev) = self.previous {
                        let speed = p.distance(prev[i]) / dt;
                        stats.requested[self.phase] = stats.requested[self.phase].max(speed);
                        if steering || !self.historical {
                            if speed > 3.4 {
                                self.limited = true;
                                stats.limited[self.phase] += 1;
                            }
                            *p = prev[i] + (*p - prev[i]).clamp_length_max(3.4 * dt);
                        }
                    }
                    let screen = vp.to_screen(*p);
                    assert!(screen.x >= 0.0 && screen.x <= vp.screen.x && screen.y >= vp.field.min.y
                        && screen.y <= vp.screen.y && p.y >= 0.0 && p.y <= t.touch_zone_height());
                    let phase = if self.previous.is_some() { TouchPhase::Moved } else { TouchPhase::Started };
                    self.thumbs.touch(i as u64 + 1, phase, screen);
                }
                let points = self.thumbs.points();
                assert_eq!(points.len(), 2);
                for (i, p) in out.iter_mut().enumerate() {
                    *p = vp.to_field(points[i]);
                    if let Some(prev) = self.previous {
                        let actual = p.distance(prev[i]) / dt;
                        stats.peak_hand = stats.peak_hand.max(actual);
                        stats.delivered[self.phase] = stats.delivered[self.phase].max(actual);
                    }
                }
                self.previous = Some(out);
                out
            }
        }

        // Outcome-only scorer. Neither ball identities nor contact
        // coordinates feed back into the policy.
        #[derive(Default)]
        struct Scorer {
            fired: BTreeMap<BallId, Gap>,
            active: BTreeMap<BallId, Gap>,
            missed: std::collections::BTreeSet<BallId>,
        }

        impl Scorer {
            fn crossing(&mut self, id: BallId, x: f32, miss: bool, stats: &mut Stats) {
                let Some(gap) = self.active.remove(&id) else { return };
                stats.reached += 1;
                let distance = if gap.left { 1.0 - x } else { x };
                if distance <= gap.width { stats.crossed += 1; }
                if miss { self.missed.insert(id); }
            }

            fn observe(&mut self, m: &PracticeMatch, stats: &mut Stats) {
                let Some(s) = m.bots[0].session.sim() else { return };
                for e in m.rival_sample.diagnostic_frame.as_ref().unwrap() {
                    match e {
                        SessionEvent::BallArrived { ball } => {
                            self.missed.remove(ball);
                            self.active.remove(ball);
                            if let Some(gap) = self.fired.remove(ball) { self.active.insert(*ball, gap); }
                        }
                        SessionEvent::Field(FieldEvent::Caught { id, pos, .. } | FieldEvent::BandBounce { id, pos, .. }) =>
                            self.crossing(*id, pos.x, false, stats),
                        SessionEvent::Field(FieldEvent::GoalConceded { id, .. }) => {
                            if self.missed.remove(id) { stats.goals += 1; }
                        }
                        _ => {}
                    }
                }
                if !self.active.is_empty() {
                    let band = s.band_view();
                    for b in s.balls() {
                        if !b.is_held() && b.vel.y < 0.0 && b.pos.y <= (band.a.y + band.b.y) * 0.5 {
                            self.crossing(b.id, b.pos.x, true, stats);
                        }
                    }
                }
            }
        }
        struct Decision {
            gap: Gap,
            angle: f32,
            shadow: FieldSim,
            path: GripPath,
            fired: Option<(u64, f32, f32, f32)>,
            edge: bool,
            limited: bool,
            width_delta: [f32; 5],
        }

        fn play(seed: u64, hz: u64, vp: &Viewport, attack: bool, historical: bool, stats: &mut Stats) -> bool {
            let mut m = matchup(Rival::Wall, seed, Difficulty::Normal.tuning(), Rival::Wall.movement());
            let mut pilot = m.autopilot.take().unwrap();
            m.rival_sample.diagnostic_frame = Some(Vec::new());
            let rect = HudLayout::mini_field(HudLayout::new(vp, 1).cards[0]);
            assert_eq!(rect.size(), Vec2::new(31.0, 62.0));
            let mut path = GripPath { historical, ..GripPath::default() };
            let mut scorer = Scorer::default();
            let mut decision: Option<Decision> = None;
            let mut shadow_stats = Stats::default();
            let (mut last_y, mut exit) = (None::<f32>, None::<u64>);
            let (mut single, mut returning, mut holding) = (false, false, false);
            let mut candidate: Option<(u64, Gap, Vec2)> = None;
            let before = (stats.eligible, stats.crossed);
            let mut frame = 0u64;
            while !m.finished() && m.now() < 600_000 {
                frame += 1;
                let ms = frame * 1000 / hz - (frame - 1) * 1000 / hz;
                let now = m.now();
                let next = now + ms;
                let dt = ms as f32 / 1000.0;
                let picture = picture(&m, rect);
                // A single white dot exiting the bottom of the card followed
                // by one ball appearing at the top of our screen. Ambiguous
                // or concurrent entries keep Normal's choices.
                if last_y.is_some_and(|y| y >= rect.height() - 3.0) && picture.clear {
                    exit = Some(now);
                }
                last_y = picture.ball_y;
                let bot_dt = pilot.last.map_or(0.0, |prev| (next - prev) as f32 / 1000.0);
                pilot.last = Some(next);
                if let Some(s) = m.me().sim().filter(|_| matches!(m.me().phase(), ClientPhase::Countdown | ClientPhase::Playing)) {
                    let pixel = |p| vp.to_field(vp.to_screen(p).round());
                    let local = crate::game::FieldView::from_sim(s, m.render_lead(), Vec::new());
                    let visible = if let [b] = local.balls.as_slice() { Some(pixel(b.pos)) } else { None };
                    if !single && visible.is_some() {
                        returning = visible.unwrap().y > 1.7 && exit.take().is_some_and(|at| (200..=550).contains(&(now - at)));
                    }
                    single = visible.is_some();
                    if !single { returning = false; }
                    let caught = local.band.is_some_and(|b| b.state == BandState::Holding);
                    if caught && !holding {
                        stats.catches += 1;
                        if returning {
                            stats.returns += 1;
                            candidate = picture.gap.zip(visible).map(|(gap, pos)| (now, gap, pos));
                        }
                    }
                    holding = caught;
                    if !holding || !single { candidate = None; }
                    if let Some((at, gap, pos)) = candidate {
                        if now - at >= 250 {
                            candidate = None;
                            if let Some(angle) = aim(gap, pos) {
                                stats.eligible += 1;
                                decision = Some(Decision {
                                    gap, angle, shadow: s.clone(), path: path.clone(), fired: None,
                                    edge: false, limited: false, width_delta: [0.0; 5],
                                });
                            }
                        }
                    }
                    // Exactly one Normal draw stream per game. Replay its
                    // actual thumb schedule against the other tilt in a
                    // private clone. The shadow cannot change any choice.
                    let raw = pilot.bot.update(s, bot_dt);
                    let mut target = None;
                    if let Some(d) = &mut decision {
                        target = Some(if attack { d.angle } else { 0.0 });
                        let other = Some(if attack { 0.0 } else { d.angle });
                        let pair = d.path.input(raw, other, dt, s.tunables(), vp, &mut shadow_stats);
                        d.shadow.set_touches(&pair);
                        for e in d.shadow.step(dt) {
                            if let FieldEvent::Fired { speed, charge, widen_rate, .. } = e {
                                d.fired = Some((next, speed, charge, widen_rate));
                            }
                        }
                    }
                    let touches = path.input(raw, target, dt, s.tunables(), vp, stats);
                    if let Some(d) = &mut decision {
                        d.edge |= path.edge || d.path.edge;
                        d.limited |= path.limited || d.path.limited;
                    }
                    m.set_touches(&touches);
                }
                let events = m.step_ms(ms);
                if let (Some(d), Some(field)) = (&mut decision, m.me().sim()) {
                    let phase = path.phase.max(d.path.phase);
                    let delta = (field.band_view().width - d.shadow.band_view().width).abs();
                    d.width_delta[phase] = d.width_delta[phase].max(delta);
                }
                for ev in events {
                    match ev {
                        SessionEvent::Field(FieldEvent::Fired { id, speed, charge, widen_rate, .. }) => {
                            if let Some(d) = decision.take() {
                                stats.launches += 1;
                                stats.at_edge += u32::from(d.edge);
                                // Censor the comparison at the live release.
                                // Never infer a later shadow time or speed.
                                let mismatch = if let Some((time, v, q, rate)) = d.fired {
                                    let dv = (v - speed).abs();
                                    let dq = (q - charge).abs();
                                    let dr = (rate - widen_rate).abs();
                                    stats.early += u32::from(time < next);
                                    stats.speed_diff += u32::from(dv >= 0.01);
                                    stats.charge_diff += u32::from(dq >= 0.001);
                                    stats.rate_diff += u32::from(dr >= 0.01);
                                    stats.max_speed_delta = stats.max_speed_delta.max(dv);
                                    stats.max_charge_delta = stats.max_charge_delta.max(dq);
                                    stats.max_rate_delta = stats.max_rate_delta.max(dr);
                                    time != next || dv >= 0.01 || dq >= 0.001
                                } else {
                                    stats.pending += 1;
                                    true
                                };
                                if mismatch {
                                    stats.mismatches += 1;
                                    stats.mismatch_at_edge += u32::from(d.edge);
                                    stats.mismatch_limited += u32::from(d.limited);
                                    eprintln!("release historical={historical} seed={seed} hz={hz} gap={attack} phase={}/{} live=(ms={next},speed={speed},charge={charge},rate={widen_rate}) shadow={:?} max_width_delta={:?} edge={} limited={}",
                                        path.phase, d.path.phase, d.fired, d.width_delta, d.edge, d.limited);
                                }
                                if path.angle.is_none_or(|a| (a - if attack { d.angle } else { 0.0 }).abs() > 0.01) {
                                    stats.late += 1;
                                }
                                scorer.fired.insert(id, d.gap);
                            }
                        }
                        SessionEvent::Field(FieldEvent::Caught { id, .. }) => {
                            // Audit only, never used to choose the next input.
                            if m.rival_sample.serves[0].active.contains(&id) {
                                if returning { stats.wrong_serve += 1; }
                            } else {
                                stats.true_returns += 1;
                            }
                        }
                        SessionEvent::Field(FieldEvent::Dropped { .. }) => {
                            stats.drops += 1;
                            decision = None;
                        }
                        SessionEvent::Field(FieldEvent::Snapped { .. }) => {
                            stats.snaps += 1;
                            decision = None;
                        }
                        SessionEvent::Field(FieldEvent::GoalConceded { id, .. }) => {
                            stats.conceded += 1;
                            scorer.fired.remove(&id);
                        }
                        SessionEvent::BallArrived { ball } => { scorer.fired.remove(&ball); }
                        SessionEvent::Field(FieldEvent::BandBounce { id, .. }) => { scorer.fired.remove(&id); }
                        _ => {}
                    }
                }
                scorer.observe(&m, stats);
            }
            assert!(m.finished(), "preview timeout {seed}");
            for i in 0..5 {
                stats.shadow_delivered[i] = stats.shadow_delivered[i].max(shadow_stats.delivered[i]);
                stats.shadow_requested[i] = stats.shadow_requested[i].max(shadow_stats.requested[i]);
            }
            stats.peak_hand = stats.peak_hand.max(shadow_stats.peak_hand);
            stats.peak_tilt_rate = stats.peak_tilt_rate.max(shadow_stats.peak_tilt_rate);
            stats.games += u32::from(stats.eligible > before.0);
            stats.exposed_games += u32::from(stats.crossed > before.1);
            stats.serve_losses += m.rival_sample.serves[0].lost;
            stats.serves += m.rival_sample.serves[0].delivered;
            let win = m.me().results().unwrap().winner.expect("decisive duel") == m.my_slot();
            stats.wins += u32::from(win);
            win
        }

        // Historical evidence only. Explicit opt-in, disjoint from the
        // bounded candidate. Never pool these runs or count as a pass.
        #[test]
        #[ignore = "instrument the failed 58f04351 sample only, 200 development Duels"]
        fn rivals_wall_preview_failed_release_audit() {
            let vp = Viewport::new(Vec2::new(320.0, 480.0), 1.0, Insets::ZERO, HUD_H);
            let (mut straight, mut aimed) = (Stats::default(), Stats::default());
            for seed in 1001..=1100 {
                play(seed, 30, &vp, false, true, &mut straight);
                play(seed, 30, &vp, true, true, &mut aimed);
            }
            eprintln!("historical failure only straight={straight:?} gap={aimed:?}");
            assert_eq!((straight.wins, straight.launches, straight.mismatches), (17, 114, 23));
            assert_eq!((aimed.wins, aimed.launches, aimed.mismatches), (33, 110, 19));
        }

        #[test]
        #[ignore = "400 development Duels, two paired screen and frame-rate conditions"]
        fn rivals_wall_preview_gap() {
            for (w, h, hz) in [(320.0, 480.0, 30), (390.0, 844.0, 60)] {
                let vp = Viewport::new(Vec2::new(w, h), 1.0, Insets::ZERO, HUD_H);
                let (mut straight, mut aimed) = (Stats::default(), Stats::default());
                let mut changed = 0u32;
                for seed in 1001..=1100 {
                    let a = play(seed, hz, &vp, false, false, &mut straight);
                    let b = play(seed, hz, &vp, true, false, &mut aimed);
                    changed += u32::from(a != b);
                }
                let gain = (f64::from(aimed.wins) - f64::from(straight.wins)) / 100.0;
                let margin = 1.96 * ((f64::from(changed) - 100.0 * gain * gain) / 9900.0).sqrt();
                eprintln!("preview {w}x{h} {hz}Hz straight={straight:?} gap={aimed:?} gain={gain:.3} paired 95% [{:.3},{:.3}]",
                    gain - margin, gain + margin);
                for arm in [&straight, &aimed] {
                    assert!(arm.eligible > 0 && arm.reached > 0, "no usable preview shots");
                    assert_eq!(arm.wrong_serve, 0);
                    assert_eq!(arm.mismatches, 0, "release differs from matched shadow");
                    assert!(arm.peak_hand <= 3.401 && arm.peak_tilt_rate <= 1.601);
                }
            }
        }
    }

    fn duel(who: Rival, seed: u64, tuning: BotTuning, movement: Movement) -> (bool, RivalSample) {
        let mut m = matchup(who, seed, tuning, movement);
        while !m.finished() && m.now() < 600_000 {
            m.advance(1.0 / 60.0);
        }
        assert!(m.finished(), "{who:?} seed {seed} hit the ten minute bound");
        let winner = m.me().results().unwrap().winner.expect("decisive duel");
        (winner == m.my_slot(), m.rival_sample)
    }

    // One diagnostic run, on development seeds only. The observer reads
    // completed frames and never supplies input to either controller.
    mod diagnostic {
        use super::*;
        use std::collections::BTreeMap;
        use twang_core::{BallId, BandState, FieldEvent, FieldSim};

        #[derive(Default)]
        struct Trace {
            rows: BTreeMap<(&'static str, bool, &'static str), Totals>,
            goals: BTreeMap<(&'static str, &'static str), usize>,
            fires: usize,
            charge: f32,
            snaps: usize,
            unavailable: usize,
        }

        #[derive(Default)]
        struct Totals {
            n: usize,
            ms: u64,
            demand: f32,
            reach: f32,
            gap: f32,
            central: usize,
            covered: usize,
            follow: f32,
        }

        struct Arrival {
            class: &'static str,
            time: u64,
            center: f32,
            follow: f32,
            result: Option<&'static str>,
        }

        #[derive(Default)]
        struct Field {
            active: BTreeMap<BallId, Arrival>,
            launched: BTreeMap<BallId, f32>,
        }

        impl Field {
            fn observe(&mut self, other: &mut Self, totals: &mut Trace, client: &ClientSession,
                       events: &[SessionEvent], now: u64, follow: f32, idle_width: f32) {
                let Some(sim) = client.sim() else { return };
                let band = sim.band_view();
                let center = (band.a.x + band.b.x) * 0.5;
                for event in events {
                    if let SessionEvent::BallArrived { ball } = event {
                        let charge = other.launched.remove(ball).unwrap_or(0.0);
                        let Some(b) = sim.ball(*ball) else { totals.unavailable += 1; continue };
                        let class = if b.last_hitter.is_none() { "serve" }
                            else if b.vel.length() <= Rival::Sniper.tuning().catch_max_speed { "ordinary" }
                            else if charge >= 0.75 { "hard-charged" }
                            else { "fast" };
                        self.active.insert(*ball, Arrival { class, time: now, center, follow, result: None });
                    }
                    let SessionEvent::Field(ev) = event else { continue };
                    match *ev {
                        FieldEvent::BandBounce { id, pos, .. } | FieldEvent::Caught { id, pos, .. } => {
                            let kind = if matches!(ev, FieldEvent::Caught { .. }) { "catch" } else { "bounce" };
                            self.intercept(totals, sim, id, pos.x, now, idle_width, kind);
                            self.launched.remove(&id);
                        }
                        FieldEvent::Fired { id, charge, .. } => {
                            totals.fires += 1;
                            totals.charge += charge;
                            self.launched.insert(id, charge);
                        }
                        FieldEvent::Snapped { id } | FieldEvent::Dropped { id } => {
                            totals.snaps += 1;
                            if let Some(a) = self.active.get_mut(&id) { a.result = Some("snap/drop"); }
                        }
                        FieldEvent::GoalConceded { id, .. } => {
                            let reason = self.active.remove(&id).map_or(("unknown", "no arrival"),
                                |a| (a.class, a.result.unwrap_or("no crossing")));
                            *totals.goals.entry(reason).or_default() += 1;
                            self.launched.remove(&id);
                        }
                        FieldEvent::BallExited { id, .. } => { self.active.remove(&id); }
                        _ => {}
                    }
                }
                // For misses use the first sampled frame below the band.
                // Time resolution is one 60 Hz frame. This is geometry,
                // not a claim about the exact swept collision point.
                for b in sim.balls() {
                    if b.is_held() || b.vel.y >= 0.0 || b.pos.y > (band.a.y + band.b.y) * 0.5 { continue; }
                    let reason = match band.state {
                        BandState::Holding => "occupied",
                        BandState::None | BandState::Cooldown | BandState::Snapped => "offline",
                        _ if (b.pos.x - center).abs() > band.width * 0.5 + sim.tunables().ball_radius => "wide",
                        _ => "inside span",
                    };
                    self.intercept(totals, sim, b.id, b.pos.x, now, idle_width, reason);
                }
            }

            fn intercept(&mut self, totals: &mut Trace, sim: &FieldSim, id: BallId, x: f32,
                         now: u64, idle_width: f32, kind: &'static str) {
                let Some(a) = self.active.get_mut(&id) else { return };
                if a.result.is_some() { return; }
                a.result = Some(kind);
                let row = totals.rows.entry((a.class, a.follow > 0.0, kind)).or_default();
                let band = sim.band_view();
                let center = (band.a.x + band.b.x) * 0.5;
                let radius = sim.tunables().ball_radius;
                let half = band.width * 0.5 + radius;
                row.n += 1;
                row.ms += now - a.time;
                row.demand += ((x - a.center).abs() - half).max(0.0);
                row.reach += (center - a.center) * (x - a.center).signum();
                row.gap += ((x - center).abs() - half).max(0.0);
                row.central += usize::from((x - sim.tunables().field_w * 0.5).abs() <= idle_width * 0.5 + radius);
                row.covered += usize::from((x - center).abs() <= half);
                row.follow += a.follow;
            }
        }

        impl Trace {
            fn report(&self, side: &str) {
                eprintln!("{side} goals conceded {:?} fires={} mean_charge={:.3} snaps/drops={} unavailable={}",
                    self.goals, self.fires, self.charge / self.fires.max(1) as f32, self.snaps, self.unavailable);
                for ((class, recovery, kind), row) in &self.rows {
                    let n = row.n as f32;
                    eprintln!("{side} {class} recovery={recovery} {kind} n={} ms={:.1} demand={:.3} signed_reach={:.3} gap={:.3} central={} covered={} follow_s={:.3}",
                        row.n, row.ms as f32/n, row.demand/n, row.reach/n, row.gap/n, row.central, row.covered, row.follow/n);
                }
            }
        }

        #[test]
        #[ignore = "400 development Duels to diagnose where each side loses lives"]
        fn rivals_development_diagnostic() {
            for who in [Rival::Wall, Rival::Sniper] {
                for (arm, tuning) in [("control", Difficulty::Normal.tuning()), ("tactic", counter(who))] {
                    let (mut player, mut rival) = (Trace::default(), Trace::default());
                    let mut wins = 0;
                    for seed in 1001..=1100 {
                        let mut m = matchup(who, seed, tuning, who.movement());
                        m.rival_sample.diagnostic_frame = Some(Vec::new());
                        let (mut us, mut them) = (Field::default(), Field::default());
                        while !m.finished() && m.now() < 600_000 {
                            let events = m.advance(1.0 / 60.0);
                            let follow = m.rival.as_ref().unwrap().follow_remaining();
                            let idle = if who == Rival::Wall { 0.48 } else { 0.20 };
                            them.observe(&mut us, &mut rival, &m.bots[0].session,
                                m.rival_sample.diagnostic_frame.as_ref().unwrap(), m.now(), follow, idle);
                            us.observe(&mut them, &mut player, m.me(), &events, m.now(), 0.0, tuning.taut_width);
                        }
                        assert!(m.finished(), "{who:?} seed {seed} exceeded ten minutes");
                        let winner = m.me().results().unwrap().winner.expect("decisive duel");
                        wins += usize::from(winner == m.my_slot());
                    }
                    eprintln!("{who:?} {arm} player wins {wins}/100");
                    rival.report("rival");
                    player.report("player");
                }
            }
        }
    }

    // Diagnostic only. The original comparator and both controllers are
    // left intact. Run two additional paired arms with independent draws
    // per receiving episode, so catching more returns cannot reroll serves.
    mod returns_only {
        use super::*;
        use std::collections::BTreeMap;
        use twang_core::{BallId, FieldEvent, FieldSim};

        // BotController has no public retune-in-place API. Substitute only
        // tuning and (when starting an episode) the fresh generator in its
        // test checkpoint. Keep the generator's full u128 precision by
        // copying raw JSON tokens. Reject an unexpected schema or any
        // change to the rest of the checkpoint on round-trip.
        fn token<'a>(json: &'a str, key: &str) -> &'a str {
            let label = format!(r#""{key}":"#);
            assert_eq!(json.matches(&label).count(), 1);
            let value = json.split_once(&label).unwrap().1;
            let mut stream = serde_json::Deserializer::from_str(value).into_iter::<serde::de::IgnoredAny>();
            stream.next().unwrap().unwrap();
            &value[..stream.byte_offset()]
        }

        fn switch(bot: &mut BotController, tuning: BotTuning, stream: Option<u64>) {
            let mut state = serde_json::to_string(bot).unwrap();
            let template = serde_json::to_string(&BotController::with_tuning(tuning, stream.unwrap_or(0))).unwrap();
            for key in ["p", "rng"] {
                if key == "rng" && stream.is_none() { continue; }
                let old = token(&state, key);
                let new = token(&template, key);
                let label = format!(r#""{key}":"#);
                state = state.replacen(&format!("{label}{old}"), &format!("{label}{new}"), 1);
                assert_eq!(token(&state, key), new);
            }
            let next: BotController = serde_json::from_str(&state).unwrap();
            next.validate_checkpoint().unwrap();
            assert_eq!(serde_json::to_string(&next).unwrap(), state);
            *bot = next;
        }

        #[derive(Default, Debug)]
        struct Counts {
            returns: usize,
            lost_on_return: usize,
            unclassified: usize,
            concurrent: usize,
            switched: usize,
        }

        #[derive(Default)]
        struct Receiving {
            // Preserve the arrival classification through catch, hold,
            // fire and exit. A bounce changes last_hitter in the live sim.
            active: BTreeMap<BallId, bool>,
            // Link the player's outgoing response to the rival's actual
            // arrival by id, excluding shots made directly from a serve.
            exits: BTreeMap<BallId, bool>,
            charged: std::collections::BTreeSet<BallId>,
            serve_no: u64,
            return_no: u64,
            using_counter: bool,
        }

        impl Receiving {
            fn observe(&mut self, events: &[SessionEvent], sim: Option<&FieldSim>,
                       totals: &mut Counts, seed: u64) -> Option<u64> {
                let mut stream = None;
                for ev in events {
                    match ev {
                        SessionEvent::BallArrived { ball } => {
                            let hitter = sim.and_then(|s| s.ball(*ball)).map(|b| b.last_hitter);
                            let returned = hitter == Some(Some(1));
                            if returned {
                                totals.returns += 1;
                                self.return_no += 1;
                            } else if hitter == Some(None) {
                                self.serve_no += 1;
                            } else {
                                totals.unclassified += 1;
                            }
                            let busy = !self.active.is_empty();
                            self.charged.remove(ball);
                            self.active.insert(*ball, returned);
                            if busy { totals.concurrent += 1; }
                            // A concurrent return must not change a serve's
                            // generator. A new serve always takes precedence.
                            if !busy || !returned {
                                let ordinal = if returned { self.return_no } else { self.serve_no };
                                let tag = (ordinal << 1) | u64::from(returned);
                                stream = Some(seed ^ 0xA070 ^ tag.wrapping_mul(0x9e3779b97f4a7c15));
                            }
                        }
                        SessionEvent::Field(FieldEvent::GoalConceded { id, .. }) => {
                            totals.lost_on_return += usize::from(self.active.remove(id) == Some(true));
                        }
                        SessionEvent::Field(FieldEvent::Fired { id, charge, .. }) => {
                            if *charge >= 0.75 { self.charged.insert(*id); }
                        }
                        SessionEvent::Field(FieldEvent::BandBounce { id, .. }) => { self.charged.remove(id); }
                        SessionEvent::Field(FieldEvent::BallExited { id, .. }) => {
                            if self.active.remove(id) == Some(true) {
                                self.exits.insert(*id, self.charged.remove(id));
                            }
                        }
                        _ => {}
                    }
                }
                stream
            }
        }

        #[derive(Default)]
        struct Report {
            wins: u32,
            counts: Counts,
            responses: Shots,
            arm: Arm,
        }

        impl Report {
            fn play(&mut self, who: Rival, seed: u64, paired: bool, attack: bool) -> bool {
                let normal = Difficulty::Normal.tuning();
                let start = if attack && !paired { counter(who) } else { normal };
                self.play_from(who, seed, start, paired.then_some(attack))
            }

            fn play_from(&mut self, who: Rival, seed: u64, start: BotTuning, keyed: Option<bool>) -> bool {
                let normal = Difficulty::Normal.tuning();
                let mut m = matchup(who, seed, start, who.movement());
                let mut receiving = Receiving::default();
                m.rival_sample.diagnostic_frame = Some(Vec::new());
                while !m.finished() && m.now() < 600_000 {
                    let events = m.advance(1.0 / 60.0);
                    for ev in m.rival_sample.diagnostic_frame.as_ref().unwrap() {
                        let SessionEvent::BallArrived { ball } = ev else { continue };
                        let Some(charged) = receiving.exits.remove(ball) else { continue };
                        if let Some(field) = m.bots[0].session.sim() {
                            if let Some(b) = field.ball(*ball).filter(|b| b.last_hitter == Some(0)) {
                                self.responses.incoming(b.vel.length(), charged, field.tunables());
                                continue;
                            }
                        }
                        self.responses.missing += 1;
                    }
                    let stream = receiving.observe(&events, m.me().sim(), &mut self.counts, seed);
                    if let Some(attack) = keyed {
                        let active = &receiving.active;
                        let use_counter = attack && !active.is_empty() && active.values().all(|r| *r);
                        if use_counter { assert!(m.rival_sample.serves[0].active.is_empty()); }
                        if stream.is_some() || use_counter != receiving.using_counter {
                            // After the frame where the arrival became visible,
                            // before the first player decision about that ball.
                            let tuning = if use_counter { counter(who) } else { normal };
                            switch(&mut m.autopilot.as_mut().unwrap().bot, tuning, stream);
                            if use_counter && !receiving.using_counter { self.counts.switched += 1; }
                            receiving.using_counter = use_counter;
                        }
                    }
                }
                assert!(m.finished(), "{who:?} seed {seed} exceeded ten minutes");
                let won = m.me().results().unwrap().winner.expect("decisive duel") == m.my_slot();
                self.wins += u32::from(won);
                self.arm.add(who, &m.rival_sample, won);
                won
            }

            fn print(&self, who: Rival, arm: &str) {
                let player = &self.arm.serves[0];
                let rival = &self.arm.serves[1];
                let c = &self.counts;
                eprintln!("{who:?} {arm} same-id responses to actual returns {:?}", self.responses);
                eprintln!("{who:?} {arm}: W/L {}/{} player serve loss {}/{} ({:.4}), return loss {}/{} ({:.4}), rival serve loss {}/{} ({:.4}), unmatched arrivals player/rival {}/{}, unclassified {}, concurrent {}, counter periods {}, shots received by rival {:?}, exposed games {} wins {}",
                    self.wins, 100-self.wins, player.lost, player.delivered, player.rate(),
                    c.lost_on_return, c.returns, c.lost_on_return as f64 / c.returns as f64,
                    rival.lost, rival.delivered, rival.rate(), player.unobserved, rival.unobserved,
                    c.unclassified, c.concurrent, c.switched, self.arm.shots, self.arm.exposed_matches, self.arm.exposed_wins);
            }
        }

        #[test]
        #[ignore = "400 development Duels, change launch timing and pull only"]
        fn rivals_fire_only_diagnostic() {
            let normal = Difficulty::Normal.tuning();
            for (who, expected) in [(Rival::Wall, 15), (Rival::Sniper, 42)] {
                let tactic = counter(who);
                let fire = BotTuning {
                    fire_delay: tactic.fire_delay,
                    fire_rate: tactic.fire_rate,
                    ..normal
                };
                // Same match and player seeds as the original comparator.
                // Neither arm switches controllers or resets its generator.
                // After a different shot, rallies and later draws may diverge.
                let (mut control, mut launch) = (Report::default(), Report::default());
                let (mut gained, mut lost) = (0u32, 0u32);
                for seed in 1001..=1100 {
                    let a = control.play_from(who, seed, normal, None);
                    let b = launch.play_from(who, seed, fire, None);
                    gained += u32::from(!a && b);
                    lost += u32::from(a && !b);
                }
                control.print(who, "Normal");
                launch.print(who, "fire only");
                let gain = (f64::from(gained) - f64::from(lost)) / 100.0;
                let margin = 1.96 * ((f64::from(gained + lost) - 100.0 * gain * gain) / 9900.0).sqrt();
                eprintln!("{who:?} delay={} pull={} relevant arrivals {}/{} -> {}/{} paired gained={gained} lost={lost} delta={gain:.3} 95% [{:.3},{:.3}]",
                    fire.fire_delay, fire.fire_rate,
                    control.arm.shots.relevant(who), control.arm.shots.received,
                    launch.arm.shots.relevant(who), launch.arm.shots.received,
                    gain - margin, gain + margin);
                assert_eq!(control.wins, expected, "{who:?} Normal failed to reproduce");
                assert_eq!((control.counts.switched, launch.counts.switched), (0, 0));
            }
        }

        #[test]
        #[ignore = "1200 matched development Duels, diagnostic only"]
        fn rivals_normal_serves_return_tactics() {
            let mut reproduced = true;
            for (who, expected) in Rival::ALL.into_iter().zip([(15,21), (42,37), (42,71)]) {
                for paired in [false, true] {
                    let (mut control, mut tactic) = (Report::default(), Report::default());
                    let mut changed = 0_u32;
                    for seed in 1001..=1100 {
                        let a = control.play(who, seed, paired, false);
                        let b = tactic.play(who, seed, paired, true);
                        changed += u32::from(a != b);
                    }
                    if !paired { reproduced &= (control.wins, tactic.wins) == expected; }
                    control.print(who, if paired { "keyed Normal" } else { "original Normal" });
                    tactic.print(who, if paired { "keyed returns" } else { "original full tactic" });
                    let gain = (f64::from(tactic.wins) - f64::from(control.wins)) / 100.0;
                    let margin = 1.96 * ((f64::from(changed) - 100.0 * gain * gain) / 9900.0).sqrt();
                    eprintln!("{who:?} keyed={paired} gain={gain:.3} paired 95% [{:.3},{:.3}]",
                        gain - margin, gain + margin);
                }
            }
            assert!(reproduced, "original development comparison diverged");
        }
    }

    #[test]
    #[ignore = "2,400 synthetic local Duels, run explicitly in a dedicated slot"]
    fn rivals_seeded_styles_counters_and_normal_win_rates() {
        assert!(measure(1, 400, Rival::ALL.map(Rival::movement)), "one or more Rivals design limits missed");
    }

    #[test]
    #[ignore = "one held-out confirmation after freezing the candidate"]
    fn rivals_frozen_confirmation() {
        assert!(measure(401, 400, Rival::ALL.map(Rival::movement)), "one or more held-out limits missed");
    }

    #[test]
    #[ignore = "development only: nine fixed rows of 100 matched pairs per rival"]
    fn rivals_development_grid() {
        // Exactly 5,400 duels. Every row uses the same disjoint seeds.
        // R2 is descriptive on these smaller samples. Re-evaluate the
        // selected combination against Wall on both full sets.
        for i in 0..3 {
            for j in 0..3 {
                let row = [
                    Movement::Wall { slide: [0.20, 0.40, 0.70][i], recenter: [0.01, 0.04, 0.12][j], guard_lane: false },
                    Movement::Sniper { slide: [0.38, 0.72, 1.20][i], follow_seconds: [1.0, 2.5, 4.0][j], ready: None },
                    Movement::Rusher { stride: [0.15, 0.26, 0.40][i], lean_after: [0.55, 0.85, 1.15][j] },
                ];
                eprintln!("development row {} {row:?}", i * 3 + j + 1);
                let _ = measure(1001, 100, row);
            }
        }
    }

    #[test]
    #[ignore = "one predeclared comparison, 1000 development Duels"]
    fn rivals_ready_position_comparison() {
        // Four hundred baseline games, four hundred changed games and
        // two hundred for Rusher row 1 against the new Wall speed.
        eprintln!("baseline row 5");
        let _ = measure(1001, 100, [
            Movement::Wall { slide: 0.40, recenter: 0.04, guard_lane: false },
            Movement::Sniper { slide: 0.72, follow_seconds: 2.5, ready: None },
        ]);
        eprintln!("ready positions and provisional Rusher");
        let _ = measure(1001, 100, Rival::ALL.map(Rival::movement));
    }

    fn measure<const ROWS: usize>(first: u64, count: u64, movement: [Movement; ROWS]) -> bool {
        let n = count as f64;
        let mut wall_speed = 0.0;
        let mut passed = true;
        for (who, motion) in Rival::ALL.into_iter().zip(movement) {
            let mut sample = RivalSample::default();
            let (mut control, mut tactic) = (Arm::default(), Arm::default());
            let (mut normal, mut targeted, mut changed) = (0u32, 0u32, 0u32);
            for seed in first..first + count {
                let (baseline, contacts) = duel(who, seed, Difficulty::Normal.tuning(), motion);
                let (attack, attempt) = duel(who, seed, counter(who), motion);
                control.add(who, &contacts, baseline);
                tactic.add(who, &attempt, attack);
                if seed - first < 200 {
                    sample.caught += contacts.caught;
                    sample.reached += contacts.reached;
                    sample.returned += contacts.returned;
                    sample.speed += contacts.speed;
                }
                normal += u32::from(baseline);
                targeted += u32::from(attack);
                changed += u32::from(attack != baseline);
            }
            let catches = sample.caught as f64 / sample.reached as f64;
            let speed = sample.speed / sample.returned as f64;
            if who == Rival::Wall { wall_speed = speed; }
            let rival_rate = 1.0 - f64::from(normal) / n;
            let gain = (f64::from(targeted) - f64::from(normal)) / n;
            // Paired differences are -1, 0 or 1. The sum of squares is the number of discordant pairs.
            let margin = 1.96 * ((f64::from(changed) - n * gain * gain) / (n * (n - 1.0))).sqrt();
            let lower = gain - margin;
            let upper = gain + margin;
            let style = if who == Rival::Sniper { catches >= 0.5 } else { catches <= 0.15 };
            let r2 = style && speed.is_finite() && (who != Rival::Rusher || speed >= 1.25 * wall_speed);
            // All matched seeds stay in the win-rate calculation, including
            // those with no shots. A tactic must actually increase exposure.
            let exposure = tactic.share(who) > control.share(who)
                && tactic.exposed_matches > control.exposed_matches;
            for (name, arm) in [("control", &control), ("tactic", &tactic)] {
                for (side, s) in ["player", "rival"].into_iter().zip(&arm.serves) {
                    eprintln!("{who:?} {name} {side} serve losses {}/{} rate={:.4} unobserved arrivals={}",
                        s.lost, s.delivered, s.rate(), s.unobserved);
                }
            }
            eprintln!("{who:?} control {control:?} tactic {tactic:?} exposure increased={exposure}");
            let r3 = exposure && gain >= 0.15 && lower > 0.05;
            let r4 = (0.45..=0.75).contains(&rival_rate);
            eprintln!("{who:?} R2={r2} caught {}/{} speed {speed:.3} over {} returns; R3={r3} player {normal}->{targeted}/{count} gain {gain:.3} paired 95% [{lower:.3},{upper:.3}]; R4={r4} rival wins {rival_rate:.3}",
                sample.caught, sample.reached, sample.returned);
            passed &= r2 && r3 && r4;
        }
        passed
    }
}
