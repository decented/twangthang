//! Quick match: Duel, Party, or a custom match with item frequency controls.

use super::game::GameScreen;
use super::solo::SoloScreen;
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::cli::Options;
use crate::game::PracticeKind;
use crate::game::practice::{CustomMatch, PracticeMatch};
use crate::platform::data_dir::Profile;
use crate::platform::Rect;
use crate::render::color::{self, Rgba};
use crate::render::Canvas;
use crate::ui::widgets::{self, rect_cs, ButtonStyle};
use crate::ui::theme;
use egui::{Align2, Pos2, Stroke, StrokeKind};
use twang_core::{Difficulty, Tunables, Vec2};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupAction {
    Kind(PracticeKind),
    Difficulty(Difficulty),
    Custom,
    Start,
    Back,
}

pub struct PracticeSetupScreen {
    kind: PracticeKind,
    difficulty: Difficulty,
    custom: bool,
    config: CustomMatch,
    t: f32,
    /// From the developer panel (default values unless changed there).
    tunables: Tunables,
}

impl Default for PracticeSetupScreen {
    fn default() -> Self {
        Self::new()
    }
}

struct Layout {
    back: Rect,
    title_y: f32,
    duel: Rect,
    party: Rect,
    custom: Rect,
    diff: [Rect; 3],
    diff_label_y: f32,
    start: Rect,
    hint_y: f32,
}

/// The one-line "how to play" hint under Start.
pub(crate) fn hint_text(touch: bool) -> &'static str {
    if touch {
        "Two thumbs make the band. Narrow catches, pull apart to fire."
    } else {
        "Hold left + right mouse buttons, drag to stretch the band."
    }
}

/// The width the hint wraps to on a screen `w` wide.
pub(crate) fn hint_width(w: f32) -> f32 {
    (w - 48.0).max(120.0)
}

/// How far under the hint the handicap line sits (the hint wraps to two lines).
pub(crate) const HANDICAP_BELOW_HINT: f32 = 44.0;

/// "YOUR HANDICAP ×1.2 · change in lobby", in the wording that fits `max_w`, and its colour.
pub(crate) fn handicap_line(p: &egui::Painter, tenths: u8, max_w: f32) -> (String, egui::Color32) {
    let h = crate::util::handicap_text(tenths);
    let choices = [format!("Your handicap {h} \u{b7} change in lobby"), format!("Handicap {h} \u{b7} change in lobby"), format!("Handicap {h}")];
    let refs: Vec<&str> = choices.iter().map(String::as_str).collect();
    let t = widgets::fit_choice(p, &refs, theme::ui_medium(13.0), max_w);
    (t, if tenths == twang_core::HANDICAP_DEFAULT { theme::TEXT_FAINT } else { theme::GOLD })
}

const DIFFS: [(Difficulty, &str); 3] = [(Difficulty::Easy, "Easy"), (Difficulty::Normal, "Normal"), (Difficulty::Hard, "Hard")];

impl PracticeSetupScreen {
    pub fn new() -> PracticeSetupScreen {
        PracticeSetupScreen { kind: PracticeKind::Party, difficulty: Difficulty::Normal, custom: false, config: CustomMatch::default(), t: 0.0, tunables: Tunables::default() }
    }

    /// Start a game directly (also used by `--practice` and screenshots).
    pub fn start_with(&self, profile: &Profile, opts: &Options, kind: PracticeKind) -> Transition {
        Transition::To(Box::new(GameScreen::practice_with(kind, self.difficulty, &profile.name, profile.style, profile.handicap, self.tunables.clone(), opts)))
    }

    pub fn act_with(&mut self, a: SetupAction, profile: &Profile, opts: &Options) -> Transition {
        match a {
            SetupAction::Kind(k) => {
                self.kind = k;
                self.custom = false;
                Transition::None
            }
            SetupAction::Custom => {
                self.custom = true;
                Transition::None
            }
            SetupAction::Difficulty(d) => {
                self.difficulty = d;
                Transition::None
            }
            SetupAction::Start if self.custom => {
                let seed = opts.seed.unwrap_or_else(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1));
                let mut m = PracticeMatch::custom(&self.config, self.difficulty, &profile.name, profile.style, seed, self.tunables.clone());
                m.set_my_handicap(profile.handicap);
                m.set_autopilot(opts.autoplay);
                m.start();
                Transition::To(Box::new(GameScreen::with_match(m.into(), opts)))
            }
            SetupAction::Start => self.start_with(profile, opts, self.kind),
            SetupAction::Back if self.custom => {
                self.custom = false;
                Transition::None
            }
            // Quick match is part of Solo now.
            SetupAction::Back => Transition::To(Box::new(SoloScreen::new())),
        }
    }

    /// Button handling with default profile/options (tests).
    pub fn act(&mut self, a: SetupAction) -> Transition {
        self.act_with(a, &Profile::default(), &Options::default())
    }

    fn layout(ctx: &Ctx) -> Layout {
        let vp = &ctx.viewport;
        let w = vp.screen.x;
        let top = vp.insets.top;
        let cw = (w - 48.0).min(380.0);
        let back = Rect::from_min_size(Vec2::new(14.0, top + 6.0), Vec2::new(92.0, 38.0));
        // Centre the block (~640 pt tall) vertically on tall screens.
        let title_y = top + 84.0 + ((vp.screen.y - top - 760.0) * 0.4).max(0.0);
        let card_h = 120.0;
        let half = (cw - 12.0) * 0.5;
        let cy = title_y + 72.0 + card_h * 0.5;
        let duel = rect_cs(Vec2::new(w * 0.5 - (half + 12.0) * 0.5, cy), Vec2::new(half, card_h));
        let party = rect_cs(Vec2::new(w * 0.5 + (half + 12.0) * 0.5, cy), Vec2::new(half, card_h));
        let custom = rect_cs(Vec2::new(w * 0.5, party.max.y + 26.0), Vec2::new(cw, 44.0));
        let diff_label_y = custom.max.y + 24.0;
        let seg_w = (cw - 16.0) / 3.0;
        let dy = diff_label_y + 36.0;
        let diff = [0, 1, 2].map(|i| rect_cs(Vec2::new(w * 0.5 + (i as f32 - 1.0) * (seg_w + 8.0), dy), Vec2::new(seg_w, 44.0)));
        let start = rect_cs(Vec2::new(w * 0.5, dy + 92.0), Vec2::new(cw, 62.0));
        Layout { back, title_y, duel, party, custom, diff, diff_label_y, start, hint_y: dy + 150.0 }
    }

    fn draw_mode_art(canvas: &mut Canvas, r: Rect, kind: PracticeKind, selected: bool, t: f32) {
        let k = if selected { 1.0 } else { 0.45 };
        let c = r.center() - Vec2::new(0.0, 24.0);
        match kind {
            PracticeKind::Duel => {
                // Two fields joined by a portal.
                for (i, col) in [0u8, 1u8].iter().enumerate() {
                    let fc = c + Vec2::new(if i == 0 { -22.0 } else { 22.0 }, 0.0);
                    let pc = color::player(*col);
                    canvas.round_rect_line(fc, Vec2::new(14.0, 28.0), 3.0, 1.2, pc.intensity(0.9 * k), 1.0);
                    canvas.capsule(fc + Vec2::new(-9.0, 18.0), fc + Vec2::new(9.0, 18.0), 1.2, pc.intensity(2.0 * k), 1.0);
                }
                let arc_t = (t * 0.6).fract();
                let p = Vec2::new(-22.0 + 44.0 * arc_t, -34.0 - 10.0 * (std::f32::consts::PI * arc_t).sin());
                canvas.glow(c + p, 9.0, Rgba::WHITE.intensity(0.6 * k));
                canvas.circle_add(c + p, 2.6, Rgba::WHITE.intensity(2.5 * k));
                canvas.capsule(c + Vec2::new(-34.0, -28.0), c + Vec2::new(34.0, -28.0), 1.0, Rgba::hex(0xa78bfa).intensity(1.4 * k), 1.0);
            }
            PracticeKind::Party => {
                // A field with wells.
                canvas.round_rect_line(c, Vec2::new(22.0, 30.0), 3.0, 1.2, color::player(0).intensity(0.9 * k), 1.0);
                for (i, col) in [1u8, 3, 5].iter().enumerate() {
                    let wc = c + Vec2::new(-12.0 + 12.0 * i as f32, -12.0 + if i == 1 { -6.0 } else { 0.0 });
                    canvas.disc(wc, 7.0, t * 2.0 + i as f32, color::player(*col).intensity(1.6 * k));
                }
                canvas.capsule(c + Vec2::new(-12.0, 20.0), c + Vec2::new(12.0, 20.0), 1.2, color::player(0).intensity(2.0 * k), 1.0);
            }
        }
    }

    fn custom_ui(&mut self, egui: &egui::Context, ctx: &mut Ctx, l: &Layout) -> Transition {
        let w = ctx.viewport.screen.x;
        let cw = (w - 48.0).min(380.0);
        let bottom = ctx.viewport.screen.y - ctx.viewport.insets.bottom;
        let start = rect_cs(Vec2::new(w * 0.5, bottom - 42.0), Vec2::new(cw, 52.0));
        let body = egui::Rect::from_min_max(Pos2::new((w - cw) * 0.5, l.title_y + 58.0), Pos2::new((w + cw) * 0.5, start.min.y - 12.0));
        let mut action = None;
        widgets::screen_area(egui, "practice_setup", |ui| {
            if widgets::neon_button(ui, l.back.to_egui(), "back", "‹ Back", None, ButtonStyle::Ghost, true).clicked() {
                action = Some(SetupAction::Back);
            }
            if widgets::neon_button(ui, start.to_egui(), "start", "Start custom match", None, ButtonStyle::Primary(color::player_egui(2)), true).clicked() {
                action = Some(SetupAction::Start);
            }
        });
        widgets::scroll_region(egui, "custom-match-body", body, |ui| {
            ui.set_width(cw - 16.0);
            ui.style_mut().spacing.slider_width = cw - 74.0;
            ui.spacing_mut().interact_size.y = 36.0;
            ui.visuals_mut().widgets.active.bg_fill = theme::ACCENT;
            ui.label(egui::RichText::new("BOTS").font(theme::ui_bold(12.0)).color(theme::TEXT_DIM));
            ui.add(egui::Slider::new(&mut self.config.bots, 1..=7));
            ui.add_space(10.0);
            ui.label(egui::RichText::new("BOT SKILL").font(theme::ui_bold(12.0)).color(theme::TEXT_DIM));
            ui.horizontal(|ui| {
                let bw = (cw - 32.0) / 3.0;
                for (d, name) in DIFFS {
                    if ui.add_sized([bw, 40.0], egui::Button::new(name).selected(self.difficulty == d)).clicked() {
                        self.difficulty = d;
                    }
                }
            });
            ui.add_space(16.0);
            ui.style_mut().spacing.slider_width = cw - 32.0;
            for (label, frequency) in [("Gravity wells", &mut self.config.wells), ("Dimension holes", &mut self.config.holes), ("Random bumpers", &mut self.config.bumpers)] {
                let value = if *frequency == 0 { "Off".to_string() } else { format!("{}%", *frequency) };
                ui.label(egui::RichText::new(format!("{label} · {value}")).font(theme::ui_medium(15.0)).color(theme::TEXT));
                ui.add(egui::Slider::new(frequency, 0..=100).show_value(false));
                ui.add_space(10.0);
            }
            ui.label(egui::RichText::new("Slide to 0 to switch an item off. Higher values place it more often.").font(theme::body(13.0)).color(theme::TEXT_FAINT));
            ui.add_space(12.0);
            ui.label(egui::RichText::new(hint_text(crate::platform::TOUCH_PLATFORM)).font(theme::body(13.0)).color(theme::TEXT_FAINT));
            ui.add_space(8.0);
            let (text, color) = handicap_line(ui.painter(), ctx.profile.handicap, cw - 16.0);
            ui.label(egui::RichText::new(text).font(theme::ui_medium(13.0)).color(color));
        });
        if let Some(action) = action {
            ctx.audio.play(Sfx::UiTick);
            let mut profile = ctx.profile.clone();
            profile.name = ctx.online.play_name(&profile.name);
            return self.act_with(action, &profile, ctx.opts);
        }
        Transition::None
    }
}

impl Screen for PracticeSetupScreen {
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::PracticeSetup
    }

    /// Back leaves Custom first, then returns to the Solo hub.
    fn back(&mut self, _ctx: &mut Ctx) -> Transition {
        self.act_with(SetupAction::Back, &Profile::default(), &Options::default())
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        self.t += ctx.dt;
        self.tunables = ctx.online.dev.tunables.clone();
        ctx.thumbs.take_taps();
        Transition::None
    }

    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        if self.custom {
            return;
        }
        let l = Self::layout(ctx);
        for (kind, r) in [(PracticeKind::Duel, l.duel), (PracticeKind::Party, l.party)] {
            let sel = self.kind == kind;
            if sel {
                widgets::button_glow(canvas, r, Rgba::hex(0x22d3ee), 0.5);
            }
            Self::draw_mode_art(canvas, r, kind, sel, self.t);
        }
        widgets::button_glow(canvas, l.start, Rgba::hex(0xa3e635), 1.0);
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let l = Self::layout(ctx);
        let w = ctx.viewport.screen.x;
        let mut out = Transition::None;
        let p = egui.layer_painter(egui::LayerId::background());
        widgets::spaced_text(&p, Pos2::new(w * 0.5, l.title_y), "QUICK MATCH", theme::title(30.0), theme::TEXT, 3.0);
        p.text(Pos2::new(w * 0.5, l.title_y + 34.0), Align2::CENTER_CENTER, if self.custom { "Custom match" } else { "Warm up against bots" }, theme::ui_medium(15.0), theme::TEXT_DIM);
        if self.custom {
            return self.custom_ui(egui, ctx, &l);
        }
        p.text(Pos2::new(w * 0.5, l.diff_label_y), Align2::CENTER_CENTER, "BOT SKILL", theme::ui_bold(12.0), theme::TEXT_DIM);
        let hint = hint_text(crate::platform::TOUCH_PLATFORM);
        // Wrapped, not one long line: on a 360 dp phone the touch hint is wider than the screen.
        widgets::centered_text(&p, w * 0.5, l.hint_y - 9.0, hint, theme::body(13.0), theme::TEXT_FAINT, hint_width(w));
        // Your handicap, read-only: it is changed in a lobby.
        let (ht, hc) = handicap_line(&p, ctx.profile.handicap, hint_width(w));
        p.text(Pos2::new(w * 0.5, l.hint_y + HANDICAP_BELOW_HINT), Align2::CENTER_CENTER, ht, theme::ui_medium(13.0), hc);
        let mut profile = ctx.profile.clone();
        profile.name = ctx.online.play_name(&profile.name);
        let opts = ctx.opts.clone();
        widgets::screen_area(egui, "practice_setup", |ui| {
            let mut act = None;
            if widgets::neon_button(ui, l.back.to_egui(), "back", "‹ Back", None, ButtonStyle::Ghost, true).clicked() {
                act = Some(SetupAction::Back);
            }
            for (kind, r, title, sub) in [
                (PracticeKind::Duel, l.duel, "DUEL", "1 bot · portal"),
                (PracticeKind::Party, l.party, "PARTY", "3 bots · wells"),
            ] {
                let sel = self.kind == kind;
                let resp = ui.interact(r.to_egui(), ui.id().with(title), egui::Sense::click());
                let painter = ui.painter();
                let edge = if sel { theme::ACCENT } else { theme::PANEL_EDGE };
                painter.rect(r.to_egui(), 16.0, theme::PANEL.gamma_multiply(0.55), Stroke::new(if sel { 2.0_f32 } else { 1.0 }, edge), StrokeKind::Inside);
                let c = r.center();
                widgets::spaced_text(painter, Pos2::new(c.x, r.max.y - 40.0), title, theme::ui_bold(19.0), if sel { theme::TEXT } else { theme::TEXT_DIM }, 2.0);
                painter.text(Pos2::new(c.x, r.max.y - 18.0), Align2::CENTER_CENTER, sub, theme::body(13.0), theme::TEXT_DIM);
                if resp.clicked() {
                    act = Some(SetupAction::Kind(kind));
                }
            }
            for (i, (d, name)) in DIFFS.iter().enumerate() {
                let sel = self.difficulty == *d;
                let style = if sel { ButtonStyle::Secondary(theme::ACCENT) } else { ButtonStyle::Ghost };
                if widgets::neon_button(ui, l.diff[i].to_egui(), name, name, None, style, true).clicked() {
                    act = Some(SetupAction::Difficulty(*d));
                }
            }
            if widgets::neon_button(ui, l.custom.to_egui(), "custom", "Custom", None, ButtonStyle::Ghost, true).clicked() {
                act = Some(SetupAction::Custom);
            }
            if widgets::neon_button(ui, l.start.to_egui(), "start", "Start", None, ButtonStyle::Primary(color::player_egui(2)), true).clicked() {
                act = Some(SetupAction::Start);
            }
            if let Some(a) = act {
                ctx.audio.play(Sfx::UiTick);
                out = self.act_with(a, &profile, &opts);
            }
        });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::Audio;
    use crate::engine::Engine;
    use crate::haptics::NoHaptics;
    use crate::ui::screens::test_support::online;
    use decented_signet::relay::FakeNetwork;

    #[test]
    fn custom_start_applies_bot_skill_count_and_item_choices() {
        let mut setup = PracticeSetupScreen::new();
        setup.act(SetupAction::Custom);
        setup.act(SetupAction::Difficulty(Difficulty::Hard));
        setup.config = CustomMatch { bots: 5, wells: 0, holes: 100, bumpers: 0 };
        let Transition::To(mut screen) = setup.act(SetupAction::Start) else { panic!("start opens a game") };
        let game = screen.as_any_mut().downcast_mut::<GameScreen>().unwrap();
        let m = game.practice().unwrap();
        assert_eq!(m.bot_count(), 5);
        assert_eq!(m.skill(), Difficulty::Hard.skill());
        let t = &m.host().config().tunables;
        assert_eq!(t.wells_per_window_max, 0);
        assert_eq!(t.hole_first, Tunables::default().hole_first * 0.25);
    }

    /// System Back was once dead on this screen: the key press
    /// goes through `Engine::request_back`, so test it there.
    #[test]
    fn system_back_on_practice_setup_returns_to_the_solo_hub() {
        let net = FakeNetwork::new();
        let o = online("setup-back", &net, None);
        let dir = o.net_config().data_dir.clone();
        let profile = Profile { onboarded: true, ..Profile::default() };
        let mut e = Engine::new(Box::new(PracticeSetupScreen::new()), Audio::silent(), Box::new(NoHaptics::default()), profile, dir, Options::default(), o);
        assert_eq!(e.kind(), ScreenKind::PracticeSetup);
        // A few idle frames first: Back must work on a screen that is up.
        for _ in 0..5 {
            let _ = e.frame(1.0 / 60.0, Vec2::new(450.0, 900.0), 1.0, egui::RawInput::default());
        }
        assert_eq!(e.kind(), ScreenKind::PracticeSetup);
        e.request_back();
        let out = e.frame(1.0 / 60.0, Vec2::new(450.0, 900.0), 1.0, egui::RawInput::default());
        assert!(!out.quit);
        assert_eq!(e.kind(), ScreenKind::Solo, "Back goes up to the Solo hub");
    }
}
