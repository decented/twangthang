//! Play online: ask My Signet for online play (`?action=app-permission`).
//!
//! A persona signed in with no bunker (a direct-child persona, or an adult
//! who gave none) has nothing on the phone that can sign the attestation, so
//! the online gate opens this screen instead of a toast. Intro (what the
//! other players will know, said up front) → "Ask My Signet" → Waiting (My
//! Signet opens; for a child the parent answers on their phone, and My
//! Signet must stay open on this one) → Approved / Denied / TimedOut /
//! Failed. Nothing asks without a tap, and nothing waits across launches.
//!
//! Like the sign-in screen, the ask lives in this screen: it keeps listening
//! while My Signet is in front, and the player comes back by hand. The wait
//! shows three short steps with the current one lit. Coming back to the game
//! listens again at once (Android cuts a background game's network) and says
//! "Checking for the answer" until the relay is up.
//!
//! "Open My Signet" reopens the link while it is young. My Signet drops a
//! link whose time is over 300 s old, so past 240 s a tap on it starts a new
//! ask (a fresh link, which supersedes the old one) and opens that; the
//! 10-minute wait keeps one clock from the first tap.

use super::friends::FriendsScreen;
use super::home::HomeScreen;
use super::nearby::NearbyScreen;
use super::settings::SettingsScreen;
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::platform::Rect;
use crate::render::color::{Rgba, StyleColors};
use crate::render::Canvas;
use crate::ui::theme;
use crate::ui::widgets::{self, rect_cs, ButtonStyle};
use decented_signet::{PermissionAsk, PermissionEvent};
use egui::{Align2, Pos2};
use std::time::Duration;
use twang_core::Vec2;

/// Where Back and Continue go: the screen the gate was hit on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Return {
    Home,
    Friends,
    FriendsList(Vec<nostr::PublicKey>),
    Keeps,
    Nearby,
    Settings,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stage {
    Intro,
    /// The ask is running. `host` is the relay it listens on, once one opened.
    Waiting {
        host: Option<String>,
    },
    /// Allowed until this unix time.
    Approved {
        until: u64,
    },
    Denied,
    TimedOut,
    Failed {
        reason: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayOnlineAction {
    /// "Ask My Signet", "Ask again", "Try again".
    Ask,
    OpenMySignet,
    Cancel,
    /// "Not now", "Back", "Continue".
    Back,
}

/// Who answers in My Signet, when the game can tell (today it cannot: a
/// persona's age is not shared with it).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Audience {
    /// A child's persona: the guardian says yes on their own phone.
    Dependant,
    /// An adult approves for themselves.
    Adult,
    Unknown,
}

pub struct PlayOnlineScreen {
    pub stage: Stage,
    back: Return,
    ask: Option<PermissionAsk>,
    opened: bool,
    /// When the link was built (unix seconds, this device's clock).
    link_at: Option<u64>,
    /// When the player first tapped Ask (unix seconds): the one wait clock,
    /// which a fresh link does not restart.
    wait_since: Option<u64>,
    /// The approval already stored when Ask was tapped (a renewal): only a
    /// newer one ends the wait early.
    renewing_until: Option<u64>,
    /// The next link that opens is opened at once, on every platform: it was
    /// minted by a tap on "Open My Signet".
    open_next: bool,
    audience: Audience,
    /// The player came back to the game after opening My Signet.
    returned: bool,
    /// The last foreground count seen ([`crate::online::Online::resume_gen`]).
    resume_seen: Option<u64>,
    /// Seconds since the game came back and the relay was told to listen
    /// again; `None` once it is listening.
    checking: Option<f32>,
    /// When the relay was last told to reconnect (seconds into `checking`).
    last_poke: f32,
    t: f32,
    toast: Option<(String, f32)>,
}

/// The fixed copy.
pub const TITLE: &str = "PLAY ONLINE";
pub const DENIED_TEXT: &str = "Not allowed this time. You can still play solo or nearby.";
pub const TIMED_OUT_TEXT: &str =
    "No answer yet. Ask again, then keep My Signet open until it's approved.";
/// My Signet refuses a request whose time is more than 300 seconds off, so a
/// link is reopened only while it is younger than this; later a tap starts a
/// new ask.
pub const LINK_REOPEN_SECS: u64 = 240;
/// A fresh link waits at least this long, however little of the wait is left
/// (an ask with no time would end the moment it began).
const MIN_RENEW_WAIT_SECS: u64 = 30;
/// The player is told the wait is this much shorter than the ask's own: the
/// guardian "has about 10 minutes", the game listens a minute longer.
const SHOWN_WAIT_TRIM_SECS: u64 = 60;
/// While "Checking for the answer…" the relay is told to reconnect once on
/// the way back, and again (at most this often) only when it is down and not
/// dialling: a reconnect asked mid-dial would only restart a slow dial. The
/// normal backoff does the rest.
const POKE_EVERY_SECS: f32 = 10.0;
/// ... and the line stays at least this long, so it can be read.
const CHECKING_MIN_SECS: f32 = 1.0;
pub const CHECKING_TEXT: &str = "Checking for the answer\u{2026}";

/// The steps of the wait, in order (the last is always "Come back here").
pub fn steps(audience: Audience) -> Vec<&'static str> {
    const BACK: &str = "Come back here. Twang Thang finishes by itself.";
    match audience {
        Audience::Dependant => vec![
            "In My Signet, tap Ask my guardian.",
            "Your guardian says yes on their phone.",
            BACK,
        ],
        Audience::Adult => vec!["In My Signet, tap Allow.", BACK],
        Audience::Unknown => vec![
            "In My Signet, tap Allow.",
            "A child's persona asks a guardian instead.",
            BACK,
        ],
    }
}

/// "About N minutes left" for a wait of `shown_total` seconds of which
/// `elapsed` have gone.
pub fn time_left_text(elapsed: u64, shown_total: u64) -> String {
    let left = shown_total.saturating_sub(elapsed);
    if left <= 60 {
        "Less than a minute left".to_string()
    } else {
        format!("About {} minutes left", left.div_ceil(60))
    }
}

/// The intro, for the persona's name.
pub fn intro_text(name: &str) -> String {
    format!(
        "To play online, My Signet says to the other players in a game that it's really {name}. They will know {name} plays Twang Thang. You say yes in My Signet. (Only a child's persona needs a parent to say yes.)"
    )
}

pub fn approved_text(until: u64) -> String {
    format!(
        "Online play allowed until {}.",
        crate::util::date_label(until)
    )
}

/// What a failed approval says: the plain no-network message when the phone
/// has none, else the reason with one relay to a line.
fn failed_text(reason: &str) -> String {
    failed_text_with(reason, crate::platform::no_network_access)
}

fn failed_text_with(reason: &str, denied: impl FnOnce() -> bool) -> String {
    tidy(&crate::online::friendly_error_with(reason, denied))
}

/// One relay to a line, as the sign-in screen shows them.
fn tidy(reason: &str) -> String {
    reason.replace(" \u{b7} ", "\n")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StepState {
    Done,
    Current,
    Todo,
}

/// One numbered step of the wait, `width` wide and centred on `cx`, top at
/// `y`; the current one sits on a card. Returns its height.
fn draw_step(p: &egui::Painter, cx: f32, y: f32, width: f32, n: usize, text: &str, state: StepState) -> f32 {
    let col = match state {
        StepState::Current => theme::TEXT,
        StepState::Todo => theme::TEXT_DIM,
        StepState::Done => theme::TEXT_FAINT,
    };
    let g = p.layout(text.to_string(), theme::ui_medium(14.5), col, width - 46.0);
    let h = (g.size().y + 14.0).max(38.0);
    let r = egui::Rect::from_min_size(Pos2::new(cx - width * 0.5, y), egui::vec2(width, h));
    if state == StepState::Current {
        widgets::card(p, r, theme::ACCENT.gamma_multiply(0.85));
    }
    let c = Pos2::new(r.min.x + 22.0, r.center().y);
    let digit = n.to_string();
    if state == StepState::Current {
        p.circle_filled(c, 12.0, theme::ACCENT);
        p.text(c, Align2::CENTER_CENTER, digit, theme::ui_medium(14.0), egui::Color32::from_rgb(8, 10, 24));
    } else {
        p.circle_stroke(c, 12.0, egui::Stroke::new(1.5_f32, col));
        p.text(c, Align2::CENTER_CENTER, digit, theme::ui_medium(14.0), col);
    }
    p.galley(Pos2::new(r.min.x + 42.0, r.center().y - g.size().y * 0.5), g, col);
    h
}

impl PlayOnlineScreen {
    pub fn new(back: Return) -> PlayOnlineScreen {
        PlayOnlineScreen {
            stage: Stage::Intro,
            back,
            ask: None,
            opened: false,
            link_at: None,
            wait_since: None,
            renewing_until: None,
            open_next: false,
            audience: Audience::Unknown,
            returned: false,
            resume_seen: None,
            checking: None,
            last_poke: 0.0,
            t: 0.0,
            toast: None,
        }
    }

    /// Who answers in My Signet, when known (changes the steps shown).
    #[allow(dead_code)]
    pub fn with_audience(mut self, audience: Audience) -> PlayOnlineScreen {
        self.audience = audience;
        self
    }

    /// Screenshots: the waiting stage on a named relay, with no ask behind it.
    pub fn demo_waiting(host: &str) -> PlayOnlineScreen {
        let mut s = Self::new(Return::Home);
        s.stage = Stage::Waiting {
            host: Some(host.to_string()),
        };
        s.opened = true;
        s
    }

    /// Screenshots and tests: the player has come back and the relay is being
    /// asked again.
    pub fn demo_checking(host: &str) -> PlayOnlineScreen {
        let mut s = Self::demo_waiting(host);
        s.returned = true;
        s.checking = Some(0.0);
        s
    }

    /// Is the "Checking for the answer…" line showing?
    pub fn checking(&self) -> bool {
        self.checking.is_some()
    }

    /// Seconds of the player's wait gone (unix `now`, this device's clock).
    fn elapsed(&self, now: u64) -> u64 {
        self.wait_since.map_or(0, |at| now.saturating_sub(at))
    }

    pub fn stage(&self) -> &Stage {
        &self.stage
    }

    /// The link of the running ask (empty until a relay listens).
    pub fn link(&self) -> Option<&str> {
        self.ask.as_ref().map(|a| a.app_link())
    }

    /// The running link is young enough to open again.
    pub fn link_fresh(&self, now: u64) -> bool {
        self.link_at
            .is_none_or(|at| now.saturating_sub(at) < LINK_REOPEN_SECS)
    }

    /// A tap on "Open My Signet" with an old link: a new ask for what is
    /// left of the same wait. The old ask is dropped (and superseded in the
    /// signet, so its answer no longer counts); the new link opens by itself
    /// as soon as a relay is listening.
    fn renew(&mut self, ctx: &mut Ctx, now: u64) {
        let total = ctx.online.permission_wait();
        let left = total
            .saturating_sub(Duration::from_secs(self.elapsed(now)))
            .max(Duration::from_secs(MIN_RENEW_WAIT_SECS));
        self.stop();
        self.opened = false;
        self.returned = false;
        self.checking = None;
        self.link_at = None;
        self.open_next = true;
        self.ask = Some(ctx.online.ask_online_permission_within(left));
        self.stage = Stage::Waiting { host: None };
    }

    /// The step the wait is at (index into [`steps`]).
    fn step_index(&self, steps: usize) -> usize {
        if self.returned {
            steps - 1
        } else if self.opened && steps == 3 {
            1
        } else {
            0
        }
    }

    fn leave(&self) -> Transition {
        match &self.back {
            Return::Home => Transition::To(Box::new(HomeScreen::new())),
            Return::Friends => Transition::To(Box::new(FriendsScreen::new())),
            Return::FriendsList(selected) => Transition::To(Box::new(super::friends_list::FriendsListScreen::with_selected(selected.clone()))),
            Return::Keeps => Transition::To(Box::new(super::keeps::KeepsScreen::new())),
            Return::Nearby => Transition::To(Box::new(NearbyScreen::new())),
            Return::Settings => Transition::To(Box::new(SettingsScreen::new())),
        }
    }

    fn stop(&mut self) {
        if let Some(a) = self.ask.take() {
            a.cancel();
        }
    }

    pub fn act(&mut self, a: PlayOnlineAction, ctx: &mut Ctx) -> Transition {
        match a {
            PlayOnlineAction::Ask => {
                self.stop();
                self.opened = false;
                self.returned = false;
                self.checking = None;
                self.open_next = false;
                self.link_at = None;
                self.wait_since = Some(ctx.online.clock_now());
                self.renewing_until = ctx.online.online_allowed_until();
                self.ask = Some(ctx.online.ask_online_permission());
                self.stage = Stage::Waiting { host: None };
                Transition::None
            }
            PlayOnlineAction::OpenMySignet => {
                let Some(link) = self.link().filter(|l| !l.is_empty()).map(str::to_string) else {
                    return Transition::None;
                };
                let now = ctx.online.clock_now();
                if !self.link_fresh(now) {
                    self.renew(ctx, now);
                    return Transition::None;
                }
                self.open(&link, ctx);
                Transition::None
            }
            PlayOnlineAction::Cancel => {
                self.stop();
                self.stage = Stage::Intro;
                Transition::None
            }
            PlayOnlineAction::Back => {
                self.stop();
                self.leave()
            }
        }
    }

    fn open(&mut self, link: &str, ctx: &mut Ctx) {
        match ctx.online.platform.open_url(link) {
            Ok(()) => {
                self.opened = true;
                self.toast = Some(("Keep My Signet open, then come back here.".into(), 3.0));
            }
            Err(e) => self.toast = Some((e, 3.0)),
        }
    }

    /// One event from the ask (tests inject them).
    pub fn apply(&mut self, ev: PermissionEvent, ctx: &mut Ctx) {
        // The approval carries the persona and runtime keys: log the kind only.
        log::info!(
            "play online: {}",
            match &ev {
                PermissionEvent::Waiting => "waiting".to_string(),
                PermissionEvent::Approved(_) => "approved".to_string(),
                PermissionEvent::Denied => "denied".to_string(),
                PermissionEvent::TimedOut => "timed out".to_string(),
                PermissionEvent::Failed { reason } => format!("failed: {reason}"),
            }
        );
        match ev {
            PermissionEvent::Waiting => {
                let host = self
                    .ask
                    .as_ref()
                    .map(|a| a.relay_host().to_string())
                    .filter(|h| !h.is_empty());
                self.stage = Stage::Waiting { host };
                self.link_at = Some(ctx.online.clock_now());
                // One device: hand straight over to My Signet. A link the player
                // asked for with a tap is opened on any platform.
                let tapped = std::mem::take(&mut self.open_next);
                if (tapped || crate::platform::TOUCH_PLATFORM) && !self.opened {
                    if let Some(link) = self.link().filter(|l| !l.is_empty()).map(str::to_string) {
                        self.opened = ctx.online.platform.open_url(&link).is_ok();
                    }
                }
            }
            PermissionEvent::Approved(info) => self.approved(info.valid_until, ctx),
            PermissionEvent::Denied => {
                self.ask = None;
                self.stage = Stage::Denied;
            }
            PermissionEvent::TimedOut => {
                self.ask = None;
                self.stage = Stage::TimedOut;
            }
            PermissionEvent::Failed { reason } => {
                self.ask = None;
                self.stage = Stage::Failed {
                    reason: failed_text(&reason),
                };
            }
        }
    }

    /// The game came back to the foreground during the wait: listen again
    /// at once, and say so until the relay is up.
    fn came_back(&mut self) {
        if !matches!(self.stage, Stage::Waiting { .. }) {
            return;
        }
        if self.opened {
            self.returned = true;
        }
        if let Some(a) = &self.ask {
            a.reconnect();
            self.checking = Some(0.0);
            self.last_poke = 0.0;
        }
    }

    fn keep_checking(&mut self, dt: f32) {
        let Some(t) = self.checking.as_mut() else { return };
        *t += dt;
        let t = *t;
        let waiting = matches!(self.stage, Stage::Waiting { .. });
        if !waiting {
            self.checking = None;
            return;
        }
        // (A screenshot has no ask behind it: the line just stays.)
        let Some(a) = self.ask.as_ref() else { return };
        if a.listening() {
            if t >= CHECKING_MIN_SECS {
                self.checking = None;
            }
        } else if !a.connecting() && t - self.last_poke >= POKE_EVERY_SECS {
            // Down, not dialling: the phone's network may be back by now.
            a.reconnect();
            self.last_poke = t;
        }
    }

    fn approved(&mut self, until: u64, ctx: &mut Ctx) {
        ctx.audio.play(Sfx::Beat { go: true });
        self.ask = None;
        // Invites can arrive now, without a relaunch.
        ctx.online.permission_granted();
        self.stage = Stage::Approved { until };
    }

    fn poll(&mut self, ctx: &mut Ctx) {
        // A valid approval is stored, by whichever ask stored it (an older
        // ask can finish storing its answer just as a fresh link replaces
        // it, and its event then goes nowhere): that is done.
        if matches!(self.stage, Stage::Waiting { .. }) && self.ask.is_some() {
            if let Some(until) = ctx.online.online_allowed_until().filter(|&u| u > self.renewing_until.unwrap_or(0)) {
                self.approved(until, ctx);
                return;
            }
        }
        let mut evs = Vec::new();
        if let Some(a) = &self.ask {
            while let Some(ev) = a.poll() {
                evs.push(ev);
            }
        }
        for ev in evs {
            self.apply(ev, ctx);
        }
    }

    fn layout(&self, ctx: &Ctx) -> (f32, Vec2, Rect, Rect) {
        let vp = &ctx.viewport;
        let (w, h) = (vp.screen.x, vp.screen.y);
        let bw = (w - 56.0).min(360.0);
        let title_y = vp.insets.top + 92.0;
        // A short phone gives the emblem less room, so the steps fit.
        let emblem = Vec2::new(w * 0.5, vp.insets.top + if h < 700.0 { 150.0 } else { 200.0 });
        let primary = rect_cs(Vec2::new(w * 0.5, h - 150.0), Vec2::new(bw, 62.0));
        let secondary = rect_cs(Vec2::new(w * 0.5, h - 80.0), Vec2::new(bw, 48.0));
        (title_y, emblem, primary, secondary)
    }
}

impl Screen for PlayOnlineScreen {
    fn back(&mut self, ctx: &mut Ctx) -> Transition {
        match self.stage {
            Stage::Waiting { .. } => self.act(PlayOnlineAction::Cancel, ctx),
            _ => self.act(PlayOnlineAction::Back, ctx),
        }
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::PlayOnline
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
        let gen = ctx.online.resume_gen;
        if *self.resume_seen.get_or_insert(gen) != gen {
            self.resume_seen = Some(gen);
            self.came_back();
        }
        self.poll(ctx);
        self.keep_checking(ctx.dt);
        Transition::None
    }

    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let (_, c, primary, _) = self.layout(ctx);
        let me = ctx.profile.style.mid_rgba();
        let pulse = 1.0 + 0.05 * (self.t * 2.0).sin();
        let tint = match self.stage {
            Stage::Approved { .. } => me,
            Stage::Denied | Stage::Failed { .. } => Rgba::hex(0xf43f5e),
            _ => Rgba::hex(0x22d3ee),
        };
        canvas.glow(c, 120.0 * pulse, tint.intensity(0.16));
        canvas.glow(c, 52.0, tint.intensity(0.35));
        canvas.circle_add(c, 22.0, tint.whiten(0.3).intensity(1.4));
        if matches!(self.stage, Stage::Waiting { .. }) {
            let a = self.t * 1.6;
            let sat = c + Vec2::new(a.cos() * 58.0, a.sin() * 20.0);
            canvas.glow(sat, 16.0, Rgba::WHITE.intensity(0.5));
            canvas.circle_add(sat, 4.0, Rgba::WHITE.intensity(2.6));
        }
        widgets::button_glow(canvas, primary, Rgba::hex(0x22d3ee), 0.9);
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let (title_y, emblem, primary, secondary) = self.layout(ctx);
        let vp = ctx.viewport;
        let w = vp.screen.x;
        let p = egui.layer_painter(egui::LayerId::background());
        let max_w = (w - 72.0).min(360.0);
        let wrap = |y: f32, text: &str, size: f32, col: egui::Color32| {
            widgets::centered_text(&p, w * 0.5, y, text, theme::ui_medium(size), col, max_w)
        };
        widgets::spaced_text(
            &p,
            Pos2::new(w * 0.5, title_y),
            TITLE,
            theme::title(30.0),
            theme::TEXT,
            3.0,
        );
        let body_y = emblem.y + 80.0;
        let mut act = None;
        let (main, other): ((&str, PlayOnlineAction), Option<(&str, PlayOnlineAction)>) =
            match self.stage.clone() {
                Stage::Intro => {
                    let name = ctx.online.display_name().unwrap_or_else(|| "you".into());
                    wrap(body_y, &intro_text(&name), 15.5, theme::TEXT_DIM);
                    (
                        ("Ask My Signet", PlayOnlineAction::Ask),
                        Some(("Not now", PlayOnlineAction::Back)),
                    )
                }
                Stage::Waiting { host } => {
                    let now = ctx.online.clock_now();
                    let list = steps(self.audience);
                    let cur = self.step_index(list.len());
                    let mut y = emblem.y + 44.0;
                    for (i, text) in list.iter().enumerate() {
                        let state = match i.cmp(&cur) {
                            std::cmp::Ordering::Less => StepState::Done,
                            std::cmp::Ordering::Equal => StepState::Current,
                            std::cmp::Ordering::Greater => StepState::Todo,
                        };
                        y += draw_step(&p, w * 0.5, y, max_w, i + 1, text, state) + 4.0;
                    }
                    y += 4.0;
                    let shown = ctx
                        .online
                        .permission_wait()
                        .as_secs()
                        .saturating_sub(SHOWN_WAIT_TRIM_SECS);
                    p.text(
                        Pos2::new(w * 0.5, y + 8.0),
                        Align2::CENTER_CENTER,
                        time_left_text(self.elapsed(now), shown),
                        theme::ui_medium(14.0),
                        theme::TEXT_DIM,
                    );
                    y += 21.0;
                    if self.checking.is_some() {
                        p.text(
                            Pos2::new(w * 0.5, y + 8.0),
                            Align2::CENTER_CENTER,
                            CHECKING_TEXT,
                            theme::ui_medium(14.0),
                            theme::ACCENT,
                        );
                        y += 19.0;
                    }
                    let relay = match &host {
                        Some(host) => format!("Listening on {host}"),
                        None => "Reaching the relays\u{2026}".to_string(),
                    };
                    p.text(
                        Pos2::new(w * 0.5, y + 8.0),
                        Align2::CENTER_CENTER,
                        relay,
                        theme::body(12.5),
                        theme::TEXT_FAINT,
                    );
                    let open = if crate::platform::TOUCH_PLATFORM {
                        "Open My Signet"
                    } else {
                        "Open web My Signet"
                    };
                    (
                        (open, PlayOnlineAction::OpenMySignet),
                        Some(("Cancel", PlayOnlineAction::Cancel)),
                    )
                }
                Stage::Approved { until } => {
                    wrap(body_y, &approved_text(until), 17.0, theme::TEXT);
                    (("Continue", PlayOnlineAction::Back), None)
                }
                Stage::Denied => {
                    wrap(body_y, DENIED_TEXT, 16.0, theme::TEXT);
                    (
                        ("Ask again", PlayOnlineAction::Ask),
                        Some(("Back", PlayOnlineAction::Back)),
                    )
                }
                Stage::TimedOut => {
                    wrap(body_y, TIMED_OUT_TEXT, 16.0, theme::TEXT);
                    (
                        ("Ask again", PlayOnlineAction::Ask),
                        Some(("Back", PlayOnlineAction::Back)),
                    )
                }
                Stage::Failed { reason } => {
                    let width = max_w + 16.0;
                    let g = p.layout(
                        reason.clone(),
                        theme::ui_medium(15.0),
                        theme::TEXT,
                        width - 32.0,
                    );
                    let room = (primary.min.y - 12.0 - body_y).max(92.0);
                    let r = egui::Rect::from_min_size(
                        Pos2::new((w - width) * 0.5, body_y - 20.0),
                        egui::vec2(width, (g.size().y + 32.0).clamp(92.0, room)),
                    );
                    widgets::card(&p, r, theme::DANGER.gamma_multiply(0.7));
                    p.galley(
                        Pos2::new(r.min.x + 16.0, r.center().y - g.size().y * 0.5),
                        g,
                        theme::TEXT,
                    );
                    (
                        ("Try again", PlayOnlineAction::Ask),
                        Some(("Back", PlayOnlineAction::Back)),
                    )
                }
            };
        let waiting = matches!(self.stage, Stage::Waiting { .. });
        let link_ready = self.link().is_some_and(|l| !l.is_empty());
        widgets::screen_area(egui, "play-online", |ui| {
            let enabled = !waiting || link_ready;
            if widgets::neon_button(
                ui,
                primary.to_egui(),
                "main",
                main.0,
                None,
                ButtonStyle::Primary(theme::ACCENT),
                enabled,
            )
            .clicked()
            {
                act = Some(main.1);
            }
            if let Some((label, a)) = other {
                if widgets::neon_button(
                    ui,
                    secondary.to_egui(),
                    "other",
                    label,
                    None,
                    ButtonStyle::Ghost,
                    true,
                )
                .clicked()
                {
                    act = Some(a);
                }
            }
        });
        if let Some((msg, left)) = &self.toast {
            widgets::toast_above(egui, &vp, primary.min.y, msg, *left);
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
mod failed_text_tests {
    use super::*;

    #[test]
    fn a_denied_network_is_told_plainly_and_other_failures_keep_their_detail() {
        let off = failed_text_with("could not reach any relay: Permission denied (os error 13)", || false);
        assert_eq!(off, crate::platform::NO_NETWORK);
        assert_eq!(failed_text_with("a \u{b7} b", || false), "a\nb");
        assert_eq!(failed_text_with("timed out", || true), crate::platform::NO_NETWORK);
    }
}

#[cfg(test)]
mod copy_tests {
    use super::*;

    #[test]
    fn the_steps_end_by_coming_back_and_adults_skip_the_guardian() {
        for a in [Audience::Dependant, Audience::Adult, Audience::Unknown] {
            assert!(steps(a).last().unwrap().starts_with("Come back here."));
        }
        assert_eq!(steps(Audience::Dependant).len(), 3);
        assert_eq!(steps(Audience::Dependant)[0], "In My Signet, tap Ask my guardian.");
        assert_eq!(steps(Audience::Adult), vec!["In My Signet, tap Allow.", "Come back here. Twang Thang finishes by itself."]);
        assert_eq!(steps(Audience::Unknown)[0], "In My Signet, tap Allow.");
    }

    #[test]
    fn the_time_left_counts_down_in_whole_minutes() {
        assert_eq!(time_left_text(0, 600), "About 10 minutes left");
        assert_eq!(time_left_text(1, 600), "About 10 minutes left");
        assert_eq!(time_left_text(260, 600), "About 6 minutes left");
        assert_eq!(time_left_text(480, 600), "About 2 minutes left");
        assert_eq!(time_left_text(540, 600), "Less than a minute left");
        assert_eq!(time_left_text(900, 600), "Less than a minute left");
    }

    #[test]
    fn a_link_is_reopened_only_while_it_is_young() {
        let mut s = PlayOnlineScreen::new(Return::Home);
        assert!(s.link_fresh(1_000), "no stamp yet: nothing to refuse");
        s.link_at = Some(1_000);
        assert!(s.link_fresh(1_100));
        assert!(s.link_fresh(1_000 + LINK_REOPEN_SECS - 1));
        assert!(!s.link_fresh(1_000 + LINK_REOPEN_SECS));
        assert!(!s.link_fresh(1_260));
        const _: () = assert!(LINK_REOPEN_SECS < 300, "My Signet's own limit is 300 s");
    }

    #[test]
    fn the_step_follows_the_player() {
        let mut s = PlayOnlineScreen::new(Return::Home);
        assert_eq!(s.step_index(3), 0);
        s.opened = true;
        assert_eq!(s.step_index(3), 1);
        assert_eq!(s.step_index(2), 0);
        s.returned = true;
        assert_eq!(s.step_index(3), 2);
        assert_eq!(s.step_index(2), 1);
    }
}
