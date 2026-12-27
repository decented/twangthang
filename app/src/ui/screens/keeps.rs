//! My Keeps: the Keeps you have been let into, one tap to rejoin.
//!
//! A Keep is a host that stays up. You are let into one by an invite link
//! (`twangthang://keep/...`), or by joining a game on it with a room code: the
//! Keep then hands your phone a pass, and the Keep is saved here. Join dials
//! the Keep with the saved pass and lands in the game it has open, whatever
//! the room code is now. Forget takes a Keep out of the list after a second
//! tap ("You'll need a new invite to return."). Paste invite joins a Keep from
//! a link on the clipboard.
//!
//! The list lives in `keeps.json` ([`crate::keeps`]). Joining needs a My Signet
//! persona like any online game, so Join and Paste invite go through
//! [`super::home::gate`] and carry on after sign-in.

use super::friends::FriendsScreen;
use super::home::{gate, Gate};
use super::join::JoinScreen;
use super::play_online::Return;
use super::signin::After;
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::keeps::{self, Keep, KeepInvite, KeepLink};
use crate::render::Canvas;
use crate::ui::theme;
use crate::ui::widgets::{self, ButtonStyle};
use egui::{Align2, Color32, Pos2};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeepsAction {
    Back,
    /// Join the Keep on the clipboard.
    Paste,
    /// Rejoin the Keep with this host key (hex).
    Join(String),
    /// First tap on Forget: ask.
    AskForget(String),
    CancelForget,
    /// Second tap: take the Keep out of the list.
    Forget(String),
}

/// A saved Keep's name as it is drawn (a Keep's host typed it), else its ID.
pub fn shown_name(keep: &Keep) -> String {
    match crate::ui::who::without_marks(&keep.name).trim() {
        "" => keeps::keep_id(&keep.host_key),
        name => name.to_string(),
    }
}

/// How tall a Keep's row is.
const ROW_H: f32 = 78.0;
/// The two buttons on a row.
const BTN_W: f32 = 84.0;
const BTN_H: f32 = 40.0;

pub const TITLE: &str = "MY KEEPS";
pub const SUBTITLE: &str = "Keeps you can rejoin without a code";
pub const EMPTY_TEXT: &str = "No Keeps yet. Join one from an invite link, or join a game on a Keep with its code and it will be saved here.";
pub const FORGET_ASK: &str = "Forget this Keep? You'll need a new invite to return.";

pub struct KeepsScreen {
    t: f32,
    /// The saved Keeps, newest play first; `None` until read from `keeps.json`.
    list: Option<Vec<Keep>>,
    /// The Keep (host key) whose Forget is waiting for a second tap.
    confirm: Option<String>,
    toast: Option<(String, f32)>,
}

impl Default for KeepsScreen {
    fn default() -> Self {
        Self::new()
    }
}

impl KeepsScreen {
    pub fn new() -> KeepsScreen {
        KeepsScreen { t: 0.0, list: None, confirm: None, toast: None }
    }

    /// The message on screen now (tests).
    pub fn toast_text(&self) -> Option<&str> {
        self.toast.as_ref().map(|(m, _)| m.as_str())
    }

    /// The Keeps shown (tests); empty until the first frame or action reads them.
    pub fn keeps(&self) -> &[Keep] {
        self.list.as_deref().unwrap_or(&[])
    }

    /// The Keep whose Forget is waiting for its second tap (tests).
    pub fn confirming(&self) -> Option<&str> {
        self.confirm.as_deref()
    }

    fn load(&mut self, ctx: &Ctx) {
        self.list = Some(keeps::load(ctx.data_dir));
    }

    fn say(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), 3.2));
    }

    /// Join `invite` once the player may play online.
    fn join(&mut self, invite: KeepInvite, ctx: &mut Ctx) -> Transition {
        match gate(After::Keep(invite), Return::Keeps, ctx) {
            Gate::Ready => JoinScreen::from_keep(ctx, &invite, true),
            Gate::Redirect(t) => t,
            Gate::Toast(m) => {
                self.say(m);
                Transition::None
            }
        }
    }

    /// What a button does (free of egui, for tests).
    pub fn act(&mut self, a: KeepsAction, ctx: &mut Ctx) -> Transition {
        if self.list.is_none() {
            self.load(ctx);
        }
        match a {
            KeepsAction::Back => Transition::To(Box::new(FriendsScreen::new())),
            KeepsAction::Paste => match ctx.online.platform.read_clipboard().as_deref().and_then(keeps::invite_in_text) {
                None => {
                    self.say(keeps::NO_INVITE_ON_CLIPBOARD);
                    Transition::None
                }
                Some(KeepLink::Bad) => {
                    self.say(keeps::NOT_AN_INVITE);
                    Transition::None
                }
                Some(KeepLink::Invite(invite)) => self.join(invite, ctx),
            },
            KeepsAction::Join(host_key) => {
                self.confirm = None;
                let keys = self.keeps().iter().find(|k| k.host_key.eq_ignore_ascii_case(&host_key)).and_then(Keep::keys);
                match keys {
                    Some((host_key, secret)) => self.join(KeepInvite { host_key, secret }, ctx),
                    None => {
                        self.say(keeps::NOT_AN_INVITE);
                        Transition::None
                    }
                }
            }
            KeepsAction::AskForget(host_key) => {
                self.confirm = Some(host_key);
                Transition::None
            }
            KeepsAction::CancelForget => {
                self.confirm = None;
                Transition::None
            }
            KeepsAction::Forget(host_key) => {
                self.confirm = None;
                let name = self.keeps().iter().find(|k| k.host_key.eq_ignore_ascii_case(&host_key)).map(shown_name);
                match keeps::forget_saved(ctx.data_dir, &host_key) {
                    Ok(()) => self.say(format!("Forgot {}.", name.unwrap_or_else(|| "that Keep".into()))),
                    Err(e) => self.say(format!("Couldn't forget that Keep: {e}")),
                }
                self.load(ctx);
                Transition::None
            }
        }
    }

    /// The Paste invite button and where the list starts.
    fn layout(ctx: &Ctx) -> (egui::Rect, egui::Rect) {
        let vp = &ctx.viewport;
        let (w, h, top) = (vp.screen.x, vp.screen.y, vp.insets.top);
        let cw = (w - 32.0).min(420.0);
        let paste = egui::Rect::from_min_size(Pos2::new((w - cw) * 0.5, top + 84.0), egui::vec2(cw, 56.0));
        let body = egui::Rect::from_min_max(Pos2::new(0.0, paste.max.y + 14.0), Pos2::new(w, h));
        (paste, body)
    }
}

impl Screen for KeepsScreen {
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::Keeps
    }

    fn back(&mut self, ctx: &mut Ctx) -> Transition {
        self.act(KeepsAction::Back, ctx)
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        self.t += ctx.dt;
        if let Some((_, left)) = self.toast.as_mut() {
            *left -= ctx.dt;
            if *left <= 0.0 {
                self.toast = None;
            }
        }
        if self.list.is_none() {
            self.load(ctx);
        }
        ctx.thumbs.take_taps();
        Transition::None
    }

    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let w = ctx.viewport.screen.x;
        canvas.glow(twang_core::Vec2::new(w * 0.5, ctx.viewport.insets.top + 30.0), 150.0, crate::render::color::Rgba::hex(0x22d3ee).intensity(0.1));
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let vp = ctx.viewport;
        let (w, top) = (vp.screen.x, vp.insets.top);
        let (paste, body) = Self::layout(ctx);
        let p = egui.layer_painter(egui::LayerId::background());
        let back = widgets::back_rect(&vp);
        widgets::header_title(&p, w, top + 25.0, TITLE, 22.0, 2.5, back.max.x, w - 14.0);
        p.text(Pos2::new(w * 0.5, top + 66.0), Align2::CENTER_CENTER, SUBTITLE, theme::ui_medium(14.0), theme::TEXT_DIM);
        let list = self.list.clone().unwrap_or_default();
        let confirm = self.confirm.clone();
        let now = keeps::unix_now();
        let mut act = None;
        widgets::screen_area(egui, "keeps-top", |ui| {
            if widgets::back_button(ui, &vp, "‹ Back") {
                act = Some(KeepsAction::Back);
            }
            if widgets::neon_button(ui, paste, "keeps-paste", "Paste invite", Some("From a Keep link you copied"), ButtonStyle::Primary(theme::ACCENT), true).clicked() {
                act = Some(KeepsAction::Paste);
            }
        });
        if list.is_empty() {
            widgets::centered_text(&p, w * 0.5, body.min.y + 40.0, EMPTY_TEXT, theme::ui_medium(15.0), theme::TEXT_DIM, (w - 64.0).min(340.0));
        } else {
            widgets::scroll_region(egui, "keeps-body", body, |ui| {
                for (i, keep) in list.iter().enumerate() {
                    if let Some(a) = row(ui, w, i, keep, confirm.as_deref() == Some(keep.host_key.as_str()), now) {
                        act = Some(a);
                    }
                    ui.add_space(10.0);
                }
                ui.add_space(24.0);
            });
        }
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

/// One Keep: its name and when you last played, with Join and Forget; or, after a
/// first tap on Forget, the question with Forget and Cancel.
fn row(ui: &mut egui::Ui, w: f32, i: usize, keep: &Keep, asking: bool, now: u64) -> Option<KeepsAction> {
    let cw = (w - 32.0).min(420.0);
    let (slot, _) = ui.allocate_exact_size(egui::vec2(w, ROW_H), egui::Sense::hover());
    let r = egui::Rect::from_min_size(Pos2::new((w - cw) * 0.5, slot.min.y), egui::vec2(cw, ROW_H));
    widgets::card(ui.painter(), r, if asking { theme::GOLD } else { theme::PANEL_EDGE });
    let by = r.center().y - BTN_H * 0.5;
    let right = r.max.x - 12.0;
    let second = egui::Rect::from_min_size(Pos2::new(right - BTN_W, by), egui::vec2(BTN_W, BTN_H));
    let first = egui::Rect::from_min_size(Pos2::new(right - BTN_W * 2.0 - 8.0, by), egui::vec2(BTN_W, BTN_H));
    let text_w = first.min.x - r.min.x - 14.0 - 10.0;
    let p = ui.painter().clone();
    let mut out = None;
    if asking {
        let name = widgets::fit_text(&p, &shown_name(keep), theme::ui_bold(16.0), text_w);
        p.text(Pos2::new(r.min.x + 14.0, r.min.y + 18.0), Align2::LEFT_CENTER, name, theme::ui_bold(16.0), theme::TEXT);
        let g = p.layout(FORGET_ASK.to_string(), theme::body(12.0), Color32::from_rgb(0xff, 0xb0, 0x8a), text_w);
        p.galley(Pos2::new(r.min.x + 14.0, r.min.y + 32.0), g, theme::TEXT_DIM);
        if widgets::neon_button(ui, first, &format!("keep-cancel-{i}"), "Cancel", None, ButtonStyle::Ghost, true).clicked() {
            out = Some(KeepsAction::CancelForget);
        }
        if widgets::neon_button(ui, second, &format!("keep-sure-{i}"), "Forget", None, ButtonStyle::Primary(theme::DANGER), true).clicked() {
            out = Some(KeepsAction::Forget(keep.host_key.clone()));
        }
    } else {
        let name = widgets::fit_text(&p, &shown_name(keep), theme::ui_bold(17.0), text_w);
        p.text(Pos2::new(r.min.x + 14.0, r.center().y - 9.0), Align2::LEFT_CENTER, name, theme::ui_bold(17.0), theme::TEXT);
        let sub = format!("{} \u{b7} last played {}", keeps::keep_id(&keep.host_key), keeps::ago(keep.last_joined, now));
        let sub = widgets::fit_text(&p, &sub, theme::body(12.5), text_w);
        p.text(Pos2::new(r.min.x + 14.0, r.center().y + 12.0), Align2::LEFT_CENTER, sub, theme::body(12.5), theme::TEXT_DIM);
        if widgets::neon_button(ui, first, &format!("keep-forget-{i}"), "Forget", None, ButtonStyle::Ghost, true).clicked() {
            out = Some(KeepsAction::AskForget(keep.host_key.clone()));
        }
        if widgets::neon_button(ui, second, &format!("keep-join-{i}"), "Join", None, ButtonStyle::Primary(theme::ACCENT), true).clicked() {
            out = Some(KeepsAction::Join(keep.host_key.clone()));
        }
    }
    out
}
