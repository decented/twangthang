//! One Arcade game: 3-2-1, the run, the result card, all on one screen.
//!
//! The core controls scoring, transit and loss conditions. The screen draws
//! the locked launch preview, wave approaches, starfield and score history.

use super::arcade::{accent, color32, ArcadeScreen};
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::game::celebrate::Sparkles;
use crate::game::scene::{hole_teal, hole_violet};
use crate::game::solo::{ArcadeOutcome, SoloProgress};
use crate::game::{FieldView, GameScene, StyledRoster};
use crate::haptics::Pulse;
use crate::platform::Rect;
use crate::render::color::{Rgba, StyleColors};
use crate::render::{Canvas, FrameParams};
use crate::ui::hud::HUD_H;
use crate::ui::theme;
use crate::ui::result_sharing::{ArcadeResult, ResultSharing};
use decented_signet::sharing::SharingScope;
use crate::ui::widgets::{self, rect_cs, ButtonStyle};
use egui::{Align2, Color32, Pos2};
use twang_core::{Arcade, ArcadeEvent, ArcadeKind, BandState, BotController, BotTuning, Fixture, Tunables, Vec2};
use twang_session::SessionEvent;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    /// 3-2-1; the game waits.
    Countdown,
    Run,
    Result,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArcadeRunAction {
    Again,
    Resume,
    Arcade,
}

/// Seconds of the 3-2-1.
const COUNTDOWN_SECS: f32 = 3.0;
/// Seconds between the goal and the result card (the goal flash plays out).
const GOAL_LINGER: f32 = 0.9;
/// Seconds the result score takes to count up.
const COUNT_UP: f32 = 0.9;
/// Height of the Fog's soft lower edge, in field units (clear at `fog_y - 0.18`, opaque at `fog_y`).
const FOG_EDGE: f32 = 0.18;

struct Popup {
    text: String,
    wave: bool,
    age: f32,
    color: Color32,
    at: Vec2,
    /// Text size in points.
    size: f32,
    /// Pixels it travels over its life (negative is up).
    drift: f32,
}

// Keep small impact awards outside the rocks. Prefer a letterbox margin
// beside the hit. Otherwise search above/below it at the same x first.
fn impact_label(
    vp: &crate::platform::Viewport,
    hit: Vec2,
    size: egui::Vec2,
    occupied: &[egui::Rect],
) -> Option<egui::Rect> {
    let padding = egui::vec2(8.0, 8.0);
    let extent = size + padding;
    let left = vp.insets.left;
    let right = vp.screen.x - vp.insets.right;
    let top = vp.field.min.y + 3.0;
    let bottom = vp.field.max.y - 3.0;
    if extent.x > right - left || extent.y > bottom - top { return None; }
    let half = extent * 0.5;
    let gutters = [0.5 * (left + vp.field.min.x), 0.5 * (right + vp.field.max.x)];
    let near = usize::from(hit.x >= vp.field.center().x);
    let inner = hit.x.clamp(left + half.x, right - half.x);
    for x in [gutters[near], gutters[1 - near], inner, vp.field.center().x] {
        if x - half.x < left || x + half.x > right { continue; }
        let y = hit.y.clamp(top + half.y, bottom - half.y);
        for row in 0..=((bottom - top) / extent.y).ceil() as usize {
            let dy = row as f32 * (extent.y + 1.0);
            for cy in [y - dy, y + dy] {
                let rect = egui::Rect::from_center_size(Pos2::new(x, cy), extent);
                if rect.min.y >= top && rect.max.y <= bottom
                    && occupied.iter().all(|r| !r.intersects(rect)) {
                    return Some(rect);
                }
            }
        }
    }
    None
}

// The final rock and its bonus are separate scoring events at the same
// position. Keep their values in one centred line, away from the HUD.
fn combine_wave_awards(popups: &mut Vec<Popup>, fragment_bonus: bool) {
    // A fragment has no matching direct-hit popup. Leave any older score alone.
    if fragment_bonus {
        if let Some(bonus) = popups.last_mut() {
            bonus.wave = true;
            bonus.text = format!("WAVE {}", bonus.text);
            bonus.at = Vec2::new(0.5, 1.55);
            bonus.color = theme::GOLD;
            bonus.size = 15.0;
            bonus.drift = -16.0;
        }
        return;
    }
    let [.., rock, bonus] = popups.as_mut_slice() else { return };
    rock.wave = true;
    rock.text = format!("{}  WAVE {}", rock.text, bonus.text);
    rock.at = Vec2::new(0.5, rock.at.y.min(1.65));
    rock.color = theme::GOLD;
    rock.size = 15.0;
    rock.drift = -16.0;
    popups.pop();
}

/// How a `+N` float looks, by what it is worth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FloatTier {
    /// 1 to 3: the band's colour, small.
    Cool,
    /// 4 to 7: orange.
    Warm,
    /// 8 and up: gold, bigger, with a short spark.
    Hot,
}

/// The tier of a float worth `points` (a Bullseye ring's x3 values use the same bands).
pub fn float_tier(points: u32) -> FloatTier {
    match points {
        0..=3 => FloatTier::Cool,
        4..=7 => FloatTier::Warm,
        _ => FloatTier::Hot,
    }
}

impl FloatTier {
    /// Text size in points.
    pub fn size(self) -> f32 {
        match self {
            FloatTier::Cool => 24.0,
            FloatTier::Warm => 30.0,
            FloatTier::Hot => 38.0,
        }
    }

    /// Colour: `band` for cool, orange for warm, gold for hot.
    pub fn color(self, band: Color32) -> Color32 {
        match self {
            FloatTier::Cool => band,
            FloatTier::Warm => ORANGE,
            FloatTier::Hot => theme::GOLD,
        }
    }
}

/// The warm tier's colour.
const ORANGE: Color32 = Color32::from_rgb(0xFB, 0x92, 0x3C);
/// The scoring rule in one line (the list header and the pre-start card).
pub const HINT: &str = "Hit the back wall. Faster hits score more.";
/// Seconds a float lives.
const FLOAT_SECS: f32 = 1.2;

/// A ring that grows out of a place on the field (a fixture arriving, a ring moving).
struct Flare {
    at: Vec2,
    age: f32,
    color: Rgba,
    size: f32,
}

pub struct ArcadeRunScreen {
    kind: ArcadeKind,
    game: Box<dyn Arcade>,
    scene: GameScene,
    roster: StyledRoster,
    view: Option<FieldView>,
    thumbs_field: Vec<Vec2>,
    pub phase: Phase,
    phase_t: f32,
    t: f32,
    paused: bool,
    bot: Option<BotController>,
    popups: Vec<Popup>,
    flares: Vec<Flare>,
    sparkles: Sparkles,
    seed: u64,
    last_beat: Option<u32>,
    score_flash: f32,
    /// What the last scoring hit was worth (the HUD's small line).
    last_points: Option<u32>,
    /// Seconds since the goal (the linger before the card).
    over_t: Option<f32>,
    pub outcome: Option<ArcadeOutcome>,
    total: u64,
    before_best: u32,
    best_loaded: bool,
    celebrated: bool,
    stats: super::game::SceneStats,
    sharing: ResultSharing,
    run_owner: Option<nostr::PublicKey>,
    assisted: bool,
}

impl ArcadeRunScreen {
    pub fn new(kind: ArcadeKind) -> ArcadeRunScreen {
        Self::with_seed(kind, std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1))
    }

    pub fn with_seed(kind: ArcadeKind, seed: u64) -> ArcadeRunScreen {
        ArcadeRunScreen {
            kind,
            game: kind.create_with(seed, Tunables::default()),
            scene: {
                let mut s = GameScene::new(seed ^ 0xA4C);
                s.set_accent(accent(kind));
                s
            },
            roster: StyledRoster::default(),
            view: None,
            thumbs_field: Vec::new(),
            phase: Phase::Countdown,
            phase_t: 0.0,
            t: 0.0,
            paused: false,
            bot: None,
            popups: Vec::new(),
            flares: Vec::new(),
            sparkles: Sparkles::new(seed ^ 0x5A),
            seed,
            last_beat: None,
            score_flash: 0.0,
            last_points: None,
            over_t: None,
            outcome: None,
            total: 0,
            before_best: 0,
            best_loaded: false,
            celebrated: false,
            stats: Default::default(),
            sharing: ResultSharing::default(),
            run_owner: None,
            assisted: false,
        }
    }

    /// Let a bot play (`--autoplay`, screenshots, tests): a sharp bouncer that does not catch
    /// (the core's difficulty table used skill 0.7; a screenshot wants the run to last).
    pub fn autoplay(mut self) -> ArcadeRunScreen {
        self.assisted = true;
        self.bot = Some(BotController::with_tuning(BotTuning { catch_chance: 0.0, ..BotTuning::at_skill(1.0) }, self.seed));
        self
    }

    /// Skip the 3-2-1 (screenshots, tests).
    pub fn started(mut self) -> ArcadeRunScreen {
        self.phase = Phase::Run;
        self.phase_t = 0.0;
        self
    }

    pub fn arcade_kind(&self) -> ArcadeKind {
        self.kind
    }

    pub fn game(&self) -> &dyn Arcade {
        self.game.as_ref()
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    /// Take the bot's hands off the band, so the next ball is lost (screenshot staging, tests).
    pub fn release_bot(&mut self) {
        self.bot = None;
    }

    /// Seconds since the result card appeared (0 before).
    pub fn result_age(&self) -> f32 {
        if self.phase == Phase::Result {
            self.phase_t
        } else {
            0.0
        }
    }

    pub fn act(&mut self, a: ArcadeRunAction, ctx: &mut Ctx) -> Transition {
        match a {
            ArcadeRunAction::Resume => {
                self.paused = false;
                Transition::None
            }
            ArcadeRunAction::Again => {
                let mut s = ArcadeRunScreen::new(self.kind);
                if ctx.opts.autoplay || self.bot.is_some() {
                    s = s.autoplay();
                }
                Transition::To(Box::new(s))
            }
            ArcadeRunAction::Arcade => {
                ctx.audio.set_hum(None);
                Transition::To(Box::new(ArcadeScreen::new()))
            }
        }
    }

    fn completed_result(&self) -> Option<ArcadeResult> {
        let outcome = self.outcome?;
        if self.assisted || self.phase != Phase::Result { return None; }
        Some(ArcadeResult { persona: self.run_owner?, kind: self.kind, score: outcome.score, duration: self.game.elapsed() as u32, new_best: outcome.new_best })
    }

    #[cfg(test)]
    pub(crate) fn stage_sharing(&mut self, persona: nostr::PublicKey, enabled: bool, composer: bool) {
        self.phase = Phase::Result;
        self.phase_t = 2.0;
        self.outcome = Some(ArcadeOutcome { score: self.game.score(), best: self.game.score(), new_best: true });
        self.run_owner = Some(persona);
        self.assisted = false;
        self.sharing.access.stage_status(persona, enabled);
        if composer {
            if let Some(result) = self.completed_result() { self.sharing.open(result, SharingScope::Note); }
        }
    }

    fn finish(&mut self, ctx: &mut Ctx) {
        let (mut progress, _) = SoloProgress::load(ctx.data_dir);
        self.before_best = progress.arcade_best(self.kind);
        let outcome = progress.record_arcade(self.kind, self.game.score());
        self.total = progress.arcade_total();
        progress.save_best_effort(ctx.data_dir);
        self.outcome = Some(outcome);
        self.phase = Phase::Result;
        self.phase_t = 0.0;
        self.sparkles.clear();
        ctx.audio.set_hum(None);
    }

    /// Field coordinates to screen points, with the shake offset.
    fn fp(&self, ctx: &Ctx, p: Vec2) -> Vec2 {
        ctx.viewport.to_screen(p) + self.scene.offset()
    }

    fn handle_input(&mut self, ctx: &mut Ctx) {
        let vp = ctx.viewport;
        let _ = ctx.thumbs.take_taps();
        let dt = ctx.dt.clamp(0.0, 0.1);
        let touches = if let Some(b) = self.bot.as_mut() {
            let sim = self.game.sim();
            let mut hands = b.update(sim, dt);
            if self.kind == ArcadeKind::Pegs && self.game.returns() == 0 {
                // Aim the demo's opening shot away from the empty centre lane.
                hands[1].y = hands[0].y + 0.05;
            }
            if self.kind == ArcadeKind::Juggler && sim.splits_minted() == 0 {
                // Demonstrate an actual pinch with the same input path as a player.
                let x = sim.balls().first().map_or(0.5, |ball| ball.pos.x.clamp(0.10, 0.90));
                hands = [Vec2::new(x - 0.10, 0.26), Vec2::new(x + 0.10, 0.26)];
            }
            hands.to_vec()
        } else {
            ctx.thumbs.field_points(self.game.sim().shard_hazard()).into_iter().map(|p| vp.to_field(p)).collect()
        };
        self.thumbs_field = touches.clone();
        self.game.set_touches(&touches);
    }

    /// Float a `+points` where the points were scored. A wall hit floats just below the
    /// wall; in the Fog, just below the fog's fade at the ball's x, so it gives away
    /// nothing about how high the ball is.
    fn float_at(&mut self, ctx: &Ctx, points: u32, pos: Vec2) {
        let tier = float_tier(points);
        let band = self.roster.players.first().map_or(theme::ACCENT, |p| p.2.a_egui());
        let top = self.game.sim().extras().ceiling.unwrap_or(self.game.sim().tunables().field_h);
        let at_wall = pos.y >= top - 0.2;
        let (at, drift) = match self.game.fog_y() {
            Some(fy) => (Vec2::new(pos.x.clamp(0.1, 0.9), fy - FOG_EDGE - 0.05), 22.0),
            None if at_wall => (Vec2::new(pos.x.clamp(0.1, 0.9), pos.y - 0.12), 22.0),
            None => (pos, -36.0),
        };
        if tier == FloatTier::Hot && !matches!(self.kind, ArcadeKind::Pegs | ArcadeKind::PileUp) {
            let c = self.fp(ctx, at);
            self.sparkles.burst(c, theme_gold(), 10);
        }
        self.popups.push(Popup { wave: false, text: format!("+{points}"), age: 0.0, color: tier.color(band), at, size: tier.size(), drift });
    }

    /// True while a `+N` float is on screen and still young (for the screenshots).
    pub fn float_showing(&self) -> bool {
        self.popups.iter().any(|p| p.age > 0.12 && p.age < 0.9)
    }

    /// Fog: true while a ball is partway into the fade (for the screenshots).
    pub fn ball_in_fog_fade(&self) -> bool {
        let Some(fy) = self.game.fog_y() else { return true };
        self.game.sim().balls().iter().any(|b| b.pos.y > fy - FOG_EDGE * 0.7 && b.pos.y < fy - FOG_EDGE * 0.2)
    }

    fn react(&mut self, ctx: &mut Ctx) {
        let evs: Vec<ArcadeEvent> = self.game.events().to_vec();
        let acc = Rgba::hex(accent(self.kind));
        let mut fragment_bonus = false;
        for ev in evs {
            match ev {
                ArcadeEvent::Field(fe) => {
                    self.scene.on_event(&SessionEvent::Field(fe), self.view.as_ref(), &self.roster, ctx.audio, ctx.haptics);
                }
                ArcadeEvent::Spawned { .. } | ArcadeEvent::Over => {}
                ArcadeEvent::RockHit { .. } => ctx.audio.play(Sfx::Bumper),
                ArcadeEvent::Scored { points, pos, speed, .. } => {
                    fragment_bonus = self.kind == ArcadeKind::Pegs && speed == 0.0;
                    if self.kind == ArcadeKind::Fog { ctx.audio.play(Sfx::Twang(0.2)); }
                    self.score_flash = 1.0;
                    self.last_points = Some(points);
                    self.float_at(ctx, points, pos);
                }
                ArcadeEvent::Added { what, pos } => {
                    ctx.audio.play(Sfx::Twang(0.15));
                    let col = match what {
                        Fixture::Portal => hole_teal().whiten(0.3),
                        _ => acc.whiten(0.2),
                    };
                    self.flares.push(Flare { at: pos, age: 0.0, color: col, size: 0.16 });
                    self.sparkles.burst(self.fp(ctx, pos), col, 10);
                }
                ArcadeEvent::Collapsed { pos } => {
                    ctx.audio.play(Sfx::Whoosh);
                    self.sparkles.burst(self.fp(ctx, pos), hole_violet().whiten(0.3), 14);
                }
                ArcadeEvent::PortalOut { pos, .. } => {
                    ctx.audio.play(Sfx::Chirp);
                    self.sparkles.burst(self.fp(ctx, pos), hole_teal().whiten(0.3), 22);
                    self.flares.push(Flare { at: pos, age: 0.0, color: hole_teal().whiten(0.3), size: 0.18 });
                }
                // GameScene draws the shared fade or shockwave at the
                // physical break position. Exact finishes shed no sparks.
                ArcadeEvent::Popped { .. } => {}
                ArcadeEvent::RingMoved { pos } => {
                    self.flares.push(Flare { at: pos, age: 0.0, color: acc.whiten(0.3), size: 0.14 });
                }
                ArcadeEvent::BoardCleared => {
                    combine_wave_awards(&mut self.popups, fragment_bonus);
                    ctx.audio.play(Sfx::Twang(0.6));
                    ctx.haptics.pulse(Pulse::Catch);
                    let c = self.fp(ctx, Vec2::new(0.5, 1.45));
                    self.sparkles.burst(c, theme_gold(), 40);
                }
                ArcadeEvent::Redropped { .. } => ctx.audio.play(Sfx::UiTick),
            }
        }
    }
}

fn theme_gold() -> Rgba {
    Rgba::hex(0xfbbf24)
}

impl Screen for ArcadeRunScreen {
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::ArcadeRun
    }

    fn hud_height(&self) -> f32 {
        HUD_H
    }

    /// Back: the result card leaves for the list; a run opens its pause menu.
    fn back(&mut self, ctx: &mut Ctx) -> Transition {
        if self.sharing.back() { return Transition::None; }
        match self.phase {
            Phase::Result => self.act(ArcadeRunAction::Arcade, ctx),
            Phase::Countdown | Phase::Run => {
                self.paused = !self.paused;
                Transition::None
            }
        }
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        let dt = ctx.dt.clamp(0.0, 0.1);
        self.t += dt;
        // My thumb offset runs on my field (the demo bot drives with the defaults).
        if self.bot.is_none() {
            self.game.set_grip(ctx.profile.grip());
        }
        if !self.best_loaded {
            self.best_loaded = true;
            self.run_owner = ctx.online.persona();
            self.before_best = SoloProgress::load_or_default(ctx.data_dir).arcade_best(self.kind);
        }
        if self.phase == Phase::Result && self.completed_result().is_some() {
            self.sharing.tick(ctx);
        }
        if self.roster.players.is_empty() {
            self.roster = StyledRoster { players: vec![(0, ctx.online.play_name(&ctx.profile.name), ctx.profile.style)] };
        }
        if self.paused {
            ctx.audio.set_hum(None);
            ctx.thumbs.take_taps();
            return Transition::None;
        }
        self.phase_t += dt;
        for p in &mut self.popups {
            p.age += dt;
        }
        self.popups.retain(|p| p.age < FLOAT_SECS);
        for f in &mut self.flares {
            f.age += dt;
        }
        self.flares.retain(|f| f.age < 0.7);
        self.score_flash = (self.score_flash - dt * 3.0).max(0.0);
        match self.phase {
            Phase::Countdown => {
                self.handle_input(ctx);
                let n = (COUNTDOWN_SECS - self.phase_t).ceil().max(0.0) as u32;
                if n >= 1 && self.last_beat != Some(n) {
                    self.last_beat = Some(n);
                    ctx.audio.play(Sfx::Count { n: n as u8 });
                }
                if self.phase_t >= COUNTDOWN_SECS {
                    self.phase = Phase::Run;
                    self.phase_t = 0.0;
                    ctx.audio.play(Sfx::Go);
                }
                self.view = Some(FieldView::from_sim(self.game.sim(), 0.0, Vec::new()));
            }
            Phase::Run => {
                self.handle_input(ctx);
                self.game.step(dt);
                self.view = Some(FieldView::from_sim(self.game.sim(), 0.0, Vec::new()));
                self.react(ctx);
                self.sparkles.update(dt);
                let holding = self.view.as_ref().and_then(|v| v.band.as_ref()).filter(|b| b.state == BandState::Holding);
                ctx.audio.set_band(self.view.as_ref().and_then(|v| v.band.as_ref()));
                if let Some(v) = &self.view {
                    self.stats.max_ball_speed = v.balls.iter().map(|b| b.vel.length()).fold(0.0, f32::max);
                    self.stats.held_for = if holding.is_some() { self.stats.held_for + dt } else { 0.0 };
                }
                if self.game.finished() {
                    let t = self.over_t.get_or_insert(0.0);
                    *t += dt;
                    if *t >= GOAL_LINGER {
                        self.finish(ctx);
                    }
                }
            }
            Phase::Result => {
                ctx.thumbs.take_taps();
                if !self.celebrated && self.phase_t >= COUNT_UP {
                    self.celebrated = true;
                    let w = ctx.viewport.screen.x;
                    let c = Vec2::new(w * 0.5, Self::score_y(ctx));
                    if self.outcome.is_some_and(|o| o.new_best) {
                        let gold = theme_gold();
                        self.sparkles.burst(c, gold, 40);
                        self.sparkles.shower(c - Vec2::new(0.0, 120.0), w - 40.0, &[gold, Rgba::hex(accent(self.kind))]);
                        ctx.audio.play(Sfx::Fire { power: true, tension: 0.9 });
                        ctx.haptics.pulse(Pulse::PowerFire);
                    } else {
                        ctx.audio.play(Sfx::Twang(0.3));
                    }
                }
                let before = self.phase_t - dt;
                let score = self.game.score();
                if before < COUNT_UP && ((before * 14.0) as u32) != ((self.phase_t * 14.0) as u32) && score > 0 {
                    ctx.audio.play(Sfx::UiTick);
                }
                self.sparkles.update(dt);
            }
        }
        self.scene.update(dt, self.view.as_ref(), &self.roster);
        ctx.backdrop.speed01 = self.scene.speed01;
        Transition::None
    }

    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let vp = ctx.viewport;
        if self.phase != Phase::Result {
            self.scene.ball_fog = self.game.fog_y().map(|fy| (fy - FOG_EDGE, fy));
            for (pos, radius) in self.game.approaching() {
                let c = self.fp(ctx, pos);
                let r = vp.scale() * radius;
                let edge: Vec<_> = (0..=9).map(|i| {
                    let a = (i % 9) as f32 * std::f32::consts::TAU / 9.0;
                    c + Vec2::from_angle(a) * r * (0.92 + 0.08 * (a * 4.0).cos())
                }).collect();
                canvas.polyline(&edge, 1.1, Rgba::hex(0xf7a4aa).intensity(0.50), 1.0);
            }
            if let Some(v) = self.view.take() {
                self.scene.draw(canvas, &vp, &v, &self.roster, &self.thumbs_field);
                self.view = Some(v);
            } else {
                let v = FieldView::from_sim(self.game.sim(), 0.0, Vec::new());
                self.scene.draw(canvas, &vp, &v, &self.roster, &[]);
            }
            self.draw_portals(ctx, canvas);
            self.draw_ceiling(ctx, canvas);
            self.draw_flares(ctx, canvas);
            self.sparkles.draw(canvas);
            self.draw_fog(ctx, canvas);
            self.draw_hud(ctx, canvas);
        } else {
            self.draw_result(ctx, canvas);
        }
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let mut out = Transition::None;
        match self.phase {
            Phase::Countdown | Phase::Run => {
                self.ui_hud(egui, ctx);
                if self.paused {
                    out = self.ui_pause(egui, ctx);
                }
            }
            Phase::Result => out = self.ui_result(egui, ctx),
        }
        out
    }

    fn frame_params(&self) -> FrameParams {
        FrameParams { flash: self.scene.flash_params(), ..FrameParams::default() }
    }

    fn stage_stats(&self) -> Option<super::game::SceneStats> {
        Some(self.stats)
    }

    fn release(&mut self, ctx: &mut Ctx) {
        ctx.audio.set_hum(None);
    }
}

// ─── Drawing the field's extras ─────────────────────────────────────────────

impl ArcadeRunScreen {
    /// Squeeze's roof: dead space above it dimmed, the bar itself glowing, shifting
    /// from the game's colour to red as it nears the floor.
    fn draw_ceiling(&self, ctx: &Ctx, canvas: &mut Canvas) {
        let Some(y) = self.game.sim().extras().ceiling else { return };
        let k = ctx.viewport.scale();
        let top = self.game.sim().tunables().field_h;
        if y < top - 1e-3 {
            let a = self.fp(ctx, Vec2::new(0.0, top));
            let b = self.fp(ctx, Vec2::new(1.0, y));
            canvas.round_rect((a + b) * 0.5, (b - a).abs() * 0.5 + Vec2::new(0.0, 0.0), 0.0, Rgba([0.004, 0.005, 0.018, 0.78]));
        }
        // 0 at the open roof, 1 at the floor (ZONE_TOP + 0.40 = 0.96).
        let low = ((top - y) / (top - 0.96)).clamp(0.0, 1.0);
        let col = Rgba::hex(accent(self.kind)).lerp(Rgba::hex(0xff2d3d), low * 0.5);
        let pulse = 0.85 + 0.15 * (self.t * (3.0 + 4.0 * low)).sin();
        let l = self.fp(ctx, Vec2::new(0.0, y));
        let r = self.fp(ctx, Vec2::new(1.0, y));
        canvas.glow_line(l, r, 10.0 + 6.0 * low, col.intensity(0.2 + 0.25 * low));
        canvas.capsule(l, r, 2.6, col.whiten(0.25).intensity(1.7 * pulse), 1.0);
        // Chevrons hang off the bar, pointing down: it is coming.
        let n = 9;
        for i in 0..n {
            let x = (i as f32 + 0.5) / n as f32;
            let c = self.fp(ctx, Vec2::new(x, y)) + Vec2::new(0.0, 8.0 + 2.0 * (self.t * 3.0 + i as f32).sin());
            canvas.polyline(&[c + Vec2::new(-5.0, -2.0), c + Vec2::new(0.0, 3.0), c + Vec2::new(5.0, -2.0)], 1.1, col.intensity(0.55 * pulse), 1.0);
        }
        let _ = k;
    }

    /// Cover trails and sparks across the whole viewport. Restore the fixed arena rim.
    fn draw_fog(&self, ctx: &Ctx, canvas: &mut Canvas) {
        let Some(fy) = self.game.fog_y() else { return };
        let w = ctx.viewport.screen.x;
        let k = ctx.viewport.scale();
        let edge = self.fp(ctx, Vec2::new(0.0, fy)).y;
        let bottom = edge + k * FOG_EDGE;
        let tint = Rgba::hex(0x111135);
        if edge > 0.0 {
            canvas.round_rect(Vec2::new(w, edge) * 0.5, Vec2::new(w, edge) * 0.5, 0.0, tint);
        }
        for i in 0..32 {
            let u = (i as f32 + 0.5) / 32.0;
            let y = bottom - u * k * FOG_EDGE;
            canvas.round_rect(Vec2::new(w * 0.5, y), Vec2::new(w * 0.5, k * FOG_EDGE / 64.0 + 0.1), 0.0, tint.alpha(u*u*(3.0-2.0*u)));
        }
        let origin = self.fp(ctx, Vec2::new(0.5, 2.0));
        let time = self.game.elapsed();
        for i in 0..24 {
            let n = i as f32;
            let x = w * (0.5 + 0.52 * (n * 2.4 + 0.07 * time).cos());
            let y = edge * (0.1 + 0.8 * (n * 0.618).fract());
            let color = [0x684cff, 0x149cdc, 0xce52c8][i % 3];
            canvas.glow(Vec2::new(x, y), (w * 0.42).min((bottom-y).max(1.0)), Rgba::hex(color).intensity(0.16));
        }
        for i in 0..346 {
            let n = i as f32;
            let phase = (n * 0.75488 + time * (0.035 + 0.03 * (n * 0.39).fract())).fract();
            let d = Vec2::from_angle(n * 2.39996);
            let pos = origin + d * (phase * phase * ctx.viewport.screen.length());
            if pos.y < 0.0 || pos.y > bottom || pos.x < 0.0 || pos.x > w { continue }
            let alpha = ((bottom-pos.y)/(k*FOG_EDGE)).clamp(0.0,1.0);
            canvas.circle_add(pos, (0.35 + phase).min(k*0.008), Rgba::hex(0xb3eaff).intensity(alpha*(0.25+phase)));
        }
        let rim = [Vec2::new(0.0,fy.min(2.0)),Vec2::new(0.0,2.0),Vec2::new(1.0,2.0),Vec2::new(1.0,fy.min(2.0))].map(|v| self.fp(ctx,v));
        canvas.polyline(&rim, 1.1, Rgba::hex(0x85bfff).intensity(0.65), 1.0);
        let hud = ctx.viewport.hud;
        canvas.round_rect(hud.center(), Vec2::new(w, hud.height())*0.5, 0.0, Rgba([0.01,0.01,0.06,0.82]));
    }

    /// Portals: a dark core ringed by spinning arcs; the arcs speed up and the glow rises
    /// while balls are on their way out.
    fn draw_portals(&self, ctx: &Ctx, canvas: &mut Canvas) {
        let k = ctx.viewport.scale();
        let violet = hole_violet();
        let teal = hole_teal();
        let sim = self.game.sim();
        for (i, mass) in self.game.masses().iter().copied().enumerate() {
            let c = self.fp(ctx, sim.extras().wells[i].pos);
            canvas.glow(c, k*(0.08+0.12*mass), violet.intensity(0.7*mass));
            canvas.ring(c, k*(0.055+0.035*mass), 1.0+mass, teal.intensity(0.25+mass), 1.0);
        }
        let warnings = self.game.warnings();
        let entries = sim.extras().portals.iter().map(|p| (p.pos, p.radius, 0.0))
            .chain(sim.rings_at(sim.time()).into_iter().map(|(_,p,r)| (p,r,0.0)))
            .chain(warnings.iter().map(|(p,_,left)| (*p,0.06,1.0-*left/twang_core::PORTAL_DELAY)));
        for (pos, radius, glow) in entries {
            let c = self.fp(ctx, pos);
            let r = radius * k;
            let spin = self.t * (1.6 + 5.0 * glow);
            canvas.glow(c, r * (2.4 + 1.6 * glow), violet.intensity(0.3 + 0.7 * glow));
            canvas.circle(c, r * 0.9, Rgba([0.004, 0.004, 0.02, 0.92]));
            for arm in 0..3 {
                let base = spin + arm as f32 * std::f32::consts::TAU / 3.0;
                let col = if arm % 2 == 0 { violet } else { teal };
                for ring in 0..2 {
                    let rad = r * (1.0 - 0.34 * ring as f32);
                    let a0 = base * if ring == 0 { 1.0 } else { -1.3 } + ring as f32 * 1.1;
                    let pts: Vec<Vec2> = (0..=10)
                        .map(|s| {
                            let a = a0 + 1.35 * s as f32 / 10.0;
                            c + Vec2::new(a.cos(), -a.sin()) * rad
                        })
                        .collect();
                    canvas.polyline(&pts, 1.6 + 0.8 * glow, col.whiten(0.25 + 0.4 * glow).intensity(1.4 + 1.6 * glow), 1.0);
                }
            }
            canvas.ring(c, r * 1.12 + glow * r * 0.25 * (self.t * 10.0).sin().abs(), 1.0, teal.intensity(0.35 + 0.8 * glow), 1.0);
            canvas.circle_add(c, r * 0.16, Rgba::WHITE.intensity(0.4 + 1.6 * glow));
        }
        // The multiplayer warning's luminous shaft and travelling chevrons,
        // here following the locked velocity in any direction.
        for (pos, velocity, left) in warnings {
            let c = self.fp(ctx, pos);
            let delta = Vec2::new(velocity.x,-velocity.y) * (k * 0.09);
            let d = delta.normalize_or_zero();
            let start = c + d * (0.075 * k);
            let tip = start + delta;
            let side = Vec2::new(-d.y,d.x);
            let col = if velocity.y < -2.0 { Rgba::hex(0xff8665) } else { Rgba::hex(0x86fff8) };
            canvas.glow_line(start, tip, k * 0.025, col.intensity(0.32));
            canvas.capsule(start, tip, 2.8, Rgba::hex(0x030521), 0.0);
            canvas.capsule(start, tip, 1.2, col.intensity(1.3), 1.0);
            for t in [1.0, 0.35 + 0.35 * (1.0 - (left * 2.0).fract())] {
                let end = start + delta*t;
                for sign in [-1.0,1.0] {
                    let base = end - (d * 0.021 + side * sign * 0.018) * k;
                    canvas.capsule(base, end, 1.5, col.whiten(0.3).intensity(1.5), 1.0);
                }
            }
        }
    }

    fn draw_flares(&self, ctx: &Ctx, canvas: &mut Canvas) {
        let k = ctx.viewport.scale();
        for f in &self.flares {
            let u = (f.age / 0.7).clamp(0.0, 1.0);
            let c = self.fp(ctx, f.at);
            canvas.ring(c, f.size * k * (0.4 + 1.1 * u), 2.4 * (1.0 - u), f.color.intensity(2.0 * (1.0 - u)), 1.0);
        }
    }

    fn draw_hud(&self, ctx: &Ctx, canvas: &mut Canvas) {
        let hud = ctx.viewport.hud;
        let w = ctx.viewport.screen.x;
        let acc = Rgba::hex(accent(self.kind));
        let y = hud.max.y - 10.0;
        canvas.capsule(Vec2::new(16.0, y), Vec2::new(w - 16.0, y), 1.5, Rgba([0.05, 0.06, 0.12, 1.0]), 0.0);
        // The bar fills towards your best, then stays full.
        let best = self.before_best.max(1) as f32;
        let frac = (self.game.score() as f32 / best).clamp(0.0, 1.0);
        if frac > 0.0 {
            canvas.capsule(Vec2::new(16.0, y), Vec2::new(16.0 + (w - 32.0) * frac, y), 1.5, acc.intensity(if frac >= 1.0 { 2.0 } else { 1.3 }), 1.0);
        }
    }
}

// ─── The HUD and the cards ──────────────────────────────────────────────────

impl ArcadeRunScreen {
    /// A game-specific readout for the HUD's second row, or None for the clock.
    fn readout(&self) -> (&'static str, String) {
        let sim = self.game.sim();
        let ex = sim.extras();
        match self.kind {
            ArcadeKind::PileUp => ("FIXTURES", (ex.wells.len() + ex.bumpers.len() + ex.portals.len()).to_string()),
            ArcadeKind::Juggler => ("BALLS", format!("{}  ×{}", sim.balls().len(), sim.balls().len().saturating_sub(1))),
            ArcadeKind::Pegs => ("WAVE", self.game.wave().to_string()),
            ArcadeKind::Orbit => ("WELLS", ex.wells.len().to_string()),
            ArcadeKind::Speedball => ("SPEED", format!("×{:.2}", self.game.multiplier())),
            _ => {
                let s = self.game.elapsed() as u32;
                ("TIME", format!("{}:{:02}", s / 60, s % 60))
            }
        }
    }

    fn ui_hud(&self, egui: &egui::Context, ctx: &Ctx) {
        let vp = ctx.viewport;
        let w = vp.screen.x;
        let hud = vp.hud;
        let p = egui.layer_painter(egui::LayerId::background());
        let acc = color32(accent(self.kind));
        let cy = hud.min.y + 17.0;
        widgets::spaced_text_left(&p, Pos2::new(14.0, cy), &self.kind.name().to_uppercase(), theme::ui_bold(12.5), acc, 1.6);
        let best = self.before_best;
        p.text(Pos2::new(w - 14.0, cy + 1.0), Align2::RIGHT_CENTER, if best > 0 { format!("BEST {best}") } else { "NO BEST YET".to_string() }, theme::ui_bold(11.0), theme::TEXT_DIM);
        // The score, big.
        let pop = 1.0 + 0.22 * self.score_flash;
        widgets::shadow_text(&p, Pos2::new(w * 0.5, hud.min.y + 58.0), Align2::CENTER_CENTER, &self.game.score().to_string(), theme::title(46.0 * pop), theme::TEXT);
        // Second row: returns and the last hit (or a hint), and the game's own readout.
        let row = hud.max.y - 26.0;
        let left = match self.last_points {
            Some(n) => format!("RETURNS {}  ·  LAST +{n}", self.game.returns()),
            None if self.kind == ArcadeKind::Juggler && self.game.sim().balls().len() == 1 => "PINCH TO SPLIT".to_owned(),
            None => format!("RETURNS {}", self.game.returns()),
        };
        p.text(Pos2::new(14.0, row), Align2::LEFT_CENTER, left, theme::ui_bold(11.5), theme::TEXT_DIM);
        let (label, val) = self.readout();
        p.text(Pos2::new(w - 14.0, row), Align2::RIGHT_CENTER, format!("{label} {val}"), theme::ui_bold(11.5), theme::TEXT_DIM);
        // Reserve the combined wave award first. Its text and animation
        // stay unchanged. In dense rallies give newer impact labels priority.
        let rocks = matches!(self.kind, ArcadeKind::Pegs | ArcadeKind::PileUp);
        let mut occupied = Vec::new();
        if rocks && !self.popups.is_empty() {
            if let Some(view) = &self.view {
                for &(pos, _, age) in &view.rock_bursts {
                    if age < 0.32 {
                        let c = self.fp(ctx, pos);
                        occupied.push(egui::Rect::from_center_size(Pos2::new(c.x, c.y), egui::Vec2::splat(0.24 * vp.scale())));
                    }
                }
                for rock in &view.rocks {
                    let c = self.fp(ctx, rock.pos);
                    let radius = rock.radius * vp.scale() * 1.15 + 3.0;
                    occupied.push(egui::Rect::from_center_size(Pos2::new(c.x, c.y), egui::Vec2::splat(2.0 * radius)));
                }
            }
        }
        let mut draw = |pop: &Popup, impact: bool| {
            let k = (pop.age / FLOAT_SECS).clamp(0.0, 1.0);
            let a = (1.0 - k * k).clamp(0.0, 1.0);
            let s = self.fp(ctx, pop.at);
            let grow = 1.0 + 0.3 * (1.0 - (pop.age / 0.18).clamp(0.0, 1.0));
            let mut at = Pos2::new(s.x, s.y + k.sqrt() * pop.drift);
            let mut size = pop.size * grow;
            if impact {
                size = (pop.size * 0.68).min(21.0);
                let measured = p.layout_no_wrap(pop.text.clone(), theme::title(size), pop.color).size();
                // In a saturated frame the HUD still shows the total and
                // last hit. Omit an older float rather than paint over a rock.
                let Some(rect) = impact_label(&vp, s, measured, &occupied) else { return };
                at = rect.center();
                occupied.push(rect);
            }
            let drawn = widgets::shadow_text(&p, at, Align2::CENTER_CENTER, &pop.text, theme::title(size), pop.color.gamma_multiply(a));
            if rocks && !impact { occupied.push(drawn.expand(4.0)); }
        };
        if rocks {
            for pop in self.popups.iter().filter(|p| p.wave) { draw(pop, false); }
            for pop in self.popups.iter().rev().filter(|p| !p.wave) { draw(pop, true); }
        } else {
            for pop in &self.popups { draw(pop, false); }
        }
        // Countdown / GO.
        let center = vp.field.center();
        if self.phase == Phase::Countdown {
            let left = COUNTDOWN_SECS - self.phase_t;
            let n = left.ceil().clamp(1.0, 3.0) as u32;
            let frac = left.fract();
            let pop = 1.0 + 0.25 * frac * frac;
            let a = (0.35 + frac).min(1.0);
            widgets::shadow_text(&p, Pos2::new(center.x, center.y - 30.0), Align2::CENTER_CENTER, &n.to_string(), theme::title(110.0 * pop), theme::TEXT.gamma_multiply(a));
            p.text(Pos2::new(center.x, center.y + 50.0), Align2::CENTER_CENTER, "GET READY", theme::ui_bold(16.0), theme::TEXT_DIM);
            widgets::centered_text(&p, center.x, center.y + 72.0, self.kind.rule(), theme::body(13.5), acc, (w - 48.0).min(340.0));
            widgets::centered_text(&p, center.x, center.y + 98.0, match self.kind { ArcadeKind::Juggler => "One ball scores zero. Split to start scoring.", ArcadeKind::Pegs => "Tilt the band to aim. Clear a wave for +10.", _ => HINT }, theme::body(13.0), theme::TEXT_DIM, (w - 48.0).min(340.0));
        } else if self.phase == Phase::Run && self.phase_t < 0.7 {
            let a = 1.0 - self.phase_t / 0.7;
            widgets::shadow_text(&p, Pos2::new(center.x, center.y - 30.0), Align2::CENTER_CENTER, "GO!", theme::title(96.0 * (1.0 + (1.0 - a) * 0.3)), crate::render::color::player_egui(2).gamma_multiply(a));
        }
    }

    fn ui_pause(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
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
        let mut act = None;
        widgets::screen_area(egui, "arcade-pause", |ui| {
            if widgets::neon_button(ui, resume, "resume", "Resume", None, ButtonStyle::Primary(theme::ACCENT), true).clicked() {
                act = Some(ArcadeRunAction::Resume);
            }
            if widgets::neon_button(ui, restart, "restart", "Restart", None, ButtonStyle::Secondary(theme::GOLD), true).clicked() {
                act = Some(ArcadeRunAction::Again);
            }
            if widgets::neon_button(ui, leave, "leave", "Back to Arcade", None, ButtonStyle::Secondary(theme::DANGER), true).clicked() {
                act = Some(ArcadeRunAction::Arcade);
            }
        });
        match act {
            Some(a) => self.act(a, ctx),
            None => Transition::None,
        }
    }

    // ─── Result ─────────────────────────────────────────────────────────────

    fn compact(ctx: &Ctx) -> bool {
        ctx.viewport.screen.y < 640.0
    }

    fn score_y(ctx: &Ctx) -> f32 {
        ctx.viewport.insets.top + if Self::compact(ctx) { 148.0 } else { 215.0 }
    }

    fn result_buttons(ctx: &Ctx) -> [(ArcadeRunAction, Rect); 2] {
        let vp = &ctx.viewport;
        let w = vp.screen.x;
        let bw = (w - 48.0).min(340.0);
        let bottom = vp.screen.y - vp.insets.bottom - 24.0;
        [
            (ArcadeRunAction::Again, rect_cs(Vec2::new(w * 0.5, bottom - 44.0 - 12.0 - 32.0), Vec2::new(bw, 64.0))),
            (ArcadeRunAction::Arcade, rect_cs(Vec2::new(w * 0.5, bottom - 22.0), Vec2::new(bw, 44.0))),
        ]
    }

    fn counted(&self) -> u32 {
        let k = (self.phase_t / COUNT_UP).clamp(0.0, 1.0);
        let eased = 1.0 - (1.0 - k) * (1.0 - k);
        (self.game.score() as f32 * eased).round() as u32
    }

    fn draw_result(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let w = ctx.viewport.screen.x;
        let y = Self::score_y(ctx);
        let nb = self.outcome.is_some_and(|o| o.new_best);
        let hot = if nb { theme_gold() } else { Rgba::hex(accent(self.kind)) };
        canvas.glow(Vec2::new(w * 0.5, y), 210.0, hot.intensity(0.1 + 0.05 * (self.t * 2.0).sin()));
        let rr = if Self::compact(ctx) { 70.0 } else { 92.0 };
        canvas.ring(Vec2::new(w * 0.5, y), rr, 1.4, hot.intensity(0.5), 1.0);
        canvas.ring(Vec2::new(w * 0.5, y), rr + 8.0, 0.8, hot.intensity(0.25), 1.0);
        self.sparkles.draw(canvas);
        let acc = Rgba::hex(accent(self.kind));
        for (a, r) in Self::result_buttons(ctx) {
            widgets::button_glow(canvas, r, if a == ArcadeRunAction::Again { acc } else { Rgba::hex(0x6d7cff) }, if a == ArcadeRunAction::Again { 1.0 } else { 0.12 });
        }
    }

    fn ui_result(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        if self.sharing.showing() {
            self.sharing.ui(egui, ctx);
            return Transition::None;
        }
        let vp = ctx.viewport;
        let w = vp.screen.x;
        let p = egui.layer_painter(egui::LayerId::background());
        let top = vp.insets.top;
        let compact = Self::compact(ctx);
        let acc = color32(accent(self.kind));
        let Some(o) = self.outcome else { return Transition::None };
        widgets::spaced_text(&p, Pos2::new(w * 0.5, top + if compact { 38.0 } else { 70.0 }), "GAME OVER", theme::title(30.0), theme::TEXT, 3.0);
        p.text(Pos2::new(w * 0.5, top + if compact { 64.0 } else { 100.0 }), Align2::CENTER_CENTER, self.kind.name(), theme::ui_medium(15.0), acc);
        let y = Self::score_y(ctx);
        widgets::shadow_text(&p, Pos2::new(w * 0.5, y - 6.0), Align2::CENTER_CENTER, &self.counted().to_string(), theme::title(if compact { 58.0 } else { 76.0 }), theme::TEXT);
        p.text(Pos2::new(w * 0.5, y + if compact { 32.0 } else { 40.0 }), Align2::CENTER_CENTER, if o.score == 1 { "POINT" } else { "POINTS" }, theme::ui_bold(13.0), theme::TEXT_DIM);
        let mut ly = y + if compact { 78.0 } else { 108.0 };
        if self.phase_t >= COUNT_UP {
            if o.new_best {
                widgets::spaced_text(&p, Pos2::new(w * 0.5, ly), "NEW BEST", theme::title(20.0), theme::GOLD, 3.0);
            } else {
                p.text(Pos2::new(w * 0.5, ly), Align2::CENTER_CENTER, format!("Best {}", o.best), theme::ui_bold(16.0), theme::TEXT_DIM);
            }
            ly += if compact { 26.0 } else { 34.0 };
            let delta = o.best.saturating_sub(self.before_best);
            let total = if delta > 0 {
                format!("Arcade total {}  (+{delta})", self.total)
            } else {
                format!("Arcade total {}", self.total)
            };
            p.text(Pos2::new(w * 0.5, ly), Align2::CENTER_CENTER, total, theme::ui_bold(14.0), theme::TEXT);
            ly += if compact { 22.0 } else { 26.0 };
            let secs = self.game.elapsed() as u32;
            let line = if let Some((rocks, waves)) = self.game.breakdown() {
                format!("Rocks {rocks}  ·  Wave bonus {waves}")
            } else {
                format!("{} returns  ·  {}:{:02}", self.game.returns(), secs / 60, secs % 60)
            };
            p.text(Pos2::new(w * 0.5, ly), Align2::CENTER_CENTER, line, theme::ui_medium(13.5), theme::TEXT_DIM);
        }
        let mut act = None;
        let mut share = None;
        let shareable = self.completed_result().filter(|r| self.sharing.available(ctx, r));
        widgets::screen_area(egui, "arcade-result", |ui| {
            if let Some(result) = &shareable {
                let base = Self::result_buttons(ctx)[1].1;
                let width = (base.width() - 8.0) * 0.5;
                let b = egui::Rect::from_min_size(Pos2::new(base.min.x + width + 8.0, base.min.y), egui::vec2(width, 44.0));
                if widgets::neon_button(ui, b, "share-arcade", "Post to Nostr", None, ButtonStyle::Secondary(acc), true).clicked() {
                    share = Some((result.clone(), SharingScope::Note));
                }
            }
            for (a, r) in Self::result_buttons(ctx) {
                let mut r = r.to_egui();
                if a == ArcadeRunAction::Arcade && shareable.is_some() { r.max.x = r.min.x + (r.width() - 8.0) * 0.5; }
                let (label, style) = match a {
                    ArcadeRunAction::Again => ("Again", ButtonStyle::Primary(acc)),
                    _ => ("Arcade", ButtonStyle::Ghost),
                };
                if widgets::neon_button(ui, r, &format!("{a:?}"), label, None, style, true).clicked() {
                    act = Some(a);
                }
            }
        });
        if let Some((result, scope)) = share { self.sharing.open(result, scope); }
        if let Some(a) = act {
            ctx.audio.play(Sfx::UiTick);
            return self.act(a, ctx);
        }
        Transition::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asteroid_labels_clear_adjacent_cracks_and_wave_award_at_phone_sizes() {
        use crate::platform::{Insets, Viewport};
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.begin_pass(egui::RawInput::default());
        let p = ctx.layer_painter(egui::LayerId::background());
        for screen in [Vec2::new(320.0, 480.0), Vec2::new(390.0, 844.0)] {
            let vp = Viewport::new(screen, 1.0, Insets::phone_default(), HUD_H);
            let hits = [Vec2::new(0.20, 1.30), Vec2::new(0.33, 1.50), Vec2::new(0.20, 1.30)];
            let mut occupied: Vec<_> = hits.iter().map(|&pos| {
                let c = vp.to_screen(pos);
                egui::Rect::from_center_size(Pos2::new(c.x, c.y), egui::Vec2::splat(0.13 * vp.scale() + 6.0))
            }).collect();
            let wave = vp.to_screen(Vec2::new(0.5, 1.55));
            occupied.push(egui::Rect::from_center_size(Pos2::new(wave.x, wave.y), egui::vec2(180.0, 30.0)));
            for (hit, text) in hits.into_iter().zip(["+1", "+1", "+10"]) {
                let size = p.layout_no_wrap(text.into(), theme::title(21.0), theme::GOLD).size();
                let rect = impact_label(&vp, vp.to_screen(hit), size, &occupied).unwrap();
                assert!(occupied.iter().all(|r| !r.intersects(rect)));
                assert!(rect.min.x >= 0.0 && rect.max.x <= screen.x);
                assert!(rect.min.y >= vp.field.min.y && rect.max.y <= vp.field.max.y);
                if screen.x == 320.0 {
                    assert!(rect.max.x <= vp.field.min.x || rect.min.x >= vp.field.max.x);
                }
                occupied.push(rect);
            }
        }
        let _ = ctx.end_pass();
    }

    #[test]
    fn shatter_last_hit_and_bonus_share_one_readable_line() {
        let popup = |text: &str| Popup {
            wave: false, text: text.to_owned(), at: Vec2::new(0.9, 1.85), age: 0.0,
            size: 38.0, drift: -36.0, color: theme::GOLD,
        };
        let mut awards = vec![popup("+1"), popup("+10"), popup("+10")];
        combine_wave_awards(&mut awards, false);
        let mut fragment_clear = vec![popup("+6"), popup("+10")];
        combine_wave_awards(&mut fragment_clear, true);
        assert_eq!(fragment_clear.len(), 2);
        assert_eq!(fragment_clear[0].text, "+6");
        assert_eq!(fragment_clear[0].at, Vec2::new(0.9, 1.85));
        assert_eq!(fragment_clear[1].text, "WAVE +10");
        assert_eq!(fragment_clear[1].at, Vec2::new(0.5, 1.55));
        assert_eq!(awards.len(), 2);
        assert_eq!(awards[0].text, "+1");
        assert_eq!(awards[1].text, "+10  WAVE +10");
        assert_eq!(awards[1].at, Vec2::new(0.5, 1.65));
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.begin_pass(egui::RawInput::default());
        let p = ctx.layer_painter(egui::LayerId::background());
        let line = p.layout_no_wrap(awards[1].text.clone(), theme::title(awards[1].size * 1.3), theme::GOLD);
        assert!(line.size().x <= 320.0 - 32.0);
        let _ = ctx.end_pass();
    }

    #[test]
    fn float_tiers_are_cool_warm_hot_by_points() {
        for (p, t) in [(1, FloatTier::Cool), (3, FloatTier::Cool), (4, FloatTier::Warm), (7, FloatTier::Warm), (8, FloatTier::Hot), (10, FloatTier::Hot), (30, FloatTier::Hot)] {
            assert_eq!(float_tier(p), t, "{p} points");
        }
        let band = Color32::from_rgb(1, 2, 3);
        assert_eq!(FloatTier::Cool.color(band), band);
        assert_eq!(FloatTier::Warm.color(band), ORANGE);
        assert_eq!(FloatTier::Hot.color(band), theme::GOLD);
        assert!(FloatTier::Cool.size() < FloatTier::Warm.size() && FloatTier::Warm.size() < FloatTier::Hot.size());
    }
}
