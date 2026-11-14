//! A friend link, opened: "Friend link. Send your details so
//! they can add you?", with the name they would see. Send makes the hello;
//! nothing leaves the phone before that tap. The link carries no name, so the
//! screen cannot say whose it is.
//!
//! Reached from an OS intent (`twangthang://friend#…`), the clipboard check
//! on first launch, and "Paste a friend link" on Friends. Signed out, it goes
//! through sign-in first ([`open`]).

use super::friends_list::FriendsListScreen;
use super::signin::{After, SignInScreen};
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::online::OnlinePrep;
use crate::platform::Rect;
use crate::render::color::Rgba;
use crate::render::Canvas;
use crate::ui::theme;
use crate::ui::widgets::{self, rect_cs, ButtonStyle};
use decented_signet::FriendLink;
use egui::{Align2, Pos2};
use twang_core::Vec2;

/// The question the screen asks.
pub const QUESTION: &str = "Friend link. Send your details so they can add you?";

/// Follow a friend link: to the confirm screen, through sign-in first when
/// needed. A link to your own install, or one that has lapsed, says so on
/// Friends instead.
pub fn open(ctx: &mut Ctx, link: FriendLink) -> Transition {
    if link.to == ctx.online.runtime_pubkey() {
        ctx.online.notice("That's your own friend link.");
        return Transition::To(Box::new(FriendsListScreen::new()));
    }
    if link.exp <= crate::online::persona::unix_now() {
        ctx.online.notice("That friend link has expired.");
        return Transition::To(Box::new(FriendsListScreen::new()));
    }
    match ctx.online.prepare_online() {
        OnlinePrep::SignedOut => Transition::To(Box::new(SignInScreen::welcome(After::FriendLink(link)))),
        OnlinePrep::NeedsConfirm => Transition::To(Box::new(SignInScreen::confirming(After::FriendLink(link)))),
        OnlinePrep::NeedsPermission => Transition::To(Box::new(super::play_online::PlayOnlineScreen::new(super::play_online::Return::Home))),
        OnlinePrep::Ready => Transition::To(Box::new(FriendLinkScreen::new(link))),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FriendLinkAction {
    Send,
    Cancel,
}

pub struct FriendLinkScreen {
    link: FriendLink,
    t: f32,
}

impl FriendLinkScreen {
    pub fn new(link: FriendLink) -> FriendLinkScreen {
        FriendLinkScreen { link, t: 0.0 }
    }

    pub fn link(&self) -> &FriendLink {
        &self.link
    }

    /// The name they would see: exactly what the hello carries. With no
    /// name to give, the hello has none, and they see "Someone".
    pub fn your_name(ctx: &Ctx) -> String {
        ctx.online.friend_name().unwrap_or_else(|| "Someone".to_string())
    }

    /// What a button does (free of egui, for tests).
    pub fn act(&mut self, a: FriendLinkAction, ctx: &mut Ctx) -> Transition {
        match a {
            FriendLinkAction::Send => {
                ctx.online.use_friend_link(&self.link);
                ctx.online.notice("Sending…");
            }
            FriendLinkAction::Cancel => {}
        }
        Transition::To(Box::new(FriendsListScreen::new()))
    }

    fn layout(ctx: &Ctx) -> (f32, Rect, Rect) {
        let w = ctx.viewport.screen.x;
        let h = ctx.viewport.screen.y;
        let bw = (w - 64.0).min(340.0);
        let send = rect_cs(Vec2::new(w * 0.5, h * 0.62), Vec2::new(bw, 58.0));
        let cancel = rect_cs(Vec2::new(w * 0.5, h * 0.62 + 70.0), Vec2::new(bw, 50.0));
        (h * 0.26, send, cancel)
    }
}

impl Screen for FriendLinkScreen {
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::FriendLink
    }

    fn back(&mut self, ctx: &mut Ctx) -> Transition {
        self.act(FriendLinkAction::Cancel, ctx)
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        self.t += ctx.dt;
        ctx.thumbs.take_taps();
        ctx.backdrop.speed01 = 0.0;
        Transition::None
    }

    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let (cy, send, _) = Self::layout(ctx);
        let w = ctx.viewport.screen.x;
        canvas.glow(Vec2::new(w * 0.5, cy + 40.0), 130.0 * (1.0 + 0.05 * (self.t * 2.0).sin()), Rgba::hex(0xf472b6).intensity(0.14));
        widgets::button_glow(canvas, send, Rgba::hex(0x22d3ee), 0.9);
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let (cy, send, cancel) = Self::layout(ctx);
        let w = ctx.viewport.screen.x;
        let p = egui.layer_painter(egui::LayerId::background());
        widgets::spaced_text(&p, Pos2::new(w * 0.5, cy), "FRIEND LINK", theme::title(30.0), theme::TEXT, 3.0);
        let y = widgets::centered_text(&p, w * 0.5, cy + 40.0, QUESTION, theme::ui_medium(17.0), theme::TEXT, (w - 72.0).min(360.0));
        let name = widgets::fit_text(&p, &Self::your_name(ctx), theme::ui_bold(22.0), (w - 72.0).min(360.0));
        p.text(Pos2::new(w * 0.5, cy + 40.0 + y + 34.0), Align2::CENTER_CENTER, "They will see", theme::body(13.0), theme::TEXT_DIM);
        p.text(Pos2::new(w * 0.5, cy + 40.0 + y + 62.0), Align2::CENTER_CENTER, name, theme::ui_bold(22.0), theme::ACCENT);
        let mut out = Transition::None;
        widgets::screen_area(egui, "friend-link", |ui| {
            let mut act = None;
            if widgets::neon_button(ui, send.to_egui(), "send", "Send", None, ButtonStyle::Primary(theme::ACCENT), true).clicked() {
                act = Some(FriendLinkAction::Send);
            }
            if widgets::neon_button(ui, cancel.to_egui(), "cancel", "Cancel", None, ButtonStyle::Ghost, true).clicked() {
                act = Some(FriendLinkAction::Cancel);
            }
            if let Some(a) = act {
                ctx.audio.play(Sfx::UiTick);
                out = self.act(a, ctx);
            }
        });
        out
    }
}
