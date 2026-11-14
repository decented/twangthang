//! The hidden developer panel: every tunable as a slider, FPS,
//! net stats. Opened by long-pressing the version text in Settings.
//!
//! Tunables are edited generically through their serde form, so a new field
//! in `twang_core::Tunables` shows up here with no code change. Changes
//! apply to the next practice match and the next hosted match; a practice
//! started from here ("Try in practice") also has a TUNE overlay whose
//! sliders apply live (`ClientSession::set_tunables`).

use super::game::GameScreen;
use super::settings::SettingsScreen;
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::game::PracticeKind;
use crate::render::Canvas;
use crate::ui::widgets::{self, ButtonStyle};
use crate::ui::theme;
use egui::{Align2, Pos2};
use serde_json::{Map, Value};
use twang_core::{Difficulty, Tunables};

#[derive(Clone, Debug, PartialEq)]
pub enum DevAction {
    Back,
    Reset,
    /// Set one tunable (by its serde field name).
    Set(String, f64),
    /// Start a practice duel with the current tunables.
    Play,
    /// Show (or hide) "Protect this room" in the host's lobby. Kept on this
    /// device; off for everyone who has not turned it on here.
    ShowProtect(bool),
}

/// The label of the switch for [`DevAction::ShowProtect`].
pub const SHOW_PROTECT_LABEL: &str = "Show Protect this room (test)";

pub struct DevPanelScreen {
    t: f32,
    toast: Option<(String, f32)>,
}

impl Default for DevPanelScreen {
    fn default() -> Self {
        Self::new()
    }
}

/// Every numeric field of the tunables, in declaration order.
pub fn tunable_fields(t: &Tunables) -> Vec<(String, f64, bool)> {
    match serde_json::to_value(t) {
        Ok(Value::Object(m)) => m
            .into_iter()
            .filter_map(|(k, v)| match v {
                Value::Number(n) => Some((k, n.as_f64().unwrap_or(0.0), n.is_u64() || n.is_i64())),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Set field `name` to `value`; `None` if it isn't a valid tunables value.
pub fn set_tunable(t: &Tunables, name: &str, value: f64) -> Option<Tunables> {
    let Ok(Value::Object(mut m)) = serde_json::to_value(t) else { return None };
    let old = m.get(name)?.clone();
    let v = match old {
        Value::Number(n) if n.is_u64() => Value::from(value.max(0.0).round() as u64),
        Value::Number(n) if n.is_i64() => Value::from(value.round() as i64),
        Value::Number(_) => Value::from(value),
        _ => return None,
    };
    m.insert(name.to_string(), v);
    let next: Tunables = serde_json::from_value(Value::Object(Map::from_iter(m))).ok()?;
    twang_session::sanity::tunables_ok(&next).ok()?;
    Some(next)
}

fn range_for(name: &str, default: f64, int: bool) -> (f64, f64) {
    if int {
        return match name {
            "lives" => (1.0, 9.0),
            _ => (0.0, (default * 3.0).max(10.0)),
        };
    }
    if name.ends_with("_frac") {
        return (0.0, 1.0);
    }
    (0.0, (default * 3.0).max(0.1))
}

/// Every tunable as a themed slider, `w` wide. Returns the one the player
/// moved this frame (name, new value): validate it with [`set_tunable`].
pub fn tunable_sliders(ui: &mut egui::Ui, t: &Tunables, w: f32) -> Option<(String, f64)> {
    let mut out = None;
    let defaults: std::collections::HashMap<String, f64> = tunable_fields(&Tunables::default()).into_iter().map(|(k, v, _)| (k, v)).collect();
    ui.style_mut().spacing.slider_width = w - 32.0 - 90.0;
    {
        let v = ui.visuals_mut();
        v.slider_trailing_fill = true;
        v.selection.bg_fill = theme::GOLD.gamma_multiply(0.85);
        v.widgets.inactive.bg_fill = theme::PANEL_EDGE;
        v.widgets.inactive.weak_bg_fill = egui::Color32::from_rgb(14, 17, 40);
        v.widgets.hovered.bg_fill = theme::GOLD;
        v.widgets.active.bg_fill = theme::GOLD;
        v.extreme_bg_color = egui::Color32::from_rgb(14, 17, 40);
    }
    ui.style_mut().spacing.interact_size.y = 22.0;
    for (name, value, int) in tunable_fields(t) {
        let def = defaults.get(&name).copied().unwrap_or(value);
        let changed = (value - def).abs() > 1e-6;
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.add_space(18.0);
            let col = if changed { theme::GOLD } else { theme::TEXT_DIM };
            ui.label(egui::RichText::new(&name).font(theme::ui_bold(12.5)).color(col));
        });
        ui.horizontal(|ui| {
            ui.add_space(16.0);
            let mut v = value;
            let (lo, hi) = range_for(&name, def, int);
            let mut s = egui::Slider::new(&mut v, lo.min(value)..=hi.max(value));
            if int {
                s = s.integer();
            } else {
                s = s.max_decimals(3);
            }
            if ui.add(s).changed() {
                out = Some((name.clone(), v));
            }
        });
    }
    ui.add_space(20.0);
    out
}

impl DevPanelScreen {
    pub fn new() -> DevPanelScreen {
        DevPanelScreen { t: 0.0, toast: None }
    }

    pub fn act(&mut self, a: DevAction, ctx: &mut Ctx) -> Transition {
        match a {
            DevAction::Back => Transition::To(Box::new(SettingsScreen::new())),
            DevAction::Reset => {
                ctx.online.dev.tunables = Tunables::default();
                self.toast = Some(("Tunables reset to the defaults.".into(), 2.0));
                Transition::None
            }
            DevAction::Set(name, v) => {
                match set_tunable(&ctx.online.dev.tunables, &name, v) {
                    Some(t) => ctx.online.dev.tunables = t,
                    None => self.toast = Some((format!("{name} = {v:.3} isn't allowed"), 2.0)),
                }
                Transition::None
            }
            DevAction::ShowProtect(on) => {
                ctx.profile.show_protect = on;
                ctx.profile.save(ctx.data_dir);
                Transition::None
            }
            DevAction::Play => {
                let name = ctx.online.play_name(&ctx.profile.name);
                let g = GameScreen::practice_with(PracticeKind::Duel, Difficulty::Normal, &name, ctx.profile.style, ctx.profile.handicap, ctx.online.dev.tunables.clone(), ctx.opts);
                Transition::To(Box::new(g.with_live_tunables()))
            }
        }
    }
}

impl Screen for DevPanelScreen {
    /// Up one level, to Settings.
    fn back(&mut self, ctx: &mut Ctx) -> Transition {
        self.act(DevAction::Back, ctx)
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::DevPanel
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        self.t += ctx.dt;
        ctx.thumbs.take_taps();
        if let Some((_, left)) = self.toast.as_mut() {
            *left -= ctx.dt;
            if *left <= 0.0 {
                self.toast = None;
            }
        }
        Transition::None
    }

    fn draw(&mut self, _ctx: &Ctx, _canvas: &mut Canvas) {}

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let vp = ctx.viewport;
        let (w, h) = (vp.screen.x, vp.screen.y);
        let top = vp.insets.top;
        let mut act = None;
        let p = egui.layer_painter(egui::LayerId::background());
        widgets::spaced_text(&p, Pos2::new(w * 0.5 + 24.0, top + 25.0), "DEVELOPER", theme::title(20.0), theme::GOLD, 2.5);
        // Stats strip.
        let dev = ctx.online.dev.clone();
        let sr = egui::Rect::from_min_size(Pos2::new(16.0, top + 56.0), egui::vec2(w - 32.0, 74.0));
        widgets::card(&p, sr, theme::GOLD.gamma_multiply(0.5));
        let cols = [
            ("FPS", format!("{:.0}", dev.fps)),
            ("FRAME", format!("{:.1} ms", dev.frame_ms)),
            ("RTT", dev.net.rtt_ms.map(|r| format!("{r} ms")).unwrap_or_else(|| "–".into())),
            ("RELAYS", if dev.net.relays.1 > 0 { format!("{}/{}", dev.net.relays.0, dev.net.relays.1) } else { "–".into() }),
        ];
        let cw = sr.width() / cols.len() as f32;
        for (i, (k, v)) in cols.iter().enumerate() {
            let x = sr.min.x + cw * (i as f32 + 0.5);
            p.text(Pos2::new(x, sr.min.y + 24.0), Align2::CENTER_CENTER, *k, theme::ui_bold(10.5), theme::TEXT_FAINT);
            p.text(Pos2::new(x, sr.min.y + 50.0), Align2::CENTER_CENTER, v, theme::stat(17.0), theme::TEXT);
        }
        let role = if dev.net.role.is_empty() { "no session".to_string() } else { format!("{} · {} peers{}", dev.net.role, dev.net.peers, dev.net.code.as_deref().map(|c| format!(" · {c}")).unwrap_or_default()) };
        p.text(Pos2::new(w * 0.5, sr.max.y + 16.0), Align2::CENTER_CENTER, format!("net: {role} · persona: {}", if ctx.online.ready_for_online() { "attested" } else if ctx.online.signed_in() { "signed in" } else { "signed out" }), theme::body(11.5), theme::TEXT_DIM);
        p.text(Pos2::new(w * 0.5, sr.max.y + 34.0), Align2::CENTER_CENTER, "Changes apply to the next match · live in \"Try in practice\" (TUNE)", theme::body(11.5), theme::TEXT_FAINT);

        widgets::screen_area(egui, "dev-top", |ui| {
            if widgets::back_button(ui, &vp, "‹ Back") {
                act = Some(DevAction::Back);
            }
        });
        let body = egui::Rect::from_min_max(Pos2::new(0.0, sr.max.y + 50.0), Pos2::new(w, h - 84.0));
        let show_protect = ctx.profile.show_protect;
        widgets::scroll_region(egui, "dev-body", body, |ui| {
            ui.add_space(4.0);
            let (row, _) = ui.allocate_exact_size(egui::vec2(w, 40.0), egui::Sense::hover());
            ui.painter().text(Pos2::new(18.0, row.center().y), Align2::LEFT_CENTER, SHOW_PROTECT_LABEL, theme::ui_bold(13.5), theme::TEXT);
            let sw = egui::Rect::from_center_size(Pos2::new(w - 18.0 - 24.0, row.center().y), egui::vec2(48.0, 40.0));
            if widgets::switch(ui, sw, "dev-show-protect", show_protect, true, theme::GOLD).clicked() {
                act = Some(DevAction::ShowProtect(!show_protect));
            }
            if let Some((name, v)) = tunable_sliders(ui, &dev.tunables, w) {
                act = Some(DevAction::Set(name, v));
            }
        });
        widgets::screen_area(egui, "dev-bottom", |ui| {
            let half = (w - 32.0 - 10.0) * 0.5;
            let r1 = egui::Rect::from_min_size(Pos2::new(16.0, h - 72.0), egui::vec2(half, 54.0));
            let r2 = egui::Rect::from_min_size(Pos2::new(16.0 + half + 10.0, h - 72.0), egui::vec2(half, 54.0));
            if widgets::neon_button(ui, r1, "dev-reset", "Reset", None, ButtonStyle::Ghost, true).clicked() {
                act = Some(DevAction::Reset);
            }
            if widgets::neon_button(ui, r2, "dev-play", "Try in practice", None, ButtonStyle::Primary(theme::GOLD), true).clicked() {
                act = Some(DevAction::Play);
            }
        });
        if let Some((msg, left)) = &self.toast {
            widgets::toast(egui, &vp, msg, *left);
        }
        match act {
            Some(a) => {
                if !matches!(a, DevAction::Set(..)) {
                    ctx.audio.play(Sfx::UiTick);
                }
                self.act(a, ctx)
            }
            None => Transition::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tunable_is_editable_and_validated() {
        let t = Tunables::default();
        let fields = tunable_fields(&t);
        assert!(fields.len() >= 30, "found {}", fields.len());
        assert!(fields.iter().any(|(k, _, _)| k == "slack_width"));
        assert!(fields.iter().any(|(k, _, _)| k == "min_width"));
        assert!(fields.iter().any(|(k, _, _)| k == "power_ref_width"));
        let t2 = set_tunable(&t, "slack_width", 0.25).unwrap();
        assert!((t2.slack_width - 0.25).abs() < 1e-6);
        let t3 = set_tunable(&t, "lives", 5.0).unwrap();
        assert_eq!(t3.lives, 5);
        assert!(set_tunable(&t, "no_such_field", 1.0).is_none());
    }

    /// The switch is off in a fresh profile and in a profile file from before
    /// it existed; turning it on is kept on this device.
    #[test]
    fn the_show_protect_switch_is_off_by_default_and_remembered() {
        let dir = std::env::temp_dir().join(format!("twang-show-protect-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("profile.json"), br#"{"name":"Old","onboarded":true}"#).unwrap();
        assert!(!crate::platform::data_dir::Profile::load(&dir).show_protect, "an existing install starts with it off");
        let mut p = crate::shot::prepare(crate::cli::Options { scene: crate::cli::ShotScene::DevPanel, ..Default::default() }).expect("scene prepared");
        assert!(!p.engine.profile.show_protect);
        assert_eq!(SHOW_PROTECT_LABEL, "Show Protect this room (test)");
        p.engine.with_screen::<DevPanelScreen>(|s, ctx| s.act(DevAction::ShowProtect(true), ctx));
        assert!(p.engine.profile.show_protect);
        assert!(crate::platform::data_dir::Profile::load(&p.engine.data_dir).show_protect, "saved");
        p.engine.with_screen::<DevPanelScreen>(|s, ctx| s.act(DevAction::ShowProtect(false), ctx));
        assert!(!crate::platform::data_dir::Profile::load(&p.engine.data_dir).show_protect);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
