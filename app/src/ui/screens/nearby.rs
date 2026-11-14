//! Nearby Games: rooms heard on this
//! Wi-Fi's beacon, live, and games advertised over Bluetooth LE. Tapping one
//! joins it directly (no internet needed). Wi-Fi rows come first, then
//! Bluetooth rows: "Bluetooth game · colour · room 1A2B" (a Bluetooth advert
//! carries no name; the host's persona appears in the lobby once it lets you
//! in). A Bluetooth card walks the player through permission and switching
//! Bluetooth on; with no Bluetooth on the device it is simply not shown.

use super::home::HomeScreen;
use super::join::JoinScreen;
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::online::{OnlinePrep, CONFIRM_TO_PLAY};
use crate::platform::ble::{BleSeen, BleState};
use crate::platform::Rect;
use crate::render::color::{self, Rgba};
use crate::render::Canvas;
use crate::ui::widgets::{self, rect_cs, ButtonStyle};
use crate::ui::theme;
use decented_net::room::display_code;
use decented_net::{LanBrowser, LanRoom};
use egui::{Align2, Color32, Pos2, Stroke, StrokeKind};
use twang_core::Vec2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NearbyAction {
    /// A row: Wi-Fi rooms first (`0..rooms.len()`), then Bluetooth games.
    Join(usize),
    Back,
    JoinWithCode,
    /// "Turn on Bluetooth play": the permission prompt.
    BluetoothPermission,
    /// Bluetooth is switched off: the system "turn on?" prompt.
    BluetoothEnable,
    /// Permission was denied: the app's settings page.
    BluetoothSettings,
    /// The scan failed: try it again now.
    BluetoothRetry,
}

/// How long a refused scan start waits before the next try (Android also
/// throttles scan starts, about five in 30 s).
const SCAN_RETRY_SECS: f32 = 10.0;

/// The wording for the Nearby help line.
pub const HELP_TEXT: &str = "No Wi-Fi? Use Bluetooth, or join one phone's hotspot.";
/// …on a device with no Bluetooth play.
pub const HELP_TEXT_NO_BT: &str = "No Wi-Fi? Join one phone's hotspot.";

pub struct NearbyScreen {
    browser: Option<LanBrowser>,
    started: bool,
    pub rooms: Vec<LanRoom>,
    t: f32,
    /// Listening failed (port in use, no network).
    failed: bool,
    /// Bluetooth games in range (strongest first).
    pub ble: Vec<BleSeen>,
    /// The radio's state as of the last frame.
    pub ble_state: BleState,
    scanning: bool,
    /// Why the Bluetooth scan is not finding anything, as the radio said it.
    scan_err: Option<String>,
    /// Seconds before a refused scan start is tried again.
    scan_retry_in: f32,
    /// A fixed list: no listening, no scanning (screenshots, tests).
    fixed: bool,
    notice: Option<(String, f32)>,
}

impl Default for NearbyScreen {
    fn default() -> Self {
        Self::new()
    }
}

impl NearbyScreen {
    pub fn new() -> NearbyScreen {
        NearbyScreen { browser: None, started: false, rooms: Vec::new(), t: 0.0, failed: false, ble: Vec::new(), ble_state: BleState::Unsupported, scanning: false, scan_err: None, scan_retry_in: 0.0, fixed: false, notice: None }
    }

    /// A fixed list, no listening (screenshots, tests).
    pub fn with_rooms(rooms: Vec<LanRoom>) -> NearbyScreen {
        NearbyScreen { browser: None, started: true, rooms, t: 0.0, failed: false, ble: Vec::new(), ble_state: BleState::Unsupported, scanning: false, scan_err: None, scan_retry_in: 0.0, fixed: true, notice: None }
    }

    /// Add fixed Bluetooth rows and a radio state (screenshots, tests).
    pub fn with_ble(mut self, ble: Vec<BleSeen>, state: BleState) -> NearbyScreen {
        self.ble = ble;
        self.ble_state = state;
        self.fixed = true;
        self
    }

    fn row_count(&self) -> usize {
        self.rooms.len() + self.ble.len()
    }

    /// The off-grid gate: a stored, still-valid attestation is enough.
    /// `None`: play on; `Some`: where to go instead (`Transition::None` to stay).
    fn can_play(&mut self, ctx: &mut Ctx) -> Option<Transition> {
        match ctx.online.prepare_offgrid() {
            OnlinePrep::Ready => None,
            OnlinePrep::NeedsConfirm => {
                self.notice = Some((CONFIRM_TO_PLAY.into(), 3.2));
                Some(Transition::None)
            }
            OnlinePrep::NeedsPermission => {
                self.stop(ctx);
                Some(Transition::To(Box::new(super::play_online::PlayOnlineScreen::new(super::play_online::Return::Nearby))))
            }
            OnlinePrep::SignedOut => {
                self.notice = Some(("Sign in with My Signet to play.".into(), 3.2));
                Some(Transition::None)
            }
        }
    }

    pub fn act(&mut self, a: NearbyAction, ctx: &mut Ctx) -> Transition {
        match a {
            NearbyAction::Join(i) => {
                if let Some(room) = self.rooms.get(i).cloned() {
                    if let Some(t) = self.can_play(ctx) {
                        return t;
                    }
                    self.stop(ctx);
                    return Transition::To(Box::new(JoinScreen::lan(ctx, &room)));
                }
                match i.checked_sub(self.rooms.len()).and_then(|j| self.ble.get(j)).cloned() {
                    Some(seen) => {
                        if let Some(t) = self.can_play(ctx) {
                            return t;
                        }
                        self.stop(ctx);
                        Transition::To(Box::new(JoinScreen::bluetooth(ctx, &seen)))
                    }
                    None => Transition::None,
                }
            }
            NearbyAction::BluetoothPermission => {
                ctx.online.ble.request_permission();
                Transition::None
            }
            NearbyAction::BluetoothEnable => {
                ctx.online.ble.request_enable();
                Transition::None
            }
            NearbyAction::BluetoothSettings => {
                ctx.online.ble.open_settings();
                Transition::None
            }
            NearbyAction::BluetoothRetry => {
                if self.scanning {
                    self.scanning = false;
                    ctx.online.ble.stop_scan();
                }
                self.scan_err = None;
                self.scan_retry_in = 0.0;
                Transition::None
            }
            NearbyAction::Back => {
                self.stop(ctx);
                Transition::To(Box::new(HomeScreen::new()))
            }
            NearbyAction::JoinWithCode => {
                self.stop(ctx);
                Transition::To(Box::new(JoinScreen::new()))
            }
        }
    }

    fn stop(&mut self, ctx: &mut Ctx) {
        if self.browser.take().is_some() {
            ctx.online.platform.set_multicast_lock(false);
        }
        if self.scanning {
            self.scanning = false;
            ctx.online.ble.stop_scan();
        }
    }

    /// Keep scanning exactly while the radio is ready; list what it hears.
    fn poll_ble(&mut self, ctx: &mut Ctx) {
        if self.fixed {
            return;
        }
        self.ble_state = ctx.online.ble_state();
        if self.ble_state == BleState::Ready {
            self.scan_retry_in = (self.scan_retry_in - ctx.dt).max(0.0);
            if !self.scanning && self.scan_retry_in <= 0.0 {
                match ctx.online.ble.start_scan() {
                    Ok(()) => {
                        self.scanning = true;
                        self.scan_err = None;
                    }
                    Err(e) => {
                        // Say so on the screen, and try again later, not every frame.
                        log::warn!("[nearby] Bluetooth scan: {e}");
                        self.scan_err = Some(e);
                        self.scan_retry_in = SCAN_RETRY_SECS;
                    }
                }
            }
            if self.scanning {
                // A scan that started and then failed (throttled, Location off) is told afterwards.
                self.scan_err = ctx.online.ble.scan_error();
            }
            let seen = ctx.online.ble.seen();
            if seen.len() > self.ble.len() && self.t > 0.3 {
                ctx.audio.play(Sfx::Beat { go: false });
            }
            self.ble = seen;
        } else {
            if self.scanning {
                self.scanning = false;
                ctx.online.ble.stop_scan();
            }
            self.ble.clear();
            self.scan_err = None;
        }
    }

    fn layout(&self, ctx: &Ctx) -> (f32, Vec2, Vec<Rect>, Rect) {
        let vp = &ctx.viewport;
        let w = vp.screen.x;
        let top = vp.insets.top;
        let title_y = top + 84.0;
        let radar = Vec2::new(w * 0.5, top + 250.0);
        let list_top = top + 150.0;
        let rows = (0..self.row_count()).map(|i| Rect::from_min_size(Vec2::new(16.0, list_top + i as f32 * 84.0), Vec2::new(w - 32.0, 74.0))).collect();
        let code = rect_cs(Vec2::new(w * 0.5, vp.screen.y - 70.0), Vec2::new((w - 56.0).min(360.0), 52.0));
        (title_y, radar, rows, code)
    }
}

impl Screen for NearbyScreen {
    fn back(&mut self, ctx: &mut Ctx) -> Transition {
        self.act(NearbyAction::Back, ctx)
    }

    fn release(&mut self, ctx: &mut Ctx) {
        self.stop(ctx);
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::Nearby
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        self.t += ctx.dt;
        ctx.thumbs.take_taps();
        if let Some((_, left)) = self.notice.as_mut() {
            *left -= ctx.dt;
            if *left <= 0.0 {
                self.notice = None;
            }
        }
        self.poll_ble(ctx);
        if !self.started {
            self.started = true;
            ctx.online.platform.set_multicast_lock(true);
            let b = decented_net::lan_browse(&ctx.online.net_config());
            self.failed = !b.is_listening();
            self.browser = Some(b);
        }
        if let Some(b) = self.browser.as_mut() {
            let mut rooms = b.poll();
            rooms.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.code.cmp(&b.code)));
            if rooms.len() > self.rooms.len() && self.t > 0.3 {
                ctx.audio.play(Sfx::Beat { go: false });
            }
            self.rooms = rooms;
        }
        Transition::None
    }

    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let (_, radar, rows, code) = self.layout(ctx);
        let accent = Rgba::hex(0x22d3ee);
        if self.row_count() == 0 {
            // Radar sweep: expanding rings.
            for k in 0..3 {
                let ph = ((self.t * 0.45) + k as f32 / 3.0).fract();
                canvas.ring(radar, 20.0 + ph * 120.0, 1.6, accent.intensity(1.2 * (1.0 - ph)), 1.0);
            }
            canvas.glow(radar, 46.0, accent.intensity(0.45));
            canvas.circle_add(radar, 7.0, accent.whiten(0.4).intensity(2.2));
        } else {
            for (i, r) in rows.iter().enumerate() {
                let c = Vec2::new(r.min.x + 34.0, r.center().y);
                let pulse = 1.0 + 0.12 * (self.t * 2.5 + i as f32).sin();
                canvas.glow(c, 30.0 * pulse, Rgba::hex(0xa3e635).intensity(0.35));
            }
        }
        widgets::button_glow(canvas, code, Rgba::hex(0x6d7cff), 0.3);
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let (title_y, radar, rows, code) = self.layout(ctx);
        let vp = ctx.viewport;
        let w = vp.screen.x;
        let p = egui.layer_painter(egui::LayerId::background());
        widgets::spaced_text(&p, Pos2::new(w * 0.5, title_y), "NEARBY", theme::title(30.0), theme::TEXT, 3.0);
        let bt_on_device = self.ble_state != BleState::Unsupported;
        let sub_choices = subtitle_choices(bt_on_device, !self.rooms.is_empty(), !self.ble.is_empty());
        let sub_title = widgets::fit_choice(&p, sub_choices, theme::ui_medium(15.0), w - 32.0);
        p.text(Pos2::new(w * 0.5, title_y + 34.0), Align2::CENTER_CENTER, sub_title, theme::ui_medium(15.0), theme::TEXT_DIM);
        let mut act = None;
        // The Bluetooth card (permission / radio off), over the help line.
        let help = if bt_on_device { HELP_TEXT } else { HELP_TEXT_NO_BT };
        let scan_err = self.scan_err.clone();
        let card = match self.ble_state {
            BleState::NeedsPermission => Some((
                "Turn on Bluetooth play",
                "Play with phones nearby, with no Wi-Fi or mobile data. Android will ask to let Twang Thang find nearby devices. Nothing is shared until you join a game.",
                "Turn on",
                NearbyAction::BluetoothPermission,
            )),
            BleState::PermissionDenied => Some((
                "Bluetooth is blocked",
                "Twang Thang can't look for nearby phones because \"Nearby devices\" is off for it. Allow it in Settings to play without Wi-Fi.",
                "Open settings",
                NearbyAction::BluetoothSettings,
            )),
            BleState::Off => Some(("Bluetooth is off", "Switch Bluetooth on to find games nearby, no Wi-Fi needed.", "Switch on", NearbyAction::BluetoothEnable)),
            // Ready, but the scan fails: the radio's own words, and a way to try again.
            BleState::Ready => scan_err.as_deref().map(|e| ("Bluetooth can't search", e, "Try again", NearbyAction::BluetoothRetry)),
            BleState::Unsupported => None,
        };
        // The card grows to hold its text (it wraps further on a narrow phone), then the button.
        let card_w = w - 32.0;
        let body_g = card.as_ref().map(|(_, body, _, _)| p.layout((*body).to_string(), theme::body(13.0), theme::TEXT_DIM, card_w - 36.0));
        let card_h = body_g.as_ref().map_or(128.0, |g| (44.0 + g.size().y + 10.0 + 38.0 + 14.0).max(128.0));
        let card_rect = egui::Rect::from_min_max(Pos2::new(16.0, code.min.y - 36.0 - card_h), Pos2::new(w - 16.0, code.min.y - 36.0));
        p.text(Pos2::new(w * 0.5, code.min.y - 18.0), Align2::CENTER_CENTER, super::home::fit_text(&p, help, theme::body(12.5), w - 32.0), theme::body(12.5), theme::TEXT_FAINT);
        if let Some((head, _, _, _)) = &card {
            widgets::card(&p, card_rect, theme::PANEL_EDGE);
            p.text(Pos2::new(card_rect.min.x + 18.0, card_rect.min.y + 24.0), Align2::LEFT_CENTER, *head, theme::ui_bold(16.0), theme::TEXT);
            if let Some(g) = body_g {
                p.galley(Pos2::new(card_rect.min.x + 18.0, card_rect.min.y + 44.0), g, theme::TEXT_DIM);
            }
        }
        if self.row_count() == 0 {
            let (head, sub) = if ctx.online.lan_blocked() {
                // A VPN in lockdown: say so rather than look for games forever.
                ("Your VPN is in the way", decented_net::VPN_BLOCKS_LAN)
            } else if self.failed {
                ("Can't listen on this network", "Check you're on Wi-Fi, then come back. Or join with a code.")
            } else {
                ("Looking for games…", "Ask the host to open Host Game on the same Wi-Fi.")
            };
            p.text(Pos2::new(w * 0.5, radar.y + 160.0), Align2::CENTER_CENTER, head, theme::ui_bold(18.0), theme::TEXT);
            let g = p.layout(sub.to_string(), theme::body(14.0), theme::TEXT_DIM, (w - 72.0).min(340.0));
            let gw = g.size().x;
            p.galley(Pos2::new(w * 0.5 - gw * 0.5, radar.y + 186.0), g, theme::TEXT_DIM);
        }
        let rooms = self.rooms.clone();
        let ble = self.ble.clone();
        let notice = self.notice.clone();
        widgets::screen_area(egui, "nearby", |ui| {
            if widgets::back_button(ui, &vp, "‹ Back") {
                act = Some(NearbyAction::Back);
            }
            if let Some((_, _, label, a)) = &card {
                let br = egui::Rect::from_center_size(Pos2::new(card_rect.center().x, card_rect.max.y - 33.0), egui::vec2(170.0, 38.0));
                if widgets::neon_button(ui, br, "bt-card", label, None, ButtonStyle::Primary(theme::ACCENT), true).clicked() {
                    act = Some(a.clone());
                }
            }
            if let Some((msg, _)) = &notice {
                ui.painter().text(Pos2::new(w * 0.5, card_rect.min.y - 16.0), Align2::CENTER_CENTER, msg, theme::ui_bold(14.0), theme::DANGER);
            }
            // Bluetooth rows follow the Wi-Fi rows.
            for (j, (seen, r)) in ble.iter().zip(rows.iter().skip(rooms.len())).enumerate() {
                let i = rooms.len() + j;
                let er = r.to_egui();
                let resp = ui.interact(er, ui.id().with(("ble", &seen.device_id)), egui::Sense::click());
                let hot = resp.hovered() || resp.is_pointer_button_down_on();
                let pp = ui.painter();
                pp.rect(er, 16.0, Color32::from_rgba_premultiplied(10, 13, 32, 225), Stroke::new(if hot { 1.6_f32 } else { 1.0 }, if hot { theme::ACCENT } else { theme::PANEL_EDGE }), StrokeKind::Inside);
                let ic = Pos2::new(er.min.x + 34.0, er.center().y);
                pp.circle_filled(ic, 22.0, theme::ACCENT.gamma_multiply(0.12));
                bluetooth_icon(pp, ic, theme::ACCENT);
                pp.text(Pos2::new(er.min.x + 64.0, er.center().y - 10.0), Align2::LEFT_CENTER, "Bluetooth game", theme::ui_bold(17.0), theme::TEXT);
                let dot = Pos2::new(er.min.x + 70.0, er.center().y + 13.0);
                pp.circle_filled(dot, 5.5, color::player_egui(seen.advert.colour % 8));
                pp.text(Pos2::new(dot.x + 12.0, dot.y), Align2::LEFT_CENTER, format!("colour · room {}", seen.advert.room_label()), theme::body(13.0), theme::TEXT_DIM);
                let jr = egui::Rect::from_center_size(Pos2::new(er.max.x - 58.0, er.center().y), egui::vec2(88.0, 40.0));
                let clicked = widgets::neon_button(ui, jr, &format!("join-ble-{}", seen.device_id), "Join", None, ButtonStyle::Primary(theme::ACCENT), true).clicked();
                if clicked || resp.clicked() {
                    act = Some(NearbyAction::Join(i));
                }
            }
            for (i, (room, r)) in rooms.iter().zip(rows.iter()).enumerate() {
                let er = r.to_egui();
                let resp = ui.interact(er, ui.id().with(("room", &room.code)), egui::Sense::click());
                let hot = resp.hovered() || resp.is_pointer_button_down_on();
                let pp = ui.painter();
                pp.rect(er, 16.0, Color32::from_rgba_premultiplied(10, 13, 32, 225), Stroke::new(if hot { 1.6_f32 } else { 1.0 }, if hot { theme::ACCENT } else { theme::PANEL_EDGE }), StrokeKind::Inside);
                let ic = Pos2::new(er.min.x + 34.0, er.center().y + 8.0);
                pp.circle_filled(Pos2::new(ic.x, er.center().y), 22.0, color::player_egui(2).gamma_multiply(0.12));
                widgets::wifi_icon(pp, ic, color::player_egui(2), self.t + i as f32);
                let name = super::home::fit_text(pp, &format!("{}'s game", room.name), theme::ui_bold(17.0), er.width() - 190.0);
                pp.text(Pos2::new(er.min.x + 64.0, er.center().y - 10.0), Align2::LEFT_CENTER, name, theme::ui_bold(17.0), theme::TEXT);
                let full = room.player_count >= room.max_players;
                let sub = format!("{} · {}/{} players", theme::digits(&display_code(&room.code)), room.player_count, room.max_players);
                pp.text(Pos2::new(er.min.x + 64.0, er.center().y + 13.0), Align2::LEFT_CENTER, sub, theme::body(13.0), theme::TEXT_DIM);
                let jr = egui::Rect::from_center_size(Pos2::new(er.max.x - 58.0, er.center().y), egui::vec2(88.0, 40.0));
                let (label, style) = if full { ("Full", ButtonStyle::Ghost) } else { ("Join", ButtonStyle::Primary(theme::ACCENT)) };
                let clicked = widgets::neon_button(ui, jr, &format!("join-{}", room.code), label, None, style, !full).clicked();
                if (clicked || resp.clicked()) && !full {
                    act = Some(NearbyAction::Join(i));
                }
            }
            if let Some(last) = rows.last().filter(|_| card.is_none()) {
                let y = last.max.y + 34.0;
                widgets::spinner(ui.painter(), Pos2::new(w * 0.5 - 104.0, y), 7.0, self.t, theme::TEXT_FAINT);
                ui.painter().text(Pos2::new(w * 0.5 - 90.0, y), Align2::LEFT_CENTER, "Still listening for more games…", theme::body(13.0), theme::TEXT_FAINT);
            }
            if widgets::neon_button(ui, code.to_egui(), "code", "Join with a code instead", None, ButtonStyle::Ghost, true).clicked() {
                act = Some(NearbyAction::JoinWithCode);
            }
        });
        match act {
            Some(a) => {
                ctx.audio.play(Sfx::UiTick);
                self.act(a, ctx)
            }
            None => Transition::None,
        }
    }
}

/// The Bluetooth rune, drawn with lines.
pub fn bluetooth_icon(p: &egui::Painter, c: Pos2, color: Color32) {
    let pts = [(-5.0, -6.0), (5.0, 4.0), (0.0, 9.0), (0.0, -9.0), (5.0, -4.0), (-5.0, 6.0)];
    let pts: Vec<Pos2> = pts.iter().map(|&(x, y)| c + egui::vec2(x, y) * 1.15).collect();
    p.add(egui::Shape::line(pts, Stroke::new(2.2_f32, color)));
}

/// The line under NEARBY. With games on both Wi-Fi and Bluetooth it says to
/// pick Wi-Fi: a Bluetooth advert carries no name, so the same game can show
/// twice (its Wi-Fi row named, its Bluetooth row not), and only a game
/// joined on Wi-Fi can have a backup phone.
fn subtitle_choices(bt_on_device: bool, wifi: bool, bluetooth: bool) -> &'static [&'static str] {
    if wifi && bluetooth {
        &["Same game on both? Join it on Wi-Fi to keep it protected", "Same game on both? Join it on Wi-Fi", "Same game twice? Use Wi-Fi"]
    } else if bt_on_device {
        &["Games on this Wi-Fi or Bluetooth · no internet needed", "Wi-Fi or Bluetooth games · no internet needed", "Wi-Fi or Bluetooth games nearby"]
    } else {
        &["Games on this Wi-Fi · no internet needed", "Wi-Fi games · no internet needed"]
    }
}

#[cfg(test)]
mod scan_tests {
    use super::*;
    use crate::platform::ble::{Ble, BleAdvert, HostLinks, LinkChannels};
    use crate::ui::screens::test_support::Harness;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// A radio that is ready, but refuses every scan.
    struct Refusing {
        starts: AtomicUsize,
    }

    impl Ble for Refusing {
        fn state(&self) -> BleState {
            BleState::Ready
        }
        fn request_permission(&self) {}
        fn request_enable(&self) {}
        fn start_advertising(&self, _ad: BleAdvert) -> Result<HostLinks, String> {
            Err("no".into())
        }
        fn stop_advertising(&self) {}
        fn start_scan(&self) -> Result<(), String> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            Err("Location is off".into())
        }
        fn stop_scan(&self) {}
        fn seen(&self) -> Vec<BleSeen> {
            Vec::new()
        }
        fn connect(&self, _device_id: &str) -> Result<LinkChannels, String> {
            Err("no".into())
        }
    }

    #[test]
    fn a_refused_scan_is_shown_and_retried_on_a_timer_not_every_frame() {
        let radio = Arc::new(Refusing { starts: AtomicUsize::new(0) });
        let mut h = Harness::new();
        h.online.ble = radio.clone();
        let mut n = NearbyScreen::new();
        for _ in 0..120 {
            n.poll_ble(&mut h.ctx(1.0 / 60.0, 0.0));
        }
        assert_eq!(radio.starts.load(Ordering::SeqCst), 1, "two seconds of frames, one try");
        assert_eq!(n.scan_err.as_deref(), Some("Location is off"));
        for _ in 0..(SCAN_RETRY_SECS * 60.0) as usize {
            n.poll_ble(&mut h.ctx(1.0 / 60.0, 0.0));
        }
        assert_eq!(radio.starts.load(Ordering::SeqCst), 2, "tried again after the wait");
        // "Try again" does not wait.
        let _ = n.act(NearbyAction::BluetoothRetry, &mut h.ctx(0.0, 0.0));
        n.poll_ble(&mut h.ctx(1.0 / 60.0, 0.0));
        assert_eq!(radio.starts.load(Ordering::SeqCst), 3);
    }
}

#[cfg(test)]
mod subtitle_tests {
    use super::subtitle_choices;

    #[test]
    fn games_on_both_wifi_and_bluetooth_point_to_wifi() {
        assert!(subtitle_choices(true, true, true)[1] == "Same game on both? Join it on Wi-Fi");
        assert!(subtitle_choices(true, true, false)[0].starts_with("Games on this Wi-Fi or Bluetooth"));
        assert!(subtitle_choices(true, false, true)[0].starts_with("Games on this Wi-Fi or Bluetooth"));
        assert!(subtitle_choices(false, true, false)[0].starts_with("Games on this Wi-Fi ·"));
    }
}
