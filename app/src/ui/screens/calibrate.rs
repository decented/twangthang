//! Thumb offset: where each band end sits relative to its thumb.
//! Opened from Settings. A closed practice area (a real field sim with the top
//! edge as a wall, one ball always in play, no lanes, wells, lives or score)
//! on which the band behaves as in the game, with a marker at each touch and a
//! line to its band end. "Across" and "Up" change the offset live in 1% steps
//! (holding repeats); Save keeps it in the profile, Cancel and System Back
//! drop it.

use super::settings::SettingsScreen;
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::game::pilot::Pilot;
use crate::game::{FieldView, GameScene, StyledRoster};
use crate::platform::Viewport;
use crate::render::color::StyleColors;
use crate::render::{Canvas, FrameParams};
use crate::ui::hud::HUD_H;
use crate::ui::theme;
use crate::ui::widgets::{self, ButtonStyle};
use crate::render::color::Rgba;
use egui::{Align2, Color32, Pos2, Stroke, StrokeKind};
use twang_core::{FieldLayout, FieldSim, Grip, Mode, Tunables, Vec2, GRIP_INSET_MAX, GRIP_LIFT_MAX, GRIP_LIFT_MIN, GRIP_STEP};

/// Speed of the practice ball (slower than a match, as in the tutorial).
const DROP_SPEED: f32 = 0.42;
/// Pause before a new ball drops in after one is missed.
const RESPAWN_SECS: f32 = 0.8;
/// How long a button is held before it starts to repeat, and the gap between repeats.
const HOLD_DELAY: f32 = 0.4;
const HOLD_EVERY: f32 = 0.07;
/// Height of the panel (points), from just under the top inset. Its bottom edge is
/// the closed top of the play area.
const PANEL_H: f32 = 184.0;

/// Whole percent (1.0 field unit = 100% of the screen width) of a grip value.
fn pct(v: f32) -> i32 {
    (v / GRIP_STEP).round() as i32
}

/// The value of a whole-percent step (a division, so 0.09 is the f32 nearest 0.09).
fn from_pct(p: i32) -> f32 {
    p as f32 / (1.0 / GRIP_STEP).round()
}

/// The most percent steps each value has.
const INSET_MAX_PCT: i32 = (GRIP_INSET_MAX / GRIP_STEP + 0.5) as i32;
const LIFT_MAX_PCT: i32 = (GRIP_LIFT_MAX / GRIP_STEP + 0.5) as i32;
/// The lowest the lift goes, in percent steps (negative: long thumbs).
const LIFT_MIN_PCT: i32 = (GRIP_LIFT_MIN / GRIP_STEP - 0.5) as i32;

/// The lowest and highest percent steps of an axis.
fn pct_range(axis: Axis) -> (i32, i32) {
    match axis {
        Axis::Across => (0, INSET_MAX_PCT),
        Axis::Up => (LIFT_MIN_PCT, LIFT_MAX_PCT),
    }
}

/// Whether a step `dir` from `value` stays in range (its button is lit).
fn can_step(axis: Axis, value: f32, dir: i32) -> bool {
    let (min, max) = pct_range(axis);
    if dir < 0 { pct(value) > min } else { pct(value) < max }
}

/// "15%" for the offset readout (Settings shows the same text).
pub fn pct_text(v: f32) -> String {
    format!("{}%", pct(v))
}

/// The one line Settings shows: "Across 15%, up 5%" (or "down 5%" below zero).
pub fn summary(g: Grip) -> String {
    if pct(g.lift) < 0 {
        format!("Across {}, down {}", pct_text(g.inset), pct_text(-g.lift))
    } else {
        format!("Across {}, up {}", pct_text(g.inset), pct_text(g.lift))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    /// How far each band end sits in from its thumb.
    Across,
    /// How far each band end sits above it.
    Up,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalibrateAction {
    /// `Step(axis, +1)` is one `GRIP_STEP` more, `-1` one less.
    Step(Axis, i32),
    Save,
    Cancel,
}

/// A control that can be held down.
type Control = (Axis, i32);

#[derive(Clone, Copy, Debug)]
struct Hold {
    control: Control,
    held: f32,
    /// Repeats already fired for this press.
    repeats: u32,
}

/// Where the controls sit this frame.
struct Layout {
    panel: egui::Rect,
    across: [egui::Rect; 3],
    up: [egui::Rect; 3],
    cancel: egui::Rect,
    save: egui::Rect,
}

pub struct CalibrateScreen {
    sim: FieldSim,
    scene: GameScene,
    roster: StyledRoster,
    view: Option<FieldView>,
    thumbs_field: Vec<Vec2>,
    /// The offset on trial, whole percent.
    inset_pct: i32,
    lift_pct: i32,
    next_ball: u32,
    respawn: Option<f32>,
    /// The closed top: the field y of the panel's bottom edge (set each frame).
    ceiling: f32,
    hold: Option<Hold>,
    pilot: Option<Pilot>,
    t: f32,
}

impl CalibrateScreen {
    pub fn new(grip: Grip) -> CalibrateScreen {
        let grip = grip.clamped();
        // No lanes: the top edge is a wall. No seed, so no wells or hole.
        let layout = FieldLayout::new(Mode::Party, Vec::new());
        let mut s = CalibrateScreen {
            sim: FieldSim::new(layout, Tunables::default(), 0),
            scene: GameScene::new(0xCA11),
            roster: StyledRoster::default(),
            view: None,
            thumbs_field: Vec::new(),
            inset_pct: pct(grip.inset),
            lift_pct: pct(grip.lift),
            next_ball: 1,
            respawn: None,
            ceiling: f32::MAX,
            hold: None,
            pilot: None,
            t: 0.0,
        };
        s.apply_grip();
        s.drop_ball();
        s
    }

    /// Let a scripted driver play (screenshots, tests).
    pub fn with_pilot(mut self, pilot: Pilot) -> CalibrateScreen {
        self.pilot = Some(pilot);
        self
    }

    /// The offset on trial.
    pub fn grip(&self) -> Grip {
        Grip::new(from_pct(self.inset_pct), from_pct(self.lift_pct))
    }

    fn apply_grip(&mut self) {
        self.sim.set_grip(self.grip());
    }

    pub fn sim(&self) -> &FieldSim {
        &self.sim
    }

    fn drop_ball(&mut self) {
        let id = self.next_ball;
        self.next_ball += 1;
        let x = 0.35 + 0.3 * ((id as f32 * 0.618).fract());
        self.sim.spawn_ball_at(id, Vec2::new(x, 1.85), Vec2::new(0.0, -DROP_SPEED), None);
    }

    fn step_value(&mut self, axis: Axis, dir: i32) {
        let (min, max) = pct_range(axis);
        match axis {
            Axis::Across => self.inset_pct = (self.inset_pct + dir.signum()).clamp(min, max),
            Axis::Up => self.lift_pct = (self.lift_pct + dir.signum()).clamp(min, max),
        }
        self.apply_grip();
    }

    pub fn act(&mut self, a: CalibrateAction, ctx: &mut Ctx) -> Transition {
        match a {
            CalibrateAction::Step(axis, dir) => {
                self.step_value(axis, dir);
                Transition::None
            }
            CalibrateAction::Save => {
                ctx.profile.set_grip(self.grip());
                ctx.profile.save(ctx.data_dir);
                self.leave(ctx)
            }
            CalibrateAction::Cancel => self.leave(ctx),
        }
    }

    fn leave(&mut self, ctx: &mut Ctx) -> Transition {
        ctx.audio.set_hum(None);
        Transition::To(Box::new(SettingsScreen::new()))
    }

    /// Which step to take now, given the control held down this frame (if any):
    /// at once on the press, then every [`HOLD_EVERY`] seconds after [`HOLD_DELAY`].
    fn hold_tick(&mut self, down: Option<Control>, dt: f32) -> Option<Control> {
        let Some(c) = down else {
            self.hold = None;
            return None;
        };
        match &mut self.hold {
            Some(h) if h.control == c => {
                h.held += dt;
                let due = if h.held < HOLD_DELAY { 0 } else { 1 + ((h.held - HOLD_DELAY) / HOLD_EVERY) as u32 };
                if due > h.repeats {
                    h.repeats = due;
                    Some(c)
                } else {
                    None
                }
            }
            _ => {
                self.hold = Some(Hold { control: c, held: 0.0, repeats: 0 });
                Some(c)
            }
        }
    }

    fn layout(&self, vp: &Viewport) -> Layout {
        let top = vp.insets.top + 2.0;
        let panel = egui::Rect::from_min_max(Pos2::new(14.0, top), Pos2::new(vp.screen.x - 14.0, top + PANEL_H));
        let pad = 12.0;
        let col_w = (panel.width() - 2.0 * pad - 12.0) * 0.5;
        let btn = 40.0;
        let y = panel.min.y + 84.0;
        let column = |x0: f32| {
            [
                egui::Rect::from_min_size(Pos2::new(x0, y), egui::vec2(btn, btn)),
                egui::Rect::from_min_size(Pos2::new(x0 + btn, y), egui::vec2(col_w - 2.0 * btn, btn)),
                egui::Rect::from_min_size(Pos2::new(x0 + col_w - btn, y), egui::vec2(btn, btn)),
            ]
        };
        let across = column(panel.min.x + pad);
        let up = column(panel.min.x + pad + col_w + 12.0);
        let y2 = y + btn + 8.0;
        let cancel = egui::Rect::from_min_size(Pos2::new(panel.min.x + pad, y2), egui::vec2(col_w, btn));
        let save = egui::Rect::from_min_size(Pos2::new(panel.min.x + pad + col_w + 12.0, y2), egui::vec2(col_w, btn));
        Layout { panel, across, up, cancel, save }
    }

    /// Reflect any ball that has risen into the panel straight back down: the panel's
    /// bottom edge is the closed top. (Only this screen has it; the sim is untouched.)
    fn close_the_top(&mut self) {
        let r = self.sim.tunables().ball_radius;
        let limit = self.ceiling - r;
        let hit: Vec<_> = self.sim.balls().iter().filter(|b| !b.is_held() && b.pos.y > limit && (b.vel.y > 0.0 || b.pos.y > limit + r)).cloned().collect();
        for b in hit {
            self.sim.remove_ball(b.id);
            let vel = Vec2::new(b.vel.x, -b.vel.y.abs());
            self.sim.spawn_ball_at_family(b.id, b.family, Vec2::new(b.pos.x, limit), vel, b.power, b.last_hitter);
        }
    }
}

impl Screen for CalibrateScreen {
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::Calibrate
    }

    fn hud_height(&self) -> f32 {
        HUD_H
    }

    /// System Back is Cancel.
    fn back(&mut self, ctx: &mut Ctx) -> Transition {
        self.act(CalibrateAction::Cancel, ctx)
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        let dt = ctx.dt.clamp(0.0, 0.1);
        self.t += dt;
        if self.roster.players.is_empty() {
            self.roster = StyledRoster { players: vec![(0, ctx.online.play_name(&ctx.profile.name), ctx.profile.style)] };
        }
        ctx.thumbs.take_taps();
        if let Some(r) = self.respawn.as_mut() {
            *r -= dt;
            if *r <= 0.0 {
                self.respawn = None;
                if self.sim.balls().is_empty() {
                    self.drop_ball();
                }
            }
        }
        let vp = ctx.viewport;
        // A press on the panel is a tap, not a thumb.
        let l = self.layout(&vp);
        let strip = l.panel;
        self.ceiling = vp.to_field(Vec2::new(0.0, l.panel.max.y)).y;
        self.thumbs_field = match self.pilot.as_mut() {
            Some(p) => p.touches(&self.sim, dt),
            None => ctx
                .thumbs
                .points()
                .into_iter()
                .filter(|p| !strip.contains(Pos2::new(p.x, p.y)))
                .map(|p| vp.to_field(p))
                .collect(),
        };
        self.sim.set_touches(&self.thumbs_field);
        let evs = self.sim.step(dt);
        self.close_the_top();
        self.view = Some(FieldView::from_sim(&self.sim, 0.0, Vec::new()));
        for ev in &evs {
            self.scene.on_event(&twang_session::SessionEvent::Field(ev.clone()), self.view.as_ref(), &self.roster, ctx.audio, ctx.haptics);
        }
        // One ball is always in play: a new one drops in after a short pause.
        if self.sim.balls().is_empty() && self.respawn.is_none() {
            self.respawn = Some(RESPAWN_SECS);
        }
        ctx.audio.set_band(self.view.as_ref().and_then(|v| v.band.as_ref()));
        self.scene.update(dt, self.view.as_ref(), &self.roster);
        ctx.backdrop.speed01 = self.scene.speed01;
        Transition::None
    }

    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let vp = ctx.viewport;
        let Some(v) = self.view.take() else { return };
        self.scene.draw(canvas, &vp, &v, &self.roster, &self.thumbs_field);
        // The offset made visible: a marker at each touch and a line up to its band end.
        let col = ctx.profile.style.mid_rgba();
        let off = self.scene.offset();
        let at = |f: Vec2| vp.to_screen(f) + off;
        let mut touches: Vec<Vec2> = self.thumbs_field.iter().map(|t| Vec2::new(t.x.clamp(0.0, 1.0), t.y.clamp(0.0, v.touch_zone))).collect();
        touches.sort_by(|a, b| a.x.total_cmp(&b.x));
        for (i, t) in touches.iter().enumerate() {
            let c = at(*t);
            canvas.glow(c, 22.0, col.intensity(0.35));
            canvas.circle_add(c, 6.0, col.whiten(0.5).intensity(1.8));
            canvas.ring(c, 11.0, 1.5, col.intensity(1.6), 1.0);
            if let (Some(b), 2) = (&v.band, touches.len()) {
                let (left, right) = if b.a.x <= b.b.x { (b.a, b.b) } else { (b.b, b.a) };
                let end = if i == 0 { left } else { right };
                canvas.capsule(c, at(end), 1.1, col.intensity(0.55), 1.0);
                canvas.circle_add(at(end), 3.0, col.whiten(0.4).intensity(1.4));
            }
        }
        // The closed top: a hard line along the panel's bottom edge.
        let panel = self.layout(&vp).panel;
        let y = panel.max.y + 1.5;
        canvas.capsule(Vec2::new(panel.min.x + 6.0, y), Vec2::new(panel.max.x - 6.0, y), 1.6, Rgba::WHITE.intensity(1.1), 1.0);
        self.view = Some(v);
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let vp = ctx.viewport;
        let l = self.layout(&vp);
        let p = egui.layer_painter(egui::LayerId::background());
        // One panel at the top: the explainer, then the controls. Its bottom edge is
        // the closed top of the play area.
        p.rect(l.panel, 18.0, Color32::from_rgb(9, 11, 28), Stroke::new(1.0_f32, theme::PANEL_EDGE), StrokeKind::Inside);
        widgets::section(&p, Pos2::new(l.panel.min.x + 16.0, l.panel.min.y + 20.0), "THUMB OFFSET");
        let text = "Move your thumbs to try the band. Set how far the band sits from your thumbs.";
        let g = p.layout(text.to_string(), theme::ui_medium(13.5), theme::TEXT, l.panel.width() - 32.0);
        p.galley(Pos2::new(l.panel.min.x + 16.0, l.panel.min.y + 32.0), g, theme::TEXT);
        if let Some(v) = &self.view {
            let off = self.scene.offset();
            crate::ui::hud::band_notices(&p, v, &|f| vp.to_screen(f) + off);
        }

        let mut act: Option<CalibrateAction> = None;
        let mut down: Option<Control> = None;
        let mut tapped: Option<Control> = None;
        widgets::screen_area(egui, "calibrate", |ui| {
            for (name, axis, rects, value) in [("ACROSS", Axis::Across, &l.across, self.grip().inset), ("UP", Axis::Up, &l.up, self.grip().lift)] {
                widgets::section(ui.painter(), Pos2::new(rects[0].min.x + 4.0, rects[0].min.y - 12.0), name);
                for (i, (label, dir)) in [("-", -1), ("+", 1)].into_iter().enumerate() {
                    let r = rects[i * 2];
                    let id = format!("{name}{label}");
                    let resp = widgets::neon_button(ui, r, &id, label, None, ButtonStyle::Secondary(theme::ACCENT), can_step(axis, value, dir));
                    if resp.is_pointer_button_down_on() {
                        down = Some((axis, dir));
                    } else if resp.clicked() {
                        tapped = Some((axis, dir));
                    }
                }
                ui.painter().text(rects[1].center(), Align2::CENTER_CENTER, pct_text(value), theme::stat(22.0), theme::TEXT);
            }
            if widgets::neon_button(ui, l.cancel, "cancel", "Cancel", None, ButtonStyle::Ghost, true).clicked() {
                act = Some(CalibrateAction::Cancel);
            }
            if widgets::neon_button(ui, l.save, "save", "Save", None, ButtonStyle::Primary(theme::ACCENT), true).clicked() {
                act = Some(CalibrateAction::Save);
            }
        });
        // A press steps at once and repeats while held; a tap that began and ended
        // between two frames (never seen as held) steps once.
        let was_holding = self.hold.is_some();
        let fire = self.hold_tick(down, ctx.dt.clamp(0.0, 0.1)).or(if down.is_none() && !was_holding { tapped } else { None });
        if let Some((axis, dir)) = fire {
            ctx.audio.play(Sfx::UiTick);
            self.step_value(axis, dir);
        }
        match act {
            Some(a) => {
                ctx.audio.play(Sfx::UiTick);
                self.act(a, ctx)
            }
            None => Transition::None,
        }
    }

    fn frame_params(&self) -> FrameParams {
        FrameParams { flash: self.scene.flash_params(), ..FrameParams::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::data_dir::Profile;
    use crate::ui::screens::test_support::{temp_dir, Harness};

    fn harness(tag: &str) -> Harness {
        let mut h = Harness::new();
        h.data_dir = temp_dir(tag);
        h
    }

    fn kind(t: &Transition) -> Option<ScreenKind> {
        match t {
            Transition::To(s) => Some(s.kind()),
            _ => None,
        }
    }

    #[test]
    fn it_opens_on_the_players_offset_and_reads_it_in_percent() {
        let s = CalibrateScreen::new(Grip { inset: 0.09, lift: 0.12 });
        assert_eq!(s.grip(), Grip { inset: 0.09, lift: 0.12 });
        assert_eq!(s.sim().grip(), Some(s.grip()));
        assert_eq!((pct_text(0.15), pct_text(0.05)), ("15%".to_string(), "5%".to_string()));
        assert_eq!(summary(Grip::default()), "Across 15%, up 5%");
        // Out-of-range values open clamped.
        assert_eq!(CalibrateScreen::new(Grip { inset: 4.0, lift: -1.0 }).grip(), Grip { inset: 0.25, lift: GRIP_LIFT_MIN });
    }

    #[test]
    fn each_step_is_one_percent_applies_live_and_stops_at_the_limits() {
        let mut h = harness("cal-steps");
        let mut s = CalibrateScreen::new(Grip::default());
        for _ in 0..3 {
            let _ = s.act(CalibrateAction::Step(Axis::Across, -1), &mut h.ctx(0.0, 0.0));
        }
        assert_eq!(pct_text(s.grip().inset), "12%");
        assert_eq!(s.sim().grip(), Some(s.grip()), "the field runs the new value at once");
        let _ = s.act(CalibrateAction::Step(Axis::Up, 1), &mut h.ctx(0.0, 0.0));
        assert_eq!(pct_text(s.grip().lift), "6%");
        for _ in 0..40 {
            let _ = s.act(CalibrateAction::Step(Axis::Across, 1), &mut h.ctx(0.0, 0.0));
            let _ = s.act(CalibrateAction::Step(Axis::Up, 1), &mut h.ctx(0.0, 0.0));
        }
        assert_eq!((pct_text(s.grip().inset), pct_text(s.grip().lift)), ("25%".to_string(), "15%".to_string()));
        for _ in 0..40 {
            let _ = s.act(CalibrateAction::Step(Axis::Across, -1), &mut h.ctx(0.0, 0.0));
            let _ = s.act(CalibrateAction::Step(Axis::Up, -1), &mut h.ctx(0.0, 0.0));
        }
        assert_eq!((pct_text(s.grip().inset), pct_text(s.grip().lift)), ("0%".to_string(), "-10%".to_string()));
        assert_eq!(summary(s.grip()), "Across 0%, down 10%");
        // The buttons light to match: up's minus goes below zero, across's stops there.
        assert!(can_step(Axis::Up, 0.0, -1) && !can_step(Axis::Up, -0.10, -1) && can_step(Axis::Up, -0.10, 1));
        assert!(!can_step(Axis::Across, 0.0, -1) && !can_step(Axis::Across, 0.25, 1) && !can_step(Axis::Up, 0.15, 1));
        let _ = std::fs::remove_dir_all(&h.data_dir);
    }

    #[test]
    fn save_keeps_it_in_the_profile_and_on_disk_and_cancel_and_back_drop_it() {
        let mut h = harness("cal-save");
        let mut s = CalibrateScreen::new(h.profile.grip());
        let _ = s.act(CalibrateAction::Step(Axis::Across, -1), &mut h.ctx(0.0, 0.0));
        let _ = s.act(CalibrateAction::Step(Axis::Across, -1), &mut h.ctx(0.0, 0.0));
        let t = s.act(CalibrateAction::Cancel, &mut h.ctx(0.0, 0.0));
        assert_eq!(kind(&t), Some(ScreenKind::Settings));
        assert_eq!(h.profile.grip(), Grip::default(), "Cancel drops the change");
        let t = s.back(&mut h.ctx(0.0, 0.0));
        assert_eq!((kind(&t), h.profile.grip()), (Some(ScreenKind::Settings), Grip::default()), "Back is Cancel");
        assert!(!h.data_dir.join("profile.json").exists(), "nothing was saved");
        let t = s.act(CalibrateAction::Save, &mut h.ctx(0.0, 0.0));
        assert_eq!(kind(&t), Some(ScreenKind::Settings));
        assert_eq!(h.profile.grip(), Grip { inset: 0.13, lift: 0.05 });
        assert_eq!(Profile::load(&h.data_dir).grip(), Grip { inset: 0.13, lift: 0.05 });
        let _ = std::fs::remove_dir_all(&h.data_dir);
    }

    #[test]
    fn a_held_button_steps_at_once_then_repeats() {
        let mut s = CalibrateScreen::new(Grip::default());
        let c = (Axis::Across, 1);
        assert_eq!(s.hold_tick(Some(c), 0.016), Some(c), "the press steps at once");
        let mut steps = 0;
        let mut t = 0.0;
        while t < 1.0 {
            steps += s.hold_tick(Some(c), 0.016).is_some() as u32;
            t += 0.016;
        }
        // 0.4 s delay, then one step per 0.07 s: about (1.0 - 0.4) / 0.07 = 8.
        assert!((7..=10).contains(&steps), "{steps} repeats in a second");
        assert_eq!(s.hold_tick(None, 0.016), None);
        assert_eq!(s.hold_tick(Some(c), 0.016), Some(c), "a new press steps at once again");
        assert_eq!(s.hold_tick(Some((Axis::Up, -1)), 0.016), Some((Axis::Up, -1)), "another button starts over");
    }

    #[test]
    fn the_top_is_a_wall_one_ball_stays_in_play_and_a_miss_drops_a_new_one() {
        let mut h = harness("cal-play");
        let mut s = CalibrateScreen::new(Grip::default());
        assert_eq!(s.sim().balls().len(), 1);
        // A ball sent up comes straight back down: it never leaves the field.
        s.sim.remove_ball(1);
        s.sim.spawn_ball_at(50, Vec2::new(0.5, 1.9), Vec2::new(0.0, 0.8), None);
        let mut turned = false;
        for _ in 0..240 {
            let _ = s.update(&mut h.ctx(1.0 / 60.0, 0.0));
            turned |= s.sim().ball(50).is_some_and(|b| b.vel.y < 0.0);
            assert!(s.sim().balls().iter().all(|b| b.pos.y <= s.ceiling), "no ball rises above the panel's edge");
        }
        assert!(turned, "the top edge reflects the ball");
        // Missed at the bottom: after a short pause there is a ball again.
        let (mut saw_empty, mut refilled) = (false, false);
        for _ in 0..3000 {
            let _ = s.update(&mut h.ctx(1.0 / 60.0, 0.0));
            assert!(s.sim().balls().len() <= 1);
            if s.sim().balls().is_empty() {
                saw_empty = true;
            } else if saw_empty {
                refilled = true;
            }
        }
        assert!(saw_empty && refilled, "the missed ball was replaced");
        let _ = std::fs::remove_dir_all(&h.data_dir);
    }
}
