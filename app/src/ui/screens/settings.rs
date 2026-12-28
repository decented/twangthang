//! Settings: persona (name, npub, sign out), colour,
//! "Connect contacts" (the My Signet contacts grant: link / QR, verification
//! code, live status), privacy (the one-line note, and "Remove my old public
//! note" while this phone holds one), music / effects volume, haptics, the
//! relay list. Long-press the version text for the developer panel.

use super::dev_panel::DevPanelScreen;
use super::home::HomeScreen;
use super::signin::{After, SignInScreen};
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::platform::data_dir::default_relays;
use crate::render::color::{self, Style};
use crate::render::Canvas;
use crate::ui::widgets::{self, ButtonStyle};
use nostr_release_kit::{UpdateTone, UpdateView};
use crate::ui::colour_picker::{ColourPicker, Outcome};
use crate::ui::name_field::{self, NameField};
use crate::ui::theme;
use crate::ui::pairing::PairingDriver;
use crate::ui::result_sharing::PublicProfileAccess;
pub use crate::ui::pairing::PairState;
use egui::{Align2, Color32, Pos2, Stroke, StrokeKind};

/// Height of the "Add a relay" row in the RELAYS card.
const RELAY_ADD_H: f32 = 52.0;
/// The extra line at the top of the RELAYS card while the defaults stand in.
const RELAY_NOTICE_H: f32 = 26.0;

/// Where one relay row's parts sit: health dot, address, then up, down and
/// remove (each a 32 x 34 target, a pixel apart) along the right edge.
#[derive(Clone, Copy, Debug)]
pub struct RelayRow {
    pub dot: egui::Rect,
    pub text: egui::Rect,
    pub up: egui::Rect,
    pub down: egui::Rect,
    pub remove: egui::Rect,
}

impl RelayRow {
    pub fn at(card: egui::Rect, cy: f32) -> RelayRow {
        let btn = |cx: f32| egui::Rect::from_center_size(Pos2::new(cx, cy), egui::vec2(32.0, 34.0));
        let remove = btn(card.max.x - 20.0);
        let down = btn(card.max.x - 53.0);
        let up = btn(card.max.x - 86.0);
        let dot = egui::Rect::from_center_size(Pos2::new(card.min.x + 22.0, cy), egui::vec2(34.0, 34.0));
        let x0 = dot.max.x + 4.0;
        let text = egui::Rect::from_min_max(Pos2::new(x0, cy - 17.0), Pos2::new(up.min.x - 4.0, cy + 17.0));
        RelayRow { dot, text, up, down, remove }
    }
}

/// Seconds the CONTACTS card stays lit after the Friends tile sends you to it.
pub const CONTACTS_HIGHLIGHT_SECS: f32 = 1.8;

/// Seconds the version text must be held to open the developer panel.
pub const LONG_PRESS: f32 = 0.8;

#[derive(Clone, Debug, PartialEq)]
pub enum SettingsAction {
    Back,
    SignOut,
    SignIn,
    /// "Ask" / "Ask again": My Signet's online-play approval (no bunker).
    AskOnline,
    CheckPublicProfile,
    CancelPublicProfile,
    OpenPublicProfileRequest,
    ReconnectPublicProfile,
    Color(u8),
    /// Open the colour picker (the Custom swatch).
    OpenPicker,
    /// Keep a style from the picker.
    SetStyle(crate::render::color::Style),
    /// Wear the saved colour combo at this position (a tap on the SAVED row).
    WearSaved(usize),
    EditSaved(usize),
    AskRemoveSaved(usize),
    CancelRemoveSaved,
    /// Confirm removal of the saved combo; wearing it is unaffected.
    ForgetSaved(usize),
    ConnectContacts,
    OpenPairingLink,
    ConfirmPairing,
    CancelPairing,
    RefreshContacts,
    /// "Remove my old public note": one tap in My Signet, then the relays.
    RemoveOldNote,
    Music(f32),
    Effects(f32),
    Haptics(bool),
    /// "Thumb offset": open the calibration screen.
    ThumbOffset,
    RemoveRelay(usize),
    /// Move relay `i` up (`true`) or down the list: the top is tried first.
    MoveRelay(usize, bool),
    /// Tap on relay `i`'s health dot: say how it is doing and what went wrong.
    ShowRelayHealth(usize),
    /// Add what is typed in the relay field.
    AddRelay,
    /// Fill the relay field from the clipboard.
    PasteRelay,
    RestoreRelays,
    /// "Check for updates": ask the release relays now.
    CheckUpdates,
    /// "Update to vX": download the release and open Android's installer.
    InstallUpdate,
    /// "Cancel download", while the bytes are arriving.
    CancelUpdate,
    DevPanel,
    /// "More games" (in the UPDATES card): the games catalog.
    MoreGames,
    /// "Copy report" on the Last crash card: every kept report to the clipboard.
    CopyCrash,
    /// "Clear" on the Last crash card.
    ClearCrash,
    /// "Copy touch log" on the Touch log card: the touch diary to the clipboard.
    CopyTouchLog,
}

/// The Last crash card's note: where the report lives, and that it stays there.
pub const CRASH_NOTE: &str = "Saved on this phone only. Nothing is sent.";

/// The Touch log card's note.
pub const TOUCH_LOG_NOTE: &str = "The last touches in a game, to help fix touch problems. Saved on this phone only. Nothing is sent.";

/// A relay's dot colour: green working, amber slow or flaky, red failing, grey untried.
pub fn relay_dot_color(dot: decented_relays::Dot) -> Color32 {
    match dot {
        decented_relays::Dot::Green => Color32::from_rgb(0x34, 0xD3, 0x99),
        decented_relays::Dot::Amber => theme::GOLD,
        decented_relays::Dot::Red => theme::DANGER,
        decented_relays::Dot::Unknown => theme::TEXT_FAINT,
    }
}

/// What tapping a relay's dot says: its last error, or how it is doing.
pub fn relay_health_line(url: &str, v: &decented_relays::RelayView) -> String {
    relay_health_line_with(url, v, crate::platform::no_network_access)
}

/// [`relay_health_line`] with the "may this app open a socket" probe supplied.
/// A last error that is the phone having no network (Network permission off,
/// airplane mode) reads as the plain message, the same as everywhere else.
fn relay_health_line_with(url: &str, v: &decented_relays::RelayView, denied: impl FnOnce() -> bool) -> String {
    use decented_relays::Dot;
    let host = url.trim_start_matches("wss://").trim_start_matches("ws://");
    // Asked only for a dot that shows an error.
    let err = || -> String {
        let raw = v.last_error.as_deref().unwrap_or("no reason given");
        let plain = crate::online::friendly_error_with(raw, denied);
        if plain != raw {
            plain.trim_end_matches('.').to_string()
        } else {
            raw.chars().take(90).collect()
        }
    };
    match v.dot {
        Dot::Unknown => format!("{host}: not tried yet"),
        Dot::Green => match v.latency {
            Some(l) => format!("{host}: working ({} ms)", l.as_millis()),
            None => format!("{host}: working"),
        },
        Dot::Amber => match (&v.last_error, v.latency) {
            (Some(_), _) => format!("{host}: flaky. Last error: {}", err()),
            (None, Some(l)) => format!("{host}: slow ({} ms)", l.as_millis()),
            (None, None) => format!("{host}: slow"),
        },
        Dot::Red => match v.retry_in {
            Some(t) => format!("{host}: {}. Trying again in {} s", err(), t.as_secs() + 1),
            None => format!("{host}: {}", err()),
        },
    }
}

/// The one-line privacy note under PRIVACY.
pub const PRIVACY_NOTE: &str = "Twang Thang never posts who you are or who you play with. Relays still see your phone's internet address when it checks for updates or sends an invite. People you've played with are kept on this phone only.";

/// The row that takes back an old public note (an earlier version published one).
pub const REMOVE_NOTE_LABEL: &str = "Remove my old public note";

pub struct SettingsScreen {
    t: f32,
    toast: Option<(String, f32)>,
    pairing: PairingDriver,
    /// Scroll the CONTACTS card into view on the next frame (the Friends
    /// "Contacts" tile, the lobby sheet).
    scroll_to_contacts: bool,
    /// Scroll the RELAYS card's bottom into view on the next frame (screenshots, layout tests).
    scroll_to_relays: bool,
    scroll_to_saved: bool,
    public_profile: PublicProfileAccess,
    /// Seconds the CONTACTS card is still highlighted.
    highlight: f32,
    sign_out_armed: f32,
    press: f32,
    /// What is typed in the "Add a relay" field.
    relay_input: String,
    /// Signed out: the name nearby players see.
    name: NameField,
    /// The "using defaults" notice has been toasted (once per time it appears).
    notice_shown: bool,
    /// The Last crash card: the newest report's title and how many are kept
    /// (`Some(None)`: none). Read once, when the screen first draws.
    crash: Option<Option<(String, usize)>>,
    /// The colour picker, while it is open (Back or Cancel closes it without saving).
    picker: Option<ColourPicker>,
    editing_saved: Option<Style>,
    remove_saved: Option<Style>,
}

impl SettingsScreen {
    /// The message on screen now (tests).
    pub fn toast_text(&self) -> Option<&str> {
        self.toast.as_ref().map(|(m, _)| m.as_str())
    }
}

impl Default for SettingsScreen {
    fn default() -> Self {
        Self::new()
    }
}

impl SettingsScreen {
    pub fn new() -> SettingsScreen {
        SettingsScreen {
            t: 0.0,
            toast: None,
            pairing: PairingDriver::new(),
            scroll_to_contacts: false,
            scroll_to_relays: false,
            scroll_to_saved: false,
            public_profile: PublicProfileAccess::once(),
            highlight: 0.0,
            sign_out_armed: 0.0,
            press: 0.0,
            relay_input: String::new(),
            name: NameField::default(),
            notice_shown: false,
            crash: None,
            picker: None,
            editing_saved: None,
            remove_saved: None,
        }
    }

    /// Settings with the colour picker already open on `style` (screenshots).
    pub fn with_picker(mut self, style: Style) -> SettingsScreen {
        self.picker = Some(ColourPicker::new(style));
        self
    }

    pub fn at_saved_colours() -> Self {
        let mut screen = Self::new();
        screen.scroll_to_saved = true;
        screen
    }

    /// Whether the colour picker is open (tests).
    pub fn picker_open(&self) -> bool {
        self.picker.is_some()
    }

    /// The open colour picker (tests).
    pub fn picker_mut(&mut self) -> Option<&mut ColourPicker> {
        self.picker.as_mut()
    }

    /// Type into the relay field (tests).
    pub fn set_relay_input(&mut self, text: &str) {
        self.relay_input = text.to_string();
    }

    /// What the relay field holds (tests).
    pub fn relay_input(&self) -> &str {
        &self.relay_input
    }

    /// Settings opened on the CONTACTS card: scrolled to it, and lit for a moment.
    pub fn at_contacts() -> SettingsScreen {
        let mut s = SettingsScreen::new();
        s.scroll_to_contacts = true;
        s.highlight = CONTACTS_HIGHLIGHT_SECS;
        s
    }

    /// Settings scrolled down to the end of the RELAYS card (screenshots, layout tests).
    pub fn at_relays() -> SettingsScreen {
        let mut s = SettingsScreen::new();
        s.scroll_to_relays = true;
        s
    }

    /// The public-profile line (tests).
    pub fn profile_label(&self) -> &str {
        self.public_profile.label()
    }

    /// The pairing card's state (tests).
    pub fn pair_state(&self) -> Option<&PairState> {
        self.pairing.state.as_ref()
    }

    /// The CONTACTS card is waiting to be scrolled into view, or is still lit (tests).
    pub fn contacts_focus(&self) -> (bool, f32) {
        (self.scroll_to_contacts, self.highlight)
    }

    fn say(&mut self, msg: impl Into<String>, secs: f32) {
        self.toast = Some((msg.into(), secs));
    }

    pub fn act(&mut self, a: SettingsAction, ctx: &mut Ctx) -> Transition {
        match a {
            SettingsAction::CheckPublicProfile => self.public_profile.check_or_connect(ctx),
            SettingsAction::CancelPublicProfile => self.public_profile.cancel(ctx.time),
            SettingsAction::OpenPublicProfileRequest => self.public_profile.open_pending(ctx),
            SettingsAction::ReconnectPublicProfile => self.public_profile.reconnect(ctx),
            SettingsAction::Back => {
                ctx.profile.save(ctx.data_dir);
                self.cancel_unconfirmed_pairing();
                return Transition::To(Box::new(HomeScreen::new()));
            }
            SettingsAction::SignOut => {
                if self.sign_out_armed <= 0.0 {
                    self.sign_out_armed = 3.0;
                    self.say("Tap Sign out again to confirm.", 3.0);
                } else {
                    self.sign_out_armed = 0.0;
                    ctx.online.sign_out();
                    if !self.show_sign_out_outcome(ctx) {
                        self.say("Signed out.", 2.4);
                    }
                }
            }
            SettingsAction::CheckUpdates => ctx.online.updates.check_now(),
            SettingsAction::InstallUpdate => {
                if let Err(notice) = ctx.online.updates.install(&mut *ctx.online.platform) {
                    self.say(notice, 3.2);
                }
            }
            SettingsAction::CancelUpdate => ctx.online.updates.cancel_install(&mut *ctx.online.platform),
            SettingsAction::SignIn => return Transition::To(Box::new(SignInScreen::welcome(After::Settings))),
            SettingsAction::AskOnline => {
                return Transition::To(Box::new(super::play_online::PlayOnlineScreen::new(super::play_online::Return::Settings)));
            }
            SettingsAction::Color(c) => {
                ctx.profile.set_style(Style::palette(c % 8));
                ctx.profile.save(ctx.data_dir);
            }
            SettingsAction::OpenPicker => {
                self.editing_saved = None;
                self.picker = Some(ColourPicker::new(ctx.profile.style));
            }
            SettingsAction::SetStyle(st) => {
                if let Some(original) = self.editing_saved.take() {
                    if ctx.profile.replace_saved_style(original, st) && ctx.profile.style == original {
                        ctx.profile.set_style(st);
                    }
                } else {
                    ctx.profile.set_style(st);
                    ctx.profile.remember_style(st);
                }
                ctx.profile.save(ctx.data_dir);
                self.picker = None;
            }
            SettingsAction::EditSaved(i) => {
                if let Some(st) = ctx.profile.saved_styles.get(i).copied() {
                    self.editing_saved = Some(st);
                    self.remove_saved = None;
                    self.picker = Some(ColourPicker::new(st));
                }
            }
            SettingsAction::AskRemoveSaved(i) => self.remove_saved = ctx.profile.saved_styles.get(i).copied(),
            SettingsAction::CancelRemoveSaved => self.remove_saved = None,
            SettingsAction::WearSaved(i) => {
                if let Some(st) = ctx.profile.saved_styles.get(i).copied() {
                    ctx.profile.set_style(st);
                    ctx.profile.save(ctx.data_dir);
                }
            }
            SettingsAction::ForgetSaved(i) => {
                self.remove_saved = None;
                if let Some(st) = ctx.profile.saved_styles.get(i).copied() {
                    ctx.profile.forget_style(st);
                    ctx.profile.save(ctx.data_dir);
                    self.say("Colour forgotten.", 2.0);
                }
            }
            SettingsAction::ConnectContacts => {
                if let Err(e) = self.pairing.start(ctx.online) {
                    self.say(e, 3.0);
                }
            }
            SettingsAction::OpenPairingLink => {
                if let Err(e) = self.pairing.open_link(&mut *ctx.online.platform, crate::platform::TOUCH_PLATFORM, crate::online::persona::unix_now()) {
                    self.say(e, 3.0);
                }
            }
            SettingsAction::ConfirmPairing => self.pairing.confirm(),
            SettingsAction::CancelPairing => self.pairing.cancel(),
            SettingsAction::RefreshContacts => {
                ctx.online.refresh_contacts_now();
                self.say("Refreshing contacts…", 1.6);
            }
            SettingsAction::RemoveOldNote => {
                if !ctx.online.signed_in() {
                    self.say("Sign in first.", 2.0);
                } else if ctx.online.has_old_public_note() {
                    ctx.online.remove_old_public_note();
                }
            }
            SettingsAction::Music(v) => {
                ctx.profile.music_volume = v.clamp(0.0, 1.0);
                ctx.audio.set_volumes(ctx.profile.music_volume, ctx.profile.effects_volume);
            }
            SettingsAction::Effects(v) => {
                ctx.profile.effects_volume = v.clamp(0.0, 1.0);
                ctx.audio.set_volumes(ctx.profile.music_volume, ctx.profile.effects_volume);
            }
            SettingsAction::Haptics(on) => {
                ctx.profile.haptics = on;
                ctx.haptics.set_enabled(on);
                if on {
                    ctx.haptics.pulse(crate::haptics::Pulse::Fire);
                }
                ctx.profile.save(ctx.data_dir);
            }
            SettingsAction::ThumbOffset => return Transition::To(Box::new(super::calibrate::CalibrateScreen::new(ctx.profile.grip()))),
            SettingsAction::RemoveRelay(i) => {
                if ctx.profile.relays.len() <= 1 {
                    self.say("Keep at least one relay.", 2.0);
                } else if i < ctx.profile.relays.len() {
                    ctx.profile.relays.remove(i);
                    ctx.online.set_relays(ctx.profile.relays.clone());
                    ctx.profile.save(ctx.data_dir);
                }
            }
            SettingsAction::MoveRelay(i, up) => {
                if crate::platform::data_dir::move_relay(&mut ctx.profile.relays, i, up) {
                    log::info!("relays: moved #{} {}", i + 1, if up { "up" } else { "down" });
                    ctx.online.set_relays(ctx.profile.relays.clone());
                    ctx.profile.save(ctx.data_dir);
                }
            }
            SettingsAction::ShowRelayHealth(i) => {
                if let Some(url) = ctx.profile.relays.get(i) {
                    let line = relay_health_line(url, &ctx.online.relay_view(url));
                    self.say(line, 3.6);
                }
            }
            SettingsAction::AddRelay => {
                match crate::platform::data_dir::add_relay(&mut ctx.profile.relays, &self.relay_input) {
                    Ok(url) => {
                        ctx.online.set_relays(ctx.profile.relays.clone());
                        ctx.profile.save(ctx.data_dir);
                        self.relay_input.clear();
                        log::info!("relays: added one ({} now)", ctx.profile.relays.len());
                        self.say(format!("Added {}.", url.trim_start_matches("wss://")), 2.0);
                    }
                    Err(e) => self.say(e, 3.2),
                }
            }
            SettingsAction::PasteRelay => match ctx.online.platform.read_clipboard() {
                Some(t) if !t.trim().is_empty() => self.relay_input = t.trim().chars().take(200).collect(),
                _ => self.say("Nothing to paste.", 1.8),
            },
            SettingsAction::RestoreRelays => {
                ctx.profile.relays = default_relays();
                ctx.online.set_relays(ctx.profile.relays.clone());
                ctx.profile.save(ctx.data_dir);
                self.say("Default relays restored.", 2.0);
            }
            SettingsAction::DevPanel => return Transition::To(Box::new(DevPanelScreen::new())),
            SettingsAction::MoreGames => return Transition::To(Box::new(super::more_games::MoreGamesScreen::new(super::more_games::Return::Settings))),
            SettingsAction::CopyCrash => {
                let dir = crate::platform::crash::dir_for(ctx.data_dir);
                match crate::platform::crash::copy_text_in(&dir) {
                    Some(text) => match ctx.online.platform.copy_text(&text) {
                        Ok(()) => self.say("Crash report copied.", 2.0),
                        Err(e) => self.say(e, 2.4),
                    },
                    None => self.crash = Some(None),
                }
            }
            SettingsAction::ClearCrash => {
                crate::platform::crash::clear_in(&crate::platform::crash::dir_for(ctx.data_dir));
                self.crash = Some(None);
                self.say("Crash reports cleared.", 1.8);
            }
            SettingsAction::CopyTouchLog => {
                let text = ctx.thumbs.touch_log();
                match ctx.online.platform.copy_text(&text) {
                    Ok(()) => self.say("Touch log copied", 2.0),
                    Err(e) => self.say(e, 2.4),
                }
            }
        }
        Transition::None
    }

    /// Say what the last sign-out managed. True when nobody was signed in to
    /// sign out (the sign-out did not start).
    fn show_sign_out_outcome(&mut self, ctx: &mut Ctx) -> bool {
        let Some(out) = ctx.online.take_sign_out_outcome() else { return false };
        if !out.signed_out {
            self.say("You're not signed in.", 3.0);
            return true;
        }
        match out.friend_links_dropped {
            0 => self.say("Signed out.", 2.4),
            1 => self.say("Signed out. Your friend link no longer works.", 3.6),
            n => self.say(format!("Signed out. Your {n} friend links no longer work."), 3.6),
        }
        false
    }

    /// Leaving before Continue abandons the pairing; after Continue the
    /// first sync is left to finish.
    fn cancel_unconfirmed_pairing(&mut self) {
        self.pairing.cancel_unconfirmed();
    }

    fn poll_pairing(&mut self, ctx: &mut Ctx) {
        let touch = crate::platform::TOUCH_PLATFORM;
        if let Some(msg) = self.pairing.poll(&mut *ctx.online.platform, touch, crate::online::persona::unix_now()) {
            self.say(msg, 4.0);
        }
    }
}

/// A horizontal volume slider. Returns the new value while dragged.
fn slider(ui: &mut egui::Ui, r: egui::Rect, id: &str, value: f32, col: Color32) -> Option<f32> {
    let resp = ui.interact(r, ui.id().with(id), egui::Sense::click_and_drag());
    let p = ui.painter();
    let track = egui::Rect::from_center_size(r.center(), egui::vec2(r.width() - 16.0, 6.0));
    p.rect_filled(track, 3.0, theme::PANEL_EDGE);
    let fill = egui::Rect::from_min_max(track.min, Pos2::new(track.min.x + track.width() * value, track.max.y));
    p.rect_filled(fill, 3.0, col);
    let knob = Pos2::new(track.min.x + track.width() * value, track.center().y);
    p.circle_filled(knob, if resp.dragged() { 12.0 } else { 10.0 }, theme::TEXT);
    p.circle_stroke(knob, 10.0, Stroke::new(2.0_f32, col));
    if resp.dragged() || resp.clicked() {
        if let Some(pos) = resp.interact_pointer_pos() {
            return Some(((pos.x - track.min.x) / track.width()).clamp(0.0, 1.0));
        }
    }
    None
}

fn update_tone(t: UpdateTone) -> Color32 {
    match t {
        UpdateTone::Dim => theme::TEXT_DIM,
        UpdateTone::Accent => theme::ACCENT,
        UpdateTone::Gold => theme::GOLD,
        UpdateTone::Danger => theme::DANGER,
    }
}

/// The UPDATES card: what is installed, where the check stands, the release
/// notes when one is on offer, download progress, and the two buttons.
fn update_card(ui: &mut egui::Ui, row: &impl Fn(&mut egui::Ui, f32) -> egui::Rect, cw: f32, v: &UpdateView, t: f32, act: &mut Option<SettingsAction>) {
    let tone = update_tone(v.tone);
    let inner_w = cw - 36.0;
    let status_g = ui.painter().layout(v.status.clone(), theme::body(13.5), tone, inner_w);
    let notes_g = v.offer.as_ref().filter(|o| !o.notes.is_empty()).map(|o| ui.painter().layout(o.notes.clone(), theme::body(12.5), theme::TEXT_DIM, inner_w));
    let mut h = 18.0 + 22.0 + 8.0 + status_g.size().y + 14.0;
    if let Some(g) = &notes_g {
        h += g.size().y + 8.0;
    }
    if v.progress.is_some() {
        h += 14.0;
    }
    h += if v.offer.is_some() { 44.0 + 10.0 } else { 0.0 } + 44.0 + 10.0 + 44.0 + 16.0;
    let r = row(ui, h);
    widgets::card(ui.painter(), r, if v.offer.is_some() { theme::ACCENT } else { theme::PANEL_EDGE });
    let x = r.min.x + 18.0;
    let mut y = r.min.y + 18.0;
    ui.painter().text(Pos2::new(x, y + 11.0), Align2::LEFT_CENTER, format!("Installed {}", v.installed), theme::ui_bold(15.0), theme::TEXT);
    if v.checking {
        widgets::spinner(ui.painter(), Pos2::new(r.max.x - 30.0, y + 11.0), 8.0, t, theme::ACCENT);
    }
    y += 22.0 + 8.0;
    let sh = status_g.size().y;
    ui.painter().galley(Pos2::new(x, y), status_g, tone);
    y += sh + 14.0;
    if let Some(g) = notes_g {
        let gh = g.size().y;
        ui.painter().galley(Pos2::new(x, y - 6.0), g, theme::TEXT_DIM);
        y += gh + 8.0 - 6.0;
    }
    if let Some(p) = v.progress {
        let track = egui::Rect::from_min_size(Pos2::new(x, y - 4.0), egui::vec2(inner_w, 6.0));
        ui.painter().rect_filled(track, 3.0, theme::PANEL_EDGE);
        ui.painter().rect_filled(egui::Rect::from_min_size(track.min, egui::vec2(track.width() * p, 6.0)), 3.0, theme::ACCENT);
        y += 14.0;
    }
    let w = inner_w;
    if let Some(o) = &v.offer {
        let b = egui::Rect::from_min_size(Pos2::new(x, y), egui::vec2(w, 44.0));
        if v.downloading {
            if widgets::neon_button(ui, b, "update-cancel", "Cancel download", None, ButtonStyle::Ghost, true).clicked() {
                *act = Some(SettingsAction::CancelUpdate);
            }
        } else if widgets::neon_button(ui, b, "update-install", &format!("Update to v{}", o.version), None, ButtonStyle::Primary(theme::ACCENT), v.can_install).clicked() {
            *act = Some(SettingsAction::InstallUpdate);
        }
        y += 44.0 + 10.0;
    }
    let b = egui::Rect::from_min_size(Pos2::new(x, y), egui::vec2(w, 44.0));
    if widgets::neon_button(ui, b, "update-check", "Check for updates", None, ButtonStyle::Ghost, v.can_check).clicked() {
        *act = Some(SettingsAction::CheckUpdates);
    }
    // The other kit games: get, open or update them (its own lookup runs when it opens).
    let b = egui::Rect::from_min_size(Pos2::new(x, y + 44.0 + 10.0), egui::vec2(w, 44.0));
    if widgets::neon_button(ui, b, "update-more-games", "More games", None, ButtonStyle::Ghost, true).clicked() {
        *act = Some(SettingsAction::MoreGames);
    }
}

impl Screen for SettingsScreen {
    fn back(&mut self, ctx: &mut Ctx) -> Transition {
        // Back is Cancel while the colour picker is open.
        if self.picker.take().is_some() {
            self.editing_saved = None;
            return Transition::None;
        }
        if self.remove_saved.take().is_some() {
            return Transition::None;
        }
        self.act(SettingsAction::Back, ctx)
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::Settings
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        self.public_profile.refresh(ctx);
        self.t += ctx.dt;
        self.sign_out_armed = (self.sign_out_armed - ctx.dt).max(0.0);
        ctx.thumbs.take_taps();
        if let Some((_, left)) = self.toast.as_mut() {
            *left -= ctx.dt;
            if *left <= 0.0 {
                self.toast = None;
            }
        }
        self.highlight = (self.highlight - ctx.dt).max(0.0);
        if let Some(pk) = self.picker.as_mut() {
            pk.tick(ctx.dt);
        }
        self.poll_pairing(ctx);
        self.show_sign_out_outcome(ctx);
        Transition::None
    }

    fn draw(&mut self, _ctx: &Ctx, _canvas: &mut Canvas) {}

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let vp = ctx.viewport;
        let w = vp.screen.x;
        let h = vp.screen.y;
        let mut act: Option<SettingsAction> = None;
        let top = vp.insets.top;
        let p = egui.layer_painter(egui::LayerId::background());
        widgets::spaced_text(&p, Pos2::new(w * 0.5 + 24.0, top + 25.0), "SETTINGS", theme::title(22.0), theme::TEXT, 2.5);

        let signed_in = ctx.online.signed_in();
        let name = ctx.online.display_name();
        let npub = ctx.online.persona().map(|pk| crate::online::persona::short_npub(&pk));
        let verified = ctx.online.ready_for_online();
        let can_verify = ctx.online.can_verify();
        // No bunker: online play rests on My Signet's approval (Play online).
        let allowed_until = ctx.online.online_allowed_until();
        let renewal_due = ctx.online.permission_renewal_due();
        let approval_ended = ctx.online.online_approval_ended();
        let old_note = ctx.online.has_old_public_note();
        let removal = ctx.online.removal_status();
        let has_grant = ctx.online.has_contacts_grant();
        let n_contacts = ctx.online.contacts().len();
        let syncing = ctx.online.contacts_syncing();
        let relays = ctx.profile.relays.clone();
        let relay_views: Vec<decented_relays::RelayView> = relays.iter().map(|u| ctx.online.relay_view(u)).collect();
        let relay_notice = ctx.online.relay_notice();
        if relay_notice.is_some() && !self.notice_shown {
            self.say(decented_relays::FALLBACK_NOTICE, 4.0);
        }
        self.notice_shown = relay_notice.is_some();
        let (music, effects, haptics, my_color) = (ctx.profile.music_volume, ctx.profile.effects_volume, ctx.profile.haptics, ctx.profile.style);
        let saved_styles = ctx.profile.saved_styles.clone();
        let thumb_line = super::calibrate::summary(ctx.profile.grip());
        let upd = ctx.online.updates.view(nostr_release_kit::updater::unix_now());
        let pair_state = self.pairing.state.clone();
        let pair_uri = self.pairing.qr_uri();
        let highlight = self.highlight;
        let mut scroll_to_contacts = std::mem::take(&mut self.scroll_to_contacts);
        let mut relay_input = std::mem::take(&mut self.relay_input);
        let mut name_input = std::mem::take(&mut self.name);
        let profile_name = ctx.profile.name.clone();
        let mut typed_name: Option<String> = None;
        let mut scroll_to_relays = std::mem::take(&mut self.scroll_to_relays);
        let mut scroll_to_saved = std::mem::take(&mut self.scroll_to_saved);
        let armed = self.sign_out_armed > 0.0;
        let t = self.t;
        let mut pressing = false;
        let crash = self.crash.get_or_insert_with(|| crate::platform::crash::summary_in(&crate::platform::crash::dir_for(ctx.data_dir))).clone();

        widgets::screen_area(egui, "settings-top", |ui| {
            if widgets::back_button(ui, &vp, "‹ Back") {
                act = Some(SettingsAction::Back);
            }
        });
        let body = egui::Rect::from_min_max(Pos2::new(0.0, top + 56.0), Pos2::new(w, h));
        widgets::scroll_region(egui, "settings-body", body, |ui| {
            {
                let cw = w - 32.0;
                let x0 = 16.0;
                let row = |ui: &mut egui::Ui, h: f32| -> egui::Rect {
                    let (r, _) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
                    egui::Rect::from_min_size(Pos2::new(r.min.x + x0, r.min.y), egui::vec2(cw, h))
                };
                let label = |ui: &mut egui::Ui, text: &str| {
                    let (r, _) = ui.allocate_exact_size(egui::vec2(w, 34.0), egui::Sense::hover());
                    widgets::section(ui.painter(), Pos2::new(r.min.x + x0 + 4.0, r.center().y + 6.0), text);
                };

                // ── Last crash (only while a report is kept) ──
                if let Some((title, n)) = &crash {
                    label(ui, "LAST CRASH");
                    let r = row(ui, 116.0);
                    widgets::card(ui.painter(), r, theme::DANGER);
                    let shown = widgets::fit_text(ui.painter(), title, theme::ui_bold(15.0), cw - 36.0);
                    ui.painter().text(Pos2::new(r.min.x + 18.0, r.min.y + 22.0), Align2::LEFT_CENTER, shown, theme::ui_bold(15.0), theme::TEXT);
                    let note = if *n > 1 { format!("{n} reports kept. {CRASH_NOTE}") } else { CRASH_NOTE.to_string() };
                    widgets::text_choice(ui.painter(), Pos2::new(r.min.x + 18.0, r.min.y + 46.0), &[&note, CRASH_NOTE], theme::body(12.5), theme::TEXT_DIM, cw - 36.0);
                    let bw = (cw - 18.0 * 2.0 - 12.0) / 2.0;
                    let b1 = egui::Rect::from_min_size(Pos2::new(r.min.x + 18.0, r.max.y - 50.0), egui::vec2(bw, 38.0));
                    let b2 = egui::Rect::from_min_size(Pos2::new(b1.max.x + 12.0, b1.min.y), egui::vec2(bw, 38.0));
                    if widgets::neon_button(ui, b1, "crash-copy", "Copy report", None, ButtonStyle::Secondary(theme::ACCENT), true).clicked() {
                        act = Some(SettingsAction::CopyCrash);
                    }
                    if widgets::neon_button(ui, b2, "crash-clear", "Clear", None, ButtonStyle::Ghost, true).clicked() {
                        act = Some(SettingsAction::ClearCrash);
                    }
                }

                // ── Touch log (always) ──
                label(ui, "TOUCH LOG");
                let note_g = ui.painter().layout(TOUCH_LOG_NOTE.to_string(), theme::body(12.5), theme::TEXT_DIM, cw - 36.0);
                let nh = note_g.size().y;
                let r = row(ui, 16.0 + nh + 14.0 + 44.0 + 16.0);
                widgets::card(ui.painter(), r, theme::PANEL_EDGE);
                ui.painter().galley(Pos2::new(r.min.x + 18.0, r.min.y + 16.0), note_g, theme::TEXT_DIM);
                let b = egui::Rect::from_min_size(Pos2::new(r.min.x + 18.0, r.min.y + 16.0 + nh + 14.0), egui::vec2(cw - 36.0, 44.0));
                if widgets::neon_button(ui, b, "touch-log-copy", "Copy touch log", None, ButtonStyle::Secondary(theme::ACCENT), true).clicked() {
                    act = Some(SettingsAction::CopyTouchLog);
                }

                // ── Persona ──
                label(ui, "PROFILE");
                let r = row(ui, if signed_in { 118.0 } else { 92.0 + name_field::HEIGHT + 14.0 });
                // Signed out, the name others see nearby goes under the rest.
                let cy = if signed_in { r.center().y } else { r.min.y + 46.0 };
                widgets::card(ui.painter(), r, theme::PANEL_EDGE);
                let orb = Pos2::new(r.min.x + 40.0, cy);
                widgets::style_disc(ui.painter(), orb, 22.0, &my_color);
                widgets::style_ring(ui.painter(), orb, 26.0, 1.5, &my_color, 0.6);
                let initial: String = name.as_deref().and_then(|n| n.chars().next()).map(|c| c.to_uppercase().collect()).unwrap_or_else(|| "?".into());
                ui.painter().text(orb + egui::vec2(0.0, 1.0), Align2::CENTER_CENTER, initial, theme::stat(20.0), Color32::from_rgb(6, 10, 24));
                if signed_in {
                    let nm = super::home::fit_text(ui.painter(), name.as_deref().unwrap_or("…"), theme::ui_bold(18.0), cw - 210.0);
                    let tr = ui.painter().text(Pos2::new(r.min.x + 76.0, r.center().y - 30.0), Align2::LEFT_CENTER, nm, theme::ui_bold(18.0), theme::TEXT);
                    if verified {
                        widgets::verified_mark(ui.painter(), Pos2::new(tr.max.x + 11.0, tr.center().y), 7.0);
                    }
                    // Who this is, by key: always shown, so a persona that isn't
                    // yours is easy to spot.
                    ui.painter().text(Pos2::new(r.min.x + 76.0, r.center().y - 7.0), Align2::LEFT_CENTER, npub.clone().unwrap_or_default(), theme::body(13.0), theme::TEXT_DIM);
                    if !verified && can_verify {
                        let note = crate::online::CONFIRM_TO_PLAY;
                        let room = cw - 76.0 - 16.0;
                        let shown = super::home::fit_text(ui.painter(), note, theme::body(12.5), room);
                        ui.painter().text(Pos2::new(r.min.x + 76.0, r.center().y + 15.0), Align2::LEFT_CENTER, shown, theme::body(12.5), theme::GOLD);
                    }
                    let link = if armed { "Tap Sign out again to confirm" } else { "Not you? Sign out" };
                    let lw = ui.painter().layout_no_wrap(link.to_string(), theme::ui_medium(13.0), theme::ACCENT).size().x;
                    if super::signin::text_link(ui, Pos2::new(r.min.x + 76.0 + lw * 0.5, r.max.y - 18.0), link) {
                        act = Some(SettingsAction::SignOut);
                    }
                    let b = egui::Rect::from_center_size(Pos2::new(r.max.x - 66.0, r.center().y), egui::vec2(108.0, 42.0));
                    let (lab, style) = if armed { ("Sign out?", ButtonStyle::Secondary(theme::DANGER)) } else { ("Sign out", ButtonStyle::Ghost) };
                    if widgets::neon_button(ui, b, "signout", lab, None, style, true).clicked() {
                        act = Some(SettingsAction::SignOut);
                    }
                } else {
                    let b = egui::Rect::from_center_size(Pos2::new(r.max.x - 66.0, cy), egui::vec2(108.0, 42.0));
                    let room = b.min.x - 8.0 - (r.min.x + 76.0);
                    let (font, line) = widgets::fit_line(ui.painter(), "Not signed in", theme::ui_bold, 18.0, 12.0, room);
                    ui.painter().text(Pos2::new(r.min.x + 76.0, cy - 11.0), Align2::LEFT_CENTER, line, font, theme::TEXT);
                    widgets::text_choice(ui.painter(), Pos2::new(r.min.x + 76.0, cy + 13.0), &["Online play needs My Signet", "Online needs My Signet", "Needs My Signet", "To play online"], theme::body(13.0), theme::TEXT_DIM, room);
                    if widgets::neon_button(ui, b, "signin", "Sign in", None, ButtonStyle::Primary(theme::ACCENT), true).clicked() {
                        act = Some(SettingsAction::SignIn);
                    }
                    let field = egui::Rect::from_min_max(Pos2::new(r.min.x + 16.0, r.max.y - 14.0 - name_field::HEIGHT), Pos2::new(r.max.x - 16.0, r.max.y - 14.0));
                    typed_name = name_input.show(ui, field, &profile_name);
                }

                // ── Online play, with no bunker: the approval and its date ──
                if signed_in && !can_verify {
                    let r = row(ui, 60.0);
                    widgets::card(ui.painter(), r, theme::PANEL_EDGE);
                    let b = egui::Rect::from_center_size(Pos2::new(r.max.x - 66.0, r.center().y), egui::vec2(108.0, 40.0));
                    let (line, button) = match allowed_until {
                        Some(u) => (format!("Online play allowed until {}", crate::util::date_label(u)), renewal_due.then_some("Ask again")),
                        None if approval_ended => ("Online play has ended".to_string(), Some("Ask again")),
                        None => ("Not allowed yet".to_string(), Some("Ask")),
                    };
                    let room = if button.is_some() { b.min.x - 8.0 - (r.min.x + 16.0) } else { cw - 32.0 };
                    let shown = super::home::fit_text(ui.painter(), &line, theme::body(13.5), room);
                    ui.painter().text(Pos2::new(r.min.x + 16.0, r.center().y), Align2::LEFT_CENTER, shown, theme::body(13.5), if allowed_until.is_some() { theme::TEXT } else { theme::GOLD });
                    if let Some(label) = button {
                        if widgets::neon_button(ui, b, "ask-online", label, None, ButtonStyle::Secondary(theme::ACCENT), true).clicked() {
                            act = Some(SettingsAction::AskOnline);
                        }
                    }
                }

                // ── Colour ──
                if signed_in {
                    label(ui, "PROFILE STATUS");
                    let r = row(ui, 80.0);
                    widgets::card(ui.painter(), r, theme::PANEL_EDGE);
                    let b = egui::Rect::from_min_size(Pos2::new(r.max.x - 116.0, r.min.y + 18.0), egui::vec2(104.0, 44.0));
                    widgets::text_choice(ui.painter(), Pos2::new(r.min.x + 12.0, r.min.y + 27.0), &[self.public_profile.label()], theme::body(13.0), theme::TEXT, b.min.x - r.min.x - 22.0);
                    widgets::text_choice(ui.painter(), Pos2::new(r.min.x + 12.0, r.min.y + 53.0), &["Read-only check", "Read only"], theme::body(11.5), theme::TEXT_DIM, b.min.x - r.min.x - 22.0);
                    let busy = self.public_profile.busy();
                    let action = if busy {
                        "Cancel"
                    } else if self.public_profile.has_result() {
                        "Check again"
                    } else {
                        "Check status"
                    };
                    if widgets::neon_button(ui, b, "profile-status", action, None, ButtonStyle::Ghost, true).clicked() { act = Some(if busy { SettingsAction::CancelPublicProfile } else { SettingsAction::CheckPublicProfile }); }
                    if self.public_profile.can_reopen() {
                        let r = row(ui, 56.0);
                        let b = r.shrink2(egui::vec2(12.0, 6.0));
                        if widgets::neon_button(ui, b, "profile-status-open", "Open My Signet", None, ButtonStyle::Ghost, true).clicked() { act = Some(SettingsAction::OpenPublicProfileRequest); }
                        let r = row(ui, 66.0);
                        widgets::centered_text(ui.painter(), r.center().x, r.min.y + 6.0, self.public_profile.pending_help(), theme::body(12.0), theme::TEXT_DIM, r.width() - 24.0);
                    }
                    if self.public_profile.needs_reconnect() {
                        let r = row(ui, 56.0);
                        let b = r.shrink2(egui::vec2(12.0, 6.0));
                        if widgets::neon_button(ui, b, "profile-status-reconnect", "Reconnect My Signet", None, ButtonStyle::Ghost, true).clicked() { act = Some(SettingsAction::ReconnectPublicProfile); }
                    }
                    if let Some(message) = &self.public_profile.message {
                        let r = row(ui, 62.0);
                        widgets::centered_text(ui.painter(), r.center().x, r.min.y + 6.0, message, theme::body(12.0), theme::TEXT_DIM, r.width() - 24.0);
                    }
                }
                label(ui, "COLOUR");
                let r = row(ui, 56.0);
                // The eight quick picks, then Custom (a wheel; it wears your own style when that is not one of the eight).
                let n = 9.0;
                let step = r.width() / n;
                let base = (step * 0.38).min(14.0);
                let custom_now = !(0..8u8).any(|i| Style::palette(i) == my_color);
                for i in 0..9u8 {
                    let c = Pos2::new(r.min.x + step * (i as f32 + 0.5), r.center().y);
                    let sel = if i < 8 { Style::palette(i) == my_color } else { custom_now };
                    let resp = ui.interact(egui::Rect::from_center_size(c, egui::vec2(step, 52.0)), ui.id().with(("col", i)), egui::Sense::click());
                    let rad = if sel { base * 1.2 } else { base };
                    if i < 8 {
                        let col = color::player_egui(i);
                        ui.painter().circle_filled(c, rad, col.gamma_multiply(if sel { 1.0 } else { 0.75 }));
                        if sel {
                            ui.painter().circle_stroke(c, base * 1.65, Stroke::new(2.0_f32, col));
                        }
                    } else if custom_now {
                        widgets::style_disc(ui.painter(), c, rad, &my_color);
                        widgets::style_ring(ui.painter(), c, base * 1.65, 2.0, &my_color, 1.0);
                    } else {
                        widgets::hue_wheel_dot(ui.painter(), c, rad * 0.95);
                    }
                    if resp.clicked() {
                        act = Some(if i < 8 { SettingsAction::Color(i) } else { SettingsAction::OpenPicker });
                    }
                }

                // Each saved combo has visible management controls.
                if !saved_styles.is_empty() {
                    label(ui, "SAVED");
                    for (i, st) in saved_styles.iter().enumerate().take(8) {
                        let r = row(ui, if self.remove_saved == Some(*st) { 84.0 } else { 60.0 });
                        if scroll_to_saved {
                            ui.scroll_to_rect(r, Some(egui::Align::Min));
                            scroll_to_saved = false;
                        }
                        let c = Pos2::new(r.min.x + 22.0, r.center().y);
                        let resp = ui.interact(egui::Rect::from_center_size(c, egui::vec2(44.0, 48.0)), ui.id().with(("saved", i)), egui::Sense::click());
                        let sel = *st == my_color;
                        widgets::style_disc(ui.painter(), c, 14.0, st);
                        if sel {
                            widgets::style_ring(ui.painter(), c, 19.0, 2.0, st, 1.0);
                        }
                        if resp.long_touched() || resp.secondary_clicked() {
                            act = Some(SettingsAction::AskRemoveSaved(i));
                        } else if resp.clicked() {
                            act = Some(SettingsAction::WearSaved(i));
                        }
                        if self.remove_saved == Some(*st) {
                            let x = r.min.x + 50.0;
                            let message = widgets::fit_text(ui.painter(), "Remove this colour?", theme::body(12.0), r.width() - 50.0);
                            ui.painter().text(Pos2::new(x, r.min.y + 7.0), Align2::LEFT_TOP, message, theme::body(12.0), theme::TEXT);
                            let width = (r.width() - 56.0) * 0.5;
                            for (j, (text, action)) in [("Remove", SettingsAction::ForgetSaved(i)), ("Keep", SettingsAction::CancelRemoveSaved)].into_iter().enumerate() {
                                let b = egui::Rect::from_min_size(Pos2::new(x + j as f32 * (width + 6.0), r.min.y + 31.0), egui::vec2(width, 44.0));
                                if widgets::neon_button(ui, b, &format!("saved-confirm-{i}-{j}"), text, None, ButtonStyle::Secondary(if j == 0 { theme::DANGER } else { theme::ACCENT }), true).clicked() {
                                    act = Some(action);
                                }
                            }
                        } else {
                            let width = (r.width() - 64.0) / 3.0;
                            for (j, (text, action)) in [("Wear", SettingsAction::WearSaved(i)), ("Edit", SettingsAction::EditSaved(i)), ("Remove", SettingsAction::AskRemoveSaved(i))].into_iter().enumerate() {
                                let b = egui::Rect::from_min_size(Pos2::new(r.min.x + 52.0 + j as f32 * (width + 6.0), r.center().y - 22.0), egui::vec2(width, 44.0));
                                if widgets::neon_button(ui, b, &format!("saved-action-{i}-{j}"), text, None, ButtonStyle::Ghost, true).clicked() {
                                    act = Some(action);
                                }
                            }
                        }
                    }
                }

                // ── Contacts ──
                label(ui, "CONTACTS");
                let pairing_h = match &pair_state {
                    Some(PairState::Starting) | Some(PairState::Awaiting) => 330.0,
                    Some(PairState::Code(_)) => 236.0,
                    Some(_) => 110.0,
                    None => 84.0,
                };
                let r = row(ui, pairing_h);
                if scroll_to_contacts {
                    // Section label and card together, at the top of the page.
                    ui.scroll_to_rect(r.expand2(egui::vec2(0.0, 18.0)), Some(egui::Align::TOP));
                    scroll_to_contacts = false;
                }
                if highlight > 0.0 {
                    let a = (highlight / CONTACTS_HIGHLIGHT_SECS).min(1.0);
                    let pulse = 0.65 + 0.35 * (t * 9.0).sin();
                    ui.painter().rect_filled(r.expand(4.0), 20.0, theme::ACCENT.gamma_multiply(0.16 * a * pulse));
                    widgets::card(ui.painter(), r, theme::ACCENT.gamma_multiply(0.45 + 0.55 * a));
                } else {
                    widgets::card(ui.painter(), r, theme::PANEL_EDGE);
                }
                match &pair_state {
                    None => {
                        let (head, sub) = if has_grant {
                            (format!("{n_contacts} contacts"), if syncing { "Syncing with My Signet…".to_string() } else { "From your My Signet contacts".to_string() })
                        } else {
                            ("Connect contacts".to_string(), "See your contacts in Friends".to_string())
                        };
                        let b = egui::Rect::from_center_size(Pos2::new(r.max.x - 66.0, r.center().y), egui::vec2(108.0, 42.0));
                        let room = b.min.x - 8.0 - (r.min.x + 18.0);
                        widgets::text_choice(ui.painter(), Pos2::new(r.min.x + 18.0, r.center().y - 11.0), &[&head], theme::ui_bold(17.0), theme::TEXT, room);
                        let short = if sub.starts_with("See your") { "Contacts in Friends" } else { sub.as_str() };
                        widgets::text_choice(ui.painter(), Pos2::new(r.min.x + 18.0, r.center().y + 13.0), &[sub.as_str(), short], theme::body(13.0), theme::TEXT_DIM, room);
                        if has_grant {
                            if widgets::neon_button(ui, b, "refresh", "Refresh", None, ButtonStyle::Ghost, !syncing).clicked() {
                                act = Some(SettingsAction::RefreshContacts);
                            }
                        } else if widgets::neon_button(ui, b, "connect", "Connect", None, ButtonStyle::Secondary(theme::ACCENT), signed_in).clicked() {
                            act = Some(SettingsAction::ConnectContacts);
                        }
                    }
                    Some(PairState::Starting) | Some(PairState::Awaiting) => {
                        let waiting = matches!(pair_state, Some(PairState::Awaiting));
                        ui.painter().text(Pos2::new(r.min.x + 18.0, r.min.y + 26.0), Align2::LEFT_CENTER, "Approve in My Signet", theme::ui_bold(17.0), theme::TEXT);
                        ui.painter().text(Pos2::new(r.min.x + 18.0, r.min.y + 48.0), Align2::LEFT_CENTER, "Scan, or open My Signet, then come back here", theme::body(13.0), theme::TEXT_DIM);
                        let q = egui::Rect::from_center_size(Pos2::new(r.center().x, r.min.y + 160.0), egui::vec2(170.0, 170.0));
                        match &pair_uri {
                            Some(u) if waiting => {
                                widgets::qr(ui.painter(), q, u);
                            }
                            _ => widgets::spinner(ui.painter(), q.center(), 18.0, t, theme::ACCENT),
                        }
                        let half = (cw - 48.0) * 0.5;
                        let b1 = egui::Rect::from_min_size(Pos2::new(r.min.x + 16.0, r.max.y - 62.0), egui::vec2(half, 46.0));
                        let b2 = egui::Rect::from_min_size(Pos2::new(r.max.x - 16.0 - half, r.max.y - 62.0), egui::vec2(half, 46.0));
                        let open = if crate::platform::TOUCH_PLATFORM { "Open My Signet" } else { "Open web My Signet" };
                        if widgets::neon_button(ui, b1, "pair-open", open, None, ButtonStyle::Primary(theme::ACCENT), waiting).clicked() {
                            act = Some(SettingsAction::OpenPairingLink);
                        }
                        if widgets::neon_button(ui, b2, "pair-cancel", "Cancel", None, ButtonStyle::Ghost, true).clicked() {
                            act = Some(SettingsAction::CancelPairing);
                        }
                    }
                    Some(PairState::Code(code)) => {
                        ui.painter().text(Pos2::new(r.min.x + 18.0, r.min.y + 26.0), Align2::LEFT_CENTER, "Type this code into My Signet", theme::ui_bold(17.0), theme::TEXT);
                        ui.painter().text(Pos2::new(r.center().x, r.min.y + 80.0), Align2::CENTER_CENTER, code, theme::stat(36.0), theme::ACCENT);
                        widgets::centered_text(ui.painter(), r.center().x, r.min.y + 108.0, "Press Continue only after My Signet says the code matched.", theme::ui_medium(13.5), theme::GOLD, cw - 40.0);
                        let half = (cw - 48.0) * 0.5;
                        let b1 = egui::Rect::from_min_size(Pos2::new(r.min.x + 16.0, r.max.y - 62.0), egui::vec2(half, 46.0));
                        let b2 = egui::Rect::from_min_size(Pos2::new(r.max.x - 16.0 - half, r.max.y - 62.0), egui::vec2(half, 46.0));
                        if widgets::neon_button(ui, b1, "pair-ok", "Continue", None, ButtonStyle::Primary(theme::ACCENT), true).clicked() {
                            act = Some(SettingsAction::ConfirmPairing);
                        }
                        if widgets::neon_button(ui, b2, "pair-cancel", "Cancel", None, ButtonStyle::Ghost, true).clicked() {
                            act = Some(SettingsAction::CancelPairing);
                        }
                    }
                    Some(PairState::Syncing) => {
                        widgets::spinner(ui.painter(), Pos2::new(r.min.x + 32.0, r.center().y), 10.0, t, theme::ACCENT);
                        ui.painter().text(Pos2::new(r.min.x + 56.0, r.center().y), Align2::LEFT_CENTER, "Fetching your contacts…", theme::ui_bold(16.0), theme::TEXT);
                    }
                    Some(PairState::Done(msg)) | Some(PairState::Failed(msg)) => {
                        let ok = matches!(pair_state, Some(PairState::Done(_)));
                        let g = ui.painter().layout(msg.clone(), theme::ui_medium(15.0), if ok { theme::TEXT } else { theme::DANGER }, cw - 150.0);
                        ui.painter().galley(Pos2::new(r.min.x + 18.0, r.center().y - g.size().y * 0.5), g, theme::TEXT);
                        let b = egui::Rect::from_center_size(Pos2::new(r.max.x - 66.0, r.center().y), egui::vec2(108.0, 42.0));
                        if widgets::neon_button(ui, b, "pair-done", if ok { "Done" } else { "Try again" }, None, ButtonStyle::Ghost, true).clicked() {
                            act = Some(if ok { SettingsAction::CancelPairing } else { SettingsAction::ConnectContacts });
                        }
                    }
                }

                // ── Privacy ──
                label(ui, "PRIVACY");
                let note_g = ui.painter().layout(PRIVACY_NOTE.to_string(), theme::body(13.0), theme::TEXT_DIM, cw - 36.0);
                let removal_lines = removal.as_ref().map(|r| r.lines.clone()).unwrap_or_default();
                let lines_g = ui.painter().layout(removal_lines.join("\n"), theme::body(12.5), if removal.as_ref().is_some_and(|r| r.done) { theme::TEXT } else { theme::GOLD }, cw - 36.0);
                let show_row = old_note || removal.is_some();
                let mut h = 16.0 + note_g.size().y + 16.0;
                if show_row {
                    h += 52.0 + 12.0;
                    if !removal_lines.is_empty() {
                        h += lines_g.size().y + 12.0;
                    }
                }
                let r = row(ui, h);
                widgets::card(ui.painter(), r, theme::PANEL_EDGE);
                let nh = note_g.size().y;
                ui.painter().galley(Pos2::new(r.min.x + 18.0, r.min.y + 16.0), note_g, theme::TEXT_DIM);
                if show_row {
                    let mut y = r.min.y + 16.0 + nh + 16.0;
                    let busy = removal.as_ref().is_some_and(|r| r.busy);
                    let b = egui::Rect::from_min_size(Pos2::new(r.min.x + 18.0, y), egui::vec2(cw - 36.0, 48.0));
                    if busy {
                        widgets::spinner(ui.painter(), Pos2::new(b.min.x + 22.0, b.center().y), 9.0, t, theme::GOLD);
                        ui.painter().text(Pos2::new(b.min.x + 46.0, b.center().y), Align2::LEFT_CENTER, "Removing…", theme::ui_medium(14.0), theme::GOLD);
                    } else if old_note && widgets::neon_button(ui, b, "remove-old-note", REMOVE_NOTE_LABEL, None, ButtonStyle::Secondary(theme::GOLD), signed_in).clicked() {
                        act = Some(SettingsAction::RemoveOldNote);
                    }
                    y += 52.0 + 12.0;
                    if !removal_lines.is_empty() {
                        let col = if removal.as_ref().is_some_and(|r| r.done) { theme::TEXT } else { theme::GOLD };
                        ui.painter().galley(Pos2::new(r.min.x + 18.0, y - 4.0), lines_g, col);
                    }
                }

                // ── Sound and feel ──
                label(ui, "SOUND & FEEL");
                let r = row(ui, 168.0);
                widgets::card(ui.painter(), r, theme::PANEL_EDGE);
                for (i, (name, v)) in [("Music", music), ("Effects", effects)].into_iter().enumerate() {
                    let cy = r.min.y + 32.0 + i as f32 * 52.0;
                    ui.painter().text(Pos2::new(r.min.x + 18.0, cy), Align2::LEFT_CENTER, name, theme::ui_bold(16.0), theme::TEXT);
                    ui.painter().text(Pos2::new(r.max.x - 18.0, cy), Align2::RIGHT_CENTER, format!("{}%", (v * 100.0).round()), theme::stat(14.0), theme::TEXT_DIM);
                    let sr = egui::Rect::from_min_max(Pos2::new(r.min.x + 100.0, cy - 16.0), Pos2::new(r.max.x - 60.0, cy + 16.0));
                    if let Some(nv) = slider(ui, sr, name, v, if i == 0 { color::player_egui(4) } else { theme::ACCENT }) {
                        act = Some(if i == 0 { SettingsAction::Music(nv) } else { SettingsAction::Effects(nv) });
                    }
                }
                let cy = r.max.y - 32.0;
                ui.painter().text(Pos2::new(r.min.x + 18.0, cy), Align2::LEFT_CENTER, "Vibration", theme::ui_bold(16.0), theme::TEXT);
                let sr = egui::Rect::from_center_size(Pos2::new(r.max.x - 40.0, cy), egui::vec2(60.0, 40.0));
                if widgets::switch(ui, sr, "haptics", haptics, true, color::player_egui(2)).clicked() {
                    act = Some(SettingsAction::Haptics(!haptics));
                }

                // ── Thumb offset ──
                label(ui, "THUMBS");
                let r = row(ui, 84.0);
                widgets::card(ui.painter(), r, theme::PANEL_EDGE);
                let b = egui::Rect::from_center_size(Pos2::new(r.max.x - 66.0, r.center().y), egui::vec2(108.0, 42.0));
                let room = b.min.x - 8.0 - (r.min.x + 18.0);
                ui.painter().text(Pos2::new(r.min.x + 18.0, r.center().y - 11.0), Align2::LEFT_CENTER, "Thumb offset", theme::ui_bold(17.0), theme::TEXT);
                widgets::text_choice(ui.painter(), Pos2::new(r.min.x + 18.0, r.center().y + 13.0), &[&thumb_line], theme::body(13.0), theme::TEXT_DIM, room);
                if widgets::neon_button(ui, b, "thumb-offset", "Adjust", None, ButtonStyle::Secondary(theme::ACCENT), true).clicked() {
                    act = Some(SettingsAction::ThumbOffset);
                }

                // ── Updates ──
                label(ui, "UPDATES");
                update_card(ui, &row, cw, &upd, t, &mut act);

                // ── Relays ──
                label(ui, "RELAYS");
                // A line at the top of the card while the built-in defaults stand in.
                let hdr = if relay_notice.is_some() { RELAY_NOTICE_H } else { 0.0 };
                let r = row(ui, hdr + 22.0 + relays.len() as f32 * 44.0 + RELAY_ADD_H + 64.0);
                // The version footer is made room for now: `ui.put` (the relay field
                // below) moves the layout cursor back up to the field, so a row
                // allocated after the card would land on top of the buttons.
                let (version_row, _) = ui.allocate_exact_size(egui::vec2(w, 90.0), egui::Sense::hover());
                widgets::card(ui.painter(), r, theme::PANEL_EDGE);
                if scroll_to_relays {
                    // The card and the version footer under it, to the very end of the page.
                    ui.scroll_to_rect(r.union(version_row), Some(egui::Align::BOTTOM));
                    scroll_to_relays = false;
                }
                if let Some(n) = relay_notice {
                    widgets::text_choice(ui.painter(), Pos2::new(r.min.x + 16.0, r.min.y + 20.0), &[n, "Relays unreachable; using defaults"], theme::ui_medium(13.0), theme::GOLD, r.width() - 32.0);
                }
                for (i, url) in relays.iter().enumerate() {
                    let cy = r.min.y + hdr + 30.0 + i as f32 * 44.0;
                    let rows = RelayRow::at(r, cy);
                    // The health dot (tap: say what went wrong).
                    let dot_resp = ui.interact(rows.dot, ui.id().with(("relay-dot", i)), egui::Sense::click());
                    ui.painter().circle_filled(rows.dot.center(), 5.0, relay_dot_color(relay_views[i].dot));
                    widgets::contained(&format!("relay {i} dot"), rows.dot, egui::Rect::from_center_size(rows.dot.center(), egui::vec2(10.0, 10.0)));
                    if dot_resp.clicked() {
                        act = Some(SettingsAction::ShowRelayHealth(i));
                    }
                    let txt = url.trim_start_matches("wss://");
                    let shown = widgets::text_choice(ui.painter(), Pos2::new(rows.text.min.x, cy), &[txt], theme::ui_medium(15.0), theme::TEXT, rows.text.width());
                    widgets::contained(&format!("relay {i} text"), rows.text, shown);
                    // Up / down: the list is the priority order, the top is tried first.
                    for (rect, up, name) in [(rows.up, true, "up"), (rows.down, false, "down")] {
                        let can = if up { i > 0 } else { i + 1 < relays.len() };
                        let resp = ui.interact(rect, ui.id().with(("relay-move", i, up)), if can { egui::Sense::click() } else { egui::Sense::hover() });
                        let c = if !can { theme::TEXT_FAINT.gamma_multiply(0.45) } else if resp.hovered() { theme::ACCENT } else { theme::TEXT_DIM };
                        let (cx, k) = (rect.center(), 5.0);
                        let tri = if up {
                            vec![cx + egui::vec2(-k, k * 0.6), cx + egui::vec2(k, k * 0.6), cx + egui::vec2(0.0, -k * 0.8)]
                        } else {
                            vec![cx + egui::vec2(-k, -k * 0.6), cx + egui::vec2(k, -k * 0.6), cx + egui::vec2(0.0, k * 0.8)]
                        };
                        ui.painter().add(egui::Shape::convex_polygon(tri, c, Stroke::NONE));
                        widgets::contained(&format!("relay {i} {name}"), rect, egui::Rect::from_center_size(cx, egui::vec2(2.0 * k, 1.6 * k)));
                        if can && resp.clicked() {
                            act = Some(SettingsAction::MoveRelay(i, up));
                        }
                    }
                    let kr = rows.remove;
                    let resp = ui.interact(kr, ui.id().with(("relay", i)), egui::Sense::click());
                    let c = if resp.hovered() { theme::DANGER } else { theme::TEXT_FAINT };
                    let k = 5.0;
                    ui.painter().line_segment([kr.center() + egui::vec2(-k, -k), kr.center() + egui::vec2(k, k)], Stroke::new(1.8_f32, c));
                    ui.painter().line_segment([kr.center() + egui::vec2(-k, k), kr.center() + egui::vec2(k, -k)], Stroke::new(1.8_f32, c));
                    widgets::contained(&format!("relay {i} remove"), kr, egui::Rect::from_center_size(kr.center(), egui::vec2(2.0 * k, 2.0 * k)));
                    if resp.clicked() {
                        act = Some(SettingsAction::RemoveRelay(i));
                    }
                }
                // Add a relay: any number, up to the cap.
                let ay = r.min.y + hdr + 22.0 + relays.len() as f32 * 44.0 + 4.0;
                let add_w = 76.0;
                let field = egui::Rect::from_min_size(Pos2::new(r.min.x + 16.0, ay), egui::vec2(r.width() - 32.0 - add_w - 8.0, 42.0));
                let add_b = egui::Rect::from_min_size(Pos2::new(field.max.x + 8.0, ay), egui::vec2(add_w, 42.0));
                let edit = egui::TextEdit::singleline(&mut relay_input)
                    .id(egui::Id::new("relay-input"))
                    .hint_text(egui::RichText::new("Add a relay: wss://…").font(theme::body(14.0)).color(theme::TEXT_FAINT))
                    .font(theme::ui_medium(14.5))
                    .text_color(theme::TEXT)
                    .margin(egui::Margin::symmetric(10, 10))
                    .desired_width(field.width())
                    .char_limit(200);
                let resp = ui.put(field, edit);
                ui.painter().rect_stroke(field, 10.0, Stroke::new(if resp.has_focus() { 1.6_f32 } else { 1.0 }, if resp.has_focus() { theme::ACCENT } else { theme::PANEL_EDGE }), StrokeKind::Inside);
                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if widgets::neon_button(ui, add_b, "relay-add", "Add", None, ButtonStyle::Secondary(theme::ACCENT), !relay_input.trim().is_empty()).clicked() || enter {
                    act = Some(SettingsAction::AddRelay);
                }
                let b = egui::Rect::from_min_size(Pos2::new(r.min.x + 16.0, r.max.y - 56.0), egui::vec2(((r.width() - 40.0) * 0.6).min(170.0), 42.0));
                if widgets::neon_button(ui, b, "relays-reset", "Restore defaults", None, ButtonStyle::Ghost, relays != default_relays()).clicked() {
                    act = Some(SettingsAction::RestoreRelays);
                }
                let pb = egui::Rect::from_min_max(Pos2::new(b.max.x + 8.0, b.min.y), Pos2::new(r.max.x - 16.0, b.max.y));
                if widgets::neon_button(ui, pb, "relay-paste", "Paste", None, ButtonStyle::Ghost, true).clicked() {
                    act = Some(SettingsAction::PasteRelay);
                }

                // ── Version (long-press: developer panel) ──
                let vr = egui::Rect::from_center_size(version_row.center(), egui::vec2(160.0, 44.0));
                let resp = ui.interact(vr, ui.id().with("version"), egui::Sense::click_and_drag());
                pressing = resp.is_pointer_button_down_on();
                let version = format!("Twang Thang {}", crate::util::version_label());
                ui.painter().text(vr.center(), Align2::CENTER_CENTER, version, theme::body(12.0), theme::TEXT_FAINT);
                if pressing {
                    let k = (self.press / LONG_PRESS).min(1.0);
                    let bar = egui::Rect::from_min_size(Pos2::new(vr.min.x + 20.0, vr.max.y - 6.0), egui::vec2((vr.width() - 40.0) * k, 2.0));
                    ui.painter().rect_filled(bar, 1.0, theme::ACCENT.gamma_multiply(0.6));
                }
            }
        });
        self.relay_input = relay_input;
        self.name = name_input;
        if let Some(t) = typed_name {
            name_field::set(ctx.profile, &t);
            ctx.profile.save(ctx.data_dir);
        }
        // Long-press timing.
        if pressing {
            self.press += ctx.dt;
            if self.press >= LONG_PRESS {
                self.press = 0.0;
                act = Some(SettingsAction::DevPanel);
            }
        } else {
            self.press = 0.0;
        }
        if let Some((msg, left)) = &self.toast {
            widgets::toast(egui, &vp, msg, *left);
        }
        let _ = (Color32::WHITE, StrokeKind::Inside);
        // The colour picker covers the page while it is open.
        if let Some(pk) = self.picker.as_mut() {
            match pk.show(egui, &vp) {
                Some(Outcome::Save(st)) => act = Some(SettingsAction::SetStyle(st)),
                Some(Outcome::Cancel) => {
                    self.picker = None;
                    self.editing_saved = None;
                }
                None => {}
            }
        }
        match act {
            Some(a) => {
                if !matches!(a, SettingsAction::Music(_) | SettingsAction::Effects(_)) {
                    ctx.audio.play(Sfx::UiTick);
                }
                self.act(a, ctx)
            }
            None => Transition::None,
        }
    }
}

impl Drop for SettingsScreen {
    fn drop(&mut self) {
        self.cancel_unconfirmed_pairing();
    }
}

#[cfg(test)]
mod relay_line_tests {
    use super::*;
    use crate::platform::NO_NETWORK;
    use decented_relays::{Dot, RelayView};
    use std::time::Duration;

    fn view(dot: Dot, err: Option<&str>, retry: Option<u64>) -> RelayView {
        RelayView { dot, last_error: err.map(str::to_string), successes: 0, failures: 1, latency: None, retry_in: retry.map(Duration::from_secs) }
    }

    /// Each relay's dot says its own cause in the words used everywhere: the
    /// Network permission off, no connection, an address that won't resolve;
    /// a relay's own reply stays as it was.
    #[test]
    fn a_dot_says_the_cause_not_the_raw_error() {
        use crate::platform::{NO_CONNECTION, NO_LOOKUP};
        let url = "wss://relay.example.org";
        let line = |v: &RelayView, denied: bool| relay_health_line_with(url, v, move || denied);
        let refused = view(Dot::Red, Some("IO error: Permission denied (os error 13)"), Some(4));
        assert_eq!(line(&refused, false), format!("relay.example.org: {}. Trying again in 5 s", NO_NETWORK.trim_end_matches('.')));
        let unreachable = view(Dot::Amber, Some("Network is unreachable (os error 101)"), None);
        assert_eq!(line(&unreachable, false), format!("relay.example.org: flaky. Last error: {}", NO_CONNECTION.trim_end_matches('.')));
        // One dead relay among green ones: it says so for itself, not "no network".
        let dead = view(Dot::Red, Some("failed to lookup address information: Name or service not known"), None);
        assert_eq!(line(&dead, false), format!("relay.example.org: {}", NO_LOOKUP.trim_end_matches('.')));
        let rejected = view(Dot::Red, Some("blocked: pubkey not allowed"), None);
        assert_eq!(line(&rejected, false), "relay.example.org: blocked: pubkey not allowed");
        let said = view(Dot::Red, Some("restricted: permission denied"), None);
        assert_eq!(line(&said, false), "relay.example.org: restricted: permission denied");
        // Sockets refused: a plain timeout is that too.
        let timeout = view(Dot::Red, Some("timed out"), None);
        assert!(line(&timeout, true).contains("no network access"));
        assert_eq!(relay_health_line_with(url, &view(Dot::Green, None, None), || panic!("a working relay is not asked")), "relay.example.org: working");
    }
}
