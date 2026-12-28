//! The platform-independent frame: screens, input, audio, haptics, egui
//! and the shape canvas. The windowed app and the headless screenshot mode
//! both drive an [`Engine`] and then render its output.

use crate::audio::Audio;
use crate::cli::Options;
use crate::haptics::Haptics;
use crate::online::Online;
use crate::platform::data_dir::Profile;
use crate::platform::{Insets, Thumbs, Viewport};
use crate::render::{Canvas, FrameParams};
use crate::ui::backdrop::Backdrop;
use crate::ui::screens::{home, Ctx, Router, Screen, ScreenKind, Transition};
use crate::ui::{theme, widgets};
use std::path::PathBuf;
use std::collections::HashSet;
use twang_core::Vec2;

/// How long a toast from the engine (not a screen) shows.
const TOAST_SECS: f32 = 3.2;

/// A `Ctx` over the engine's fields (the router stays free to borrow).
macro_rules! ctx {
    ($s:expr, $dt:expr, $viewport:expr) => {
        Ctx {
            dt: $dt,
            time: $s.time,
            viewport: $viewport,
            thumbs: &mut $s.thumbs,
            audio: &$s.audio,
            haptics: $s.haptics.as_mut(),
            profile: &mut $s.profile,
            data_dir: &$s.data_dir,
            backdrop: &mut $s.backdrop,
            opts: &$s.opts,
            online: &mut $s.online,
        }
    };
}

pub struct Engine {
    pub router: Router,
    pub thumbs: Thumbs,
    pub audio: Audio,
    pub haptics: Box<dyn Haptics>,
    pub profile: Profile,
    pub data_dir: PathBuf,
    pub backdrop: Backdrop,
    pub opts: Options,
    pub online: Online,
    pub canvas: Canvas,
    pub egui: egui::Context,
    pub insets: Insets,
    /// Height of the soft keyboard (points), measured by the platform while
    /// a text field has focus; 0 when closed or unknown (desktop).
    pub keyboard: f32,
    /// Pans the UI so the focused text field clears the keyboard.
    pub keyboard_lift: crate::ui::keyboard::KeyboardLift,
    pub time: f64,
    pub frames: u64,
    /// System Back was pressed; handled at the start of the next frame.
    back_requested: bool,
    /// This is the install's first launch, as the profile said when the app
    /// started: Home marks it handled (`onboarded`) as soon as it opens, which
    /// may be before or after the window gets focus.
    first_launch: bool,
    /// The first-launch clipboard check has run (once per launch).
    clipboard_checked: bool,
    /// A short message over any screen (e.g. an invite link that isn't valid).
    pub toast: Option<(String, f32)>,
    announced_invites: HashSet<String>,
    invite_prompt: Option<String>,
    /// CPU time of the last frame's parts, ms (the `perf:` log line).
    pub timing: FrameTiming,
}

/// Where the last [`Engine::frame`] spent its time, in milliseconds.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameTiming {
    /// `online.tick` and link intake.
    pub online: f32,
    /// The screen's logic (sim, bots, effects).
    pub update: f32,
    /// Backdrop and screen shapes into the canvas.
    pub draw: f32,
    /// The screen's egui UI and egui's `end_pass`.
    pub ui: f32,
}

/// What a frame produced (render it, then present).
pub struct FrameOut {
    pub egui: egui::FullOutput,
    pub params: FrameParams,
    pub viewport: Viewport,
    pub quit: bool,
}

impl Engine {
    #[allow(clippy::too_many_arguments)]
    pub fn new(first: Box<dyn Screen>, audio: Audio, haptics: Box<dyn Haptics>, profile: Profile, data_dir: PathBuf, opts: Options, online: Online) -> Engine {
        let egui = egui::Context::default();
        theme::install(&egui);
        Engine {
            first_launch: !profile.onboarded,
            router: Router::new(first),
            thumbs: Thumbs::new(),
            audio,
            haptics,
            profile,
            data_dir,
            backdrop: Backdrop::new(opts.seed.unwrap_or(7)),
            opts,
            online,
            canvas: Canvas::new(),
            egui,
            insets: Insets::phone_default(),
            keyboard: 0.0,
            keyboard_lift: Default::default(),
            time: 0.0,
            frames: 0,
            back_requested: false,
            clipboard_checked: false,
            toast: None,
            announced_invites: HashSet::new(),
            invite_prompt: None,
            timing: FrameTiming::default(),
        }
    }

    pub fn kind(&self) -> ScreenKind {
        self.router.kind()
    }

    /// System Back (Android Back key, Esc on desktop). Acted on at the start
    /// of the next frame: the invite prompt answers "Not now", otherwise the
    /// current screen's [`Screen::back`].
    pub fn request_back(&mut self) {
        self.back_requested = true;
    }

    /// The window has input focus. Android 10+ hands an empty clipboard to an
    /// app without focus, so the first-launch check (an invite link copied
    /// from the landing page) waits for this. At most once per launch.
    pub fn on_focus_gained(&mut self) {
        if std::mem::replace(&mut self.clipboard_checked, true) {
            return;
        }
        if !self.first_launch {
            return;
        }
        let Some(clip) = self.online.platform.read_clipboard() else { return };
        if let Some(link) = crate::online::invite_link::find_in(&clip) {
            self.online.pending_link = Some(link);
        } else if let Ok(link) = crate::online::friend_link::find_in(&clip, crate::online::persona::unix_now()) {
            self.online.pending_friend_link = Some(link);
        }
    }

    /// An invite link is waiting and this screen may be interrupted: the
    /// prompt is showing. (A live match or room keeps it queued.)
    pub fn link_prompt_showing(&self) -> bool {
        self.invite_prompt.is_none() && (self.online.pending_link.is_some() || self.online.pending_keep.is_some()) && !self.router.holds_link_prompts()
    }

    pub fn invite_prompt_showing(&self) -> bool {
        self.invite_prompt.is_some()
    }

    /// Home and Results already draw their own invitation cards.
    pub fn foreground_invite(&self) -> Option<decented_signet::Invite> {
        if matches!(self.router.kind(), ScreenKind::Home | ScreenKind::Results | ScreenKind::Splash | ScreenKind::SignIn) {
            return None;
        }
        let invites = self.online.invites();
        if let Some(id) = &self.invite_prompt {
            return invites.into_iter().find(|invite| &invite.id == id);
        }
        invites.into_iter().next()
    }

    pub fn review_invite(&mut self, id: &str) {
        if self.online.invites().iter().any(|invite| invite.id == id) {
            self.invite_prompt = Some(id.to_string());
            self.thumbs.clear_because("invite prompt opened");
            self.audio.set_hum(None);
        }
    }

    pub fn answer_in_app_invite(&mut self, join: bool, screen: Vec2, ppp: f32) -> Transition {
        let Some(id) = self.invite_prompt.take() else { return Transition::None };
        self.thumbs.clear_because("invite prompt answered");
        if !join {
            return Transition::None;
        }
        let Some(invite) = self.online.invites().into_iter().find(|invite| invite.id == id) else {
            self.say("That invitation has expired.");
            return Transition::None;
        };
        let hud = self.router.screen().hud_height();
        let mut ctx = ctx!(self, 0.0, Viewport::new(screen, ppp, self.insets, hud));
        let link = crate::online::invite_link::InviteLink { code: invite.payload.code.clone() };
        match home::gate(crate::ui::screens::signin::After::Invite(link), crate::ui::screens::play_online::Return::Home, &mut ctx) {
            home::Gate::Ready => {
                self.router.screen().release(&mut ctx);
                ctx.online.dismiss_invite(&id);
                crate::ui::screens::join::JoinScreen::from_invite(&mut ctx, &invite)
            }
            home::Gate::Redirect(t) => {
                self.router.screen().release(&mut ctx);
                t
            }
            home::Gate::Toast(message) => {
                self.say(message);
                Transition::None
            }
        }
    }

    /// Answer the invite prompt. "Not now" drops the link and stays put.
    /// "Join" lets the current screen go cleanly (a room, a browse, a lock),
    /// then follows the link: into the join flow, or through sign-in first.
    pub fn answer_link_prompt(&mut self, join: bool, screen: Vec2, ppp: f32) -> Transition {
        if !self.link_prompt_showing() {
            return Transition::None;
        }
        let keep = self.online.pending_keep.take();
        let link = self.online.pending_link.take();
        if !join {
            return Transition::None;
        }
        let hud = self.router.screen().hud_height();
        let mut ctx = ctx!(self, 0.0, Viewport::new(screen, ppp, self.insets, hud));
        // A Keep link and a room link never wait together (the newest replaces the other).
        match (keep, link) {
            (Some(keep), _) => {
                self.router.screen().release(&mut ctx);
                home::open_keep(&mut ctx, keep)
            }
            (None, Some(link)) => {
                self.router.screen().release(&mut ctx);
                home::open_link(&mut ctx, link)
            }
            (None, None) => Transition::None,
        }
    }

    /// Apply a transition; true when the event loop must end. A `Quit` (Back
    /// on Home) first asks the platform to leave the app its own way: on
    /// Android that sends the game to the background and the loop goes on.
    fn apply(&mut self, t: Transition) -> bool {
        if let Transition::To(next) = &t {
            self.thumbs.note(format!("screen: {:?} -> {:?}", self.router.kind(), next.kind()));
        }
        if self.router.apply(t) {
            return false;
        }
        !self.online.platform.leave_app()
    }

    /// Show a message over any screen for a few seconds.
    pub fn say(&mut self, msg: &str) {
        self.toast = Some((msg.to_string(), TOAST_SECS));
    }

    /// The app came back to the foreground.
    pub fn on_resume(&mut self) {
        self.online.on_resume();
    }

    /// The loop is ending (Android: the process ends right after). Settings
    /// that are only written on the way out of their screen (the volume
    /// sliders) are saved now.
    pub fn on_exit(&mut self) {
        self.profile.save(&self.data_dir);
    }

    /// Run `f` on the current screen if it is an `S`, with a full `Ctx`, and
    /// apply the transition it returns. False if the screen is not an `S`.
    /// (Tests drive screens through their `act` methods this way.)
    pub fn with_screen<S: 'static>(&mut self, f: impl FnOnce(&mut S, &mut Ctx) -> Transition) -> bool {
        let screen = Vec2::new(self.opts.size.0, self.opts.size.1);
        let hud = self.router.screen().hud_height();
        let viewport = Viewport::new(screen, 1.0, self.insets, hud);
        let mut ctx = Ctx {
            dt: 0.0,
            time: self.time,
            viewport,
            thumbs: &mut self.thumbs,
            audio: &self.audio,
            haptics: self.haptics.as_mut(),
            profile: &mut self.profile,
            data_dir: &self.data_dir,
            backdrop: &mut self.backdrop,
            opts: &self.opts,
            online: &mut self.online,
        };
        let Some(s) = self.router.screen().as_any_mut().downcast_mut::<S>() else { return false };
        let t = f(s, &mut ctx);
        if !t.is_none() {
            self.thumbs.clear_because("screen change");
        }
        self.router.apply(t);
        true
    }

    /// The app went to the background: tell the current screen (Results drops
    /// its Ready, so a rematch countdown never starts without this player).
    pub fn on_background(&mut self) {
        let screen = Vec2::new(self.opts.size.0, self.opts.size.1);
        let hud = self.router.screen().hud_height();
        let viewport = Viewport::new(screen, 1.0, self.insets, hud);
        let mut ctx = Ctx {
            dt: 0.0,
            time: self.time,
            viewport,
            thumbs: &mut self.thumbs,
            audio: &self.audio,
            haptics: self.haptics.as_mut(),
            profile: &mut self.profile,
            data_dir: &self.data_dir,
            backdrop: &mut self.backdrop,
            opts: &self.opts,
            online: &mut self.online,
        };
        self.router.screen().on_background(&mut ctx);
    }

    /// Run one frame of `dt` seconds on a `screen` (points) at `ppp`.
    /// `raw` is egui's input for this frame (from egui-winit, or synthetic).
    pub fn frame(&mut self, dt: f32, screen: Vec2, ppp: f32, mut raw: egui::RawInput) -> FrameOut {
        use crate::render::perf::ms_since;
        use std::time::Instant;
        let t0 = Instant::now();
        self.time += dt as f64;
        self.frames += 1;
        self.backdrop.update(dt);
        self.online.tick(dt);
        // Only the sign-in screen runs one, and it closes its own when that ends.
        if self.router.kind() != ScreenKind::SignIn {
            self.online.close_if_signed_out();
        }
        let invites = self.online.invites();
        self.announced_invites.retain(|id| invites.iter().any(|invite| &invite.id == id));
        let mut new_invite = false;
        for invite in &invites {
            new_invite |= self.announced_invites.insert(invite.id.clone());
        }
        if new_invite {
            self.audio.play(crate::audio::Sfx::UiTick);
        }
        if self.invite_prompt.as_ref().is_some_and(|id| !invites.iter().any(|invite| &invite.id == id)) {
            self.invite_prompt = None;
            self.thumbs.clear_because("invite prompt gone");
        }
        // Links the OS handed us (cold start, or an App Link while we run).
        let intake = self.online.poll_links();
        if intake.invalid {
            self.say("That invite link isn't valid.");
        }
        if let Some(why) = intake.friend_invalid {
            self.say(why);
        }
        for line in self.online.take_notices() {
            self.say(&line);
        }
        if let Some((_, left)) = self.toast.as_mut() {
            *left -= dt;
        }
        if self.toast.as_ref().is_some_and(|(_, left)| *left <= 0.0) {
            self.toast = None;
        }
        if dt > 0.0 {
            let k = crate::util::smooth(2.0, dt);
            self.online.dev.frame_ms += (dt * 1000.0 - self.online.dev.frame_ms) * k;
            self.online.dev.fps = if self.online.dev.frame_ms > 0.0 { 1000.0 / self.online.dev.frame_ms } else { 0.0 };
        }
        self.timing.online = ms_since(t0);
        let t0 = Instant::now();
        let mut quit = false;
        // System Back, before the screen's own logic.
        if std::mem::take(&mut self.back_requested) {
            if self.invite_prompt.take().is_some() {
                self.thumbs.clear_because("system back closed the invite prompt");
            } else if self.link_prompt_showing() {
                self.online.pending_link = None;
                self.online.pending_keep = None;
            } else {
                let hud = self.router.screen().hud_height();
                let mut ctx = ctx!(self, dt, Viewport::new(screen, ppp, self.insets, hud));
                let t = self.router.screen().back(&mut ctx);
                if !t.is_none() {
                    self.thumbs.clear_because("screen change");
                }
                quit |= self.apply(t);
            }
        }
        // A friend link waits for a calm screen, then opens its confirm screen.
        if self.invite_prompt.is_none() && self.online.pending_friend_link.is_some()
            && matches!(
                self.router.kind(),
                ScreenKind::Home | ScreenKind::Friends | ScreenKind::FriendsList | ScreenKind::Solo | ScreenKind::Settings
            )
        {
            if let Some(link) = self.online.pending_friend_link.take() {
                let hud = self.router.screen().hud_height();
                let mut ctx = ctx!(self, dt, Viewport::new(screen, ppp, self.insets, hud));
                self.router.screen().release(&mut ctx);
                let t = crate::ui::screens::friend_link::open(&mut ctx, link);
                self.thumbs.clear_because("screen change");
                quit |= self.apply(t);
            }
        }
        // Under the invite prompt nothing reaches the screen's thumbs.
        if self.link_prompt_showing() || self.invite_prompt.is_some() {
            self.thumbs.clear_because("invite or link prompt showing");
        }
        // Logic (a transition here takes effect before drawing).
        if !(self.invite_prompt.is_some() && self.router.screen().pauses_for_invite()) {
            let hud = self.router.screen().hud_height();
            let mut ctx = ctx!(self, dt, Viewport::new(screen, ppp, self.insets, hud));
            let t = self.router.screen().update(&mut ctx);
            if !t.is_none() {
                self.thumbs.clear_because("screen change");
            }
            quit |= self.apply(t);
        }
        self.timing.update = ms_since(t0);
        let t0 = Instant::now();
        let draw_ms;
        let hud = self.router.screen().hud_height();
        let viewport = Viewport::new(screen, ppp, self.insets, hud);
        self.canvas.clear();
        self.backdrop.draw(&mut self.canvas, screen);
        raw.screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(screen.x, screen.y)));
        raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);
        // egui's clock is ours, not egui-winit's: that one restarts at 0 when
        // the window (and its egui_winit::State) is rebuilt on an Android
        // resume, and with time running backwards every Area's fade-in sat at
        // opacity 0 until the clock caught up again (buttons gone after
        // pause/resume).
        raw.time = Some(self.time);
        self.egui.begin_pass(raw);
        // Keep a focused text field above the soft keyboard; Back closed the
        // keyboard under it: drop the focus, so the next tap reopens it.
        if self.keyboard_lift.begin(self.keyboard, screen.y, dt) {
            self.egui.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
        }
        self.keyboard_lift.apply(&self.egui, &[egui::LayerId::background(), widgets::toast_layer()]);
        let reviewing = self.invite_prompt.is_some();
        let foreground_invite = self.foreground_invite();
        let (t, answer, params) = {
            let mut ctx = ctx!(self, dt, viewport);
            let screen_ref = self.router.screen();
            screen_ref.draw(&ctx, &mut self.canvas);
            draw_ms = ms_since(t0);
            let t = if reviewing { Transition::None } else { screen_ref.ui(&self.egui, &mut ctx) };
            // "Join invite ABCDEF?" over any screen that may be interrupted.
            let question = if reviewing || screen_ref.holds_link_prompts() {
                None
            } else if let Some(keep) = &ctx.online.pending_keep {
                Some(format!("Join {}?", keep.label()))
            } else {
                ctx.online.pending_link.as_ref().map(|link| format!("Join invite {}?", link.code))
            };
            let answer = question.and_then(|q| widgets::invite_question(&self.egui, screen, &q, screen_ref.link_prompt_note()));
            (t, answer, screen_ref.frame_params())
        };
        // A tap on the prompt wins only if the screen did not navigate itself.
        let mut t = match answer {
            Some(join) if t.is_none() => self.answer_link_prompt(join, screen, ppp),
            _ => t,
        };
        if t.is_none() {
            if let Some(invite) = foreground_invite {
                if reviewing {
                    let note = if self.router.screen().holds_link_prompts() || self.router.screen().pauses_for_invite() { Some(crate::ui::screens::LEAVE_NOTE) } else { self.router.screen().link_prompt_note() };
                    let question = format!("Join {}'s game?", crate::ui::who::sender(&invite));
                    let marked = invite_note(note, invite.from_contact());
                    if let Some(join) = widgets::invite_question(&self.egui, screen, &question, marked.as_deref()) {
                        t = self.answer_in_app_invite(join, screen, ppp);
                    }
                } else if !self.link_prompt_showing() {
                    let banner = egui::Rect::from_min_size(egui::pos2(16.0, viewport.insets.top + 8.0), egui::vec2(screen.x - 32.0, 62.0));
                    let mut action = None;
                    egui::Area::new(egui::Id::new("foreground-invite")).fixed_pos(banner.min).order(egui::Order::Foreground).show(&self.egui, |ui| {
                        ui.set_min_size(banner.size());
                        action = widgets::invite_banner_action(ui, banner, &crate::ui::who::sender(&invite), &invite_banner_sub(invite.from_contact()), "View");
                    });
                    match action {
                        Some(true) => self.review_invite(&invite.id),
                        Some(false) => self.online.dismiss_invite(&invite.id),
                        None => {}
                    }
                }
            }
        }
        if let Some((msg, left)) = &self.toast {
            widgets::toast(&self.egui, &viewport, msg, *left);
        }
        let out = self.egui.end_pass();
        self.keyboard_lift.end(out.platform_output.ime.as_ref());
        self.timing.draw = draw_ms;
        self.timing.ui = ms_since(t0) - draw_ms;
        if !matches!(t, Transition::None) {
            self.thumbs.clear_because("screen change");
        }
        quit |= self.apply(t);
        FrameOut { egui: out, params: FrameParams { time: self.time as f32, ..params }, viewport, quit }
    }
}

/// The in-game invite banner's second line: a name from the played-with book is a stranger's own
/// typing, so it is marked as Home and Results mark it.
fn invite_banner_sub(from_contact: bool) -> String {
    if from_contact {
        "Keep playing".to_string()
    } else {
        "Keep playing \u{b7} not a contact".to_string()
    }
}

/// The note under the "Join ...'s game?" question: the screen's own note, with the same mark
/// when the sender is not a contact.
fn invite_note(note: Option<&str>, from_contact: bool) -> Option<String> {
    match (note, from_contact) {
        (note, true) => note.map(str::to_string),
        (Some(note), false) => Some(format!("{note} \u{b7} not a contact")),
        (None, false) => Some("not a contact".to_string()),
    }
}

#[cfg(test)]
mod invite_mark_tests {
    use super::*;

    #[test]
    fn in_game_invite_prompts_mark_a_sender_who_is_not_a_contact() {
        assert_eq!(invite_banner_sub(true), "Keep playing");
        assert_eq!(invite_banner_sub(false), "Keep playing \u{b7} not a contact");
        assert_eq!(invite_note(None, true), None);
        assert_eq!(invite_note(Some("You'll leave this game."), true).as_deref(), Some("You'll leave this game."));
        assert_eq!(invite_note(None, false).as_deref(), Some("not a contact"));
        assert_eq!(invite_note(Some("You'll leave this game."), false).as_deref(), Some("You'll leave this game. \u{b7} not a contact"));
    }
}
