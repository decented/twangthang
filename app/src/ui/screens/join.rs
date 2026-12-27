//! Join with a code. Also joins a Keep by
//! invite (`twangthang://keep/...` or a saved Keep in My Keeps): no code, the
//! same stages, and the Keep is saved to My Keeps once the player is seated.
//!
//! Six big code slots (3 + 3) over a keypad of the 24 code letters (and a
//! Paste button that takes a bare code, the whole line the lobby's Copy button
//! makes, or just its link), then
//! the join stages ("Finding host…" → "Connecting…" → "Joined!"), then
//! "Join <name>'s game?" with the host persona's verified key prefix, then
//! the lobby. The host's name carries the verified tick (and its tier) only
//! when the host is one of the viewer's own contacts, and is then my label for
//! it; any other host is the name it typed, plain. Failures get friendly copy and "Try Nearby Games on the same
//! Wi-Fi". Also entered from an invite (link or gift-wrapped), a LAN room or
//! a Bluetooth game, which skip the keypad. Those last two are nearby play:
//! nobody has to be signed in, and a host who isn't is asked about as "Not
//! signed in". Every other join is online and stops at a host whose sign-in
//! does not check out. A Bluetooth host's advert has no
//! name and its welcome carries no persona attestation and names the room only by its
//! radio id (`bluetooth_room_name`): the confirm step reads "Bluetooth
//! game · colour · room 1A2B — Join?", and the host's verified persona
//! appears in the lobby once the host accepts (through the presence path).

use super::lobby::LobbyScreen;
use super::nearby::NearbyScreen;
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::online::persona::{unix_now, verify_peer, PeerStatus, HOST_UNVERIFIED_TEXT, NEARBY_REFUSED_TEXT, REFUSED_TEXT};
use crate::keeps::{self, KeepInvite};
use crate::online::invite_link::InviteLink;
use crate::online::session::{CommandKey, CommandKind, OnlineMatch};
use crate::platform::ble::BleSeen;
use crate::platform::Rect;
use crate::render::color::Rgba;
use crate::render::Canvas;
use crate::ui::widgets::{self, rect_cs, ButtonStyle};
use crate::ui::theme;
use crate::ui::who::{self, SeatContact};
use decented_net::room::{display_code, normalize_code, rejected_hint, typed_char, TypedChar, CODE_LEN};

/// The keypad's rows: QWERTY, keeping only the code letters (no I or O).
const QWERTY_ROWS: [&str; 3] = ["QWERTYUP", "ASDFGHJKL", "ZXCVBNM"];
use decented_net::LanRoom;
use decented_signet::Invite;
use egui::{Align2, Color32, Pos2, Stroke, StrokeKind};
use twang_core::Vec2;
use twang_session::net::QuicClient;
use twang_session::proto::RejectReason;
use twang_session::transport::HostIdentity;
use twang_session::ClientPhase;

/// How the join was started (for Retry).
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Code(String),
    /// A Keep, by the two halves of its invite link (the secret is never printed).
    Keep(KeepInvite),
    Lan(LanRoom),
    Addr(std::net::SocketAddr, String),
    /// A game heard over Bluetooth.
    Ble(BleSeen),
}

impl Target {
    /// This phone dials the game straight over Bluetooth or the local network:
    /// nearby play, which needs no sign-in from either side. Never true for a
    /// room code, an invite or a Keep, even when that room turns out to be on
    /// this Wi-Fi: those are online joins and keep every online check.
    pub fn is_nearby(&self) -> bool {
        match self {
            Target::Ble(_) => true,
            Target::Lan(r) => decented_net::nat::candidates::is_lan_ip(r.addr.ip()),
            Target::Addr(a, _) => decented_net::nat::candidates::is_lan_ip(a.ip()),
            Target::Code(_) | Target::Keep(_) => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum JoinStage {
    Entry,
    Connecting { step: usize, text: String },
    /// `verified`: the host's attestation checks out. It always does on an
    /// online join (otherwise the join fails closed); on a nearby one the host
    /// may not be signed in, and is then only the name it typed. `contact`: the host is one of my
    /// contacts; the only thing that earns the tick.
    Confirm { host: HostIdentity, key_prefix: String, verified: bool, contact: Option<SeatContact> },
    /// "Bluetooth game · colour · room 1A2B — Join?": no host name is known yet.
    ConfirmBluetooth { colour: u8, room: String },
    Failed { reason: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinAction {
    Key(char),
    Backspace,
    /// Take the code from the clipboard (a bare code, the copied line or the link).
    Paste,
    Submit,
    /// "Join <name>'s game?" → Join.
    Confirm,
    /// … → Not now.
    Decline,
    Retry,
    Nearby,
    Back,
}

pub struct JoinScreen {
    pub code: String,
    pub stage: JoinStage,
    target: Option<Target>,
    /// Who invited us (shown while connecting).
    via: Option<String>,
    m: Option<OnlineMatch>,
    t: f32,
    stage_t: f32,
    shake: f32,
    /// A line under the slots (a rejected letter, a paste result) and how
    /// long it stays.
    hint: Option<(String, f32)>,
    /// The hint is good news ("Pasted ABC DEF. Tap Join."), not a complaint.
    hint_good: bool,
    /// Whether the VPN check (can local sockets bypass it?) has been made.
    lan_checked: bool,
    /// The host's name as its welcome proved it, once the confirm step is
    /// reached (a Keep is saved under it).
    host_name: Option<String>,
    /// A Keep join: the name to show while joining (the saved name, else the Keep ID).
    keep_label: Option<String>,
    /// A Keep join started from My Keeps: Back and Not now return there.
    back_to_keeps: bool,
}

/// What Paste says when the clipboard holds no room code.
pub const NO_CODE_ON_CLIPBOARD: &str = "No room code on the clipboard.";

/// How long a hint under the code slots stays.
const HINT_SECS: f32 = 2.6;

impl Default for JoinScreen {
    fn default() -> Self {
        Self::new()
    }
}

/// Strip the transport's " [Stage]" suffix from a failure text.
fn friendly_failure(why: &str) -> String {
    let base = why.split(" [").next().unwrap_or(why).trim().to_string();
    if base.is_empty() {
        "Couldn't join that game.".into()
    } else {
        base
    }
}

/// What a failed join says. Only a join over the network (a room code, the
/// LAN, an address) can fail for want of network access (`denied`, asked
/// only then); a Bluetooth join never opens a socket, and a player who turned
/// the Network permission off on purpose must not be pointed at it. A Keep
/// that cannot be found, never answers or turns the joiner away is worded for
/// a Keep ([`keeps::invite_failure_text`]), never as a missing room code.
fn failure_text(target: Option<&Target>, why: &str, denied: impl FnOnce() -> bool) -> String {
    let text = friendly_failure(why);
    match target {
        Some(Target::Ble(_)) => text,
        Some(Target::Keep(_)) => keeps::invite_failure_text(&crate::online::friendly_error_with(&text, denied)),
        _ => crate::online::friendly_error_with(&text, denied),
    }
}

/// What a joiner that lost its link before it got a seat is told, for the
/// target it dialled: a Keep that closes on a joiner looks like one that
/// is not there.
fn disconnected_for(target: Option<&Target>, why: &str) -> Option<String> {
    let text = disconnected_text(why)?;
    Some(match target {
        Some(Target::Keep(_)) => keeps::invite_failure_text(&text),
        _ => text,
    })
}

/// What a joiner that was dropped before it got a seat is told (`None`: it
/// left by itself). The host drops a joiner that ran out of time to confirm,
/// or that it never let in over Bluetooth, with the confirm-timeout close.
pub const TOOK_TOO_LONG: &str = "Took too long \u{2014} try joining again.";

fn disconnected_text(why: &str) -> Option<String> {
    Some(if why.contains("ConfirmTimeout") {
        TOOK_TOO_LONG.to_string()
    } else if why.contains("Kicked") {
        "The host didn't let you in.".to_string()
    } else if why == "left" {
        return None;
    } else {
        "Lost the connection to the host.".to_string()
    })
}

fn rejected(target: Option<&Target>, r: &RejectReason) -> String {
    match r {
        RejectReason::Full => "Room full. Ask the host to make space, or start your own game.".into(),
        RejectReason::InProgress => "That game has already started. Wait for the next round.".into(),
        RejectReason::Version => "This room is on a different version of the game. Update Twang Thang, and ask the others to update too.".into(),
        RejectReason::Unverified if target.is_some_and(Target::is_nearby) => NEARBY_REFUSED_TEXT.into(),
        RejectReason::Unverified => REFUSED_TEXT.into(),
    }
}

/// The chip under a nearby host's name that no sign-in vouches for.
pub const NOT_SIGNED_IN: &str = "Not signed in";

/// The line under "Join <name>'s game?". `presented`: the host sent a sign-in
/// (which did not check out, unless `verified`).
pub fn confirm_note(verified: bool, presented: bool) -> &'static str {
    match (verified, presented) {
        (true, _) => "Signed in with My Signet. If you know their key, check it matches.",
        (false, false) => "They typed this name themselves. Join if you know whose phone it is.",
        (false, true) => "Their My Signet sign-in couldn't be checked. Join only if you know whose phone it is.",
    }
}

impl JoinScreen {
    /// The line under the code slots, if one is showing (tests).
    pub fn hint(&self) -> Option<&str> {
        self.hint.as_ref().map(|(h, _)| h.as_str())
    }

    pub fn new() -> JoinScreen {
        JoinScreen { code: String::new(), stage: JoinStage::Entry, target: None, via: None, m: None, t: 0.0, stage_t: 0.0, shake: 0.0, hint: None, hint_good: false, lan_checked: false, host_name: None, keep_label: None, back_to_keeps: false }
    }

    /// Join from an invite link (code + token).
    pub fn from_link(ctx: &mut Ctx, link: &InviteLink) -> Transition {
        let mut s = JoinScreen::new();
        s.code = link.code.clone();
        s.begin(ctx, Target::Code(link.code.clone()));
        Transition::To(Box::new(s))
    }

    /// Join a Keep by invite (a `twangthang://keep/` link, Paste invite or a
    /// saved Keep in My Keeps).
    /// `from_list`: it was started from My Keeps, which Back returns to.
    pub fn from_keep(ctx: &mut Ctx, invite: &KeepInvite, from_list: bool) -> Transition {
        let mut s = JoinScreen::new();
        let host_hex = twang_session::invite::hex_encode(&invite.host_key);
        s.keep_label = Some(keeps::load(ctx.data_dir).into_iter().find(|k| k.host_key == host_hex).map_or_else(|| invite.label(), |k| k.name));
        s.back_to_keeps = from_list;
        s.begin(ctx, Target::Keep(*invite));
        Transition::To(Box::new(s))
    }

    /// This join is a saved Keep opened from My Keeps (not a typed code or an invite link).
    fn rejoining_saved_keep(&self) -> bool {
        self.back_to_keeps && matches!(self.target, Some(Target::Keep(_)))
    }

    /// Leave a Keep join: to My Keeps if that is where it started, else Home.
    fn leave_keep(&self) -> Transition {
        if self.back_to_keeps {
            Transition::To(Box::new(super::keeps::KeepsScreen::new()))
        } else {
            Transition::To(Box::new(super::home::HomeScreen::new()))
        }
    }

    /// Join from a gift-wrapped invite.
    pub fn from_invite(ctx: &mut Ctx, inv: &Invite) -> Transition {
        let mut s = JoinScreen::new();
        s.code = inv.payload.code.clone();
        s.via = Some(inv.display_sender());
        s.begin(ctx, Target::Code(inv.payload.code.clone()));
        Transition::To(Box::new(s))
    }

    /// Join a room heard on the LAN.
    pub fn lan(ctx: &mut Ctx, room: &LanRoom) -> JoinScreen {
        let mut s = JoinScreen::new();
        s.code = room.code.clone();
        s.via = Some(room.name.clone());
        s.begin(ctx, Target::Lan(room.clone()));
        s
    }

    /// Join a game heard over Bluetooth. Nothing is dialed yet: the player
    /// first says yes to the room ([`JoinStage::ConfirmBluetooth`]), so
    /// nothing reaches the host before the tap.
    pub fn bluetooth(ctx: &mut Ctx, seen: &BleSeen) -> JoinScreen {
        let mut s = JoinScreen::new();
        s.via = Some("Bluetooth".into());
        s.target = Some(Target::Ble(seen.clone()));
        s.stage = JoinStage::ConfirmBluetooth { colour: seen.advert.colour % 8, room: seen.advert.room_label() };
        ctx.audio.play(Sfx::Beat { go: false });
        s
    }

    /// Show the Bluetooth confirm step without a radio (screenshots).
    pub fn demo_confirm_bluetooth(colour: u8, room: &str) -> JoinScreen {
        let mut s = JoinScreen::new();
        s.via = Some("Bluetooth".into());
        s.stage = JoinStage::ConfirmBluetooth { colour, room: room.into() };
        s
    }

    /// Join a host at a known address (tests, tools).
    pub fn addr(ctx: &mut Ctx, addr: std::net::SocketAddr, token: &str) -> JoinScreen {
        let mut s = JoinScreen::new();
        s.begin(ctx, Target::Addr(addr, token.to_string()));
        s
    }

    /// Treat this join as one begun by `code` (which may well find its host on the same Wi-Fi).
    #[cfg(test)]
    pub fn pretend_by_code(&mut self, code: &str) {
        self.target = Some(Target::Code(code.into()));
    }

    /// Show the confirm step without a network (screenshots).
    pub fn demo_confirm(host_name: &str, key_prefix: &str) -> JoinScreen {
        Self::demo_confirm_as(host_name, key_prefix, None)
    }

    /// The confirm step for a nearby host who is not signed in (layout tests, screenshots).
    pub fn demo_confirm_guest(host_name: &str) -> JoinScreen {
        let mut s = Self::demo_confirm_as(host_name, "", None);
        if let JoinStage::Confirm { verified, .. } = &mut s.stage {
            *verified = false;
        }
        s
    }

    /// As [`JoinScreen::demo_confirm`], with the host a contact of mine or not.
    pub fn demo_confirm_as(host_name: &str, key_prefix: &str, contact: Option<SeatContact>) -> JoinScreen {
        let mut s = JoinScreen::new();
        s.code = "KWT QPM".replace(' ', "");
        s.stage = JoinStage::Confirm {
            host: HostIdentity { name: host_name.into(), pubkey: String::new(), npub: String::new(), attestation: None, inbox_relays: Vec::new() },
            key_prefix: key_prefix.into(),
            verified: true,
            contact,
        };
        s
    }

    pub fn session(&self) -> Option<&OnlineMatch> {
        self.m.as_ref()
    }

    fn begin(&mut self, ctx: &mut Ctx, target: Target) {
        if let Some(mut old) = self.m.take() {
            old.leave();
        }
        self.host_name = None;
        // The name a Keep join shows: the one `from_keep` found, else the Keep ID.
        self.keep_label = match &target {
            Target::Keep(k) => self.keep_label.take().or_else(|| Some(k.label())),
            _ => None,
        };
        let client: QuicClient = match &target {
            Target::Code(c) => QuicClient::new(ctx.online.join_code(c)),
            Target::Keep(k) => {
                log::info!("[join] joining {}", keeps::describe(k));
                ctx.online.join_invite(k.host_key, &k.secret)
            }
            Target::Lan(r) => QuicClient::new(ctx.online.join_lan(r)),
            Target::Addr(a, t) => QuicClient::new(ctx.online.join_addr(*a, t)),
            Target::Ble(seen) => match ctx.online.join_ble(seen) {
                Ok(h) => QuicClient::new(h),
                Err(e) => {
                    log::warn!("[join] Bluetooth connect: {e}");
                    self.target = Some(target);
                    self.fail("Couldn't reach that Bluetooth game. Stay close to the host and try again.".into());
                    return;
                }
            },
        };
        let first = match target {
            Target::Code(_) => (0, "Finding host…"),
            Target::Keep(_) => (0, "Finding the Keep…"),
            _ => (1, "Connecting…"),
        };
        // Nearby, a player who is not signed in is a guest: the name set on this
        // phone, no attestation and no relays. Online it is always the persona.
        let nearby = target.is_nearby();
        let name = if nearby { ctx.online.nearby_name(&ctx.profile.name) } else { ctx.online.play_name(&ctx.profile.name) };
        // Host migration: the device can be asked to arm when it joined over
        // the LAN. A Nearby join knows the room code and the LAN address and
        // token the armed switch re-dials; an address join knows the address
        // and token and takes the code from the host's offer. (A typed code
        // has no re-dial address; a Bluetooth join cannot arm.)
        let (code, rejoin) = match &target {
            Target::Code(c) => (Some(c.as_str()), None),
            // A Keep has no room code to re-dial and does not migrate.
            Target::Keep(_) => (None, None),
            Target::Lan(r) => (Some(r.code.as_str()), Some((r.addr, r.token.clone()))),
            Target::Addr(a, t) => (None, Some((*a, t.clone()))),
            Target::Ble(_) => (None, None),
        };
        let arming = if nearby && ctx.online.plays_as_guest() { ctx.online.arming_setup_nearby() } else { ctx.online.arming_setup() };
        let mut m = OnlineMatch::join_quic(client, &name, ctx.profile.style, ctx.online.runtime_keys(), arming, code, rejoin);
        // Dialed over Bluetooth: the welcome is signed with the door's one-time
        // key, and the host's own key comes bound to it after Accept.
        if matches!(target, Target::Ble(_)) {
            m.client_command(|client| client.expect_host_binding());
        }
        // My default handicap goes to the host as soon as I am seated.
        let handicap = ctx.profile.handicap;
        m.client_command_as(CommandKind::Latest(CommandKey::Handicap), move |client| {
            client.set_handicap(handicap)
        });
        // My thumb offset runs on my field when the match starts (this phone only).
        let grip = ctx.profile.grip();
        m.client_command_as(CommandKind::Latest(CommandKey::Grip), move |client| {
            client.set_grip(grip)
        });
        // My presence signature covers my name and the relays my link sent.
        let (attestation, relays) = if nearby { ctx.online.nearby_proof() } else { (ctx.online.attestation_json(), ctx.online.inbox_relays()) };
        m.client_command(move |client| client.set_own_inbox_relays(attestation.as_deref(), &relays));
        m.set_played_with(ctx.online.played_with());
        // A Keep that lets this player in may send a pass: it goes to My Keeps.
        m.set_keeps_dir(ctx.data_dir.clone());
        self.m = Some(m);
        self.target = Some(target);
        self.set_stage(JoinStage::Connecting { step: first.0, text: first.1.into() });
    }

    fn set_stage(&mut self, s: JoinStage) {
        if s != self.stage {
            self.stage = s;
            self.stage_t = 0.0;
        }
    }

    fn fail(&mut self, reason: String) {
        if let Some(mut m) = self.m.take() {
            m.leave();
        }
        self.set_stage(JoinStage::Failed { reason });
    }

    pub fn act(&mut self, a: JoinAction, ctx: &mut Ctx) -> Transition {
        match a {
            JoinAction::Key(c) => {
                if self.stage != JoinStage::Entry {
                    return Transition::None;
                }
                match typed_char(c) {
                    // Case-insensitive; the six slots are full: nothing to add.
                    TypedChar::Letter(l) if self.code.chars().count() < CODE_LEN => {
                        self.code.push(l);
                        self.hint = None;
                    }
                    TypedChar::Letter(_) | TypedChar::Ignored => {}
                    // Told as it is typed, not "wrong code" at the end.
                    TypedChar::Rejected => {
                        self.hint = Some((rejected_hint(c), HINT_SECS));
                        self.hint_good = false;
                        self.shake = 0.4;
                    }
                }
                Transition::None
            }
            JoinAction::Paste => {
                if self.stage == JoinStage::Entry {
                    let text = ctx.online.platform.read_clipboard();
                    // A Keep link pasted here joins that Keep.
                    match text.as_deref().and_then(keeps::invite_in_text) {
                        Some(keeps::KeepLink::Invite(k)) => {
                            self.begin(ctx, Target::Keep(k));
                            return Transition::None;
                        }
                        Some(keeps::KeepLink::Bad) => {
                            self.hint = Some((keeps::NOT_AN_INVITE.into(), HINT_SECS));
                            self.hint_good = false;
                            self.shake = 0.4;
                            return Transition::None;
                        }
                        None => {}
                    }
                    match text.as_deref().and_then(crate::online::invite_link::extract_code) {
                        Some(code) => {
                            self.hint = Some((format!("Pasted {}. Tap Join.", display_code(&code)), HINT_SECS));
                            self.hint_good = true;
                            self.code = code;
                        }
                        None => {
                            self.hint = Some((NO_CODE_ON_CLIPBOARD.into(), HINT_SECS));
                            self.hint_good = false;
                            self.shake = 0.4;
                        }
                    }
                }
                Transition::None
            }
            JoinAction::Backspace => {
                if self.stage == JoinStage::Entry {
                    self.code.pop();
                }
                Transition::None
            }
            JoinAction::Submit => {
                match normalize_code(&self.code) {
                    Some(code) if self.stage == JoinStage::Entry => self.begin(ctx, Target::Code(code)),
                    _ => self.shake = 0.4,
                }
                Transition::None
            }
            JoinAction::Confirm => {
                // Bluetooth: the player said yes to the room; only now is it dialed.
                if self.m.is_none() && matches!(self.stage, JoinStage::ConfirmBluetooth { .. }) {
                    if let Some(target @ Target::Ble(_)) = self.target.clone() {
                        self.begin(ctx, target);
                    }
                    return Transition::None;
                }
                if let Some(m) = self.m.as_mut() {
                    m.client_command(|client| client.confirm_host());
                    self.set_stage(JoinStage::Connecting { step: 2, text: "Joined!".into() });
                }
                Transition::None
            }
            JoinAction::Decline => {
                if let Some(mut m) = self.m.take() {
                    m.leave();
                }
                // Back to the list it came from. Never the code keypad: that is an
                // online join, and this player may not be signed in.
                if self.target.as_ref().is_some_and(|t| !matches!(t, Target::Code(_) | Target::Keep(_))) {
                    return Transition::To(Box::new(NearbyScreen::new()));
                }
                if matches!(self.target, Some(Target::Keep(_))) {
                    return self.leave_keep();
                }
                self.target = None;
                self.set_stage(JoinStage::Entry);
                Transition::None
            }
            JoinAction::Retry => {
                match self.target.clone() {
                    Some(t) => self.begin(ctx, t),
                    None => self.set_stage(JoinStage::Entry),
                }
                Transition::None
            }
            JoinAction::Nearby => {
                if let Some(mut m) = self.m.take() {
                    m.leave();
                }
                Transition::To(Box::new(NearbyScreen::new()))
            }
            JoinAction::Back => {
                if let Some(mut m) = self.m.take() {
                    m.leave();
                }
                if matches!(self.target, Some(Target::Ble(_))) {
                    return Transition::To(Box::new(NearbyScreen::new()));
                }
                if matches!(self.target, Some(Target::Keep(_))) {
                    return self.leave_keep();
                }
                match self.stage {
                    JoinStage::Failed { .. } | JoinStage::Connecting { .. } | JoinStage::Confirm { .. } if self.code.chars().count() == CODE_LEN && matches!(self.target, Some(Target::Code(_))) && self.via.is_none() => {
                        self.target = None;
                        self.set_stage(JoinStage::Entry);
                        Transition::None
                    }
                    _ => Transition::To(Box::new(super::home::HomeScreen::new())),
                }
            }
        }
    }

    /// Follow the session's phase.
    fn track(&mut self, ctx: &mut Ctx) -> Transition {
        let Some(m) = self.m.as_mut() else { return Transition::None };
        let _ = m.advance(ctx.dt);
        ctx.online.dev.net = crate::online::NetStats { role: "joiner", rtt_ms: m.me().rtt_ms(), ..Default::default() };
        let phase = m.me().phase().clone();
        match phase {
            ClientPhase::Connecting(text) => {
                let step = match text.as_str() {
                    "Getting ready…" | "Finding host…" => 0,
                    "Joined!" => 2,
                    _ => 1,
                };
                let step = if matches!(self.target, Some(Target::Code(_) | Target::Keep(_))) { step } else { step.max(1) };
                let text = if step == 1 { "Connecting…".to_string() } else { text };
                self.set_stage(JoinStage::Connecting { step, text });
            }
            ClientPhase::ConfirmHost(_) if matches!(self.target, Some(Target::Ble(_))) => {
                // Bluetooth: the player already said yes to this room before it
                // was dialed. Nothing about the host is known or needed yet: the
                // advert named no one, and the welcome is signed with a one-time
                // door key and names only the room. The host's key and verified
                // persona come once it accepts.
                if let Some(m) = self.m.as_mut() {
                    m.client_command(|client| client.confirm_host());
                }
                self.set_stage(JoinStage::Connecting { step: 2, text: "Joined!".into() });
            }
            ClientPhase::ConfirmHost(host) => {
                // The host's attestation, checked here against the key that
                // signed its welcome. No valid persona: an online join stops here
                // (fail closed). A nearby one, which this phone dialled itself over
                // the local network, goes on to the question with no name vouched for.
                let status = match nostr::PublicKey::from_hex(&host.pubkey) {
                    Ok(pk) => verify_peer(host.attestation.as_deref().map(str::as_bytes), &pk, unix_now()),
                    Err(_) => PeerStatus::Unverified("bad host key".into()),
                };
                let persona = match status {
                    PeerStatus::Verified(info) => info,
                    PeerStatus::Unverified(why) if self.target.as_ref().is_some_and(Target::is_nearby) => {
                        log::info!("[join] nearby host without a valid persona: {why}");
                        self.host_name = Some(host.name.clone());
                        if !matches!(self.stage, JoinStage::Confirm { .. }) {
                            ctx.audio.play(Sfx::Beat { go: false });
                        }
                        self.set_stage(JoinStage::Confirm { host, key_prefix: String::new(), verified: false, contact: None });
                        return Transition::None;
                    }
                    PeerStatus::Unverified(why) => {
                        log::info!("[join] host persona rejected: {why}");
                        self.fail(HOST_UNVERIFIED_TEXT.into());
                        return Transition::None;
                    }
                };
                let (key_prefix, verified) = (crate::online::persona::npub_prefix(&persona.persona), true);
                self.host_name = Some(host.name.clone());
                // A Keep rejoined from My Keeps: the saved pass pinned the Keep's key when
                // it dialled and the persona above checked out, so there is nothing for the
                // player to confirm. Every other join still asks.
                if self.rejoining_saved_keep() {
                    if let Some(m) = self.m.as_mut() {
                        m.client_command(|client| client.confirm_host());
                    }
                    self.set_stage(JoinStage::Connecting { step: 2, text: "Joined!".into() });
                    return Transition::None;
                }
                // A contact only by the key the host proved, never by the name it typed.
                let contact = who::shown_persona(&host.name, &persona.persona, &ctx.online.contacts()).contact;
                if !matches!(self.stage, JoinStage::Confirm { .. }) {
                    ctx.audio.play(Sfx::Beat { go: false });
                }
                self.set_stage(JoinStage::Confirm { host, key_prefix, verified, contact });
            }
            ClientPhase::Lobby => {
                let m = self.m.take().expect("session");
                // A Keep got us in: remember it for My Keeps.
                if let Some(Target::Keep(k)) = &self.target {
                    let name = m.me().host_identity().map(|h| h.name.clone()).or_else(|| self.host_name.clone());
                    match keeps::record_join(ctx.data_dir, &k.host_key, &k.secret, name.as_deref(), keeps::unix_now()) {
                        Ok(true) => log::info!("[join] saved {} in My Keeps", keeps::describe(k)),
                        Ok(false) => {}
                        Err(e) => log::warn!("[join] could not save the Keep: {e}"),
                    }
                }
                ctx.audio.play(Sfx::Beat { go: true });
                return Transition::To(Box::new(LobbyScreen::joined(m)));
            }
            ClientPhase::Failed(why) => self.fail(failure_text(self.target.as_ref(), &why, crate::platform::no_network_access)),
            ClientPhase::Rejected(r) => self.fail(rejected(self.target.as_ref(), &r)),
            ClientPhase::HostLeft => {
                // A Keep that closes on a joiner before a seat looks like one that is not there.
                let text = "The host closed the game.";
                let text = if matches!(self.target, Some(Target::Keep(_))) { keeps::invite_failure_text(text) } else { text.to_string() };
                self.fail(text);
            }
            ClientPhase::Disconnected(why) => {
                let Some(text) = disconnected_for(self.target.as_ref(), &why) else { return Transition::None };
                self.fail(text);
            }
            ClientPhase::Countdown | ClientPhase::Playing | ClientPhase::Over | ClientPhase::Results => {}
        }
        Transition::None
    }
}

struct Layout {
    title_y: f32,
    slots: [Rect; 6],
    submit: Rect,
    /// The 24 letter keys, then (last) the backspace key (`None`).
    keys: Vec<(Option<char>, Rect)>,
    /// Paste: the bottom row, left of backspace.
    paste: Rect,
    center: Vec2,
    primary: Rect,
    secondary: Rect,
    tertiary: Rect,
}

impl JoinScreen {
    fn layout(&self, ctx: &Ctx) -> Layout {
        let vp = &ctx.viewport;
        let w = vp.screen.x;
        let h = vp.screen.y;
        let top = vp.insets.top;
        let title_y = top + 84.0;
        let (sh, gap, mid) = (66.0, 8.0, 26.0);
        // Six slots in a row, 16 pt from each edge at the least: narrower slots on a narrow phone.
        let sw = ((w - 32.0 - 4.0 * gap - mid) / 6.0).min(50.0);
        let row_w = 6.0 * sw + 4.0 * gap + mid;
        let sy = top + 186.0;
        let slots = std::array::from_fn(|i| {
            let x = w * 0.5 - row_w * 0.5 + i as f32 * (sw + gap) + if i >= 3 { mid - gap } else { 0.0 } + sw * 0.5;
            rect_cs(Vec2::new(x, sy), Vec2::new(sw, sh))
        });
        let bw = (w - 56.0).min(360.0);
        let submit = rect_cs(Vec2::new(w * 0.5, sy + 92.0), Vec2::new(bw, 58.0));
        // The 24 code letters as QWERTY (no I or O), rows of 8, 9 and 7 keys
        // centred on a nine-column grid like a phone keyboard; the fourth row
        // is Paste (six columns wide) and backspace (the other three).
        let cols = 9usize;
        let kgap = 6.0;
        let kw = ((w - 24.0 - kgap * (cols as f32 - 1.0)) / cols as f32).min(54.0);
        let kh = 54.0;
        let grid_w = kw * cols as f32 + kgap * (cols as f32 - 1.0);
        let rows = 4usize;
        let ky0 = h - 28.0 - rows as f32 * (kh + kgap);
        let gx = w * 0.5 - grid_w * 0.5;
        let mut keys = Vec::new();
        for (r, row) in QWERTY_ROWS.iter().enumerate() {
            let x0 = gx + (cols - row.len()) as f32 * (kw + kgap) * 0.5;
            for (c, ch) in row.chars().enumerate() {
                keys.push((Some(ch), Rect::from_min_size(Vec2::new(x0 + c as f32 * (kw + kgap), ky0 + r as f32 * (kh + kgap)), Vec2::new(kw, kh))));
            }
        }
        let ry = ky0 + 3.0 * (kh + kgap);
        let span = |n: f32| n * kw + (n - 1.0) * kgap;
        let paste = Rect::from_min_size(Vec2::new(gx, ry), Vec2::new(span(6.0), kh));
        keys.push((None, Rect::from_min_size(Vec2::new(gx + span(6.0) + kgap, ry), Vec2::new(span(3.0), kh))));
        let primary = rect_cs(Vec2::new(w * 0.5, h - 200.0), Vec2::new(bw, 60.0));
        let mut center = Vec2::new(w * 0.5, top + 300.0);
        if matches!(self.stage, JoinStage::Confirm { .. } | JoinStage::ConfirmBluetooth { .. }) {
            // The question, its chip and its note (two lines each on a narrow phone) end above Join.
            center.y = center.y.min((primary.min.y - 204.0).max(title_y + 84.0));
        }
        let secondary = rect_cs(Vec2::new(w * 0.5, h - 132.0), Vec2::new(bw, 52.0));
        let tertiary = rect_cs(Vec2::new(w * 0.5, h - 72.0), Vec2::new(bw, 46.0));
        Layout { title_y, slots, submit, keys, paste, center, primary, secondary, tertiary }
    }
}

impl Screen for JoinScreen {
    fn back(&mut self, ctx: &mut Ctx) -> Transition {
        self.act(JoinAction::Back, ctx)
    }

    fn release(&mut self, _ctx: &mut Ctx) {
        if let Some(mut m) = self.m.take() {
            m.leave();
        }
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::Join
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        self.t += ctx.dt;
        self.stage_t += ctx.dt;
        self.shake = (self.shake - ctx.dt).max(0.0);
        if !self.lan_checked {
            // Learn now whether a VPN lockdown blocks local connections, so the
            // screen can say so before anything fails.
            self.lan_checked = true;
            ctx.online.check_lan();
        }
        if let Some((_, left)) = self.hint.as_mut() {
            *left -= ctx.dt;
            if *left <= 0.0 {
                self.hint = None;
            }
        }
        ctx.thumbs.take_taps();
        self.track(ctx)
    }

    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let l = self.layout(ctx);
        let accent = Rgba::hex(0x22d3ee);
        match &self.stage {
            JoinStage::Entry => {
                let filled = self.code.chars().count();
                for (i, r) in l.slots.iter().enumerate() {
                    let active = i == filled;
                    let k = if i < filled { 0.45 } else if active { 0.3 + 0.2 * (self.t * 5.0).sin().abs() } else { 0.08 };
                    canvas.soft_rect(r.center(), r.size() * 0.5, 12.0, 14.0, accent.intensity(k * 0.35), 1.0);
                }
                if filled == CODE_LEN {
                    widgets::button_glow(canvas, l.submit, accent, 1.0);
                }
            }
            JoinStage::Connecting { step, .. } => {
                // Three nodes joined by a beam that fills as stages pass.
                let c = l.center;
                let xs = [c.x - 120.0, c.x, c.x + 120.0];
                for i in 0..3 {
                    let p = Vec2::new(xs[i], c.y);
                    let done = i < *step || (i == *step && i == 2);
                    let live = i == *step;
                    let col = if done { Rgba::hex(0xa3e635) } else { accent };
                    let pulse = if live { 1.0 + 0.25 * (self.t * 4.0).sin() } else { 1.0 };
                    canvas.glow(p, 34.0 * pulse, col.intensity(if done || live { 0.6 } else { 0.12 }));
                    canvas.ring(p, 13.0, 2.2, col.whiten(0.3).intensity(if done || live { 1.8 } else { 0.4 }), 1.0);
                    if i < 2 {
                        let a = p + Vec2::new(16.0, 0.0);
                        let b = Vec2::new(xs[i + 1] - 16.0, c.y);
                        canvas.capsule(a, b, 1.0, Rgba::hex(0x2a305c).intensity(1.0), 0.0);
                        let fill = if i < *step { 1.0 } else if i == *step { ((self.t * 0.8).fract()).min(1.0) } else { 0.0 };
                        if fill > 0.0 {
                            let e = a + (b - a) * fill;
                            canvas.glow_line(a, e, 6.0, col.intensity(0.3));
                            canvas.capsule(a, e, 1.4, col.whiten(0.4).intensity(2.2), 1.0);
                        }
                    }
                }
            }
            JoinStage::Confirm { .. } => {
                let c = l.center - Vec2::new(0.0, 30.0);
                canvas.glow(c, 120.0, Rgba::hex(0x7c3aed).intensity(0.18));
                canvas.glow(c, 50.0, accent.intensity(0.5));
                canvas.circle_add(c, 26.0, accent.whiten(0.3).intensity(1.5));
                widgets::button_glow(canvas, l.primary, accent, 1.0);
            }
            JoinStage::ConfirmBluetooth { .. } => {
                let c = l.center - Vec2::new(0.0, 30.0);
                canvas.glow(c, 120.0, Rgba::hex(0x7c3aed).intensity(0.18));
                canvas.glow(c, 50.0, accent.intensity(0.5));
                canvas.circle_add(c, 26.0, accent.whiten(0.3).intensity(1.5));
                widgets::button_glow(canvas, l.primary, accent, 1.0);
            }
            JoinStage::Failed { .. } => {
                let c = l.center - Vec2::new(0.0, 30.0);
                let d = Rgba::hex(0xff4d5e);
                canvas.glow(c, 100.0, d.intensity(0.16));
                canvas.ring(c, 28.0, 2.4, d.whiten(0.3).intensity(1.8), 1.0);
                widgets::button_glow(canvas, l.primary, accent, 0.8);
            }
        }
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let l = self.layout(ctx);
        let vp = ctx.viewport;
        let w = vp.screen.x;
        let p = egui.layer_painter(egui::LayerId::background());
        let mut act: Option<JoinAction> = None;
        // Desktop keyboard: type the code.
        if self.stage == JoinStage::Entry {
            let events = egui.input(|i| i.events.clone());
            for ev in events {
                let a = match ev {
                    egui::Event::Text(t) => {
                        for c in t.chars() {
                            let _ = self.act(JoinAction::Key(c), ctx);
                        }
                        None
                    }
                    egui::Event::Key { key: egui::Key::Backspace, pressed: true, .. } => Some(JoinAction::Backspace),
                    egui::Event::Key { key: egui::Key::Enter, pressed: true, .. } => Some(JoinAction::Submit),
                    _ => None,
                };
                if a.is_some() {
                    act = a;
                }
            }
        }
        let center_text = |p: &egui::Painter, y: f32, text: &str, font: egui::FontId, col: Color32| widgets::centered_text(p, w * 0.5, y, text, font, col, (w - 64.0).min(370.0));
        match self.stage.clone() {
            JoinStage::Entry => {
                widgets::spaced_text(&p, Pos2::new(w * 0.5, l.title_y), "JOIN GAME", theme::title(30.0), theme::TEXT, 3.0);
                if ctx.online.lan_blocked() {
                    // In place of the subtitle (the screen has no room below): two small lines.
                    widgets::centered_text(&p, w * 0.5, l.title_y + 20.0, decented_net::VPN_BLOCKS_LAN, theme::body(11.5), theme::DANGER, w - 40.0);
                } else {
                    p.text(Pos2::new(w * 0.5, l.title_y + 34.0), Align2::CENTER_CENTER, "Enter the code on the host's screen", theme::ui_medium(15.0), theme::TEXT_DIM);
                }
                let dx = if self.shake > 0.0 { (self.shake * 60.0).sin() * 8.0 * self.shake / 0.4 } else { 0.0 };
                let chars: Vec<char> = self.code.chars().collect();
                for (i, r) in l.slots.iter().enumerate() {
                    let r = r.to_egui().translate(egui::vec2(dx, 0.0));
                    let active = i == chars.len();
                    let edge = if active { theme::ACCENT } else if i < chars.len() { theme::ACCENT.gamma_multiply(0.55) } else { theme::PANEL_EDGE };
                    p.rect(r, 12.0, Color32::from_rgba_premultiplied(10, 12, 30, 235), Stroke::new(if active { 2.0_f32 } else { 1.2 }, edge), StrokeKind::Inside);
                    if let Some(c) = chars.get(i) {
                        p.text(r.center(), Align2::CENTER_CENTER, c.to_string(), theme::stat(34.0), theme::TEXT);
                    } else if active && (self.t * 2.0).fract() < 0.6 {
                        p.rect_filled(egui::Rect::from_center_size(r.center() + egui::vec2(0.0, 16.0), egui::vec2(20.0, 3.0)), 1.5, theme::ACCENT);
                    }
                }
                // A rejected letter or a paste result, else the rule; and the VPN notice when
                // local connections are blocked.
                let (line, col) = match &self.hint {
                    Some((h, _)) => (h.as_str(), if self.hint_good { theme::ACCENT } else { theme::DANGER }),
                    None => ("Six letters. Codes never use I or O.", theme::TEXT_FAINT),
                };
                center_text(&p, l.submit.max.y + 18.0, line, theme::body(12.5), col);
                widgets::screen_area(egui, "join-entry", |ui| {
                    if widgets::back_button(ui, &vp, "‹ Back") {
                        act = Some(JoinAction::Back);
                    }
                    let ready = chars.len() == CODE_LEN;
                    let sub = if ready { Some(display_code(&self.code)) } else { None };
                    if widgets::neon_button(ui, l.submit.to_egui(), "submit", "Join", sub.as_deref(), if ready { ButtonStyle::Primary(theme::ACCENT) } else { ButtonStyle::Ghost }, ready).clicked() {
                        act = Some(JoinAction::Submit);
                    }
                    if widgets::neon_button(ui, l.paste.to_egui(), "paste", "Paste", None, ButtonStyle::Secondary(theme::ACCENT), true).clicked() {
                        act = Some(JoinAction::Paste);
                    }
                    for (k, r) in &l.keys {
                        let resp = ui.interact(r.to_egui(), ui.id().with(("key", k.unwrap_or('<'))), egui::Sense::click());
                        let down = resp.is_pointer_button_down_on();
                        let rr = if down { r.to_egui().shrink(1.5) } else { r.to_egui() };
                        let hot = resp.hovered() || down;
                        let painter = ui.painter();
                        let fill = if down { Color32::from_rgba_premultiplied(30, 40, 80, 245) } else { Color32::from_rgba_premultiplied(12, 15, 36, 235) };
                        painter.rect(rr, 10.0, fill, Stroke::new(1.0_f32, if hot { theme::ACCENT.gamma_multiply(0.7) } else { theme::PANEL_EDGE }), StrokeKind::Inside);
                        match k {
                            Some(c) => {
                                painter.text(rr.center(), Align2::CENTER_CENTER, c.to_string(), theme::ui_bold(21.0), theme::TEXT);
                            }
                            None => {
                                // Backspace glyph.
                                let c = rr.center();
                                let s = Stroke::new(2.0_f32, theme::TEXT_DIM);
                                let pts = vec![c + egui::vec2(-13.0, 0.0), c + egui::vec2(-5.0, -9.0), c + egui::vec2(13.0, -9.0), c + egui::vec2(13.0, 9.0), c + egui::vec2(-5.0, 9.0), c + egui::vec2(-13.0, 0.0)];
                                painter.add(egui::Shape::line(pts, s));
                                painter.line_segment([c + egui::vec2(-1.0, -4.0), c + egui::vec2(7.0, 4.0)], s);
                                painter.line_segment([c + egui::vec2(-1.0, 4.0), c + egui::vec2(7.0, -4.0)], s);
                            }
                        }
                        if resp.clicked() {
                            act = Some(match k {
                                Some(c) => JoinAction::Key(*c),
                                None => JoinAction::Backspace,
                            });
                        }
                    }
                });
            }
            JoinStage::Connecting { step, text } => {
                let title = match (&self.keep_label, &self.via) {
                    (Some(k), _) => k.clone(),
                    (None, Some(v)) => format!("{v}'s game"),
                    (None, None) => display_code(&self.code),
                };
                widgets::spaced_text(&p, Pos2::new(w * 0.5, l.title_y), "JOINING", theme::title(30.0), theme::TEXT, 3.0);
                p.text(Pos2::new(w * 0.5, l.title_y + 36.0), Align2::CENTER_CENTER, &title, theme::stat(20.0), theme::ACCENT);
                let labels = [if self.keep_label.is_some() { "Finding Keep" } else { "Finding host" }, "Connecting", "Joined!"];
                for (i, lab) in labels.iter().enumerate() {
                    let x = l.center.x + (i as f32 - 1.0) * 120.0;
                    let col = if i <= step { theme::TEXT } else { theme::TEXT_FAINT };
                    p.text(Pos2::new(x, l.center.y + 38.0), Align2::CENTER_CENTER, *lab, theme::ui_bold(13.5), col);
                }
                center_text(&p, l.center.y + 90.0, &text, theme::ui_medium(17.0), theme::TEXT);
                let hint = if step == 0 {
                    // Say so when the built-in relays are standing in for the player's own.
                    ctx.online.relay_notice().unwrap_or("Meeting the host through the relays. This can take a few seconds.")
                } else {
                    "Linking straight to the host's device."
                };
                center_text(&p, l.center.y + 122.0, hint, theme::body(13.5), theme::TEXT_DIM);
                widgets::screen_area(egui, "join-wait", |ui| {
                    if widgets::back_button(ui, &vp, "Cancel") {
                        act = Some(JoinAction::Back);
                    }
                });
            }
            JoinStage::Confirm { host, key_prefix, verified, contact } => {
                widgets::spaced_text(&p, Pos2::new(w * 0.5, l.title_y), "FOUND IT", theme::title(28.0), theme::TEXT, 3.0);
                // My label for a contact, else the name the host typed.
                let shown_name = contact.as_ref().map_or(host.name.as_str(), |c| c.name.as_str());
                let initial: String = shown_name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
                let oc = l.center - Vec2::new(0.0, 30.0);
                p.text(Pos2::new(oc.x, oc.y + 1.0), Align2::CENTER_CENTER, initial, theme::stat(30.0), Color32::from_rgb(6, 10, 24));
                let qh = match contact {
                    // "Join Sam✓'s game?": the tick sits right after my label for the host.
                    Some(c) => {
                        let font = theme::ui_bold(24.0);
                        let y = l.center.y + 44.0;
                        let pre = p.layout_no_wrap("Join ".into(), font.clone(), theme::TEXT);
                        let post = p.layout_no_wrap("'s game?".into(), font.clone(), theme::TEXT);
                        let mark = 22.0;
                        // A long label gives way, so the tick and "'s game?" stay on screen.
                        let room = (w - 64.0 - pre.size().x - post.size().x - mark).max(40.0);
                        let name = p.layout_no_wrap(super::home::fit_text(&p, &c.name, font, room), theme::ui_bold(24.0), theme::TEXT);
                        let total = pre.size().x + name.size().x + mark + post.size().x;
                        let h = pre.size().y;
                        let mut x = w * 0.5 - total * 0.5;
                        let wpre = pre.size().x;
                        p.galley(Pos2::new(x, y), pre, theme::TEXT);
                        x += wpre;
                        let wname = name.size().x;
                        p.galley(Pos2::new(x, y), name, theme::TEXT);
                        x += wname;
                        widgets::verified_mark(&p, Pos2::new(x + 11.0, y + h * 0.5), 8.0);
                        x += mark;
                        p.galley(Pos2::new(x, y), post, theme::TEXT);
                        h
                    }
                    None => center_text(&p, l.center.y + 44.0, &format!("Join {}'s game?", host.name), theme::ui_bold(24.0), theme::TEXT),
                };
                let ky = l.center.y + 44.0 + qh + 26.0;
                // A key means something only with a sign-in behind it: without one,
                // say that instead.
                let (key, font, col) = if verified {
                    (theme::digits(&format!("npub1 {key_prefix}")), theme::numbers(15.0), theme::ACCENT)
                } else {
                    (NOT_SIGNED_IN.into(), theme::ui_medium(14.0), theme::TEXT_DIM)
                };
                let g = p.layout_no_wrap(key, font, col);
                let chip = egui::Rect::from_center_size(Pos2::new(w * 0.5, ky), egui::vec2(g.size().x + 28.0, 34.0));
                p.rect(chip, 17.0, theme::PANEL, Stroke::new(1.0_f32, col.gamma_multiply(0.5)), StrokeKind::Inside);
                p.galley(chip.center() - g.size() * 0.5, g, col);
                let note = confirm_note(verified, host.attestation.is_some());
                center_text(&p, ky + 30.0, note, theme::body(13.0), theme::TEXT_DIM);
                widgets::screen_area(egui, "join-confirm", |ui| {
                    if widgets::neon_button(ui, l.primary.to_egui(), "confirm", "Join", None, ButtonStyle::Primary(theme::ACCENT), true).clicked() {
                        act = Some(JoinAction::Confirm);
                    }
                    if widgets::neon_button(ui, l.secondary.to_egui(), "decline", "Not now", None, ButtonStyle::Ghost, true).clicked() {
                        act = Some(JoinAction::Decline);
                    }
                });
            }
            JoinStage::ConfirmBluetooth { colour, room } => {
                widgets::spaced_text(&p, Pos2::new(w * 0.5, l.title_y), "FOUND ONE", theme::title(28.0), theme::TEXT, 3.0);
                let oc = l.center - Vec2::new(0.0, 30.0);
                super::nearby::bluetooth_icon(&p, Pos2::new(oc.x, oc.y), Color32::from_rgb(6, 10, 24));
                let qh = center_text(&p, l.center.y + 44.0, "Bluetooth game", theme::ui_bold(24.0), theme::TEXT);
                let ky = l.center.y + 44.0 + qh + 26.0;
                let line = format!("colour · room {room}");
                let g = p.layout_no_wrap(line.clone(), theme::numbers(15.0), theme::ACCENT);
                let chip = egui::Rect::from_center_size(Pos2::new(w * 0.5, ky), egui::vec2(g.size().x + 56.0, 34.0));
                p.rect(chip, 17.0, theme::PANEL, Stroke::new(1.0_f32, theme::ACCENT.gamma_multiply(0.5)), StrokeKind::Inside);
                p.circle_filled(Pos2::new(chip.min.x + 18.0, ky), 6.0, crate::render::color::player_egui(colour % 8));
                p.text(Pos2::new(chip.min.x + 32.0, ky), Align2::LEFT_CENTER, theme::digits(&line), theme::numbers(15.0), theme::ACCENT);
                center_text(&p, ky + 30.0, "Join? You'll see who's hosting once they let you in.", theme::body(13.0), theme::TEXT_DIM);
                widgets::screen_area(egui, "join-confirm-bt", |ui| {
                    if widgets::neon_button(ui, l.primary.to_egui(), "confirm", "Join", None, ButtonStyle::Primary(theme::ACCENT), true).clicked() {
                        act = Some(JoinAction::Confirm);
                    }
                    if widgets::neon_button(ui, l.secondary.to_egui(), "decline", "Not now", None, ButtonStyle::Ghost, true).clicked() {
                        act = Some(JoinAction::Decline);
                    }
                });
            }
            JoinStage::Failed { reason } => {
                widgets::spaced_text(&p, Pos2::new(w * 0.5, l.title_y), "COULDN'T JOIN", theme::title(26.0), theme::TEXT, 2.5);
                let c = l.center - Vec2::new(0.0, 30.0);
                p.text(Pos2::new(c.x, c.y), Align2::CENTER_CENTER, "!", theme::title(26.0), theme::DANGER);
                let h1 = center_text(&p, l.center.y + 30.0, &reason, theme::ui_medium(17.0), theme::TEXT);
                let keep = matches!(self.target, Some(Target::Keep(_)));
                let hint = if keep {
                    "Check you are online. If it keeps failing, ask for a new link."
                } else if ctx.online.lan_blocked() && !matches!(self.target, Some(Target::Code(_))) {
                    decented_net::VPN_BLOCKS_LAN
                } else if matches!(self.target, Some(Target::Ble(_))) {
                    "Stay close to the host and keep Bluetooth on. No internet needed."
                } else {
                    "Same room as the host? Nearby Games connects over Wi-Fi, no internet needed."
                };
                center_text(&p, l.center.y + 30.0 + h1 + 18.0, hint, theme::body(13.5), theme::TEXT_DIM);
                widgets::screen_area(egui, "join-failed", |ui| {
                    if widgets::back_button(ui, &vp, "‹ Back") {
                        act = Some(JoinAction::Back);
                    }
                    if widgets::neon_button(ui, l.primary.to_egui(), "retry", "Try again", None, ButtonStyle::Primary(theme::ACCENT), true).clicked() {
                        act = Some(JoinAction::Retry);
                    }
                    // A Keep is not on the Wi-Fi next door.
                    if !keep && widgets::neon_button(ui, l.secondary.to_egui(), "nearby", "Try Nearby Games", Some("on the same Wi-Fi"), ButtonStyle::Secondary(Color32::from_rgb(0x6d, 0x7c, 0xff)), true).clicked() {
                        act = Some(JoinAction::Nearby);
                    }
                    // Only a typed code can be changed (a Keep has none, and a nearby join
                    // never leads to the keypad, which is online play).
                    if matches!(self.target, Some(Target::Code(_))) && widgets::neon_button(ui, l.tertiary.to_egui(), "edit", "Enter a different code", None, ButtonStyle::Ghost, true).clicked() {
                        act = Some(JoinAction::Decline);
                    }
                });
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
mod timeout_tests {
    use super::*;

    /// A joiner dropped for taking too long (to confirm, or
    /// waiting for a Bluetooth host's Accept: both arrive as the
    /// confirm-timeout close) is told so, and to try again.
    #[test]
    fn a_timed_out_joiner_is_told_it_took_too_long() {
        assert_eq!(disconnected_text("ConfirmTimeout").as_deref(), Some("Took too long \u{2014} try joining again."));
        assert_eq!(disconnected_text("Kicked").as_deref(), Some("The host didn't let you in."));
        assert_eq!(disconnected_text("Remote(7)").as_deref(), Some("Lost the connection to the host."));
        assert_eq!(disconnected_text("left"), None);
    }

    /// The joiner's own app may be the old one, so the text names it first.
    #[test]
    fn a_version_refusal_asks_everyone_to_update() {
        assert_eq!(rejected(None, &RejectReason::Version), "This room is on a different version of the game. Update Twang Thang, and ask the others to update too.");
    }

    /// A Keep that does not answer, or turns a joiner away, is never called a
    /// missing room code; the same words from a room code keep their text.
    #[test]
    fn a_keep_join_is_worded_for_a_keep() {
        let keep = Target::Keep(KeepInvite { host_key: [1; 32], secret: [2; 32] });
        let code = Target::Code("KWTQPM".into());
        use decented_net::{FailReason, JoinStage as Stage};
        use twang_session::net::join_failure_text;
        let no_answer = join_failure_text(&FailReason::NoAnswer, Stage::FindingHost, true);
        let not_admitted = join_failure_text(&FailReason::NotAdmitted, Stage::Handshake, true);
        let no_code = join_failure_text(&FailReason::NoAnswer, Stage::FindingHost, false);
        for why in [&no_answer, &not_admitted, &no_code] {
            assert_eq!(failure_text(Some(&keep), why, || false), keeps::UNREACHABLE, "{why}");
        }
        assert_eq!(failure_text(Some(&code), &no_code, || false), "No game answered that code. Check the code and that the room is still open.");
        // Turned away or dropped before a seat: the same as not being there. A confirm timeout is not.
        assert_eq!(disconnected_for(Some(&keep), "Kicked").as_deref(), Some(keeps::UNREACHABLE));
        assert_eq!(disconnected_for(Some(&keep), "Remote(7)").as_deref(), Some(keeps::UNREACHABLE));
        assert_eq!(disconnected_for(Some(&keep), "ConfirmTimeout").as_deref(), Some(TOOK_TOO_LONG));
        assert_eq!(disconnected_for(Some(&keep), "left"), None);
        assert_eq!(disconnected_for(Some(&code), "Kicked").as_deref(), Some("The host didn't let you in."));
        // No network access keeps its own, truer words.
        assert_eq!(failure_text(Some(&keep), &no_answer, || true), crate::platform::NO_NETWORK);
    }

    /// The secret in a Keep target never reaches a log line.
    #[test]
    fn a_keep_target_does_not_print_its_secret() {
        let keep = Target::Keep(KeepInvite { host_key: [0x11; 32], secret: [0xee; 32] });
        assert!(!format!("{keep:?}").to_lowercase().contains("eeee"), "{keep:?}");
    }

    /// A Bluetooth join that fails is never blamed on network access (a
    /// GrapheneOS player may have it off on purpose); a network join is, only
    /// when sockets are refused.
    #[test]
    fn only_a_network_join_can_fail_for_want_of_network_access() {
        use crate::platform::{ble::BleAdvert, NO_NETWORK};
        let ble = Target::Ble(BleSeen { device_id: "x".into(), advert: BleAdvert { version: 1, psm: 0x81, room_id: [1, 2, 3, 4], colour: 0 }, rssi: -50, last_seen: std::time::Instant::now() });
        let code = Target::Code("KXQBTR".into());
        let why = "Timed out [Connect]";
        assert_eq!(failure_text(Some(&ble), why, || panic!("a Bluetooth join doesn't ask")), "Timed out");
        assert_eq!(failure_text(Some(&code), why, || true), NO_NETWORK);
        assert_eq!(failure_text(Some(&code), why, || false), "Timed out");
        assert_eq!(failure_text(None, why, || true), NO_NETWORK);
        // The OS's own words for it need no probe; a Bluetooth join is never told.
        let eacces = "IO error: Permission denied (os error 13) [Connect]";
        assert_eq!(failure_text(Some(&code), eacces, || false), NO_NETWORK);
        assert_eq!(failure_text(None, "Network is unreachable (os error 101) [Connect]", || false), crate::platform::NO_CONNECTION);
        assert_eq!(failure_text(Some(&ble), eacces, || panic!("a Bluetooth join doesn't ask")), "IO error: Permission denied (os error 13)");
    }
}

#[cfg(test)]
mod qwerty_tests {
    use super::QWERTY_ROWS;

    #[test]
    fn the_keypad_has_each_code_letter_once() {
        let mut keys: Vec<char> = QWERTY_ROWS.concat().chars().collect();
        keys.sort_unstable();
        let mut alphabet: Vec<char> = decented_net::room::ALPHABET.chars().collect();
        alphabet.sort_unstable();
        assert_eq!(keys, alphabet);
    }
}
