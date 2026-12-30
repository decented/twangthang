//! Home: title, profile chip, two big buttons (PLAY SOLO and
//! PLAY FRIENDS) and Settings.
//!
//! Every button goes through [`HomeScreen::act`]. PLAY SOLO opens the Solo hub
//! (Climb, Endless, Training, Quick match); PLAY FRIENDS opens the Friends hub
//! (Host / Join / Nearby / Contacts). Host and Join (by code) need a
//! My Signet persona: signed out, they open sign-in first and continue after
//! ([`gate`], shared with the Friends hub). Nearby needs nothing.
//! Pending invites show as a banner ("Alex invited you — Join?").
//! First launch goes on to the card that offers How to play, once; nothing
//! there asks for sign-in. An invite link the app
//! was opened with (or found on the clipboard at first launch) is offered by
//! the engine on any screen ("Join invite ABCDEF?"); [`open_link`] is what
//! "Join" does. System Back on Home quits the app.

use super::friends::FriendsScreen;
use super::join::JoinScreen;
use super::lobby::LobbyScreen;
use super::more_games::{MoreGamesScreen, Return as GamesReturn};
use super::nearby::NearbyScreen;
use super::practice_setup::PracticeSetupScreen;
use super::settings::SettingsScreen;
use super::signin::{After, SignInScreen};
use super::solo::SoloScreen;
use super::academy::AcademyScreen;
use crate::online::invite_link::InviteLink;
use crate::online::{OnlinePrep, ASK_TO_PLAY, CONFIRM_TO_PLAY};
use super::play_online::{PlayOnlineScreen, Return};
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::platform::Rect;
use crate::render::color::{self, Rgba, StyleColors};
use crate::render::Canvas;
use crate::ui::widgets::{self, rect_cs, ButtonStyle};
use crate::ui::theme;
use egui::{Align2, Pos2};
use twang_core::Vec2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HomeAction {
    /// The Solo hub.
    PlaySolo,
    /// The Friends hub.
    PlayFriends,
    Host,
    Join,
    Nearby,
    Practice,
    HowToPlay,
    /// The games catalog: get, open or update the other kit games.
    MoreGames,
    Settings,
    /// The profile chip (signed out: sign in).
    Profile,
    AcceptInvite,
    DismissInvite,
    /// The "Update to vX" pill: download the release and open Android's installer.
    Update,
}

pub struct HomeScreen {
    t: f32,
    toast: Option<(String, f32)>,
    entered: bool,
}

impl Default for HomeScreen {
    fn default() -> Self {
        Self::new()
    }
}

/// Height of the update pill, and the room it adds under the How to play row.
const UPDATE_H: f32 = 40.0;
const UPDATE_ROOM: f32 = UPDATE_H + 10.0;
/// Height of the small row under Settings (How to play and More games, side by side), and the room it takes.
const HOWTO_H: f32 = 40.0;
const HOWTO_ROOM: f32 = HOWTO_H + 10.0;

struct Layout {
    title_y: f32,
    band_y: f32,
    buttons: Vec<(HomeAction, Rect)>,
    chip: Rect,
    /// Under Settings, while an update is on offer or being fetched.
    update: Option<Rect>,
}

const MAIN: [(HomeAction, &str, Option<&str>); 2] = [
    (HomeAction::PlaySolo, "Play Solo", Some("Climb, Endless and Training")),
    (HomeAction::PlayFriends, "Play Friends", Some("Host, join or find a game nearby")),
];

/// What stands between a player and an online screen.
pub enum Gate {
    /// Signed in and confirmed: carry on.
    Ready,
    /// Go here first (sign-in).
    Redirect(Transition),
    /// Stay, and say this.
    Toast(&'static str),
}

/// Online play needs a persona and a confirmed device: route there first.
///
/// The only place the app asks My Signet for a new attestation: when the
/// player actually goes online (not on launch, not on resume).
/// A persona with no bunker and no approval is sent to the Play online
/// screen, which comes back to `from`.
pub fn gate(then: After, from: Return, ctx: &mut Ctx) -> Gate {
    match ctx.online.prepare_online() {
        OnlinePrep::SignedOut => Gate::Redirect(Transition::To(Box::new(SignInScreen::welcome(then)))),
        OnlinePrep::NeedsConfirm => Gate::Toast(CONFIRM_TO_PLAY),
        OnlinePrep::NeedsPermission => Gate::Redirect(Transition::To(Box::new(PlayOnlineScreen::new(from)))),
        OnlinePrep::Ready => Gate::Ready,
    }
}

impl HomeScreen {
    pub fn new() -> HomeScreen {
        HomeScreen { t: 0.0, toast: None, entered: false }
    }

    /// The message on screen now (tests).
    pub fn toast_text(&self) -> Option<&str> {
        self.toast.as_ref().map(|(m, _)| m.as_str())
    }

    /// [`gate`], with the toast kept on this screen.
    fn gate(&mut self, then: After, ctx: &mut Ctx) -> Option<Transition> {
        match gate(then, Return::Home, ctx) {
            Gate::Redirect(t) => Some(t),
            Gate::Toast(m) => {
                self.toast = Some((m.into(), 3.2));
                Some(Transition::None)
            }
            Gate::Ready => None,
        }
    }

    /// What a button does. Kept free of egui so tests can drive it.
    pub fn act(&mut self, a: HomeAction, ctx: &mut Ctx) -> Transition {
        match a {
            HomeAction::PlaySolo => Transition::To(Box::new(SoloScreen::new())),
            HomeAction::PlayFriends => Transition::To(Box::new(FriendsScreen::new())),
            HomeAction::Practice => Transition::To(Box::new(PracticeSetupScreen::new())),
            HomeAction::Host => self.gate(After::Host, ctx).unwrap_or_else(|| LobbyScreen::host(ctx)),
            HomeAction::Join => self.gate(After::Join, ctx).unwrap_or_else(|| Transition::To(Box::new(JoinScreen::new()))),
            HomeAction::Nearby => Transition::To(Box::new(NearbyScreen::new())),
            HomeAction::HowToPlay => Transition::To(Box::new(AcademyScreen::from_home())),
            HomeAction::MoreGames => Transition::To(Box::new(MoreGamesScreen::new(GamesReturn::Home))),
            HomeAction::Settings => Transition::To(Box::new(SettingsScreen::new())),
            HomeAction::Profile => {
                if ctx.online.signed_in() {
                    Transition::To(Box::new(SettingsScreen::new()))
                } else {
                    Transition::To(Box::new(SignInScreen::welcome(After::Home)))
                }
            }
            HomeAction::Update => {
                // Android's installer opens after the download ("Install unknown apps" first, if it is off).
                if let Err(notice) = ctx.online.updates.install(&mut *ctx.online.platform) {
                    self.toast = Some((notice, 3.2));
                }
                Transition::None
            }
            HomeAction::AcceptInvite => {
                let Some(inv) = ctx.online.invites().first().cloned() else { return Transition::None };
                let link = InviteLink { code: inv.payload.code.clone() };
                if let Some(t) = self.gate(After::Invite(link), ctx) {
                    return t;
                }
                ctx.online.dismiss_invite(&inv.id);
                JoinScreen::from_invite(ctx, &inv)
            }
            HomeAction::DismissInvite => {
                if let Some(id) = ctx.online.invites().first().map(|i| i.id.clone()) {
                    ctx.online.dismiss_invite(&id);
                }
                Transition::None
            }
        }
    }

    /// First frame. A first launch (`onboarded` is the only memory of it, set
    /// and saved here, before the card) → the How to play card, once.
    fn on_enter(&mut self, ctx: &mut Ctx) -> Transition {
        ctx.online.refresh_contacts_if_stale();
        if !ctx.profile.onboarded && !ctx.opts.screenshot.is_some() {
            ctx.profile.onboarded = true;
            ctx.profile.save(ctx.data_dir);
            return Transition::To(Box::new(AcademyScreen::offer()));
        }
        Transition::None
    }

    fn layout(ctx: &Ctx) -> Layout {
        let vp = &ctx.viewport;
        let w = vp.screen.x;
        let h = vp.screen.y;
        let top = vp.insets.top;
        let bw = (w - 64.0).min(360.0);
        // Centre the whole block (title .. Settings ≈ 440 pt) in the free height.
        let has_update = ctx.online.updates.pill().is_some();
        let block = 440.0 + HOWTO_ROOM + if has_update { UPDATE_ROOM } else { 0.0 } - if h < 700.0 && has_update { 20.0 } else { 0.0 };
        let title_y = top + 70.0 + ((h - top - 70.0 - block - 40.0) * 0.45).max(0.0);
        let band_y = title_y + 112.0;
        let mut y = band_y + 58.0;
        let mut buttons = Vec::new();
        // A short phone (640 dp) with the update pill showing: slimmer main buttons keep the pill clear of the version label.
        let bh = if h < 700.0 && has_update { 72.0 } else { 82.0 };
        for (a, _, _) in MAIN.iter() {
            buttons.push((*a, rect_cs(Vec2::new(w * 0.5, y + bh * 0.5), Vec2::new(bw, bh))));
            y += bh + 16.0;
        }
        let row_y = y + 10.0 + 23.0;
        buttons.push((HomeAction::Settings, rect_cs(Vec2::new(w * 0.5, row_y), Vec2::new(bw, 46.0))));
        let howto_y = row_y + 23.0 + 10.0 + HOWTO_H * 0.5;
        // Two small links share the row, so the Home block does not grow.
        let half = (bw - 10.0) * 0.5;
        buttons.push((HomeAction::HowToPlay, rect_cs(Vec2::new(w * 0.5 - (half + 10.0) * 0.5, howto_y), Vec2::new(half, HOWTO_H))));
        buttons.push((HomeAction::MoreGames, rect_cs(Vec2::new(w * 0.5 + (half + 10.0) * 0.5, howto_y), Vec2::new(half, HOWTO_H))));
        let (label, verified) = match ctx.online.display_name() {
            Some(n) => (n, ctx.online.ready_for_online()),
            None => ("Sign in".to_string(), false),
        };
        let update = has_update.then(|| rect_cs(Vec2::new(w * 0.5, howto_y + HOWTO_H * 0.5 + 10.0 + UPDATE_H * 0.5), Vec2::new(bw.min(280.0), UPDATE_H)));
        let chip_w = (48.0 + 8.4 * label.chars().count() as f32 + if verified { 18.0 } else { 0.0 }).clamp(112.0, 200.0);
        let chip = rect_cs(Vec2::new(w - 16.0 - chip_w * 0.5, top + 22.0), Vec2::new(chip_w, 34.0));
        Layout { title_y, band_y, buttons, chip, update }
    }
}

/// Follow an invite link: straight into joining, or through sign-in first.
pub fn open_link(ctx: &mut Ctx, link: InviteLink) -> Transition {
    match ctx.online.prepare_online() {
        OnlinePrep::SignedOut => Transition::To(Box::new(SignInScreen::welcome(After::Invite(link)))),
        // Signed in, but the device needs a new attestation: ask, and carry on to the invite once confirmed.
        OnlinePrep::NeedsConfirm => Transition::To(Box::new(SignInScreen::confirming(After::Invite(link)))),
        OnlinePrep::NeedsPermission => Transition::To(Box::new(PlayOnlineScreen::new(Return::Home))),
        OnlinePrep::Ready => JoinScreen::from_link(ctx, &link),
    }
}

/// Follow a Keep invite: straight into joining, or through sign-in first.
pub fn open_keep(ctx: &mut Ctx, invite: crate::keeps::KeepInvite) -> Transition {
    match ctx.online.prepare_online() {
        OnlinePrep::SignedOut => Transition::To(Box::new(SignInScreen::welcome(After::Keep(invite)))),
        OnlinePrep::NeedsConfirm => Transition::To(Box::new(SignInScreen::confirming(After::Keep(invite)))),
        OnlinePrep::NeedsPermission => Transition::To(Box::new(PlayOnlineScreen::new(Return::Home))),
        OnlinePrep::Ready => JoinScreen::from_keep(ctx, &invite, false),
    }
}

impl Screen for HomeScreen {
    /// Home is the root: Back leaves the app.
    fn back(&mut self, _ctx: &mut Ctx) -> Transition {
        Transition::Quit
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::Home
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
        if !self.entered {
            self.entered = true;
            return self.on_enter(ctx);
        }
        Transition::None
    }

    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let l = Self::layout(ctx);
        let w = ctx.viewport.screen.x;
        let me = ctx.profile.style.mid_rgba();
        // Title halo.
        canvas.glow(Vec2::new(w * 0.5, l.title_y + 28.0), 170.0, Rgba::hex(0x7c3aed).intensity(0.16));
        canvas.glow(Vec2::new(w * 0.32, l.title_y + 60.0), 110.0, Rgba::hex(0x22d3ee).intensity(0.07));
        // A band with a ball bouncing on it under the wordmark.
        let (x0, x1) = (w * 0.2, w * 0.8);
        let period = 1.6;
        let ph = (self.t % period) / period;
        let ball_h = 4.0 * ph * (1.0 - ph);
        let dip = (1.0 - (ph.min(1.0 - ph) * 14.0).min(1.0)) * 7.0;
        let n = 32;
        let pts: Vec<Vec2> = (0..=n)
            .map(|i| {
                let s = i as f32 / n as f32;
                Vec2::new(x0 + (x1 - x0) * s, l.band_y + dip * (std::f32::consts::PI * s).sin())
            })
            .collect();
        canvas.glow_polyline(&pts, 12.0, me.intensity(0.3));
        canvas.polyline(&pts, 1.8, me.whiten(0.5).intensity(2.6), 1.0);
        for e in [pts[0], pts[n]] {
            canvas.glow(e, 18.0, me.intensity(0.5));
            canvas.ring(e, 6.0, 2.2, me.whiten(0.3).intensity(1.8), 1.0);
        }
        let ball = Vec2::new(w * 0.5, l.band_y - 8.0 - ball_h * 46.0);
        canvas.glow(ball, 26.0, Rgba::rgb(0.9, 0.9, 1.0).intensity(0.5));
        canvas.circle_add(ball, 7.0, Rgba::WHITE.intensity(3.0));
        // Button glows.
        for (a, r) in &l.buttons {
            let (c, k) = match a {
                HomeAction::PlaySolo => (Rgba::hex(0x22d3ee), 1.0),
                HomeAction::PlayFriends => (Rgba::hex(0xf472b6), 0.8),
                _ => (Rgba::hex(0x6d7cff), 0.12),
            };
            widgets::button_glow(canvas, *r, c, k);
        }
        if let Some(u) = l.update {
            widgets::button_glow(canvas, u, Rgba::hex(0x22d3ee), 0.55);
        }
        // Invite banner glow.
        if !ctx.online.invites().is_empty() {
            let pulse = 0.8 + 0.2 * (self.t * 2.4).sin();
            canvas.soft_rect(Vec2::new(w * 0.5, ctx.viewport.screen.y - 104.0), Vec2::new((w - 32.0).min(400.0) * 0.5, 31.0), 16.0, 20.0, Rgba::hex(0x22d3ee).intensity(0.22 * pulse), 1.0);
        }
        // Profile chip.
        canvas.round_rect(l.chip.center(), l.chip.size() * 0.5, 17.0, Rgba([0.012, 0.015, 0.04, 0.9]));
        canvas.round_rect_line(l.chip.center(), l.chip.size() * 0.5, 17.0, 1.0, me.intensity(0.45), 1.0);
        let cc = Vec2::new(l.chip.min.x + 18.0, l.chip.center().y);
        canvas.glow(cc, 14.0, me.intensity(0.6));
        canvas.circle_add(cc, 6.0, me.whiten(0.3).intensity(1.8));
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let l = Self::layout(ctx);
        let w = ctx.viewport.screen.x;
        let mut out = Transition::None;
        let p = egui.layer_painter(egui::LayerId::background());
        widgets::spaced_text(&p, Pos2::new(w * 0.5, l.title_y), "TWANG", theme::title(54.0), theme::TEXT, 4.0);
        widgets::spaced_text(&p, Pos2::new(w * 0.5, l.title_y + 56.0), "THANG", theme::title(54.0), theme::TEXT, 4.0);
        p.text(Pos2::new(w * 0.5, l.band_y + 26.0), Align2::CENTER_CENTER, "Space pong-pinball for 2–8 phones", theme::ui_medium(14.0), theme::TEXT_DIM);
        // Profile chip: the persona, or a sign-in prompt.
        let (chip_text, verified) = match ctx.online.display_name() {
            Some(n) => (n, ctx.online.ready_for_online()),
            None => ("Sign in".to_string(), false),
        };
        let max_w = l.chip.width() - 44.0 - if verified { 18.0 } else { 0.0 };
        let chip_text = fit_text(&p, &chip_text, theme::ui_bold(14.0), max_w);
        let tr = p.text(Pos2::new(l.chip.min.x + 32.0, l.chip.center().y), Align2::LEFT_CENTER, &chip_text, theme::ui_bold(14.0), if ctx.online.signed_in() { theme::TEXT } else { theme::ACCENT });
        if verified {
            widgets::verified_mark(&p, Pos2::new(tr.max.x + 10.0, l.chip.center().y), 6.5);
        }
        // Signed in but not confirmed (the stored attestation is missing or has run out).
        let hint = match &ctx.online.notice {
            Some(n) => Some(n.as_str()),
            None if ctx.online.signed_in() && !ctx.online.ready_for_online() => Some(if ctx.online.can_verify() { CONFIRM_TO_PLAY } else { ASK_TO_PLAY }),
            None => None,
        };
        if let Some(n) = hint {
            p.text(Pos2::new(w * 0.5, ctx.viewport.screen.y - 38.0), Align2::CENTER_CENTER, n, theme::body(12.0), theme::GOLD);
        }
        let version = format!("Alpha · {}", crate::util::version_label());
        p.text(Pos2::new(w * 0.5, ctx.viewport.screen.y - 18.0), Align2::CENTER_CENTER, version, theme::body(12.0), theme::TEXT_DIM);

        let invite = ctx.online.invites().first().map(crate::ui::who::sender);
        let invite_sub = ctx
            .online
            .invites()
            .first()
            .map(|i| {
                let code = decented_net::room::display_code(&i.payload.code);
                if i.from_contact() { code } else { format!("{code} · not a contact") }
            })
            .unwrap_or_default();
        let pill = ctx.online.updates.pill();
        let pill_live = ctx.online.updates.pill_live();
        let mut act = None;
        widgets::screen_area(egui, "home", |ui| {
            for (a, r) in &l.buttons {
                let (label, sub, style) = match a {
                    HomeAction::PlaySolo => ("Play Solo", MAIN[0].2, ButtonStyle::Primary(theme::ACCENT)),
                    HomeAction::PlayFriends => ("Play Friends", MAIN[1].2, ButtonStyle::Primary(color::player_egui(1))),
                    HomeAction::Settings => ("Settings", None, ButtonStyle::Ghost),
                    HomeAction::HowToPlay => ("How to play", None, ButtonStyle::Ghost),
                    HomeAction::MoreGames => ("More games", None, ButtonStyle::Ghost),
                    _ => continue,
                };
                if widgets::neon_button(ui, r.to_egui(), &format!("{a:?}"), label, sub, style, true).clicked() {
                    act = Some(*a);
                }
            }
            if let (Some(u), Some(label)) = (l.update, &pill) {
                if widgets::neon_button(ui, u.to_egui(), "update", label, None, ButtonStyle::Secondary(theme::ACCENT), pill_live).clicked() {
                    act = Some(HomeAction::Update);
                }
            }
            if ui.interact(l.chip.to_egui(), ui.id().with("chip"), egui::Sense::click()).clicked() {
                act = Some(HomeAction::Profile);
            }
            if let Some(name) = &invite {
                let r = egui::Rect::from_center_size(Pos2::new(w * 0.5, ctx.viewport.screen.y - 104.0), egui::vec2((w - 32.0).min(400.0), 62.0));
                match widgets::invite_banner(ui, r, name, &invite_sub) {
                    Some(true) => act = Some(HomeAction::AcceptInvite),
                    Some(false) => act = Some(HomeAction::DismissInvite),
                    None => {}
                }
            }
        });
        if let Some(a) = act {
            ctx.audio.play(Sfx::UiTick);
            out = self.act(a, ctx);
        }
        if let Some((msg, left)) = &self.toast {
            let vp = &ctx.viewport;
            // Above the bottom of the screen; above the invite banner when one shows.
            let bar_top = if invite.is_some() { widgets::default_bar_top(vp).min(vp.screen.y - 104.0 - 31.0) } else { widgets::default_bar_top(vp) };
            widgets::toast_above(egui, vp, bar_top, msg, *left);
        }
        out
    }
}

pub use crate::ui::widgets::fit_text;
