//! Dead-end states: "Host left the game", "Lost connection",
//! "Removed from the game". A big emblem, a title, friendly copy, and a way
//! back home (plus Nearby Games where that helps).

use super::home::HomeScreen;
use super::nearby::NearbyScreen;
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::platform::Rect;
use crate::render::color::Rgba;
use crate::render::Canvas;
use crate::ui::widgets::{self, rect_cs, ButtonStyle};
use crate::ui::theme;
use egui::{Align2, Pos2};
use twang_core::Vec2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    HostLeft,
    LostConnection,
    Removed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeAction {
    Home,
    Nearby,
}

pub struct NoticeScreen {
    pub kind: NoticeKind,
    title: String,
    body: String,
    t: f32,
}

impl NoticeScreen {
    pub fn host_left() -> NoticeScreen {
        NoticeScreen {
            kind: NoticeKind::HostLeft,
            title: "HOST LEFT".into(),
            body: "The host left the game, so this match is over. Start your own, or join another.".into(),
            t: 0.0,
        }
    }

    /// A Keep took this player out of the game (their invite was removed): it
    /// said so, with its reason, before it closed the link. The Keep's own
    /// words are cut to the same length the session cuts them to.
    pub fn removed(reason: &str) -> NoticeScreen {
        let reason: String = reason.chars().filter(|c| !c.is_control()).take(twang_session::proto::MAX_REMOVED_REASON_CHARS).collect();
        let reason = reason.trim();
        let mut body = "You were removed from this Keep.".to_string();
        if !reason.is_empty() {
            body.push('\n');
            body.push_str(reason);
        }
        NoticeScreen { kind: NoticeKind::Removed, title: "REMOVED".into(), body, t: 0.0 }
    }

    pub fn lost_connection(reason: &str) -> NoticeScreen {
        let (kind, title, body) = match reason {
            r if r.contains("Kicked") => (NoticeKind::Removed, "REMOVED", "The host removed you from the game.".to_string()),
            r if r.contains("ConfirmTimeout") => (
                NoticeKind::LostConnection,
                "TIMED OUT",
                "You took too long to confirm, so the host let the seat go. Join again with the same code.".to_string(),
            ),
            _ => (
                NoticeKind::LostConnection,
                "LOST CONNECTION",
                "We lost the connection to the host. Check your Wi-Fi or data, then join again.".to_string(),
            ),
        };
        NoticeScreen { kind, title: title.into(), body, t: 0.0 }
    }

    /// The words on the screen (tests).
    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn body(&self) -> &str {
        &self.body
    }

    pub fn act(&mut self, a: NoticeAction) -> Transition {
        match a {
            NoticeAction::Home => Transition::To(Box::new(HomeScreen::new())),
            NoticeAction::Nearby => Transition::To(Box::new(NearbyScreen::new())),
        }
    }

    fn layout(ctx: &Ctx) -> (f32, Rect, Rect) {
        let w = ctx.viewport.screen.x;
        let h = ctx.viewport.screen.y;
        let cy = h * 0.36;
        let bw = (w - 64.0).min(340.0);
        let home = rect_cs(Vec2::new(w * 0.5, h * 0.66), Vec2::new(bw, 58.0));
        let nearby = rect_cs(Vec2::new(w * 0.5, h * 0.66 + 70.0), Vec2::new(bw, 50.0));
        (cy, home, nearby)
    }
}

impl Screen for NoticeScreen {
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::Notice
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        self.t += ctx.dt;
        ctx.thumbs.take_taps();
        ctx.backdrop.speed01 = 0.0;
        Transition::None
    }

    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let (cy, home, _) = Self::layout(ctx);
        let w = ctx.viewport.screen.x;
        let c = Vec2::new(w * 0.5, cy - 70.0);
        let danger = Rgba::hex(0xff4d5e);
        let pulse = 1.0 + 0.06 * (self.t * 2.4).sin();
        canvas.glow(c, 120.0 * pulse, danger.intensity(0.18));
        // A broken band: two emitters, the beam snapped in the middle.
        let a = c + Vec2::new(-64.0, 6.0);
        let b = c + Vec2::new(64.0, 6.0);
        let gap = 12.0 + 3.0 * (self.t * 3.0).sin();
        for (from, to) in [(a, c + Vec2::new(-gap, 14.0)), (b, c + Vec2::new(gap, 14.0))] {
            canvas.glow_line(from, to, 10.0, danger.intensity(0.35));
            canvas.capsule(from, to, 1.8, danger.whiten(0.4).intensity(2.2), 1.0);
        }
        for e in [a, b] {
            canvas.glow(e, 20.0, danger.intensity(0.6));
            canvas.ring(e, 7.0, 2.4, danger.whiten(0.3).intensity(1.8), 1.0);
        }
        for k in 0..6 {
            let ang = self.t * 1.7 + k as f32 * 1.047;
            let p = c + Vec2::new(ang.cos() * (18.0 + 4.0 * k as f32), 14.0 + ang.sin() * 10.0);
            canvas.circle_add(p, 1.8, danger.whiten(0.5).intensity(2.4));
        }
        widgets::button_glow(canvas, home, Rgba::hex(0x22d3ee), 0.9);
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let (cy, home, nearby) = Self::layout(ctx);
        let w = ctx.viewport.screen.x;
        let p = egui.layer_painter(egui::LayerId::background());
        widgets::spaced_text(&p, Pos2::new(w * 0.5, cy + 20.0), &self.title, theme::title(30.0), theme::TEXT, 3.0);
        widgets::centered_text(&p, w * 0.5, cy + 52.0, &self.body, theme::ui_medium(16.0), theme::TEXT_DIM, (w - 72.0).min(360.0));
        let _ = Align2::CENTER_CENTER;
        let mut out = Transition::None;
        let show_nearby = self.kind != NoticeKind::Removed;
        widgets::screen_area(egui, "notice", |ui| {
            let mut act = None;
            if widgets::neon_button(ui, home.to_egui(), "home", "Back to home", None, ButtonStyle::Primary(theme::ACCENT), true).clicked() {
                act = Some(NoticeAction::Home);
            }
            if show_nearby && widgets::neon_button(ui, nearby.to_egui(), "nearby", "Nearby games", None, ButtonStyle::Ghost, true).clicked() {
                act = Some(NoticeAction::Nearby);
            }
            if let Some(a) = act {
                ctx.audio.play(Sfx::UiTick);
                out = self.act(a);
            }
        });
        out
    }
}
