//! Sign in with My Signet. Only online play needs it, so this screen opens by
//! choice (Home's chip, Settings) or on the way to an online game, never at
//! launch.
//!
//! Welcome → "Sign in with My Signet" (the `?auth=1` request: no QR, the link
//! opens My Signet on this phone; desktop: the web My Signet in the browser)
//! → live status ("Approve in My Signet, then come back" → "one more tap to
//! confirm this device") → "Signed in as <name>" with the colour picker. The
//! name is the persona's own handle when the person shares it in My Signet.
//! A persona My Signet gave no bunker for is signed in with a plain note that
//! says to ask My Signet from the Play online screen.
//!
//! "Sign in another way" is the old `nostrconnect` pairing: its QR (scan with
//! My Signet on a phone) and "Open My Signet" (the App Link).
//!
//! Integration notes honoured: the App Link opens only after
//! `AwaitingApproval`; My Signet won't follow the `twangthang://` callback,
//! so the screen tells the player to come back and updates live; Deny sends
//! no reply, so there is Cancel and a clear timeout message; each signature
//! may prompt, so the "Allow always" hint shows while signing.

use super::home::HomeScreen;
use super::join::JoinScreen;
use super::lobby::LobbyScreen;
use super::nearby::NearbyScreen;
use super::settings::SettingsScreen;
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::online::invite_link::InviteLink;
use crate::platform::Rect;
use crate::render::color::{self, Rgba, Style, StyleColors};
use crate::ui::colour_picker::{ColourPicker, Outcome};
use crate::render::Canvas;
use crate::ui::widgets::{self, rect_cs, ButtonStyle};
use crate::ui::theme;
use decented_signet::{SignIn, SignInEvent};
use egui::{Align2, Color32, Pos2};
use twang_core::Vec2;

/// Where to go once signed in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum After {
    Home,
    Host,
    PlayFriends(Vec<nostr::PublicKey>),
    Join,
    Settings,
    Invite(InviteLink),
    /// Join a Keep by invite (a link, a paste, or a row in My Keeps).
    Keep(crate::keeps::KeepInvite),
    /// Use a friend link: its confirm screen.
    FriendLink(decented_signet::FriendLink),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stage {
    Welcome,
    /// Sign-in running: `status` is what the player reads.
    Waiting { status: Status },
    /// Signed in. `warning` when the device attestation failed.
    Done { warning: Option<String> },
    /// Signed in with Signet, but My Signet gave no bunker: no attestation, no
    /// verified tick, and trying again cannot help.
    DoneNoTick,
    Failed { reason: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Preparing,
    /// Waiting for Approve in My Signet.
    Approve,
    /// Paired; My Signet is asked to sign this device's attestation.
    Signing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignInAction {
    /// Sign in with My Signet (the main button).
    Begin,
    /// "Sign in another way": the `nostrconnect` QR / App Link.
    BeginOther,
    OpenMySignet,
    Cancel,
    /// "Not now", and Back.
    Skip,
    /// "Play nearby without signing in" (from Host or Join).
    PlayNearby,
    Color(u8),
    /// The Custom pill: open the colour picker.
    OpenPicker,
    /// Keep a style from the picker.
    SetStyle(Style),
    Continue,
    Retry,
    /// "Not you? Sign out": the answer came from a persona that isn't the
    /// player's (anyone who sees the request link can answer it).
    SignOut,
}

pub struct SignInScreen {
    pub stage: Stage,
    pub then: After,
    si: Option<SignIn>,
    /// The running (or last) attempt is the `nostrconnect` pairing.
    other_way: bool,
    t: f32,
    stage_t: f32,
    opened: bool,
    connected: bool,
    /// The last foreground count seen ([`crate::online::Online::resume_gen`]).
    resume_seen: Option<u64>,
    toast: Option<(String, f32)>,
    /// Seconds left in which a second tap on "Not you? Sign out" confirms it.
    sign_out_armed: f32,
    /// The colour picker (the Custom pill), while it is open.
    picker: Option<ColourPicker>,
    /// How far the welcome text and its emblem move up to stay clear of the
    /// buttons on a short phone, as last measured.
    raise: f32,
}

impl SignInScreen {
    /// Show the outcome of a sign-out once it is known (it can arrive a frame or
    /// two after the tap), as Settings does.
    fn show_sign_out_outcome(&mut self, ctx: &mut Ctx) {
        let Some(out) = ctx.online.take_sign_out_outcome() else { return };
        self.toast = Some(if out.signed_out { (sign_out_text(out.friend_links_dropped), 3.6) } else { ("You're not signed in.".into(), 3.0) });
    }

    /// Whether the colour picker is open (tests).
    pub fn picker_open(&self) -> bool {
        self.picker.is_some()
    }

    /// The open colour picker (tests).
    pub fn picker_mut(&mut self) -> Option<&mut ColourPicker> {
        self.picker.as_mut()
    }

    /// "Sign in" from Home or Settings, or on the way to online play.
    pub fn welcome(then: After) -> SignInScreen {
        SignInScreen { stage: Stage::Welcome, then, si: None, other_way: false, t: 0.0, stage_t: 0.0, opened: false, connected: false, resume_seen: None, toast: None, sign_out_armed: 0.0, picker: None, raise: 0.0 }
    }

    /// Signed in, but this device needs a new attestation: My Signet has been
    /// asked (one tap), and the screen waits for it before going on to `then`.
    pub fn confirming(then: After) -> SignInScreen {
        let mut s = Self::welcome(then);
        s.stage = Stage::Waiting { status: Status::Signing };
        s
    }

    pub fn stage(&self) -> &Stage {
        &self.stage
    }

    /// The `nostrconnect://` URI of a "sign in another way" attempt (the QR).
    pub fn nostrconnect_uri(&self) -> Option<&str> {
        self.si.as_ref().filter(|s| s.has_qr()).map(|s| s.nostrconnect_uri())
    }

    /// The My Signet link this attempt opens (either kind).
    pub fn link(&self) -> Option<&str> {
        self.si.as_ref().map(|s| s.app_link())
    }

    fn set_stage(&mut self, s: Stage) {
        self.stage = s;
        self.stage_t = 0.0;
    }

    /// Stop a sign-in that hasn't connected yet. Once connected, the
    /// attestation is left to finish in the background.
    fn cancel_sign_in(&mut self, ctx: &Ctx) {
        if let Some(si) = self.si.take() {
            if !self.connected {
                si.cancel();
            }
        }
        ctx.online.close_if_signed_out();
    }

    /// What the way out without signing in says and does. Someone about to
    /// host or join can still play the people around them.
    pub fn skip(&self) -> (&'static str, SignInAction) {
        match self.then {
            After::Host | After::Join => ("Play nearby without signing in", SignInAction::PlayNearby),
            _ => ("Not now", SignInAction::Skip),
        }
    }

    /// Where `then` leads.
    pub fn next(then: &After, ctx: &mut Ctx) -> Transition {
        match then {
            After::Home => Transition::To(Box::new(HomeScreen::new())),
            After::Host => LobbyScreen::host(ctx),
            After::PlayFriends(selected) => super::friends_list::FriendsListScreen::with_selected(selected.clone()).play_selected(ctx),
            After::Join => Transition::To(Box::new(JoinScreen::new())),
            After::Settings => Transition::To(Box::new(SettingsScreen::new())),
            After::Invite(link) => JoinScreen::from_link(ctx, link),
            After::Keep(invite) => JoinScreen::from_keep(ctx, invite, false),
            After::FriendLink(link) => super::friend_link::open(ctx, link.clone()),
        }
    }

    pub fn act(&mut self, a: SignInAction, ctx: &mut Ctx) -> Transition {
        match a {
            SignInAction::Begin | SignInAction::BeginOther | SignInAction::Retry => {
                if a == SignInAction::Retry && matches!(self.stage, Stage::Done { .. }) {
                    ctx.online.retry_attestation();
                    self.set_stage(Stage::Waiting { status: Status::Signing });
                    return Transition::None;
                }
                self.cancel_sign_in(ctx);
                self.opened = false;
                self.connected = false;
                // "Try again" repeats whichever way was last chosen.
                match a {
                    SignInAction::Begin => self.other_way = false,
                    SignInAction::BeginOther => self.other_way = true,
                    _ => {}
                }
                self.si = Some(if self.other_way { ctx.online.sign_in() } else { ctx.online.sign_in_with_signet() });
                self.set_stage(Stage::Waiting { status: Status::Preparing });
                Transition::None
            }
            SignInAction::OpenMySignet => {
                let Some(si) = &self.si else { return Transition::None };
                if !matches!(self.stage, Stage::Waiting { status: Status::Approve }) {
                    return Transition::None;
                }
                let link = si.app_link().to_string();
                match ctx.online.platform.open_url(&link) {
                    Ok(()) => {
                        self.opened = true;
                        self.toast = Some(("Approve in My Signet, then come back here.".into(), 3.0));
                    }
                    Err(e) => self.toast = Some((e, 3.0)),
                }
                Transition::None
            }
            SignInAction::Cancel => {
                self.cancel_sign_in(ctx);
                self.set_stage(Stage::Welcome);
                Transition::None
            }
            SignInAction::Skip => {
                self.cancel_sign_in(ctx);
                Transition::To(Box::new(HomeScreen::new()))
            }
            SignInAction::PlayNearby => {
                self.cancel_sign_in(ctx);
                Transition::To(Box::new(NearbyScreen::new()))
            }
            SignInAction::Color(c) => {
                ctx.profile.set_style(Style::palette(c % 8));
                ctx.profile.save(ctx.data_dir);
                Transition::None
            }
            SignInAction::OpenPicker => {
                self.picker = Some(ColourPicker::new(ctx.profile.style));
                Transition::None
            }
            SignInAction::SetStyle(st) => {
                ctx.profile.set_style(st);
                ctx.profile.remember_style(st);
                ctx.profile.save(ctx.data_dir);
                self.picker = None;
                Transition::None
            }
            SignInAction::SignOut => {
                // Signing out rotates the runtime key and ends every friend link, so
                // the first tap only arms it, as in Settings.
                if self.sign_out_armed <= 0.0 {
                    self.sign_out_armed = 3.0;
                    self.toast = Some(("Tap Sign out again to confirm.".into(), 3.0));
                    return Transition::None;
                }
                self.sign_out_armed = 0.0;
                self.cancel_sign_in(ctx);
                ctx.online.sign_out();
                self.opened = false;
                self.connected = false;
                self.set_stage(Stage::Welcome);
                self.toast = Some(("Signed out.".into(), 2.4));
                self.show_sign_out_outcome(ctx);
                Transition::None
            }
            SignInAction::Continue => {
                if ctx.online.ready_for_online() {
                    Self::next(&self.then, ctx)
                } else {
                    Transition::To(Box::new(HomeScreen::new()))
                }
            }
        }
    }

    fn poll(&mut self, ctx: &mut Ctx) {
        // A device re-confirm (Retry on Done) runs as an online-services task.
        if self.si.is_none() {
            if matches!(self.stage, Stage::Waiting { status: Status::Signing }) && !ctx.online.attesting() {
                let warning = (!ctx.online.ready_for_online()).then(|| "Couldn't confirm this device yet.".to_string());
                self.set_stage(Stage::Done { warning });
            }
            return;
        }
        let mut evs = Vec::new();
        if let Some(si) = &self.si {
            while let Some(ev) = si.poll() {
                evs.push(ev);
            }
        }
        for ev in evs {
            log::info!("sign-in: {}", event_kind(&ev));
            match ev {
                SignInEvent::AwaitingApproval => {
                    self.set_stage(Stage::Waiting { status: Status::Approve });
                    if let Some(si) = &self.si {
                        ctx.online.awaiting_approval(si);
                        // One device: hand straight over to My Signet (the
                        // player comes back by hand afterwards).
                        if crate::platform::TOUCH_PLATFORM && !self.opened {
                            let link = si.app_link().to_string();
                            self.opened = ctx.online.platform.open_url(&link).is_ok();
                        }
                    }
                }
                SignInEvent::Connected { .. } | SignInEvent::AwaitingSignature => {
                    self.connected = true;
                    ctx.online.signed_in_now();
                    self.set_stage(Stage::Waiting { status: Status::Signing });
                }
                SignInEvent::Attested { .. } => {
                    ctx.audio.play(Sfx::Beat { go: true });
                    self.si = None;
                    ctx.online.signed_in_now();
                    self.set_stage(Stage::Done { warning: None });
                }
                SignInEvent::NoBunker { .. } => {
                    self.connected = true;
                    self.si = None;
                    ctx.online.signed_in_now();
                    self.set_stage(Stage::DoneNoTick);
                }
                SignInEvent::AttestationFailed { reason } => {
                    log::warn!("attestation failed: {reason}");
                    self.si = None;
                    self.set_stage(Stage::Done { warning: Some(crate::online::friendly_error(&friendly(&reason))) });
                }
                SignInEvent::Failed { reason } => {
                    // The runtime key had been used before: a new one, once.
                    if let Some(again) = ctx.online.retry_sign_in_after_key_used(&reason) {
                        self.si = Some(again);
                        self.opened = false;
                        self.connected = false;
                        self.set_stage(Stage::Waiting { status: Status::Preparing });
                        break;
                    }
                    self.si = None;
                    ctx.online.close_if_signed_out();
                    self.set_stage(Stage::Failed { reason: crate::online::friendly_error(&friendly(&reason)) });
                }
            }
        }
    }
}

/// A small underlined link with a roomy touch target; true when tapped.
pub(super) fn text_link(ui: &mut egui::Ui, center: Pos2, label: &str) -> bool {
    let g = ui.painter().layout_no_wrap(label.to_string(), theme::ui_medium(13.0), theme::ACCENT);
    let text = egui::Rect::from_center_size(center, g.size());
    let hit = egui::Rect::from_center_size(center, egui::vec2(g.size().x + 32.0, 34.0));
    let resp = ui.interact(hit, ui.id().with(("text-link", label)), egui::Sense::click());
    ui.painter().galley(text.min, g, theme::ACCENT);
    ui.painter().line_segment([text.left_bottom(), text.right_bottom()], egui::Stroke::new(1.0_f32, theme::ACCENT));
    resp.clicked()
}

/// The "SIGNED IN" line's second row: the persona's name, cleaned.
fn signed_in_as(name: &str) -> String {
    format!("as {}", twang_session::proto::clean_name(name))
}

/// What a sign-out managed, as Settings words it: the friend links it ended.
fn sign_out_text(friend_links_dropped: usize) -> String {
    match friend_links_dropped {
        0 => "Signed out.".into(),
        1 => "Signed out. Your friend link no longer works.".into(),
        n => format!("Signed out. Your {n} friend links no longer work."),
    }
}

fn warning_shown(s: &Stage) -> bool {
    matches!(s, Stage::Done { warning: Some(_) } | Stage::DoneNoTick)
}

/// What to write in the log for an event: the kind only. The events carry the
/// persona and runtime keys, and failure reasons that can name a relay.
fn event_kind(ev: &SignInEvent) -> &'static str {
    match ev {
        SignInEvent::AwaitingApproval => "awaiting approval",
        SignInEvent::Connected { .. } => "connected",
        SignInEvent::AwaitingSignature => "awaiting signature",
        SignInEvent::Attested { .. } => "attested",
        SignInEvent::AttestationFailed { .. } => "attestation failed",
        SignInEvent::NoBunker { .. } => "no bunker",
        SignInEvent::Failed { .. } => "failed",
    }
}

fn friendly(reason: &str) -> String {
    // Already written for the player, and it names the relay: show as is, one
    // relay to a line.
    if reason.starts_with(decented_signet::signin::ALL_RELAYS_FAILED) {
        return reason.replace(" \u{b7} ", "\n");
    }
    if reason.contains("closed the sign-in request") {
        return reason.to_string();
    }
    if reason.contains("didn't answer") || reason.to_lowercase().contains("timeout") {
        // Keep which relay it was listening on: it is the first thing to look at.
        let base = "No answer from My Signet. If you pressed Deny or closed it, start again.";
        match reason.find("It was listening on") {
            Some(i) => format!("{base}\n{}", &reason[i..]),
            None => base.into(),
        }
    } else if reason.contains("said no") {
        "My Signet said no. You can try again any time.".into()
    } else if reason.contains("install's key") || reason.contains("install key") {
        "Couldn't start the sign-in on this phone. Try again.".into()
    } else if reason.contains("relays") {
        "Couldn't reach the relays. Check your connection and try again.".into()
    } else {
        reason.to_string()
    }
}

/// The line under the lead: what needs no sign-in.
pub const WITHOUT_SIGN_IN: &str = "Practice and nearby games work without signing in.";

struct Layout {
    title_y: f32,
    emblem: Vec2,
    primary: Rect,
    secondary: Rect,
    /// Welcome only: the three buttons (main, other way, skip).
    welcome: [Rect; 3],
    qr: Rect,
    status: Rect,
    swatches: [Rect; 8],
}

impl SignInScreen {
    /// The persona emblem: an orb ringed by an orbiting band.
    fn draw_emblem(&self, canvas: &mut Canvas, c: Vec2, me: Rgba) {
        let pulse = 1.0 + 0.05 * (self.t * 2.0).sin();
        canvas.glow(c, 130.0 * pulse, Rgba::hex(0x7c3aed).intensity(0.16));
        canvas.glow(c, 60.0, me.intensity(0.35));
        canvas.circle_add(c, 26.0, me.whiten(0.3).intensity(1.4));
        let n = 40;
        let pts: Vec<Vec2> = (0..=n)
            .map(|i| {
                let a = i as f32 / n as f32 * std::f32::consts::TAU;
                c + Vec2::new(a.cos() * 64.0, a.sin() * 22.0)
            })
            .collect();
        canvas.glow_polyline(&pts, 8.0, Rgba::hex(0x22d3ee).intensity(0.22));
        canvas.polyline(&pts, 1.2, Rgba::hex(0x22d3ee).whiten(0.3).intensity(1.6), 1.0);
        let a = self.t * 1.4;
        let sat = c + Vec2::new(a.cos() * 64.0, a.sin() * 22.0);
        canvas.glow(sat, 16.0, Rgba::WHITE.intensity(0.5));
        canvas.circle_add(sat, 4.0, Rgba::WHITE.intensity(2.6));
    }

    fn layout(&self, ctx: &Ctx) -> Layout {
        let vp = &ctx.viewport;
        let w = vp.screen.x;
        let h = vp.screen.y;
        let top = vp.insets.top;
        let bw = (w - 56.0).min(360.0);
        let title_y = top + 92.0;
        let emblem = Vec2::new(w * 0.5, top + 230.0);
        let primary = rect_cs(Vec2::new(w * 0.5, h - 150.0), Vec2::new(bw, 62.0));
        let secondary = rect_cs(Vec2::new(w * 0.5, h - 80.0), Vec2::new(bw, 48.0));
        let welcome = [
            rect_cs(Vec2::new(w * 0.5, h - 196.0), Vec2::new(bw, 62.0)),
            rect_cs(Vec2::new(w * 0.5, h - 128.0), Vec2::new(bw, 44.0)),
            rect_cs(Vec2::new(w * 0.5, h - 72.0), Vec2::new(bw, 44.0)),
        ];
        let qs = (w - 150.0).clamp(180.0, 260.0);
        let qr = rect_cs(Vec2::new(w * 0.5, top + 176.0 + qs * 0.5), Vec2::new(qs, qs));
        let status = if self.si.as_ref().is_some_and(|s| !s.has_qr()) {
            // No QR: the card sits under the emblem.
            rect_cs(Vec2::new(w * 0.5, emblem.y + 130.0), Vec2::new(bw, 84.0))
        } else {
            rect_cs(Vec2::new(w * 0.5, qr.max.y + 74.0), Vec2::new(bw, 84.0))
        };
        let sw = 52.0;
        let gap = 16.0;
        let row_w = 4.0 * sw + 3.0 * gap;
        let sy = top + 400.0;
        let swatches = std::array::from_fn(|i| {
            let (r, c) = (i / 4, i % 4);
            rect_cs(Vec2::new(w * 0.5 - row_w * 0.5 + sw * 0.5 + c as f32 * (sw + gap), sy + r as f32 * (sw + gap)), Vec2::splat(sw))
        });
        Layout { title_y, emblem, primary, secondary, welcome, qr, status, swatches }
    }
}

impl Screen for SignInScreen {
    /// The same as the on-screen Back: cancel a pending approval, otherwise
    /// the "Not now" / "Later" way out.
    fn back(&mut self, ctx: &mut Ctx) -> Transition {
        // Back is Cancel while the colour picker is open.
        if self.picker.take().is_some() {
            return Transition::None;
        }
        match self.stage {
            Stage::Waiting { status } if status != Status::Signing => self.act(SignInAction::Cancel, ctx),
            _ => self.act(SignInAction::Skip, ctx),
        }
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::SignIn
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        self.t += ctx.dt;
        self.stage_t += ctx.dt;
        if let Some(pk) = self.picker.as_mut() {
            pk.tick(ctx.dt);
        }
        ctx.thumbs.take_taps();
        if let Some((_, left)) = self.toast.as_mut() {
            *left -= ctx.dt;
            if *left <= 0.0 {
                self.toast = None;
            }
        }
        self.sign_out_armed = (self.sign_out_armed - ctx.dt).max(0.0);
        self.show_sign_out_outcome(ctx);
        // Back in front while waiting for Approve: Android may have cut the
        // relay link while My Signet was in front, so listen again at once.
        let gen = ctx.online.resume_gen;
        if *self.resume_seen.get_or_insert(gen) != gen {
            self.resume_seen = Some(gen);
            if let (Some(si), Stage::Waiting { status: Status::Approve }) = (&self.si, &self.stage) {
                si.reconnect();
            }
        }
        self.poll(ctx);
        Transition::None
    }

    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let l = self.layout(ctx);
        let look = ctx.profile.style;
        let me = look.mid_rgba();
        match &self.stage {
            Stage::Welcome | Stage::Failed { .. } => {
                let raise = if self.stage == Stage::Welcome { self.raise } else { 0.0 };
                let at = l.emblem - Vec2::new(0.0, raise);
                // (No emblem where there is no room for one under the title.)
                if at.y > l.title_y + 60.0 {
                    self.draw_emblem(canvas, at, me);
                }
                let primary = if self.stage == Stage::Welcome { l.welcome[0] } else { l.primary };
                widgets::button_glow(canvas, primary, Rgba::hex(0x22d3ee), 1.0);
            }
            Stage::Waiting { status } if self.si.as_ref().is_some_and(|s| !s.has_qr()) => {
                // Sign in with Signet: no QR, the emblem waits with the player.
                self.draw_emblem(canvas, l.emblem, me);
                if *status == Status::Approve {
                    widgets::button_glow(canvas, l.primary, Rgba::hex(0x22d3ee), 0.8);
                }
            }
            Stage::Waiting { status } => {
                let k = if *status == Status::Approve { 0.35 } else { 0.2 };
                canvas.soft_rect(l.qr.center(), l.qr.size() * 0.5 + Vec2::splat(10.0), 20.0, 26.0, Rgba::hex(0x22d3ee).intensity(k * 0.3), 1.0);
                // Orbiting dot around the QR while waiting.
                let per = 2.0 * (l.qr.width() + l.qr.height()) + 40.0;
                let d = (self.t * 140.0) % per;
                let r = Rect { min: l.qr.min - Vec2::splat(14.0), max: l.qr.max + Vec2::splat(14.0) };
                let (wq, hq) = (r.width(), r.height());
                let p = if d < wq {
                    Vec2::new(r.min.x + d, r.min.y)
                } else if d < wq + hq {
                    Vec2::new(r.max.x, r.min.y + d - wq)
                } else if d < 2.0 * wq + hq {
                    Vec2::new(r.max.x - (d - wq - hq), r.max.y)
                } else {
                    Vec2::new(r.min.x, (r.max.y - (d - 2.0 * wq - hq)).max(r.min.y))
                };
                canvas.glow(p, 18.0, Rgba::hex(0x22d3ee).intensity(0.6));
                canvas.circle_add(p, 3.0, Rgba::WHITE.intensity(2.5));
                if *status == Status::Approve {
                    widgets::button_glow(canvas, l.primary, Rgba::hex(0x22d3ee), 0.8);
                }
            }
            Stage::Done { .. } | Stage::DoneNoTick => {
                let c = l.emblem - Vec2::new(0.0, 40.0);
                let rise = crate::util::ease_out_cubic((self.stage_t / 0.6).min(1.0));
                canvas.glow(c, 140.0 * rise, me.intensity(0.22));
                canvas.glow(c, 54.0, me.intensity(0.6));
                canvas.circle_add(c, 30.0 * rise, me.whiten(0.35).intensity(1.8));
                for k in 0..10 {
                    let a = self.t * 0.8 + k as f32 * 0.628;
                    let rr = 52.0 + 6.0 * (self.t * 2.0 + k as f32).sin();
                    canvas.circle_add(c + Vec2::new(a.cos() * rr, a.sin() * rr), 1.8, me.whiten(0.5).intensity(2.0 * rise));
                }
                for (i, r) in l.swatches.iter().enumerate() {
                    let col = color::player(i as u8);
                    let sel = Style::palette(i as u8) == ctx.profile.style;
                    canvas.glow(r.center(), if sel { 42.0 } else { 26.0 }, col.intensity(if sel { 0.7 } else { 0.25 }));
                    canvas.circle_add(r.center(), 17.0, col.intensity(if sel { 1.6 } else { 0.9 }));
                    if sel {
                        canvas.ring(r.center(), 24.0, 2.2, col.whiten(0.5).intensity(2.2), 1.0);
                    }
                }
                // Your band, in your colour.
                let by = l.swatches[7].max.y + 92.0;
                let (x0, x1) = (ctx.viewport.screen.x * 0.28, ctx.viewport.screen.x * 0.72);
                let n = 28;
                let sag = 9.0 + 3.0 * (self.t * 2.2).sin();
                let pts: Vec<Vec2> = (0..=n)
                    .map(|i| {
                        let s = i as f32 / n as f32;
                        Vec2::new(x0 + (x1 - x0) * s, by + sag * (std::f32::consts::PI * s).sin())
                    })
                    .collect();
                if !warning_shown(&self.stage) {
                    // The band runs from your A colour on the left to your B colour on the right.
                    let along = |m: Vec2| look.at(((m.x - x0) / (x1 - x0)).clamp(0.0, 1.0));
                    canvas.glow_polyline_graded(&pts, 12.0, |m| along(m).intensity(0.3));
                    canvas.polyline_graded(&pts, 1.8, |m| along(m).whiten(0.5).intensity(2.4), 1.0);
                    for e in [pts[0], pts[n]] {
                        let c = along(e);
                        canvas.glow(e, 18.0, c.intensity(0.5));
                        canvas.ring(e, 6.0, 2.2, c.whiten(0.3).intensity(1.8), 1.0);
                    }
                }
                widgets::button_glow(canvas, l.primary, Rgba::hex(0x22d3ee), 1.0);
            }
        }
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let l = self.layout(ctx);
        let vp = ctx.viewport;
        let w = vp.screen.x;
        let p = egui.layer_painter(egui::LayerId::background());
        let gated = self.then != After::Home;
        let mut act = None;
        let wrap = |p: &egui::Painter, y: f32, text: &str, size: f32, col: Color32| widgets::centered_text(p, w * 0.5, y, text, theme::ui_medium(size), col, (w - 72.0).min(360.0));
        match self.stage.clone() {
            Stage::Welcome => {
                let title = if gated { "PLAY ONLINE" } else { "SIGN IN" };
                widgets::spaced_text(&p, Pos2::new(w * 0.5, l.title_y), title, theme::title(32.0), theme::TEXT, 3.0);
                let lead = if gated {
                    "Hosting and joining use your My Signet persona, so friends know it's really you."
                } else {
                    "Sign in with My Signet to play friends online. Your name and contacts come with you. No password, no account."
                };
                let tall = |text: &str, size: f32| p.layout(text.into(), theme::ui_medium(size), theme::TEXT, (w - 72.0).min(360.0)).size().y;
                let total = tall(lead, 16.0) + 18.0 + tall(WITHOUT_SIGN_IN, 13.5);
                self.raise = (l.emblem.y + 110.0 + total + 14.0 - l.welcome[0].min.y).max(0.0);
                let y = l.emblem.y + 110.0 - self.raise;
                let h1 = wrap(&p, y, lead, 16.0, theme::TEXT_DIM);
                wrap(&p, y + h1 + 18.0, WITHOUT_SIGN_IN, 13.5, theme::TEXT_DIM);
                widgets::screen_area(egui, "signin", |ui| {
                    if widgets::back_button(ui, &vp, "‹ Back") {
                        act = Some(SignInAction::Skip);
                    }
                    if widgets::neon_button(ui, l.welcome[0].to_egui(), "begin", "Sign in with My Signet", None, ButtonStyle::Primary(theme::ACCENT), true).clicked() {
                        act = Some(SignInAction::Begin);
                    }
                    if widgets::neon_button(ui, l.welcome[1].to_egui(), "other", "Sign in another way", Some("QR code or link"), ButtonStyle::Secondary(theme::ACCENT), true).clicked() {
                        act = Some(SignInAction::BeginOther);
                    }
                    let (skip, a) = self.skip();
                    if widgets::neon_button(ui, l.welcome[2].to_egui(), "skip", skip, None, ButtonStyle::Secondary(theme::TEXT_DIM), true).clicked() {
                        act = Some(a);
                    }
                });
            }
            Stage::Waiting { status } => {
                widgets::spaced_text(&p, Pos2::new(w * 0.5, vp.insets.top + 92.0), "SIGN IN", theme::title(28.0), theme::TEXT, 3.0);
                let qr_flow = self.si.as_ref().is_none_or(|s| s.has_qr());
                let sub_title = if qr_flow { "Scan with My Signet, or open it below" } else { "My Signet opens to ask you" };
                p.text(Pos2::new(w * 0.5, vp.insets.top + 124.0), Align2::CENTER_CENTER, sub_title, theme::ui_medium(14.0), theme::TEXT_DIM);
                let uri = self.nostrconnect_uri().unwrap_or("").to_string();
                if !qr_flow {
                    // Sign in with Signet: no QR to show.
                } else if status == Status::Preparing || uri.is_empty() {
                    p.rect_filled(l.qr.to_egui(), 12.0, Color32::from_rgba_premultiplied(12, 14, 34, 230));
                    widgets::spinner(&p, l.qr.to_egui().center(), 22.0, self.t, theme::ACCENT);
                } else {
                    widgets::qr(&p, l.qr.to_egui(), &uri);
                    if status == Status::Signing {
                        p.rect_filled(l.qr.to_egui(), 12.0, Color32::from_rgba_premultiplied(5, 6, 15, 225));
                        widgets::verified_mark(&p, l.qr.to_egui().center(), 26.0);
                        p.text(l.qr.to_egui().center() + egui::vec2(0.0, 48.0), Align2::CENTER_CENTER, "Connected", theme::ui_bold(16.0), theme::TEXT);
                    }
                }
                // Live status card.
                let sr = l.status.to_egui();
                widgets::card(&p, sr, theme::PANEL_EDGE);
                let (head, sub) = match status {
                    Status::Preparing => ("Getting ready…", "Reaching the relays"),
                    Status::Approve if !qr_flow => ("Approve in My Signet, then come back", "Pick your persona and tap Approve"),
                    Status::Approve => ("Approve in My Signet, then come back here", "Pick your persona and tap Approve"),
                    Status::Signing => ("One more tap: confirm this device", "Tip: choose “Allow always” so you aren't asked again"),
                };
                widgets::spinner(&p, Pos2::new(sr.min.x + 30.0, sr.center().y), 11.0, self.t, theme::ACCENT);
                let tw = sr.width() - 66.0;
                let g = p.layout(head.to_string(), theme::ui_bold(15.0), theme::TEXT, tw);
                let gh = g.size().y;
                p.galley(Pos2::new(sr.min.x + 54.0, sr.center().y - gh - 1.0), g, theme::TEXT);
                let g2 = p.layout(sub.to_string(), theme::body(12.5), theme::TEXT_DIM, tw);
                p.galley(Pos2::new(sr.min.x + 54.0, sr.center().y + 3.0), g2, theme::TEXT_DIM);
                let open_label = if crate::platform::TOUCH_PLATFORM { "Open My Signet" } else { "Open web My Signet" };
                widgets::screen_area(egui, "signin-wait", |ui| {
                    if status == Status::Signing {
                        if widgets::back_button(ui, &vp, "Later") {
                            act = Some(SignInAction::Skip);
                        }
                    } else if widgets::back_button(ui, &vp, "Cancel") {
                        act = Some(SignInAction::Cancel);
                    }
                    if status != Status::Signing
                        && widgets::neon_button(ui, l.primary.to_egui(), "open", open_label, Some("Same device or desktop browser"), ButtonStyle::Primary(theme::ACCENT), status == Status::Approve).clicked()
                    {
                        act = Some(SignInAction::OpenMySignet);
                    }
                });
            }
            Stage::Done { .. } | Stage::DoneNoTick => {
                let no_tick = self.stage == Stage::DoneNoTick;
                let warning = match &self.stage {
                    Stage::Done { warning } => warning.clone(),
                    _ => Some(crate::online::NO_BUNKER_TEXT.to_string()),
                };
                let name = ctx.online.display_name().unwrap_or_else(|| "you".into());
                widgets::spaced_text(&p, Pos2::new(w * 0.5, vp.insets.top + 70.0), "SIGNED IN", theme::title(30.0), theme::TEXT, 3.0);
                // The name is the persona's own words (whoever answered the request may
                // have typed anything): cleaned like any name in a match, and fitted so
                // the line and its mark stay on screen.
                let nm = super::home::fit_text(&p, &signed_in_as(&name), theme::ui_bold(20.0), w - 78.0);
                let g = p.layout_no_wrap(nm.clone(), theme::ui_bold(20.0), theme::TEXT);
                let nw = g.size().x;
                let ny = l.emblem.y + 60.0;
                p.text(Pos2::new(w * 0.5 - 11.0, ny), Align2::CENTER_CENTER, nm, theme::ui_bold(20.0), ctx.profile.style.text_egui());
                if warning.is_none() {
                    widgets::verified_mark(&p, Pos2::new(w * 0.5 + nw * 0.5 + 2.0, ny), 9.0);
                }
                // Whose persona this is, by key. Anyone who sees the request link
                // can answer it with their own persona, so the key is shown
                // plainly, with a way out.
                if let Some(pk) = ctx.online.persona() {
                    p.text(Pos2::new(w * 0.5, ny + 24.0), Align2::CENTER_CENTER, crate::online::persona::short_npub(&pk), theme::body(13.0), theme::TEXT_DIM);
                }
                widgets::section(&p, Pos2::new(l.swatches[0].min.x, l.swatches[0].min.y - 26.0), "YOUR COLOUR");
                let custom_now = !(0..8u8).any(|i| Style::palette(i) == ctx.profile.style);
                let cn = if custom_now { "Custom" } else { color::PLAYER_COLOR_NAMES[ctx.profile.style.nearest_palette() as usize % 8] };
                // The name sits left of the Custom pill (drawn with the other widgets below).
                let pill = egui::Rect::from_center_size(Pos2::new(l.swatches[3].max.x - 38.0, l.swatches[0].min.y - 26.0), egui::vec2(76.0, 28.0));
                p.text(Pos2::new(pill.min.x - 8.0, pill.center().y), Align2::RIGHT_CENTER, cn, theme::ui_bold(12.5), ctx.profile.style.text_egui());
                if let Some(wn) = &warning {
                    let r = egui::Rect::from_center_size(Pos2::new(w * 0.5, l.swatches[7].max.y + 70.0), egui::vec2((w - 56.0).min(360.0), 64.0));
                    widgets::card(&p, r, theme::GOLD.gamma_multiply(0.7));
                    let note = if no_tick { wn.clone() } else { format!("{wn} Only online play needs it.") };
                    let g = p.layout(note, theme::body(13.0), theme::TEXT, r.width() - if no_tick { 28.0 } else { 130.0 });
                    p.galley(Pos2::new(r.min.x + 14.0, r.center().y - g.size().y * 0.5), g, theme::TEXT);
                }
                let link_at = Pos2::new(w * 0.5, ny + 46.0);
                widgets::screen_area(egui, "signin-done", |ui| {
                    if text_link(ui, link_at, if self.sign_out_armed > 0.0 { "Tap again to sign out" } else { "Not you? Sign out" }) {
                        act = Some(SignInAction::SignOut);
                    }
                    if widgets::neon_button(ui, pill, "custom", "Custom", None, ButtonStyle::Secondary(ctx.profile.style.mid_egui()), true).clicked() {
                        act = Some(SignInAction::OpenPicker);
                    }
                    for (i, r) in l.swatches.iter().enumerate() {
                        let resp = ui.interact(r.to_egui(), ui.id().with(("sw", i)), egui::Sense::click());
                        if resp.clicked() {
                            act = Some(SignInAction::Color(i as u8));
                        }
                    }
                    if warning.is_some() && !no_tick {
                        let r = egui::Rect::from_center_size(Pos2::new(w * 0.5 + (w - 56.0).min(360.0) * 0.5 - 62.0, l.swatches[7].max.y + 70.0), egui::vec2(104.0, 40.0));
                        if widgets::neon_button(ui, r, "retry", "Try again", None, ButtonStyle::Secondary(theme::GOLD), true).clicked() {
                            act = Some(SignInAction::Retry);
                        }
                    }
                    let sub = match &self.then {
                        After::Host | After::PlayFriends(_) => "Next: host a game",
                        After::Join | After::Invite(_) | After::Keep(_) => "Next: join the game",
                        After::FriendLink(_) => "Next: your friend link",
                        _ => "You can change it any time in Settings",
                    };
                    if widgets::neon_button(ui, l.primary.to_egui(), "continue", "Continue", Some(sub), ButtonStyle::Primary(theme::ACCENT), true).clicked() {
                        act = Some(SignInAction::Continue);
                    }
                });
            }
            Stage::Failed { reason } => {
                widgets::spaced_text(&p, Pos2::new(w * 0.5, l.title_y), "NOT SIGNED IN", theme::title(28.0), theme::TEXT, 3.0);
                // The card grows with the text (a relay per line), down to the buttons.
                let width = (w - 56.0).min(360.0);
                let g = p.layout(reason.clone(), theme::ui_medium(15.0), theme::TEXT, width - 32.0);
                let top = l.emblem.y + 84.0;
                let room = (l.primary.min.y - 12.0 - top).max(92.0);
                let r = egui::Rect::from_min_size(Pos2::new((w - width) * 0.5, top), egui::vec2(width, (g.size().y + 32.0).clamp(92.0, room)));
                widgets::card(&p, r, theme::DANGER.gamma_multiply(0.7));
                p.galley(Pos2::new(r.min.x + 16.0, r.center().y - g.size().y * 0.5), g, theme::TEXT);
                widgets::screen_area(egui, "signin-failed", |ui| {
                    if widgets::neon_button(ui, l.primary.to_egui(), "retry", "Try again", None, ButtonStyle::Primary(theme::ACCENT), true).clicked() {
                        act = Some(SignInAction::Retry);
                    }
                    let (skip, a) = self.skip();
                    if widgets::neon_button(ui, l.secondary.to_egui(), "skip", skip, None, ButtonStyle::Secondary(theme::TEXT_DIM), true).clicked() {
                        act = Some(a);
                    }
                });
            }
        }
        if let Some((msg, left)) = &self.toast {
            let bar_top = match self.stage {
                Stage::Welcome => self.layout(ctx).welcome[0].min.y,
                Stage::Failed { .. } => self.layout(ctx).primary.min.y,
                _ => widgets::default_bar_top(&vp),
            };
            widgets::toast_above(egui, &vp, bar_top, msg, *left);
        }
        if let Some(pk) = self.picker.as_mut() {
            match pk.show(egui, &vp) {
                Some(Outcome::Save(st)) => act = Some(SignInAction::SetStyle(st)),
                Some(Outcome::Cancel) => self.picker = None,
                None => {}
            }
        }
        match act {
            Some(a) => {
                ctx.audio.play(Sfx::UiTick);
                self.act(a, ctx)
            }
            None => Transition::None,
        }
    }
}


#[cfg(test)]
mod log_tests {
    use super::*;

    /// "Not you? Sign out" on the signed-in screen needs a second tap, as in Settings.
    #[test]
    fn not_you_sign_out_asks_for_a_second_tap_and_says_what_it_cost() {
        use crate::ui::screens::test_support::Harness;
        let mut h = Harness::new();
        let mut s = SignInScreen::welcome(After::Home);
        s.set_stage(Stage::Done { warning: None });
        let _ = s.act(SignInAction::SignOut, &mut h.ctx(0.0, 0.0));
        assert!(matches!(s.stage(), Stage::Done { .. }), "the first tap only arms it");
        assert!(s.toast.as_ref().is_some_and(|(m, _)| m.contains("again")), "{:?}", s.toast);
        // The arming lapses.
        let _ = s.update(&mut h.ctx(3.5, 0.0));
        let _ = s.act(SignInAction::SignOut, &mut h.ctx(0.0, 0.0));
        assert!(matches!(s.stage(), Stage::Done { .. }), "a late second tap arms again");
        let _ = s.act(SignInAction::SignOut, &mut h.ctx(0.0, 0.0));
        assert_eq!(s.stage(), &Stage::Welcome);
        assert_eq!(sign_out_text(0), "Signed out.");
        assert_eq!(sign_out_text(1), "Signed out. Your friend link no longer works.");
        assert_eq!(sign_out_text(3), "Signed out. Your 3 friend links no longer work.");
    }

    /// A persona's name is cleaned and capped before it is drawn.
    #[test]
    fn the_signed_in_line_cleans_and_caps_the_persona_name() {
        assert_eq!(signed_in_as("Ada"), "as Ada");
        let long = "x".repeat(300);
        assert!(signed_in_as(&long).chars().count() <= 3 + twang_session::proto::MAX_NAME_CHARS);
        assert_eq!(signed_in_as("A\u{202e}d\u{200b}a\nB"), "as AdaB");
    }

    /// The sign-in log line names the kind of event and nothing it carries.
    #[test]
    fn the_sign_in_log_line_names_no_key_and_no_reason() {
        let persona = nostr::Keys::generate().public_key();
        let hex = persona.to_hex();
        for ev in [
            SignInEvent::Connected { persona },
            SignInEvent::NoBunker { persona },
            SignInEvent::Failed { reason: format!("no answer from wss://relay.example/?token=secret {hex}") },
            SignInEvent::AttestationFailed { reason: "wss://relay.example".into() },
        ] {
            let kind = event_kind(&ev);
            assert!(!kind.contains(&hex) && !kind.contains("relay") && !kind.contains("secret"), "{kind}");
        }
    }
}
