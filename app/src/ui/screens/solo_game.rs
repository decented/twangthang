//! The solo match screen: one body for a Climb level and for Endless.
//!
//! It runs a practice match (a real host and bot players over the loopback, see
//! `game::practice`) the way `game.rs` does, with the solo rules on top:
//!
//! * **Climb**: the level's bots, skill, balls, wells and bumpers (see
//!   [`crate::game::levels`]); a win is every bot out of lives (`MatchOver` with you as
//!   the winner); you lose when you are out. You start on the 3-star tier; every goal
//!   you concede is a slip that drops a tier (weaker bots, slower balls) and caps the
//!   stars you can get. The result goes to [`ClimbResultScreen`].
//! * **Endless**: a Duel against one bot at a time. Every goal you score raises the
//!   bot's skill, and so does time ([`endless_skill`]). Your three lives are
//!   counted here; the host's own lives ([`HOST_LIVES`], the most it allows) only
//!   decide when a bot is knocked out. Then a new challenger takes its place at
//!   the current skill, in a fresh match (so "the bot respawns forever"), and the
//!   score and the clock carry over. The run ends when your three lives are gone
//!   ([`EndlessResultScreen`]).
//!
//! This duplicates the parts of `GameScreen` it needs (input, countdown, scene
//! effects) rather than bending that screen, which also serves online matches.

use super::briefing::{match_goal, Briefing};
use super::climb::{ClimbMapScreen, ClimbResultScreen};
use super::endless::EndlessResultScreen;
use super::game::SceneStats;
use super::solo::SoloScreen;
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::cli::Options;
use crate::game::pilot::Pilot;
use crate::game::celebrate::paint_star;
use crate::game::challenge::ChallengeKind;
use crate::game::levels::MatchSpec;
use crate::game::rocks;
use crate::game::solo::{self, endless_level, endless_skill, stars_for, ENDLESS_LIVES, ENDLESS_START};
use crate::game::{FieldView, GameScene, PracticeMatch, StyledRoster};
use crate::haptics::Pulse;
use crate::render::color::{self, Rgba};
use crate::render::{Canvas, FrameParams};
use crate::ui::hud::{self, HudData, HudLayout, OppCard, HUD_H};
use crate::ui::{theme, widgets};
use egui::{Align2, Color32, Pos2};
use twang_core::{BandState, FieldEvent, Tunables, Vec2, MAX_SKILL};
use twang_session::host::SUDDEN_DEATH_AT_MS;
use twang_session::{ClientPhase, SessionEvent, Style};

/// Seconds the "level won / run over" banner shows before the result screen.
const OVER_HOLD: f32 = 2.0;
/// Lives the host gives each player in Endless: the most it accepts (1 to 9). A bot
/// that has conceded this many goals is replaced by a new challenger.
const HOST_LIVES: u32 = 9;

/// Which solo mode a match belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoloMode {
    /// Climb level `n` (1-based).
    Climb(usize),
    Endless,
}

/// How a match ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SoloEnd {
    Won,
    Lost,
    /// Endless: out of lives.
    RunOver,
}

/// What a finished Climb level gives the result screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClimbRun {
    pub level: usize,
    pub won: bool,
    /// Goals conceded (a challenge: slips).
    pub conceded: u32,
    pub ms: u32,
    /// Stars earned (0 for a loss): the tier it ended on.
    pub stars: u8,
    /// Which challenge it was, if it was one.
    pub challenge: Option<ChallengeKind>,
}

impl ClimbRun {
    /// A finished match: the stars follow the goals conceded.
    pub fn of_match(level: usize, won: bool, conceded: u32, ms: u32) -> ClimbRun {
        ClimbRun { level, won, conceded, ms, stars: if won { stars_for(conceded) } else { 0 }, challenge: None }
    }
}

/// What a finished Endless run gives the result screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EndlessRun {
    pub score: u32,
    pub peak_level: u32,
    pub secs: f32,
}

struct Popup {
    text: String,
    age: f32,
    color: Color32,
}

pub struct SoloGameScreen {
    mode: SoloMode,
    m: PracticeMatch,
    scene: GameScene,
    roster: StyledRoster,
    pilot: Option<Pilot>,
    view: Option<FieldView>,
    thumbs_field: Vec<Vec2>,
    last_beat: Option<u64>,
    go_flash: f32,
    t: f32,
    /// Climb: the card that says what to do, until Start is tapped.
    brief: Option<Briefing>,
    paused: bool,
    stats: SceneStats,
    /// Goals the bots scored on me.
    pub conceded: u32,
    /// Goals I scored (Endless score), over every bot of the run.
    pub goals: u32,
    /// Endless: goals and seconds from the bots already beaten (the host counts
    /// only the match it is running).
    banked_goals: u32,
    banked_secs: f32,
    /// Endless: bots knocked out so far.
    bots_beaten: u32,
    autoplay: bool,
    /// Endless: lives left of [`ENDLESS_LIVES`].
    lives_left: u8,
    /// Endless: highest "Lv N" so far.
    peak_level: u32,
    /// Set when the match is decided: the ending and the match time (ms) then.
    over: Option<(SoloEnd, u32)>,
    over_for: f32,
    popups: Vec<Popup>,
    level_flash: f32,
    /// Everything needed to start the same thing again (Restart).
    name: String,
    style: Style,
    /// My handicap in tenths (from the profile); the bots stay at 1.0.
    handicap: u8,
    tunables: Tunables,
    seed: u64,
    /// Climb: the level's match.
    spec: Option<MatchSpec>,
    /// Seconds the "a little easier now" note still shows.
    easier: f32,
    /// Measuring: play this tier whatever happens (slips are counted but change nothing).
    forced_slips: Option<u8>,
}

pub(super) fn seed_of(opts: &Options) -> u64 {
    opts.seed.unwrap_or_else(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1))
}

fn roster_of(m: &PracticeMatch) -> StyledRoster {
    let players = m.me().lobby().map(|l| l.players.iter().map(|p| (p.slot, p.name.clone(), p.style)).collect()).unwrap_or_default();
    StyledRoster { players }
}

/// Solo runs get the coming-and-going gravity wells but no dimension hole (nobody is
/// there to receive the copies). The core has no layout switch for it, but its
/// schedule has no hole when `hole_life` is 0, which the host's sanity check accepts as
/// "no hole".
pub fn without_hole(t: Tunables) -> Tunables {
    Tunables { hole_life: 0.0, ..t }
}

/// The tunables of a Climb match whose balls start at `speed` times the usual and where
/// everyone has `lives`. A slower start also lowers the floor on a ball's speed, or a ball
/// could never be slower than the usual start.
pub fn climb_tunables(base: &Tunables, lives: u32, speed: f32) -> Tunables {
    let mut t = without_hole(base.clone());
    t.lives = lives;
    t.respawn_speed = base.respawn_speed * speed;
    if speed < 1.0 {
        t.min_ball_speed = (base.min_ball_speed * speed).max(base.min_ball_speed * 0.3);
    }
    t
}

impl SoloGameScreen {
    /// Climb level `n` (1-based).
    pub fn climb(n: usize, name: &str, style: impl Into<Style>, handicap: u8, tunables: Tunables, opts: &Options) -> SoloGameScreen {
        Self::build(SoloMode::Climb(n), 1, 0.0, None, name, style.into(), handicap, tunables, seed_of(opts), opts, None)
    }

    /// Climb level `n`'s slot with another match in it (balance experiments).
    pub fn climb_with(n: usize, spec: MatchSpec, name: &str, style: impl Into<Style>, handicap: u8, tunables: Tunables, opts: &Options) -> SoloGameScreen {
        Self::build(SoloMode::Climb(n), 1, 0.0, None, name, style.into(), handicap, tunables, seed_of(opts), opts, Some(spec))
    }

    /// An Endless run.
    pub fn endless(name: &str, style: impl Into<Style>, handicap: u8, tunables: Tunables, opts: &Options) -> SoloGameScreen {
        let mut t = tunables;
        t.lives = HOST_LIVES;
        Self::build(SoloMode::Endless, 1, ENDLESS_START, None, name, style.into(), handicap, t, seed_of(opts), opts, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn build(mode: SoloMode, bots: usize, skill: f32, balls: Option<u8>, name: &str, style: Style, handicap: u8, tunables: Tunables, seed: u64, opts: &Options, spec_override: Option<MatchSpec>) -> SoloGameScreen {
        let tunables = without_hole(tunables);
        // A Climb match: the level says who plays, how fast the balls start, and what is on the field.
        let spec = match mode {
            SoloMode::Climb(n) => spec_override.or_else(|| solo::level(n).as_match().cloned()),
            SoloMode::Endless => None,
        };
        let (bots, skill, balls, run_tunables) = match &spec {
            Some(sp) => {
                let (skill, speed) = sp.at_slips(0);
                let t = climb_tunables(&tunables, sp.lives as u32, speed);
                // Bosses (Party) keep the host's ceil(alive / 2): one ball for four bots drags.
                (sp.bots as usize, skill, (sp.balls > 0).then_some(sp.balls), t)
            }
            None => (bots, skill, balls, tunables.clone()),
        };
        let mut m = PracticeMatch::with_balls(bots, skill, name, style, seed, run_tunables, balls);
        if let Some(sp) = &spec {
            let mut extras = sp.extras();
            rocks::dress(&mut extras, seed);
            m.set_field_extras(&extras);
        }
        m.set_my_handicap(handicap);
        if opts.autoplay {
            // A demo player who can win a few: sharper than an early Endless bot.
            m.set_autopilot_skill(MAX_SKILL);
        }
        m.start();
        let roster = roster_of(&m);
        let mut scene = GameScene::new(m.now() ^ 0x9E37);
        if let SoloMode::Climb(n) = mode {
            scene.set_accent(solo::Sector::of(n).accent());
        }
        SoloGameScreen {
            mode,
            scene,
            m,
            roster,
            pilot: opts.pilot.map(Pilot::new),
            view: None,
            thumbs_field: Vec::new(),
            last_beat: None,
            go_flash: 0.0,
            t: 0.0,
            brief: None,
            paused: false,
            stats: SceneStats::default(),
            conceded: 0,
            goals: 0,
            banked_goals: 0,
            banked_secs: 0.0,
            bots_beaten: 0,
            autoplay: opts.autoplay,
            lives_left: ENDLESS_LIVES,
            peak_level: 1,
            over: None,
            over_for: 0.0,
            popups: Vec::new(),
            level_flash: 0.0,
            name: name.to_string(),
            style,
            handicap,
            tunables,
            seed,
            spec,
            easier: 0.0,
            forced_slips: None,
        }
    }

    /// Endless: carry on as if `goals` and `secs` of an earlier bot were already
    /// banked (screenshots start a run part-way up the ramp).
    pub fn with_banked_run(mut self, goals: u32, secs: f32) -> SoloGameScreen {
        self.banked_goals = goals;
        self.banked_secs = secs;
        self.goals = goals;
        self.bots_beaten = 1;
        let skill = endless_skill(goals, secs);
        self.m.set_bot_skill(skill);
        self.peak_level = endless_level(skill);
        self
    }

    /// Hold everything behind a card that says what the level asks for, until Start is tapped
    /// (not when a script plays).
    pub fn briefed(mut self) -> SoloGameScreen {
        if let SoloMode::Climb(n) = self.mode {
            self.brief = (self.pilot.is_none() && !self.autoplay).then(|| Briefing::of(n));
        }
        self
    }

    /// Is the card still up?
    pub fn briefing(&self) -> bool {
        self.brief.is_some()
    }

    pub fn mode(&self) -> SoloMode {
        self.mode
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    pub fn set_paused(&mut self, on: bool) {
        self.paused = on;
    }

    pub fn practice(&self) -> &PracticeMatch {
        &self.m
    }

    pub fn ending(&self) -> Option<SoloEnd> {
        self.over.map(|(e, _)| e)
    }

    /// Endless: the bot's skill now.
    pub fn bot_skill(&self) -> f32 {
        self.m.skill()
    }

    pub fn lives_left(&self) -> u8 {
        match self.mode {
            SoloMode::Endless => self.lives_left,
            SoloMode::Climb(_) => self.m.me().match_state().and_then(|s| s.players.iter().find(|p| p.slot == self.m.my_slot())).map(|p| p.lives).unwrap_or(self.spec.as_ref().map_or(3, |s| s.lives)),
        }
    }

    pub fn peak_level(&self) -> u32 {
        self.peak_level
    }

    /// Start the same level / a fresh run again.
    pub fn restart(&self, opts: &Options) -> SoloGameScreen {
        let mut o = opts.clone();
        // A fixed seed would replay the identical match; a restart wants a new one.
        o.seed = Some(self.seed.wrapping_add(0x9E37_79B9));
        match self.mode {
            SoloMode::Climb(_) => Self::build(self.mode, 1, 0.0, None, &self.name, self.style, self.handicap, self.tunables.clone(), o.seed.unwrap(), &o, self.spec.clone()),
            SoloMode::Endless => Self::build(self.mode, 1, ENDLESS_START, None, &self.name, self.style, self.handicap, self.tunables.clone(), o.seed.unwrap(), &o, None),
        }
    }

    /// Where Leave and Back go.
    fn parent(&self) -> Box<dyn Screen> {
        match self.mode {
            SoloMode::Climb(n) => Box::new(ClimbMapScreen::focused(n)),
            SoloMode::Endless => Box::new(SoloScreen::new()),
        }
    }

    fn leave(&mut self, ctx: &mut Ctx) -> Transition {
        ctx.audio.set_hum(None);
        ctx.online.platform.set_keep_screen_on(false);
        Transition::To(self.parent())
    }

    /// Endless: milliseconds of the bots already beaten.
    fn banked_ms(&self) -> u32 {
        (self.banked_secs * 1000.0) as u32
    }

    fn build_view(&self) -> Option<FieldView> {
        let me = self.m.me();
        let sim = me.sim()?;
        Some(FieldView::from_sim(sim, self.m.render_lead(), me.incoming(self.m.now())))
    }

    fn my_state(&self) -> Option<twang_session::proto::PlayerState> {
        let slot = self.m.my_slot();
        self.m.host().match_state()?.players.into_iter().find(|p| p.slot == slot)
    }

    fn opponent_cards(&self) -> Vec<OppCard> {
        let me = self.m.me();
        let mine = self.m.my_slot();
        let Some(info) = me.start_info() else { return Vec::new() };
        let st = me.match_state();
        // Lane order (`opponents()`), then whoever is out.
        let mut order = me.opponents_of(mine);
        let out: Vec<_> = info.slots.iter().copied().filter(|&s| s != mine && !order.contains(&s)).collect();
        order.extend(out);
        order
            .into_iter()
            .map(|s| {
                let ps = st.and_then(|st| st.players.iter().find(|p| p.slot == s));
                // The bot's own field, not its network snapshot: a snapshot does not carry the
                // level's fixed bumpers and wells, and the ball would bounce off nothing.
                let view = self.m.field_view(s);
                let endless = self.mode == SoloMode::Endless;
                OppCard {
                    slot: s,
                    alive: ps.map(|p| p.alive).unwrap_or(true),
                    // Endless bots have as many lives as it takes: always full.
                    lives: if endless { ENDLESS_LIVES } else { ps.map(|p| p.lives.saturating_sub(self.bot_lives_spared())).unwrap_or(info.tunables.lives as u8) },
                    score: ps.map(|p| p.score).unwrap_or(0),
                    view,
                    watched: false,
                }
            })
            .collect()
    }

    fn hud_data(&self) -> HudData {
        let me = self.m.me();
        let mine = self.m.my_slot();
        let p = me.match_state().and_then(|st| st.players.iter().find(|p| p.slot == mine));
        let match_ms = me.match_time_ms(self.m.now());
        // Endless counts the whole run; the sudden-death warning is per match.
        let time_ms = match (self.mode, match_ms) {
            (SoloMode::Endless, Some(ms)) => Some(ms + self.banked_ms() as u64),
            (_, ms) => ms,
        };
        let (my_lives, max_lives, my_score) = match self.mode {
            SoloMode::Endless => (self.lives_left, ENDLESS_LIVES, self.goals),
            SoloMode::Climb(_) => {
                let lives = self.spec.as_ref().map_or(3, |s| s.lives);
                (p.map(|p| p.lives).unwrap_or(lives), lives, p.map(|p| p.score).unwrap_or(0))
            }
        };
        HudData {
            me: mine,
            my_lives,
            max_lives,
            my_score,
            alive: !me.is_ghost(),
            time_ms,
            sudden_death: match_ms.is_some_and(|t| t >= SUDDEN_DEATH_AT_MS),
            life_lost: self.scene.life_lost.value(),
            opponents: self.opponent_cards(),
        }
    }

    fn handle_input(&mut self, ctx: &mut Ctx) {
        let vp = ctx.viewport;
        let _ = ctx.thumbs.take_taps();
        if let (Some(pilot), Some(sim)) = (self.pilot.as_mut(), self.m.me().sim()) {
            let t = pilot.touches(sim, ctx.dt);
            self.thumbs_field = t.clone();
            self.m.set_touches(&t);
            return;
        }
        if self.m.autopilot() {
            self.thumbs_field.clear();
            return;
        }
        self.thumbs_field = ctx.thumbs.field_points(self.m.me().sim().is_some_and(|s| s.shard_hazard())).into_iter().map(|p| vp.to_field(p)).collect();
        let t = self.thumbs_field.clone();
        self.m.set_touches(&t);
    }

    fn countdown_beats(&mut self, ctx: &mut Ctx) {
        if let Some(ms) = self.m.me().countdown_ms(self.m.now()) {
            let n = ms.div_ceil(1000);
            if (1..=3).contains(&n) && self.last_beat != Some(n) {
                self.last_beat = Some(n);
                ctx.audio.play(Sfx::Count { n: n as u8 });
            }
        }
    }

    /// Endless: raise the bot's skill from goals and time, and say so.
    fn ramp(&mut self, ctx: &mut Ctx) {
        let secs = self.banked_secs + self.m.me().match_time_ms(self.m.now()).unwrap_or(0) as f32 / 1000.0;
        let goals = self.banked_goals + self.my_state().map(|p| p.score).unwrap_or(0);
        if goals > self.goals {
            let gained = goals - self.goals;
            self.goals = goals;
            ctx.audio.play(Sfx::Chirp);
            ctx.haptics.pulse(Pulse::Fire);
            self.popups.push(Popup { text: if gained > 1 { format!("+{gained}") } else { "+1".into() }, age: 0.0, color: color::player_egui(2) });
        }
        let skill = endless_skill(self.goals, secs);
        if (skill - self.m.skill()).abs() > 1e-6 {
            let before = endless_level(self.m.skill());
            self.m.set_bot_skill(skill);
            let after = endless_level(skill);
            self.peak_level = self.peak_level.max(after);
            if after > before {
                self.level_flash = 1.0;
                let ace = skill >= MAX_SKILL - 1e-4;
                self.popups.push(Popup {
                    text: if ace { "ACE!".into() } else { format!("LEVEL {after}") },
                    age: 0.0,
                    color: if ace { theme::DANGER } else { theme::GOLD },
                });
            }
        }
    }

    /// Endless: the bot is out of lives. A new challenger, at the skill the run has
    /// reached, in a fresh match; the score and the clock carry over.
    fn next_bot(&mut self, ctx: &mut Ctx) {
        let ms = self.m.me().match_time_ms(self.m.now()).unwrap_or(0);
        self.banked_secs += ms as f32 / 1000.0;
        self.banked_goals = self.goals;
        self.bots_beaten += 1;
        let skill = endless_skill(self.goals, self.banked_secs);
        let seed = self.seed.wrapping_add(self.bots_beaten as u64 * 7919);
        let mut m = PracticeMatch::with_bots(1, skill, &self.name, self.style, seed, self.tunables.clone());
        m.set_my_handicap(self.handicap);
        if self.autoplay {
            m.set_autopilot_skill(MAX_SKILL);
        }
        m.start();
        self.m = m;
        self.roster = roster_of(&self.m);
        self.view = None;
        self.last_beat = None;
        self.go_flash = 0.0;
        self.level_flash = 1.0;
        ctx.audio.set_hum(None);
        ctx.audio.play(Sfx::Whoosh);
        self.popups.push(Popup { text: "NEW CHALLENGER".into(), age: 0.0, color: theme::GOLD });
    }

    /// The rules' bookkeeping for one event: every ball conceded on this field costs
    /// a life (split-off halves included, one each); splits and fuses cost nothing.
    fn count_event(&mut self, ev: &SessionEvent) {
        // Once the level is decided, a ball still in the air costs nothing.
        if self.over.is_some() {
            return;
        }
        if let SessionEvent::Field(FieldEvent::GoalConceded { .. }) = ev {
            self.conceded += 1;
            if self.mode == SoloMode::Endless {
                self.lives_left = self.lives_left.saturating_sub(1);
            }
            if self.spec.is_some() && self.conceded <= 2 && self.forced_slips.is_none() {
                self.ease_tier();
            }
        }
    }

    /// Lives a bot has that this level does not give it: the host gives every player the same
    /// lives, and a level with `bot_lives` below `lives` calls the match won after that many goals.
    fn bot_lives_spared(&self) -> u8 {
        match (&self.spec, self.mode) {
            (Some(sp), SoloMode::Climb(_)) => sp.lives.saturating_sub(sp.bot_lives),
            _ => 0,
        }
    }

    /// Every bot has lost the lives its level gives it (a level with fewer bot lives than the host's).
    fn bots_are_out(&self) -> bool {
        let spared = self.bot_lives_spared();
        if spared == 0 {
            return false;
        }
        let Some(st) = self.m.host().match_state() else { return false };
        let mine = self.m.my_slot();
        let mut bots = st.players.iter().filter(|p| p.slot != mine).peekable();
        bots.peek().is_some() && bots.all(|p| !p.alive || p.lives <= spared)
    }

    /// Play the level on the tier after `slips` slips and stay there (balance measurements):
    /// the bots' skill and the ball speed are set now and never change.
    pub fn at_tier(mut self, slips: u8) -> SoloGameScreen {
        self.forced_slips = Some(slips.min(2));
        if let Some(sp) = &self.spec {
            let (skill, speed) = sp.at_slips(slips.min(2));
            self.m.set_bot_skill(skill);
            let t = climb_tunables(&self.tunables, sp.lives as u32, speed);
            let _ = self.m.set_tunables(t);
        }
        self
    }

    /// Let a bot of this skill play my side (balance measurements: a fixed "good player").
    pub fn with_reference_player(mut self, skill: f32) -> SoloGameScreen {
        self.m.set_autopilot_skill(skill);
        self
    }

    /// Goals I have scored so far in the match.
    pub fn my_score(&self) -> u32 {
        self.my_state().map_or(0, |p| p.score)
    }

    /// Stars still to be had on this level: 3 until the first goal conceded, then 2, then 1.
    pub fn stars_left(&self) -> u8 {
        if self.spec.is_some() {
            stars_for(self.conceded)
        } else {
            0
        }
    }

    /// A slip: the next tier down. The bots play a little weaker and the balls start a little slower.
    fn ease_tier(&mut self) {
        let Some(sp) = &self.spec else { return };
        let (skill, speed) = sp.at_slips(self.conceded.min(2) as u8);
        self.m.set_bot_skill(skill);
        let t = climb_tunables(&self.tunables, sp.lives as u32, speed);
        if let Err(e) = self.m.set_tunables(t) {
            log::warn!("climb: could not slow the balls: {e}");
        }
        self.easier = 2.6;
    }

    fn update_stats(&mut self, dt: f32, evs: &[SessionEvent]) {
        let s = &mut self.stats;
        s.since_goal += dt;
        for ev in evs {
            if let SessionEvent::Field(FieldEvent::GoalConceded { .. }) = ev {
                s.goals_conceded += 1;
                s.since_goal = 0.0;
            }
        }
        if let Some(v) = &self.view {
            let band = v.band.as_ref();
            if band.is_some_and(|b| b.state == BandState::Holding) {
                s.held_for += dt;
            } else {
                s.held_for = 0.0;
            }
            s.near_snap = band.map(|b| b.near_snap).unwrap_or(0.0);
            s.max_ball_speed = v.balls.iter().map(|b| b.vel.length()).fold(0.0, f32::max);
        }
    }

    /// The result screen for how this match ended.
    fn finish(&self, end: SoloEnd, ms: u32, ctx: &Ctx) -> Transition {
        // Progress is kept only for the standard rules: the developer panel's
        // tunables feed these modes, and a run on changed rules is not a record.
        let save = ctx.online.dev.tunables == Tunables::default();
        match self.mode {
            SoloMode::Climb(level) => Transition::To(Box::new(ClimbResultScreen::with_save(ClimbRun::of_match(level, end == SoloEnd::Won, self.conceded, ms), ctx.data_dir, ctx.opts, save))),
            SoloMode::Endless => Transition::To(Box::new(EndlessResultScreen::with_save(EndlessRun { score: self.goals, peak_level: self.peak_level, secs: ms as f32 / 1000.0 }, ctx.data_dir, save))),
        }
    }

    fn pause_menu(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let vp = ctx.viewport;
        let p = egui.layer_painter(egui::LayerId::background());
        p.rect_filled(egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(vp.screen.x, vp.screen.y)), 0.0, Color32::from_rgba_premultiplied(3, 4, 12, 225));
        let cx = vp.screen.x * 0.5;
        let cy = vp.screen.y * 0.42;
        widgets::spaced_text(&p, Pos2::new(cx, cy - 96.0), "PAUSED", theme::title(30.0), theme::TEXT, 3.0);
        widgets::centered_text(&p, cx, cy - 64.0, "The game waits for you.", theme::body(14.0), theme::TEXT_DIM, (vp.screen.x - 64.0).min(320.0));
        let bw = (vp.screen.x - 64.0).min(320.0);
        let resume = egui::Rect::from_center_size(Pos2::new(cx, cy + 20.0), egui::vec2(bw, 56.0));
        let restart = egui::Rect::from_center_size(Pos2::new(cx, cy + 90.0), egui::vec2(bw, 46.0));
        let leave = egui::Rect::from_center_size(Pos2::new(cx, cy + 148.0), egui::vec2(bw, 46.0));
        let mut out = Transition::None;
        widgets::screen_area(egui, "solo-pause", |ui| {
            if widgets::neon_button(ui, resume, "resume", "Resume", None, widgets::ButtonStyle::Primary(theme::ACCENT), true).clicked() {
                self.paused = false;
            }
            if widgets::neon_button(ui, restart, "restart", "Restart", None, widgets::ButtonStyle::Secondary(theme::GOLD), true).clicked() {
                ctx.audio.set_hum(None);
                out = Transition::To(Box::new(self.restart(ctx.opts)));
            }
            if widgets::neon_button(ui, leave, "leave-match", if matches!(self.mode, SoloMode::Climb(_)) { "Back to the map" } else { "Leave run" }, None, widgets::ButtonStyle::Secondary(theme::DANGER), true).clicked() {
                out = self.leave(ctx);
            }
        });
        out
    }

    /// The tint of the Endless "Lv N" pill, from cool to hot.
    fn level_hex(skill: f32) -> u32 {
        if skill >= MAX_SKILL - 1e-4 {
            0xff4d5e
        } else if skill >= 0.8 {
            0xff8a3d
        } else if skill >= 0.4 {
            0xfbbf24
        } else {
            0x22d3ee
        }
    }

    fn level_color(skill: f32) -> Color32 {
        color_u32(Self::level_hex(skill))
    }
}

impl Screen for SoloGameScreen {
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::Game
    }

    fn hud_height(&self) -> f32 {
        HUD_H
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        if self.brief.is_some() {
            ctx.thumbs.take_taps();
            return Transition::None;
        }
        let dt = ctx.dt.clamp(0.0, 0.1);
        self.t += dt;
        // My thumb offset runs on my field (a pilot or autopilot drives with the defaults).
        if self.pilot.is_none() && !self.m.autopilot() {
            self.m.me_mut().set_grip(ctx.profile.grip());
        }
        if self.paused {
            ctx.audio.set_hum(None);
            ctx.thumbs.take_taps();
            self.thumbs_field.clear();
            self.m.set_touches(&[]);
            return Transition::None;
        }
        self.handle_input(ctx);
        if self.t <= dt {
            ctx.online.platform.set_keep_screen_on(true);
        }
        let evs = self.m.advance(dt);
        if self.roster.players.is_empty() || evs.iter().any(|e| matches!(e, SessionEvent::LobbyChanged | SessionEvent::CountdownStarted)) {
            self.roster = roster_of(&self.m);
        }
        self.view = self.build_view();
        for ev in &evs {
            self.scene.on_event(ev, self.view.as_ref(), &self.roster, ctx.audio, ctx.haptics);
            match ev {
                SessionEvent::MatchStarted => {
                    ctx.audio.play(Sfx::Go);
                    self.go_flash = 1.0;
                }
                other => self.count_event(other),
            }
        }
        self.countdown_beats(ctx);
        self.go_flash = (self.go_flash - dt * 1.6).max(0.0);
        self.level_flash = (self.level_flash - dt * 1.4).max(0.0);
        self.easier = (self.easier - dt).max(0.0);
        for p in &mut self.popups {
            p.age += dt;
        }
        self.popups.retain(|p| p.age < 1.4);

        // The rules.
        let playing = *self.m.me().phase() == ClientPhase::Playing;
        let ms = self.m.me().match_time_ms(self.m.now()).unwrap_or(0).min(u32::MAX as u64) as u32;
        if self.over.is_none() {
            match self.mode {
                SoloMode::Endless => {
                    if playing {
                        self.ramp(ctx);
                    }
                    if self.lives_left == 0 {
                        self.over = Some((SoloEnd::RunOver, self.banked_ms() + ms));
                    } else if self.m.me().winner() == Some(Some(self.m.my_slot())) {
                        // The challenger is out.
                        self.ramp(ctx);
                        self.next_bot(ctx);
                    }
                }
                SoloMode::Climb(_) => {
                    let me = self.m.my_slot();
                    if let Some(w) = self.m.me().winner() {
                        self.over = Some((if w == Some(me) { SoloEnd::Won } else { SoloEnd::Lost }, ms));
                    } else if self.bots_are_out() {
                        // Every bot has lost all the lives this level gives it (fewer than the host's).
                        self.over = Some((SoloEnd::Won, ms));
                    } else if self.m.me().is_ghost() {
                        // Out of lives: the level is lost now, not when the bots finish.
                        self.over = Some((SoloEnd::Lost, ms));
                    }
                }
            }
            if let Some((end, _)) = self.over {
                ctx.audio.set_hum(None);
                if end == SoloEnd::Won {
                    ctx.audio.play(Sfx::Go);
                    ctx.haptics.pulse(Pulse::PowerFire);
                }
            }
        }
        // Hums: near-snap while holding, overcharge while charging or overcharged.
        let band = self.view.as_ref().and_then(|v| v.band.as_ref()).filter(|_| self.over.is_none());
        ctx.audio.set_band(band);
        self.scene.update(dt, self.view.as_ref(), &self.roster);
        ctx.backdrop.speed01 = self.scene.speed01;
        self.update_stats(dt, &evs);

        if let Some((end, at_ms)) = self.over {
            self.over_for += dt;
            if self.over_for >= OVER_HOLD {
                ctx.online.platform.set_keep_screen_on(false);
                return self.finish(end, at_ms, ctx);
            }
        }
        Transition::None
    }

    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let vp = ctx.viewport;
        if let Some(v) = self.view.take() {
            self.scene.draw(canvas, &vp, &v, &self.roster, &self.thumbs_field);
            self.view = Some(v);
        }
        let data = self.hud_data();
        let layout = HudLayout::new(&vp, data.opponents.len());
        hud::draw(canvas, &layout, &data, &self.roster, self.t);
        // Endless: a glow behind the Lv pill that flares on a level-up.
        if self.mode == SoloMode::Endless {
            let c = Vec2::new(vp.field.center().x, vp.field.min.y + 22.0);
            let col = Rgba::hex(Self::level_hex(self.m.skill()));
            canvas.soft_rect(c, Vec2::new(46.0, 13.0), 12.0, 12.0, col.intensity(0.25 + 0.7 * self.level_flash), 1.0);
        }
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        if let Some(b) = &self.brief {
            if b.show(egui, ctx) {
                ctx.audio.play(Sfx::UiTick);
                self.brief = None;
            }
            return Transition::None;
        }
        let vp = ctx.viewport;
        let p = egui.layer_painter(egui::LayerId::background());
        let data = self.hud_data();
        let layout = HudLayout::new(&vp, data.opponents.len());
        hud::text(&p, &layout, &data, &self.roster);
        let center = vp.field.center();
        let off = self.scene.offset();
        let fp = |f: Vec2| vp.to_screen(f) + off;

        // Mode label at the top of the field.
        match self.mode {
            SoloMode::Climb(n) => {
                let sector = solo::Sector::of(n);
                let col = color_u32(sector.accent());
                let label = match solo::boss_name(n) {
                    Some(b) => format!("BOSS · {}", b.to_uppercase()),
                    None => format!("{} · LEVEL {n}", sector.name()),
                };
                widgets::shadow_text(&p, Pos2::new(center.x, vp.field.min.y + 14.0), Align2::CENTER_CENTER, &label, theme::ui_bold(11.5), col);
                // The stars still to be had, in the corner: they go as goals are conceded.
                let left = self.stars_left() as usize;
                for i in 0..left {
                    paint_star(&p, Pos2::new(vp.field.max.x - 20.0 - i as f32 * 16.0, vp.field.min.y + 14.0), 6.5, true, theme::GOLD);
                }
                if self.easier > 0.0 {
                    let a = (self.easier / 0.6).min(1.0);
                    widgets::shadow_text(&p, Pos2::new(center.x, vp.field.min.y + 78.0), Align2::CENTER_CENTER, "A little easier now", theme::ui_bold(12.5), theme::GOLD.gamma_multiply(a));
                }
            }
            SoloMode::Endless => {
                let skill = self.m.skill();
                let col = Self::level_color(skill);
                let lvl = endless_level(skill);
                let text = if skill >= MAX_SKILL - 1e-4 { "ACE".to_string() } else { format!("Lv {lvl}") };
                let c = Pos2::new(center.x, vp.field.min.y + 22.0);
                let pop = 1.0 + 0.25 * self.level_flash;
                p.rect(egui::Rect::from_center_size(c, egui::vec2(92.0, 26.0)), 13.0, Color32::from_rgba_premultiplied(2, 3, 10, 215), egui::Stroke::new(1.2_f32, col), egui::StrokeKind::Inside);
                p.text(c + egui::vec2(0.0, 1.0), Align2::CENTER_CENTER, text, theme::numbers(16.0 * pop), col);
            }
        }

        // Lane names, as in a match.
        if let Some(v) = &self.view {
            hud::lane_labels(&p, v, &self.roster, &|f| fp(f));
        }

        // Countdown / GO.
        let now = self.m.now();
        if let Some(ms) = self.m.me().countdown_ms(now) {
            let n = ms.div_ceil(1000).clamp(1, 3);
            let frac = (ms % 1000) as f32 / 1000.0;
            let pop = 1.0 + 0.25 * frac * frac;
            let a = (0.35 + frac).min(1.0);
            widgets::shadow_text(&p, Pos2::new(center.x, center.y - 30.0), Align2::CENTER_CENTER, &n.to_string(), theme::title(110.0 * pop), theme::TEXT.gamma_multiply(a));
            let sub = match self.mode {
                SoloMode::Climb(n) => match solo::boss_name(n) {
                    Some(b) => b.to_uppercase(),
                    None => format!("LEVEL {n}"),
                },
                SoloMode::Endless => "ENDLESS".to_string(),
            };
            p.text(Pos2::new(center.x, center.y + 50.0), Align2::CENTER_CENTER, sub, theme::ui_bold(16.0), theme::TEXT_DIM);
            // What it takes, for a retry too (which has no card in front).
            if let SoloMode::Climb(n) = self.mode {
                widgets::centered_text(&p, center.x, center.y + 68.0, &match_goal(n), theme::ui_medium(14.0), theme::TEXT, (vp.screen.x - 64.0).min(320.0));
            }
        } else if self.go_flash > 0.0 {
            let a = self.go_flash;
            widgets::shadow_text(&p, Pos2::new(center.x, center.y - 30.0), Align2::CENTER_CENTER, "GO!", theme::title(96.0 * (1.0 + (1.0 - a) * 0.3)), color::player_egui(2).gamma_multiply(a));
        }

        // Popups: +1 for a goal, LEVEL N.
        for pop in &self.popups {
            let k = (pop.age / 1.4).clamp(0.0, 1.0);
            let a = (1.0 - k * k).clamp(0.0, 1.0);
            let y = vp.field.min.y + 80.0 - k * 40.0;
            let size = if pop.text.starts_with('+') { 34.0 } else { 26.0 };
            widgets::shadow_text(&p, Pos2::new(center.x, y), Align2::CENTER_CENTER, &pop.text, theme::title(size), pop.color.gamma_multiply(a));
        }

        // Match over banner.
        if let Some((end, _)) = self.over {
            let a = (self.over_for / 0.3).min(1.0);
            let (title, col) = match end {
                SoloEnd::Won => ("LEVEL CLEARED", theme::GOLD),
                SoloEnd::Lost => ("DEFEATED", theme::DANGER),
                SoloEnd::RunOver => ("RUN OVER", theme::TEXT),
            };
            let r = egui::Rect::from_center_size(Pos2::new(center.x, center.y), egui::vec2(vp.screen.x, 120.0));
            p.rect_filled(r, 0.0, Color32::from_rgba_premultiplied(3, 4, 12, (200.0 * a) as u8));
            widgets::spaced_text(&p, Pos2::new(center.x, center.y - 8.0), title, theme::title(34.0), col.gamma_multiply(a), 3.0);
            let sub = match (self.mode, end) {
                (SoloMode::Endless, _) => format!("{} goal{} · reached Lv {}", self.goals, if self.goals == 1 { "" } else { "s" }, self.peak_level),
                (_, SoloEnd::Won) => match self.conceded {
                    0 => "Flawless".to_string(),
                    1 => "Conceded 1".to_string(),
                    n => format!("Conceded {n}"),
                },
                _ => "Try again".to_string(),
            };
            p.text(Pos2::new(center.x, center.y + 30.0), Align2::CENTER_CENTER, sub, theme::ui_bold(16.0), theme::TEXT_DIM.gamma_multiply(a));
        }
        if self.paused {
            return self.pause_menu(egui, ctx);
        }
        Transition::None
    }

    /// System Back opens the pause menu; Back again resumes.
    fn back(&mut self, ctx: &mut Ctx) -> Transition {
        if self.brief.is_some() {
            return self.leave(ctx);
        }
        self.paused = !self.paused;
        Transition::None
    }

    fn holds_link_prompts(&self) -> bool {
        true
    }

    fn release(&mut self, ctx: &mut Ctx) {
        ctx.audio.set_hum(None);
        ctx.online.platform.set_keep_screen_on(false);
    }

    fn frame_params(&self) -> FrameParams {
        FrameParams { flash: self.scene.flash_params(), ..FrameParams::default() }
    }

    fn stage_stats(&self) -> Option<SceneStats> {
        Some(self.stats)
    }
}

fn color_u32(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::pilot::PilotMode;
    use crate::game::solo::SoloProgress;
    use crate::ui::screens::test_support::{temp_dir, Harness};

    /// Run `s` on a virtual clock until it hands over to another screen (or `secs` pass).
    fn run(s: &mut SoloGameScreen, h: &mut Harness, secs: f32) -> Option<Box<dyn Screen>> {
        let dt = 1.0 / 30.0;
        let mut t = 0.0;
        while t < secs {
            if let Transition::To(n) = s.update(&mut h.ctx(dt, 0.0)) {
                return Some(n);
            }
            t += dt;
        }
        None
    }

    fn harness(tag: &str, seed: u64, autoplay: bool) -> Harness {
        let mut h = Harness::new();
        h.data_dir = temp_dir(tag);
        h.opts.autoplay = autoplay;
        h.opts.seed = Some(seed);
        h
    }

    /// The developer panel's tunables feed Climb and Endless: with any of them
    /// changed, a finished run is shown but neither level progress nor an Endless
    /// best is saved; with the defaults both are.
    #[test]
    fn changed_developer_tunables_keep_climb_and_endless_from_saving_progress() {
        let mut h = harness("devrules", 1, false);
        let opts = h.opts.clone();
        let climb = SoloGameScreen::climb(1, "Me", 0, 10, Tunables::default(), &opts);
        let mut endless = SoloGameScreen::endless("Me", 0, 10, Tunables::default(), &opts);
        endless.goals = 5;
        endless.peak_level = 3;
        h.online.dev.tunables.lives += 6;
        let _ = climb.finish(SoloEnd::Won, 30_000, &h.ctx(0.0, 0.0));
        let _ = endless.finish(SoloEnd::RunOver, 30_000, &h.ctx(0.0, 0.0));
        assert_eq!(SoloProgress::load_or_default(&h.data_dir), SoloProgress::default(), "changed rules save nothing");
        // The control: the same runs on the standard rules are kept.
        h.online.dev.tunables = Tunables::default();
        let _ = climb.finish(SoloEnd::Won, 30_000, &h.ctx(0.0, 0.0));
        let _ = endless.finish(SoloEnd::RunOver, 30_000, &h.ctx(0.0, 0.0));
        let p = SoloProgress::load_or_default(&h.data_dir);
        let _ = std::fs::remove_dir_all(&h.data_dir);
        assert!(p.level_record(1).best_ms.is_some(), "the win on standard rules is kept");
        assert_eq!(p.endless.best_score, 5);
    }

    /// The demo player (a bot on the band) wins level 1 about half the time, so look
    /// for a seed where it does: the rules around a win are what is tested.
    #[test]
    fn climb_level_one_is_won_by_a_good_player_and_unlocks_level_two() {
        for seed in 1..=40u64 {
            let mut h = harness("climb1", seed, true);
            let mut s = SoloGameScreen::climb(1, "Me", 0, 10, Tunables::default(), &h.opts.clone());
            assert_eq!(s.mode(), SoloMode::Climb(1));
            assert_eq!(s.practice().bot_count(), 1);
            assert!((s.practice().skill() - solo::level(1).as_match().unwrap().skill).abs() < 1e-6);
            let next = run(&mut s, &mut h, 900.0).expect("level 1 ends");
            assert_eq!(next.kind(), ScreenKind::SoloResult);
            let p = SoloProgress::load_or_default(&h.data_dir);
            let _ = std::fs::remove_dir_all(&h.data_dir);
            if s.ending() != Some(SoloEnd::Won) {
                assert_eq!(p, SoloProgress::default(), "a loss saves nothing");
                continue;
            }
            assert_eq!(p.level_record(1).stars, solo::stars_for(s.conceded));
            assert!(p.level_record(1).best_ms.is_some_and(|ms| ms > 1000));
            assert!(p.unlocked(2) && !p.unlocked(3));
            return;
        }
        panic!("no seed in 1..=40 won level 1");
    }

    /// A split makes two balls out of one: each costs its own life when conceded,
    /// and splitting or fusing costs none.
    #[test]
    fn a_split_ball_costs_a_life_like_any_other() {
        let h = harness("split", 3, false);
        let mut s = SoloGameScreen::endless("Me", 0, 10, Tunables::default(), &h.opts);
        let lives = s.lives_left();
        let ev = |e: FieldEvent| SessionEvent::Field(e);
        let child = twang_core::split_id(0, 0);
        s.count_event(&ev(FieldEvent::Split { parent: 1, child, family: 1, pos: Vec2::ZERO }));
        s.count_event(&ev(FieldEvent::Fused { kept: 1, gone: child, pos: Vec2::ZERO }));
        s.count_event(&ev(FieldEvent::Overcharged { on: true }));
        assert_eq!((s.lives_left(), s.conceded), (lives, 0));
        s.count_event(&ev(FieldEvent::GoalConceded { id: 1, last_hitter: None }));
        s.count_event(&ev(FieldEvent::GoalConceded { id: child, last_hitter: Some(1) }));
        assert_eq!(s.lives_left(), lives - 2);
        assert_eq!(s.conceded, 2);
    }

    #[test]
    fn climb_serves_the_levels_ball_count_and_endless_leaves_it_to_the_host() {
        let h = harness("balls", 3, true);
        for (lvl, want) in [(1usize, Some(1u8)), (14, Some(1)), (29, Some(1)), (31, Some(2)), (39, Some(3)), (55, Some(3)), (10, None), (40, None), (60, None)] {
            let s = SoloGameScreen::climb(lvl, "Me", 0, 10, Tunables::default(), &h.opts);
            assert_eq!(s.practice().host().config().initial_balls, want, "level {lvl}");
        }
        let s = SoloGameScreen::endless("Me", 0, 10, Tunables::default(), &h.opts);
        assert_eq!(s.practice().host().config().initial_balls, None);
    }

    #[test]
    fn a_boss_level_is_a_party_with_the_levels_bots() {
        let h = harness("boss", 3, true);
        for (lvl, bots) in [(10usize, 2usize), (20, 3), (30, 3), (40, 4), (50, 4), (60, 5)] {
            let s = SoloGameScreen::climb(lvl, "Me", 0, 10, Tunables::default(), &h.opts);
            assert_eq!(s.practice().bot_count(), bots, "level {lvl}");
            assert_eq!(s.practice().host().player_count(), bots + 1);
            assert!((s.practice().skill() - solo::level(lvl).as_match().unwrap().skill).abs() < 1e-6);
            assert_eq!(s.lives_left(), 3, "everybody starts with the level's three lives");
        }
    }

    #[test]
    fn losing_a_level_changes_no_progress() {
        let mut h = harness("loss", 4, false);
        h.opts.pilot = Some(PilotMode::Idle);
        let mut s = SoloGameScreen::climb(30, "Me", 0, 10, Tunables::default(), &h.opts.clone());
        let next = run(&mut s, &mut h, 900.0).expect("an idle player is knocked out");
        assert_eq!(next.kind(), ScreenKind::SoloResult);
        assert_eq!(s.ending(), Some(SoloEnd::Lost));
        assert!(s.conceded >= 3);
        assert_eq!(SoloProgress::load_or_default(&h.data_dir), SoloProgress::default());
        let _ = std::fs::remove_dir_all(&h.data_dir);
    }

    #[test]
    fn endless_ramps_replaces_the_bot_and_ends_after_three_lives() {
        let mut h = harness("endless", 1, true);
        let mut s = SoloGameScreen::endless("Me", 0, 10, Tunables::default(), &h.opts.clone());
        assert_eq!(s.practice().host().player_count(), 2);
        assert!((s.bot_skill() - solo::ENDLESS_START).abs() < 1e-6);
        let next = run(&mut s, &mut h, 3600.0).expect("an Endless run ends when the lives are gone");
        assert_eq!(next.kind(), ScreenKind::SoloResult);
        assert_eq!(s.ending(), Some(SoloEnd::RunOver));
        assert_eq!(s.lives_left(), 0);
        assert_eq!(s.conceded, 3);
        // The skill followed the ramp, and the best was saved.
        assert!(s.peak_level() >= 1);
        let p = SoloProgress::load_or_default(&h.data_dir);
        assert_eq!(p.endless.best_score, s.goals);
        assert_eq!(p.endless.peak_level, s.peak_level());
        let _ = std::fs::remove_dir_all(&h.data_dir);
    }

    /// Climb and Endless get the wells but no dimension hole: the field
    /// the run plays has wells at some moment and never a hole.
    #[test]
    fn solo_runs_have_wells_and_no_dimension_hole() {
        let mut h = harness("nohole", 3, true);
        for mut s in [
            SoloGameScreen::climb(11, "Me", 0, 10, Tunables::default(), &h.opts.clone()),
            SoloGameScreen::endless("Me", 0, 10, Tunables::default(), &h.opts.clone()),
        ] {
            // Play while the run lasts, watching the field's own hole all the way; each
            // bot is its own match, so a run rarely reaches 160 s on one clock, and the
            // schedule is also read out to 20 minutes below (160 s was the first hole
            // opening of the old fallback for a refused `hole_life == 0`).
            let mut wells = false;
            for k in 0..(170 * 30) {
                if !s.update(&mut h.ctx(1.0 / 30.0, 0.0)).is_none() {
                    break;
                }
                if k % 10 == 0 {
                    let sim = s.practice().me().sim().expect("the match has started");
                    wells |= !sim.wells().is_empty();
                    assert!(sim.hole().is_none(), "a hole at {} s", sim.time());
                }
            }
            let sim = s.practice().me().sim().expect("the match has started");
            for k in 0..2400 {
                let t = k as f64 * 0.5;
                wells |= !sim.wells_at(t).is_empty();
                assert!(sim.hole_at(t).is_none(), "a hole at {t} s");
            }
            assert_eq!(sim.tunables().hole_life, 0.0, "the host used the solo tunables, not its defaults");
            assert!(wells, "gravity wells come and go in a solo run");
        }
        let _ = std::fs::remove_dir_all(&h.data_dir);
    }

    /// The host allows at most 9 lives, so a bot that has conceded 9 goals is
    /// replaced by a new one and the run goes on with the score intact.
    #[test]
    fn endless_replaces_a_knocked_out_bot_and_keeps_the_score() {
        let mut h = harness("respawn", 11, true);
        let mut s = SoloGameScreen::endless("Me", 0, 10, Tunables::default(), &h.opts.clone());
        let dt = 1.0 / 30.0;
        let mut t = 0.0;
        while s.bots_beaten == 0 && t < 3600.0 {
            // Keep the player alive: the point is the bot's replacement.
            s.lives_left = ENDLESS_LIVES;
            if let Transition::To(_) = s.update(&mut h.ctx(dt, 0.0)) {
                panic!("the run ended");
            }
            t += dt;
        }
        assert_eq!(s.bots_beaten, 1, "the bot is knocked out after {t:.0} s");
        // Only goals you were the last to touch count for you, so a bit under nine.
        assert!(s.goals >= 1, "goals {}", s.goals);
        let skill_then = s.bot_skill();
        assert!((skill_then - endless_skill(s.goals, s.banked_secs)).abs() < 0.021, "the new challenger starts at the ramped skill: {skill_then}");
        assert!(skill_then > solo::ENDLESS_START + 0.2, "and it has climbed: {skill_then}");
        // A fresh match is running, and the score carried over.
        assert_eq!(s.practice().host().player_count(), 2);
        let before = s.goals;
        for _ in 0..(30 * 10) {
            s.lives_left = ENDLESS_LIVES;
            let _ = s.update(&mut h.ctx(dt, 0.0));
        }
        assert!(s.goals >= before);
        let _ = std::fs::remove_dir_all(&h.data_dir);
    }

    /// A level's fixtures are on every field of the match, and Orbit has no wells at all.
    #[test]
    fn a_level_puts_its_wells_and_bumpers_on_every_field() {
        let mut h = harness("fixtures", 3, true);
        let secs = |s: &mut SoloGameScreen, h: &mut Harness| {
            for _ in 0..(30 * 5) {
                let _ = s.update(&mut h.ctx(1.0 / 30.0, 0.0));
            }
        };
        // Orbit: no wells, ever.
        let mut s = SoloGameScreen::climb(2, "Me", 0, 10, Tunables::default(), &h.opts.clone());
        secs(&mut s, &mut h);
        let sim = s.practice().me().sim().expect("started");
        assert!(sim.extras().no_schedule && sim.extras().bumpers.is_empty());
        for k in 0..2400 {
            assert!(sim.wells_at(k as f64 * 0.5).is_empty(), "a well at {} s", k as f64 * 0.5);
        }
        // Singularity: a bumper, and wells that come and go.
        let mut s = SoloGameScreen::climb(21, "Me", 0, 10, Tunables::default(), &h.opts.clone());
        secs(&mut s, &mut h);
        let m = solo::level(21).as_match().unwrap().clone();
        let there: Vec<_> = s
            .practice()
            .me()
            .sim()
            .unwrap()
            .extras()
            .bumpers
            .iter()
            .map(|b| (b.pos, b.radius, b.path))
            .collect();
        assert_eq!(
            there,
            m.bumpers
                .iter()
                .map(|b| (b.pos, b.radius, b.path))
                .collect::<Vec<_>>()
        );
        assert!(!s.practice().me().sim().unwrap().extras().no_schedule);
        // Event Horizon: fixed wells, three bumpers.
        let mut s = SoloGameScreen::climb(52, "Me", 0, 10, Tunables::default(), &h.opts.clone());
        secs(&mut s, &mut h);
        let sim = s.practice().me().sim().unwrap();
        assert_eq!((sim.extras().wells.len(), sim.extras().bumpers.len()), (2, 3));
        assert_eq!(sim.wells_at(0.0).len(), 2);
        let _ = std::fs::remove_dir_all(&h.data_dir);
    }

    /// Every goal conceded is a slip: a star fewer, a tier down. The bots play a little
    /// worse and the balls start a little slower, by the level's own steps.
    #[test]
    fn conceding_a_goal_drops_a_tier_and_eases_the_match() {
        let h = harness("tiers", 3, true);
        let mut s = SoloGameScreen::climb(24, "Me", 0, 10, Tunables::default(), &h.opts.clone());
        let m = solo::level(24).as_match().unwrap().clone();
        let base = Tunables::default().respawn_speed;
        assert_eq!(s.stars_left(), 3);
        assert!((s.practice().skill() - m.skill).abs() < 1e-6);
        assert!((s.practice().host().config().tunables.respawn_speed - base * m.ball_speed).abs() < 1e-5);
        let lost = |s: &mut SoloGameScreen| s.count_event(&SessionEvent::Field(FieldEvent::GoalConceded { id: 1, last_hitter: None }));
        lost(&mut s);
        assert_eq!(s.stars_left(), 2);
        let (sk, sp) = m.at_slips(1);
        assert!((s.practice().skill() - sk).abs() < 1e-6 && (m.skill - sk - 0.08).abs() < 1e-5);
        assert!((s.practice().host().config().tunables.respawn_speed - base * sp).abs() < 1e-5);
        lost(&mut s);
        assert_eq!(s.stars_left(), 1);
        let (sk2, sp2) = m.at_slips(2);
        assert!((s.practice().skill() - sk2).abs() < 1e-6 && sp2 < sp);
        // The third goal is the last life: the tier does not go lower than one star.
        lost(&mut s);
        assert_eq!(s.stars_left(), 1);
        assert!((s.practice().skill() - sk2).abs() < 1e-6);
        // Endless has no tiers.
        let e = SoloGameScreen::endless("Me", 0, 10, Tunables::default(), &h.opts);
        assert_eq!(e.stars_left(), 0);
    }

    /// The slip eases the *next* serve: the host spawns a replacement a second after the goal
    /// (`RESPAWN_DELAY_MS`), after the screen has set the slower tunables, so the first ball
    /// after a slip is already 5% slower. A ball already in the air is not touched.
    #[test]
    fn the_first_ball_after_a_slip_is_already_slower() {
        // Not every match brings a fresh ball to this field between the first goal and the
        // second (the bot may be served it instead): the first that does is the one measured.
        let (got, ratio) = (6..=20)
            .find_map(speed_after_a_slip)
            .expect("a replacement ball after the first goal");
        assert!(
            (got / ratio - 1.0).abs() < 0.02,
            "replacement speed ratio {got:.3}, a slip should give {ratio:.3}"
        );
    }

    /// Level 24 with an idle player: how much slower the first fresh ball after the first goal
    /// was, and how much slower a slip makes them.
    fn speed_after_a_slip(seed: u64) -> Option<(f32, f32)> {
        let mut h = harness("firstball", seed, false);
        h.opts.pilot = Some(PilotMode::Idle);
        let n = 24;
        let m = solo::level(n).as_match().unwrap().clone();
        let mut s = SoloGameScreen::climb(n, "Me", 0, 10, Tunables::default(), &h.opts.clone());
        let ratio = m.at_slips(1).1 / m.at_slips(0).1;
        // Speed of each ball the first time it is seen, with the goals conceded then.
        let mut first_seen: Vec<(u64, f32, u32)> = Vec::new();
        let dt = 1.0 / 30.0;
        for _ in 0..(40.0 / dt) as usize {
            let _ = s.update(&mut h.ctx(dt, 0.0));
            if s.conceded >= 2 {
                break;
            }
            if let Some(sim) = s.practice().me().sim() {
                // Fresh serves only: a ball the bot sent over has its own speed.
                for b in sim.balls().iter().filter(|b| b.last_hitter.is_none()) {
                    if !first_seen.iter().any(|f| f.0 == b.id as u64) {
                        first_seen.push((b.id as u64, b.vel.length(), s.conceded));
                    }
                }
            }
        }
        let _ = std::fs::remove_dir_all(&h.data_dir);
        let first = first_seen.iter().find(|f| f.2 == 0)?;
        let after = first_seen.iter().find(|f| f.2 == 1)?;
        Some((after.1 / first.1, ratio))
    }

    /// A level whose bot has fewer lives than the match is won after that many goals, and the
    /// stars follow the goals conceded as ever.
    #[test]
    fn a_bot_with_fewer_lives_is_beaten_by_that_many_goals() {
        for (n, goals) in [(1usize, 1u32), (11, 2)] {
            let m = solo::level(n).as_match().unwrap().clone();
            assert_eq!(m.bot_lives as u32, goals);
            let mut won = false;
            for seed in 1..=30u64 {
                let mut h = harness("botlives", seed, false);
                let mut s = SoloGameScreen::climb(n, "Me", 0, 10, Tunables::default(), &h.opts.clone()).with_reference_player(1.0);
                let _ = run(&mut s, &mut h, 900.0).expect("the level ends");
                let p = SoloProgress::load_or_default(&h.data_dir);
                let _ = std::fs::remove_dir_all(&h.data_dir);
                if s.ending() != Some(SoloEnd::Won) {
                    continue;
                }
                let st = s.m.host().match_state().expect("the host's match");
                let mine = s.m.my_slot();
                let bot = st.players.iter().find(|p| p.slot != mine).expect("a bot");
                assert_eq!(bot.lives as u32, m.lives as u32 - goals, "level {n}: the match is over the moment the bot's lives are gone");
                assert_eq!(p.level_record(n).stars, solo::stars_for(s.conceded));
                won = true;
                break;
            }
            assert!(won, "level {n}: the reference player never won in 30 seeds");
        }
    }

    #[test]
    fn pause_freezes_the_match_and_restart_makes_a_new_one() {
        let mut h = harness("pause", 2, true);
        let mut s = SoloGameScreen::climb(3, "Me", 0, 10, Tunables::default(), &h.opts.clone());
        for _ in 0..30 {
            assert!(s.update(&mut h.ctx(1.0 / 30.0, 0.0)).is_none());
        }
        let t0 = s.practice().now();
        assert!(s.back(&mut h.ctx(0.0, 0.0)).is_none());
        assert!(s.paused());
        for _ in 0..60 {
            let _ = s.update(&mut h.ctx(1.0 / 30.0, 0.0));
        }
        assert_eq!(s.practice().now(), t0, "the match waits behind the menu");
        assert!(s.back(&mut h.ctx(0.0, 0.0)).is_none());
        assert!(!s.paused());
        let again = s.restart(&h.opts);
        assert_eq!(again.mode(), SoloMode::Climb(3));
        assert_ne!(again.seed, s.seed, "a restart is a new match");
    }

    /// The small pictures of the bots' fields show the level's own bumpers and wells.
    #[test]
    fn the_opponents_small_fields_show_the_levels_fixtures() {
        let mut seen = (0, 0);
        for n in [17, 21, 29, 31, 60] {
            let mut h = harness("minis", 5, false);
            let m = crate::game::solo::level(n).as_match().unwrap();
            let x = m.extras();
            let mut s = SoloGameScreen::climb(n, "Me", 0, 10, Tunables::default(), &h.opts.clone());
            let _ = run(&mut s, &mut h, 1.0);
            let cards = s.opponent_cards();
            assert_eq!(cards.len(), m.bots as usize, "level {n}");
            for c in cards {
                let v = c.view.expect("a bot's field");
                assert_eq!(v.rocks.len(), x.bumpers.len(), "level {n}");
                assert!(v.wells.len() >= x.wells.len(), "level {n}");
                seen = (seen.0 + v.rocks.len(), seen.1 + x.wells.len());
            }
            let _ = std::fs::remove_dir_all(&h.data_dir);
        }
        assert!(seen.0 > 0 && seen.1 > 0);
    }

    /// The card holds the match until Start; Back leaves for the map.
    #[test]
    fn the_briefing_holds_the_match_until_start() {
        let mut h = harness("brief", 5, false);
        let mut s = SoloGameScreen::climb(29, "Me", 0, 10, Tunables::default(), &h.opts.clone()).briefed();
        assert!(s.briefing());
        let t0 = s.practice().now();
        assert!(run(&mut s, &mut h, 5.0).is_none());
        assert!(s.briefing() && s.practice().now() == t0, "nothing runs behind the card");
        let Transition::To(map) = s.back(&mut h.ctx(0.0, 0.0)) else { panic!("Back leaves") };
        assert_eq!(map.kind(), ScreenKind::ClimbMap);
        s.brief = None;
        let _ = run(&mut s, &mut h, 1.0);
        assert!(s.practice().now() > t0);
        let _ = std::fs::remove_dir_all(&h.data_dir);
    }
}
