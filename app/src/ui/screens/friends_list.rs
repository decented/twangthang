//! The Friends screen: the people you've played with, most
//! recent first, from the local played-with book. The game never asks a relay
//! who plays.
//!
//! * Each entry shows the name (a My Signet contact's name and tier when the
//!   person is one; blocked contacts are never listed) and **Forget**, with a
//!   confirm step.
//! * Select friends and play: open one lobby, then send the batch. In an
//!   existing lobby, selection is bounded by places left and outstanding invites.
//!   Seated friends show "In lobby"; sent invitations show "Invited".
//! * Below the book: My Signet contacts you haven't played with, with
//!   **Send code** (the share sheet with the room's copy text) while hosting,
//!   and **Share game** otherwise, including a verified download link.
//!
//! [`FriendsPanel`] is the list itself. It is drawn here and, while hosting,
//! inside the lobby's "Invite friends" sheet ([`super::lobby`]).

use std::collections::{HashMap, HashSet};

use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::online::{friend_link, Friend, OnlinePrep, ASK_TO_PLAY, CONFIRM_TO_PLAY};
use crate::platform::os::ShareOutcome;
use crate::render::Canvas;
use crate::ui::theme;
use crate::ui::widgets::{self, ButtonStyle};
use decented_signet::{Task, Tier};
use egui::{Align2, Color32, Pos2, Stroke, StrokeKind};
use nostr::PublicKey;
use twang_session::host::MAX_PLAYERS;

/// The room a host has open: what an invite or a code needs.
#[derive(Clone, Debug)]
pub struct HostInfo {
    /// The raw room code (no space).
    pub code: String,
    /// The name an invite carries for the host.
    pub host_name: String,
    /// "Join my Twang Thang game: …" (the share sheet text).
    pub copy_line: String,
    /// When invites to this lobby lapse (unix seconds).
    pub expires_at: u64,
    /// Personas already seated (present and verified).
    pub seated: HashSet<PublicKey>,
    /// Places left after all current players (including bots) and pending joiners.
    pub open_places: usize,
}

/// What the Invite button of an entry shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowAction {
    /// Not hosting: no invite button.
    None,
    Invite,
    Sending,
    /// "Invited…"
    Invited,
    /// The send failed, and may work next time: the reason in plain words; tap to try again.
    Retry(String),
    /// The send failed and trying again cannot help (no relays to reach them on): the reason in plain words.
    CantInvite(String),
    /// Already seated in the lobby.
    InLobby,
}

/// One entry of the book, as the list shows it.
#[derive(Clone, Debug)]
pub struct FriendRow {
    pub key: PublicKey,
    pub name: String,
    pub tier: Option<Tier>,
    pub is_contact: bool,
    /// When you last played with them (unix seconds); for a friend with no
    /// games yet, when they were added.
    pub last_played: u64,
    /// Shared games. 0 for a friend added by a friend link who has not played with you.
    pub games: u32,
    pub action: RowAction,
}

/// When you last played, in words: "today", "yesterday", "3 days ago" (up to
/// a week), else a date ("4 Oct 2026"). UTC calendar days; a time in the
/// future (a clock set back) reads as "today".
pub fn last_played_text(last_played: u64, now: u64) -> String {
    let (then, today) = (last_played / 86_400, now / 86_400);
    match today.saturating_sub(then) {
        0 => "today".into(),
        1 => "yesterday".into(),
        d @ 2..=6 => format!("{d} days ago"),
        _ => crate::util::date_label(last_played),
    }
}

/// How a waiting hello is named on its row.
///
/// The name in a hello is the sender's own claim: anyone holding a forwarded
/// link can type "Mum". So the tick and your label go only to a persona
/// that is one of your My Signet contacts. Anyone else shows the name as
/// typed, marked "(their name)", with the attested persona's short npub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HelloView {
    /// Your label for the contact, else the name they gave, else "Someone".
    pub title: String,
    /// The persona is one of your contacts: draw the tick and the tier.
    pub tick: bool,
    pub tier: Option<Tier>,
    /// The title is the sender's own claim: mark it "(their name)".
    pub claimed: bool,
    /// Under the title: who they are and what they did.
    pub sub: String,
}

pub fn hello_view(h: &decented_signet::FriendHello, contacts: &[decented_signet::Contact]) -> HelloView {
    match crate::ui::who::contact_of(contacts, &h.persona) {
        Some(c) => HelloView { title: c.display_name.clone(), tick: true, tier: c.tier, claimed: false, sub: "used your friend link".into() },
        None => HelloView {
            title: if h.name.is_empty() { "Someone".to_string() } else { crate::ui::who::plain(&h.name) },
            tick: false,
            tier: None,
            claimed: !h.name.is_empty(),
            sub: format!("{} \u{b7} used your friend link", crate::online::persona::short_npub(&h.persona)),
        },
    }
}

/// When you last played, or for a friend added by link who has not played
/// with you yet, when you added them ("added today").
pub fn when_text(games: u32, last_played: u64, now: u64) -> String {
    let when = last_played_text(last_played, now);
    if games == 0 { format!("added {when}") } else { when }
}

/// The note under a link you used: no name, they have not answered.
pub fn waiting_text(exp: u64, now: u64) -> String {
    format!("Waiting for your friend to add you · expires in {}", friend_link::expires_in(exp, now))
}

enum InviteState {
    Sending { task: Task<Result<(), String>>, expires_at: u64 },
    Invited { expires_at: u64 },
    /// Why it did not go, in plain words, and whether trying again can help.
    Failed(InviteFailure),
}

/// An invite that did not go out, in words for the player.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InviteFailure {
    /// Under the name on the row (short).
    pub row: String,
    /// The toast, when `name` is filled in.
    toast: String,
    /// Whether the same tap can work later.
    pub retry: bool,
}

/// The toast for a sent invite; "them" for a friend with no name yet.
fn invite_sent_toast(name: &str) -> String {
    format!("Invite sent to {}.", if name.is_empty() { "them" } else { name })
}

impl InviteFailure {
    /// What the player is told for a `send_invite` error (or our own).
    pub fn from_error(error: &str, name: &str) -> InviteFailure {
        let who = if name.is_empty() { "them" } else { name };
        let (row, toast, retry) = if error.contains("sign in with My Signet first") || error.contains("expired") {
            (CONFIRM_TO_PLAY.to_string(), CONFIRM_TO_PLAY.to_string(), true)
        } else if error.contains("no inbox relays") {
            (
                "No way to reach them yet".to_string(),
                format!("Can't invite {who}: no way to reach them yet. Play another game together, or send them the code."),
                false,
            )
        } else if error.contains("couldn't reach their relays") {
            ("Couldn't reach their relays".to_string(), format!("Couldn't reach {who}'s relays. Try again in a moment."), true)
        } else if error.contains("not sendable") {
            ("Can't send this invite".to_string(), "This invite can't be sent. Open a new room and try again.".to_string(), false)
        } else {
            ("Didn't send. Try again".to_string(), format!("The invite to {who} didn't go. Try again."), true)
        };
        InviteFailure { row, toast, retry }
    }

    /// The toast line for this failure.
    pub fn toast(&self) -> &str {
        &self.toast
    }
}

/// What a tap in the list asks the owner (or the panel itself) to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PanelAction {
    Invite(PublicKey),
    ToggleSelected(PublicKey),
    InviteSelected,
    PlaySelected,
    StopWaiting(PublicKey),
    ShareGame,
    AskForget(PublicKey),
    ConfirmForget(PublicKey),
    CancelForget,
    /// Share the room's text with a contact (by contact id).
    SendCode(String),
    /// The owner connects My Signet contacts (the pairing).
    Connect,
    /// Make a friend link and open the share sheet.
    ShareFriendLink,
    /// Stop listening on a link (by [`decented_signet::FriendLink::hash`]).
    CancelFriendLink([u8; 32]),
    /// Add the person behind a waiting hello (by hello id).
    AcceptHello(String),
    DeclineHello(String),
    /// The owner reads the clipboard and opens the link in it.
    PasteFriendLink,
}

#[derive(Default)]
pub struct FriendsPanel {
    invites: HashMap<PublicKey, InviteState>,
    selected: Vec<PublicKey>,
    confirm: Option<PublicKey>,
    t: f32,
    /// Where the list was first built (the names are fetched once).
    opened: bool,
}

impl FriendsPanel {
    pub fn new() -> FriendsPanel {
        FriendsPanel::default()
    }

    pub fn selected(&self) -> &[PublicKey] {
        &self.selected
    }

    pub fn with_selected(selected: Vec<PublicKey>) -> Self {
        let mut panel = Self::new();
        for key in selected {
            if panel.selected.len() < MAX_PLAYERS - 1 && !panel.selected.contains(&key) {
                panel.selected.push(key);
            }
        }
        panel
    }

    /// Pending invitations use the selection budget until they expire or we stop waiting.
    pub fn selection_limit(&self, host: Option<&HostInfo>) -> usize {
        match host {
            None => MAX_PLAYERS - 1,
            Some(h) => h.open_places.saturating_sub(self.invites.iter()
                .filter(|(key, _)| !h.seated.contains(*key) && self.was_invited(key)).count()),
        }
    }

    fn expire_invites(&mut self, now: u64) {
        self.invites.retain(|_, state| match state {
            InviteState::Sending { expires_at, .. } | InviteState::Invited { expires_at } => *expires_at > now,
            InviteState::Failed(_) => true,
        });
    }

    pub fn reconcile(&mut self, friends: &[Friend], host: Option<&HostInfo>) {
        self.expire_invites(crate::online::persona::unix_now());
        let selectable: HashSet<_> = friends.iter().filter(|f| {
            !host.is_some_and(|h| h.seated.contains(&f.key)) && !self.was_invited(&f.key)
        }).map(|f| f.key).collect();
        self.selected.retain(|key| selectable.contains(key));
    }

    /// The list is on screen: fetch the name of any entry that has none (one
    /// at a time, never a batch).
    pub fn open(&mut self, ctx: &mut Ctx) {
        self.opened = true;
        ctx.online.want_names();
        ctx.online.refresh_contacts_if_stale();
    }

    pub fn is_open(&self) -> bool {
        self.opened
    }

    /// Whether an invite to `persona` went out (or is going) from this room.
    pub fn was_invited(&self, persona: &PublicKey) -> bool {
        match self.invites.get(persona) {
            Some(InviteState::Invited { expires_at } | InviteState::Sending { expires_at, .. }) => *expires_at > crate::online::persona::unix_now(),
            _ => false,
        }
    }

    /// Tests: pretend an invite to `persona` went out.
    #[cfg(test)]
    pub fn mark_invited(&mut self, persona: PublicKey) {
        self.invites.insert(persona, InviteState::Invited { expires_at: crate::online::persona::unix_now() + 600 });
    }

    /// `persona` has taken a seat: the invite is spent. Without this a guest
    /// who joined and then left left a ghost "Invited…" row in the lobby.
    pub fn clear_invite(&mut self, persona: &PublicKey) {
        if self.was_invited(persona) {
            self.invites.remove(persona);
        }
    }

    /// Any invite sent from this room (so the lobby has "Invited…" rows to draw).
    pub fn has_invites(&self) -> bool {
        !self.invites.is_empty()
    }

    /// Entries (and who they are asked about forgetting) for the Forget confirm.
    pub fn confirming(&self) -> Option<PublicKey> {
        self.confirm
    }

    /// Follow the sends in flight. Returns a line to toast, if any.
    pub fn tick(&mut self, ctx: &mut Ctx) -> Option<String> {
        self.t += ctx.dt;
        self.expire_invites(crate::online::persona::unix_now());
        let mut toast = None;
        let keys: Vec<PublicKey> = self.invites.keys().copied().collect();
        for k in keys {
            let Some(InviteState::Sending { task, expires_at }) = self.invites.get(&k) else { continue };
            let Some(r) = task.poll() else { continue };
            let expires_at = *expires_at;
            let name = ctx.online.friends().into_iter().find(|f| f.key == k).map(|f| f.name).unwrap_or_default();
            match r {
                Ok(()) => {
                    toast = Some(invite_sent_toast(&name));
                    self.invites.insert(k, InviteState::Invited { expires_at });
                }
                Err(e) => {
                    // Whatever went wrong is said in plain words, on the row and in a toast.
                    log::info!("[friends] invite not sent: {e}");
                    let failure = InviteFailure::from_error(&e, &name);
                    toast = Some(failure.toast().to_string());
                    self.invites.insert(k, InviteState::Failed(failure));
                }
            }
        }
        toast
    }

    /// The book as rows, with what each row's button says (free of egui).
    pub fn rows(&self, friends: &[Friend], host: Option<&HostInfo>) -> Vec<FriendRow> {
        friends
            .iter()
            .map(|f| {
                let action = match host {
                    None => RowAction::None,
                    Some(h) if h.seated.contains(&f.key) => RowAction::InLobby,
                    Some(_) => match self.invites.get(&f.key).filter(|state| match state {
                        InviteState::Sending { expires_at, .. } | InviteState::Invited { expires_at } => *expires_at > crate::online::persona::unix_now(),
                        _ => true,
                    }) {
                        None => RowAction::Invite,
                        Some(InviteState::Sending { .. }) => RowAction::Sending,
                        Some(InviteState::Invited { .. }) => RowAction::Invited,
                        Some(InviteState::Failed(f)) if f.retry => RowAction::Retry(f.row.clone()),
                        Some(InviteState::Failed(f)) => RowAction::CantInvite(f.row.clone()),
                    },
                };
                FriendRow { key: f.key, name: f.name.clone(), tier: f.tier, is_contact: f.is_contact, last_played: f.entry.last_played, games: f.entry.games, action }
            })
            .collect()
    }

    /// Names of friends invited to the open lobby who have not joined yet.
    pub fn invited_names(&self, friends: &[Friend], host: Option<&HostInfo>) -> Vec<String> {
        let Some(h) = host else { return Vec::new() };
        friends
            .iter()
            .filter(|f| !h.seated.contains(&f.key) && self.was_invited(&f.key))
            .map(|f| f.name.clone())
            .collect()
    }

    /// Do what a tap asked. `Connect` is the owner's to handle.
    pub fn act(&mut self, a: PanelAction, ctx: &mut Ctx, host: Option<&HostInfo>) -> Option<String> {
        self.reconcile(&ctx.online.friends(), host);
        match a {
            PanelAction::ToggleSelected(key) => {
                if let Some(i) = self.selected.iter().position(|k| *k == key) {
                    self.selected.remove(i);
                } else if !host.is_some_and(|h| h.seated.contains(&key)) && !self.was_invited(&key)
                    && ctx.online.friends().iter().any(|f| f.key == key)
                {
                    if self.selected.len() >= self.selection_limit(host) {
                        return Some("Games hold 8 players, including you. Deselect someone or stop waiting for an invite.".into());
                    }
                    self.selected.push(key);
                }
                None
            }
            PanelAction::InviteSelected => {
                let h = host?;
                if self.selected.len() > self.selection_limit(host) {
                    return Some("There are fewer places left. Deselect someone before inviting.".into());
                }
                let keys = self.selected.clone();
                for key in keys {
                    if let Some(message) = self.act(PanelAction::Invite(key), ctx, Some(h)) {
                        return Some(message);
                    }
                }
                None
            }
            PanelAction::StopWaiting(key) => {
                self.clear_invite(&key);
                Some("Stopped waiting. Their sent invite can still be used while this room is open.".into())
            }
            PanelAction::ShareGame => {
                let Some(url) = crate::release::download_url(&ctx.online.updates, &mut *ctx.online.platform) else {
                    ctx.online.updates.check_now();
                    return Some("Checking for the app's download link. Try Share game again in a moment.".into());
                };
                let line = crate::online::invite_link::share_game_line(&url);
                Some(match ctx.online.platform.share_text("Play Twang Thang with me", &line) {
                    ShareOutcome::Shared => "Game shared.".into(),
                    ShareOutcome::Copied => "Download link copied. Paste it to your friend.".into(),
                    ShareOutcome::Failed(e) => format!("Couldn't share: {e}"),
                })
            }
            PanelAction::Invite(key) => {
                let h = host?;
                if h.seated.contains(&key) || self.was_invited(&key) {
                    return None;
                }
                if self.selection_limit(host) == 0 {
                    return Some("No invitation places left. Stop waiting for an invite or free a place in the lobby.".into());
                }
                let f = ctx.online.friends().into_iter().find(|f| f.key == key)?;
                if crate::online::persona::unix_now() >= h.expires_at {
                    return Some("This room's invites have run out. Open a new room.".into());
                }
                let prep = ctx.online.prepare_online();
                if prep != OnlinePrep::Ready {
                    self.invites.insert(key, InviteState::Failed(InviteFailure::from_error("sign in with My Signet first", &f.name)));
                    return Some(if prep == OnlinePrep::NeedsPermission { ASK_TO_PLAY } else { CONFIRM_TO_PLAY }.into());
                }
                let task = ctx.online.send_invite(&f.entry, &h.host_name, &h.code, h.expires_at);
                self.invites.insert(key, InviteState::Sending { task, expires_at: h.expires_at });
                self.selected.retain(|k| *k != key);
                None
            }
            PanelAction::AskForget(k) => {
                self.confirm = Some(k);
                None
            }
            PanelAction::CancelForget => {
                self.confirm = None;
                None
            }
            PanelAction::ConfirmForget(k) => {
                self.confirm = None;
                self.invites.remove(&k);
                self.selected.retain(|key| *key != k);
                ctx.online.forget_friend(&k);
                Some("Forgotten.".into())
            }
            PanelAction::SendCode(_) => {
                let h = host?;
                let subject = format!("Join my Twang Thang game (code {})", decented_net::room::display_code(&h.code));
                let line = crate::online::invite_link::share_line(&h.code, crate::release::download_url(&ctx.online.updates, &mut *ctx.online.platform).as_deref())?;
                Some(match ctx.online.platform.share_text(&subject, &line) {
                    ShareOutcome::Shared => "Code shared.".into(),
                    ShareOutcome::Copied => "Code copied. Paste it to them.".into(),
                    ShareOutcome::Failed(e) => format!("Couldn't share: {e}"),
                })
            }
            PanelAction::ShareFriendLink => Some(match ctx.online.create_friend_link() {
                Ok(link) => {
                    let line = friend_link::copy_line(&link);
                    match ctx.online.platform.share_text(friend_link::SHARE_SUBJECT, &line) {
                        ShareOutcome::Shared => "Friend link shared.".into(),
                        ShareOutcome::Copied => "Friend link copied. Paste it to them.".into(),
                        ShareOutcome::Failed(e) => format!("Couldn't share: {e}"),
                    }
                }
                Err(e) => e,
            }),
            PanelAction::CancelFriendLink(hash) => {
                let gone = ctx.online.friend_links().into_iter().find(|l| l.link.hash() == hash);
                gone.map(|l| {
                    ctx.online.cancel_friend_link(&l.link);
                    "Friend link cancelled.".to_string()
                })
            }
            PanelAction::AcceptHello(id) => {
                ctx.online.accept_friend_hello(&id);
                None
            }
            PanelAction::DeclineHello(id) => {
                ctx.online.decline_friend_hello(&id);
                Some("Declined.".into())
            }
            PanelAction::Connect | PanelAction::PasteFriendLink | PanelAction::PlaySelected => None,
        }
    }

    /// Draw the list in `list` (a scrolling area) and report what was tapped.
    pub fn ui(&mut self, ui: &mut egui::Ui, list: egui::Rect, ctx: &mut Ctx, host: Option<&HostInfo>) -> Option<PanelAction> {
        let friends = ctx.online.friends();
        self.reconcile(&friends, host);
        let rows = self.rows(&friends, host);
        let limit = self.selection_limit(host);
        let count = self.selected.len();
        let contacts = ctx.online.contacts_not_played();
        let has_grant = ctx.online.has_contacts_grant();
        let signed_in = ctx.online.signed_in();
        let t = self.t;
        let now = crate::online::persona::unix_now();
        let show_links = host.is_none();
        let links = if show_links && signed_in { ctx.online.friend_links() } else { Vec::new() };
        let hellos = if show_links && signed_in { ctx.online.friend_hellos() } else { Vec::new() };
        let hello_contacts = if hellos.is_empty() { Vec::new() } else { ctx.online.contacts() };
        let waiting = if show_links && signed_in { ctx.online.pending_friend_links() } else { Vec::new() };
        let mut act = None;
        let footer_top = list.max.y - 130.0;
        let footer = egui::Rect::from_min_max(Pos2::new(list.min.x, footer_top), list.max);
        let list = egui::Rect::from_min_max(list.min, Pos2::new(list.max.x, footer_top - 6.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(list).layout(egui::Layout::top_down(egui::Align::Min)));
        egui::ScrollArea::vertical().max_height(list.height()).auto_shrink([false, false]).show(&mut child, |ui| {
            let lw = list.width();
            let section = |ui: &mut egui::Ui, text: &str| {
                let (r, _) = ui.allocate_exact_size(egui::vec2(lw, 34.0), egui::Sense::hover());
                widgets::section(ui.painter(), Pos2::new(r.min.x + 6.0, r.center().y + 4.0), text);
            };
            let note = |ui: &mut egui::Ui, text: &str, col: Color32| {
                let g = ui.painter().layout(text.to_string(), theme::body(13.5), col, lw - 16.0);
                let h = g.size().y + 10.0;
                let (r, _) = ui.allocate_exact_size(egui::vec2(lw, h), egui::Sense::hover());
                ui.painter().galley(Pos2::new(r.min.x + 8.0, r.min.y + 2.0), g, col);
            };

            if show_links {
                section(ui, "FRIEND LINKS");
                if !signed_in {
                    note(ui, "Sign in to use friend links", theme::TEXT_DIM);
                } else {
                    let (r, _) = ui.allocate_exact_size(egui::vec2(lw, 58.0), egui::Sense::hover());
                    let b = egui::Rect::from_center_size(r.center(), egui::vec2((lw - 24.0).min(320.0), 46.0));
                    if widgets::neon_button(ui, b, "friend-share", "Share a friend link", None, ButtonStyle::Primary(theme::ACCENT), true).clicked() {
                        act = Some(PanelAction::ShareFriendLink);
                    }
                    let (r, _) = ui.allocate_exact_size(egui::vec2(lw, 54.0), egui::Sense::hover());
                    let b = egui::Rect::from_center_size(r.center(), egui::vec2((lw - 24.0).min(320.0), 42.0));
                    if widgets::neon_button(ui, b, "friend-paste", "Paste a friend link", None, ButtonStyle::Secondary(theme::ACCENT), true).clicked() {
                        act = Some(PanelAction::PasteFriendLink);
                    }
                    for (i, l) in links.iter().enumerate() {
                        let (r, _) = ui.allocate_exact_size(egui::vec2(lw, 52.0), egui::Sense::hover());
                        let row_r = r.shrink2(egui::vec2(0.0, 4.0));
                        let pp = ui.painter().clone();
                        pp.rect(row_r, 14.0, Color32::from_rgba_premultiplied(14, 17, 40, 230), Stroke::new(1.0_f32, theme::PANEL_EDGE), StrokeKind::Inside);
                        let cancel = egui::Rect::from_min_max(Pos2::new(row_r.max.x - 12.0 - 84.0, row_r.center().y - 17.0), Pos2::new(row_r.max.x - 12.0, row_r.center().y + 17.0));
                        let when = friend_link::expires_in(l.link.exp, now);
                        let text = if links.len() == 1 {
                            format!("1 friend link active · expires in {when}")
                        } else {
                            format!("Friend link {} of {} · expires in {when}", i + 1, links.len())
                        };
                        let text = widgets::fit_text(&pp, &text, theme::body(13.0), cancel.min.x - 8.0 - (row_r.min.x + 14.0));
                        pp.text(Pos2::new(row_r.min.x + 14.0, row_r.center().y), Align2::LEFT_CENTER, text, theme::body(13.0), theme::TEXT);
                        if widgets::neon_button(ui, cancel, &format!("friend-cancel-{i}"), "Cancel", None, ButtonStyle::Ghost, true).clicked() {
                            act = Some(PanelAction::CancelFriendLink(l.link.hash()));
                        }
                    }
                    for h in &hellos {
                        let (r, _) = ui.allocate_exact_size(egui::vec2(lw, 62.0), egui::Sense::hover());
                        let row_r = r.shrink2(egui::vec2(0.0, 4.0));
                        let pp = ui.painter().clone();
                        pp.rect(row_r, 14.0, Color32::from_rgba_premultiplied(14, 17, 40, 230), Stroke::new(1.0_f32, theme::ACCENT.gamma_multiply(0.6)), StrokeKind::Inside);
                        let decline = egui::Rect::from_min_max(Pos2::new(row_r.max.x - 12.0 - 78.0, row_r.center().y - 19.0), Pos2::new(row_r.max.x - 12.0, row_r.center().y + 19.0));
                        let add = egui::Rect::from_min_max(Pos2::new(decline.min.x - 6.0 - 62.0, row_r.center().y - 19.0), Pos2::new(decline.min.x - 6.0, row_r.center().y + 19.0));
                        let view = hello_view(h, &hello_contacts);
                        let (x0, room) = (row_r.min.x + 14.0, add.min.x - 8.0 - (row_r.min.x + 14.0));
                        let ty = row_r.center().y - 8.0;
                        // Leave room for the tick and tier, or for "(their name)".
                        let reserve = if view.tick { 24.0 + 44.0 } else if view.claimed { 84.0 } else { 0.0 };
                        let title = widgets::fit_text(&pp, &view.title, theme::ui_bold(15.0), (room - reserve).max(30.0));
                        let end = pp.text(Pos2::new(x0, ty), Align2::LEFT_CENTER, title, theme::ui_bold(15.0), theme::TEXT).max.x;
                        if view.tick {
                            widgets::verified_mark(&pp, Pos2::new(end + 11.0, ty), 8.0);
                            pp.text(Pos2::new(end + 26.0, ty), Align2::LEFT_CENTER, crate::ui::who::tier_badge(view.tier), theme::ui_bold(10.5), theme::GOLD);
                        } else if view.claimed {
                            pp.text(Pos2::new(end + 6.0, ty), Align2::LEFT_CENTER, "(their name)", theme::body(11.0), theme::TEXT_DIM);
                        }
                        let sub = widgets::fit_text(&pp, &view.sub, theme::body(11.0), room);
                        pp.text(Pos2::new(x0, row_r.center().y + 11.0), Align2::LEFT_CENTER, sub, theme::body(11.0), theme::TEXT_DIM);
                        if widgets::neon_button(ui, add, &format!("hello-add-{}", h.id), "Add", None, ButtonStyle::Primary(theme::ACCENT), true).clicked() {
                            act = Some(PanelAction::AcceptHello(h.id.clone()));
                        }
                        if widgets::neon_button(ui, decline, &format!("hello-no-{}", h.id), "Decline", None, ButtonStyle::Ghost, true).clicked() {
                            act = Some(PanelAction::DeclineHello(h.id.clone()));
                        }
                    }
                    for p in &waiting {
                        note(ui, &waiting_text(p.exp, now), theme::TEXT_DIM);
                    }
                }
            }

            section(ui, "PLAYED WITH");
            if !rows.is_empty() {
                note(ui, "Select friends to invite. Invites appear inside Twang; share a message to alert someone whose game is closed.", theme::TEXT_DIM);
            }
            if rows.is_empty() {
                note(ui, "Nobody yet. When you play a game with someone, they show up here, on this phone only.", theme::TEXT_DIM);
            }
            for row in &rows {
                let (r, _) = ui.allocate_exact_size(egui::vec2(lw, 62.0), egui::Sense::hover());
                let row_r = r.shrink2(egui::vec2(0.0, 4.0));
                let pp = ui.painter().clone();
                pp.rect(row_r, 14.0, Color32::from_rgba_premultiplied(14, 17, 40, 230), Stroke::new(1.0_f32, theme::PANEL_EDGE), StrokeKind::Inside);
                if self.confirm == Some(row.key) {
                    let msg = widgets::fit_text(&pp, &format!("Forget {}?", row.name), theme::ui_bold(15.0), row_r.width() - 190.0);
                    pp.text(Pos2::new(row_r.min.x + 16.0, row_r.center().y), Align2::LEFT_CENTER, msg, theme::ui_bold(15.0), theme::TEXT);
                    let forget = egui::Rect::from_min_max(Pos2::new(row_r.max.x - 12.0 - 80.0 - 6.0 - 80.0, row_r.center().y - 19.0), Pos2::new(row_r.max.x - 12.0 - 80.0 - 6.0, row_r.center().y + 19.0));
                    let keep = egui::Rect::from_min_max(Pos2::new(row_r.max.x - 12.0 - 80.0, row_r.center().y - 19.0), Pos2::new(row_r.max.x - 12.0, row_r.center().y + 19.0));
                    let id = row.key.to_hex();
                    if widgets::neon_button(ui, forget, &format!("forget-yes-{id}"), "Forget", None, ButtonStyle::Secondary(theme::DANGER), true).clicked() {
                        act = Some(PanelAction::ConfirmForget(row.key));
                    }
                    if widgets::neon_button(ui, keep, &format!("forget-no-{id}"), "Keep", None, ButtonStyle::Ghost, true).clicked() {
                        act = Some(PanelAction::CancelForget);
                    }
                    continue;
                }
                let orb = Pos2::new(row_r.min.x + 28.0, row_r.center().y);
                pp.circle_filled(orb, 16.0, theme::ACCENT.gamma_multiply(0.18));
                pp.circle_stroke(orb, 16.0, Stroke::new(1.2_f32, theme::ACCENT.gamma_multiply(0.8)));
                let initial: String = row.name.chars().next().map(|ch| ch.to_uppercase().collect()).unwrap_or_default();
                pp.text(orb, Align2::CENTER_CENTER, initial, theme::ui_bold(15.0), theme::TEXT);
                // Right side: [status or Invite] then the forget cross.
                let forget_r = egui::Rect::from_center_size(Pos2::new(row_r.max.x - 22.0, row_r.center().y), egui::vec2(34.0, 34.0));
                let selectable = matches!(row.action, RowAction::None | RowAction::Invite | RowAction::Retry(_));
                let btn_w = if selectable { 44.0 } else { 112.0 };
                let br = egui::Rect::from_min_max(Pos2::new(forget_r.min.x - 6.0 - btn_w, row_r.center().y - 19.0), Pos2::new(forget_r.min.x - 6.0, row_r.center().y + 19.0));
                let name_room = (br.min.x - 8.0) - (row_r.min.x + 56.0);
                let name = widgets::fit_text(&pp, &row.name, theme::ui_bold(16.0), name_room.max(30.0));
                // Under the name: why the invite did not go, else the contact's tier.
                // Otherwise the contact's tier (gold), then when you last played (dim).
                let when = when_text(row.games, row.last_played, now);
                let sub: (String, Color32) = match &row.action {
                    RowAction::Retry(why) | RowAction::CantInvite(why) => (widgets::fit_text(&pp, why, theme::ui_bold(10.5), name_room.max(30.0)), theme::DANGER),
                    _ if row.is_contact => (crate::ui::who::tier_badge(row.tier).to_string(), theme::GOLD),
                    _ => (String::new(), theme::TEXT_DIM),
                };
                pp.text(Pos2::new(row_r.min.x + 56.0, row_r.center().y - 8.0), Align2::LEFT_CENTER, name, theme::ui_bold(16.0), theme::TEXT);
                let sub_pos = Pos2::new(row_r.min.x + 56.0, row_r.center().y + 11.0);
                let mut x = sub_pos.x;
                if !sub.0.is_empty() {
                    x = pp.text(sub_pos, Align2::LEFT_CENTER, &sub.0, theme::ui_bold(10.5), sub.1).max.x;
                }
                if sub.1 != theme::DANGER {
                    let lead = if sub.0.is_empty() { "" } else { " · " };
                    let line = widgets::fit_text(&pp, &format!("{lead}{when}"), theme::body(11.0), (br.min.x - 8.0 - x).max(30.0));
                    pp.text(Pos2::new(x, sub_pos.y), Align2::LEFT_CENTER, line, theme::body(11.0), theme::TEXT_DIM);
                }
                let id = row.key.to_hex();
                match &row.action {
                    RowAction::None | RowAction::Invite | RowAction::Retry(_) => {
                        let selected = self.selected.contains(&row.key);
                        let enabled = selected || count < limit;
                        let response = ui.interact(br, ui.id().with(("select", &id)), egui::Sense::click());
                        let square = egui::Rect::from_center_size(br.center(), egui::vec2(24.0, 24.0));
                        let col = if enabled { theme::ACCENT } else { theme::TEXT_FAINT };
                        pp.rect(square, 6.0, if selected { col } else { Color32::TRANSPARENT }, Stroke::new(1.5_f32, col), StrokeKind::Inside);
                        if selected {
                            let c = square.center();
                            pp.line_segment([c + egui::vec2(-6.0, 0.0), c + egui::vec2(-1.5, 5.0)], Stroke::new(2.0_f32, Color32::from_rgb(10, 12, 30)));
                            pp.line_segment([c + egui::vec2(-1.5, 5.0), c + egui::vec2(7.0, -5.0)], Stroke::new(2.0_f32, Color32::from_rgb(10, 12, 30)));
                        }
                        if response.clicked() {
                            act = Some(PanelAction::ToggleSelected(row.key));
                        }
                    }
                    RowAction::CantInvite(_) => {
                        pp.text(Pos2::new(br.max.x - 4.0, br.center().y), Align2::RIGHT_CENTER, "Can't invite", theme::ui_bold(13.0), theme::TEXT_DIM);
                    }
                    RowAction::Sending => {
                        widgets::spinner(&pp, Pos2::new(br.max.x - 14.0, br.center().y), 8.0, t, theme::TEXT_DIM);
                        pp.text(Pos2::new(br.max.x - 30.0, br.center().y), Align2::RIGHT_CENTER, "Sending…", theme::body(12.5), theme::TEXT_DIM);
                    }
                    RowAction::Invited => {
                        pp.text(Pos2::new(br.center().x, br.center().y - 10.0), Align2::CENTER_CENTER, "Invited", theme::ui_bold(13.0), theme::ACCENT);
                        let cancel = egui::Rect::from_min_max(Pos2::new(br.min.x, br.center().y), br.max);
                        if widgets::neon_button(ui, cancel, &format!("stop-{id}"), "Stop waiting", None, ButtonStyle::Ghost, true).clicked() {
                            act = Some(PanelAction::StopWaiting(row.key));
                        }
                    }
                    RowAction::InLobby => {
                        pp.text(Pos2::new(br.max.x - 4.0, br.center().y), Align2::RIGHT_CENTER, "In lobby", theme::ui_bold(14.0), crate::render::color::player_egui(2));
                    }
                }
                let resp = ui.interact(forget_r, ui.id().with(("forget", id)), egui::Sense::click());
                let c = if resp.hovered() { theme::DANGER } else { theme::TEXT_FAINT };
                pp.circle_stroke(forget_r.center(), 12.0, Stroke::new(1.0_f32, c.gamma_multiply(0.6)));
                let k = 4.5;
                pp.line_segment([forget_r.center() + egui::vec2(-k, -k), forget_r.center() + egui::vec2(k, k)], Stroke::new(1.6_f32, c));
                pp.line_segment([forget_r.center() + egui::vec2(-k, k), forget_r.center() + egui::vec2(k, -k)], Stroke::new(1.6_f32, c));
                if resp.clicked() {
                    act = Some(PanelAction::AskForget(row.key));
                }
            }

            // My Signet contacts who haven't played with you.
            if !contacts.is_empty() || !has_grant {
                section(ui, "MY SIGNET CONTACTS");
            }
            if !contacts.is_empty() {
                note(ui, "Share through your messaging app; choose who to send it to there.", theme::TEXT_DIM);
            }
            if contacts.is_empty() && !has_grant {
                note(ui, "Connect My Signet to see your contacts here.", theme::TEXT_DIM);
                let (r, _) = ui.allocate_exact_size(egui::vec2(lw, 54.0), egui::Sense::hover());
                let b = egui::Rect::from_center_size(r.center(), egui::vec2((lw - 24.0).min(300.0), 46.0));
                if widgets::neon_button(ui, b, "friends-connect", "Connect contacts", None, ButtonStyle::Secondary(theme::ACCENT), signed_in).clicked() {
                    act = Some(PanelAction::Connect);
                }
            }
            for c in &contacts {
                let (r, _) = ui.allocate_exact_size(egui::vec2(lw, 62.0), egui::Sense::hover());
                let row_r = r.shrink2(egui::vec2(0.0, 4.0));
                let pp = ui.painter().clone();
                pp.rect(row_r, 14.0, Color32::from_rgba_premultiplied(14, 17, 40, 200), Stroke::new(1.0_f32, theme::PANEL_EDGE.gamma_multiply(0.8)), StrokeKind::Inside);
                let orb = Pos2::new(row_r.min.x + 28.0, row_r.center().y);
                pp.circle_filled(orb, 16.0, theme::TEXT_FAINT.gamma_multiply(0.18));
                pp.circle_stroke(orb, 16.0, Stroke::new(1.2_f32, theme::TEXT_FAINT.gamma_multiply(0.8)));
                let initial: String = c.display_name.chars().next().map(|ch| ch.to_uppercase().collect()).unwrap_or_default();
                pp.text(orb, Align2::CENTER_CENTER, initial, theme::ui_bold(15.0), theme::TEXT_DIM);
                let br = egui::Rect::from_min_max(Pos2::new(row_r.max.x - 12.0 - 108.0, row_r.center().y - 19.0), Pos2::new(row_r.max.x - 12.0, row_r.center().y + 19.0));
                let name = widgets::fit_text(&pp, &c.display_name, theme::ui_bold(16.0), br.min.x - 8.0 - (row_r.min.x + 56.0));
                let sub = c.tier.map(|t| crate::ui::who::tier_badge(Some(t)));
                let ny = if sub.is_some() { row_r.center().y - 8.0 } else { row_r.center().y };
                pp.text(Pos2::new(row_r.min.x + 56.0, ny), Align2::LEFT_CENTER, name, theme::ui_bold(16.0), theme::TEXT);
                if let Some(s) = sub {
                    pp.text(Pos2::new(row_r.min.x + 56.0, row_r.center().y + 11.0), Align2::LEFT_CENTER, s, theme::ui_bold(10.5), theme::GOLD);
                }
                let label = if host.is_some() { "Send code" } else { "Share game" };
                if widgets::neon_button(ui, br, &format!("code-{}", c.id), label, None, ButtonStyle::Ghost, true).clicked() {
                    act = Some(if host.is_some() { PanelAction::SendCode(c.id.clone()) } else { PanelAction::ShareGame });
                }
            }
            ui.add_space(24.0);
        });
        let p = ui.painter().clone();
        p.rect_filled(footer, 0.0, Color32::from_rgb(10, 12, 30));
        let counter = if count > limit { format!("Deselect {} · only {limit} places left", count - limit) }
            else { format!("{count} of {limit} selected · 8 players including you") };
        let counter = widgets::fit_text(&p, &counter, theme::body(12.5), footer.width() - 8.0);
        p.text(Pos2::new(footer.center().x, footer_top + 12.0), Align2::CENTER_CENTER, counter, theme::body(12.5), if count > limit { theme::DANGER } else { theme::TEXT_DIM });
        let primary = egui::Rect::from_min_max(Pos2::new(footer.min.x + 6.0, footer_top + 30.0), Pos2::new(footer.max.x - 6.0, footer_top + 76.0));
        let label = if host.is_some() { format!("Invite {count} {}", if count == 1 { "friend" } else { "friends" }) }
            else { format!("Play with {count} {}", if count == 1 { "friend" } else { "friends" }) };
        if widgets::neon_button(ui, primary, "invite-selected", &label, None, ButtonStyle::Primary(theme::ACCENT), count > 0 && count <= limit).clicked() {
            act = Some(if host.is_some() { PanelAction::InviteSelected } else { PanelAction::PlaySelected });
        }
        let share = egui::Rect::from_min_max(Pos2::new(footer.min.x + 6.0, footer_top + 82.0), Pos2::new(footer.max.x - 6.0, footer_top + 124.0));
        if widgets::neon_button(ui, share, "share-game", if host.is_some() { "Share code or download" } else { "Share game with someone new" }, None, ButtonStyle::Secondary(theme::ACCENT), true).clicked() {
            act = Some(if host.is_some() { PanelAction::SendCode(String::new()) } else { PanelAction::ShareGame });
        }
        act
    }
}

/// Settings and the lobby's sheet share the screen; this is the standalone one.
pub struct FriendsListScreen {
    panel: FriendsPanel,
    t: f32,
    toast: Option<(String, f32)>,
}

impl Default for FriendsListScreen {
    fn default() -> Self {
        Self::new()
    }
}

impl FriendsListScreen {
    pub fn new() -> FriendsListScreen {
        FriendsListScreen { panel: FriendsPanel::new(), t: 0.0, toast: None }
    }

    pub fn with_selected(selected: Vec<PublicKey>) -> Self {
        Self { panel: FriendsPanel::with_selected(selected), ..Self::new() }
    }

    pub fn play_selected(&mut self, ctx: &mut Ctx) -> Transition {
        self.panel.reconcile(&ctx.online.friends(), None);
        let selected = self.panel.selected().to_vec();
        if selected.is_empty() {
            return Transition::None;
        }
        match super::home::gate(super::signin::After::PlayFriends(selected.clone()), super::play_online::Return::FriendsList(selected.clone()), ctx) {
            super::home::Gate::Ready => super::lobby::LobbyScreen::host_with_invites(ctx, selected),
            super::home::Gate::Redirect(t) => t,
            super::home::Gate::Toast(m) => {
                self.toast = Some((m.into(), 3.2));
                Transition::None
            }
        }
    }

    pub fn panel(&self) -> &FriendsPanel {
        &self.panel
    }

    pub fn panel_mut(&mut self) -> &mut FriendsPanel {
        &mut self.panel
    }

    pub fn toast_text(&self) -> Option<&str> {
        self.toast.as_ref().map(|(m, _)| m.as_str())
    }

    /// Play opens a room before sending the selected invitations.
    pub fn act(&mut self, a: PanelAction, ctx: &mut Ctx) -> Transition {
        match a {
            PanelAction::PlaySelected => return self.play_selected(ctx),
            PanelAction::Connect => return Transition::To(Box::new(super::settings::SettingsScreen::at_contacts())),
            PanelAction::PasteFriendLink => {
                let now = crate::online::persona::unix_now();
                let text = ctx.online.platform.read_clipboard().unwrap_or_default();
                match friend_link::find_in(&text, now) {
                    Ok(link) => return super::friend_link::open(ctx, link),
                    Err(why) => {
                        let why = if text.trim().is_empty() { "Copy a friend link first, then tap Paste." } else { why };
                        self.toast = Some((why.to_string(), 2.8));
                    }
                }
            }
            other => {
                if let Some(m) = self.panel.act(other, ctx, None) {
                    self.toast = Some((m, 2.4));
                }
            }
        }
        Transition::None
    }

    pub fn back_action(&mut self, ctx: &mut Ctx) -> Transition {
        let _ = ctx;
        Transition::To(Box::new(super::friends::FriendsScreen::new()))
    }
}

impl Screen for FriendsListScreen {
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::FriendsList
    }

    fn back(&mut self, ctx: &mut Ctx) -> Transition {
        self.back_action(ctx)
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        self.t += ctx.dt;
        if !self.panel.is_open() {
            self.panel.open(ctx);
        }
        if let Some(m) = self.panel.tick(ctx) {
            self.toast = Some((m, 2.4));
        }
        if let Some((_, left)) = self.toast.as_mut() {
            *left -= ctx.dt;
            if *left <= 0.0 {
                self.toast = None;
            }
        }
        ctx.thumbs.take_taps();
        Transition::None
    }

    fn draw(&mut self, _ctx: &Ctx, _canvas: &mut Canvas) {}

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let vp = ctx.viewport;
        let w = vp.screen.x;
        let p = egui.layer_painter(egui::LayerId::background());
        widgets::spaced_text(&p, Pos2::new(w * 0.5 + 24.0, vp.insets.top + 25.0), "FRIENDS", theme::title(22.0), theme::TEXT, 2.5);
        let mut act = None;
        let mut back = false;
        let body = egui::Rect::from_min_max(Pos2::new(16.0, vp.insets.top + 60.0), Pos2::new(w - 16.0, vp.screen.y - vp.insets.bottom - 8.0));
        let panel = &mut self.panel;
        // One Area for Back and the list: two full-screen Areas in the same
        // order put the later (the list) over Back, which never got a tap.
        widgets::screen_area(egui, "friends-list", |ui| {
            back = widgets::back_button(ui, &vp, "‹ Back");
            act = panel.ui(ui, body, ctx, None);
        });
        if let Some((msg, left)) = &self.toast {
            widgets::toast(egui, &vp, msg, *left);
        }
        if back {
            ctx.audio.play(Sfx::UiTick);
            return self.back_action(ctx);
        }
        if let Some(a) = act {
            ctx.audio.play(Sfx::UiTick);
            return self.act(a, ctx);
        }
        Transition::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::online::persona::{test_keys::attest, unix_now};

    #[test]
    fn the_sent_toast_never_reads_invite_sent_to_dot() {
        assert_eq!(invite_sent_toast("Ann"), "Invite sent to Ann.");
        assert_eq!(invite_sent_toast(""), "Invite sent to them.");
    }

    use crate::ui::screens::test_support::{online, Harness};
    use decented_signet::{relay::FakeNetwork, Contact};
    use nostr::Keys;
    use std::time::Duration;

    /// A signed-in harness whose book holds, newest first: Ann (a Kin contact
    /// called "Auntie Ann"), Bo (nobody's contact), Cy (a blocked contact).
    struct Setup {
        h: Harness,
        ann: PublicKey,
        bo: PublicKey,
        cy: PublicKey,
    }

    fn setup() -> Setup {
        let net = FakeNetwork::new();
        let mut h = Harness::with_online(online("friends", &net, Some("Host")));
        assert!(h.online.sign_in_blocking(Duration::from_secs(20)), "fake sign-in");
        let book = h.online.played_with().expect("book");
        let now = unix_now();
        let mut keys = Vec::new();
        for (i, name) in ["Cy", "Bo", "Ann"].into_iter().enumerate() {
            let (persona, runtime) = (Keys::generate(), Keys::generate());
            let att = attest(&persona, &runtime.public_key(), now);
            book.record(&att, &runtime.public_key(), name, &["wss://relay.example".to_string()], now - 100 + i as u64 * 10).expect("record");
            keys.push(persona.public_key());
        }
        let (cy, bo, ann) = (keys[0], keys[1], keys[2]);
        let contact = |id: char, name: &str, k: PublicKey, tier, blocked| Contact { id: id.to_string().repeat(32), display_name: name.into(), identities: vec![k], tier: Some(tier), blocked };
        h.online.demo_contacts = Some(vec![
            contact('a', "Auntie Ann", ann, decented_signet::Tier::Kin, false),
            contact('c', "Cy Blocked", cy, decented_signet::Tier::Kith, true),
            contact('z', "Zed", Keys::generate().public_key(), decented_signet::Tier::Ken, false),
        ]);
        Setup { h, ann, bo, cy }
    }

    fn host(seated: &[PublicKey]) -> HostInfo {
        HostInfo {
            code: "KWTQPM".into(),
            host_name: "Host".into(),
            copy_line: "Join my Twang Thang game: KWT QPM  twangthang://join#KWTQPM".into(),
            expires_at: unix_now() + 600,
            seated: seated.iter().copied().collect(),
            open_places: MAX_PLAYERS.saturating_sub(1 + seated.len()),
        }
    }

    #[test]
    fn selection_is_bounded_by_seven_and_deselecting_always_works() {
        let mut s = setup();
        let now = unix_now();
        for i in 0..7 {
            let (persona, runtime) = (Keys::generate(), Keys::generate());
            s.h.online.played_with().unwrap().record(&attest(&persona, &runtime.public_key(), now), &runtime.public_key(), &format!("Friend {i}"), &["wss://relay.example".into()], now).unwrap();
        }
        let keys: Vec<_> = s.h.online.friends().iter().map(|f| f.key).collect();
        let mut panel = FriendsPanel::new();
        for key in &keys[..7] {
            assert_eq!(panel.act(PanelAction::ToggleSelected(*key), &mut s.h.ctx(0.0, 0.0), None), None);
        }
        assert_eq!(panel.selected().len(), 7);
        assert!(panel.act(PanelAction::ToggleSelected(keys[7]), &mut s.h.ctx(0.0, 0.0), None).is_some());
        assert!(!panel.has_invites(), "selecting never sends an invite");
        panel.act(PanelAction::ToggleSelected(keys[0]), &mut s.h.ctx(0.0, 0.0), None);
        panel.act(PanelAction::ToggleSelected(keys[7]), &mut s.h.ctx(0.0, 0.0), None);
        assert_eq!(panel.selected().len(), 7);
        assert!(!panel.selected().contains(&keys[0]));
        assert!(panel.selected().contains(&keys[7]));
    }

    #[test]
    fn a_batch_rechecks_capacity_and_never_sends_to_a_seated_friend() {
        let mut s = setup();
        let mut panel = FriendsPanel::with_selected(vec![s.ann, s.bo]);
        let mut room = host(&[]);
        room.open_places = 1;
        assert!(panel.act(PanelAction::InviteSelected, &mut s.h.ctx(0.0, 0.0), Some(&room)).is_some());
        assert!(!panel.has_invites(), "capacity changed: no partial batch goes out");
        room.seated.insert(s.bo);
        assert_eq!(panel.act(PanelAction::InviteSelected, &mut s.h.ctx(0.0, 0.0), Some(&room)), None);
        assert!(panel.was_invited(&s.ann));
        assert!(!panel.was_invited(&s.bo));
        assert!(panel.selected().is_empty());
        assert_eq!(panel.selection_limit(Some(&room)), 0);
        panel.act(PanelAction::StopWaiting(s.ann), &mut s.h.ctx(0.0, 0.0), Some(&room));
        assert_eq!(panel.selection_limit(Some(&room)), 1);
    }

    #[test]
    fn only_selected_friends_are_invited_and_expired_invites_free_the_budget() {
        let mut s = setup();
        let mut panel = FriendsPanel::with_selected(vec![s.ann]);
        let room = host(&[]);
        panel.act(PanelAction::InviteSelected, &mut s.h.ctx(0.0, 0.0), Some(&room));
        assert!(panel.was_invited(&s.ann));
        assert!(!panel.was_invited(&s.bo));
        assert_eq!(panel.selection_limit(Some(&room)), 6);
        panel.expire_invites(room.expires_at);
        assert_eq!(panel.selection_limit(Some(&room)), 7);
        assert!(!panel.has_invites());
    }

    #[test]
    fn play_opens_a_lobby_and_waits_for_its_code_before_sending() {
        let mut s = setup();
        let mut screen = FriendsListScreen::with_selected(vec![s.ann, s.bo]);
        let Transition::To(mut next) = screen.play_selected(&mut s.h.ctx(0.0, 0.0)) else { panic!("expected lobby") };
        let lobby = next.as_any_mut().downcast_mut::<super::super::lobby::LobbyScreen>().expect("lobby");
        assert_eq!(lobby.panel.selected(), &[s.ann, s.bo]);
        assert!(!lobby.panel.has_invites(), "no room code exists yet");
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !lobby.panel.was_invited(&s.ann) || !lobby.panel.was_invited(&s.bo) {
            lobby.update(&mut s.h.ctx(0.016, 0.0));
            assert!(std::time::Instant::now() < deadline, "room never opened and sent invitations");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(lobby.panel.selected().is_empty());
    }

    #[test]
    fn returning_from_online_permission_keeps_the_selected_friends() {
        use super::super::play_online::{PlayOnlineAction, PlayOnlineScreen, Return};
        let mut s = setup();
        let mut permission = PlayOnlineScreen::new(Return::FriendsList(vec![s.ann, s.bo]));
        let Transition::To(mut screen) = permission.act(PlayOnlineAction::Back, &mut s.h.ctx(0.0, 0.0)) else { panic!("expected friends") };
        let friends = screen.as_any_mut().downcast_mut::<FriendsListScreen>().expect("friends list");
        assert_eq!(friends.panel.selected(), &[s.ann, s.bo]);
        assert!(!friends.panel.has_invites());
    }

    #[test]
    fn the_book_is_listed_newest_first_with_contact_names_and_tiers_and_no_blocked_contact() {
        let s = setup();
        let friends = s.h.online.friends();
        let names: Vec<&str> = friends.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["Auntie Ann", "Bo"], "most recent first; Ann under her contact name; Cy (blocked) never shown");
        assert_eq!((friends[0].is_contact, friends[0].tier), (true, Some(decented_signet::Tier::Kin)));
        assert_eq!((friends[1].is_contact, friends[1].tier), (false, None));
        assert!(friends.iter().all(|f| f.key != s.cy));
        // Contacts below the book: only the one who isn't in it (Ann is in it, Cy is blocked).
        let rest: Vec<String> = s.h.online.contacts_not_played().into_iter().map(|c| c.display_name).collect();
        assert_eq!(rest, ["Zed"]);
    }

    #[test]
    fn last_played_reads_as_today_yesterday_days_ago_or_a_date() {
        let now = 1_791_800_000; // 2026-10-12 (UTC)
        let at = |ago_days: u64| last_played_text(now - ago_days * 86_400, now);
        assert_eq!(last_played_text(now, now), "today");
        assert_eq!(at(1), "yesterday");
        assert_eq!(at(3), "3 days ago");
        assert_eq!(at(6), "6 days ago");
        assert_eq!(at(8), "4 Oct 2026");
        assert_eq!(last_played_text(1_740_000_000, now), "19 Feb 2025");
        assert_eq!(last_played_text(now + 5 * 86_400, now), "today", "a clock set back");
    }

    #[test]
    fn invite_shows_only_while_hosting_and_only_for_someone_not_in_the_lobby() {
        let s = setup();
        let panel = FriendsPanel::new();
        let friends = s.h.online.friends();
        // No room open: nothing to invite to.
        assert!(panel.rows(&friends, None).iter().all(|r| r.action == RowAction::None));
        // Hosting, Bo already seated: In lobby; Ann can be invited.
        let rows = panel.rows(&friends, Some(&host(&[s.bo])));
        assert_eq!((rows[0].key, &rows[0].action), (s.ann, &RowAction::Invite));
        assert_eq!((rows[1].key, &rows[1].action), (s.bo, &RowAction::InLobby));
        // After an invite, "Invited…"; once seated, "In lobby" wins.
        let mut panel = FriendsPanel::new();
        panel.mark_invited(s.ann);
        assert_eq!(panel.rows(&friends, Some(&host(&[s.bo])))[0].action, RowAction::Invited);
        assert_eq!(panel.rows(&friends, Some(&host(&[s.ann, s.bo])))[0].action, RowAction::InLobby);
        assert_eq!(panel.invited_names(&friends, Some(&host(&[s.bo]))), ["Auntie Ann"]);
        assert!(panel.invited_names(&friends, Some(&host(&[s.ann]))).is_empty(), "seated: not an 'Invited…' row any more");
        // She joined and then left. Once the lobby has seen her seated
        // the invite is cleared, so there is no ghost "Invited…" row afterwards.
        panel.clear_invite(&s.ann);
        assert!(panel.invited_names(&friends, Some(&host(&[s.bo]))).is_empty(), "left again: no ghost row");
        assert_eq!(panel.rows(&friends, Some(&host(&[s.bo])))[0].action, RowAction::Invite, "and she can be invited again");
    }

    #[test]
    fn invite_sends_a_gift_wrap_to_the_entry_and_a_seated_entry_is_not_invited_again() {
        let mut s = setup();
        let mut panel = FriendsPanel::new();
        let room = host(&[s.bo]);
        // Seated: the tap does nothing.
        assert_eq!(panel.act(PanelAction::Invite(s.bo), &mut s.h.ctx(0.0, 0.0), Some(&room)), None);
        assert!(!panel.was_invited(&s.bo));
        // Not seated: it goes out ("Sending…"), and lands as "Invited…" with a toast.
        assert_eq!(panel.act(PanelAction::Invite(s.ann), &mut s.h.ctx(0.0, 0.0), Some(&room)), None);
        assert!(panel.was_invited(&s.ann));
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let toast = loop {
            if let Some(t) = panel.tick(&mut s.h.ctx(0.016, 0.0)) {
                break t;
            }
            assert!(std::time::Instant::now() < deadline, "the invite never finished");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(toast, "Invite sent to Auntie Ann.");
        assert_eq!(panel.rows(&s.h.online.friends(), Some(&room))[0].action, RowAction::Invited);
    }

    /// A send that fails says why, in plain words, on the row and in a
    /// toast; one that can never work is not offered a Retry.
    #[test]
    fn a_failed_invite_says_why_in_plain_words_and_only_offers_retry_when_it_can_work() {
        let mut s = setup();
        // Dee: played with, but her hello carried no inbox relays.
        let (persona, runtime) = (Keys::generate(), Keys::generate());
        let now = unix_now();
        s.h.online.played_with().unwrap().record(&attest(&persona, &runtime.public_key(), now), &runtime.public_key(), "Dee", &[], now + 5).expect("record");
        let dee = persona.public_key();
        let mut panel = FriendsPanel::new();
        let room = host(&[]);
        assert_eq!(panel.act(PanelAction::Invite(dee), &mut s.h.ctx(0.0, 0.0), Some(&room)), None);
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let toast = loop {
            if let Some(t) = panel.tick(&mut s.h.ctx(0.016, 0.0)) {
                break t;
            }
            assert!(std::time::Instant::now() < deadline, "the send never finished");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(toast, "Can't invite Dee: no way to reach them yet. Play another game together, or send them the code.");
        let row = panel.rows(&s.h.online.friends(), Some(&room)).into_iter().find(|r| r.key == dee).unwrap();
        assert_eq!(row.action, RowAction::CantInvite("No way to reach them yet".into()), "no Retry for a send that cannot work");

        let f = |e: &str| InviteFailure::from_error(e, "Ann");
        let relays = f("couldn't reach their relays");
        assert_eq!((relays.row.as_str(), relays.toast(), relays.retry), ("Couldn't reach their relays", "Couldn't reach Ann's relays. Try again in a moment.", true));
        assert!(!f("invite not sendable: the entry holds no runtime key").retry);
        assert_eq!(f("sign in with My Signet first").row, CONFIRM_TO_PLAY);
        assert_eq!(f("Your My Signet link has expired; refresh it first.").toast(), CONFIRM_TO_PLAY);
        let other = f("connection reset by peer (os error 104)");
        assert!(other.retry && !other.toast().contains("os error") && !other.row.contains("os error"), "no raw error text: {other:?}");
    }

    #[test]
    fn forget_asks_first_and_then_removes_only_that_entry() {
        let mut s = setup();
        let mut panel = FriendsPanel::new();
        assert_eq!(panel.act(PanelAction::AskForget(s.bo), &mut s.h.ctx(0.0, 0.0), None), None);
        assert_eq!(panel.confirming(), Some(s.bo));
        assert_eq!(s.h.online.friends().len(), 2, "asking forgets nothing");
        let _ = panel.act(PanelAction::CancelForget, &mut s.h.ctx(0.0, 0.0), None);
        assert_eq!((panel.confirming(), s.h.online.friends().len()), (None, 2));
        let _ = panel.act(PanelAction::AskForget(s.bo), &mut s.h.ctx(0.0, 0.0), None);
        assert_eq!(panel.act(PanelAction::ConfirmForget(s.bo), &mut s.h.ctx(0.0, 0.0), None).as_deref(), Some("Forgotten."));
        let left: Vec<PublicKey> = s.h.online.friends().iter().map(|f| f.key).collect();
        assert_eq!(left, [s.ann]);
        assert_eq!(panel.confirming(), None);
    }

    #[test]
    fn send_code_shares_the_rooms_copy_text_and_only_while_hosting() {
        let mut s = setup();
        let mut panel = FriendsPanel::new();
        let room = host(&[]);
        let msg = panel.act(PanelAction::SendCode("z".repeat(32)), &mut s.h.ctx(0.0, 0.0), Some(&room));
        assert!(msg.is_some());
        let shared = s.h.online.platform.recorded().unwrap().shared.clone();
        assert_eq!(shared, vec![room.copy_line.clone()]);
        assert_eq!(panel.act(PanelAction::SendCode("z".repeat(32)), &mut s.h.ctx(0.0, 0.0), None), None, "no room, no code");
        assert_eq!(s.h.online.platform.recorded().unwrap().shared.len(), 1);
    }

    #[test]
    fn a_nameless_entry_is_looked_up_once_when_the_screen_opens_never_in_a_batch() {
        let mut s = setup();
        let book = s.h.online.played_with().unwrap();
        let now = unix_now();
        for _ in 0..3 {
            let (persona, runtime) = (Keys::generate(), Keys::generate());
            book.record(&attest(&persona, &runtime.public_key(), now), &runtime.public_key(), "", &[], now).expect("record");
        }
        let mut panel = FriendsPanel::new();
        panel.open(&mut s.h.ctx(0.0, 0.0));
        // Three are queued, but only one goes out at a time.
        s.h.online.tick(0.0);
        assert!(s.h.online.names_in_flight() <= 1, "one lookup at a time");
        assert_eq!(s.h.online.names_queued() + s.h.online.names_in_flight(), 3);
    }
}
