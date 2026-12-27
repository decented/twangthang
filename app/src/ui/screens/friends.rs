//! The Friends hub (PLAY FRIENDS on Home): Host a game, Join with a code,
//! Nearby games, and Friends (the people you've played with). These are the entry points Home used to carry
//! itself; they behave the same (hosting and joining with a code need a My
//! Signet persona, so signed out they open sign-in first and carry on
//! afterwards: [`super::home::gate`]; Nearby needs none).

use super::friends_list::FriendsListScreen;
use super::home::{gate, Gate, HomeScreen};
use super::join::JoinScreen;
use super::keeps::KeepsScreen;
use super::lobby::LobbyScreen;
use super::nearby::NearbyScreen;
use super::signin::After;
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::platform::Rect;
use crate::render::color::Rgba;
use crate::render::Canvas;
use crate::ui::theme;
use crate::ui::widgets::{self, rect_cs, ButtonStyle};
use egui::{Color32, Pos2};
use twang_core::Vec2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FriendsAction {
    Host,
    Join,
    Nearby,
    /// Keeps you have been let into.
    Keeps,
    /// The people you've played with, and your My Signet contacts.
    Friends,
    Back,
}

const ROWS: [(FriendsAction, &str, &str, u32); 5] = [
    (FriendsAction::Host, "Host Game", "Friends join with a code", 0xf472b6),
    (FriendsAction::Join, "Join with Code", "Type the six letters", 0x6d7cff),
    (FriendsAction::Nearby, "Nearby Games", "Wi-Fi or Bluetooth", 0x6d7cff),
    (FriendsAction::Keeps, "My Keeps", "Rejoin without a code", 0xa3e635),
    (FriendsAction::Friends, "Friends", "People you've played with", 0x22d3ee),
];

pub struct FriendsScreen {
    t: f32,
    toast: Option<(String, f32)>,
}

impl Default for FriendsScreen {
    fn default() -> Self {
        Self::new()
    }
}

impl FriendsScreen {
    pub fn new() -> FriendsScreen {
        FriendsScreen { t: 0.0, toast: None }
    }

    pub fn toast_text(&self) -> Option<&str> {
        self.toast.as_ref().map(|(m, _)| m.as_str())
    }

    fn online(&mut self, then: After, ctx: &mut Ctx, go: impl FnOnce(&mut Ctx) -> Transition) -> Transition {
        match gate(then, super::play_online::Return::Friends, ctx) {
            Gate::Ready => go(ctx),
            Gate::Redirect(t) => t,
            Gate::Toast(m) => {
                self.toast = Some((m.into(), 3.2));
                Transition::None
            }
        }
    }

    /// What a button does (free of egui, for tests).
    pub fn act(&mut self, a: FriendsAction, ctx: &mut Ctx) -> Transition {
        match a {
            FriendsAction::Host => self.online(After::Host, ctx, LobbyScreen::host),
            FriendsAction::Join => self.online(After::Join, ctx, |_| Transition::To(Box::new(JoinScreen::new()))),
            FriendsAction::Nearby => Transition::To(Box::new(NearbyScreen::new())),
            // My Keeps lists local files; Join and Paste invite there ask for sign-in.
            FriendsAction::Keeps => Transition::To(Box::new(KeepsScreen::new())),
            FriendsAction::Friends => Transition::To(Box::new(FriendsListScreen::new())),
            FriendsAction::Back => Transition::To(Box::new(HomeScreen::new())),
        }
    }

    fn layout(ctx: &Ctx) -> (f32, Vec<(FriendsAction, Rect)>) {
        let vp = &ctx.viewport;
        let w = vp.screen.x;
        let top = vp.insets.top;
        let cw = (w - 48.0).min(380.0);
        let title_y = top + 96.0 + ((vp.screen.y - top - 96.0 - 480.0) * 0.3).max(0.0);
        let mut y = title_y + 66.0;
        let mut rows = Vec::new();
        for (i, (a, ..)) in ROWS.iter().enumerate() {
            let h = if i == 0 { 82.0 } else { 70.0 };
            rows.push((*a, rect_cs(Vec2::new(w * 0.5, y + h * 0.5), Vec2::new(cw, h))));
            y += h + if i == 0 { 20.0 } else { 12.0 };
        }
        (title_y, rows)
    }
}

impl Screen for FriendsScreen {
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::Friends
    }

    fn back(&mut self, ctx: &mut Ctx) -> Transition {
        self.act(FriendsAction::Back, ctx)
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        self.t += ctx.dt;
        if let Some((_, left)) = self.toast.as_mut() {
            *left -= ctx.dt;
            if *left <= 0.0 {
                self.toast = None;
            }
        }
        ctx.thumbs.take_taps();
        Transition::None
    }

    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let (title_y, rows) = Self::layout(ctx);
        let w = ctx.viewport.screen.x;
        canvas.glow(Vec2::new(w * 0.5, title_y + 8.0), 150.0, Rgba::hex(0xf472b6).intensity(0.1));
        for (i, (_, r)) in rows.iter().enumerate() {
            widgets::button_glow(canvas, *r, Rgba::hex(ROWS[i].3), if i == 0 { 0.9 } else { 0.18 });
        }
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let (title_y, rows) = Self::layout(ctx);
        let w = ctx.viewport.screen.x;
        let vp = ctx.viewport;
        let p = egui.layer_painter(egui::LayerId::background());
        widgets::spaced_text(&p, Pos2::new(w * 0.5, title_y), "PLAY FRIENDS", theme::title(34.0), theme::TEXT, 4.0);
        p.text(Pos2::new(w * 0.5, title_y + 32.0), egui::Align2::CENTER_CENTER, "Same room, same network, or far away", theme::ui_medium(14.5), theme::TEXT_DIM);
        let mut act = None;
        widgets::screen_area(egui, "friends", |ui| {
            if widgets::back_button(ui, &vp, "‹ Back") {
                act = Some(FriendsAction::Back);
            }
            for (i, (a, r)) in rows.iter().enumerate() {
                let (_, label, sub, hex) = ROWS[i];
                let c = Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8);
                let style = if i == 0 { ButtonStyle::Primary(c) } else { ButtonStyle::Secondary(c) };
                if widgets::neon_button(ui, r.to_egui(), &format!("{a:?}"), label, Some(sub), style, true).clicked() {
                    act = Some(*a);
                }
            }
        });
        if let Some(a) = act {
            ctx.audio.play(Sfx::UiTick);
            return self.act(a, ctx);
        }
        if let Some((msg, left)) = &self.toast {
            widgets::toast_above(egui, &vp, widgets::default_bar_top(&vp), msg, *left);
        }
        Transition::None
    }
}
