//! The lobby.
//!
//! **Host:** a huge room code ("KMT RWX") with "Tell friends this code", the
//! QR of the invite link `twangthang://join#CODE`, a **Copy**
//! button (puts "Join my Twang Thang game: KMT RWX  <link>" on the clipboard),
//! "Share invite" (share sheet; desktop copies the line) and "Invite friends" (a
//! sheet with the Friends list: people you've played with get Invite, or
//! "In lobby" once seated, then "Invited…" until they join; My Signet contacts
//! you haven't played with get Send code; blocked never shown). The
//! player list shows colour, name, the verified mark (contacts only),
//! LAN / Direct with RTT bars, ready state; pending joiners show "joining…". The host can
//! kick. The match starts when everyone is ready: the host's big
//! button is Ready / Not ready like everyone's, a synchronised 3-2-1 runs once all seated
//! players are ready, and holding the button for a second starts the match now (2+ players)
//! with everyone seated, ready or not. Duel or Party follows from the count.
//!
//! **Nearby only:** a room hosted from Nearby has no online code, so none of
//! the code, QR and invite parts: friends join from their own Nearby screen.
//! Nobody in it has to be signed in. A guest's seat is the plain typed name
//! and a neutral "not signed in", with no tick and no warning; the same goes
//! for a guest who joins an online room over its LAN or Bluetooth door.
//!
//! **Bluetooth:** a host with Bluetooth ready also advertises over BLE; the
//! same room is then reachable both ways (`HostLink`). The card says so and
//! walks the player through permission / switching Bluetooth on. A Bluetooth
//! joiner who confirmed is *not* seated: a "Someone nearby wants to join" row
//! names it by the viewer's contact label with the tick when it is a contact,
//! else by the name it typed with a dim "verified key · npub…" line, or its
//! typed name and "not signed in" when it is a guest, or its short npub and
//! "unverified" when its sign-in can't be proven (never the radio's label),
//! with Accept and Kick.
//!
//! **Bots:** under the invite buttons the host has "Bots: - N +" and one
//! Easy / Normal / Hard choice for all of them (people plus bots are at most 8; a
//! person joining a full lobby takes the newest bot's seat). A bot row has a bot
//! name and a robot badge, no tick, no ready pill and no handicap; the host can
//! remove it with the usual X. A client sees the same rows, read-only, and no
//! controls.
//!
//! **Joiner:** the same list, "Waiting for everyone to be ready", and Ready.
//!
//! Personas: the host admits online only joiners whose attestation
//! verifies for their proven key, but that proves who a key belongs to, not
//! that its owner is in this lobby now. A seat shows a contact label, the
//! verified mark and the tier only when the session proved the player present
//! *and* this client verified the attestation *and* the persona is one of the
//! viewer's own contacts (`OnlineMatch::seat`, drawn through [`SeatRow`]
//! and `ui::who`). Any other present seat is the plain typed name, no mark,
//! with a dim "verified key" line. While a seat is being checked it shows the
//! plain `Hello` name with a spinner; otherwise the plain name with an
//! "unverified" mark, never matched against contacts. If the host lies about
//! this player's own seat a modal offers Leave (Back means Leave) or Stay.

use std::collections::HashMap;

use super::game::GameScreen;
use super::home::HomeScreen;
use super::migration;
use super::notice::NoticeScreen;
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::haptics::Pulse;
use crate::online::host_link::{BtStatus, HostLink};
use crate::online::invite_link;
use crate::online::persona::UNCHECKED_TEXT;
use crate::online::INVITE_LIFETIME_SECS;
use crate::online::session::{CommandKey, CommandKind, JoinPrompt, MigrationState, OnlineMatch, Seat, Who};
use crate::platform::ble::BleState;
use crate::platform::os::ShareOutcome;
use crate::platform::Rect;
use crate::render::color::{self, Rgba, StyleColors};
use crate::render::Canvas;
use crate::ui::hold::{self, Hold, HoldOut};
use crate::ui::pairing::{PairState, PairingDriver};
use crate::ui::widgets::{self, rect_cs, ButtonStyle};
use crate::ui::theme;
use crate::ui::who::{self, tier_badge, SeatContact, Shown};
use decented_net::room::display_code;
use decented_signet::Contact;
use super::friends_list::{FriendsPanel, HostInfo, PanelAction};
use egui::{Align2, Color32, Pos2, Stroke, StrokeKind};
use twang_core::{Difficulty, Slot, Vec2, HANDICAP_DEFAULT, HANDICAP_MAX, HANDICAP_MIN};
use twang_session::proto::{LinkKind, LobbyView};
use twang_session::{ClientPhase, SessionEvent, Style};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LobbyAction {
    Leave,
    Start,
    Share,
    /// Copy the code and link to the clipboard.
    Copy,
    OpenInvites,
    CloseInvites,
    /// The sheet's Connect: the same pairing as Settings' Connect (signed in
    /// and not yet connected); signed out goes to the sign-in prompt.
    ConnectContacts,
    /// Open My Signet with the pairing link (the fallback to the automatic open).
    OpenPairingLink,
    /// The code matched in My Signet: keep the grant.
    ConfirmPairing,
    /// Abandon the pairing (or dismiss its failure).
    CancelPairing,
    /// A tap in the Friends list (invite, forget, send a code).
    Friends(PanelAction),
    Kick(Slot),
    KickPending(u32),
    /// A Bluetooth joiner at the door: let it in.
    AcceptPending(u32),
    /// Bluetooth line: ask for permission / the radio, or retry, then advertise.
    BluetoothOn,
    BluetoothOff,
    BluetoothSettings,
    /// Joiner: toggle ready.
    Ready,
    /// My seat's handicap, one step (0.1) lower / higher. A no-op at the bounds.
    HandicapDown,
    HandicapUp,
    /// "Something's wrong with this game's host": keep playing anyway.
    Stay,
    /// Host: one more bot / one fewer.
    BotAdd,
    BotRemove,
    /// Host: every bot's difficulty.
    BotDifficulty(Difficulty),
    /// Host: open the backup picker ("Protect this room"). On a room with an
    /// online code it asks first whether to switch the room to this Wi-Fi.
    Protect,
    /// "Protect this room?": Protect. The room reopens nearby-only (no online
    /// code; everyone rejoins from Nearby) and the picker opens.
    ProtectNearby,
    /// "Protect this room?": Not now.
    CloseProtectSheet,
    /// The picker was dismissed.
    ClosePicker,
    /// Host: the person in this seat is asked to be the backup.
    ChooseBackup(Slot),
    /// Host: stop asking / setting up the backup.
    CancelArming,
    /// The phone asked to be the backup: yes or no thanks.
    Consent(bool),
}

/// How the Accept prompt names a joiner ([`LobbyScreen::prompt_identity`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptIdentity {
    /// Drawn first; the only text the verified mark sits beside.
    pub name: String,
    pub colour: Color32,
    /// `Some` only when the joiner is proven and is one of my contacts: then
    /// `name` is my label for them, and the mark and tier are drawn.
    pub contact: Option<SeatContact>,
    /// Drawn after the name, dim and never ticked: the "verified key · npub…"
    /// line of a proven non-contact, a guest's "not signed in", or what an
    /// unverified joiner typed.
    pub aside: Option<String>,
}

impl PromptIdentity {
    /// Draw the verified mark right after `name`.
    pub fn tick(&self) -> bool {
        self.contact.is_some()
    }
}

/// What the lobby draws for one seat: the view model, computed from the
/// session's presence proof so tests need no egui.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeatRow {
    pub slot: Slot,
    /// The plain self-declared `Hello` name, as the host listed it.
    pub name: String,
    pub style: Style,
    pub me: bool,
    pub seat: Seat,
    /// How to name the seat: a contact's label with the tick for a
    /// `Present` contact, else the typed name, plain.
    pub shown: Shown,
}

impl SeatRow {
    /// The name to draw.
    pub fn shown_name(&self) -> &str {
        &self.shown.name
    }

    /// The verified tick beside the name: a `Present` contact, or my own
    /// seat when proven (that tick is about me, as on Home's sign-in chip).
    pub fn tick(&self) -> bool {
        self.shown.tick() || (self.me && self.seat.is_present())
    }

    /// The contact, if the seat is one.
    pub fn contact(&self) -> Option<&SeatContact> {
        self.shown.contact.as_ref()
    }
}

pub struct LobbyScreen {
    m: Option<OnlineMatch>,
    t: f32,
    toast: Option<(String, f32)>,
    pub sheet_open: bool,
    /// The Friends list in the "Invite friends" sheet.
    pub panel: FriendsPanel,
    /// Friends selected before hosting: send once a room code is available.
    invite_on_open: bool,
    /// Unix seconds when this room opened (its invites last [`INVITE_LIFETIME_SECS`]).
    opened_at: u64,
    sheet_t: f32,
    /// Demo: show this code instead of the transport's (screenshots).
    demo_code: Option<String>,
    /// Screenshots and tests: show the room as nearby-only.
    demo_nearby: bool,
    /// This screen opened the room without an online code: nothing about one
    /// is ever offered, not even while the room is still opening.
    nearby_room: bool,
    /// Seats already flagged as unverified (one notice each).
    warned: std::collections::HashSet<Slot>,
    /// When (`t`) each listed seat was first seen: no warning before it settles.
    seat_since: HashMap<Slot, f32>,
    /// The seat warning on the toast, and its text (cleared if the seat proves present).
    warn_toast: Option<(Slot, String)>,
    /// How far the player list is scrolled (points; clamped to the list each frame).
    scroll: f32,
    /// A first system Back arms; a second one leaves.
    back_arm: super::BackArm,
    /// The "something's wrong with this game's host" modal is up.
    pub problem: bool,
    /// What the card says about a room that failed to open, worked out once
    /// per failure (it probes the network, which must not happen every frame):
    /// `(the link's reason, the text for it)`. Cleared when the link recovers
    /// and when the room is left; a different reason is worked out afresh.
    room_failure: Option<(String, String)>,
    /// My contacts, for matching present seats (refreshed every couple of seconds).
    seat_contacts: Vec<Contact>,
    contacts_t: f32,
    /// The persona each seat last showed as `Present`: contact-derived UI
    /// fires on a transition to `Present`, not on every frame.
    present: HashMap<Slot, nostr::PublicKey>,
    /// Host: the "Bluetooth" toggle. Off by default; the last choice is kept
    /// in the profile. The door opens only while this is on and the radio is
    /// ready.
    bt_want: bool,
    /// The colour the Bluetooth room advertises (set by `host`).
    bt_colour: Option<u8>,
    /// The contacts pairing started from the Invite friends sheet.
    pairing: PairingDriver,
    /// When `update` last ran: a long gap means the app was paused (the
    /// Android clipboard overlay, the shade), which drops the relay links.
    last_update: Option<std::time::Instant>,
    /// Until then, "Same Wi-Fi only until the relays connect" is not said
    /// about relays that were up before the pause (they reconnect in seconds).
    pause_until: Option<std::time::Instant>,
    /// How many relays were up the last time any were.
    relays_were_up: usize,
    /// The host's big button: a tap is Ready, a second's hold starts the match now.
    hold: Hold,
    /// The 3-2-1 number last sounded, and the countdown it belongs to (its end time changes
    /// when the host restarts it).
    last_beat: Option<u64>,
    last_end: Option<u64>,
    /// The match began at the end of this screen's 3-2-1: the game screen opens on GO.
    go: bool,
    /// The backup picker is open (how far its list is scrolled).
    picker: Option<f32>,
    /// "Protect this room?" is up: switching an online-code room to this Wi-Fi.
    protect_sheet: bool,
    /// Holds back the card for a short wait for the backup (read by the layout and the draw alike).
    mig_delay: std::cell::RefCell<migration::BehindDelay>,
}

/// A gap between frames this long is a pause.
const PAUSE_GAP: std::time::Duration = std::time::Duration::from_millis(1500);
/// How long after a short pause the relay line keeps its last good count.
const PAUSE_HOLD: std::time::Duration = std::time::Duration::from_secs(8);

/// The relay count the status line shows: just back from a pause, relays that
/// read zero but were up before are shown as they were (they reconnect by
/// themselves), instead of the alarming "Same Wi-Fi only until the relays connect".
pub fn held_relays(up: usize, total: usize, were_up: usize, paused: bool) -> usize {
    if up == 0 && paused && were_up > 0 {
        were_up.min(total)
    } else {
        up
    }
}

impl LobbyScreen {
    /// Host a new room (signed in and attested).
    pub fn host(ctx: &mut Ctx) -> Transition {
        Transition::To(Box::new(Self::new_host(ctx)))
    }

    /// Host a nearby-only room: no online code, and no sign-in needed.
    pub fn host_nearby(ctx: &mut Ctx) -> Transition {
        Transition::To(Box::new(Self::new_host_in(ctx, true)))
    }

    pub fn host_with_invites(ctx: &mut Ctx, selected: Vec<nostr::PublicKey>) -> Transition {
        let mut s = Self::new_host(ctx);
        s.panel = FriendsPanel::with_selected(selected);
        s.invite_on_open = true;
        s.open_sheet(ctx);
        Transition::To(Box::new(s))
    }

    fn new_host(ctx: &mut Ctx) -> Self {
        Self::new_host_in(ctx, false)
    }

    fn new_host_in(ctx: &mut Ctx, nearby: bool) -> Self {
        let mut s = Self::with(Self::host_match(ctx, nearby));
        s.nearby_room = nearby;
        // Bluetooth is a choice the host made earlier on this device, never a
        // default: off until turned on in the lobby.
        s.bt_want = ctx.profile.bluetooth_host;
        s.bt_colour = Some(ctx.profile.style.nearest_palette());
        s
    }

    /// A new hosted room: with an online code, or `nearby` only (no relays,
    /// the only kind a backup can protect).
    fn host_match(ctx: &mut Ctx, nearby: bool) -> OnlineMatch {
        // Nearby, a host without a valid sign-in is a guest like anyone else:
        // the name set on this phone, no attestation, no relays.
        let guest = nearby && ctx.online.plays_as_guest();
        let full = ctx.online.display_name().filter(|_| !guest).unwrap_or_else(|| ctx.profile.name.clone());
        let room_name: String = full.chars().take(24).collect();
        let play = if nearby { ctx.online.nearby_name(&ctx.profile.name) } else { ctx.online.play_name(&ctx.profile.name) };
        let (attestation, inbox_relays) = if nearby { ctx.online.nearby_proof() } else { (ctx.online.attestation_json(), ctx.online.inbox_relays()) };
        let handle = if nearby { ctx.online.host_room_nearby(&room_name) } else { ctx.online.host_room(&room_name) };
        let link = HostLink::new(handle);
        let own = twang_session::PeerPersona {
            pubkey: ctx.online.runtime_pubkey().to_bytes(),
            attestation,
            inbox_relays,
        };
        ctx.online.platform.set_multicast_lock(true);
        let keys = ctx.online.runtime_keys().clone();
        let mut m = OnlineMatch::host(link, own, &keys, &room_name, &play, ctx.profile.style, ctx.online.dev.tunables.clone());
        // Host migration: the room may be armed from here (`choose_backup`).
        m.enable_migration(if nearby { ctx.online.arming_setup_nearby() } else { ctx.online.arming_setup() });
        let handicap = ctx.profile.handicap;
        m.client_command_as(CommandKind::Latest(CommandKey::Handicap), move |client| {
            client.set_handicap(handicap)
        });
        let grip = ctx.profile.grip();
        m.client_command_as(CommandKind::Latest(CommandKey::Grip), move |client| {
            client.set_grip(grip)
        });
        m.set_played_with(ctx.online.played_with());
        m
    }

    /// The room has an online code (relays): a backup can't protect it.
    pub fn has_online_code(&self) -> bool {
        self.m.as_ref().and_then(|m| m.link()).is_some_and(|l| l.relays().1 > 0)
    }

    /// The host's open room has no relays (the room a host protects): its
    /// code, QR and invites can't reach anyone, and friends join from Nearby.
    pub fn nearby_only(&self) -> bool {
        self.demo_nearby || self.nearby_room || self.m.as_ref().and_then(|m| m.link()).is_some_and(|l| l.is_ready() && l.relays().1 == 0)
    }

    /// "Protect this room?" is up (tests).
    pub fn protect_sheet_open(&self) -> bool {
        self.protect_sheet
    }

    /// The backup picker is open (tests).
    pub fn picker_open(&self) -> bool {
        self.picker.is_some()
    }

    /// What "Protect this room?" says: the rule, then what happens to the
    /// people already in the room.
    pub fn protect_sheet_lines(&self) -> Vec<String> {
        let mut lines = vec![migration::NEARBY_ONLY.to_string()];
        let Some(m) = self.m.as_ref() else { return lines };
        let me = m.my_slot();
        let guests: Vec<_> = m.lobby().map(|l| l.players.into_iter().filter(|p| !p.bot && p.slot != me).collect()).unwrap_or_default();
        if !guests.is_empty() {
            lines.push(migration::REJOIN.to_string());
            let away: Vec<String> = guests.iter().filter(|p| matches!(p.link, LinkKind::Direct | LinkKind::Relayed)).map(|p| who::plain(&p.name)).collect();
            if !away.is_empty() {
                lines.push(migration::not_on_wifi(&away));
            }
        }
        if self.bt_want || self.bt_status() != BtStatus::Off {
            lines.push(migration::BLUETOOTH_OFF.to_string());
        }
        lines
    }

    /// Close this room and open a nearby-only one in its place (same name,
    /// bots and difficulty; Bluetooth off, as a protected room is Wi-Fi only).
    /// The people in the room are dropped and rejoin from Nearby: a live room
    /// can't leave its relays.
    fn reopen_nearby(&mut self, ctx: &mut Ctx) {
        let (bots, difficulty) = self.m.as_ref().map_or((0, Difficulty::Normal), |m| (m.bots(), m.bot_difficulty()));
        if let Some(mut old) = self.m.take() {
            old.leave();
        }
        let mut m = Self::host_match(ctx, true);
        m.set_bot_difficulty(difficulty);
        for _ in 0..bots {
            if m.add_bot().is_err() {
                break;
            }
        }
        log::info!("[lobby] the room reopened nearby-only to be protected ({bots} bots)");
        let colour = self.bt_colour;
        *self = Self::with(m);
        self.nearby_room = true;
        self.bt_colour = colour;
    }

    /// The sheet's pairing card in `state`, without a live pairing (screenshots, layout tests).
    pub fn with_pairing_demo(mut self, state: PairState) -> LobbyScreen {
        self.pairing = PairingDriver::demo(state);
        self
    }

    /// The sheet's pairing state (tests).
    pub fn pair_state(&self) -> Option<&PairState> {
        self.pairing.state.as_ref()
    }

    /// Entered the lobby after joining.
    pub fn joined(m: OnlineMatch) -> LobbyScreen {
        Self::with(m)
    }

    /// A lobby over any match (demos, tests).
    pub fn with(m: OnlineMatch) -> LobbyScreen {
        LobbyScreen { m: Some(m), t: 0.0, toast: None, sheet_open: false, panel: FriendsPanel::new(), invite_on_open: false, opened_at: crate::online::persona::unix_now(), sheet_t: 0.0, demo_code: None, demo_nearby: false, nearby_room: false, warned: Default::default(), seat_since: HashMap::new(), warn_toast: None, back_arm: Default::default(), scroll: 0.0, problem: false, room_failure: None, seat_contacts: Vec::new(), contacts_t: f32::MAX, present: HashMap::new(), bt_want: false, bt_colour: None, pairing: PairingDriver::new(), last_update: None, pause_until: None, relays_were_up: 0, hold: Hold::default(), last_beat: None, last_end: None, go: false, picker: None, protect_sheet: false, mig_delay: Default::default() }
    }

    pub fn with_demo_code(mut self, code: &str) -> LobbyScreen {
        self.demo_code = Some(code.to_string());
        self
    }

    /// Screenshots and tests: the room reads as nearby-only.
    pub fn with_demo_nearby(mut self) -> LobbyScreen {
        self.demo_nearby = true;
        self
    }

    pub fn session(&self) -> Option<&OnlineMatch> {
        self.m.as_ref()
    }

    pub fn session_mut(&mut self) -> Option<&mut OnlineMatch> {
        self.m.as_mut()
    }

    /// The Bluetooth door of a hosted room.
    pub fn bt_status(&self) -> BtStatus {
        self.m.as_ref().and_then(|m| m.link()).map(|l| l.bluetooth()).unwrap_or(BtStatus::Off)
    }

    /// Bluetooth joiners waiting for Accept (host).
    pub fn join_prompts(&self) -> Vec<JoinPrompt> {
        self.m.as_ref().map(|m| m.join_prompts()).unwrap_or_default()
    }

    /// Open the Bluetooth door once the radio is ready and the player wants it.
    fn bluetooth_tick(&mut self, ctx: &mut Ctx) {
        if !self.bt_want || ctx.online.ble_state() != BleState::Ready {
            return;
        }
        let Some(colour) = self.bt_colour else { return };
        let Some(link) = self.m.as_ref().and_then(|m| m.link()).cloned() else { return };
        if link.bluetooth() != BtStatus::Off {
            return;
        }
        if let Err(e) = ctx.online.start_bluetooth_host(&link, colour) {
            log::warn!("[lobby] Bluetooth didn't start: {e}");
            self.bt_want = false;
            self.toast = Some((e, 3.0));
        }
    }

    /// Keep the host's Bluetooth choice for the next game on this device.
    fn remember_bluetooth(&self, on: bool, ctx: &mut Ctx) {
        if ctx.profile.bluetooth_host != on {
            ctx.profile.bluetooth_host = on;
            ctx.profile.save(ctx.data_dir);
        }
    }

    /// Milliseconds left on the 3-2-1 (everyone is ready), if it runs.
    pub fn countdown_ms(&self) -> Option<u64> {
        self.m.as_ref().and_then(|m| m.me().rematch_countdown_ms(m.now()))
    }

    /// The seated players (not me) who are not ready yet, as the host's roster shows them.
    fn not_ready_names(&self) -> Vec<String> {
        let Some(m) = self.m.as_ref() else { return Vec::new() };
        let me = m.my_slot();
        let seats = self.seat_rows();
        self.lobby()
            .players
            .iter()
            .filter(|p| p.slot != me && !p.ready)
            .map(|p| seats.iter().find(|s| s.slot == p.slot).map_or_else(|| who::plain(&p.name), |s| s.shown_name().to_string()))
            .collect()
    }

    /// One frame of the host's big button: `down` is whether it is pressed, `over` whether the
    /// pointer is still on it. A tap is Ready; a
    /// second's hold is the forced start (haptics are the caller's); anything between is nothing.
    pub fn hold_step(&mut self, down: bool, over: bool, dt: f32) -> Option<LobbyAction> {
        match self.hold.step_over(down, over, dt)? {
            HoldOut::Tap => Some(LobbyAction::Ready),
            HoldOut::Force => Some(LobbyAction::Start),
        }
    }

    fn is_host(&self) -> bool {
        self.m.as_ref().is_some_and(|m| m.is_host())
    }

    pub fn code(&self) -> Option<String> {
        self.demo_code.clone().or_else(|| {
            let m = self.m.as_ref()?;
            match m.link() {
                Some(link) => link.code(),
                // A promoted joiner runs the room without a link of its own.
                None if m.is_host() => m.room_code(),
                None => None,
            }
        })
    }

    /// How host migration stands, and whether the host may start protecting
    /// the room (nothing armed or being armed, and the lobby is open).
    fn migration(&self, show_protect: bool) -> (MigrationState, bool) {
        self.migration_at(decented_signet::sharing::now_ms(), show_protect)
    }

    /// [`Self::migration`] at `now_ms` on the wall clock.
    ///
    /// `show_protect`: the test setting "Show Protect this room (test)" (the
    /// developer panel) is on. Off, the host's lobby offers no way in.
    fn migration_at(&self, now_ms: u64, show_protect: bool) -> (MigrationState, bool) {
        let Some(m) = self.m.as_ref() else {
            return (MigrationState::Idle, false);
        };
        let state = m.migration_state();
        let shown = self.mig_delay.borrow_mut().state(&state, now_ms);
        let can = show_protect
            && m.is_host()
            && m.lobby().is_some()
            // A backup can only take over people who are signed in.
            && !m.has_guests()
            && matches!(
                state,
                MigrationState::Idle
                    | MigrationState::Refused { .. }
                    | MigrationState::Unprotected { .. }
            );
        (shown, can)
    }

    /// The invite link for this room.
    pub fn invite_url(&self) -> Option<String> {
        invite_link::build(&self.code()?)
    }

    /// The toast showing now (tests).
    pub fn toast_text(&self) -> Option<&str> {
        self.toast.as_ref().map(|(t, _)| t.as_str())
    }

    /// The line Copy puts on the clipboard (and Share sends): code and link.
    pub fn copy_line(&self) -> Option<String> {
        invite_link::copy_line(&self.code()?)
    }

    /// Copy: the code and link to the clipboard, and say so.
    fn copy(&mut self, ctx: &mut Ctx) {
        let Some(line) = self.copy_line() else {
            self.toast = Some(("The room is still opening…".into(), 2.0));
            return;
        };
        self.toast = Some(match ctx.online.platform.copy_text(&line) {
            Ok(()) => ("Copied".into(), 2.0),
            Err(e) => (format!("Couldn't copy: {e}"), 2.6),
        });
    }

    fn lobby(&self) -> LobbyView {
        self.m.as_ref().and_then(|m| m.lobby()).unwrap_or_default()
    }

    /// The seats as the lobby draws them. A contact label (and the tick) exist
    /// only for a seat that is proven present with a verified attestation
    /// whose persona is one of my contacts; every other name is the typed one.
    pub fn seat_rows(&self) -> Vec<SeatRow> {
        let Some(m) = self.m.as_ref() else { return Vec::new() };
        let me = m.me().my_slot();
        m.lobby()
            .unwrap_or_default()
            .players
            .iter()
            .map(|pl| {
                let is_me = Some(pl.slot) == me;
                // The host's lobby says bot: that is all a bot seat is, whatever the session has read yet.
                let seat = if pl.bot { Seat::Bot } else { m.seat(pl.slot) };
                let shown = if is_me { Shown::plain(&pl.name) } else { who::shown(&pl.name, &seat, &self.seat_contacts) };
                SeatRow { slot: pl.slot, name: pl.name.clone(), style: pl.style, me: is_me, seat, shown }
            })
            .collect()
    }

    /// How the Accept prompt names a joiner. A proven joiner that is one
    /// of my contacts is my label for it, with the tick and tier. Any other
    /// proven joiner is the name it typed in its Hello, plain, with no tick
    /// (any stranger with a free persona can type "Mum"), and the dim
    /// "verified key · npub…" line after it (its short npub alone when it
    /// typed nothing). A guest (no attestation) is the name it typed and "not
    /// signed in", neutral. A joiner whose attestation doesn't verify is its proven
    /// key's short npub and "unverified", no mark, with the typed name as a
    /// dim aside. Never the radio's label.
    pub fn prompt_identity(&self, pr: &JoinPrompt) -> PromptIdentity {
        let says = || (!pr.hello_name.is_empty()).then(|| format!("says \"{}\"", who::plain(&pr.hello_name)));
        match &pr.who {
            Who::Verified(info) => {
                let typed = if pr.hello_name.is_empty() { crate::online::persona::short_npub(&info.persona) } else { pr.hello_name.clone() };
                let s = who::shown_persona(&typed, &info.persona, &self.seat_contacts);
                // A joiner that typed nothing is already named by its key.
                let aside = if pr.hello_name.is_empty() { None } else { s.key_line };
                PromptIdentity { name: s.name, colour: theme::TEXT, contact: s.contact, aside }
            }
            // A guest has only a typed name: shown as that, in the plain dim colour,
            // and never looked up among my contacts.
            Who::Guest => PromptIdentity { name: who::plain(&pr.hello_name), colour: theme::TEXT_DIM, contact: None, aside: Some(NOT_SIGNED_IN.into()) },
            Who::Unverified { npub } => PromptIdentity { name: format!("{npub} · unverified"), colour: theme::DANGER, contact: None, aside: says() },
        }
    }

    fn open_sheet(&mut self, ctx: &mut Ctx) {
        self.sheet_open = true;
        self.sheet_t = 0.0;
        ctx.online.refresh_contacts_if_stale();
        self.panel.open(ctx);
    }

    /// The room as the Friends list needs it (host only, once the room has a code).
    pub fn host_info(&self, ctx: &Ctx) -> Option<HostInfo> {
        if !self.is_host() || self.nearby_only() {
            return None;
        }
        let code = self.code()?;
        // A decision, not display: the live state, never the pause hold.
        let seated = self.m.as_ref().map(|m| m.live_seated_personas()).unwrap_or_default();
        Some(HostInfo {
            code,
            host_name: ctx.online.display_name().unwrap_or_else(|| ctx.profile.name.clone()),
            copy_line: self.copy_line()?,
            expires_at: self.opened_at + INVITE_LIFETIME_SECS,
            seated,
            open_places: twang_session::host::MAX_PLAYERS.saturating_sub(self.lobby().players.len() + self.lobby().pending.len()),
        })
    }

    /// Follow the sheet's pairing: open My Signet by itself on a phone, and when it
    /// is connected show the contacts list at once.
    fn poll_pairing(&mut self, ctx: &mut Ctx) {
        let touch = crate::platform::TOUCH_PLATFORM;
        if let Some(msg) = self.pairing.poll(&mut *ctx.online.platform, touch, crate::online::persona::unix_now()) {
            self.toast = Some((msg, 4.0));
        }
        if let Some(PairState::Done(msg)) = self.pairing.state.clone() {
            self.pairing.cancel();
            self.toast = Some((msg, 3.0));
            self.seat_contacts = ctx.online.contacts();
        }
    }

    fn share(&mut self, ctx: &mut Ctx) {
        let Some(code) = self.code() else {
            self.toast = Some(("The room is still opening…".into(), 2.0));
            return;
        };
        let Some(line) = invite_link::share_line(&code, crate::release::download_url(&ctx.online.updates, &mut *ctx.online.platform).as_deref()) else { return };
        let subject = format!("Join my Twang Thang game (code {})", display_code(&code));
        self.toast = Some((
            match ctx.online.platform.share_text(&subject, &line) {
                ShareOutcome::Shared => "Invite shared.".into(),
                ShareOutcome::Copied => "Invite link copied. Paste it to a friend.".into(),
                ShareOutcome::Failed(e) => format!("Couldn't share: {e}"),
            },
            2.6,
        ));
    }

    pub fn act(&mut self, a: LobbyAction, ctx: &mut Ctx) -> Transition {
        // A nearby-only room has nothing to send, and nobody online to send it to.
        if self.nearby_only() && matches!(a, LobbyAction::Share | LobbyAction::Copy | LobbyAction::OpenInvites | LobbyAction::ConnectContacts | LobbyAction::Friends(_)) {
            return Transition::None;
        }
        match a {
            LobbyAction::Leave => {
                self.room_failure = None;
                if let Some(mut m) = self.m.take() {
                    m.leave();
                }
                ctx.online.platform.set_multicast_lock(false);
                Transition::To(Box::new(HomeScreen::new()))
            }
            // The host's hold: start now with everyone seated, ready or not.
            LobbyAction::Start => {
                if let Some(m) = self.m.as_mut() {
                    if let Err(e) = m.start() {
                        self.toast = Some((if e.contains("2 players") { "You need at least 2 players to start.".into() } else { e }, 2.4));
                    }
                }
                Transition::None
            }
            LobbyAction::Share => {
                self.share(ctx);
                Transition::None
            }
            LobbyAction::Copy => {
                self.copy(ctx);
                Transition::None
            }
            LobbyAction::OpenInvites => {
                self.open_sheet(ctx);
                Transition::None
            }
            LobbyAction::CloseInvites => {
                self.sheet_open = false;
                Transition::None
            }
            LobbyAction::ConnectContacts => {
                if ctx.online.has_contacts_grant() {
                    // Already connected: nothing to pair; the list shows them.
                    return Transition::None;
                }
                if !ctx.online.signed_in() {
                    // The grant is bound to a signed-in persona: the usual sign-in
                    // prompt (it leaves this room, as signing out of one would).
                    log::info!("contacts pairing: Connect tapped in the lobby while signed out; going to sign-in");
                    let _ = self.act(LobbyAction::Leave, ctx);
                    return Transition::To(Box::new(super::signin::SignInScreen::welcome(super::signin::After::Settings)));
                }
                if let Err(e) = self.pairing.start(ctx.online) {
                    self.toast = Some((e, 3.0));
                }
                Transition::None
            }
            LobbyAction::OpenPairingLink => {
                if let Err(e) = self.pairing.open_link(&mut *ctx.online.platform, crate::platform::TOUCH_PLATFORM, crate::online::persona::unix_now()) {
                    self.toast = Some((e, 3.0));
                }
                Transition::None
            }
            LobbyAction::ConfirmPairing => {
                self.pairing.confirm();
                Transition::None
            }
            LobbyAction::CancelPairing => {
                self.pairing.cancel();
                Transition::None
            }
            LobbyAction::Friends(a) => {
                if a == PanelAction::Connect {
                    return self.act(LobbyAction::ConnectContacts, ctx);
                }
                let host = self.host_info(ctx);
                if let Some(msg) = self.panel.act(a, ctx, host.as_ref()) {
                    self.toast = Some((msg, 2.6));
                }
                Transition::None
            }
            LobbyAction::Kick(slot) => {
                if let Some(m) = self.m.as_mut() {
                    if slot != m.my_slot() {
                        m.kick(slot);
                    }
                }
                Transition::None
            }
            LobbyAction::KickPending(peer) => {
                if let Some(m) = self.m.as_mut() {
                    m.kick_pending(peer);
                }
                Transition::None
            }
            LobbyAction::AcceptPending(peer) => {
                if let Some(m) = self.m.as_mut() {
                    m.accept_pending(peer);
                }
                Transition::None
            }
            LobbyAction::BluetoothOn => {
                self.bt_want = true;
                self.remember_bluetooth(true, ctx);
                if let Some(l) = self.m.as_ref().and_then(|m| m.link()) {
                    if matches!(l.bluetooth(), BtStatus::Failed(_)) {
                        l.stop_bluetooth();
                    }
                }
                match ctx.online.ble_state() {
                    BleState::NeedsPermission => ctx.online.ble.request_permission(),
                    BleState::Off => ctx.online.ble.request_enable(),
                    _ => {}
                }
                Transition::None
            }
            LobbyAction::BluetoothOff => {
                self.bt_want = false;
                self.remember_bluetooth(false, ctx);
                if let Some(m) = self.m.as_mut() {
                    // Knockers still waiting go; players already seated over
                    // Bluetooth keep playing.
                    m.drop_waiting_bluetooth();
                    if let Some(l) = m.link() {
                        l.stop_bluetooth();
                    }
                }
                Transition::None
            }
            LobbyAction::BluetoothSettings => {
                ctx.online.ble.open_settings();
                Transition::None
            }
            LobbyAction::Ready => {
                if let Some(m) = self.m.as_mut() {
                    // While the 3-2-1 runs the button only ever cancels: a second tap on a label that
                    // has not caught up with the first one must not ready the player again.
                    let counting = m.me().rematch_countdown_ms(m.now()).is_some();
                    let r = if counting { false } else { !m.me().is_ready() };
                    m.client_command_as(CommandKind::Tap(Some(CommandKey::Ready)), move |client| {
                        client.set_ready(r)
                    });
                }
                Transition::None
            }
            LobbyAction::HandicapDown | LobbyAction::HandicapUp => {
                let Some(m) = self.m.as_mut() else { return Transition::None };
                let now = m.me().handicap();
                let next = if a == LobbyAction::HandicapUp { now.saturating_add(1) } else { now.saturating_sub(1) };
                let next = twang_core::clamp_handicap(next);
                if next != now {
                    m.client_command_as(CommandKind::Latest(CommandKey::Handicap), move |client| {
                        client.set_handicap(next)
                    });
                    // It is my default from now on (every lobby, practice and solo).
                    ctx.profile.handicap = next;
                    ctx.profile.save(ctx.data_dir);
                }
                Transition::None
            }
            LobbyAction::Stay => {
                self.problem = false;
                Transition::None
            }
            LobbyAction::BotAdd => {
                if let Some(m) = self.m.as_mut() {
                    if let Err(e) = m.add_bot() {
                        self.toast = Some((if e.contains("full") { "The lobby is full.".into() } else { e }, 2.4));
                    }
                }
                Transition::None
            }
            LobbyAction::BotRemove => {
                if let Some(m) = self.m.as_mut() {
                    if let Err(e) = m.remove_bot() {
                        self.toast = Some((e, 2.4));
                    }
                }
                Transition::None
            }
            LobbyAction::BotDifficulty(d) => {
                if let Some(m) = self.m.as_mut() {
                    m.set_bot_difficulty(d);
                }
                Transition::None
            }
            LobbyAction::Protect => {
                if self.has_online_code() {
                    self.protect_sheet = true;
                } else {
                    self.picker = Some(0.0);
                }
                Transition::None
            }
            LobbyAction::ProtectNearby => {
                self.protect_sheet = false;
                self.reopen_nearby(ctx);
                self.picker = Some(0.0);
                Transition::None
            }
            LobbyAction::CloseProtectSheet => {
                self.protect_sheet = false;
                Transition::None
            }
            LobbyAction::ClosePicker => {
                self.picker = None;
                Transition::None
            }
            LobbyAction::ChooseBackup(slot) => {
                self.picker = None;
                if let Some(m) = self.m.as_mut() {
                    m.choose_backup(slot);
                }
                Transition::None
            }
            LobbyAction::CancelArming => {
                if let Some(m) = self.m.as_mut() {
                    m.cancel_arming();
                }
                Transition::None
            }
            LobbyAction::Consent(yes) => {
                if let Some(m) = self.m.as_mut() {
                    m.answer_consent(yes);
                }
                Transition::None
            }
        }
    }

    /// "Sam joined!" fires when a seat I invited has just become `Present`
    /// with a verified attestation (never from a seat that is checking,
    /// unverified, or merely relayed); follows the invites in flight.
    fn poll_contacts(&mut self, ctx: &mut Ctx) {
        let rows = self.seat_rows();
        let mut arrived: Vec<(nostr::PublicKey, String)> = Vec::new();
        let mut now_present: HashMap<Slot, nostr::PublicKey> = HashMap::new();
        for row in rows.iter().filter(|r| !r.me) {
            if let Seat::Present(info) = &row.seat {
                now_present.insert(row.slot, info.persona);
                if self.present.get(&row.slot) != Some(&info.persona) {
                    arrived.push((info.persona, row.shown_name().to_string()));
                }
            }
        }
        self.present = now_present;
        if let Some(m) = self.panel.tick(ctx) {
            self.toast = Some((m, 2.4));
        }
        for (k, name) in arrived {
            if self.panel.was_invited(&k) {
                self.toast = Some((format!("{name} joined!"), 2.4));
            }
        }
        // Whoever has taken a seat is no longer "Invited…": if they leave
        // again the lobby must not keep a ghost row for them.
        let seated: Vec<nostr::PublicKey> = self.present.values().copied().collect();
        for k in seated {
            self.panel.clear_invite(&k);
        }
    }

    /// Friends invited but not in the lobby yet ("Invited…" rows).
    fn invited_names(&self, ctx: &Ctx) -> Vec<String> {
        if !self.panel.has_invites() {
            return Vec::new();
        }
        let host = self.host_info(ctx);
        self.panel.invited_names(&ctx.online.friends(), host.as_ref())
    }
}

/// A nearby-only room's card: how friends join, in place of the code.
pub const NEARBY_ONLY_LINE: &str = "Same Wi-Fi only — friends join from Nearby";
/// ...and while its Bluetooth is on.
pub const NEARBY_ONLY_LINE_BT: &str = "Wi-Fi or Bluetooth here — friends join from Nearby";
/// Under it, for a host who is signed out.
pub const NEARBY_SIGNED_OUT: &str = "Nearby only. Sign in to play online.";
/// A guest's mark, on a seat and at the Accept prompt.
pub const NOT_SIGNED_IN: &str = "not signed in";

struct Layout {
    card: Rect,
    qr: Rect,
    /// Copy: under the room code, left of the QR (host only).
    copy: Rect,
    share: Rect,
    invite: Rect,
    /// Host only: the "Bots" row under the invite buttons (ZERO for a joiner).
    bots: Rect,
    list_top: f32,
    /// The list's visible window ends here: just above the big READY button.
    list_bottom: f32,
    /// How far the list can scroll so its last row ends at `list_bottom`.
    max_scroll: f32,
    row_h: f32,
    start: Rect,
    /// Host only: the protection strip under the bots row (ZERO height when it has nothing to say).
    strip: Rect,
}

impl LobbyScreen {
    fn rows(&self, ctx: &Ctx) -> usize {
        let l = self.lobby();
        l.players.len() + if self.is_host() { l.pending.len() + self.invited_names(ctx).len() } else { 0 }
    }

    fn layout(&self, ctx: &Ctx) -> Layout {
        let vp = &ctx.viewport;
        let w = vp.screen.x;
        let h = vp.screen.y;
        let top = vp.insets.top;
        let host = self.is_host();
        // A nearby-only room has no code, QR or invite buttons: a shorter card.
        let nearby = host && self.nearby_only();
        let (mig, can_protect) = self.migration(ctx.profile.show_protect);
        // A narrow phone gets a smaller QR, so the Bluetooth and status lines
        // below it can use the card's whole width.
        let narrow = widgets::narrow(w);
        // A joiner's card carries one more line when the room has a protection state.
        let card_h = if !host { 112.0 + if migration::client_note(&mig).is_some() { 24.0 } else { 0.0 } } else if nearby { if ctx.online.signed_in() { 156.0 } else { 180.0 } } else if narrow { 204.0 } else { 198.0 };
        let card = Rect::from_min_size(Vec2::new(16.0, top + 56.0), Vec2::new(w - 32.0, card_h));
        let qs = if !host { card_h - 28.0 } else if narrow { 112.0 } else { 144.0 };
        let qr = Rect::from_min_size(Vec2::new(card.max.x - 14.0 - qs, card.min.y + 14.0), Vec2::new(qs, qs));
        let copy = Rect::from_min_size(Vec2::new(card.min.x + 16.0, card.min.y + 90.0), Vec2::new(COPY_W, COPY_H));
        // Nearby-only: no Share / Invite row, so the bots row moves up under the card.
        let by = if nearby { card.max.y - 19.0 } else { card.max.y + 34.0 };
        let half = (w - 32.0 - 10.0) * 0.5;
        let share = rect_cs(Vec2::new(16.0 + half * 0.5, by), Vec2::new(half, 46.0));
        let invite = rect_cs(Vec2::new(w - 16.0 - half * 0.5, by), Vec2::new(half, 46.0));
        // Host: the bots row sits under Share / Invite and pushes the list down.
        let bots = if host { Rect::from_min_size(Vec2::new(16.0, by + 29.0), Vec2::new(w - 32.0, BOTS_ROW_H)) } else { Rect::from_min_size(Vec2::new(0.0, 0.0), Vec2::new(0.0, 0.0)) };
        // Host: the protection strip sits under the bots row and pushes the list down.
        let strip_h = if host { migration::host_strip_height(&mig, can_protect, w - 32.0) } else { 0.0 };
        let list_top = if host { by + 62.0 + BOTS_ROW_H + 4.0 + if strip_h > 0.0 { strip_h + 8.0 } else { 0.0 } } else { card.max.y + 46.0 };
        // A pill (the button, or one good word) takes the "PLAYERS" line's right end instead.
        let strip = if strip_h > 0.0 {
            Rect::from_min_size(Vec2::new(16.0, bots.max.y + 8.0), Vec2::new(w - 32.0, strip_h))
        } else if host && migration::host_strip(&mig, can_protect).is_some() {
            Rect::from_min_size(Vec2::new(w - 16.0 - migration::PILL_W, list_top - 31.0), Vec2::new(migration::PILL_W, migration::PILL_H))
        } else {
            Rect::from_min_size(Vec2::new(0.0, 0.0), Vec2::new(0.0, 0.0))
        };
        let start = rect_cs(Vec2::new(w * 0.5, h - vp.insets.bottom - 66.0), Vec2::new((w - 32.0).min(400.0), 64.0));
        let avail = start.min.y - 20.0 - list_top;
        let n = self.rows(ctx).max(1) as f32;
        let row_h = (avail / n - 8.0).clamp(40.0, 58.0);
        // Rows scroll in the window between the list's top and the READY button, which
        // floats over the screen: at the end, the last row ends a gap above the button.
        let list_bottom = start.min.y - 10.0;
        let content_h = n * (row_h + 8.0) - 8.0;
        let max_scroll = (content_h - (list_bottom - list_top)).max(0.0);
        Layout { card, qr, copy, share, invite, bots, list_top, list_bottom, max_scroll, row_h, start, strip }
    }
}

/// Where the host lobby put its header and code card, left in egui's memory
/// each frame under [`LOBBY_PROBE_ID`] for layout tests.
#[derive(Clone, Debug)]
pub struct LobbyProbe {
    pub back: egui::Rect,
    pub title: egui::Rect,
    pub pill: egui::Rect,
    pub code: egui::Rect,
    /// The Copy button, and the "Tell friends" text beside it (NOTHING when it does not fit).
    pub copy: egui::Rect,
    pub tell: egui::Rect,
    pub qr: egui::Rect,
    /// Share invite and Invite friends (NOTHING when not offered).
    pub share: egui::Rect,
    pub invite: egui::Rect,
    /// A nearby-only room's "friends join from Nearby" line (NOTHING otherwise).
    pub nearby: egui::Rect,
    pub status: egui::Rect,
    pub bt_text: egui::Rect,
    pub bt_control: egui::Rect,
    /// Host only (`None` for a joiner): the bots row, its - and + buttons and
    /// the Easy / Normal / Hard chips.
    pub bots: Option<BotsProbe>,
    /// Every listed seat, top to bottom.
    pub seats: Vec<SeatProbe>,
    /// The list's visible window, and the big READY button below it.
    pub list_view: egui::Rect,
    pub start: egui::Rect,
    /// Host only: the protection strip (NOTHING when it has nothing to say).
    pub strip: egui::Rect,
}

/// Where the host's "Bots: - N +" row put its parts (layout tests).
#[derive(Clone, Debug)]
pub struct BotsProbe {
    pub row: egui::Rect,
    pub minus: egui::Rect,
    pub plus: egui::Rect,
    pub count: u32,
    /// Easy, Normal, Hard.
    pub chips: [egui::Rect; 3],
    /// The chosen difficulty.
    pub difficulty: Difficulty,
}

/// Height of the host's bots row.
pub const BOTS_ROW_H: f32 = 40.0;

/// The parts of the bots row `r`: the label's left edge, the - and + buttons
/// (thumb sized), the count's centre and the three difficulty chips, from the
/// right edge in. Measured for a 320 dp phone: nothing overlaps.
fn bots_geometry(r: egui::Rect) -> (f32, egui::Rect, Pos2, egui::Rect, [egui::Rect; 3]) {
    let cy = r.center().y;
    let label_x = r.min.x + 12.0;
    let bs = egui::vec2(STEP_BTN, STEP_BTN);
    let minus = egui::Rect::from_center_size(Pos2::new(label_x + 30.0 + 8.0 + STEP_BTN * 0.5, cy), bs);
    let count = Pos2::new(minus.max.x + 11.0, cy);
    let plus = egui::Rect::from_center_size(Pos2::new(count.x + 11.0 + STEP_BTN * 0.5, cy), bs);
    let (cw, gap) = (42.0, 3.0);
    let mut chips = [egui::Rect::NOTHING; 3];
    let right = r.max.x - 8.0;
    for (i, c) in chips.iter_mut().enumerate() {
        let x1 = right - (2 - i) as f32 * (cw + gap);
        *c = egui::Rect::from_min_max(Pos2::new(x1 - cw, cy - 13.0), Pos2::new(x1, cy + 13.0));
    }
    (label_x, minus, count, plus, chips)
}

/// The small robot a bot seat wears beside its name.
fn robot_badge(p: &egui::Painter, c: Pos2, col: Color32) {
    let st = Stroke::new(1.3_f32, col);
    let head = egui::Rect::from_center_size(c + egui::vec2(0.0, 1.0), egui::vec2(14.0, 10.0));
    p.rect(head, 3.0, Color32::TRANSPARENT, st, StrokeKind::Inside);
    p.circle_filled(c + egui::vec2(-3.0, 1.0), 1.4, col);
    p.circle_filled(c + egui::vec2(3.0, 1.0), 1.4, col);
    p.line_segment([c + egui::vec2(0.0, -4.0), c + egui::vec2(0.0, -7.0)], st);
    p.circle_filled(c + egui::vec2(0.0, -7.5), 1.5, col);
}

/// Where one seat row put its parts (layout tests).
#[derive(Clone, Debug)]
pub struct SeatProbe {
    pub slot: Slot,
    pub row: egui::Rect,
    pub name: egui::Rect,
    pub handicap: egui::Rect,
    /// The " you" label ([`egui::Rect::NOTHING`] when it did not fit).
    pub you: egui::Rect,
    /// My seat only: the - and + buttons.
    pub minus: Option<egui::Rect>,
    pub plus: Option<egui::Rect>,
    pub ready: Option<egui::Rect>,
    pub kick: Option<egui::Rect>,
    /// The name, mark and handicap must end by this x.
    pub name_right: f32,
}

impl Default for LobbyProbe {
    fn default() -> Self {
        let n = egui::Rect::NOTHING;
        LobbyProbe { back: n, title: n, pill: n, code: n, copy: n, tell: n, qr: n, share: n, invite: n, nearby: n, status: n, bt_text: n, bt_control: n, bots: None, seats: Vec::new(), list_view: n, start: n, strip: n }
    }
}

/// The Copy button under the room code.
pub const COPY_W: f32 = 84.0;
pub const COPY_H: f32 = 34.0;

/// The side of the -/+ buttons on a seat row (a thumb tap).
pub const STEP_BTN: f32 = 32.0;

/// What decides where a seat row's right-hand parts go.
#[derive(Clone, Copy, Debug)]
pub struct SeatKind {
    /// My own seat: it gets the -/+ buttons.
    pub me: bool,
    /// I am the host: the other seats get a kick button.
    pub host: bool,
    pub link: LinkKind,
    pub ready: bool,
    pub rtt_ms: Option<u32>,
}

/// The right-hand parts of one seat row, from the right edge in. The name, its
/// mark and the handicap get the space left of `name_right`.
#[derive(Clone, Copy, Debug)]
pub struct SeatGeo {
    pub stepper: Option<(egui::Rect, egui::Rect)>,
    pub kick: Option<egui::Rect>,
    /// Right edge of the signal bars, and of the link label / "NN ms" text.
    pub bars_right: f32,
    pub label_right: f32,
    pub ready: Option<egui::Rect>,
    pub name_right: f32,
}

/// Lay out the right side of the seat row `r`: [-/+ or kick] [READY] [link + bars],
/// measured, so the name keeps whatever is left and nothing overlaps.
pub fn seat_geometry(p: &egui::Painter, r: egui::Rect, k: SeatKind) -> SeatGeo {
    let text_w = |t: &str, f: egui::FontId| p.layout_no_wrap(t.to_string(), f, Color32::WHITE).size().x;
    let cy = r.center().y;
    let mut rx = r.max.x - 14.0;
    let (mut stepper, mut kick) = (None, None);
    if k.me {
        let bs = egui::vec2(STEP_BTN, STEP_BTN);
        let plus = egui::Rect::from_center_size(Pos2::new(rx - STEP_BTN * 0.5, cy), bs);
        let minus = egui::Rect::from_center_size(Pos2::new(plus.min.x - 4.0 - STEP_BTN * 0.5, cy), bs);
        stepper = Some((minus, plus));
        rx = minus.min.x - 8.0;
    } else if k.host {
        kick = Some(egui::Rect::from_center_size(Pos2::new(rx - 13.0, cy), egui::vec2(30.0, 30.0)));
        rx -= 38.0;
    }
    let bars_right = rx;
    let mut ms_w = 0.0;
    if k.link != LinkKind::Local {
        rx -= 26.0;
        if let Some(ms) = k.rtt_ms {
            ms_w = text_w(&format!("{ms} ms"), theme::body(10.5));
        }
    }
    let label_right = rx;
    let label_w = text_w(link_label(k.link), theme::ui_bold(11.0)).max(ms_w);
    // On a narrow host screen RELAYED shares this row with READY and
    // the kick button. Keep room for the name without shrinking the controls.
    let narrow = widgets::narrow(r.width() + 32.0);
    let gap = if narrow && k.link == LinkKind::Relayed { 6.0 } else { 10.0 };
    rx -= label_w + gap;
    let mut ready = None;
    // My own READY is the big button under the list: no pill on my own seat (it is
    // the row that needs the room, for -/+).
    if k.ready && !k.me && k.link != LinkKind::Local {
        let pw = if narrow { 46.0 } else { 54.0 };
        ready = Some(egui::Rect::from_center_size(Pos2::new(rx - pw * 0.5, cy), egui::vec2(pw, 22.0)));
        rx -= pw + 6.0;
    }
    SeatGeo { stepper, kick, bars_right, label_right, ready, name_right: rx - 4.0 }
}

pub const LOBBY_PROBE_ID: &str = "lobby-probe";
/// Layout tests put an `f32` here to scroll the player list (taken once).
pub const LOBBY_SCROLL_ID: &str = "lobby-scroll";

/// The host card's Bluetooth line: text, dot colour, and the button beside it.
type BtLine = (String, Color32, Option<BtControl>);

/// What sits beside the Bluetooth line: the on/off switch, or a button for a
/// radio state the switch can't fix.
#[derive(Clone, Debug, PartialEq)]
enum BtControl {
    Switch(bool),
    Button(&'static str, LobbyAction),
}

/// The line under the room code while Bluetooth is not on.
const BT_HINT: &str = "Bluetooth · Let phones nearby join without Wi-Fi";
/// …and its shorter wording for a narrow card.
const BT_HINT_SHORT: &str = "Bluetooth · Join without Wi-Fi";

/// The wordings to try for a Bluetooth line, longest first: the whole line, a
/// shorter one, then just the word before the first " · " (so "Bluetooth" is
/// always shown in full).
fn bt_choices(text: &str) -> Vec<&str> {
    let mut v = vec![text];
    if text == BT_HINT {
        v.push(BT_HINT_SHORT);
    }
    if let Some((head, _)) = text.split_once(" · ") {
        v.push(head);
    }
    v
}

/// The host card's Bluetooth line for the door's state, the radio's, and
/// whether the host's switch is on.
fn bt_line(door: BtStatus, radio: BleState, want: bool) -> Option<BtLine> {
    let dim = theme::TEXT_DIM;
    let off_line = || (BT_HINT.to_string(), dim, Some(BtControl::Switch(false)));
    Some(match (door, radio) {
        (_, BleState::Unsupported) => return None,
        (BtStatus::On { room }, _) => (format!("Bluetooth on · room {room}"), color::player_egui(2), Some(BtControl::Switch(true))),
        (BtStatus::Failed(why), _) => (why, theme::DANGER, Some(BtControl::Button("Retry", LobbyAction::BluetoothOn))),
        // The switch is off: nothing is advertised, whatever the radio is doing.
        (BtStatus::Off, _) if !want => off_line(),
        (BtStatus::Off, BleState::Ready) => ("Opening Bluetooth…".to_string(), dim, Some(BtControl::Switch(true))),
        (BtStatus::Off, BleState::NeedsPermission) => ("Bluetooth needs your permission".to_string(), dim, Some(BtControl::Button("Allow", LobbyAction::BluetoothOn))),
        (BtStatus::Off, BleState::PermissionDenied) => ("Bluetooth is blocked for this app".to_string(), theme::DANGER, Some(BtControl::Button("Settings", LobbyAction::BluetoothSettings))),
        (BtStatus::Off, BleState::Off) => ("Bluetooth is switched off".to_string(), dim, Some(BtControl::Button("Switch on", LobbyAction::BluetoothOn))),
    })
}

fn link_label(k: LinkKind) -> &'static str {
    match k {
        LinkKind::Local => "HOST",
        LinkKind::Lan => "LAN",
        LinkKind::Direct => "DIRECT",
        LinkKind::Relayed => "RELAYED",
        LinkKind::Bluetooth => "BT",
    }
}

/// The second line of a pending joiner's row.
fn pending_label(k: LinkKind) -> &'static str {
    match k {
        LinkKind::Lan => "Confirming · same Wi-Fi",
        LinkKind::Bluetooth => "Confirming · Bluetooth",
        LinkKind::Relayed => "Confirming · via relay",
        _ => "Confirming · via the internet",
    }
}

/// The card's text for a room that failed to open. `text` (which probes the
/// network) runs once per failure: the answer is kept while the link keeps
/// failing for the same reason, dropped the moment the link is fine again
/// (reopened or recovered), and worked out afresh for the next failure.
fn room_failure_note(cache: &mut Option<(String, String)>, failure: Option<String>, text: impl FnOnce(&str) -> String) -> Option<String> {
    let Some(why) = failure else {
        *cache = None;
        return None;
    };
    match cache {
        Some((was, shown)) if *was == why => Some(shown.clone()),
        _ => {
            let shown = text(&why);
            *cache = Some((why, shown.clone()));
            Some(shown)
        }
    }
}

impl Screen for LobbyScreen {
    /// The invite sheet closes first; then Back must be pressed twice, so a
    /// stray press never drops the room.
    fn back(&mut self, ctx: &mut Ctx) -> Transition {
        // Back on the backup's question is "No thanks".
        if self.migration(false).0 == MigrationState::ConsentRequested {
            return self.act(LobbyAction::Consent(false), ctx);
        }
        if self.picker.is_some() {
            return self.act(LobbyAction::ClosePicker, ctx);
        }
        if self.protect_sheet {
            return self.act(LobbyAction::CloseProtectSheet, ctx);
        }
        // Over the host-problem modal Back means Leave, at once.
        if self.problem {
            return self.act(LobbyAction::Leave, ctx);
        }
        if self.sheet_open {
            return self.act(LobbyAction::CloseInvites, ctx);
        }
        if self.back_arm.press() {
            return self.act(LobbyAction::Leave, ctx);
        }
        self.toast = Some(("Press Back again to leave the room.".into(), super::BackArm::WINDOW));
        Transition::None
    }

    /// A room is not a live match: an invite is offered here, and taking it
    /// leaves the room ([`Screen::release`]).
    fn holds_link_prompts(&self) -> bool {
        false
    }

    fn link_prompt_note(&self) -> Option<&'static str> {
        Some(super::LEAVE_NOTE)
    }

    fn release(&mut self, ctx: &mut Ctx) {
        let _ = self.act(LobbyAction::Leave, ctx);
    }

    /// The app went to the background or lost focus: a phone that is not looking is not
    /// ready (the host's included), and must not hold up or start the 3-2-1 for the others.
    fn on_background(&mut self, _ctx: &mut Ctx) {
        if let Some(m) = self.m.as_mut() {
            if m.me().is_ready() {
                m.client_command_as(CommandKind::Latest(CommandKey::Ready), |client| {
                    client.set_ready(false)
                });
            }
        }
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::Lobby
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        self.t += ctx.dt;
        self.sheet_t += ctx.dt;
        let now = std::time::Instant::now();
        if let Some(prev) = self.last_update {
            if now.duration_since(prev) > PAUSE_GAP && now.duration_since(prev) < std::time::Duration::from_secs(60) {
                self.pause_until = Some(now + PAUSE_HOLD);
            }
        }
        self.last_update = Some(now);
        self.back_arm.tick(ctx.dt);
        ctx.thumbs.take_taps();
        if let Some((_, left)) = self.toast.as_mut() {
            *left -= ctx.dt;
            if *left <= 0.0 {
                self.toast = None;
            }
        }
        self.contacts_t += ctx.dt;
        if self.contacts_t >= 2.0 {
            self.contacts_t = 0.0;
            self.seat_contacts = ctx.online.contacts();
        }
        self.poll_pairing(ctx);
        self.poll_contacts(ctx);
        if self.invite_on_open {
            if let Some(host) = self.host_info(ctx) {
                self.invite_on_open = false;
                if let Some(message) = self.panel.act(PanelAction::InviteSelected, ctx, Some(&host)) {
                    self.toast = Some((message, 3.2));
                }
            }
        }
        self.bluetooth_tick(ctx);
        let Some(m) = self.m.as_mut() else { return Transition::None };
        let before = m.lobby().map(|l| l.players.len()).unwrap_or(0);
        let evs = m.advance(ctx.dt);
        for ev in &evs {
            let n = match ev {
                SessionEvent::HostLeft => NoticeScreen::host_left(),
                // A Keep says why before it closes the link: that first.
                SessionEvent::Removed { reason } => NoticeScreen::removed(reason),
                SessionEvent::Disconnected(why) => NoticeScreen::lost_connection(why),
                SessionEvent::MatchStarted => {
                    self.go = true;
                    continue;
                }
                _ => continue,
            };
            if let Some(mut m) = self.m.take() {
                m.leave();
            }
            return Transition::To(Box::new(n));
        }
        // Asked to be the backup: the question comes before anything open.
        if m.migration_state() == MigrationState::ConsentRequested {
            self.sheet_open = false;
            self.picker = None;
            self.protect_sheet = false;
        }
        // One twang on each number of the 3-2-1 (a restarted countdown sounds again).
        let end = m.me().rematch_ends_at();
        if end != self.last_end {
            self.last_end = end;
            self.last_beat = None;
        }
        if let Some(ms) = m.me().rematch_countdown_ms(m.now()) {
            super::game::count_beat(ctx.audio, &mut self.last_beat, ms);
        }
        let after = m.lobby().map(|l| l.players.len()).unwrap_or(0);
        // The host was caught lying about this player's own seat: the modal,
        // once per connection.
        if m.take_host_problem() {
            log::warn!("[lobby] the host lied about my seat");
            self.problem = true;
            self.sheet_open = false;
        }
        // A seat that could not be proven (or whose persona doesn't verify):
        // say so once (the list shows "unverified"; Leave is always there).
        // Only once the seat has settled: a seat still being checked, or one
        // younger than the Checking window (whatever its first epoch said),
        // says nothing yet. A warning still up when its seat proves present
        // goes away.
        if let Some(l) = m.lobby() {
            let me = m.me().my_slot();
            let t = self.t;
            for pl in l.players.iter().filter(|p| Some(p.slot) != me && !p.bot) {
                let seat = m.seat(pl.slot);
                let age = t - *self.seat_since.entry(pl.slot).or_insert(t);
                match &seat {
                    Seat::Present(_) => {
                        if self.warn_toast.as_ref().is_some_and(|(s, _)| *s == pl.slot) {
                            let w = self.warn_toast.take().map(|(_, w)| w);
                            if self.toast.as_ref().map(|(shown, _)| shown) == w.as_ref() {
                                self.toast = None;
                            }
                        }
                    }
                    // A bot is the host's own: nothing to prove, nothing to warn about.
                    // Nor about a guest: it claims nothing beyond its typed name.
                    Seat::Checking | Seat::Bot | Seat::Guest => {}
                    // Once per seat per connection: a seat that warned stays warned
                    // (it clears only when the player leaves the seat).
                    Seat::Unproven | Seat::Unverified(_) if age >= SEAT_SETTLE_SECS => {
                        if self.warned.insert(pl.slot) {
                            log::info!("[lobby] slot {} unverified: {seat:?}", pl.slot);
                            if !self.problem {
                                self.toast = seat_warning(&who::plain(&pl.name), &seat).map(|w| (w, 4.0));
                                self.warn_toast = self.toast.as_ref().map(|(w, _)| (pl.slot, w.clone()));
                            }
                        }
                    }
                    Seat::Unproven | Seat::Unverified(_) => {}
                }
            }
            self.warned.retain(|s| l.players.iter().any(|p| p.slot == *s));
            self.seat_since.retain(|s, _| l.players.iter().any(|p| p.slot == *s));
        }
        if after > before && self.t > 0.5 {
            ctx.audio.play(Sfx::Beat { go: false });
        }
        // Signed in, but seated as a guest: said once, quietly, when nothing else is.
        if self.toast.is_none() && !self.problem && m.take_unchecked_sign_in() {
            self.toast = Some((UNCHECKED_TEXT.into(), 4.0));
        }
        let refused = m.take_refusals();
        if !refused.is_empty() {
            self.toast = Some(("Someone tried to join online without a My Signet sign-in, so they weren't let in.".into(), 3.4));
        }
        if let Some(link) = m.link() {
            let peers = m.verified_personas().len();
            ctx.online.dev.net = crate::online::NetStats { role: "host", rtt_ms: None, relays: link.relays(), peers, code: link.code() };
        } else if !m.is_host() {
            ctx.online.dev.net = crate::online::NetStats { role: "joiner", rtt_ms: m.me().rtt_ms(), ..Default::default() };
        }
        if matches!(m.me().phase(), ClientPhase::Countdown | ClientPhase::Playing) {
            let m = self.m.take().expect("match");
            ctx.online.platform.set_multicast_lock(false);
            let g = GameScreen::with_match(m.into(), ctx.opts);
            // The 3-2-1 was this screen's: play begins at once, on GO.
            if self.go {
                ctx.audio.play(Sfx::Go);
                return Transition::To(Box::new(g.with_go()));
            }
            return Transition::To(Box::new(g));
        }
        Transition::None
    }

    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let l = self.layout(ctx);
        let host = self.is_host();
        let accent = Rgba::hex(0x22d3ee);
        canvas.soft_rect(l.card.center(), l.card.size() * 0.5, 16.0, 22.0, Rgba::hex(0x7c3aed).intensity(0.05), 1.0);
        let lobby = self.lobby();
        let me = self.m.as_ref().map(|m| m.my_slot());
        for (i, p) in lobby.players.iter().enumerate() {
            let y = l.list_top - self.scroll.clamp(0.0, l.max_scroll) + i as f32 * (l.row_h + 8.0) + l.row_h * 0.5;
            if y < l.list_top || y > l.list_bottom {
                continue;
            }
            let c = Vec2::new(16.0 + 26.0, y);
            let col = p.style.mid_rgba();
            let pulse = if p.ready { 1.0 + 0.1 * (self.t * 3.0 + i as f32).sin() } else { 1.0 };
            canvas.glow(c, 26.0 * pulse, col.intensity(0.55));
            let _ = me;
        }
        if host {
            let n = lobby.players.len();
            // Glowing while Ready is still to be pressed.
            if n >= 2 && self.m.as_ref().is_some_and(|m| !m.me().is_ready()) {
                widgets::button_glow(canvas, l.start, Rgba::hex(0xa3e635), 1.0);
            }
            if !self.sheet_open && !self.nearby_only() {
                canvas.soft_rect(l.qr.center(), l.qr.size() * 0.5 + Vec2::splat(4.0), 10.0, 14.0, accent.intensity(0.12), 1.0);
            }
        } else if self.m.as_ref().is_some_and(|m| !m.me().is_ready()) {
            widgets::button_glow(canvas, l.start, accent, 0.9);
        }
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let l = self.layout(ctx);
        // Layout tests set the scroll through egui's memory.
        if let Some(s) = egui.data_mut(|d| d.remove_temp::<f32>(egui::Id::new(LOBBY_SCROLL_ID))) {
            self.scroll = s;
        }
        self.scroll = self.scroll.clamp(0.0, l.max_scroll);
        let scroll = self.scroll;
        let list_view = egui::Rect::from_min_max(Pos2::new(0.0, l.list_top - 4.0), Pos2::new(ctx.viewport.screen.x, l.list_bottom));
        let vp = ctx.viewport;
        let w = vp.screen.x;
        let host = self.is_host();
        let p = egui.layer_painter(egui::LayerId::background());
        let lobby = self.lobby();
        let (mig, can_protect) = self.migration(ctx.profile.show_protect);
        let asked = mig == MigrationState::ConsentRequested;
        let my_slot = self.m.as_ref().map(|m| m.my_slot());
        let seats = self.seat_rows();
        let mut act: Option<LobbyAction> = None;
        let mut bt_button: Option<(egui::Rect, BtControl)> = None;
        let prompts = if host { self.join_prompts() } else { Vec::new() };
        let mut accepts: Vec<(egui::Rect, LobbyAction)> = Vec::new();

        // Header.
        let title = if host { "YOUR GAME".to_string() } else { "LOBBY".to_string() };
        let n = lobby.players.len();
        let (mode, mode_col) = match n {
            0 | 1 => ("NEED 2+", theme::TEXT_FAINT),
            2 => ("DUEL", theme::ACCENT),
            _ => ("PARTY", color::player_egui(2)),
        };
        let mg = p.layout_no_wrap(mode.to_string(), theme::ui_bold(12.0), mode_col);
        let mr = egui::Rect::from_center_size(Pos2::new(w - 16.0 - (mg.size().x + 22.0) * 0.5, vp.insets.top + 25.0), mg.size() + egui::vec2(22.0, 12.0));
        p.rect(mr, 12.0, theme::PANEL, Stroke::new(1.0_f32, mode_col.gamma_multiply(0.7)), StrokeKind::Inside);
        p.galley(mr.center() - mg.size() * 0.5, mg, mode_col);
        // Between Back and the mode pill, never over either.
        let back_right = widgets::back_rect(&vp).max.x;
        let title_rect = widgets::header_title(&p, w, vp.insets.top + 25.0, &title, 20.0, 2.5, back_right, mr.min.x);
        let mut probe = LobbyProbe { back: widgets::back_rect(&vp).to_egui(), title: title_rect, pill: mr, ..LobbyProbe::default() };
        // Code card.
        let card = l.card.to_egui();
        widgets::card(&p, card, theme::PANEL_EDGE);
        let code = self.code();
        let nearby = host && self.nearby_only();
        if host && nearby {
            // No relays: the code and QR reach nobody. Say how friends join.
            widgets::section(&p, Pos2::new(card.min.x + 18.0, card.min.y + 22.0), "NEARBY ONLY");
            let line = if matches!(self.bt_status(), BtStatus::On { .. }) { NEARBY_ONLY_LINE_BT } else { NEARBY_ONLY_LINE };
            let g = p.layout(line.to_string(), theme::ui_bold(17.0), theme::TEXT, card.width() - 34.0);
            probe.nearby = egui::Rect::from_min_size(Pos2::new(card.min.x + 16.0, card.min.y + 40.0), g.size());
            p.galley(probe.nearby.min, g, theme::TEXT);
            if !ctx.online.signed_in() {
                let at = Pos2::new(card.min.x + 16.0, card.max.y - 84.0);
                widgets::text_choice(&p, at, &[NEARBY_SIGNED_OUT], theme::body(12.5), theme::TEXT_DIM, card.width() - 32.0);
            }
        }
        if host && !nearby {
            widgets::section(&p, Pos2::new(card.min.x + 18.0, card.min.y + 22.0), "ROOM CODE");
            let code_txt = code.as_deref().map(display_code).unwrap_or_else(|| "··· ···".into());
            let qr = l.qr.to_egui();
            // The code sits left of the QR; it shrinks rather than run under it.
            let code_room = qr.min.x - 8.0 - (card.min.x + 16.0);
            let base = if code_room > 230.0 { 46.0 } else { 40.0 };
            let code_size = widgets::fit_size(&p, &code_txt, theme::stat, base, 24.0, code_room);
            let cr = p.text(Pos2::new(card.min.x + 16.0, card.min.y + 64.0), Align2::LEFT_CENTER, &code_txt, theme::stat(code_size), theme::TEXT);
            // The Copy button sits under the code (its own button, drawn with the
            // others below); "Tell friends this code" takes what room is left beside it.
            let copy = l.copy.to_egui();
            let tell_x = copy.max.x + 8.0;
            let tell_room = card.min.x + 16.0 + code_room - tell_x;
            if tell_room >= 70.0 {
                let tell = widgets::text_choice(&p, Pos2::new(tell_x, copy.center().y), &["Tell friends this code", "Tell friends"], theme::ui_bold(14.0), theme::ACCENT, tell_room);
                probe.tell = tell;
            }
            probe.copy = copy;
            probe.code = cr;
            probe.qr = qr;
            probe.share = l.share.to_egui();
            probe.invite = l.invite.to_egui();
        }
        if host {
            let qr = l.qr.to_egui();
            let inner_r = card.max.x - 14.0;
            let link = self.m.as_ref().and_then(|m| m.link().cloned());
            let (status, ok) = match &link {
                Some(lk) => match room_failure_note(&mut self.room_failure, lk.failure(), crate::online::room_failure_text) {
                    Some(text) => (text, false),
                    None if !lk.is_ready() => ("Opening the room…".to_string(), true),
                    None => {
                        let (live_up, total) = lk.relays();
                        if live_up > 0 {
                            self.relays_were_up = live_up;
                        }
                        let paused = self.pause_until.is_some_and(|t| std::time::Instant::now() < t);
                        let up = held_relays(live_up, total, self.relays_were_up, paused);
                        if nearby {
                            ("Open on this Wi-Fi".to_string(), true)
                        } else if total == 0 {
                            ("Same Wi-Fi only · join from Nearby".to_string(), true)
                        } else if up == 0 {
                            ("Same Wi-Fi only until the relays connect".to_string(), true)
                        } else {
                            (format!("Online · {up} of {total} relays"), true)
                        }
                    }
                },
                None if nearby => ("Open on this Wi-Fi".to_string(), true),
                None => ("Online · or scan the QR".to_string(), true),
            };
            // Both lines below sit under the QR when the card is tall enough
            // for it (always on a narrow phone), so they get the card's width.
            let sy = card.max.y - 26.0;
            let dot = Pos2::new(card.min.x + 22.0, sy);
            p.circle_filled(dot, 4.0, if ok { color::player_egui(2) } else { theme::DANGER });
            let status = widgets::fit_text(&p, &status, theme::body(12.5), inner_r - (dot.x + 12.0));
            probe.status = p.text(Pos2::new(dot.x + 12.0, sy), Align2::LEFT_CENTER, status, theme::body(12.5), theme::TEXT_DIM);
            // Bluetooth: the same room, reachable without any network.
            let by = card.max.y - 58.0;
            let bt_state = ctx.online.ble_state();
            let bt_line: Option<BtLine> = bt_line(self.bt_status(), bt_state, self.bt_want);
            if let Some((text, col, ctl)) = bt_line {
                let dot = Pos2::new(card.min.x + 22.0, by);
                p.circle_filled(dot, 4.0, col);
                let free = nearby || by - 14.0 > qr.max.y + 4.0;
                let right = if free { inner_r } else { qr.min.x - 14.0 };
                let control_x = right - 42.0;
                let text_w = (control_x - 42.0 - 4.0 - (dot.x + 12.0)).max(40.0);
                let text = widgets::fit_choice(&p, &bt_choices(&text), theme::body(12.5), text_w);
                probe.bt_text = p.text(Pos2::new(dot.x + 12.0, by), Align2::LEFT_CENTER, text, theme::body(12.5), theme::TEXT_DIM);
                if let Some(ctl) = ctl {
                    let br = egui::Rect::from_center_size(Pos2::new(control_x, by), egui::vec2(84.0, 28.0));
                    probe.bt_control = br;
                    bt_button = Some((br, ctl));
                }
            }
            match self.invite_url() {
                _ if nearby => {}
                Some(url) => {
                    widgets::qr(&p, l.qr.to_egui(), &url);
                }
                None => {
                    p.rect_filled(l.qr.to_egui(), 8.0, Color32::from_rgba_premultiplied(14, 16, 36, 255));
                    widgets::spinner(&p, l.qr.to_egui().center(), 16.0, self.t, theme::ACCENT);
                }
            }
        } else {
            let ready = self.m.as_ref().is_some_and(|m| m.me().is_ready());
            widgets::spinner(&p, Pos2::new(card.min.x + 32.0, card.center().y), 12.0, self.t, theme::ACCENT);
            let head = "Waiting for everyone to be ready".to_string();
            let g = p.layout(head, theme::ui_bold(17.0), theme::TEXT, card.width() - 80.0);
            let gh = g.size().y;
            p.galley(Pos2::new(card.min.x + 60.0, card.center().y - gh - 2.0), g, theme::TEXT);
            let sub = if ready { "You're ready. It starts when everyone is." } else { "Tap Ready when you are." };
            p.text(Pos2::new(card.min.x + 60.0, card.center().y + 4.0), Align2::LEFT_TOP, sub, theme::body(13.0), theme::TEXT_DIM);
            // How the room stands for a backup: protected, or why not.
            if let Some((tone, text)) = migration::client_note(&mig) {
                migration::draw_note(&p, egui::Rect::from_min_max(Pos2::new(card.min.x + 16.0, card.center().y + 22.0), Pos2::new(card.max.x - 16.0, card.max.y - 6.0)), tone, &text);
            }
        }

        // Player list.
        let label = format!("PLAYERS  {}/8", n);
        widgets::section(&p, Pos2::new(18.0, l.list_top - 16.0), &label);
        let rows_w = w - 32.0;
        let all = p.clone();
        let p = p.with_clip_rect(list_view);
        let mut y = l.list_top - scroll;
        let mut kicks: Vec<(egui::Rect, LobbyAction)> = Vec::new();
        // My seat's -/+ rects and the handicap they show.
        let mut steppers: Vec<(egui::Rect, egui::Rect, u8)> = Vec::new();
        for pl in &lobby.players {
            let r = egui::Rect::from_min_size(Pos2::new(16.0, y), egui::vec2(rows_w, l.row_h));
            let me = Some(pl.slot) == my_slot;
            let seat = seats.iter().find(|s| s.slot == pl.slot);
            p.rect(r, 14.0, Color32::from_rgba_premultiplied(10, 12, 30, 220), Stroke::new(1.0_f32, if me { pl.style.mid_egui().gamma_multiply(0.6) } else { theme::PANEL_EDGE }), StrokeKind::Inside);
            let orb = Pos2::new(r.min.x + 26.0, r.center().y);
            widgets::style_disc(&p, orb, 10.0, &pl.style);
            p.circle_filled(orb + egui::vec2(-3.0, -3.0), 3.5, Color32::from_white_alpha(110));
            if me {
                widgets::style_ring(&p, orb, 15.0, 1.5, &pl.style, 0.8);
            }
            // A bot is always ready: no ring, no tick.
            let is_bot = pl.bot;
            if pl.ready && pl.link == LinkKind::Local && !is_bot {
                p.circle_stroke(orb, 15.0, Stroke::new(1.0_f32, color::player_egui(2)));
            }
            let name_x = r.min.x + 50.0;
            let geo = seat_geometry(&p, r, SeatKind { me, host, link: pl.link, ready: pl.ready, rtt_ms: pl.rtt_ms });
            // Right side: [stepper | kick] [READY] [LINK + bars], laid out by `seat_geometry`.
            if let Some(kr) = geo.kick {
                kicks.push((kr, LobbyAction::Kick(pl.slot)));
            }
            // My own seat shows what I asked for at once; the others, what the host holds.
            let hc = if me { self.m.as_ref().map_or(pl.handicap, |m| m.me().handicap()) } else { pl.handicap };
            if let Some((minus, plus)) = geo.stepper {
                steppers.push((minus, plus, hc));
            }
            if pl.link != LinkKind::Local {
                widgets::rtt_bars(&p, Pos2::new(geo.bars_right - 18.0, r.center().y + 7.0), pl.rtt_ms.or(Some(999)), if pl.link == LinkKind::Lan { color::player_egui(2) } else { theme::ACCENT });
                if let Some(ms) = pl.rtt_ms {
                    p.text(Pos2::new(geo.label_right, r.center().y + 9.0), Align2::RIGHT_CENTER, format!("{ms} ms"), theme::body(10.5), theme::TEXT_FAINT);
                }
            }
            let ly = if pl.link == LinkKind::Local { r.center().y } else { r.center().y - 6.0 };
            if is_bot {
                p.text(Pos2::new(geo.label_right, ly), Align2::RIGHT_CENTER, "BOT", theme::ui_bold(11.0), theme::TEXT_FAINT);
            } else {
                p.text(Pos2::new(geo.label_right, ly), Align2::RIGHT_CENTER, link_label(pl.link), theme::ui_bold(11.0), if pl.link == LinkKind::Local { theme::GOLD } else { theme::TEXT_DIM });
            }
            if let Some(rr) = geo.ready {
                p.rect(rr, 11.0, color::player_egui(2).gamma_multiply(0.2), Stroke::new(1.0_f32, color::player_egui(2)), StrokeKind::Inside);
                p.text(rr.center(), Align2::CENTER_CENTER, "READY", theme::ui_bold(10.5), color::player_egui(2));
            }
            // Only a seat proven present shows its persona; every other seat
            // shows the plain `Hello` name, dimmed, with a spinner (checking)
            // or the "unverified" mark. A guest's typed name is plain, with a
            // quiet "not signed in" where there is room for it.
            let shown = seat.map_or_else(|| who::plain(&pl.name), |s| s.shown_name().to_string());
            let present = seat.is_some_and(|s| s.seat.is_present()) || is_bot;
            let guest = seat.is_some_and(|s| s.seat == Seat::Guest);
            let key_line = if guest { Some(NOT_SIGNED_IN) } else { seat.and_then(|s| s.shown.key_line.as_deref()) };
            let ny = if key_line.is_some() { r.center().y - 7.0 } else { r.center().y };
            // What follows the name on its line: the seat mark, then the handicap.
            let name_font = theme::ui_bold(16.0);
            let text_w = |t: &str, f: &egui::FontId| p.layout_no_wrap(t.to_string(), f.clone(), Color32::WHITE).size().x;
            let hc_txt = crate::util::handicap_text(hc);
            let hc_font = theme::ui_bold(11.5);
            // A bot's handicap is always 1.0: not worth the room.
            let hc_w = if is_bot { 0.0 } else { text_w(&hc_txt, &hc_font) };
            let unv_font = theme::ui_bold(11.0);
            let tier = seat.and_then(|s| s.contact()).map(|c| tier_badge(c.tier));
            let tier_w = tier.map_or(0.0, |t| 4.0 + text_w(t, &theme::ui_bold(10.5)) + 8.0);
            let after_name = 10.0
                + match seat.map(|s| &s.seat) {
                    Some(Seat::Present(_)) => (if seat.is_some_and(|s| s.tick()) { 12.0 } else { -6.0 }) + tier_w,
                    Some(Seat::Checking) => 18.0,
                    Some(Seat::Bot) => 24.0,
                    Some(Seat::Guest) => -6.0,
                    _ => text_w("unverified", &unv_font) + 6.0,
                };
            let room = geo.name_right - name_x - after_name - hc_w - 6.0;
            let shown = widgets::fit_text(&p, &shown, name_font.clone(), room.max(18.0));
            let nr = p.text(Pos2::new(name_x, ny), Align2::LEFT_CENTER, &shown, name_font, if present || guest { theme::TEXT } else { theme::TEXT_DIM });
            if let Some(k) = key_line {
                let k = widgets::fit_text(&p, k, theme::body(10.5), geo.name_right - name_x);
                p.text(Pos2::new(name_x, r.center().y + 11.0), Align2::LEFT_CENTER, k, theme::body(10.5), theme::TEXT_FAINT);
            }
            let mut x = nr.max.x + 10.0;
            match seat.map(|s| &s.seat) {
                Some(Seat::Present(_)) => {
                    // The tick is only for a contact, or my own seat.
                    if seat.is_some_and(|s| s.tick()) {
                        widgets::verified_mark(&p, Pos2::new(x, ny), 6.5);
                        x += 12.0;
                    } else {
                        x -= 6.0;
                    }
                    if let Some(tier) = tier {
                        let tr = p.text(Pos2::new(x + 4.0, ny + 1.0), Align2::LEFT_CENTER, tier, theme::ui_bold(10.5), theme::GOLD);
                        x = tr.max.x + 8.0;
                    }
                }
                Some(Seat::Checking) => {
                    widgets::spinner(&p, Pos2::new(x + 4.0, r.center().y), 6.0, self.t, theme::TEXT_DIM);
                    x += 18.0;
                }
                // A bot: the robot badge, in place of any mark.
                Some(Seat::Bot) => {
                    robot_badge(&p, Pos2::new(x + 8.0, ny), theme::TEXT_DIM);
                    x += 24.0;
                }
                // Said under the name, like a key line.
                Some(Seat::Guest) => x -= 6.0,
                _ => {
                    let ur = p.text(Pos2::new(x - 2.0, r.center().y + 1.0), Align2::LEFT_CENTER, "unverified", unv_font, theme::DANGER);
                    x = ur.max.x + 8.0;
                }
            }
            // Everyone's handicap, next to the name.
            let hr = if is_bot {
                egui::Rect::NOTHING
            } else {
                let hr = p.text(Pos2::new(x, ny + 1.0), Align2::LEFT_CENTER, &hc_txt, hc_font, if hc == HANDICAP_DEFAULT { theme::TEXT_FAINT } else { theme::GOLD });
                x = hr.max.x + 8.0;
                hr
            };
            let mut you = egui::Rect::NOTHING;
            if me && x + text_w("you", &theme::body(12.5)) <= geo.name_right {
                you = p.text(Pos2::new(x, ny + 1.0), Align2::LEFT_CENTER, "you", theme::body(12.5), theme::TEXT_FAINT);
            }
            probe.seats.push(SeatProbe { slot: pl.slot, row: r, name: nr, handicap: hr, you, minus: geo.stepper.map(|s| s.0), plus: geo.stepper.map(|s| s.1), ready: geo.ready, name_right: geo.name_right, kick: geo.kick });
            y += l.row_h + 8.0;
        }
        if host {
            for pend in &lobby.pending {
                let r = egui::Rect::from_min_size(Pos2::new(16.0, y), egui::vec2(rows_w, l.row_h));
                if let Some(pr) = prompts.iter().find(|x| x.peer == pend.peer) {
                    // Someone nearby, over Bluetooth, asking in. Named only by
                    // what was proven; the host decides.
                    p.rect(r, 14.0, Color32::from_rgba_premultiplied(14, 18, 44, 235), Stroke::new(1.4_f32, theme::ACCENT.gamma_multiply(0.7)), StrokeKind::Inside);
                    let tx = r.min.x + 16.0;
                    let maxw = r.width() - 16.0 - 38.0 - 84.0 - 18.0;
                    p.text(Pos2::new(tx, r.center().y - 9.0), Align2::LEFT_CENTER, super::home::fit_text(&p, "Someone nearby wants to join", theme::ui_bold(14.5), maxw), theme::ui_bold(14.5), theme::TEXT);
                    let who = self.prompt_identity(pr);
                    let mark_w = if who.tick() { 18.0 } else { 0.0 };
                    let tier = who.contact.as_ref().map(|c| tier_badge(c.tier));
                    let name = super::home::fit_text(&p, &who.name, theme::body(12.0), maxw - mark_w);
                    let sr = p.text(Pos2::new(tx, r.center().y + 10.0), Align2::LEFT_CENTER, name, theme::body(12.0), who.colour);
                    let mut end = sr.max.x;
                    if who.tick() {
                        widgets::verified_mark(&p, Pos2::new(end + 11.0, r.center().y + 10.0), 6.0);
                        end += mark_w;
                    }
                    if let Some(tier) = tier {
                        let tr = p.text(Pos2::new(end + 4.0, r.center().y + 11.0), Align2::LEFT_CENTER, tier, theme::ui_bold(10.0), theme::GOLD);
                        end = tr.max.x + 4.0;
                    }
                    if let Some(aside) = &who.aside {
                        let room = tx + maxw - end - 8.0;
                        if room > 24.0 {
                            let aside = super::home::fit_text(&p, aside, theme::body(11.5), room);
                            p.text(Pos2::new(end + 8.0, r.center().y + 10.0), Align2::LEFT_CENTER, aside, theme::body(11.5), theme::TEXT_FAINT);
                        }
                    }
                    let ar = egui::Rect::from_center_size(Pos2::new(r.max.x - 27.0 - 14.0 - 42.0, r.center().y), egui::vec2(84.0, 34.0));
                    accepts.push((ar, LobbyAction::AcceptPending(pend.peer)));
                    let kr = egui::Rect::from_center_size(Pos2::new(r.max.x - 27.0, r.center().y), egui::vec2(30.0, 30.0));
                    kicks.push((kr, LobbyAction::KickPending(pend.peer)));
                    y += l.row_h + 8.0;
                    continue;
                }
                p.rect(r, 14.0, Color32::from_rgba_premultiplied(8, 9, 22, 170), Stroke::new(1.0_f32, theme::PANEL_EDGE.gamma_multiply(0.7)), StrokeKind::Inside);
                widgets::spinner(&p, Pos2::new(r.min.x + 26.0, r.center().y), 9.0, self.t, theme::TEXT_DIM);
                p.text(Pos2::new(r.min.x + 50.0, r.center().y - 7.0), Align2::LEFT_CENTER, "joining…", theme::ui_bold(15.0), theme::TEXT_DIM);
                let via = pending_label(pend.link);
                p.text(Pos2::new(r.min.x + 50.0, r.center().y + 10.0), Align2::LEFT_CENTER, via, theme::body(11.5), theme::TEXT_FAINT);
                let kr = egui::Rect::from_center_size(Pos2::new(r.max.x - 27.0, r.center().y), egui::vec2(30.0, 30.0));
                kicks.push((kr, LobbyAction::KickPending(pend.peer)));
                y += l.row_h + 8.0;
            }
            for name in self.invited_names(ctx) {
                let r = egui::Rect::from_min_size(Pos2::new(16.0, y), egui::vec2(rows_w, l.row_h));
                p.rect(r, 14.0, Color32::TRANSPARENT, Stroke::new(1.0_f32, theme::PANEL_EDGE.gamma_multiply(0.6)), StrokeKind::Inside);
                p.circle_stroke(Pos2::new(r.min.x + 26.0, r.center().y), 8.0, Stroke::new(1.2_f32, theme::TEXT_FAINT));
                let tag = p.text(Pos2::new(r.max.x - 16.0, r.center().y), Align2::RIGHT_CENTER, "Invited…", theme::ui_medium(13.0), theme::ACCENT.gamma_multiply(0.8));
                // My label for a contact can be any length: it gives way to "Invited…".
                let name = super::home::fit_text(&p, &name, theme::ui_bold(15.0), tag.min.x - 8.0 - (r.min.x + 50.0));
                p.text(Pos2::new(r.min.x + 50.0, r.center().y), Align2::LEFT_CENTER, name, theme::ui_bold(15.0), theme::TEXT_FAINT);
                y += l.row_h + 8.0;
            }
        }

        let p = all;
        probe.list_view = list_view;
        probe.start = l.start.to_egui();
        probe.strip = if l.strip.height() > 0.0 {
            l.strip.to_egui()
        } else {
            egui::Rect::NOTHING
        };

        // Host only: "Bots: - N +" and the one difficulty for all of them.
        let bots_ui = if host {
            self.m.as_ref().map(|m| {
                let (count, room, difficulty) = (m.bots(), m.bots_room(), m.bot_difficulty());
                let row = l.bots.to_egui();
                let (label_x, minus, count_at, plus, chips) = bots_geometry(row);
                widgets::card(&p, row, theme::PANEL_EDGE);
                p.text(Pos2::new(label_x, row.center().y), Align2::LEFT_CENTER, "Bots", theme::ui_bold(13.0), theme::TEXT_DIM);
                p.text(count_at, Align2::CENTER_CENTER, count.to_string(), theme::stat(18.0), theme::TEXT);
                probe.bots = Some(BotsProbe { row, minus, plus, count: count as u32, chips, difficulty });
                (count, room, difficulty, minus, plus, chips)
            })
        } else {
            None
        };
        egui.data_mut(|d| d.insert_temp(egui::Id::new(LOBBY_PROBE_ID), probe.clone()));
        let sheet_open = self.sheet_open;
        let nearby_only = self.nearby_only();
        let modal = self.problem || self.picker.is_some() || self.protect_sheet || asked;
        let ready = self.m.as_ref().is_some_and(|m| m.me().is_ready());
        let mut hold_out: Option<LobbyAction> = None;
        let mut scroll_by = 0.0_f32;
        widgets::screen_area(egui, "lobby", |ui| {
            if sheet_open || modal {
                // The button is not drawn: a press in progress is forgotten, not released later.
                self.hold.cancel();
                return;
            }
            if widgets::back_button(ui, &vp, "‹ Leave") {
                act = Some(LobbyAction::Leave);
            }
            // Dragging (from anywhere in the window, even from a button, which a drag does not
            // press) or wheeling the list scrolls it.
            if l.max_scroll > 0.0 {
                let (from_list, dy, dragging, over, wheel) = ui.input(|i| (i.pointer.press_origin().is_some_and(|o| list_view.contains(o)), i.pointer.delta().y, i.pointer.is_decidedly_dragging(), i.pointer.hover_pos().is_some_and(|h| list_view.contains(h)), i.smooth_scroll_delta.y));
                scroll_by -= if from_list && dragging { dy } else { 0.0 } + if over { wheel } else { 0.0 };
            }
            // Row controls live in a child clipped to the list window: nothing paints over the
            // header or the READY button, and a touch outside the window reaches none of them.
            let mut lst = ui.new_child(egui::UiBuilder::new().max_rect(list_view));
            lst.set_clip_rect(list_view);
            for (kr, a) in kicks.iter() {
                let resp = lst.interact(*kr, lst.id().with(format!("{a:?}")), egui::Sense::click());
                let c = if resp.hovered() { theme::DANGER } else { theme::TEXT_FAINT };
                let pp = lst.painter();
                pp.circle_stroke(kr.center(), 13.0, Stroke::new(1.0_f32, c.gamma_multiply(0.6)));
                let k = 5.0;
                pp.line_segment([kr.center() + egui::vec2(-k, -k), kr.center() + egui::vec2(k, k)], Stroke::new(1.8_f32, c));
                pp.line_segment([kr.center() + egui::vec2(-k, k), kr.center() + egui::vec2(k, -k)], Stroke::new(1.8_f32, c));
                if resp.clicked() {
                    act = Some(a.clone());
                }
            }
            for (minus, plus, hc) in steppers.iter() {
                for (r, up, enabled) in [(*minus, false, *hc > HANDICAP_MIN), (*plus, true, *hc < HANDICAP_MAX)] {
                    let resp = lst.interact(r, lst.id().with(if up { "hc-up" } else { "hc-down" }), egui::Sense::click());
                    let c = if !enabled {
                        theme::TEXT_FAINT.gamma_multiply(0.4)
                    } else if resp.hovered() {
                        theme::TEXT
                    } else {
                        theme::ACCENT
                    };
                    let pp = lst.painter();
                    pp.rect(r.shrink(2.0), 10.0, Color32::from_rgba_premultiplied(10, 12, 30, 220), Stroke::new(1.2_f32, c.gamma_multiply(0.7)), StrokeKind::Inside);
                    let k = 6.0;
                    pp.line_segment([r.center() + egui::vec2(-k, 0.0), r.center() + egui::vec2(k, 0.0)], Stroke::new(1.8_f32, c));
                    if up {
                        pp.line_segment([r.center() + egui::vec2(0.0, -k), r.center() + egui::vec2(0.0, k)], Stroke::new(1.8_f32, c));
                    }
                    if enabled && resp.clicked() {
                        act = Some(if up { LobbyAction::HandicapUp } else { LobbyAction::HandicapDown });
                    }
                }
            }
            for (ar, a) in accepts.iter() {
                if widgets::neon_button(&mut lst, *ar, &accept_id(a), "Accept", None, ButtonStyle::Primary(color::player_egui(2)), true).clicked() {
                    act = Some(a.clone());
                }
            }
            match &bt_button {
                Some((br, BtControl::Button(label, a))) => {
                    if widgets::neon_button(ui, *br, "bt", label, None, ButtonStyle::Ghost, true).clicked() {
                        act = Some(a.clone());
                    }
                }
                Some((br, BtControl::Switch(on))) if widgets::switch(ui, *br, "bt", *on, true, color::player_egui(2)).clicked() => {
                    act = Some(if *on { LobbyAction::BluetoothOff } else { LobbyAction::BluetoothOn });
                }
                _ => {}
            }
            if host {
                // Protect this room, or how the room stands.
                match migration::draw_host_strip(ui, l.strip.to_egui(), &mig, can_protect) {
                    Some(migration::Cluster::Protect) => act = Some(LobbyAction::Protect),
                    Some(migration::Cluster::Cancel) => act = Some(LobbyAction::CancelArming),
                    None => {}
                }
                // A nearby-only room has no code to copy, share or send.
                if !nearby_only {
                    if widgets::neon_button(ui, l.copy.to_egui(), "copy", "Copy", None, ButtonStyle::Secondary(theme::ACCENT), true).clicked() {
                        act = Some(LobbyAction::Copy);
                    }
                    if widgets::neon_button(ui, l.share.to_egui(), "share", "Share invite", None, ButtonStyle::Secondary(theme::ACCENT), true).clicked() {
                        act = Some(LobbyAction::Share);
                    }
                    if widgets::neon_button(ui, l.invite.to_egui(), "invite", "Invite friends", None, ButtonStyle::Secondary(Color32::from_rgb(0x6d, 0x7c, 0xff)), true).clicked() {
                        act = Some(LobbyAction::OpenInvites);
                    }
                }
                if let Some((count, room, difficulty, minus, plus, chips)) = bots_ui {
                    for (r, up, enabled) in [(minus, false, count > 0), (plus, true, count < room)] {
                        let resp = ui.interact(r, ui.id().with(if up { "bots-up" } else { "bots-down" }), egui::Sense::click());
                        let c = if !enabled {
                            theme::TEXT_FAINT.gamma_multiply(0.4)
                        } else if resp.hovered() {
                            theme::TEXT
                        } else {
                            theme::ACCENT
                        };
                        let pp = ui.painter();
                        pp.rect(r.shrink(2.0), 10.0, Color32::from_rgba_premultiplied(10, 12, 30, 220), Stroke::new(1.2_f32, c.gamma_multiply(0.7)), StrokeKind::Inside);
                        let k = 6.0;
                        pp.line_segment([r.center() + egui::vec2(-k, 0.0), r.center() + egui::vec2(k, 0.0)], Stroke::new(1.8_f32, c));
                        if up {
                            pp.line_segment([r.center() + egui::vec2(0.0, -k), r.center() + egui::vec2(0.0, k)], Stroke::new(1.8_f32, c));
                        }
                        if enabled && resp.clicked() {
                            act = Some(if up { LobbyAction::BotAdd } else { LobbyAction::BotRemove });
                        }
                    }
                    for (r, (d, label)) in chips.iter().zip([(Difficulty::Easy, "Easy"), (Difficulty::Normal, "Normal"), (Difficulty::Hard, "Hard")]) {
                        let resp = ui.interact(*r, ui.id().with(label), egui::Sense::click());
                        let on = d == difficulty;
                        let c = if on { theme::ACCENT } else if resp.hovered() { theme::TEXT } else { theme::TEXT_DIM };
                        let pp = ui.painter();
                        pp.rect(*r, 10.0, if on { theme::ACCENT.gamma_multiply(0.18) } else { Color32::TRANSPARENT }, Stroke::new(1.2_f32, c.gamma_multiply(if on { 0.9 } else { 0.5 })), StrokeKind::Inside);
                        pp.text(r.center(), Align2::CENTER_CENTER, label, theme::ui_bold(10.5), c);
                        if resp.clicked() && !on {
                            act = Some(LobbyAction::BotDifficulty(d));
                        }
                    }
                }
                // Ready / Not ready like everyone's; a second's hold starts the match now.
                let green = color::player_egui(2);
                let countdown = self.countdown_ms();
                let enabled = self.m.is_some() && countdown != Some(0);
                let waiting = hold::waiting_line(&self.not_ready_names());
                let (label, sub, style) = if countdown == Some(0) {
                    // The 0: the host is starting the match, there is nothing left to cancel.
                    ("Starting…", None, ButtonStyle::Secondary(green))
                } else if countdown.is_some() && !ready {
                    // Tapped: the 3-2-1 stays up until the host says it is cancelled.
                    ("Cancelling…", None, ButtonStyle::Secondary(theme::DANGER))
                } else if countdown.is_some() {
                    ("Not ready", Some("Tap to cancel the 3-2-1".to_string()), ButtonStyle::Secondary(theme::DANGER))
                } else if ready {
                    ("Not ready", Some(if n < 2 { "Waiting for players…".to_string() } else { waiting.unwrap_or_else(|| "Hold to start now".to_string()) }), ButtonStyle::Secondary(green))
                } else {
                    ("Ready", Some("Hold to start now".to_string()), ButtonStyle::Primary(green))
                };
                let resp = widgets::neon_button(ui, l.start.to_egui(), "start", label, sub.as_deref(), style, enabled);
                if enabled {
                    let rect = l.start.to_egui();
                    let over = ui.input(|i| i.pointer.interact_pos()).is_none_or(|p| rect.contains(p));
                    hold_out = self.hold_step(self.hold.down_on(&resp), over, ctx.dt);
                } else {
                    // Disabled (the 0): a press still down is called off, not released as a tap.
                    self.hold.cancel();
                }
                hold::paint_ring(ui.painter(), l.start.to_egui(), self.hold.progress(), green);
            } else {
                let countdown = self.countdown_ms();
                let (label, sub, style) = if countdown == Some(0) {
                    ("Starting…", None, ButtonStyle::Secondary(color::player_egui(2)))
                } else if countdown.is_some() && !ready {
                    ("Cancelling…", None, ButtonStyle::Secondary(theme::DANGER))
                } else if countdown.is_some() {
                    ("Not ready", Some("Tap to cancel the 3-2-1"), ButtonStyle::Secondary(theme::DANGER))
                } else if ready {
                    ("Ready", Some("Tap to take it back"), ButtonStyle::Secondary(color::player_egui(2)))
                } else {
                    ("I'm ready", Some("Let the host know"), ButtonStyle::Primary(theme::ACCENT))
                };
                if widgets::neon_button(ui, l.start.to_egui(), "ready", label, sub, style, countdown != Some(0)).clicked() {
                    act = Some(LobbyAction::Ready);
                }
            }
        });

        // The 3-2-1, for everyone: over the card and the list, above the button.
        if let Some(ms) = self.countdown_ms() {
            let region = egui::Rect::from_min_max(Pos2::new(0.0, vp.insets.top + 50.0), Pos2::new(w, l.start.min.y - 10.0));
            // A real area, so a tap on it reaches nothing underneath.
            egui::Area::new(egui::Id::new("lobby-countdown")).order(egui::Order::Foreground).fixed_pos(region.min).show(egui, |ui| {
                let _ = ui.allocate_rect(region, egui::Sense::click_and_drag());
                ui.painter().rect_filled(region, 0.0, Color32::from_rgba_unmultiplied(3, 5, 14, 225));
                super::game::countdown_overlay(ui.painter(), region.center(), ms, if ms == 0 { "Starting…" } else { "Tap Not ready to cancel" });
            });
        }
        if scroll_by != 0.0 {
            self.scroll = (self.scroll + scroll_by).clamp(0.0, l.max_scroll);
        }
        if let Some(h) = hold_out {
            if h == LobbyAction::Start {
                ctx.haptics.pulse(Pulse::Fire);
            }
            act = Some(h);
        }

        if self.sheet_open && !self.problem {
            if let Some(a) = self.sheet_ui(egui, ctx) {
                act = Some(a);
            }
        }
        if self.problem {
            if let Some(a) = self.problem_ui(egui, ctx) {
                act = Some(a);
            }
        }
        if let Some((msg, left)) = &self.toast {
            widgets::toast_above(egui, &vp, self.layout(ctx).start.min.y, msg, *left);
        }
        // The room stopped (paused, reconnecting): a card over everything.
        migration::card(egui, vp.screen, &migration::view(&mig, host));
        // The host's pick of a backup.
        if let Some(mut scroll) = self.picker {
            let who = self
                .m
                .as_ref()
                .and_then(|m| m.lobby().map(|l| migration::candidates(&l, m.my_slot())))
                .unwrap_or_default();
            let pick = migration::backup_picker(egui, vp.screen, vp.insets, &who, &mut scroll);
            self.picker = Some(scroll);
            match pick {
                Some(migration::Pick::Close) => act = Some(LobbyAction::ClosePicker),
                Some(migration::Pick::Slot(slot)) => act = Some(LobbyAction::ChooseBackup(slot)),
                None => {}
            }
        }
        // "Protect this room?": switch an online-code room to this Wi-Fi first.
        if self.protect_sheet {
            match migration::nearby_sheet(egui, vp.screen, vp.insets, &self.protect_sheet_lines()) {
                Some(true) => act = Some(LobbyAction::ProtectNearby),
                Some(false) => act = Some(LobbyAction::CloseProtectSheet),
                None => {}
            }
        }
        // Asked to be the backup: the question takes the screen.
        if asked {
            act = None;
            if let Some(yes) =
                migration::consent_prompt(egui, vp.screen, vp.insets, &migration::host_name(&lobby))
            {
                act = Some(LobbyAction::Consent(yes));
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

/// A seat is warned about only once it has been listed this long (s): the
/// session's Checking window. Before that, an Unverified state is the first
/// epoch racing the seat's arrival, not a verdict.
pub const SEAT_SETTLE_SECS: f32 = twang_session::presence::CHECKING_MS as f32 / 1000.0;

/// The one-time lobby warning for a seat that is not verified, or `None` for
/// a seat that needs none (a guest's among them). A seat that merely never proved it is in this lobby
/// gets the plain one; a seat whose attestation fails verification keeps the
/// stronger wording.
pub fn seat_warning(name: &str, seat: &Seat) -> Option<String> {
    match seat {
        Seat::Present(_) | Seat::Checking | Seat::Bot | Seat::Guest => None,
        Seat::Unproven => Some(format!("{name} isn't verified \u{2014} they might not be who they say.")),
        Seat::Unverified(_) => Some(format!("{name}'s My Signet persona couldn't be verified. Leave if you don't trust this game.")),
    }
}

impl LobbyScreen {
    /// "Something's wrong with this game's host." over the lobby: Leave
    /// (primary) or Stay. System Back is Leave.
    fn problem_ui(&mut self, egui: &egui::Context, ctx: &Ctx) -> Option<LobbyAction> {
        let vp = ctx.viewport;
        let (w, h) = (vp.screen.x, vp.screen.y);
        let mut act = None;
        egui::Area::new(egui::Id::new("host-problem"))
            .fixed_pos(Pos2::ZERO)
            .order(egui::Order::Foreground)
            .show(egui, |ui| {
                ui.set_min_size(egui::vec2(w, h));
                let p = ui.painter().clone();
                // Dim everything behind and swallow taps there.
                let veil = egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(w, h));
                p.rect_filled(veil, 0.0, Color32::from_rgba_premultiplied(0, 0, 6, 200));
                ui.interact(veil, ui.id().with("veil"), egui::Sense::click());
                let cw = (w - 48.0).min(360.0);
                let card = egui::Rect::from_center_size(Pos2::new(w * 0.5, h * 0.5), egui::vec2(cw, 300.0));
                p.rect(card, 20.0, Color32::from_rgb(10, 12, 30), Stroke::new(1.5_f32, theme::DANGER.gamma_multiply(0.8)), StrokeKind::Inside);
                let mut y = card.min.y + 28.0;
                y += widgets::centered_text(&p, card.center().x, y, "Something's wrong with this game's host.", theme::ui_bold(20.0), theme::TEXT, cw - 48.0) + 12.0;
                widgets::centered_text(&p, card.center().x, y, "It can't show who is really in this room, so nobody here is shown as a friend. It's safest to leave.", theme::body(14.0), theme::TEXT_DIM, cw - 48.0);
                let bw = cw - 48.0;
                let leave = egui::Rect::from_center_size(Pos2::new(card.center().x, card.max.y - 98.0), egui::vec2(bw, 52.0));
                let stay = egui::Rect::from_center_size(Pos2::new(card.center().x, card.max.y - 38.0), egui::vec2(bw, 46.0));
                if widgets::neon_button(ui, leave, "problem-leave", "Leave", None, ButtonStyle::Primary(theme::DANGER), true).clicked() {
                    act = Some(LobbyAction::Leave);
                }
                if widgets::neon_button(ui, stay, "problem-stay", "Stay", None, ButtonStyle::Ghost, true).clicked() {
                    act = Some(LobbyAction::Stay);
                }
            });
        act
    }

    /// The sheet while a contacts pairing is under way: the same steps as
    /// Settings' CONTACTS card, compact. Returns the button pressed.
    fn pairing_panel(&self, ui: &mut egui::Ui, list: egui::Rect) -> Option<LobbyAction> {
        let p = ui.painter().clone();
        let w = list.width() + 32.0;
        let bw = (w - 56.0).min(340.0);
        let bx = (w - bw) * 0.5;
        let mut y = list.min.y + 8.0;
        let mut act = None;
        let touch = crate::platform::TOUCH_PLATFORM;
        let head = |p: &egui::Painter, y: &mut f32, text: &str| {
            let g = p.layout(text.to_string(), theme::ui_bold(17.0), theme::TEXT, list.width() - 16.0);
            let h = g.size().y;
            p.galley(Pos2::new(list.min.x + 8.0, *y), g, theme::TEXT);
            *y += h + 6.0;
        };
        let note = |p: &egui::Painter, y: &mut f32, text: &str, col: Color32| {
            let g = p.layout(text.to_string(), theme::body(13.5), col, list.width() - 16.0);
            let h = g.size().y;
            p.galley(Pos2::new(list.min.x + 8.0, *y), g, col);
            *y += h + 12.0;
        };
        let button = |ui: &mut egui::Ui, y: &mut f32, id: &str, label: &str, style: ButtonStyle, enabled: bool, h: f32| -> bool {
            let b = egui::Rect::from_min_size(Pos2::new(bx, *y), egui::vec2(bw, h));
            *y += h + 10.0;
            widgets::neon_button(ui, b, id, label, None, style, enabled).clicked()
        };
        match self.pairing.state.clone() {
            Some(PairState::Starting) | Some(PairState::Awaiting) => {
                let waiting = matches!(self.pairing.state, Some(PairState::Awaiting));
                head(&p, &mut y, "Approve in My Signet");
                note(&p, &mut y, if touch { "My Signet opens by itself. Approve, then come back here." } else { "Scan the code, or open web My Signet, then come back here." }, theme::TEXT_DIM);
                if !touch {
                    let side = 150.0_f32.min(list.bottom() - y - 2.0 * 56.0).max(0.0);
                    if side >= 90.0 {
                        let q = egui::Rect::from_center_size(Pos2::new(w * 0.5, y + side * 0.5), egui::vec2(side, side));
                        match (waiting, self.pairing.qr_uri()) {
                            (true, Some(u)) => {
                                widgets::qr(&p, q, &u);
                            }
                            _ => widgets::spinner(&p, q.center(), 14.0, self.t, theme::ACCENT),
                        }
                        y += side + 10.0;
                    }
                } else if !waiting {
                    widgets::spinner(&p, Pos2::new(w * 0.5, y + 16.0), 12.0, self.t, theme::ACCENT);
                    y += 40.0;
                }
                let open = if touch { "Open My Signet" } else { "Open web My Signet" };
                if button(ui, &mut y, "pair-open", open, ButtonStyle::Primary(theme::ACCENT), waiting, 52.0) {
                    act = Some(LobbyAction::OpenPairingLink);
                }
                if button(ui, &mut y, "pair-cancel", "Cancel", ButtonStyle::Ghost, true, 46.0) {
                    act = Some(LobbyAction::CancelPairing);
                }
            }
            Some(PairState::Code(code)) => {
                head(&p, &mut y, "Type this code into My Signet");
                p.text(Pos2::new(w * 0.5, y + 28.0), Align2::CENTER_CENTER, code, theme::stat(36.0), theme::ACCENT);
                y += 64.0;
                note(&p, &mut y, "Press Continue only after My Signet says the code matched.", theme::GOLD);
                if button(ui, &mut y, "pair-ok", "Continue", ButtonStyle::Primary(theme::ACCENT), true, 52.0) {
                    act = Some(LobbyAction::ConfirmPairing);
                }
                if button(ui, &mut y, "pair-cancel", "Cancel", ButtonStyle::Ghost, true, 46.0) {
                    act = Some(LobbyAction::CancelPairing);
                }
            }
            Some(PairState::Syncing) | Some(PairState::Done(_)) => {
                widgets::spinner(&p, Pos2::new(list.min.x + 24.0, y + 20.0), 10.0, self.t, theme::ACCENT);
                p.text(Pos2::new(list.min.x + 48.0, y + 20.0), Align2::LEFT_CENTER, "Fetching your contacts…", theme::ui_bold(16.0), theme::TEXT);
            }
            Some(PairState::Failed(msg)) => {
                head(&p, &mut y, "Couldn't connect");
                note(&p, &mut y, &msg, theme::DANGER);
                if button(ui, &mut y, "pair-retry", "Try again", ButtonStyle::Primary(theme::ACCENT), true, 52.0) {
                    act = Some(LobbyAction::ConnectContacts);
                }
                if button(ui, &mut y, "pair-cancel", "Cancel", ButtonStyle::Ghost, true, 46.0) {
                    act = Some(LobbyAction::CancelPairing);
                }
            }
            None => {}
        }
        act
    }

    /// The "Invite contacts" sheet.
    fn sheet_ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Option<LobbyAction> {
        let vp = ctx.viewport;
        let (w, h) = (vp.screen.x, vp.screen.y);
        let rise = crate::util::ease_out_cubic((self.sheet_t / 0.25).min(1.0));
        let top = h * 0.2 + (1.0 - rise) * h * 0.8;
        let sheet = egui::Rect::from_min_max(Pos2::new(0.0, top), Pos2::new(w, h + 20.0));
        let mut act = None;
        egui::Area::new(egui::Id::new("invite-sheet"))
            .fixed_pos(Pos2::ZERO)
            .order(egui::Order::Foreground)
            .show(egui, |ui| {
                ui.set_min_size(egui::vec2(w, h));
                let p = ui.painter().clone();
                // Dim everything behind; a tap there closes the sheet.
                p.rect_filled(egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(w, h)), 0.0, Color32::from_rgba_premultiplied(0, 0, 6, (170.0 * rise) as u8));
                let shade = ui.interact(egui::Rect::from_min_max(Pos2::ZERO, Pos2::new(w, top)), ui.id().with("shade"), egui::Sense::click());
                if shade.clicked() {
                    act = Some(LobbyAction::CloseInvites);
                }
                p.rect(sheet, egui::CornerRadius { nw: 24, ne: 24, sw: 0, se: 0 }, Color32::from_rgb(10, 12, 30), Stroke::new(1.0_f32, theme::PANEL_EDGE), StrokeKind::Inside);
                p.rect_filled(egui::Rect::from_center_size(Pos2::new(w * 0.5, top + 12.0), egui::vec2(44.0, 4.0)), 2.0, theme::PANEL_EDGE);
                p.text(Pos2::new(24.0, top + 44.0), Align2::LEFT_CENTER, "Invite friends", theme::ui_bold(22.0), theme::TEXT);
                p.text(Pos2::new(24.0, top + 70.0), Align2::LEFT_CENTER, "People you've played with, and your My Signet contacts", theme::body(13.0), theme::TEXT_DIM);
                let close = egui::Rect::from_center_size(Pos2::new(w - 34.0, top + 44.0), egui::vec2(40.0, 40.0));
                if widgets::neon_button(ui, close, "sheet-x", "", None, ButtonStyle::Ghost, true).clicked() {
                    act = Some(LobbyAction::CloseInvites);
                }
                widgets::cross(&p, close.center(), 6.0, theme::TEXT_DIM);
                let list = egui::Rect::from_min_max(Pos2::new(16.0, top + 96.0), Pos2::new(w - 16.0, h - 16.0));
                if !ctx.online.has_contacts_grant() && self.pairing.is_active() {
                    if let Some(a) = self.pairing_panel(ui, list) {
                        act = Some(a);
                    }
                    return;
                }
                let host = self.host_info(ctx);
                if let Some(a) = self.panel.ui(ui, list, ctx, host.as_ref()) {
                    act = Some(LobbyAction::Friends(a));
                }
            });
        act
    }
}

/// The egui id of a knocker's Accept button. egui reports a click per id, so
/// each knocker needs its own, taken from the peer and not from the row.
fn accept_id(a: &LobbyAction) -> String {
    format!("accept-{a:?}")
}

#[cfg(test)]
mod accept_id_tests {
    use super::*;

    /// A real egui pass: press and release at `at` over two stacked Accept
    /// buttons; which of them reported a click.
    fn tap(ids: [&str; 2], at: Pos2) -> [bool; 2] {
        let ctx = egui::Context::default();
        // The button's label uses the app's fonts: a bare context has none of them.
        crate::ui::theme::install(&ctx);
        let screen = egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(450.0, 900.0));
        let rects = [egui::Rect::from_min_size(Pos2::new(300.0, 100.0), egui::vec2(84.0, 34.0)), egui::Rect::from_min_size(Pos2::new(300.0, 160.0), egui::vec2(84.0, 34.0))];
        let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        let mut clicked = [false; 2];
        // egui hit-tests against the last frame's widgets: two idle frames lay the buttons out first.
        for (f, events) in [vec![], vec![], vec![egui::Event::PointerMoved(at)], vec![button(true)], vec![button(false)], vec![]].into_iter().enumerate() {
            let raw = egui::RawInput { screen_rect: Some(screen), time: Some(f as f64 / 60.0), events, ..Default::default() };
            let _ = ctx.run_ui(raw, |ui| {
                for ((rect, id), hit) in rects.iter().zip(ids).zip(clicked.iter_mut()) {
                    *hit |= widgets::neon_button(ui, *rect, id, "Accept", None, ButtonStyle::Ghost, true).clicked();
                }
            });
        }
        clicked
    }

    #[test]
    fn each_knockers_accept_button_has_its_own_id() {
        let (first, second) = (accept_id(&LobbyAction::AcceptPending(11)), accept_id(&LobbyAction::AcceptPending(22)));
        assert_ne!(first, second);
        // Acting on the first row reaches the first knocker only.
        assert_eq!(tap([&first, &second], Pos2::new(340.0, 117.0)), [true, false]);
        assert_eq!(tap([&first, &second], Pos2::new(340.0, 177.0)), [false, true]);
        // The control: one shared id, as before, resolves to the last row's rect, so a tap on
        // the second row is reported on both rows (admitting the wrong knocker too) and a tap on
        // the first reaches neither.
        assert_eq!(tap(["accept", "accept"], Pos2::new(340.0, 117.0)), [false, false]);
        assert_eq!(tap(["accept", "accept"], Pos2::new(340.0, 177.0)), [true, true]);
    }
}

#[cfg(test)]
mod presence_tests {
    //! Seat presence in the lobby: the lobby shows a
    //! persona only for a seat the session proved present, over the loopback
    //! transport with `connect_as` personas.
    use super::*;
    use decented_signet::Tier;
    use crate::online::persona::test_keys::attest;
    use crate::online::session::testkit::{hostile_join, Hostile};
    use crate::ui::screens::test_support::Harness;
    use nostr::Keys;
    use twang_session::proto::{EpochMember, ToClient};

    const DT: f32 = 1.0 / 60.0;

    fn frames(l: &mut LobbyScreen, h: &mut Harness, secs: f32) {
        for _ in 0..(secs / DT) as usize {
            let t = l.update(&mut h.ctx(DT, 0.0));
            if let Transition::To(s) = &t {
                panic!("the lobby stays up, but went to {:?} (toast {:?})", s.kind(), l.toast);
            }
        }
    }

    fn friend(id: char, name: &str, persona: nostr::PublicKey, tier: Tier) -> Contact {
        Contact { id: id.to_string().repeat(32), display_name: name.into(), identities: vec![persona], tier: Some(tier), blocked: false }
    }

    /// (d) At the Accept prompt: the verified mark sits only beside a
    /// contact's own label. A stranger with a free persona can type "Mum" or a
    /// contact's name: it is shown plain, with no tick and no tier, and the
    /// dim "verified key" line. An unverified joiner shows its key and
    /// "unverified", no mark, with what it typed as an aside.
    #[test]
    fn the_accept_prompt_ticks_only_a_contact() {
        use crate::online::persona::short_npub;
        use crate::online::session::JoinPrompt;
        let stranger = Keys::generate().public_key();
        let info = decented_signet::PersonaInfo { persona: stranger, runtime: Keys::generate().public_key(), valid_from: 0, valid_until: u64::MAX };
        let pr = JoinPrompt { peer: 9, who: Who::Verified(info.clone()), hello_name: "Mum".into() };
        let mut l = LobbyScreen::with(OnlineMatch::demo_host("Host", 0, &[], 0));
        // Not a contact: the typed name, plain, no tick, no tier; the key line after it.
        let who = l.prompt_identity(&pr);
        assert!(!who.tick(), "a non-contact never gets the tick: {who:?}");
        assert_eq!((who.name.as_str(), who.contact.as_ref()), ("Mum", None));
        assert_eq!(who.aside, Some(format!("verified key \u{b7} {}", short_npub(&stranger))));
        // The lure: it typed the name of a contact (under another key). Still plain.
        let sam = Keys::generate().public_key();
        l.seat_contacts = vec![friend('s', "Sam", sam, Tier::Kin)];
        let lure = JoinPrompt { peer: 9, who: Who::Verified(info.clone()), hello_name: "Sam".into() };
        let who = l.prompt_identity(&lure);
        assert!(!who.tick() && who.contact.is_none(), "typing a contact's name earns nothing: {who:?}");
        assert_eq!(who.name, "Sam");
        // A contact is my label for it, with the tick and the tier, whatever it typed.
        l.seat_contacts = vec![friend('m', "Auntie Jo", stranger, Tier::Kin)];
        let who = l.prompt_identity(&pr);
        assert!(who.tick());
        assert_eq!((who.name.as_str(), who.aside.clone(), who.contact.as_ref().map(|c| c.tier)), ("Auntie Jo", None, Some(Some(Tier::Kin))));
        // Unverified: the key, marked unverified, never ticked; "Mum" an aside.
        let pr = JoinPrompt { peer: 9, who: Who::Unverified { npub: short_npub(&stranger) }, hello_name: "Mum".into() };
        let who = l.prompt_identity(&pr);
        assert!(!who.tick() && who.name.contains("unverified") && !who.name.contains("Mum"), "{who:?}");
        assert_eq!(who.aside.as_deref(), Some("says \"Mum\""));
        // Even for a contact's key: an unverified joiner is never matched.
        l.seat_contacts = vec![friend('m', "Auntie Jo", stranger, Tier::Kin)];
        assert!(!l.prompt_identity(&pr).tick());
    }

    /// The -/+ buttons move my handicap by 0.1, stop at 0.5 and 1.5, tell the host
    /// (every seat sees it) and are remembered as my default in the profile.
    #[test]
    fn the_lobby_handicap_buttons_step_clamp_tell_the_host_and_persist() {
        let mut h = Harness::new();
        let mut l = LobbyScreen::with(OnlineMatch::demo_host("Alex", 0, &[("Sam", 1)], 0));
        let seat = |l: &LobbyScreen, name: &str| l.session().unwrap().lobby().unwrap().players.iter().find(|p| p.name == name).map(|p| p.handicap).unwrap();
        let saved = |h: &Harness| crate::platform::data_dir::Profile::load(&h.data_dir).handicap;
        assert_eq!((seat(&l, "Alex"), seat(&l, "Sam"), h.profile.handicap), (10, 10, 10));
        assert!(l.act(LobbyAction::HandicapUp, &mut h.ctx(0.0, 0.0)).is_none());
        frames(&mut l, &mut h, 0.3);
        assert_eq!((seat(&l, "Alex"), seat(&l, "Sam")), (11, 10), "the host's view of my seat, and nobody else's");
        assert_eq!((h.profile.handicap, saved(&h)), (11, 11), "remembered as my default");
        for _ in 0..4 {
            let _ = l.act(LobbyAction::HandicapDown, &mut h.ctx(0.0, 0.0));
        }
        frames(&mut l, &mut h, 0.3);
        assert_eq!((seat(&l, "Alex"), saved(&h)), (7, 7));
        // Bounds: 0.5 and 1.5 hold.
        for _ in 0..10 {
            let _ = l.act(LobbyAction::HandicapDown, &mut h.ctx(0.0, 0.0));
        }
        frames(&mut l, &mut h, 0.3);
        assert_eq!((seat(&l, "Alex"), saved(&h)), (5, 5));
        for _ in 0..20 {
            let _ = l.act(LobbyAction::HandicapUp, &mut h.ctx(0.0, 0.0));
        }
        frames(&mut l, &mut h, 0.3);
        assert_eq!((seat(&l, "Alex"), saved(&h)), (15, 15));
        assert_eq!(l.session().unwrap().me().handicap(), 15);
    }

    fn row(l: &LobbyScreen, name: &str) -> SeatRow {
        l.seat_rows().into_iter().find(|r| r.name == name).unwrap_or_else(|| panic!("no seat for {name}"))
    }

    /// Slots: 0 the hostile host, 1 the ghost "Sam", 2 the viewer.
    struct Ghost {
        lobby: LobbyScreen,
        h: Harness,
        sam: Keys,
        sam_rt: decented_net::Keys,
        members: Vec<EpochMember>,
        host: Hostile,
    }

    /// A hostile host relays Sam's genuine key and attestation in a seat
    /// nobody occupies, lists it in the epoch next to the viewer, and signs
    /// its own seat honestly. Sam is one of the viewer's Kin.
    fn ghost_lobby() -> Ghost {
        let mut host = hostile_join(2);
        let (sam, sam_rt) = (Keys::generate(), decented_net::Keys::generate());
        let sam_att = attest(&sam, &nostr::PublicKey::from_byte_array(sam_rt.public_key().to_bytes()), crate::online::persona::unix_now());
        let members = vec![
            Hostile::member(0, host.host_rt.public_key().to_bytes(), [7; 32], "Host"),
            Hostile::member(1, sam_rt.public_key().to_bytes(), [8; 32], "Sam"),
            Hostile::member(2, host.viewer.public_key().to_bytes(), host.my_nonce, "Me"),
        ];
        let host_att = host.host_att.clone();
        let msgs = vec![
            Hostile::persona(0, &host.host_rt, &host_att),
            Hostile::persona(1, &sam_rt, &sam_att),
            Hostile::lobby(&[(0, "Host"), (1, "Sam"), (2, "Me")]),
            ToClient::Epoch { epoch_id: 1, members: members.clone() },
            host.host_seat_presence(1, &members),
        ];
        host.send(&msgs);
        let m = host.m.take().expect("match");
        let mut h = Harness::new();
        h.online.demo_contacts = Some(vec![friend('s', "Sam", sam.public_key(), Tier::Kin)]);
        Ghost { lobby: LobbyScreen::with(m), h, sam, sam_rt, members, host }
    }

    /// The verified-mark lobby: Auntie Jo (a contact, who typed "jojo"), a lure who typed
    /// "Sam" while my Sam is another key, Riley (no contact), Mo (unproven;
    /// my contact) and Kim (still being checked; my contact).
    fn a22_lobby() -> (LobbyScreen, Harness) {
        let m = OnlineMatch::demo_a22_lobby("Alex");
        let (jojo, mo, kim) = (m.guest_persona("jojo"), m.guest_persona("Mo"), m.guest_persona("Kim"));
        let mut h = Harness::new();
        h.online.demo_contacts =
            Some(vec![friend('j', "Auntie Jo", jojo, Tier::Kin), friend('s', "Sam", Keys::generate().public_key(), Tier::Kin), friend('o', "Mo", mo, Tier::Kith), friend('k', "Kim", kim, Tier::Kith)]);
        let mut l = LobbyScreen::with(m);
        frames(&mut l, &mut h, 0.5);
        (l, h)
    }

    /// (a) The lure: a Present, attested non-contact that typed a contact's
    /// name, "Sam", is plain "Sam": no tick, no tier, no contact, and the
    /// dim key line instead.
    #[test]
    fn a22_a_non_contact_who_typed_a_contacts_name_is_plain() {
        let (l, _h) = a22_lobby();
        let sam = row(&l, "Sam");
        assert!(sam.seat.is_present(), "{:?}", sam.seat);
        assert_eq!(sam.shown_name(), "Sam");
        assert!(!sam.tick(), "no tick for a name that merely matches a contact");
        assert_eq!(sam.contact(), None, "no tier");
        let k = sam.shown.key_line.as_deref().expect("the verified-key line");
        assert!(k.starts_with("verified key \u{b7} npub1") && k.contains('\u{2026}'), "{k}");
        // Riley, no lure at all, reads the same.
        let riley = row(&l, "Riley");
        assert!(!riley.tick() && riley.contact().is_none() && riley.shown.key_line.is_some(), "{riley:?}");
    }

    /// (b) A Present contact is my label with the tick and the tier, even
    /// though what they typed ("jojo") is different.
    #[test]
    fn a22_a_present_contact_is_the_contact_label_with_tick_and_tier() {
        let (l, _h) = a22_lobby();
        let jo = row(&l, "jojo");
        assert!(jo.seat.is_present(), "{:?}", jo.seat);
        assert_eq!(jo.shown_name(), "Auntie Jo");
        assert!(jo.tick());
        assert_eq!(jo.contact().map(|c| c.tier), Some(Some(Tier::Kin)));
        assert_eq!(jo.shown.key_line, None, "a contact needs no key line");
    }

    /// (c) A contact that is not Present (Checking, or Unproven) gets no tick
    /// and no label: the plain typed name.
    #[test]
    fn a22_a_contact_who_is_not_present_gets_no_tick() {
        let (mut l, mut h) = a22_lobby();
        let kim = row(&l, "Kim");
        assert_eq!(kim.seat, Seat::Checking);
        assert_eq!(kim.shown, Shown::plain("Kim"));
        assert!(!kim.tick());
        let mo = row(&l, "Mo");
        assert!(matches!(mo.seat, Seat::Unproven), "{:?}", mo.seat);
        assert_eq!(mo.shown, Shown::plain("Mo"));
        assert!(!mo.tick());
        // Still so once the Checking window is over.
        frames(&mut l, &mut h, 6.0);
        for n in ["Kim", "Mo"] {
            let r = row(&l, n);
            assert!(!r.seat.is_present() && !r.tick() && r.shown == Shown::plain(n), "{r:?}");
        }
    }

    /// (a) A ghost seat shows no persona name and no contact match; the
    /// honest host seat next to it does. Also: nothing the contacts do fires.
    #[test]
    fn a_ghost_seat_shows_no_persona_and_matches_no_contact() {
        let mut g = ghost_lobby();
        // Sam is one of my invited contacts: a ghost must not turn that into "joined".
        let info = decented_signet::PersonaInfo { persona: g.sam.public_key(), runtime: nostr::PublicKey::from_byte_array(g.sam_rt.public_key().to_bytes()), valid_from: 0, valid_until: u64::MAX };
        g.lobby.panel.mark_invited(info.persona);
        frames(&mut g.lobby, &mut g.h, 6.5);
        let sam = row(&g.lobby, "Sam");
        assert!(matches!(sam.seat, Seat::Unproven), "{:?}", sam.seat);
        assert_eq!(sam.shown, Shown::plain("Sam"), "no label, no tick, no key line for a ghost");
        assert!(!sam.tick());
        assert!(g.lobby.panel.was_invited(&g.sam.public_key()), "still just invited: a ghost is not 'joined'");
        assert!(g.lobby.toast.as_ref().is_none_or(|(t, _)| !t.contains("joined")), "{:?}", g.lobby.toast);
        // The honest seat in the same lobby is proven.
        let host = row(&g.lobby, "Host");
        assert!(host.seat.is_present(), "{:?}", host.seat);
        assert!(host.shown.key_line.is_some(), "present but no contact: the key line, no tick");
        assert!(!host.tick());
        let _ = (&g.members, &g.host);
    }

    /// (c) Checking shows the plain name with no tier, no persona and no
    /// contact, even though the attestation is genuine and the persona is a
    /// contact. Once proven, the same seat shows all of it.
    #[test]
    fn checking_shows_the_plain_name_with_no_tier() {
        let m = OnlineMatch::demo_presence_lobby("Alex");
        let (sam, jo, kim) = (m.guest_persona("Sam"), m.guest_persona("Jo"), m.guest_persona("Kim"));
        let mut h = Harness::new();
        h.online.demo_contacts = Some(vec![friend('s', "Sam", sam, Tier::Kin), friend('j', "Jo", jo, Tier::Kith), friend('k', "Kim", kim, Tier::Kin)]);
        let mut l = LobbyScreen::with(m);
        frames(&mut l, &mut h, 0.5);
        let kim = row(&l, "Kim");
        assert_eq!(kim.seat, Seat::Checking);
        assert_eq!(kim.shown, Shown::plain("Kim"), "Checking carries no label, no tick and no tier");
        assert!(!kim.tick());
        // Sam proved presence: persona, label and tier.
        let sam = row(&l, "Sam");
        assert!(sam.seat.is_present(), "{:?}", sam.seat);
        assert_eq!(sam.contact().map(|c| c.tier), Some(Some(Tier::Kin)));
        assert_eq!(sam.shown_name(), "Sam");
        assert!(sam.tick());
        // Jo could not prove it and has been waiting past the Checking window.
        let jo = row(&l, "Jo");
        assert!(matches!(jo.seat, Seat::Unproven), "{:?}", jo.seat);
        assert_eq!(jo.shown, Shown::plain("Jo"), "Kith friend, but unproven");
        assert!(!jo.tick());
        // Kim never proves it: after the Checking window she is Unverified, never Present.
        frames(&mut l, &mut h, 6.0);
        assert!(matches!(row(&l, "Kim").seat, Seat::Unproven));
        assert_eq!(row(&l, "Kim").contact(), None);
        assert!(!row(&l, "Kim").tick());
    }

    /// (b) In an honest three-seat lobby every seat is Present, and a friend
    /// that was invited is marked in the lobby, once.
    #[test]
    fn an_honest_three_seat_lobby_shows_every_persona_present() {
        let m = OnlineMatch::demo_host("Alex", 0, &[("Sam", 1), ("Jo", 2)], 0);
        let sam = m.guest_persona("Sam");
        let mut h = Harness::new();
        h.online.demo_contacts = Some(vec![friend('s', "Sam", sam, Tier::Kin)]);
        let mut l = LobbyScreen::with(m);
        l.panel.mark_invited(sam);
        frames(&mut l, &mut h, 0.2);
        let rows = l.seat_rows();
        assert_eq!(rows.len(), 3, "{rows:?}");
        for r in &rows {
            assert!(r.seat.is_present(), "{r:?}");
            assert!(!r.shown_name().is_empty(), "{r:?}");
        }
        let sam_row = row(&l, "Sam");
        assert_eq!(sam_row.contact().map(|c| (c.name.as_str(), c.tier)), Some(("Sam", Some(Tier::Kin))));
        assert!(rows.iter().filter(|r| r.contact().is_some()).count() == 1, "only the friend is matched");
        assert_eq!(rows.iter().filter(|r| r.tick() && !r.me).count(), 1, "only the friend gets the tick");
        assert_eq!(l.toast.as_ref().map(|(t, _)| t.as_str()), Some("Sam joined!"));
    }

    /// Signed in, with a valid attestation, but a nearby host seats me without
    /// it: one quiet line, no alarm, and not again. Nothing for a player whose
    /// attestation came through, or who had none to show.
    #[test]
    fn a_signed_in_player_seated_as_a_guest_is_told_once() {
        for (shows, seated_with_it) in [(true, false), (true, true), (false, false)] {
            let mut host = hostile_join(1);
            let me = nostr::PublicKey::from_byte_array(host.viewer.public_key().to_bytes());
            let mine = attest(&Keys::generate(), &me, crate::online::persona::unix_now());
            let relays = vec!["wss://relay.me.example/v1".to_string()];
            let m = host.m.as_mut().expect("match");
            m.dialled_nearby();
            m.set_own_proof(shows.then(|| mine.clone()), if shows && !seated_with_it { relays } else { Vec::new() });
            let host_pk = host.host_rt.public_key().to_bytes();
            let members = vec![Hostile::member(0, host_pk, [7; 32], "Host"), Hostile::member(1, me.to_bytes(), host.my_nonce, "Me")];
            let own = if seated_with_it {
                Hostile::persona(1, &host.viewer, &mine)
            } else {
                ToClient::Persona { slot: 1, pubkey: Some(me.to_bytes()), part: 0, parts: 0, bytes: Vec::new(), inbox_relays: Vec::new() }
            };
            let (_, sign) = twang_session::presence::signer_from_keys(&host.viewer);
            let msgs = [
                Hostile::persona(0, &host.host_rt, &host.host_att),
                own,
                Hostile::lobby(&[(0, "Host"), (1, "Me")]),
                ToClient::Epoch { epoch_id: 1, members: members.clone() },
                host.host_seat_presence(1, &members),
                ToClient::SeatPresence { slot: 1, epoch_id: 1, sig: sign(&twang_session::presence::digest(&host_pk, 1, &members)) },
            ];
            host.send(&msgs);
            let mut l = LobbyScreen::with(host.m.take().expect("match"));
            let mut h = Harness::new();
            frames(&mut l, &mut h, 0.2);
            assert!(!l.problem && !l.session().unwrap().host_problem());
            assert_eq!(row(&l, "Me").seat == Seat::Guest, !seated_with_it, "{:?}", row(&l, "Me"));
            assert_eq!(l.toast_text(), (shows && !seated_with_it).then_some(UNCHECKED_TEXT));
            l.toast = None;
            frames(&mut l, &mut h, 0.5);
            assert_eq!(l.toast_text(), None, "once");
        }
    }

    /// (f) A seat that merely never proved it is in this lobby gets the plain
    /// warning, once per connection (not the "couldn't be verified" one).
    #[test]
    fn an_unproven_seat_gets_the_plain_warning_once() {
        let mut g = ghost_lobby();
        frames(&mut g.lobby, &mut g.h, 6.5);
        assert_eq!(
            g.lobby.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Sam isn't verified \u{2014} they might not be who they say."),
            "{:?}",
            g.lobby.toast
        );
        g.lobby.toast = None;
        frames(&mut g.lobby, &mut g.h, 3.0);
        assert_eq!(g.lobby.toast, None, "once per seat per connection");
    }

    /// The first epoch a just-seated player sees can say
    /// "unverified" (its nonce in it already stale) before a fresh one proves
    /// the seat. That is not a verdict: no warning until the seat has been
    /// listed for the whole Checking window and is still not proven.
    #[test]
    fn a_seat_is_warned_about_only_once_it_has_settled() {
        let mut host = hostile_join(2);
        host.send(&[Hostile::lobby(&[(2, "Me")])]);
        // 16 s in the lobby alone: the Hello nonce is past its 15 s.
        for _ in 0..(16.0 / DT) as usize {
            host.m.as_mut().expect("match").advance(DT);
        }
        let members = vec![
            Hostile::member(0, host.host_rt.public_key().to_bytes(), [7; 32], "Host"),
            Hostile::member(2, host.viewer.public_key().to_bytes(), host.my_nonce, "Me"),
        ];
        let host_att = host.host_att.clone();
        let msgs = vec![
            Hostile::persona(0, &host.host_rt, &host_att),
            Hostile::lobby(&[(0, "Host"), (2, "Me")]),
            ToClient::Epoch { epoch_id: 1, members: members.clone() },
            host.host_seat_presence(1, &members),
        ];
        host.send(&msgs);
        let mut l = LobbyScreen::with(host.m.take().expect("match"));
        let mut h = Harness::new();
        frames(&mut l, &mut h, 0.1);
        assert!(matches!(row(&l, "Host").seat, Seat::Unproven), "the stale first epoch: {:?}", row(&l, "Host").seat);
        assert_eq!(l.toast, None, "no warning off the first epoch");
        frames(&mut l, &mut h, 4.6);
        assert_eq!(l.toast, None, "no warning while the seat is younger than the Checking window");
        frames(&mut l, &mut h, 0.6);
        assert_eq!(
            l.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Host isn't verified \u{2014} they might not be who they say."),
            "settled and still unproven: warned"
        );
    }

    /// (f) A seat whose attestation fails verification keeps the stronger
    /// wording; the plain one is only for a seat that is merely unproven.
    #[test]
    fn a_failed_attestation_keeps_the_stronger_warning() {
        let strong = seat_warning("Jo", &Seat::Unverified("expired".into())).expect("a warning");
        assert_eq!(strong, "Jo's My Signet persona couldn't be verified. Leave if you don't trust this game.");
        let plain = seat_warning("Jo", &Seat::Unproven).expect("a warning");
        assert_eq!(plain, "Jo isn't verified \u{2014} they might not be who they say.");
        assert_ne!(strong, plain);
        assert_eq!(seat_warning("Jo", &Seat::Checking), None, "a seat still being checked says nothing");
        let info = decented_signet::PersonaInfo { persona: Keys::generate().public_key(), runtime: Keys::generate().public_key(), valid_from: 0, valid_until: u64::MAX };
        assert_eq!(seat_warning("Jo", &Seat::Present(info)), None);
    }

    /// A hostile host whose epoch seats this player (slot 1) with a nonce it
    /// never sent. Returns the host (keep it alive: dropping it closes the
    /// room) and the lobby over the viewer's session.
    fn lying_host_lobby() -> (Hostile, LobbyScreen) {
        let mut host = hostile_join(1);
        let host_att = host.host_att.clone();
        let wrong = vec![
            Hostile::member(0, host.host_rt.public_key().to_bytes(), [7; 32], "Host"),
            // Not the nonce this player sent: the host is lying about its seat.
            Hostile::member(1, host.viewer.public_key().to_bytes(), [0xEE; 32], "Me"),
        ];
        assert_ne!(host.my_nonce, [0xEE; 32]);
        host.send(&[
            Hostile::persona(0, &host.host_rt, &host_att),
            Hostile::lobby(&[(0, "Host"), (1, "Me")]),
            ToClient::Epoch { epoch_id: 1, members: wrong },
        ]);
        let m = host.m.take().expect("match");
        (host, LobbyScreen::with(m))
    }

    /// (d) A host that seats this player wrongly raises the modal once per
    /// connection; Stay dismisses it for good.
    #[test]
    fn a_host_problem_raises_the_modal_once() {
        let (_host, mut l) = lying_host_lobby();
        let mut h = Harness::new();
        assert!(!l.problem);
        frames(&mut l, &mut h, 0.2);
        assert!(l.problem, "the modal is up");
        assert!(l.session().unwrap().host_problem());
        // Stay dismisses it and it does not come back, here or on a rebuilt lobby screen.
        assert!(l.act(LobbyAction::Stay, &mut h.ctx(0.0, 0.0)).is_none());
        assert!(!l.problem);
        frames(&mut l, &mut h, 1.0);
        assert!(!l.problem, "once per connection");
        let m = l.m.take().expect("match");
        let mut again = LobbyScreen::with(m);
        frames(&mut again, &mut h, 0.5);
        assert!(!again.problem, "a new lobby screen on the same connection stays quiet");
    }

    /// Back over the host-problem modal is Leave, at once (no "press again").
    #[test]
    fn back_over_the_host_problem_modal_leaves() {
        let (_host, mut l) = lying_host_lobby();
        let mut h = Harness::new();
        frames(&mut l, &mut h, 0.2);
        assert!(l.problem);
        let t = l.back(&mut h.ctx(0.0, 0.0));
        assert!(matches!(&t, Transition::To(s) if s.kind() == ScreenKind::Home), "Back = Leave");
        assert!(l.m.is_none(), "the match was left");
    }
}

#[cfg(test)]
mod toast_position_tests {
    //! Toasts sit above the bottom action bar, inside the safe area (every
    //! screen draws them through `widgets::toast_above`).
    use super::*;
    use crate::audio::Audio;
    use crate::cli::Options;
    use crate::engine::Engine;
    use crate::haptics::NoHaptics;
    use crate::platform::data_dir::Profile;
    use crate::ui::screens::test_support::online;
    use decented_signet::relay::FakeNetwork;

    const LONG: &str = "Jo's My Signet persona couldn't be verified. Leave if you don't trust this game.";

    fn lobby_engine() -> Engine {
        let o = online("toast", &FakeNetwork::new(), None);
        let dir = o.net_config().data_dir.clone();
        let l = LobbyScreen::with(OnlineMatch::demo_host("Alex", 0, &[("Sam", 1), ("Jo", 3)], 1)).with_demo_code("KWTQPM");
        Engine::new(Box::new(l), Audio::silent(), Box::new(NoHaptics::default()), Profile { onboarded: true, ..Profile::default() }, dir, Options::default(), o)
    }

    /// (e) The toast's rectangle never touches the START button's, whatever
    /// the screen size or safe-area inset, and stays on screen.
    #[test]
    fn the_toast_does_not_cover_the_start_button() {
        for (w, h, bottom) in [(450.0, 900.0, 0.0), (360.0, 640.0, 0.0), (412.0, 915.0, 34.0)] {
            let mut e = lobby_engine();
            e.opts.size = (w, h);
            e.insets.bottom = bottom;
            let mut start = None;
            e.with_screen::<LobbyScreen>(|l, ctx| {
                l.toast = Some((LONG.into(), 4.0));
                start = Some(l.layout(ctx).start.to_egui());
                Transition::None
            });
            let out = e.frame(1.0 / 60.0, Vec2::new(w, h), 1.0, egui::RawInput::default());
            assert!(!out.quit);
            let toast: egui::Rect = e.egui.data(|d| d.get_temp(egui::Id::new(widgets::TOAST_RECT_ID))).expect("the toast was drawn");
            let start = start.expect("start rect");
            assert!(!toast.intersects(start), "{w}x{h} inset {bottom}: toast {toast:?} covers START {start:?}");
            assert!(toast.max.y <= start.min.y, "above the bar: toast {toast:?}, START {start:?}");
            assert!(start.max.y <= h - bottom, "START stays inside the safe area: {start:?}");
            assert!(toast.min.x >= 0.0 && toast.max.x <= w && toast.min.y >= 0.0, "on screen: {toast:?}");
        }
    }
}

#[cfg(test)]
mod bot_controls_tests {
    //! Bots in multiplayer: "Bots: - N +" and the difficulty chips are the
    //! host's alone; a client sees the bot rows read-only.
    use super::*;
    use crate::audio::Audio;
    use crate::cli::Options;
    use crate::engine::Engine;
    use crate::haptics::NoHaptics;
    use crate::online::session::testkit::{hostile_join, Hostile};
    use crate::platform::data_dir::Profile;
    use crate::ui::screens::test_support::online;
    use decented_signet::relay::FakeNetwork;
    use twang_session::proto::ToClient;

    fn engine(l: LobbyScreen) -> Engine {
        let o = online("bots", &FakeNetwork::new(), None);
        let dir = o.net_config().data_dir.clone();
        Engine::new(Box::new(l), Audio::silent(), Box::new(NoHaptics::default()), Profile { onboarded: true, ..Profile::default() }, dir, Options::default(), o)
    }

    fn probe_at(e: &mut Engine, w: f32, h: f32, frames: usize) -> LobbyProbe {
        e.opts.size = (w, h);
        for _ in 0..frames {
            e.frame(1.0 / 60.0, Vec2::new(w, h), 1.0, egui::RawInput::default());
        }
        e.egui.data(|d| d.get_temp::<LobbyProbe>(egui::Id::new(LOBBY_PROBE_ID))).expect("the lobby leaves its probe")
    }

    fn rows(e: &mut Engine) -> Vec<SeatRow> {
        let mut out = Vec::new();
        e.with_screen::<LobbyScreen>(|l, _| {
            out = l.seat_rows();
            Transition::None
        });
        out
    }

    fn act(e: &mut Engine, a: LobbyAction) {
        e.with_screen::<LobbyScreen>(|l, ctx| {
            l.act(a, ctx);
            Transition::None
        });
    }

    /// Pointer events for one frame at `pos` (a move, and a press or release if given).
    fn pointer(e: &mut Engine, w: f32, h: f32, pos: Pos2, button: Option<bool>) {
        let mut events = vec![egui::Event::PointerMoved(pos)];
        if let Some(pressed) = button {
            events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
        }
        e.frame(1.0 / 60.0, Vec2::new(w, h), 1.0, egui::RawInput { events, ..Default::default() });
    }

    fn full_host() -> Engine {
        let guests: Vec<(&str, u8)> = vec![("A", 1), ("B", 2), ("C", 3), ("D", 4), ("E", 5), ("F", 6), ("G", 7)];
        engine(LobbyScreen::with(OnlineMatch::demo_host("Alex", 0, &guests, 0)).with_demo_code("KWTQPM"))
    }

    fn scroll_of(e: &mut Engine) -> f32 {
        let mut s = 0.0;
        e.with_screen::<LobbyScreen>(|l, _| {
            s = l.scroll;
            Transition::None
        });
        s
    }

    /// A nearby-only room (the room a host protects) has no relays, so its
    /// code, QR, Copy, Share invite and Invite friends reach nobody: the card
    /// says how friends join instead, and none of them is drawn.
    #[test]
    fn a_nearby_only_room_offers_no_code_qr_or_invites() {
        let (w, h) = (360.0, 780.0);
        let lobby = || LobbyScreen::with(OnlineMatch::demo_host("Alex", 0, &[("Sam", 1)], 0)).with_demo_code("KWTQPM");
        let online = probe_at(&mut engine(lobby()), w, h, 3);
        for (what, r) in [("code", online.code), ("qr", online.qr), ("copy", online.copy), ("share", online.share), ("invite", online.invite)] {
            assert!(r != egui::Rect::NOTHING, "an online room shows its {what}");
        }
        let mut e = engine(lobby().with_demo_nearby());
        let nearby = probe_at(&mut e, w, h, 3);
        for (what, r) in [("code", nearby.code), ("qr", nearby.qr), ("copy", nearby.copy), ("tell", nearby.tell), ("share", nearby.share), ("invite", nearby.invite)] {
            assert_eq!(r, egui::Rect::NOTHING, "a nearby-only room shows no {what}");
        }
        assert!(nearby.nearby != egui::Rect::NOTHING, "it says friends join from Nearby");
        assert!(nearby.bots.as_ref().is_some_and(|b| b.row.min.y < online.bots.as_ref().unwrap().row.min.y), "the bots row moves up into the free space");
    }

    #[test]
    fn a_drag_that_starts_on_a_kick_button_scrolls_the_list_and_kicks_nobody() {
        let (w, h) = (320.0, 640.0);
        let mut e = full_host();
        let p = probe_at(&mut e, w, h, 3);
        let kick = p.seats[1].kick.expect("a guest seat has a kick button");
        assert!(p.list_view.contains_rect(kick), "seat 1's kick is whole in the window: {kick:?} {:?}", p.list_view);
        let n = rows(&mut e).len();
        let from = kick.center();
        pointer(&mut e, w, h, from, Some(true));
        for i in 1..=8 {
            pointer(&mut e, w, h, from - egui::vec2(0.0, 6.0 * i as f32), None);
        }
        pointer(&mut e, w, h, from - egui::vec2(0.0, 48.0), Some(false));
        for _ in 0..2 {
            e.frame(1.0 / 60.0, Vec2::new(w, h), 1.0, egui::RawInput::default());
        }
        assert!(scroll_of(&mut e) > 10.0, "the drag scrolled the list");
        assert_eq!(rows(&mut e).len(), n, "and nobody was kicked");
    }

    #[test]
    fn a_tap_on_a_whole_kick_button_kicks_that_seat() {
        let (w, h) = (320.0, 640.0);
        let mut e = full_host();
        let p = probe_at(&mut e, w, h, 3);
        let n = rows(&mut e).len();
        let at = p.seats[1].kick.expect("a kick button").center();
        pointer(&mut e, w, h, at, None);
        pointer(&mut e, w, h, at, Some(true));
        pointer(&mut e, w, h, at, Some(false));
        for _ in 0..3 {
            e.frame(1.0 / 60.0, Vec2::new(w, h), 1.0, egui::RawInput::default());
        }
        assert_eq!(rows(&mut e).len(), n - 1, "the control test: a plain tap does kick");
    }

    #[test]
    fn a_tap_outside_the_list_window_reaches_no_row_control() {
        let (w, h) = (320.0, 640.0);
        let mut e = full_host();
        let p = probe_at(&mut e, w, h, 3);
        let n = rows(&mut e).len();
        // Scroll so seat 1's row centre just clears the top of the window: its kick button
        // is half in the window and half over the header gap.
        let (row, kick) = (p.seats[1].row, p.seats[1].kick.unwrap());
        let target = p.list_view.min.y - 6.0;
        let by = row.center().y - target;
        e.with_screen::<LobbyScreen>(|l, _| {
            l.scroll = by;
            Transition::None
        });
        let p = probe_at(&mut e, w, h, 3);
        let kick2 = p.seats[1].kick.unwrap();
        assert!(kick2.min.y < p.list_view.min.y && kick2.max.y > p.list_view.min.y, "half in the window: {kick2:?} {:?} ({kick:?})", p.list_view);
        let outside = Pos2::new(kick2.center().x, p.list_view.min.y - 3.0);
        pointer(&mut e, w, h, outside, None);
        pointer(&mut e, w, h, outside, Some(true));
        pointer(&mut e, w, h, outside, Some(false));
        e.frame(1.0 / 60.0, Vec2::new(w, h), 1.0, egui::RawInput::default());
        assert_eq!(rows(&mut e).len(), n, "a tap on the part over the header kicked someone");
        // Wholly scrolled away: seat 1's centre is far above the window, and so is any tap there.
        e.with_screen::<LobbyScreen>(|l, _| {
            l.scroll = f32::MAX;
            Transition::None
        });
        let p = probe_at(&mut e, w, h, 3);
        let gone = p.seats[1].kick.unwrap();
        assert!(gone.max.y < p.list_view.min.y, "{gone:?}");
        let at = Pos2::new(gone.center().x, p.list_view.min.y - 3.0);
        pointer(&mut e, w, h, at, None);
        pointer(&mut e, w, h, at, Some(true));
        pointer(&mut e, w, h, at, Some(false));
        e.frame(1.0 / 60.0, Vec2::new(w, h), 1.0, egui::RawInput::default());
        assert_eq!(rows(&mut e).len(), n);
    }

    #[test]
    fn the_host_sees_the_bot_controls_and_each_bot_is_a_read_only_robot_row() {
        for (w, h) in [(320.0, 800.0), (360.0, 800.0), (412.0, 915.0)] {
            let mut e = engine(LobbyScreen::with(OnlineMatch::demo_host("Alex", 0, &[("Sam", 1)], 0)).with_demo_code("KWTQPM"));
            let p = probe_at(&mut e, w, h, 3);
            let at = format!("{w} dp");
            let b = p.bots.clone().expect("the host has the bot controls");
            assert_eq!((b.count, b.difficulty), (0, Difficulty::Normal), "{at}");
            // Whole on screen, thumb-sized, clear of each other, and above the player list.
            let screen = egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(w, h));
            assert!(screen.contains_rect(b.row), "{at}: {:?}", b.row);
            assert!(b.minus.width() >= 32.0 && b.plus.width() >= 32.0 && b.minus.height() >= 32.0, "{at}: thumb-sized -/+");
            let parts = [b.minus, b.plus, b.chips[0], b.chips[1], b.chips[2]];
            for (i, r) in parts.iter().enumerate() {
                assert!(b.row.contains_rect(*r), "{at}: part {i} {r:?} outside the row {:?}", b.row);
                for r2 in &parts[i + 1..] {
                    assert!(!r.intersects(*r2), "{at}: {r:?} overlaps {r2:?}");
                }
            }
            assert!(p.seats[0].row.min.y >= b.row.max.y, "{at}: the list starts below the bots row");
            // + adds a robot row: a bot name, no ready pill, no -/+ stepper, but the host can remove it.
            act(&mut e, LobbyAction::BotAdd);
            let p = probe_at(&mut e, w, h, 60);
            assert_eq!(p.bots.as_ref().map(|b| b.count), Some(1), "{at}");
            assert_eq!(p.seats.len(), 3, "{at}: the host, Sam and the bot");
            let bot_slot = rows(&mut e).into_iter().find(|r| r.seat == Seat::Bot).map(|r| r.slot).expect("a bot row");
            let bot = p.seats.iter().find(|s| s.slot == bot_slot).expect("its probe");
            assert!(bot.minus.is_none() && bot.plus.is_none() && bot.ready.is_none(), "{at}: no stepper, no ready pill");
            assert!(bot.kick.is_some(), "{at}: the host can remove it");
            assert_eq!(bot.handicap, egui::Rect::NOTHING, "{at}: no handicap shown");
            assert!(bot.name.width() >= 12.0 && bot.name.max.x <= bot.name_right + 0.5, "{at}: its name fits");
            // The chip changes the one difficulty.
            act(&mut e, LobbyAction::BotDifficulty(Difficulty::Hard));
            assert_eq!(probe_at(&mut e, w, h, 2).bots.map(|b| b.difficulty), Some(Difficulty::Hard), "{at}");
            act(&mut e, LobbyAction::BotRemove);
            assert_eq!(probe_at(&mut e, w, h, 60).bots.map(|b| b.count), Some(0), "{at}");
        }
    }

    #[test]
    fn the_protect_sheet_names_a_relayed_guest_as_not_on_wifi_but_not_a_lan_guest() {
        let mut host = hostile_join(1);
        let host_att = host.host_att.clone();
        let ToClient::Lobby(mut lobby) = Hostile::lobby(&[(0, "Host"), (1, "Me"), (2, "Lana"), (3, "Rhea")]) else { unreachable!() };
        lobby.players[1].link = LinkKind::Lan;
        lobby.players[2].link = LinkKind::Lan;
        lobby.players[3].link = LinkKind::Relayed;
        host.send(&[Hostile::persona(0, &host.host_rt, &host_att), ToClient::Lobby(lobby)]);
        let l = LobbyScreen::with(host.m.take().expect("match"));
        let lines = l.protect_sheet_lines();
        let away = crate::ui::screens::migration::not_on_wifi(&["Rhea".into()]);
        assert!(lines.contains(&away), "{lines:?}");
        assert!(!lines.iter().any(|line| line.contains("Lana")), "{lines:?}");
    }

    #[test]
    fn a_pending_relayed_joiner_reads_via_relay_not_same_wifi() {
        assert_eq!(pending_label(LinkKind::Lan), "Confirming · same Wi-Fi");
        assert_eq!(pending_label(LinkKind::Relayed), "Confirming · via relay");
    }

    #[test]
    fn a_client_sees_no_bot_controls_and_bot_rows_read_only() {
        let mut host = hostile_join(1);
        let host_att = host.host_att.clone();
        let ToClient::Lobby(mut lobby) = Hostile::lobby(&[(0, "Host"), (1, "Me"), (2, "Vega")]) else { unreachable!() };
        lobby.players[2].bot = true;
        lobby.players[2].ready = true;
        lobby.players[2].link = LinkKind::Local;
        host.send(&[Hostile::persona(0, &host.host_rt, &host_att), ToClient::Lobby(lobby)]);
        let m = host.m.take().expect("match");
        let mut e = engine(LobbyScreen::with(m));
        let p = probe_at(&mut e, 360.0, 800.0, 3);
        assert!(p.bots.is_none(), "a client has no bot controls");
        assert_eq!(p.seats.len(), 3);
        let bot = p.seats.iter().find(|s| s.slot == 2).expect("the bot row");
        assert!(bot.minus.is_none() && bot.plus.is_none() && bot.kick.is_none() && bot.ready.is_none(), "read-only: {bot:?}");
        // It reads as a bot, never as an unverified stranger.
        let rows = rows(&mut e);
        let vega = rows.iter().find(|r| r.name == "Vega").expect("Vega");
        assert_eq!(vega.seat, Seat::Bot);
        assert!(!vega.tick() && vega.contact().is_none());
        assert_eq!(seat_warning("Vega", &vega.seat), None);
    }
}

#[cfg(test)]
mod ready_tests {
    //! The lobby starts when everyone is ready: a tap on the host's button is
    //! Ready, a second's hold starts the match now, and a synchronised 3-2-1 runs in between.
    use super::*;
    use crate::ui::screens::test_support::Harness;

    const DT: f32 = 1.0 / 60.0;

    fn lobby(guests: &[(&str, u8)]) -> LobbyScreen {
        LobbyScreen::with(OnlineMatch::demo_host("Alex", 0, guests, 0))
    }

    /// Run `secs` of frames; stops early with the transition if the screen leaves.
    fn run(l: &mut LobbyScreen, h: &mut Harness, secs: f32) -> Option<Transition> {
        for _ in 0..(secs / DT) as usize {
            let t = l.update(&mut h.ctx(DT, 0.0));
            if !t.is_none() {
                return Some(t);
            }
        }
        None
    }

    /// The host's button held down for `secs`, then released; what the gesture asked for, applied.
    fn press(l: &mut LobbyScreen, h: &mut Harness, secs: f32) -> Vec<LobbyAction> {
        let mut out = Vec::new();
        let mut t = 0.0;
        while t < secs {
            out.extend(l.hold_step(true, true, DT));
            t += DT;
        }
        out.extend(l.hold_step(false, true, DT));
        for a in &out {
            let _ = l.act(a.clone(), &mut h.ctx(0.0, 0.0));
        }
        out
    }

    fn ready_of(l: &LobbyScreen, name: &str) -> bool {
        l.session().unwrap().lobby().unwrap().players.iter().find(|p| p.name == name).map(|p| p.ready).unwrap()
    }

    #[test]
    fn a_tap_toggles_the_hosts_ready_and_everyone_sees_it() {
        let mut h = Harness::new();
        let mut l = lobby(&[("Sam", 1)]);
        assert_eq!(press(&mut l, &mut h, 0.1), vec![LobbyAction::Ready]);
        assert!(run(&mut l, &mut h, 0.4).is_none());
        assert!(l.session().unwrap().me().is_ready());
        assert!(ready_of(&l, "Alex"), "the roster everyone gets shows the host ready");
        assert_eq!(press(&mut l, &mut h, 0.2), vec![LobbyAction::Ready]);
        run(&mut l, &mut h, 0.4);
        assert!(!ready_of(&l, "Alex"), "and a second tap takes it back");
    }

    #[test]
    fn a_half_second_hold_does_nothing_and_a_full_second_forces_without_toggling() {
        let mut h = Harness::new();
        let mut l = lobby(&[("Sam", 1)]);
        assert_eq!(press(&mut l, &mut h, 0.5), vec![], "between a tap and a force: nothing");
        assert!(run(&mut l, &mut h, 0.4).is_none());
        assert!(!l.session().unwrap().me().is_ready(), "a hold never toggles ready");
        assert!(!matches!(l.session().unwrap().me().phase(), ClientPhase::Countdown | ClientPhase::Playing));
        // Sam is not ready: the force starts anyway, with both seats.
        assert_eq!(press(&mut l, &mut h, 1.1), vec![LobbyAction::Start]);
        let t = run(&mut l, &mut h, 0.5);
        assert!(matches!(t, Some(Transition::To(_))), "the match began");
    }

    #[test]
    fn a_forced_start_needs_two_seats() {
        let mut h = Harness::new();
        let mut l = lobby(&[]);
        assert_eq!(press(&mut l, &mut h, 1.1), vec![LobbyAction::Start]);
        assert_eq!(l.toast_text(), Some("You need at least 2 players to start."));
    }

    #[test]
    fn an_unready_joiner_holds_the_lobby_until_they_are_ready_then_one_3_2_1_starts_it() {
        let mut h = Harness::new();
        let mut l = lobby(&[("Sam", 1)]);
        press(&mut l, &mut h, 0.1);
        assert!(run(&mut l, &mut h, 5.0).is_none(), "Sam is not ready: no 3-2-1, no match");
        assert!(l.countdown_ms().is_none());
        assert_eq!(l.not_ready_names(), vec!["Sam".to_string()]);
        l.session_mut().unwrap().demo_guest_ready("Sam", true);
        let mut seen = Vec::new();
        let mut went = None;
        for _ in 0..(6.0 / DT) as usize {
            let t = l.update(&mut h.ctx(DT, 0.0));
            if !t.is_none() {
                went = Some(t);
                break;
            }
            if let Some(ms) = l.countdown_ms() {
                let n = ms.div_ceil(1000);
                if seen.last() != Some(&n) {
                    seen.push(n);
                }
            }
        }
        assert!(matches!(went, Some(Transition::To(_))), "the match started at the 3-2-1's end");
        assert_eq!(seen, vec![3, 2, 1], "one 3-2-1, each number once");
        assert!(l.go, "and the game screen opens on GO, with no second countdown");
    }

    #[test]
    fn the_hosts_button_while_counting_only_cancels() {
        let mut h = Harness::new();
        let mut l = lobby(&[("Sam", 1)]);
        l.session_mut().unwrap().demo_guest_ready("Sam", true);
        press(&mut l, &mut h, 0.1);
        for _ in 0..120 {
            let _ = l.update(&mut h.ctx(DT, 0.0));
            if l.countdown_ms().is_some() {
                break;
            }
        }
        assert!(l.countdown_ms().is_some());
        // A tap now is Not ready, never Ready again, however often it comes.
        for _ in 0..3 {
            let _ = l.act(LobbyAction::Ready, &mut h.ctx(0.0, 0.0));
            assert!(!l.session().unwrap().me().is_ready());
        }
        assert!(run(&mut l, &mut h, 0.5).is_none());
        assert!(l.countdown_ms().is_none(), "the host cancelled it for everyone");
    }

    #[test]
    fn a_joiner_going_to_the_background_stops_the_3_2_1_for_everyone() {
        let mut h = Harness::new();
        let mut l = lobby(&[("Sam", 1)]);
        l.session_mut().unwrap().demo_guest_ready("Sam", true);
        press(&mut l, &mut h, 0.1);
        for _ in 0..120 {
            let _ = l.update(&mut h.ctx(DT, 0.0));
            if l.countdown_ms().is_some() {
                break;
            }
        }
        assert!(l.countdown_ms().is_some());
        // What a joiner's screen does on `on_background`, here for the guest's session.
        l.session_mut().unwrap().demo_guest_ready("Sam", false);
        assert!(run(&mut l, &mut h, 0.6).is_none());
        assert!(l.countdown_ms().is_none(), "Sam's Not ready cancelled it for the host's screen too");
    }

    #[test]
    fn a_press_that_slides_off_the_button_or_is_cancelled_never_toggles_or_forces() {
        let mut h = Harness::new();
        let mut l = lobby(&[("Sam", 1)]);
        assert_eq!(l.hold_step(true, true, 0.05), None);
        assert_eq!(l.hold_step(true, false, 0.05), None);
        assert_eq!(l.hold_step(false, false, 0.016), None, "released off the button: not a tap");
        // A press left behind a sheet or modal is forgotten (the ui calls this when it is not drawn).
        assert_eq!(l.hold_step(true, true, 0.05), None);
        l.hold.cancel();
        assert_eq!(l.hold_step(false, true, 0.016), None, "and its release later is not a tap");
        assert!(run(&mut l, &mut h, 0.3).is_none());
        assert!(!l.session().unwrap().me().is_ready());
    }

    #[test]
    fn going_to_the_background_drops_the_hosts_ready() {
        let mut h = Harness::new();
        let mut l = lobby(&[("Sam", 1)]);
        press(&mut l, &mut h, 0.1);
        run(&mut l, &mut h, 0.3);
        assert!(ready_of(&l, "Alex"));
        l.on_background(&mut h.ctx(0.0, 0.0));
        assert!(!l.session().unwrap().me().is_ready());
        run(&mut l, &mut h, 0.4);
        assert!(!ready_of(&l, "Alex"), "and the roster agrees");
    }
}

#[cfg(test)]
mod room_failure_tests {
    //! The hosting-failure text is worked out once per failure, and forgotten
    //! when the link recovers or the room is left.
    use super::*;
    use std::cell::Cell;

    #[test]
    fn the_text_is_worked_out_once_and_cleared_when_the_link_recovers() {
        let calls = Cell::new(0);
        let text = |why: &str| {
            calls.set(calls.get() + 1);
            format!("text {} for {why}", calls.get())
        };
        let mut cache = None;
        let first = room_failure_note(&mut cache, Some("relay down".into()), text);
        assert_eq!(first.as_deref(), Some("text 1 for relay down"));
        for _ in 0..3 {
            assert_eq!(room_failure_note(&mut cache, Some("relay down".into()), text), first, "kept while it keeps failing");
        }
        assert_eq!(calls.get(), 1, "the network is probed once, not every frame");
        // The link recovers (or the room is reopened): nothing to say, nothing kept.
        assert_eq!(room_failure_note(&mut cache, None, text), None);
        assert!(cache.is_none());
        // A later failure, even for the same reason, computes fresh text.
        assert_eq!(room_failure_note(&mut cache, Some("relay down".into()), text).as_deref(), Some("text 2 for relay down"));
        // A different reason replaces the kept text too.
        assert_eq!(room_failure_note(&mut cache, Some("no network".into()), text).as_deref(), Some("text 3 for no network"));
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn leaving_the_room_clears_the_kept_text() {
        use crate::audio::Audio;
        use crate::cli::Options;
        use crate::engine::Engine;
        use crate::haptics::NoHaptics;
        use crate::platform::data_dir::Profile;
        use crate::ui::screens::test_support::online;
        use decented_signet::relay::FakeNetwork;
        let o = online("roomfail", &FakeNetwork::new(), None);
        let dir = o.net_config().data_dir.clone();
        let l = LobbyScreen::with(OnlineMatch::demo_host("Alex", 0, &[], 0));
        let mut e = Engine::new(Box::new(l), Audio::silent(), Box::new(NoHaptics::default()), Profile { onboarded: true, ..Profile::default() }, dir, Options::default(), o);
        e.with_screen::<LobbyScreen>(|l, _| {
            l.room_failure = Some(("why".into(), "old text".into()));
            Transition::None
        });
        let mut kept = true;
        e.with_screen::<LobbyScreen>(|l, ctx| {
            l.act(LobbyAction::Leave, ctx);
            kept = l.room_failure.is_some();
            Transition::None
        });
        assert!(!kept, "a later room starts with no stale failure text");
    }
}

#[cfg(test)]
mod migration_tests {
    use super::*;
    use crate::online::session::BEHIND;
    use migration::{view, View};

    /// The lobby draws the room's migration state through its held-back
    /// wait: a wait for the backup 400 ms long shows no card, one that
    /// lasts 1.2 s shows it. Protect stays a question of the real state.
    #[test]
    fn the_lobby_shows_the_wait_for_the_backup_only_once_it_lasts() {
        let card = |s: &MigrationState| matches!(view(s, true), View::Card { .. });
        let armed = MigrationState::Armed { unprotected: vec![] };
        let behind = MigrationState::Paused { reason: BEHIND.into() };
        let mut m = OnlineMatch::demo_host("Alex", 0, &[("Sam", 1)], 0);
        m.set_migration_state(armed.clone());
        let mut l = LobbyScreen::with(m);
        assert_eq!(l.migration_at(9_000, true), (armed.clone(), false));

        l.m.as_mut().unwrap().set_migration_state(behind.clone());
        for now in [10_000, 10_400] {
            let (shown, can_protect) = l.migration_at(now, true);
            assert!(!card(&shown), "{now}: {shown:?}");
            assert!(!can_protect);
        }
        let (shown, _) = l.migration_at(11_200, true);
        assert_eq!(shown, behind);
        assert!(card(&shown), "1.2 s: the card");
    }
}
