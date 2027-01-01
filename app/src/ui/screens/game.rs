//! The in-game screen: countdown, play, HUD, ghost view.
//! Runs a practice match (host + bots over loopback) on the app's clock.

use super::notice::NoticeScreen;
use super::results::ResultsScreen;
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::cli::Options;
use crate::game::pilot::Pilot;
use crate::game::{FieldView, GameScene, MatchDriver, PracticeKind, PracticeMatch, StyledRoster};
use crate::online::session::{CommandKey, CommandKind};
use crate::platform::data_dir::Profile;
use crate::render::color::{self, StyleColors};
use crate::platform::viewport::Viewport;
use crate::render::{Canvas, FrameParams};
use crate::ui::hud::{self, HudData, HudLayout, OppCard, HUD_H};
use crate::ui::{theme, widgets};
use egui::{Align2, Color32, Pos2};
use twang_core::{BandState, Difficulty, FieldEvent, Slot, Tunables, Vec2};
use twang_session::{ClientPhase, MatchStateView, RockHold, SessionEvent, Style};

/// Seconds the "match over" banner shows before results.
const OVER_HOLD: f32 = 2.0;

/// Seconds the host's "Tap again to end" waits for the second tap.
const END_ARM_SECS: f32 = 3.0;

/// What the online match screen offers once only bots are left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndGameUi {
    /// Nothing: a person is still playing, or this is not an online match.
    Hidden,
    /// The host's button: "End game", or "Tap again to end" once armed.
    Button { armed: bool },
    /// Everyone else: "Only bots left. The host can end the game, or the bots play it out."
    Line,
}

/// The "End game" button / line, low on the screen (thumb reach, clear of the bottom inset).
pub fn end_game_rect(vp: &Viewport) -> egui::Rect {
    let w = (vp.screen.x - 48.0).clamp(160.0, 300.0);
    egui::Rect::from_center_size(Pos2::new(vp.screen.x * 0.5, vp.screen.y - vp.insets.bottom - 28.0 - 26.0), egui::vec2(w, 52.0))
}

pub struct GameScreen {
    /// Taken when the match moves on to the results screen.
    m: Option<MatchDriver>,
    scene: GameScene,
    roster: StyledRoster,
    pilot: Option<Pilot>,
    view: Option<FieldView>,
    thumbs_field: Vec<Vec2>,
    last_beat: Option<u64>,
    go_flash: f32,
    over_for: f32,
    ghost_for: f32,
    t: f32,
    /// The host-migration chip, shown for a few seconds after it changes.
    mig_note: super::migration::GameNote,
    mig_delay: super::migration::BehindDelay,
    /// Counters for staging/telemetry (screenshots wait on these).
    pub stats: SceneStats,
    /// Practice from the developer panel: the TUNE overlay, applied live.
    live_tunables: bool,
    tune_open: bool,
    /// The pause / leave menu is open (system Back toggles it). A practice
    /// match stands still behind it; an online one keeps running for
    /// everyone else, and the player's thumbs are ignored.
    paused: bool,
    /// Host, only bots left: seconds left to tap "End game" again (0: not armed).
    end_armed: f32,
    /// The host ended it; the news is on its way to the screen.
    end_sent: bool,
    /// Screenshots only: styles shown in place of the lobby's, and a bumper dropped
    /// as soon as the ghost may.
    demo_styles: Vec<(Slot, Style)>,
    demo_bumper: bool,
    rival: Option<super::rivals::Challenge>,
    rival_result: Option<super::rivals::RivalsScreen>,
}

/// What has happened so far (screenshot staging conditions read these).
#[derive(Clone, Copy, Debug, Default)]
pub struct SceneStats {
    pub goals_conceded: u32,
    pub since_goal: f32,
    pub held_for: f32,
    pub near_snap: f32,
    pub taut_ball_close: bool,
    pub max_ball_speed: f32,
    pub ghost_for: f32,
    /// The dimension hole is fully open on the field shown.
    pub hole_open: bool,
    /// Gravity wells showing on the field shown.
    pub wells_showing: u32,
    /// The largest well fade on the field shown (0..=1).
    pub wells_fade: f32,
    /// Dimension hole is showing at all (fading in or out included).
    pub hole_showing: bool,
    /// An incoming warning is at the hole.
    pub hole_arrival: bool,
    /// The hole is fully open, drawn at full brightness (no ball falling) and a ball
    /// is heading upfield.
    pub hole_bright: bool,
    /// A ball the viewer last hit is in flight upfield, clear of the band (the colour shots).
    pub my_ball_flying: bool,
}

impl GameScreen {
    pub fn new(kind: PracticeKind, difficulty: Difficulty, profile: &Profile, opts: &Options) -> GameScreen {
        Self::practice_with(kind, difficulty, &profile.name, profile.style, profile.handicap, Tunables::default(), opts)
    }

    /// A practice match with an explicit name, handicap (tenths) and tunables.
    #[allow(clippy::too_many_arguments)]
    pub fn practice_with(kind: PracticeKind, difficulty: Difficulty, name: &str, style: impl Into<Style>, handicap: u8, tunables: Tunables, opts: &Options) -> GameScreen {
        let seed = opts.seed.unwrap_or_else(|| {
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1)
        });
        let mut m = PracticeMatch::with_tunables(kind, difficulty, name, style, seed, tunables);
        m.set_my_handicap(handicap);
        m.set_autopilot(opts.autoplay);
        m.start();
        Self::with_match(m.into(), opts)
    }

    /// Continue with an existing match (rematch from Results, or an online
    /// match leaving its lobby).
    pub fn with_match(m: MatchDriver, opts: &Options) -> GameScreen {
        let roster = roster_of(&m);
        GameScreen {
            scene: GameScene::new(m.now() ^ 0x9E37),
            m: Some(m),
            roster,
            pilot: opts.pilot.map(Pilot::new),
            view: None,
            thumbs_field: Vec::new(),
            last_beat: None,
            go_flash: 0.0,
            over_for: 0.0,
            ghost_for: 0.0,
            t: 0.0,
            mig_note: Default::default(),
            mig_delay: Default::default(),
            stats: SceneStats::default(),
            live_tunables: false,
            tune_open: false,
            paused: false,
            end_armed: 0.0,
            end_sent: false,
            demo_styles: Vec::new(),
            demo_bumper: false,
            rival: None,
            rival_result: None,
        }
    }

    pub(crate) fn rival(m: PracticeMatch, challenge: super::rivals::Challenge, opts: &Options) -> Self {
        let mut game = Self::with_match(m.into(), opts);
        game.rival = Some(challenge);
        game.label_rival();
        game
    }

    // The full label is local display text. A session name alone is limited to 12 characters.
    fn label_rival(&mut self) {
        if let Some(challenge) = self.rival {
            let mine = self.pm().my_slot();
            for (slot, name, _) in &mut self.roster.players {
                if *slot != mine { *name = format!("Computer · {}", challenge.who.name()); }
            }
        }
    }

    /// Screenshots only: show `slot` in `style`, and (as a ghost) drop a bumper as soon as allowed.
    pub fn with_demo_look(mut self, styles: &[(Slot, Style)], bumper: bool) -> GameScreen {
        self.demo_styles = styles.to_vec();
        self.demo_bumper = bumper;
        self.roster = self.roster_with_demo(roster_of(self.pm()));
        self
    }

    fn roster_with_demo(&self, mut r: StyledRoster) -> StyledRoster {
        for (slot, style) in &self.demo_styles {
            if let Some(p) = r.players.iter_mut().find(|p| p.0 == *slot) {
                p.2 = *style;
            }
        }
        r
    }

    /// The match began at the end of the results screen's rematch 3-2-1: flash GO!
    /// (the results screen played the beat).
    pub fn with_go(mut self) -> GameScreen {
        self.go_flash = 1.0;
        self
    }

    /// Practice only: show the TUNE overlay; the developer tunables
    /// (`ctx.online.dev.tunables`) are pushed into the running match whenever
    /// they change.
    pub fn with_live_tunables(mut self) -> GameScreen {
        self.live_tunables = self.m.as_ref().is_some_and(|m| m.practice().is_some());
        self
    }

    /// Push the developer tunables into the running practice if they differ.
    fn apply_live_tunables(&mut self, ctx: &Ctx) {
        if !self.live_tunables {
            return;
        }
        let want = &ctx.online.dev.tunables;
        let Some(pm) = self.m.as_mut().and_then(|m| m.practice_mut()) else { return };
        if pm.tunables().is_some_and(|t| t != want) {
            if let Err(e) = pm.set_tunables(want.clone()) {
                log::warn!("[dev] tunables not applied: {e}");
            }
        }
    }

    /// The pause / leave menu is showing.
    pub fn paused(&self) -> bool {
        self.paused
    }

    /// Open or close the pause / leave menu.
    pub fn set_paused(&mut self, on: bool) {
        self.paused = on && self.m.is_some();
    }

    // Consume the challenge once, before exposing the banner or the pause menu.
    // A repeated MatchOver or the subsequent Results cannot write a second time.
    fn decide_rival(&mut self, ctx: &mut Ctx, winner: Option<Slot>) {
        // The challenge stays: the computer's label needs it until the screen closes.
        if let Some(challenge) = self.rival.filter(|_| self.rival_result.is_none()) {
            let won = winner.map(|slot| slot == self.pm().my_slot());
            self.rival_result = Some(challenge.finish(ctx, won));
        }
    }

    /// Leaving after a local decision still shows that result.
    pub fn leave_match(&mut self) -> Transition {
        if let Some(mut m) = self.m.take() {
            m.leave();
        }
        if let Some(result) = self.rival_result.take() {
            return Transition::To(Box::new(result));
        }
        if self.rival.is_some() {
            return Transition::To(Box::new(super::rivals::RivalsScreen::new()));
        }
        Transition::To(Box::new(super::home::HomeScreen::new()))
    }

    /// What the end-game control shows now (online matches only).
    pub fn end_game_ui(&self) -> EndGameUi {
        let Some(o) = self.m.as_ref().and_then(|m| m.online()) else { return EndGameUi::Hidden };
        match (o.me().only_bots_left() && !self.end_sent, o.is_host()) {
            (false, _) => EndGameUi::Hidden,
            (true, true) => EndGameUi::Button { armed: self.end_armed > 0.0 },
            (true, false) => EndGameUi::Line,
        }
    }

    /// The host taps "End game": the first tap arms it for [`END_ARM_SECS`], the second
    /// (while armed) ends the match. True when the match was ended.
    pub fn tap_end_game(&mut self) -> bool {
        if !matches!(self.end_game_ui(), EndGameUi::Button { .. }) {
            return false;
        }
        if self.end_armed <= 0.0 {
            self.end_armed = END_ARM_SECS;
            return false;
        }
        self.end_armed = 0.0;
        self.end_sent = self.m.as_mut().and_then(|m| m.online_mut()).is_some_and(|o| o.end_early());
        self.end_sent
    }

    pub fn driver(&self) -> &MatchDriver {
        self.pm()
    }

    pub fn practice(&self) -> Option<&PracticeMatch> {
        self.pm().practice()
    }

    fn pm(&self) -> &MatchDriver {
        self.m.as_ref().expect("match present until results")
    }

    fn pm_mut(&mut self) -> &mut MatchDriver {
        self.m.as_mut().expect("match present until results")
    }

    fn state(&self) -> Option<&MatchStateView> {
        self.pm().me().match_state()
    }

    /// The field being shown: my own, or (as a ghost) the watched player's.
    fn build_view(&self) -> Option<FieldView> {
        let me = self.pm().me();
        let now = self.pm().now();
        if me.is_ghost() {
            let target = me.ghost_target()?;
            if let Some(practice) = self.practice() {
                return practice.field_view(target);
            }
            let info = me.start_info()?;
            let pair = me.snapshots().get(&target)?;
            let snap = pair.interpolated(now);
            let layout = me.layout_of(target)?;
            return Some(FieldView::from_snapshot(&snap, layout, &info.tunables));
        }
        let sim = me.sim()?;
        Some(FieldView::from_sim(sim, self.pm().render_lead(), me.incoming(now)))
    }

    fn opponent_cards(&self) -> Vec<OppCard> {
        let me = self.pm().me();
        let mine = self.pm().my_slot();
        let now = self.pm().now();
        let Some(info) = me.start_info() else { return Vec::new() };
        let st = me.match_state();
        // The cards sit in lane order (`opponents()`), the same order as the lanes
        // along the top of the field; the players who are out follow, dimmed.
        let mut order = me.opponents_of(mine);
        let out: Vec<_> = info.slots.iter().copied().filter(|&s| s != mine && !order.contains(&s)).collect();
        order.extend(out);
        order
            .into_iter()
            .map(|s| {
                let ps = st.and_then(|st| st.players.iter().find(|p| p.slot == s));
                let view = self.practice().and_then(|m| m.field_view(s)).or_else(|| me.snapshots().get(&s).and_then(|pair| {
                    let layout = me.layout_of(s)?;
                    Some(FieldView::from_snapshot(&pair.interpolated(now), layout, &info.tunables))
                }));
                OppCard {
                    slot: s,
                    alive: ps.map(|p| p.alive).unwrap_or(true),
                    lives: ps.map(|p| p.lives).unwrap_or(info.tunables.lives as u8),
                    score: ps.map(|p| p.score).unwrap_or(0),
                    view,
                    watched: me.is_ghost() && me.ghost_target() == Some(s),
                }
            })
            .collect()
    }

    fn hud_data(&self) -> HudData {
        let me = self.pm().me();
        let mine = self.pm().my_slot();
        let st = self.state();
        let p = st.and_then(|st| st.players.iter().find(|p| p.slot == mine));
        let max_lives = me.start_info().map(|i| i.tunables.lives as u8).unwrap_or(3);
        let time_ms = me.match_time_ms(self.pm().now());
        HudData {
            me: mine,
            my_lives: p.map(|p| p.lives).unwrap_or(max_lives),
            max_lives,
            my_score: p.map(|p| p.score).unwrap_or(0),
            alive: !me.is_ghost(),
            time_ms,
            sudden_death: time_ms.is_some_and(|t| t >= twang_session::host::SUDDEN_DEATH_AT_MS),
            life_lost: self.scene.life_lost.value(),
            opponents: self.opponent_cards(),
        }
    }

    fn handle_input(&mut self, ctx: &mut Ctx) {
        let vp = ctx.viewport;
        let taps = ctx.thumbs.take_taps();
        if self.pm().me().is_ghost() {
            self.thumbs_field.clear();
            let now = self.pm().now();
            let cards = self.opponent_cards();
            let layout = HudLayout::new(&vp, cards.len());
            let end_rect = (self.end_game_ui() != EndGameUi::Hidden).then(|| end_game_rect(&vp));
            for tap in taps {
                // A tap on the end-game control is not a bumper.
                if end_rect.is_some_and(|r| r.contains(Pos2::new(tap.pos.x, tap.pos.y))) {
                    continue;
                }
                if tap.pos.y < vp.field.min.y {
                    // A tap on a player's tab shows that player's field; a tap on the
                    // strip elsewhere (or on a tab of someone who is out) steps to the next.
                    let card = layout.card_at(tap.pos).and_then(|i| cards.get(i));
                    match card {
                        Some(c) if c.alive => {
                            let slot = c.slot;
                            self.pm_mut().client_command_as(CommandKind::Tap(Some(CommandKey::GhostTarget)), move |client| client.set_ghost_target(slot));
                        }
                        Some(_) => continue,
                        None => self.pm_mut().client_command_as(CommandKind::Tap(None), |client| client.cycle_ghost_target()),
                    }
                    ctx.audio.play(Sfx::UiTick);
                } else {
                    let f = vp.to_field(tap.pos);
                    let f = Vec2::new(f.x.clamp(0.08, 0.92), f.y.clamp(0.6, 1.9));
                    if self.pm_mut().client_command_as(CommandKind::Tap(None), move |client| client.place_bumper(f, now)) {
                        ctx.audio.play(Sfx::Bumper);
                    }
                }
            }
            return;
        }
        if let (Some(pilot), Some(sim)) = (self.pilot.as_mut(), self.m.as_ref().and_then(|m| m.me().sim())) {
            let t = pilot.touches(sim, ctx.dt);
            self.thumbs_field = t.clone();
            self.pm_mut().set_touches(&t);
            return;
        }
        if self.pm().autopilot() {
            self.thumbs_field.clear();
            return;
        }
        self.thumbs_field = ctx.thumbs.points().into_iter().map(|p| vp.to_field(p)).collect();
        let t = self.thumbs_field.clone();
        self.pm_mut().set_touches(&t);
    }

    /// The pause / leave menu: Resume, or Leave match (the only way out).
    fn pause_menu(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let vp = ctx.viewport;
        let online = self.m.as_ref().is_some_and(|m| m.online().is_some());
        let p = egui.layer_painter(egui::LayerId::background());
        p.rect_filled(egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(vp.screen.x, vp.screen.y)), 0.0, Color32::from_rgba_premultiplied(3, 4, 12, 225));
        let cx = vp.screen.x * 0.5;
        let cy = vp.screen.y * 0.42;
        let (title, sub) = if online {
            ("LEAVE THE MATCH?", "The match keeps running for everyone else. If you leave, you're out.")
        } else {
            ("PAUSED", "The game waits for you.")
        };
        widgets::spaced_text(&p, Pos2::new(cx, cy - 96.0), title, theme::title(30.0), theme::TEXT, 3.0);
        widgets::centered_text(&p, cx, cy - 64.0, sub, theme::body(14.0), theme::TEXT_DIM, (vp.screen.x - 64.0).min(320.0));
        let bw = (vp.screen.x - 64.0).min(320.0);
        let resume = egui::Rect::from_center_size(Pos2::new(cx, cy + 20.0), egui::vec2(bw, 56.0));
        let leave = egui::Rect::from_center_size(Pos2::new(cx, cy + 92.0), egui::vec2(bw, 50.0));
        let mut out = Transition::None;
        widgets::screen_area(egui, "pause", |ui| {
            if widgets::neon_button(ui, resume, "resume", "Resume", None, widgets::ButtonStyle::Primary(theme::ACCENT), true).clicked() {
                self.paused = false;
            }
            if widgets::neon_button(ui, leave, "leave-match", "Leave match", None, widgets::ButtonStyle::Secondary(theme::DANGER), true).clicked() {
                ctx.audio.set_hum(None);
                ctx.online.platform.set_keep_screen_on(false);
                out = self.leave_match();
            }
        });
        out
    }

    fn countdown_beats(&mut self, ctx: &mut Ctx) {
        let now = self.pm().now();
        if let Some(ms) = self.pm().me().countdown_ms(now) {
            count_beat(ctx.audio, &mut self.last_beat, ms);
        }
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
            s.taut_ball_close = band.is_some_and(|b| {
                b.state == BandState::Taut
                    && v.balls.iter().any(|ball| ball.vel.y < 0.0 && ball.pos.y > b.a.y.min(b.b.y) + 0.05 && ball.pos.y < b.a.y.max(b.b.y) + 0.3)
            });
            s.max_ball_speed = v.balls.iter().map(|b| b.vel.length()).fold(0.0, f32::max);
            s.hole_open = v.hole.is_some_and(|h| h.is_open);
            s.hole_showing = v.hole.is_some();
            s.wells_showing = v.wells.iter().filter(|w| w.fade > 0.0).count() as u32;
            s.wells_fade = v.wells.iter().map(|w| w.fade).fold(0.0, f32::max);
            s.hole_bright = v.hole.is_some_and(|h| h.is_open) && !v.any_falling() && v.balls.iter().any(|b| b.vel.y > 0.2 && !b.held);
            s.my_ball_flying = v.balls.iter().any(|b| b.last_hitter == Some(v.owner) && !b.held && b.vel.length() > 0.8 && b.pos.y > 0.7 && b.pos.y < 1.5);
            s.hole_arrival = v.incoming.iter().any(|w| w.hole_window.is_some());
        }
        s.ghost_for = self.ghost_for;
    }
}

/// The twang for the number of a 3-2-1 that has `ms` left: once per number
/// (`last` remembers which one sounded, so frame jitter never repeats or doubles it).
pub(super) fn count_beat(audio: &crate::audio::Audio, last: &mut Option<u64>, ms: u64) {
    let n = ms.div_ceil(1000);
    if (1..=3).contains(&n) && *last != Some(n) {
        *last = Some(n);
        audio.play(Sfx::Count { n: n as u8 });
    }
}

/// The big 3, 2, 1 with `caption` under it, centred on `center`, for `ms` left
/// on the countdown. The game screen's pre-match countdown and the results
/// screen's rematch countdown share it.
pub(super) fn countdown_overlay(p: &egui::Painter, center: Pos2, ms: u64, caption: &str) {
    let n = ms.div_ceil(1000).clamp(1, 3);
    let frac = (ms % 1000) as f32 / 1000.0;
    let pop = 1.0 + 0.25 * frac * frac;
    let a = (0.35 + frac).min(1.0);
    // At 0 the match is already starting (the rematch 3-2-1 waits for the host's Start): GO, not a fading 1.
    let big = if ms == 0 { "GO".to_string() } else { n.to_string() };
    widgets::shadow_text(p, Pos2::new(center.x, center.y - 30.0), Align2::CENTER_CENTER, &big, theme::title(110.0 * pop), theme::TEXT.gamma_multiply(a));
    p.text(Pos2::new(center.x, center.y + 50.0), Align2::CENTER_CENTER, caption, theme::ui_bold(16.0), theme::TEXT_DIM);
}

/// The lobby's roster during a match, keeping every seat it no longer lists
/// (a player who left, or the old host after a takeover): their field stays
/// on the HUD as OUT, so their card keeps their name and colour until the
/// next match builds the roster afresh.
fn kept_roster(old: &StyledRoster, mut fresh: StyledRoster) -> StyledRoster {
    for p in &old.players {
        if !fresh.players.iter().any(|q| q.0 == p.0) {
            fresh.players.push(p.clone());
        }
    }
    fresh.players.sort_by_key(|p| p.0);
    fresh
}

/// Names and colours from the lobby (falls back to slot colours).
fn roster_of(m: &MatchDriver) -> StyledRoster {
    let players = m.me().lobby().map(|l| l.players.iter().map(|p| (p.slot, crate::ui::who::plain(&p.name), p.style)).collect()).unwrap_or_default();
    StyledRoster { players }
}

impl Screen for GameScreen {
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
        let dt = ctx.dt.clamp(0.0, 0.1);
        self.t += dt;
        // My thumb offset runs on my field (a pilot or autopilot drives with the defaults).
        if self.pilot.is_none() && !self.pm().autopilot() {
            let grip = ctx.profile.grip();
            self.pm_mut().client_command_as(CommandKind::Latest(CommandKey::Grip), move |client| client.set_grip(grip));
        }
        if self.paused {
            // Behind the menu: no thumbs, no hum, and a practice match waits.
            ctx.audio.set_hum(None);
            ctx.thumbs.take_taps();
            self.thumbs_field.clear();
            self.pm_mut().set_touches(&[]);
            if self.pm().practice().is_some() {
                return Transition::None;
            }
        } else {
            self.handle_input(ctx);
        }
        if self.t <= dt {
            ctx.online.platform.set_keep_screen_on(true);
        }
        self.apply_live_tunables(ctx);
        let evs = self.pm_mut().advance(dt);
        self.end_armed = if self.end_game_ui() == EndGameUi::Hidden { 0.0 } else { (self.end_armed - dt).max(0.0) };
        for ev in &evs {
            let notice = match ev {
                SessionEvent::HostLeft => Some(NoticeScreen::host_left()),
                SessionEvent::Removed { reason } => Some(NoticeScreen::removed(reason)),
                SessionEvent::Disconnected(why) => Some(NoticeScreen::lost_connection(why)),
                _ => None,
            };
            if let Some(n) = notice {
                ctx.audio.set_hum(None);
                ctx.online.platform.set_keep_screen_on(false);
                if let Some(mut m) = self.m.take() {
                    m.leave();
                }
                return Transition::To(Box::new(n));
            }
        }
        if self.roster.players.is_empty() || evs.iter().any(|e| matches!(e, SessionEvent::LobbyChanged | SessionEvent::CountdownStarted)) {
            let fresh = roster_of(self.pm());
            let new_match = evs.iter().any(|e| matches!(e, SessionEvent::CountdownStarted));
            self.roster = self.roster_with_demo(if new_match { fresh } else { kept_roster(&self.roster, fresh) });
            self.label_rival();
        }
        self.view = self.build_view();
        for ev in &evs {
            self.scene.on_event(ev, self.view.as_ref(), &self.roster, ctx.audio, ctx.haptics);
            match ev {
                SessionEvent::MatchStarted => {
                    ctx.audio.play(Sfx::Go);
                    self.go_flash = 1.0;
                }
                SessionEvent::Eliminated => {
                    self.ghost_for = 0.0;
                    ctx.audio.set_hum(None);
                }
                _ => {}
            }
        }
        self.countdown_beats(ctx);
        self.go_flash = (self.go_flash - dt * 1.6).max(0.0);
        if self.pm().me().is_ghost() {
            self.ghost_for += dt;
            if self.demo_bumper && self.ghost_for > 0.3 && self.pm().me().rock_hold(self.pm().now()).is_none() && self.view.as_ref().is_some_and(|v| v.bumpers.is_empty()) {
                let now = self.pm().now();
                self.pm_mut().client_command_as(CommandKind::Tap(None), move |client| client.place_bumper(Vec2::new(0.42, 1.25), now));
            }
        }
        // Hums: near-snap while holding, overcharge while charging or overcharged.
        let band = self.view.as_ref().and_then(|v| v.band.as_ref()).filter(|_| !self.pm().me().is_ghost());
        ctx.audio.set_band(band);
        self.scene.update(dt, self.view.as_ref(), &self.roster);
        if self.scene.take_hole_opened() {
            // The hole begins to open: a deep shimmer.
            ctx.audio.play(Sfx::HoleOpen);
        }
        ctx.backdrop.speed01 = self.scene.speed01;
        self.update_stats(dt, &evs);

        let over = matches!(self.pm().me().phase(), ClientPhase::Over | ClientPhase::Results);
        if over {
            if self.rival.is_some() {
                let client = self.pm().me();
                if let Some(winner) = client.winner().or_else(|| client.results().map(|r| r.winner)) {
                    self.decide_rival(ctx, winner);
                }
            }
            self.over_for += dt;
            ctx.audio.set_hum(None);
        }
        if self.pm().finished() && self.over_for >= OVER_HOLD {
            ctx.audio.set_hum(None);
            let m = self.m.take().expect("match");
            ctx.online.platform.set_keep_screen_on(false);
            if let Some(result) = self.rival_result.take() {
                return Transition::To(Box::new(result));
            }
            return Transition::To(Box::new(ResultsScreen::new(m, self.roster.clone(), ctx.opts.clone())));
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
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let vp = ctx.viewport;
        let p = egui.layer_painter(egui::LayerId::background());
        let data = self.hud_data();
        let layout = HudLayout::new(&vp, data.opponents.len());
        hud::text(&p, &layout, &data, &self.roster);
        let off = self.scene.offset();
        let fp = |f: Vec2| vp.to_screen(f) + off;
        if let Some(v) = &self.view {
            // Lane names along the top edge.
            hud::lane_labels(&p, v, &self.roster, &|f| fp(f));
            for inc in &v.incoming {
                if inc.power {
                    // At the top edge, or just below the hole for a copy out of it.
                    let at = fp(Vec2::new(inc.x, if inc.hole_window.is_some() { (inc.y - 0.2).max(0.3) } else { 1.8 }));
                    let a = 0.6 + 0.4 * (self.t * 14.0).sin();
                    hud::field_label(&p, at, "POWER", 14.0, theme::DANGER.gamma_multiply(a));
                }
            }
        }
        let center = vp.field.center();
        let now = self.pm().now();
        // Countdown.
        if let Some(ms) = self.pm().me().countdown_ms(now) {
            let rival = self.rival.map(|r| format!("Computer · {}", r.who.name()));
            countdown_overlay(&p, Pos2::new(center.x, center.y), ms, rival.as_deref().unwrap_or("GET READY"));
        } else if self.go_flash > 0.0 {
            let a = self.go_flash;
            widgets::shadow_text(&p, Pos2::new(center.x, center.y - 30.0), Align2::CENTER_CENTER, "GO!", theme::title(96.0 * (1.0 + (1.0 - a) * 0.3)), color::player_egui(2).gamma_multiply(a));
        }
        // Ghost banner.
        if self.pm().me().is_ghost() && !matches!(self.pm().me().phase(), ClientPhase::Over | ClientPhase::Results) {
            let y = vp.field.min.y + 30.0;
            let r = egui::Rect::from_center_size(Pos2::new(center.x, y), egui::vec2(vp.field.width() - 24.0, 40.0));
            p.rect(r, 20.0, theme::PANEL, egui::Stroke::new(1.0_f32, theme::PANEL_EDGE), egui::StrokeKind::Inside);
            p.text(Pos2::new(center.x, y - 6.0), Align2::CENTER_CENTER, "You're a ghost — tap to drop rocks", theme::ui_bold(14.0), theme::TEXT);
            let sub = match self.pm().me().rock_hold(now) {
                Some(RockHold::AllStanding) => format!("{} rocks standing · wait for one to break", twang_core::MAX_PLACED_ROCKS),
                Some(RockHold::Wait(ms)) => format!("Next rock in {:.1}s · tap the cards to switch", ms as f32 / 1000.0),
                None => "Rock ready · tap the cards to switch".into(),
            };
            p.text(Pos2::new(center.x, y + 10.0), Align2::CENTER_CENTER, sub, theme::body(11.0), theme::TEXT_DIM);
        }
        // Developer: live tunables.
        if self.live_tunables && !self.paused {
            let br = egui::Rect::from_min_size(Pos2::new(vp.screen.x - 92.0, vp.field.min.y + 8.0), egui::vec2(80.0, 34.0));
            widgets::screen_area(egui, "tune-btn", |ui| {
                let label = if self.tune_open { "CLOSE" } else { "TUNE" };
                if widgets::neon_button(ui, br, "tune", label, None, widgets::ButtonStyle::Ghost, true).clicked() {
                    self.tune_open = !self.tune_open;
                }
            });
            if self.tune_open {
                let panel = egui::Rect::from_min_max(Pos2::new(0.0, vp.screen.y * 0.52), Pos2::new(vp.screen.x, vp.screen.y));
                p.rect_filled(panel, 0.0, theme::PANEL);
                let tunables = ctx.online.dev.tunables.clone();
                let mut moved = None;
                widgets::scroll_region(egui, "tune-body", panel.shrink2(egui::vec2(0.0, 8.0)), |ui| {
                    moved = super::dev_panel::tunable_sliders(ui, &tunables, vp.screen.x);
                });
                if let Some((name, v)) = moved {
                    if let Some(t) = super::dev_panel::set_tunable(&tunables, &name, v) {
                        ctx.online.dev.tunables = t;
                    }
                }
            }
        }
        // Only bots left: the host may end the game; everyone else is told.
        if !self.paused {
            let r = end_game_rect(&vp);
            match self.end_game_ui() {
                EndGameUi::Hidden => {}
                EndGameUi::Button { armed } => {
                    let (label, style) = if armed { ("Tap again to end", widgets::ButtonStyle::Primary(theme::DANGER)) } else { ("End game", widgets::ButtonStyle::Secondary(theme::DANGER)) };
                    let mut tapped = false;
                    widgets::screen_area(egui, "end-game", |ui| {
                        tapped = widgets::neon_button(ui, r, "end-game", label, None, style, true).clicked();
                    });
                    if tapped && self.tap_end_game() {
                        ctx.audio.play(Sfx::UiTick);
                    }
                }
                EndGameUi::Line => {
                    p.rect(r, 14.0, theme::PANEL, egui::Stroke::new(1.0_f32, theme::PANEL_EDGE), egui::StrokeKind::Inside);
                    let text = "Only bots left. The host can end the game, or the bots play it out.";
                    let w = r.width() - 24.0;
                    let galley = p.layout(text.to_string(), theme::body(14.0), theme::TEXT, w);
                    let y = r.center().y - galley.size().y * 0.5;
                    widgets::centered_text(&p, r.center().x, y, text, theme::body(14.0), theme::TEXT, w);
                }
            }
        }
        // Match over banner.
        if self.over_for > 0.0 {
            let a = (self.over_for / 0.3).min(1.0);
            let winner = self.pm().me().winner().flatten();
            let won = winner == Some(self.pm().my_slot());
            let (title, col) = if won { ("VICTORY", theme::GOLD) } else { ("MATCH OVER", theme::TEXT) };
            let r = egui::Rect::from_center_size(Pos2::new(center.x, center.y), egui::vec2(vp.screen.x, 120.0));
            p.rect_filled(r, 0.0, Color32::from_rgba_premultiplied(3, 4, 12, (200.0 * a) as u8));
            widgets::spaced_text(&p, Pos2::new(center.x, center.y - 12.0), title, theme::title(40.0), col.gamma_multiply(a), 4.0);
            if let Some(w) = winner {
                let name = if won { "You win!".to_string() } else { format!("{} wins", self.roster.name(w)) };
                p.text(Pos2::new(center.x, center.y + 28.0), Align2::CENTER_CENTER, name, theme::ui_bold(16.0), self.roster.style(w).text_egui().gamma_multiply(a));
            }
        }
        // How host migration stands (protected, paused, reconnecting...).
        if let Some((state, host)) = self
            .m
            .as_ref()
            .and_then(|m| m.online())
            .map(|o| (o.migration_state(), o.is_host()))
        {
            let state = self.mig_delay.state(&state, decented_signet::sharing::now_ms());
            super::migration::game_status(egui, &p, &vp, &state, host, &mut self.mig_note, ctx.dt);
        }
        if self.paused {
            return self.pause_menu(egui, ctx);
        }
        Transition::None
    }

    /// System Back: open the pause / leave menu; Back again resumes. An online
    /// match is never left by Back alone.
    fn back(&mut self, _ctx: &mut Ctx) -> Transition {
        if self.m.is_some() {
            self.paused = !self.paused;
        }
        Transition::None
    }

    fn holds_link_prompts(&self) -> bool {
        true
    }

    fn pauses_for_invite(&self) -> bool {
        self.m.as_ref().and_then(|m| m.online()).is_none()
    }

    fn release(&mut self, ctx: &mut Ctx) {
        ctx.audio.set_hum(None);
        ctx.online.platform.set_keep_screen_on(false);
        let _ = self.leave_match();
    }

    fn frame_params(&self) -> FrameParams {
        FrameParams { flash: self.scene.flash_params(), ..FrameParams::default() }
    }

    fn stage_stats(&self) -> Option<SceneStats> {
        Some(self.stats)
    }
}

/// Slot helper for tests and screenshots.
pub fn my_slot(g: &GameScreen) -> Slot {
    g.pm().my_slot()
}

#[cfg(test)]
mod roster_tests {
    use super::*;

    #[test]
    fn rivals_keep_the_computer_label_through_countdown_and_play() {
        use crate::game::rivals::Rival;
        use crate::ui::screens::{rivals::Challenge, test_support::Harness};
        for who in Rival::ALL {
            let mut h = Harness::new();
            let mut m = PracticeMatch::rival(who, "Me", 2u8.into(), 17);
            m.start();
            let mut game = GameScreen::rival(m, Challenge::single(who), &h.opts);
            for _ in 0..240 {
                assert!(game.update(&mut h.ctx(1.0 / 60.0, 0.0)).is_none());
            }
            assert_eq!(game.roster.name(1), format!("Computer · {}", who.name()));
            assert!(game.pm().practice().is_some());
        }
    }

    #[test]
    fn rivals_keep_the_computer_label_after_the_match_is_decided() {
        use crate::game::rivals::Rival;
        use crate::ui::screens::{rivals::Challenge, test_support::{Harness, temp_dir}};
        for who in Rival::ALL {
            let mut h = Harness::new();
            h.data_dir = temp_dir(&format!("rivals-label-{}", who.name()));
            let mut m = PracticeMatch::rival(who, "Me", 2u8.into(), 17);
            m.start();
            let mut game = GameScreen::rival(m, Challenge::single(who), &h.opts);
            let mut frames = 0;
            for _ in 0..60 * 180 {
                if !game.update(&mut h.ctx(1.0 / 60.0, 0.0)).is_none() { break; }
                if game.over_for > 0.0 { frames += 1; }
                assert_eq!(game.roster.name(1), format!("Computer · {}", who.name()), "{frames} frames after the end");
            }
            assert!(frames > 60 && game.m.is_none(), "{who:?} never reached its result");
            let _ = std::fs::remove_dir_all(&h.data_dir);
        }
    }

    #[test]
    fn rivals_banner_back_leave_counts_each_decision_once_including_repeated_events() {
        use crate::game::rivals::{Records, Rival};
        use crate::ui::screens::{rivals::Challenge, test_support::{Harness, temp_dir}};
        for winner in [Some(0), Some(1), None] {
            let mut h = Harness::new();
            h.data_dir = temp_dir("rivals-banner");
            let mut m = PracticeMatch::rival(Rival::Wall, "Me", 2u8.into(), 17);
            m.start();
            let mut game = GameScreen::rival(m, Challenge::single(Rival::Wall), &h.opts);
            game.decide_rival(&mut h.ctx(0.0, 0.0), winner);
            game.over_for = 0.01;
            assert!(game.rival_result.is_some());
            game.decide_rival(&mut h.ctx(0.0, 0.0), winner);
            assert!(game.back(&mut h.ctx(0.0, 0.0)).is_none());
            assert!(game.paused);
            let Transition::To(mut screen) = game.leave_match() else { panic!() };
            assert_eq!(screen.kind(), ScreenKind::Rivals);
            assert!(screen.update(&mut h.ctx(0.01, 0.0)).is_none());
            game.release(&mut h.ctx(0.0, 0.0));
            let row = Records::load(&h.data_dir).unwrap().get(Rival::Wall);
            assert_eq!(row.wins, u32::from(winner == Some(0)));
            assert_eq!(row.losses, u32::from(winner == Some(1)));
            assert_eq!(h.data_dir.join("rivals.json").exists(), winner.is_some());
            let _ = std::fs::remove_dir_all(&h.data_dir);
        }
    }

    #[test]
    fn rivals_first_real_banner_frame_has_already_saved_the_decision() {
        use crate::game::rivals::{Records, Rival};
        use crate::ui::screens::{rivals::Challenge, test_support::{Harness, temp_dir}};
        let mut h = Harness::new();
        h.data_dir = temp_dir("rivals-first-frame");
        let mut m = PracticeMatch::rival(Rival::Wall, "Me", 2u8.into(), 17);
        m.start();
        let mut game = GameScreen::rival(m, Challenge::single(Rival::Wall), &h.opts);
        for _ in 0..60 * 180 {
            assert!(game.update(&mut h.ctx(1.0 / 60.0, 0.0)).is_none());
            if game.over_for > 0.0 { break; }
        }
        assert!(game.over_for > 0.0 && game.over_for < OVER_HOLD);
        let before = Records::load(&h.data_dir).unwrap();
        let row = before.get(Rival::Wall);
        assert_eq!(row.wins + row.losses, 1);
        game.back(&mut h.ctx(0.0, 0.0));
        assert!(matches!(game.leave_match(), Transition::To(_)));
        assert_eq!(Records::load(&h.data_dir).unwrap(), before);
        let _ = std::fs::remove_dir_all(&h.data_dir);
    }

    /// A player who leaves mid-match (the old host after a takeover) drops
    /// out of the lobby, but their field stays on the HUD as OUT: the card
    /// keeps their name and colour for the rest of the match.
    #[test]
    fn a_seat_that_leaves_mid_match_keeps_its_name_on_the_hud() {
        let old = StyledRoster {
            players: vec![(0, "Test player".into(), Style::palette(0)), (1, "Nova".into(), Style::palette(1)), (2, "Twang Test".into(), Style::palette(2))],
        };
        let fresh = StyledRoster { players: vec![(1, "Nova".into(), Style::palette(1)), (2, "Twang Test".into(), Style::palette(2))] };
        let kept = kept_roster(&old, fresh);
        assert_eq!(kept.name(0), "Test player", "the departed seat keeps its name");
        assert_eq!(kept.style(0), Style::palette(0));
        assert_eq!((kept.name(1), kept.name(2)), ("Nova", "Twang Test"));
        // What the lobby says now wins for a seat it still lists.
        let renamed = StyledRoster { players: vec![(1, "Nova B".into(), Style::palette(3))] };
        let kept = kept_roster(&kept, renamed);
        assert_eq!((kept.name(1), kept.style(1)), ("Nova B", Style::palette(3)));
        assert_eq!((kept.name(0), kept.name(2)), ("Test player", "Twang Test"));
    }
}
