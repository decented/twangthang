//! Host migration on screen: choosing a backup, the backup's
//! consent, and how a protected room stands. Everything here reads a
//! [`MigrationState`] (or the lobby's seats) and reports what the person
//! pressed; the lobby calls the session's `choose_backup`, `answer_consent`
//! and `cancel_arming` with it. No migration object is held here.
//!
//! * **Host, lobby:** a strip under the Bots row. "Protect this room" opens the
//!   picker (seated people other than the host; a joiner never becomes the
//!   backup by itself). While the backup is asked and the room is set up the
//!   strip shows progress and Cancel. Afterwards it says Protected (and who
//!   was left out and why), or why the room is not. The button itself is
//!   shown only while the test setting "Show Protect this room (test)" is on
//!   (developer panel; off by default).
//! * **Joiner, lobby:** the same state as one line inside the waiting card.
//! * **The phone that is asked:** a full-screen question over everything.
//! * **Paused / reconnecting:** a card over the whole screen.
//! * **Game and results:** a chip (or the card).

use crate::online::session::MigrationState;
use crate::render::color;
use crate::ui::theme;
use crate::ui::widgets::{self, ButtonStyle};
use egui::epaint::text::LayoutJob;
use egui::{Align2, Color32, Pos2, Rect, Stroke, StrokeKind};
use std::sync::Arc;
use twang_core::{Slot, Vec2};
use twang_session::proto::LobbyView;
use twang_session::Style;

/// Just after a takeover, on the phones that kept playing.
pub const TAKEOVER: &str = "The host's phone dropped out — the backup phone took over. Play on!";
/// The same, on the phone that took over.
pub const TAKEOVER_HERE: &str = "The host's phone dropped out — your phone took over. Play on!";
/// After that notice: the room can't take another host loss.
pub const NO_BACKUP: &str = "No backup now";

/// What a backup gets, said to the host before it picks.
pub const DISCLOSURE: &str = "The backup phone receives the full game state, including hidden information, so it can take over if your phone drops out.";

/// The same, said to the person asked (whose phone would take over the host's).
pub const DISCLOSURE_ASKED: &str = "The backup phone receives the full game state, including hidden information, so it can take over if the host's phone drops out.";

/// "Protect this room?" on a room with an online code: what switching it to
/// this Wi-Fi means (arming is LAN-only).
pub const NEARBY_ONLY: &str = "Only players on this Wi-Fi can join a protected room. The online code will stop working.";

/// The same sheet when people are in the room: the room reopens, so they join again.
pub const REJOIN: &str = "Everyone here now will need to join again: on their phone, open Nearby and join your game.";

/// The same sheet when the room's Bluetooth is on.
pub const BLUETOOTH_OFF: &str = "Bluetooth will be switched off for this room.";

/// The same sheet: the people who joined with the code and may not be on this Wi-Fi.
pub fn not_on_wifi(names: &[String]) -> String {
    let who = match names {
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
        [] => String::new(),
    };
    format!("{who} joined with the code: they can join again only from this Wi-Fi.")
}

/// Said to the person asked (a backgrounded standby pauses the room).
pub const KEEP_OPEN: &str = "Keep Twang open while you're the backup — if it goes to the background the game pauses for everyone.";

/// How a status reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Good,
    Warn,
    Info,
}

/// What a state looks like on screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum View {
    /// Nothing to say.
    Hidden,
    /// A status line. `detail` holds the reasons, or (a protected room's
    /// host) who the switch left out.
    Chip {
        tone: Tone,
        head: String,
        detail: Vec<String>,
    },
    /// The room stopped: an overlay with the reason.
    Card { title: String, body: String },
}

/// The words for `state` on this device. `is_host`: this phone runs the room.
pub fn view(state: &MigrationState, is_host: bool) -> View {
    let chip = |tone, head: &str, detail: Vec<String>| View::Chip {
        tone,
        head: head.into(),
        detail,
    };
    match state {
        MigrationState::Idle | MigrationState::ConsentRequested => View::Hidden,
        MigrationState::Asking | MigrationState::Arming => chip(
            Tone::Info,
            if is_host {
                progress(state)
            } else {
                "Setting up protection…"
            },
            vec![],
        ),
        MigrationState::Armed { unprotected } => chip(
            Tone::Good,
            "Protected",
            if is_host {
                unprotected.iter().map(|u| plain_line(u)).collect()
            } else {
                vec![]
            },
        ),
        MigrationState::Unprotected { reason } => {
            chip(Tone::Warn, "Not protected", vec![plain_reason(reason)])
        }
        MigrationState::Refused { reason } => {
            chip(Tone::Warn, "Can't protect this room", vec![plain_reason(reason)])
        }
        // A short wait for the backup's receipts: its own calm title.
        MigrationState::Paused { reason }
            if reason == crate::online::session::BEHIND || reason == crate::online::session::STARTING =>
        {
            View::Card { title: reason.clone(), body: String::new() }
        }
        MigrationState::Paused { reason } => View::Card {
            title: "Room paused".into(),
            body: plain_reason(reason),
        },
        MigrationState::Recovering => View::Card {
            title: "Host lost — reconnecting…".into(),
            body: String::new(),
        },
        // The phone that took over hosts now; the others don't know its
        // name here (the state carries none), so it is "the backup phone".
        MigrationState::Resumed => chip(
            Tone::Good,
            if is_host { TAKEOVER_HERE } else { TAKEOVER },
            vec![],
        ),
        // One takeover per session: a second host loss ends the game.
        MigrationState::UnprotectedAfterTakeover => chip(Tone::Warn, NO_BACKUP, vec![]),
    }
}

/// A "Name: reason" line of who a protected room left out, in plain words.
fn plain_line(line: &str) -> String {
    match line.split_once(": ") {
        Some((name, reason)) => format!("{}: {}", crate::ui::who::plain(name), plain_reason(reason)),
        None => plain_reason(line),
    }
}

/// A reason from the session, in the words a player reads. The session's
/// own wording ("arming", "LAN", "standby"...) stays in the state and the
/// logs; only what is drawn changes. Unknown reasons with technical words
/// read as a plain failure; plain ones are kept.
pub fn plain_reason(reason: &str) -> String {
    // It may name a player, by the name they typed.
    let reason = &crate::ui::who::without_marks(reason);
    let reason = reason.trim();
    // A switch that failed and fell back to the lobby: the cause, then where it went.
    if let Some(cause) = reason.strip_suffix(" Rejoining the lobby unarmed.") {
        return format!("{} Back in the lobby.", plain_reason(cause));
    }
    if reason == "Rejoining the lobby unarmed" {
        return "Back in the lobby".into();
    }
    let wifi = "A backup needs everyone on the same Wi-Fi.";
    let before = |marker: &str| reason.split_once(marker).map(|(name, _)| name.trim().to_string());
    if reason.contains("opened with an online code") {
        return "This room has an online code. Only a room on one Wi-Fi can have a backup.".into();
    }
    if let Some(rest) = reason.strip_prefix("Arming is refused while Bluetooth players are in the room (") {
        let name = rest.trim_end_matches(").").trim_end_matches(')');
        return if name == "a joiner" {
            format!("Someone is joining by Bluetooth. {wifi}")
        } else {
            format!("{name} joined by Bluetooth. {wifi}")
        };
    }
    if let Some(who) = reason.strip_prefix("Arming needs everyone signed in: ").and_then(|r| r.strip_suffix(" is not.")) {
        let who = if who == "a joiner" { "Someone joining" } else { who };
        return format!("{who} isn't signed in. Everyone in a protected room needs My Signet.");
    }
    if reason.contains("over a Bluetooth link") {
        return format!("This phone joined by Bluetooth. {wifi}");
    }
    if reason.contains("this device did not join over the local network") {
        return "This phone isn't on the host's Wi-Fi.".into();
    }
    if let Some(rest) = reason.strip_prefix("Arming is LAN-only: ") {
        if let Some(name) = rest.strip_suffix(" did not join over the local network.") {
            return format!("{name} isn't on the same Wi-Fi.");
        }
        return wifi.into();
    }
    match reason {
        "Arming is only possible in the lobby." => return "A room can only be protected in the lobby.".into(),
        "Arming is already in progress." => return "The backup phone is already being set up.".into(),
        "This room is already armed." => return "This room is already protected.".into(),
        "Arming needs a room that checks every player's persona." => {
            return "Only a room that checks who everyone is can be protected.".into()
        }
        "The host cancelled arming." => return "The host cancelled.".into(),
        "Arming needs a room opened on this phone's network." => {
            return "Only a room this phone hosts on its Wi-Fi can be protected.".into()
        }
        "A player joined while arming." => return "A player joined while the backup phone was being set up.".into(),
        "The armed room is gone." => return "The protected room closed.".into(),
        _ => {}
    }
    if reason.contains("did not settle for arming") {
        return "The lobby was busy. Try again.".into();
    }
    if let Some(name) = reason.strip_prefix("No capability ACK from ").and_then(|r| r.split_once(" within ").map(|x| x.0)) {
        return format!("{name}'s phone didn't answer in time.");
    }
    for marker in [" did not arm within", " did not consent within"] {
        if let Some(name) = before(marker) {
            return format!("{name}'s phone didn't answer in time.");
        }
    }
    for marker in [" did not switch to the armed room", " left the lobby link but did not reconnect"] {
        if let Some(name) = before(marker) {
            return format!("{name}'s phone didn't reconnect in time.");
        }
    }
    if let Some(name) = before(" could not join the armed room") {
        return format!("{name}'s phone couldn't reconnect.");
    }
    if reason.starts_with("This phone can no longer take over") {
        return "This phone can no longer take over.".into();
    }
    if reason.starts_with("The room is paused (") {
        return "The room is paused".into();
    }
    const TECHNICAL: [&str; 16] = [
        "arming", "Arming", "armed", "Armed", "standby", "Standby", "promot", "ACK", "descriptor", "pair link",
        "bundle", "certificate", "checkpoint", "Activation", "capability", "LAN",
    ];
    if TECHNICAL.iter().any(|w| reason.contains(w)) {
        return "The backup phone couldn't be set up.".into();
    }
    reason.to_string()
}

/// The host's progress line while the backup is asked and the room is set up.
pub fn progress(state: &MigrationState) -> &'static str {
    match state {
        MigrationState::Asking => "Waiting for the backup to answer…",
        _ => "Setting up the backup…",
    }
}

/// A chip's lines: the heading and the lines under it. A protected room's
/// host sees who is left out (`expanded`), or just how many.
pub fn chip_lines(
    tone: Tone,
    head: &str,
    detail: &[String],
    expanded: bool,
) -> (String, Vec<String>) {
    if tone == Tone::Good && !detail.is_empty() {
        if !expanded {
            return (format!("{head} · {} not covered", detail.len()), vec![]);
        }
        let mut lines = vec!["Not protected:".to_string()];
        if detail.len() <= 2 {
            lines.extend(detail.iter().cloned());
        } else {
            lines.push(detail[0].clone());
            lines.push(format!("and {} more", detail.len() - 1));
        }
        return (head.to_string(), lines);
    }
    (head.to_string(), detail.to_vec())
}

/// A state as one line (the joiner's card, the game and results chips).
pub fn short_text(view: &View) -> Option<(Tone, String)> {
    let View::Chip { tone, head, detail } = view else {
        return None;
    };
    let (head, lines) = chip_lines(*tone, head, detail, false);
    Some((
        *tone,
        if let Some(reason) = lines.first() {
            format!("{head} — {reason}")
        } else {
            head
        },
    ))
}

/// A state as one short line, for places with room for one row only (the
/// results screen above its title): the heading without the reasons.
pub fn compact_text(view: &View) -> Option<(Tone, String)> {
    let View::Chip { tone, head, detail } = view else {
        return None;
    };
    let head = match head.as_str() {
        TAKEOVER | TAKEOVER_HERE => "Host's phone dropped out — play on!".to_string(),
        _ => chip_lines(*tone, head, detail, false).0,
    };
    Some((*tone, head))
}

/// How long the game shows a status chip after it changes: then the field
/// is clear (the results and the lobby keep saying it).
pub const GAME_NOTE_SECS: f32 = 5.0;

/// The game's status chip: shown for [`GAME_NOTE_SECS`] each time it changes.
#[derive(Clone, Debug, Default)]
pub struct GameNote {
    text: Option<String>,
    age: f32,
}

impl GameNote {
    /// One frame `dt` long: the chip to draw now, if any.
    pub fn step(&mut self, shown: Option<(Tone, String)>, dt: f32) -> Option<(Tone, String)> {
        let text = shown.as_ref().map(|s| s.1.clone());
        if text != self.text {
            self.text = text;
            self.age = 0.0;
        } else {
            self.age += dt;
        }
        shown.filter(|_| self.age < GAME_NOTE_SECS)
    }
}

/// How long the host's wait for the backup's receipts must last before the
/// card says so: the short waits phones see (about half a second, again and
/// again) would only flicker it.
pub const BEHIND_CARD_DELAY_MS: u64 = 1000;

/// Holds back the card for a short wait for the backup ([`BEHIND_CARD_DELAY_MS`]).
/// A screen keeps one and reads its state through [`BehindDelay::state`] each
/// frame; only what is drawn changes, the session's state does not.
#[derive(Clone, Debug, Default)]
pub struct BehindDelay {
    /// When the wait now going on was first seen (a switch between its two
    /// readings keeps it).
    since_ms: Option<u64>,
    /// The protected state the wait began from, said again while it is held
    /// back. Kept through a lost backup (the same arming) and dropped once
    /// the room leaves the armed states, so a new arming starts without one.
    armed: Option<MigrationState>,
}

impl BehindDelay {
    /// `state` as the screen should draw it at `now_ms` (the wall clock): a
    /// wait for the backup that has lasted less than [`BEHIND_CARD_DELAY_MS`]
    /// reads as the protected room; everything else is `state` itself.
    pub fn state(&mut self, state: &MigrationState, now_ms: u64) -> MigrationState {
        use crate::online::session::{BACKUP_LOST, BEHIND, STARTING};
        match state {
            MigrationState::Paused { reason } if reason == BEHIND || reason == STARTING => {
                let since = *self.since_ms.get_or_insert(now_ms);
                if now_ms.saturating_sub(since) < BEHIND_CARD_DELAY_MS {
                    // A wait seen before any protected state (a screen opened
                    // mid-wait, as the game opens at the start of play) has no
                    // left-out players to say: the pause carries none. It
                    // reads as protected for nobody left out until the card or
                    // the first protected frame; showing the card at once
                    // would bring back the flicker at the start of play.
                    return self.armed.clone().unwrap_or(MigrationState::Armed { unprotected: vec![] });
                }
            }
            MigrationState::Armed { .. } => {
                self.since_ms = None;
                self.armed = Some(state.clone());
            }
            MigrationState::Paused { reason } if reason == BACKUP_LOST => self.since_ms = None,
            _ => {
                self.since_ms = None;
                self.armed = None;
            }
        }
        state.clone()
    }
}

/// Where the game's chip sits: over the opponent cards, under the lives /
/// timer / score row, never on the field.
pub fn game_note_area(vp: &crate::platform::Viewport) -> Rect {
    Rect::from_min_max(
        Pos2::new(vp.hud.min.x + 10.0, vp.hud.min.y + 38.0),
        Pos2::new(vp.hud.max.x - 10.0, vp.field.min.y - 2.0),
    )
}

/// Where the results screen's one-row chip sits: above its title.
pub fn results_note_area(width: f32, top: f32) -> Rect {
    Rect::from_min_size(Pos2::new(12.0, top + 6.0), egui::vec2(width - 24.0, 28.0))
}

/// The line a joiner's lobby card carries for `state`, if any.
pub fn client_note(state: &MigrationState) -> Option<(Tone, String)> {
    short_text(&view(state, false))
}

fn tone_color(t: Tone) -> Color32 {
    match t {
        Tone::Good => color::player_egui(2),
        Tone::Warn => theme::GOLD,
        Tone::Info => theme::TEXT_DIM,
    }
}

/// Text in `width` that keeps to `rows` rows: the font shrinks to `min`, then
/// the last row is cut with an ellipsis.
#[allow(clippy::too_many_arguments)]
fn wrapped(
    p: &egui::Painter,
    text: &str,
    mk: fn(f32) -> egui::FontId,
    size: f32,
    min: f32,
    color: Color32,
    width: f32,
    rows: usize,
) -> Arc<egui::Galley> {
    let mut s = size;
    loop {
        let g = p.layout(text.to_string(), mk(s), color, width);
        if g.rows.len() <= rows {
            return g;
        }
        if s <= min {
            let mut job = LayoutJob::simple(text.to_string(), mk(s), color, width);
            job.wrap.max_rows = rows;
            return p.layout_job(job);
        }
        s -= 0.5;
    }
}

// ── the host's strip in the lobby ───────────────────────────────────────────

/// What the lobby's header controls report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cluster {
    /// Open the backup picker.
    Protect,
    /// Abandon arming.
    Cancel,
}

const PAD: f32 = 10.0;
const HEAD_H: f32 = 17.0;
const LINE_H: f32 = 13.0;
const BTN_H: f32 = 40.0;
const CANCEL_W: f32 = 92.0;
const CANCEL_H: f32 = 32.0;
/// The compact form: a pill on the "PLAYERS" line, which costs the lobby no room.
pub const PILL_W: f32 = 170.0;
pub const PILL_H: f32 = 26.0;

/// What the host's strip holds in `state`: a heading (with its tone), the
/// lines under it and the button. `can_protect`: nothing is armed or being
/// armed and the lobby is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostStrip {
    pub tone: Tone,
    pub head: Option<String>,
    pub lines: Vec<String>,
    pub button: Option<Cluster>,
}

impl HostStrip {
    /// Nothing but the button, or one good word: a pill, not a strip.
    pub fn compact(&self) -> bool {
        self.lines.is_empty()
            && match self.button {
                Some(Cluster::Protect) => self.head.is_none(),
                Some(Cluster::Cancel) => false,
                None => self.tone == Tone::Good,
            }
    }
}

pub fn host_strip(state: &MigrationState, can_protect: bool) -> Option<HostStrip> {
    if matches!(state, MigrationState::Asking | MigrationState::Arming) {
        return Some(HostStrip {
            tone: Tone::Info,
            head: Some(progress(state).into()),
            lines: vec![],
            button: Some(Cluster::Cancel),
        });
    }
    let (tone, head, lines) = match view(state, true) {
        View::Chip { tone, head, detail } => {
            let (head, lines) = chip_lines(tone, &head, &detail, true);
            (tone, Some(head), lines)
        }
        _ => (Tone::Info, None, Vec::new()),
    };
    let button = can_protect.then_some(Cluster::Protect);
    (head.is_some() || button.is_some()).then_some(HostStrip {
        tone,
        head,
        lines,
        button,
    })
}

/// Rows a line of the strip takes (a reason may wrap on a narrow phone).
fn rows_for(line: &str, tone: Tone, inner: f32) -> usize {
    if tone == Tone::Good {
        return 1;
    }
    ((line.chars().count() as f32 * 5.4 / inner.max(1.0)).ceil() as usize).clamp(1, 3)
}

fn strip_inner(width: f32) -> f32 {
    width - 2.0 * PAD - 12.0
}

/// Height of the host's strip in a column `width` wide (0: nothing to show,
/// or only a pill, which takes no room of its own).
pub fn host_strip_height(state: &MigrationState, can_protect: bool, width: f32) -> f32 {
    let Some(s) = host_strip(state, can_protect).filter(|s| !s.compact()) else {
        return 0.0;
    };
    let mut h = 2.0 * PAD;
    if s.head.is_some() {
        h += if s.button == Some(Cluster::Cancel) {
            CANCEL_H
        } else {
            HEAD_H
        };
        h += s
            .lines
            .iter()
            .map(|l| rows_for(l, s.tone, strip_inner(width)) as f32 * LINE_H + 2.0)
            .sum::<f32>();
    }
    if s.button == Some(Cluster::Protect) {
        h += BTN_H + if s.head.is_some() { 6.0 } else { 0.0 };
    }
    h
}

/// Where the strip's button sits in `rect` (tests tap it there).
pub fn strip_button_rect(rect: Rect, button: Cluster) -> Rect {
    match button {
        Cluster::Cancel => Rect::from_min_size(
            Pos2::new(rect.max.x - PAD - CANCEL_W, rect.min.y + PAD),
            egui::vec2(CANCEL_W, CANCEL_H),
        ),
        Cluster::Protect => Rect::from_min_size(
            Pos2::new(rect.min.x + PAD, rect.max.y - PAD - BTN_H),
            egui::vec2(rect.width() - 2.0 * PAD, BTN_H),
        ),
    }
}

/// The host's strip in `rect`. The button pressed, if any.
pub fn draw_host_strip(
    ui: &mut egui::Ui,
    rect: Rect,
    state: &MigrationState,
    can_protect: bool,
) -> Option<Cluster> {
    let s = host_strip(state, can_protect)?;
    let p = ui.painter().clone();
    if s.compact() {
        // The button alone, or one good word, filling the pill.
        if s.button == Some(Cluster::Protect) {
            return widgets::neon_button(
                ui,
                rect,
                "migration-protect",
                "Protect this room",
                None,
                ButtonStyle::Secondary(theme::ACCENT),
                true,
            )
            .clicked()
            .then_some(Cluster::Protect);
        }
        widgets::card(&p, rect, tone_color(s.tone).gamma_multiply(0.7));
        p.circle_filled(
            Pos2::new(rect.min.x + 14.0, rect.center().y),
            3.5,
            tone_color(s.tone),
        );
        let head = s.head.as_deref().unwrap_or_default();
        let (f, t) = widgets::fit_line(&p, head, theme::ui_bold, 12.0, 9.5, rect.width() - 34.0);
        p.text(
            Pos2::new(rect.min.x + 26.0, rect.center().y),
            Align2::LEFT_CENTER,
            t,
            f,
            theme::TEXT,
        );
        return None;
    }
    let edge = if s.head.is_some() {
        tone_color(s.tone).gamma_multiply(0.7)
    } else {
        theme::PANEL_EDGE
    };
    widgets::card(&p, rect, edge);
    let (x0, mut y) = (rect.min.x + PAD, rect.min.y + PAD);
    let inner = strip_inner(rect.width());
    let mut out = None;
    if let Some(head) = &s.head {
        let cancel = s.button == Some(Cluster::Cancel);
        let head_w = inner - if cancel { CANCEL_W + 8.0 } else { 0.0 };
        let row_h = if cancel { CANCEL_H } else { HEAD_H };
        let g = wrapped(
            &p,
            head,
            theme::ui_bold,
            12.5,
            10.0,
            theme::TEXT,
            head_w,
            if cancel { 2 } else { 1 },
        );
        p.circle_filled(
            Pos2::new(x0 + 4.0, y + row_h * 0.5),
            3.5,
            tone_color(s.tone),
        );
        p.galley(
            Pos2::new(x0 + 12.0, y + (row_h - g.size().y) * 0.5),
            g,
            theme::TEXT,
        );
        if cancel {
            let r = strip_button_rect(rect, Cluster::Cancel);
            if widgets::neon_button(
                ui,
                r,
                "migration-cancel",
                "Cancel",
                None,
                ButtonStyle::Ghost,
                true,
            )
            .clicked()
            {
                out = Some(Cluster::Cancel);
            }
        }
        y += row_h;
        for line in &s.lines {
            let rows = rows_for(line, s.tone, inner);
            let g = wrapped(
                &p,
                line,
                theme::body,
                10.5,
                9.0,
                theme::TEXT_DIM,
                inner,
                rows,
            );
            p.galley(Pos2::new(x0 + 12.0, y + 2.0), g, theme::TEXT_DIM);
            y += rows as f32 * LINE_H + 2.0;
        }
    }
    if s.button == Some(Cluster::Protect) {
        let r = strip_button_rect(rect, Cluster::Protect);
        if widgets::neon_button(
            ui,
            r,
            "migration-protect",
            "Protect this room",
            None,
            ButtonStyle::Secondary(theme::ACCENT),
            true,
        )
        .clicked()
        {
            out = Some(Cluster::Protect);
        }
    }
    out
}

/// A joiner's one line, a dot and up to two rows, in `rect`.
pub fn draw_note(p: &egui::Painter, rect: Rect, tone: Tone, text: &str) {
    p.circle_filled(
        Pos2::new(rect.min.x + 4.0, rect.min.y + 7.0),
        3.5,
        tone_color(tone),
    );
    let g = wrapped(
        p,
        text,
        theme::ui_medium,
        11.5,
        9.0,
        theme::TEXT_DIM,
        rect.width() - 14.0,
        2,
    );
    p.galley(Pos2::new(rect.min.x + 14.0, rect.min.y), g, theme::TEXT_DIM);
}

/// A status chip, centred at the top of `area` (the game and results), up
/// to `rows` rows. Where it was drawn.
pub fn chip(p: &egui::Painter, area: Rect, tone: Tone, text: &str, rows: usize) -> Rect {
    let max_w = area.width().min(340.0);
    let inner = max_w - 2.0 * 12.0 - 10.0;
    let g = wrapped(p, text, theme::ui_bold, 12.0, 9.5, theme::TEXT, inner, rows);
    let w = (g.size().x + 2.0 * 12.0 + 10.0).min(max_w);
    let h = g.size().y + 14.0;
    let rect = Rect::from_min_size(
        Pos2::new(area.center().x - w * 0.5, area.min.y),
        egui::vec2(w, h),
    );
    p.rect(
        rect,
        12.0,
        theme::PANEL,
        Stroke::new(1.5_f32, tone_color(tone)),
        StrokeKind::Inside,
    );
    p.circle_filled(
        Pos2::new(rect.min.x + 12.0, rect.center().y),
        3.5,
        tone_color(tone),
    );
    p.galley(
        Pos2::new(rect.min.x + 12.0 + 10.0, rect.min.y + 7.0),
        g,
        theme::TEXT,
    );
    rect
}

/// The room stopped (paused, or reconnecting): a card over a dimmed screen.
/// Not interactive: leaving still works underneath.
pub fn card(ctx: &egui::Context, screen: Vec2, view: &View) {
    let View::Card { title, body } = view else {
        return;
    };
    let p = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::new("migration-card"),
    ));
    let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(screen.x, screen.y));
    p.rect_filled(screen, 0.0, Color32::from_rgba_premultiplied(0, 0, 6, 190));
    let w = (screen.width() - 48.0).min(360.0);
    let inner = w - 40.0;
    let ts = widgets::fit_size(&p, title, theme::ui_bold, 21.0, 14.0, inner);
    let tg = wrapped(&p, title, theme::ui_bold, ts, 14.0, theme::TEXT, inner, 2);
    let bg = (!body.is_empty())
        .then(|| wrapped(&p, body, theme::body, 15.0, 11.0, theme::TEXT_DIM, inner, 4));
    let h = 2.0 * 24.0 + 12.0 + tg.size().y + bg.as_ref().map_or(0.0, |g| g.size().y + 12.0);
    let rect = Rect::from_center_size(screen.center(), egui::vec2(w, h));
    p.rect(
        rect,
        20.0,
        Color32::from_rgb(10, 12, 30),
        Stroke::new(1.5_f32, theme::GOLD.gamma_multiply(0.8)),
        StrokeKind::Inside,
    );
    p.circle_filled(
        Pos2::new(rect.center().x, rect.min.y + 24.0),
        3.5,
        theme::GOLD,
    );
    let mut y = rect.min.y + 24.0 + 12.0;
    let th = tg.size().y;
    p.galley(
        Pos2::new(rect.center().x - tg.size().x / 2.0, y),
        tg,
        theme::TEXT,
    );
    y += th + 12.0;
    if let Some(g) = bg {
        p.galley(
            Pos2::new(rect.center().x - g.size().x / 2.0, y),
            g,
            theme::TEXT_DIM,
        );
    }
}

/// The card, or the results screen's one-row chip ([`results_note_area`]).
pub fn status(
    ctx: &egui::Context,
    p: &egui::Painter,
    screen: Vec2,
    area: Rect,
    state: &MigrationState,
    is_host: bool,
) {
    let v = view(state, is_host);
    match &v {
        View::Card { .. } => card(ctx, screen, &v),
        View::Chip { .. } => {
            if let Some((tone, text)) = compact_text(&v) {
                chip(p, area, tone, &text, 1);
            }
        }
        View::Hidden => {}
    }
}

/// The card, or the game's chip for a few seconds after it changes
/// ([`GameNote`], [`game_note_area`]).
pub fn game_status(
    ctx: &egui::Context,
    p: &egui::Painter,
    vp: &crate::platform::Viewport,
    state: &MigrationState,
    is_host: bool,
    note: &mut GameNote,
    dt: f32,
) {
    let v = view(state, is_host);
    if let View::Card { .. } = v {
        card(ctx, vp.screen, &v);
    }
    if let Some((tone, text)) = note.step(short_text(&v), dt) {
        chip(p, game_note_area(vp), tone, &text, 2);
    }
}

// ── the consent prompt and the backup picker ────────────────────────────────

/// Where the prompt and the picker put their parts, left in egui's memory
/// each frame under [`PROBE_ID`] (tests tap the buttons there).
#[derive(Clone, Debug)]
pub struct Probe {
    pub card: Rect,
    /// The prompt's "Be the backup" and "No thanks"; the picker's "Not now".
    pub yes: Rect,
    pub no: Rect,
    /// The picker's Choose buttons, top to bottom (those in view).
    pub choose: Vec<Rect>,
}

pub const PROBE_ID: &str = "migration-probe";

/// The probe the last prompt or picker left.
pub fn probe(ctx: &egui::Context) -> Option<Probe> {
    ctx.data(|d| d.get_temp::<Probe>(egui::Id::new(PROBE_ID)))
}

/// The safe part of the screen.
fn safe(screen: Vec2, insets: crate::platform::Insets) -> Rect {
    Rect::from_min_max(
        Pos2::new(insets.left, insets.top),
        Pos2::new(
            (screen.x - insets.right).max(insets.left + 1.0),
            (screen.y - insets.bottom).max(insets.top + 1.0),
        ),
    )
}

/// "Be the backup?": the whole screen, for the phone the host asked.
/// `Some(true)` = yes, `Some(false)` = no thanks, `None` = still asking.
pub fn consent_prompt(
    ctx: &egui::Context,
    screen: Vec2,
    insets: crate::platform::Insets,
    host: &str,
) -> Option<bool> {
    let safe = safe(screen, insets);
    let full = Rect::from_min_size(Pos2::ZERO, egui::vec2(screen.x, screen.y));
    let mut answer = None;
    let id = egui::Id::new("migration-consent");
    egui::Area::new(id)
        .fixed_pos(Pos2::ZERO)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            ui.set_min_size(full.size());
            // Nothing underneath takes a tap while the question is up.
            ui.interact(full, id.with("block"), egui::Sense::click_and_drag());
            let p = ui.painter().clone();
            p.rect_filled(full, 0.0, Color32::from_rgb(4, 6, 16));
            let cw = (safe.width() - 32.0).min(400.0);
            let ch = (safe.height() - 24.0).clamp(300.0, 430.0);
            let card = Rect::from_center_size(safe.center(), egui::vec2(cw, ch));
            p.rect(
                card,
                20.0,
                Color32::from_rgb(10, 12, 30),
                Stroke::new(1.5_f32, theme::ACCENT.gamma_multiply(0.7)),
                StrokeKind::Inside,
            );
            let inner = cw - 48.0;
            let c = card.center().x;
            let mut y = card.min.y + 22.0;
            let ts = widgets::fit_size(&p, "Be the backup?", theme::title, 26.0, 18.0, inner);
            p.text(
                Pos2::new(c, y + 15.0),
                Align2::CENTER_CENTER,
                "Be the backup?",
                theme::title(ts),
                theme::TEXT,
            );
            y += 36.0;
            let who = format!("{host}'s room");
            let (wf, who) = widgets::fit_line(&p, &who, theme::ui_bold, 14.0, 11.0, inner);
            p.text(
                Pos2::new(c, y + 8.0),
                Align2::CENTER_CENTER,
                who,
                wf,
                theme::ACCENT,
            );
            y += 26.0;
            let yes = Rect::from_min_size(
                Pos2::new(card.min.x + 24.0, card.max.y - 20.0 - 46.0 - 8.0 - 52.0),
                egui::vec2(inner, 52.0),
            );
            let no = Rect::from_min_size(
                Pos2::new(card.min.x + 24.0, card.max.y - 20.0 - 46.0),
                egui::vec2(inner, 46.0),
            );
            // The two sentences share what is left above the buttons.
            let room = yes.min.y - 12.0 - y;
            let rows = ((room / 2.0 / 17.0).floor() as usize).clamp(2, 5);
            let g = wrapped(
                &p,
                DISCLOSURE_ASKED,
                theme::body,
                14.0,
                11.0,
                theme::TEXT_DIM,
                inner,
                rows,
            );
            let gh = g.size().y;
            p.galley(Pos2::new(card.min.x + 24.0, y), g, theme::TEXT_DIM);
            y += gh + 12.0;
            let g = wrapped(
                &p,
                KEEP_OPEN,
                theme::body,
                14.0,
                11.0,
                theme::GOLD,
                inner,
                rows,
            );
            p.galley(Pos2::new(card.min.x + 24.0, y), g, theme::GOLD);
            if widgets::neon_button(
                ui,
                yes,
                "migration-consent-yes",
                "Be the backup",
                None,
                ButtonStyle::Primary(theme::ACCENT),
                true,
            )
            .clicked()
            {
                answer = Some(true);
            }
            if widgets::neon_button(
                ui,
                no,
                "migration-consent-no",
                "No thanks",
                None,
                ButtonStyle::Ghost,
                true,
            )
            .clicked()
            {
                answer = Some(false);
            }
            ui.ctx().data_mut(|d| {
                d.insert_temp(
                    egui::Id::new(PROBE_ID),
                    Probe {
                        card,
                        yes,
                        no,
                        choose: Vec::new(),
                    },
                )
            });
        });
    answer
}

/// A seated person the host can ask.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub slot: Slot,
    pub name: String,
    pub style: Style,
}

/// The people who can be the backup: seated humans other than the host (and
/// other than this phone). Bots and people still joining never are.
pub fn candidates(lobby: &LobbyView, me: Slot) -> Vec<Candidate> {
    lobby
        .players
        .iter()
        .filter(|p| !p.bot && p.slot != me && Some(p.slot) != lobby.host_slot)
        .map(|p| Candidate {
            slot: p.slot,
            name: crate::ui::who::plain(&p.name),
            style: p.style,
        })
        .collect()
}

/// What the room is called to the person asked: the host's own name.
pub fn host_name(lobby: &LobbyView) -> String {
    lobby
        .host_slot
        .and_then(|h| lobby.players.iter().find(|p| p.slot == h))
        .map_or_else(|| "The host".to_string(), |p| crate::ui::who::plain(&p.name))
}

/// What the picker reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    Close,
    Slot(Slot),
}

const ROW_H: f32 = 48.0;
/// The picker with nobody to ask yet (it updates as people join).
pub const PICKER_EMPTY: &str = "Nobody else is here yet. On the other phone, open Nearby and join your game.";
const ROW_GAP: f32 = 8.0;

/// "Protect this room": what a backup gets, and the people to ask. `scroll`:
/// how far the list is scrolled.
pub fn backup_picker(
    ctx: &egui::Context,
    screen: Vec2,
    insets: crate::platform::Insets,
    who: &[Candidate],
    scroll: &mut f32,
) -> Option<Pick> {
    let safe = safe(screen, insets);
    let full = Rect::from_min_size(Pos2::ZERO, egui::vec2(screen.x, screen.y));
    let mut out = None;
    let id = egui::Id::new("migration-picker");
    egui::Area::new(id)
        .fixed_pos(Pos2::ZERO)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            ui.set_min_size(full.size());
            // Dim everything behind and swallow taps there.
            let p = ui.painter().clone();
            p.rect_filled(full, 0.0, Color32::from_rgba_premultiplied(0, 0, 6, 200));
            ui.interact(full, id.with("veil"), egui::Sense::click());
            let cw = (safe.width() - 32.0).min(400.0);
            let inner = cw - 40.0;
            let heading_h = 22.0 + 30.0 + 8.0;
            let dg = wrapped(
                &p,
                DISCLOSURE,
                theme::body,
                14.0,
                11.0,
                theme::TEXT_DIM,
                inner,
                5,
            );
            let fixed = heading_h + dg.size().y + 14.0 + 12.0 + 46.0 + 20.0;
            let want = (who.len().max(1) as f32) * (ROW_H + ROW_GAP) - ROW_GAP;
            let list_h = want.min((safe.height() - 24.0 - fixed).max(ROW_H));
            let card = Rect::from_center_size(safe.center(), egui::vec2(cw, fixed + list_h));
            p.rect(
                card,
                20.0,
                Color32::from_rgb(10, 12, 30),
                Stroke::new(1.5_f32, theme::ACCENT.gamma_multiply(0.7)),
                StrokeKind::Inside,
            );
            let (x0, mut y) = (card.min.x + 20.0, card.min.y + 22.0);
            p.text(
                Pos2::new(card.center().x, y + 14.0),
                Align2::CENTER_CENTER,
                "Protect this room",
                theme::title(22.0),
                theme::TEXT,
            );
            y += 30.0 + 8.0;
            p.galley(Pos2::new(x0, y), dg.clone(), theme::TEXT_DIM);
            y += dg.size().y + 14.0;
            let list = Rect::from_min_size(Pos2::new(x0, y), egui::vec2(inner, list_h));
            let close = Rect::from_min_size(
                Pos2::new(x0, card.max.y - 20.0 - 46.0),
                egui::vec2(inner, 46.0),
            );
            let mut probe = Probe {
                card,
                yes: Rect::NOTHING,
                no: close,
                choose: Vec::new(),
            };
            if who.is_empty() {
                let g = wrapped(&p, PICKER_EMPTY, theme::ui_medium, 14.0, 10.0, theme::TEXT_DIM, inner, 3);
                p.galley(list.center() - g.size() * 0.5, g, theme::TEXT_DIM);
            } else {
                let max_scroll = (want - list_h).max(0.0);
                let drag = ui.interact(list, id.with("scroll"), egui::Sense::drag());
                if drag.dragged() {
                    *scroll -= drag.drag_delta().y;
                }
                *scroll = scroll.clamp(0.0, max_scroll);
                let mut rows = ui.new_child(egui::UiBuilder::new().max_rect(list));
                rows.set_clip_rect(list);
                for (i, c) in who.iter().enumerate() {
                    let row = Rect::from_min_size(
                        Pos2::new(
                            list.min.x,
                            list.min.y + i as f32 * (ROW_H + ROW_GAP) - *scroll,
                        ),
                        egui::vec2(inner, ROW_H),
                    );
                    if !list.contains_rect(row) {
                        continue;
                    }
                    let rp = rows.painter().clone();
                    rp.rect(
                        row,
                        14.0,
                        Color32::from_rgba_premultiplied(10, 12, 30, 220),
                        Stroke::new(1.0_f32, theme::PANEL_EDGE),
                        StrokeKind::Inside,
                    );
                    widgets::style_disc(
                        &rp,
                        Pos2::new(row.min.x + 24.0, row.center().y),
                        10.0,
                        &c.style,
                    );
                    let choose = Rect::from_center_size(
                        Pos2::new(row.max.x - 8.0 - 44.0, row.center().y),
                        egui::vec2(88.0, 34.0),
                    );
                    let (nf, name) = widgets::fit_line(
                        &rp,
                        &c.name,
                        theme::ui_bold,
                        16.0,
                        11.0,
                        choose.min.x - 8.0 - (row.min.x + 46.0),
                    );
                    rp.text(
                        Pos2::new(row.min.x + 46.0, row.center().y),
                        Align2::LEFT_CENTER,
                        name,
                        nf,
                        theme::TEXT,
                    );
                    if widgets::neon_button(
                        &mut rows,
                        choose,
                        &format!("migration-pick-{}", c.slot),
                        "Choose",
                        None,
                        ButtonStyle::Primary(theme::ACCENT),
                        true,
                    )
                    .clicked()
                    {
                        out = Some(Pick::Slot(c.slot));
                    }
                    probe.choose.push(choose);
                }
            }
            if widgets::neon_button(
                ui,
                close,
                "migration-picker-close",
                "Not now",
                None,
                ButtonStyle::Ghost,
                true,
            )
            .clicked()
            {
                out = Some(Pick::Close);
            }
            ui.ctx()
                .data_mut(|d| d.insert_temp(egui::Id::new(PROBE_ID), probe));
        });
    out
}

/// "Protect this room?": the room has an online code, and only a room on
/// this Wi-Fi can have a backup. `lines`: [`NEARBY_ONLY`], then what happens
/// to the people in the room. `Some(true)` = Protect (switch the room),
/// `Some(false)` = Not now.
pub fn nearby_sheet(
    ctx: &egui::Context,
    screen: Vec2,
    insets: crate::platform::Insets,
    lines: &[String],
) -> Option<bool> {
    let safe = safe(screen, insets);
    let full = Rect::from_min_size(Pos2::ZERO, egui::vec2(screen.x, screen.y));
    let mut answer = None;
    let id = egui::Id::new("migration-nearby-sheet");
    egui::Area::new(id)
        .fixed_pos(Pos2::ZERO)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            ui.set_min_size(full.size());
            let p = ui.painter().clone();
            p.rect_filled(full, 0.0, Color32::from_rgba_premultiplied(0, 0, 6, 200));
            ui.interact(full, id.with("veil"), egui::Sense::click());
            let cw = (safe.width() - 32.0).min(400.0);
            let inner = cw - 48.0;
            let title = "Protect this room?";
            let ts = widgets::fit_size(&p, title, theme::title, 24.0, 16.0, inner);
            let gs: Vec<_> = lines
                .iter()
                .enumerate()
                .map(|(i, l)| {
                    let c = if i == 0 { theme::TEXT } else { theme::TEXT_DIM };
                    (wrapped(&p, l, theme::body, 14.0, 11.0, c, inner, 4), c)
                })
                .collect();
            let text_h: f32 = gs.iter().map(|(g, _)| g.size().y + 10.0).sum();
            let ch = (22.0 + 34.0 + text_h + 8.0 + 52.0 + 8.0 + 46.0 + 20.0).min(safe.height() - 24.0);
            let card = Rect::from_center_size(safe.center(), egui::vec2(cw, ch));
            p.rect(
                card,
                20.0,
                Color32::from_rgb(10, 12, 30),
                Stroke::new(1.5_f32, theme::ACCENT.gamma_multiply(0.7)),
                StrokeKind::Inside,
            );
            let x0 = card.min.x + 24.0;
            let mut y = card.min.y + 22.0;
            p.text(
                Pos2::new(card.center().x, y + 13.0),
                Align2::CENTER_CENTER,
                title,
                theme::title(ts),
                theme::TEXT,
            );
            y += 34.0;
            for (g, c) in gs {
                let h = g.size().y;
                p.galley(Pos2::new(x0, y), g, c);
                y += h + 10.0;
            }
            let yes = Rect::from_min_size(
                Pos2::new(x0, card.max.y - 20.0 - 46.0 - 8.0 - 52.0),
                egui::vec2(inner, 52.0),
            );
            let no = Rect::from_min_size(
                Pos2::new(x0, card.max.y - 20.0 - 46.0),
                egui::vec2(inner, 46.0),
            );
            if widgets::neon_button(
                ui,
                yes,
                "migration-nearby-yes",
                "Protect",
                None,
                ButtonStyle::Primary(theme::ACCENT),
                true,
            )
            .clicked()
            {
                answer = Some(true);
            }
            if widgets::neon_button(
                ui,
                no,
                "migration-nearby-no",
                "Not now",
                None,
                ButtonStyle::Ghost,
                true,
            )
            .clicked()
            {
                answer = Some(false);
            }
            ui.ctx().data_mut(|d| {
                d.insert_temp(
                    egui::Id::new(PROBE_ID),
                    Probe {
                        card,
                        yes,
                        no,
                        choose: Vec::new(),
                    },
                )
            });
        });
    answer
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::Insets;
    use egui::epaint::Shape;
    use egui::Event;
    use twang_session::proto::{LinkKind, LobbyPlayer};

    const PHONES: [(f32, f32, f32); 3] = [
        (360.0, 780.0, 3.0),
        (412.0, 915.0, 2.625),
        (320.0, 568.0, 2.0),
    ];

    fn unprotected(n: usize) -> Vec<String> {
        (0..n)
            .map(|i| format!("Player{i}: did not join over the local network"))
            .collect()
    }

    fn states() -> Vec<MigrationState> {
        let long = "Arming is LAN-only: this room was opened with an online code, so no phone can take it over.".to_string();
        vec![
            MigrationState::Idle,
            MigrationState::Asking,
            MigrationState::ConsentRequested,
            MigrationState::Arming,
            MigrationState::Armed {
                unprotected: vec![],
            },
            MigrationState::Armed {
                unprotected: unprotected(1),
            },
            MigrationState::Armed {
                unprotected: unprotected(4),
            },
            MigrationState::Unprotected {
                reason: long.clone(),
            },
            MigrationState::Refused { reason: long },
            MigrationState::Paused {
                reason: "Backup lost — the room is paused".into(),
            },
            MigrationState::Recovering,
            MigrationState::Resumed,
            MigrationState::UnprotectedAfterTakeover,
        ]
    }

    #[test]
    fn states_read_plainly() {
        let chip = |tone, head: &str, detail: &[&str]| View::Chip {
            tone,
            head: head.into(),
            detail: detail.iter().map(|s| s.to_string()).collect(),
        };
        assert_eq!(view(&MigrationState::Idle, true), View::Hidden);
        assert_eq!(view(&MigrationState::ConsentRequested, false), View::Hidden);
        assert_eq!(
            view(
                &MigrationState::Armed {
                    unprotected: vec![]
                },
                false
            ),
            chip(Tone::Good, "Protected", &[])
        );
        // The host is told who is left out; a client never is.
        let left_out = MigrationState::Armed {
            unprotected: vec!["Mo: late".into()],
        };
        assert_eq!(
            view(&left_out, true),
            chip(Tone::Good, "Protected", &["Mo: late"])
        );
        assert_eq!(view(&left_out, false), chip(Tone::Good, "Protected", &[]));
        // Refusals (a LAN-only room, a Bluetooth player) and losses show their reason, to host and client.
        for reason in [
            "Arming is LAN-only: this room was opened with an online code.",
            "Bluetooth stays off while the room has a backup.",
        ] {
            for s in [
                MigrationState::Unprotected {
                    reason: reason.into(),
                },
                MigrationState::Refused {
                    reason: reason.into(),
                },
            ] {
                for host in [true, false] {
                    assert!(
                        matches!(view(&s, host), View::Chip { tone: Tone::Warn, detail, .. } if detail == [plain_reason(reason)]),
                        "{s:?} host={host}"
                    );
                }
            }
        }
        // The behind pause is a short wait for the backup's receipts: a calm
        // title, no "paused" twice; at the start of play it is getting ready.
        assert_eq!(
            view(&MigrationState::Paused { reason: crate::online::session::BEHIND.into() }, true),
            View::Card { title: "Waiting for the backup…".into(), body: String::new() }
        );
        assert_eq!(
            view(&MigrationState::Paused { reason: crate::online::session::STARTING.into() }, true),
            View::Card { title: "Getting the backup ready…".into(), body: String::new() }
        );
        // Both the soft and the latched backup loss read the same.
        assert_eq!(
            view(
                &MigrationState::Paused {
                    reason: crate::online::session::BACKUP_LOST.into()
                },
                true
            ),
            View::Card {
                title: "Room paused".into(),
                body: "Backup lost — the room is paused".into()
            }
        );
        assert_eq!(
            view(&MigrationState::Recovering, false),
            View::Card {
                title: "Host lost — reconnecting…".into(),
                body: String::new()
            }
        );
        assert_eq!(
            view(&MigrationState::Resumed, false),
            chip(Tone::Good, TAKEOVER, &[])
        );
        assert_eq!(
            view(&MigrationState::UnprotectedAfterTakeover, false),
            chip(Tone::Warn, NO_BACKUP, &[])
        );
        assert_eq!(
            view(&MigrationState::Arming, true),
            chip(Tone::Info, "Setting up the backup…", &[])
        );
        assert_eq!(
            view(&MigrationState::Asking, true),
            chip(Tone::Info, "Waiting for the backup to answer…", &[])
        );
        assert_eq!(
            view(&MigrationState::Arming, false),
            chip(Tone::Info, "Setting up protection…", &[])
        );
        // A joiner's one line.
        assert_eq!(
            client_note(&MigrationState::Armed {
                unprotected: vec![]
            }),
            Some((Tone::Good, "Protected".to_string()))
        );
        assert_eq!(
            client_note(&MigrationState::Unprotected {
                reason: "Rejoining the lobby unarmed".into()
            }),
            Some((
                Tone::Warn,
                "Not protected — Back in the lobby".to_string()
            ))
        );
        assert_eq!(client_note(&MigrationState::Idle), None);
        assert_eq!(
            client_note(&MigrationState::Recovering),
            None,
            "the card says it, not a line"
        );
    }

    /// The host's short waits for the backup show nothing; one that lasts
    /// [`BEHIND_CARD_DELAY_MS`] shows the card, and every other pause at once.
    #[test]
    fn a_short_wait_for_the_backup_shows_no_card() {
        use crate::online::session::{BACKUP_LOST, BEHIND, STARTING};
        let paused = |reason: &str| MigrationState::Paused { reason: reason.into() };
        let armed = MigrationState::Armed { unprotected: vec![] };
        let shown = |d: &mut BehindDelay, s: &MigrationState, now| view(&d.state(s, now), true);
        let protected = view(&armed, true);

        // 400 ms of waiting, then it catches up: nothing was drawn.
        let mut d = BehindDelay::default();
        assert_eq!(shown(&mut d, &armed, 0), protected);
        for now in [10_000, 10_100, 10_399] {
            assert_eq!(shown(&mut d, &paused(BEHIND), now), protected, "{now}");
        }
        assert_eq!(shown(&mut d, &armed, 10_400), protected);

        // A wait that reaches 1 s shows the card, as it reads today.
        let card = View::Card { title: BEHIND.into(), body: String::new() };
        assert_eq!(shown(&mut d, &paused(BEHIND), 20_000), protected);
        assert_eq!(shown(&mut d, &paused(BEHIND), 20_999), protected);
        assert_eq!(shown(&mut d, &paused(BEHIND), 20_000 + BEHIND_CARD_DELAY_MS), card);
        assert_eq!(shown(&mut d, &paused(BEHIND), 21_200), card);
        assert_eq!(shown(&mut d, &armed, 21_300), protected, "caught up: the card goes");

        // A new wait restarts the timer: 900 ms + 900 ms with a catch-up between is no card.
        assert_eq!(shown(&mut d, &paused(BEHIND), 30_000), protected);
        assert_eq!(shown(&mut d, &paused(BEHIND), 30_900), protected);
        assert_eq!(shown(&mut d, &armed, 30_950), protected);
        assert_eq!(shown(&mut d, &paused(BEHIND), 31_000), protected);
        assert_eq!(shown(&mut d, &paused(BEHIND), 31_900), protected);
        assert_eq!(shown(&mut d, &paused(BEHIND), 32_000), card);

        // Getting ready and waiting are one wait: the switch keeps the timer.
        let mut d = BehindDelay::default();
        assert_eq!(shown(&mut d, &paused(STARTING), 40_000), protected);
        assert_eq!(shown(&mut d, &paused(STARTING), 40_600), protected);
        assert_eq!(shown(&mut d, &paused(BEHIND), 40_700), protected);
        assert_eq!(shown(&mut d, &paused(BEHIND), 41_000), card);
        assert_eq!(
            shown(&mut d, &paused(STARTING), 41_100),
            View::Card { title: STARTING.into(), body: String::new() }
        );

        // Every other pause, and every other state, shows at once and unchanged.
        let lost = paused(BACKUP_LOST);
        let mut d = BehindDelay::default();
        assert_eq!(shown(&mut d, &lost, 50_000), view(&lost, true));
        assert_eq!(shown(&mut d, &paused(BEHIND), 50_100), protected);
        assert_eq!(shown(&mut d, &lost, 50_200), view(&lost, true), "a lost backup in the middle of a wait");
        assert_eq!(shown(&mut d, &paused(BEHIND), 50_300), protected, "and the wait after it starts over");
        for s in states() {
            assert_eq!(shown(&mut d, &s, 60_000), view(&s, true), "{s:?}");
        }
        // The wait hides as the protected state it came from: the same line, the same chip.
        let left_out = MigrationState::Armed { unprotected: vec!["Kim: late".into()] };
        let mut d = BehindDelay::default();
        d.state(&left_out, 70_000);
        assert_eq!(shown(&mut d, &paused(BEHIND), 70_100), view(&left_out, true));
    }

    /// The protected state a wait hides as belongs to the arming going on:
    /// it lasts through a lost backup, and goes once the room leaves the
    /// armed states, so a room armed again never shows the earlier
    /// arming's left-out players.
    #[test]
    fn a_short_wait_never_shows_an_earlier_armings_left_out_players() {
        use crate::online::session::{BACKUP_LOST, BEHIND, STARTING};
        let paused = |reason: &str| MigrationState::Paused { reason: reason.into() };
        let left_out = MigrationState::Armed { unprotected: vec!["Kim: late".into()] };
        let nobody = MigrationState::Armed { unprotected: vec![] };

        let mut d = BehindDelay::default();
        d.state(&left_out, 0);
        assert_eq!(d.state(&paused(BACKUP_LOST), 100), paused(BACKUP_LOST));
        assert_eq!(d.state(&paused(BEHIND), 200), left_out, "the same arming, after a lost backup");

        let left = [
            MigrationState::Idle,
            MigrationState::Asking,
            MigrationState::Arming,
            MigrationState::Unprotected { reason: "x".into() },
            MigrationState::Refused { reason: "x".into() },
            paused("The backup took over the room"),
            MigrationState::Recovering,
            MigrationState::UnprotectedAfterTakeover,
        ];
        for s in left {
            let mut d = BehindDelay::default();
            d.state(&left_out, 0);
            d.state(&s, 100);
            assert_eq!(d.state(&paused(STARTING), 200), nobody, "after {s:?}");
        }
    }

    /// After a takeover: who took over and "play on", then a small "No backup now".
    #[test]
    fn a_takeover_reads_as_who_took_over_then_no_backup() {
        let head = |s: &MigrationState, host| match view(s, host) {
            View::Chip { tone, head, detail } if detail.is_empty() => (tone, head),
            v => panic!("{v:?}"),
        };
        assert_eq!(
            head(&MigrationState::Resumed, false),
            (Tone::Good, "The host's phone dropped out — the backup phone took over. Play on!".into())
        );
        assert_eq!(
            head(&MigrationState::Resumed, true),
            (Tone::Good, "The host's phone dropped out — your phone took over. Play on!".into())
        );
        for host in [true, false] {
            assert_eq!(head(&MigrationState::UnprotectedAfterTakeover, host), (Tone::Warn, "No backup now".into()));
        }
    }

    /// In the game the chip sits over the opponent cards, under the lives /
    /// timer / score row, never on the field; it goes after a few seconds and
    /// comes back only when it changes.
    #[test]
    fn the_game_chip_keeps_off_the_field_and_goes() {
        for (w, h) in [(320.0_f32, 568.0_f32), (360.0, 640.0), (412.0, 915.0), (450.0, 1000.0)] {
            let vp = crate::platform::Viewport::new(twang_core::Vec2::new(w, h), 1.0, Insets::phone_default(), crate::ui::hud::HUD_H);
            let area = game_note_area(&vp);
            let ctx = context();
            let (r, _) = pass(&ctx, Vec2::new(w, h), vec![], 1.0, |ctx| {
                chip(&ctx.layer_painter(egui::LayerId::background()), area, Tone::Good, TAKEOVER, 2)
            });
            assert!(r.max.y <= vp.field.min.y, "{w}x{h}: the chip ({r:?}) reaches the field at {}", vp.field.min.y);
            assert!(r.min.y >= vp.hud.min.y + 34.0, "{w}x{h}: the chip covers the lives / timer row");
        }
        let mut note = GameNote::default();
        let takeover = Some((Tone::Good, TAKEOVER.to_string()));
        let mut shown = 0;
        for _ in 0..(60 * 8) {
            shown += note.step(takeover.clone(), 1.0 / 60.0).is_some() as usize;
        }
        assert!((290..=301).contains(&shown), "about 5 s: {shown} frames");
        assert!(note.step(Some((Tone::Warn, NO_BACKUP.into())), 1.0 / 60.0).is_some(), "a new state shows again");
        assert!(note.step(None, 1.0 / 60.0).is_none());
    }

    /// What the person reads: no "arming", "LAN", "online code", "standby"
    /// or "promote", on the host or on a joiner. The reasons stay as the
    /// session wrote them (and as the logs say them); only the screen words change.
    #[test]
    fn reasons_read_in_plain_words() {
        let shown = |reason: &str| {
            let mut out = Vec::new();
            for host in [true, false] {
                for state in [
                    MigrationState::Refused { reason: reason.into() },
                    MigrationState::Unprotected { reason: reason.into() },
                ] {
                    let Some((_, text)) = short_text(&view(&state, host)) else { panic!("{state:?}") };
                    out.push(text.split_once(" — ").map(|x| x.1.to_string()).unwrap());
                }
            }
            assert!(out.iter().all(|t| *t == out[0]), "{out:?}");
            out.remove(0)
        };
        for (raw, plain) in [
            ("Arming is LAN-only: this room was opened with an online code.", "This room has an online code. Only a room on one Wi-Fi can have a backup."),
            ("Arming is refused while Bluetooth players are in the room (Kim).", "Kim joined by Bluetooth. A backup needs everyone on the same Wi-Fi."),
            ("Arming is refused while Bluetooth players are in the room (a joiner).", "Someone is joining by Bluetooth. A backup needs everyone on the same Wi-Fi."),
            ("Arming needs everyone signed in: Kim is not.", "Kim isn't signed in. Everyone in a protected room needs My Signet."),
            ("Arming needs everyone signed in: a joiner is not.", "Someone joining isn't signed in. Everyone in a protected room needs My Signet."),
            ("Arming is refused over a Bluetooth link.", "This phone joined by Bluetooth. A backup needs everyone on the same Wi-Fi."),
            ("Arming is LAN-only: Kim did not join over the local network.", "Kim isn't on the same Wi-Fi."),
            ("Arming is LAN-only: this device did not join over the local network.", "This phone isn't on the host's Wi-Fi."),
            ("Arming is only possible in the lobby.", "A room can only be protected in the lobby."),
            ("Arming is already in progress.", "The backup phone is already being set up."),
            ("This room is already armed.", "This room is already protected."),
            ("Arming needs a room that checks every player's persona.", "Only a room that checks who everyone is can be protected."),
            ("Kim did not arm within 5 s.", "Kim's phone didn't answer in time."),
            ("Kim did not consent within 5 s.", "Kim's phone didn't answer in time."),
            ("No capability ACK from Kim, Mo within 5 s.", "Kim, Mo's phone didn't answer in time."),
            ("Kim did not switch to the armed room within 5 s.", "Kim's phone didn't reconnect in time."),
            ("Kim left the lobby link but did not reconnect within 5 s.", "Kim's phone didn't reconnect in time."),
            ("Kim could not join the armed room: it closed", "Kim's phone couldn't reconnect."),
            ("The host cancelled arming.", "The host cancelled."),
            ("Arming needs a room opened on this phone's network.", "Only a room this phone hosts on its Wi-Fi can be protected."),
            ("A player joined while arming.", "A player joined while the backup phone was being set up."),
            ("The lobby did not settle for arming within 60 s.", "The lobby was busy. Try again."),
            ("The armed bundle does not fit (Size).", "The backup phone couldn't be set up."),
            ("Kim did not switch to the armed room within 5 s. Rejoining the lobby unarmed.", "Kim's phone didn't reconnect in time. Back in the lobby."),
            ("This phone can no longer take over (Closed).", "This phone can no longer take over."),
            // Plain already: kept as they are.
            ("You declined to be the backup.", "You declined to be the backup."),
            ("Kim left the room.", "Kim left the room."),
            ("Bluetooth stays off while the room has a backup.", "Bluetooth stays off while the room has a backup."),
        ] {
            let got = shown(raw);
            assert_eq!(got, plain, "{raw}");
            for word in ["arm", "LAN", "online code", "standby", "promot", "ACK", "local network"] {
                if word == "online code" && raw.contains("online code") {
                    continue;
                }
                assert!(!got.contains(word) || plain.contains(word), "{got}");
            }
        }
        // Who a protected room left out, on the host.
        let left_out = MigrationState::Armed {
            unprotected: vec!["Kim: Kim did not switch to the armed room within 5 s.".into()],
        };
        let (_, lines) = chip_lines(Tone::Good, "Protected", &match view(&left_out, true) { View::Chip { detail, .. } => detail, v => panic!("{v:?}") }, true);
        assert_eq!(lines, vec!["Not protected:".to_string(), "Kim: Kim's phone didn't reconnect in time.".to_string()]);
        // The paused card's catch-all.
        assert_eq!(
            view(&MigrationState::Paused { reason: "The room is paused (Invalid(\"x\"))".into() }, true),
            View::Card { title: "Room paused".into(), body: "The room is paused".into() }
        );
    }

    #[test]
    fn the_unprotected_list_names_players_and_shortens_when_long() {
        let (h, l) = chip_lines(Tone::Good, "Protected", &unprotected(2), true);
        assert_eq!((h.as_str(), l.len()), ("Protected", 3));
        assert!(l[1].starts_with("Player0:") && l[2].starts_with("Player1:"));
        let (_, l) = chip_lines(Tone::Good, "Protected", &unprotected(4), true);
        assert_eq!((l.len(), l[2].as_str()), (3, "and 3 more"));
        let (h, l) = chip_lines(Tone::Good, "Protected", &unprotected(2), false);
        assert_eq!((h.as_str(), l.len()), ("Protected · 2 not covered", 0));
    }

    #[test]
    fn the_host_strip_offers_protect_or_cancel_only_when_it_should() {
        let refused = MigrationState::Refused {
            reason: "Bluetooth stays off while the room has a backup.".into(),
        };
        let button = |s: &MigrationState, can| host_strip(s, can).and_then(|s| s.button);
        assert_eq!(button(&MigrationState::Idle, true), Some(Cluster::Protect));
        assert_eq!(
            button(&refused, true),
            Some(Cluster::Protect),
            "a refused host may try again"
        );
        assert_eq!(
            button(&MigrationState::Asking, false),
            Some(Cluster::Cancel)
        );
        assert_eq!(
            button(&MigrationState::Arming, false),
            Some(Cluster::Cancel)
        );
        assert_eq!(
            button(
                &MigrationState::Armed {
                    unprotected: vec![]
                },
                false
            ),
            None
        );
        assert_eq!(button(&MigrationState::Resumed, false), None);
        assert_eq!(
            host_strip(&MigrationState::Idle, false),
            None,
            "nothing to say, nothing to show"
        );
        // The common states are a pill that costs the lobby no room; the rest a strip.
        let pill = |s: &MigrationState, can| host_strip(s, can).is_some_and(|s| s.compact());
        assert!(
            pill(&MigrationState::Idle, true)
                && pill(&MigrationState::Resumed, false)
                && pill(
                    &MigrationState::Armed {
                        unprotected: vec![]
                    },
                    false
                )
        );
        assert!(
            !pill(&refused, true)
                && !pill(&MigrationState::Asking, false)
                && !pill(
                    &MigrationState::Armed {
                        unprotected: unprotected(1)
                    },
                    false
                )
        );
        assert_eq!(host_strip_height(&MigrationState::Idle, true, 328.0), 0.0);
        assert!(host_strip_height(&MigrationState::Asking, false, 328.0) > 40.0);
        // A protected room lists who was left out, by name and reason.
        let s = host_strip(
            &MigrationState::Armed {
                unprotected: vec!["Mo: late".into()],
            },
            false,
        )
        .unwrap();
        assert_eq!(
            (s.head.as_deref(), s.lines.as_slice()),
            (
                Some("Protected"),
                ["Not protected:".to_string(), "Mo: late".to_string()].as_slice()
            )
        );
    }

    #[test]
    fn the_disclosure_and_pick_rules_are_the_decided_ones() {
        assert_eq!(DISCLOSURE, "The backup phone receives the full game state, including hidden information, so it can take over if your phone drops out.");
        assert_eq!(DISCLOSURE_ASKED, "The backup phone receives the full game state, including hidden information, so it can take over if the host's phone drops out.");
        assert_eq!(KEEP_OPEN, "Keep Twang open while you're the backup — if it goes to the background the game pauses for everyone.");
        let seat = |slot: u8, bot: bool| LobbyPlayer {
            slot,
            name: format!("p{slot}"),
            style: Style::palette(slot),
            ready: false,
            link: LinkKind::Lan,
            rtt_ms: None,
            handicap: 10,
            bot,
        };
        let lobby = LobbyView {
            room_name: "r".into(),
            players: vec![
                seat(0, false),
                seat(1, false),
                seat(5, true),
                seat(2, false),
            ],
            pending: vec![],
            host_slot: Some(0),
        };
        let ids: Vec<Slot> = candidates(&lobby, 0).iter().map(|c| c.slot).collect();
        assert_eq!(ids, [1, 2], "seated humans other than the host; no bots");
        // A phone that is not the host's own seat (a promoted joiner) never asks itself.
        let ids: Vec<Slot> = candidates(&lobby, 1).iter().map(|c| c.slot).collect();
        assert_eq!(ids, [2]);
        assert_eq!(host_name(&lobby), "p0");
        assert_eq!(host_name(&LobbyView::default()), "The host");
    }

    // ── drawing and taps, headless ──

    fn context() -> egui::Context {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx
    }

    fn screen() -> Vec2 {
        Vec2::new(360.0, 640.0)
    }

    fn pass<R>(
        ctx: &egui::Context,
        screen: Vec2,
        events: Vec<Event>,
        time: f64,
        f: impl FnOnce(&egui::Context) -> R,
    ) -> (R, egui::FullOutput) {
        ctx.begin_pass(egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                Pos2::ZERO,
                egui::vec2(screen.x, screen.y),
            )),
            events,
            time: Some(time),
            ..Default::default()
        });
        let r = f(ctx);
        (r, ctx.end_pass())
    }

    /// Draw `f` once, tap where `target` says (it reads what that frame left), and give what `f` returned on any frame.
    fn tap<R: Clone>(
        target: impl Fn(&egui::Context) -> Pos2,
        f: impl Fn(&egui::Context) -> Option<R>,
    ) -> Option<R> {
        let ctx = context();
        let s = screen();
        let _ = pass(&ctx, s, vec![], 0.0, &f);
        let _ = pass(&ctx, s, vec![], 0.05, &f);
        let pos = target(&ctx);
        let button = |pressed| Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        let mut out = None;
        for (i, events) in [
            vec![Event::PointerMoved(pos)],
            vec![button(true)],
            vec![button(false)],
            vec![],
        ]
        .into_iter()
        .enumerate()
        {
            let (got, _) = pass(&ctx, s, events, 0.1 + i as f64 * 0.05, &f);
            out = out.or(got);
        }
        out
    }

    #[test]
    fn the_consent_buttons_answer_yes_and_no() {
        let at = |yes: bool| {
            move |ctx: &egui::Context| {
                let p = probe(ctx).expect("the prompt left its probe");
                if yes {
                    p.yes.center()
                } else {
                    p.no.center()
                }
            }
        };
        let f = |ctx: &egui::Context| consent_prompt(ctx, screen(), Insets::ZERO, "Mo");
        assert_eq!(tap(at(true), f), Some(true));
        assert_eq!(tap(at(false), f), Some(false));
        // A tap elsewhere on the card answers nothing.
        assert_eq!(
            tap(
                |ctx| probe(ctx).unwrap().card.center_top() + egui::vec2(0.0, 40.0),
                f
            ),
            None
        );
    }

    /// Where the lobby would draw the host's strip (or pill) in a 328 wide column.
    fn host_rect(state: &MigrationState, can: bool) -> Rect {
        match host_strip_height(state, can, 328.0) {
            h if h > 0.0 => Rect::from_min_size(Pos2::new(16.0, 200.0), egui::vec2(328.0, h)),
            _ => Rect::from_min_size(Pos2::new(174.0, 200.0), egui::vec2(PILL_W, PILL_H)),
        }
    }

    #[test]
    fn the_host_strip_buttons_report_protect_and_cancel() {
        let run = |state: MigrationState, can: bool, which: Cluster| {
            let rect = host_rect(&state, can);
            let tall = host_strip_height(&state, can, 328.0) > 0.0;
            let at = if tall {
                strip_button_rect(rect, which).center()
            } else {
                rect.center()
            };
            tap(
                move |_| at,
                move |ctx| {
                    let mut got = None;
                    widgets::screen_area(ctx, "t", |ui| {
                        got = draw_host_strip(ui, rect, &state, can)
                    });
                    got
                },
            )
        };
        // The pill, and the strip's own button after a refusal.
        assert_eq!(
            run(MigrationState::Idle, true, Cluster::Protect),
            Some(Cluster::Protect)
        );
        let refused = MigrationState::Refused {
            reason: "Arming is LAN-only: this room was opened with an online code.".into(),
        };
        assert_eq!(run(refused, true, Cluster::Protect), Some(Cluster::Protect));
        assert_eq!(
            run(MigrationState::Asking, false, Cluster::Cancel),
            Some(Cluster::Cancel)
        );
        assert_eq!(
            run(MigrationState::Arming, false, Cluster::Cancel),
            Some(Cluster::Cancel)
        );
        // Protected: a word, no button.
        assert_eq!(
            run(
                MigrationState::Armed {
                    unprotected: vec![]
                },
                false,
                Cluster::Protect
            ),
            None
        );
    }

    #[test]
    fn the_picker_lists_people_and_chooses_one() {
        let who = vec![
            Candidate {
                slot: 3,
                name: "Mo".into(),
                style: Style::palette(1),
            },
            Candidate {
                slot: 5,
                name: "Jo".into(),
                style: Style::palette(2),
            },
        ];
        let pick = |who: Vec<Candidate>, i: usize| {
            tap(
                move |ctx| {
                    probe(ctx)
                        .unwrap()
                        .choose
                        .get(i)
                        .map_or(Pos2::new(1.0, 1.0), |r| r.center())
                },
                move |ctx| backup_picker(ctx, screen(), Insets::ZERO, &who, &mut 0.0),
            )
        };
        assert_eq!(pick(who.clone(), 0), Some(Pick::Slot(3)));
        assert_eq!(pick(who.clone(), 1), Some(Pick::Slot(5)));
        assert_eq!(pick(vec![], 0), None, "nobody to choose");
        let close = tap(
            |ctx| probe(ctx).unwrap().no.center(),
            |ctx| backup_picker(ctx, screen(), Insets::ZERO, &[], &mut 0.0),
        );
        assert_eq!(close, Some(Pick::Close));
    }

    pub(super) fn text_rects(shape: &Shape, out: &mut Vec<(String, Rect)>) {
        match shape {
            Shape::Vec(v) => v.iter().for_each(|s| text_rects(s, out)),
            Shape::Text(t)
                if !t.galley.text().trim().is_empty() && t.opacity_factor > 0.05 => {
                    let r = t.galley.rect;
                    out.push((
                        t.galley.text().to_string(),
                        Rect::from_min_size(t.pos + r.min.to_vec2(), r.size()),
                    ));
                }
            _ => {}
        }
    }

    /// Fails on text outside `within`; how many texts it saw.
    fn check(out: &egui::FullOutput, within: Rect, what: &str) -> usize {
        let (mut bad, mut seen) = (Vec::new(), 0);
        for cs in &out.shapes {
            let mut texts = Vec::new();
            text_rects(&cs.shape, &mut texts);
            seen += texts.len();
            for (s, r) in texts {
                let r = r.intersect(cs.clip_rect);
                if r.is_negative() || r.width() <= 0.0 || r.height() <= 0.0 {
                    continue;
                }
                if !within.expand(1.0).contains_rect(r) {
                    bad.push((s, r));
                }
            }
        }
        assert!(bad.is_empty(), "{what}: text outside {within:?}: {bad:?}");
        seen
    }

    /// Every state, drawn every way, keeps its text inside its box (or the safe area) at the phone sizes.
    #[test]
    fn every_state_keeps_its_text_inside_the_safe_area() {
        let who: Vec<Candidate> = (0..7)
            .map(|i| Candidate {
                slot: i,
                name: "A very long player name indeed".into(),
                style: Style::palette(1),
            })
            .collect();
        let mut texts = 0;
        for (w, h, _) in PHONES {
            let screen = Vec2::new(w, h);
            for insets in [
                Insets::ZERO,
                Insets {
                    left: 34.0,
                    top: 28.0,
                    right: 0.0,
                    bottom: 20.0,
                },
            ] {
                let safe = safe(screen, insets);
                for state in states() {
                    let at = format!("{state:?} {w}x{h} {insets:?}");
                    for can in [true, false] {
                        // The host's strip or pill, where the lobby puts it.
                        let rect = host_rect(&state, can).translate(egui::vec2(0.0, safe.min.y));
                        let (_, out) = pass(&context(), screen, vec![], 1.0, |ctx| {
                            widgets::screen_area(ctx, "t", |ui| {
                                let _ = draw_host_strip(ui, rect, &state, can);
                            })
                        });
                        texts += check(&out, rect, &format!("strip {at} can={can}"));
                    }
                    // The joiner's line in the card, and the chip and card elsewhere.
                    let note =
                        Rect::from_min_max(Pos2::new(32.0, 300.0), Pos2::new(w - 32.0, 340.0));
                    let area = Rect::from_min_size(
                        Pos2::new(12.0, safe.min.y + 6.0),
                        egui::vec2(w - 24.0, 36.0),
                    );
                    for host in [true, false] {
                        let ctx = context();
                        let (_, out) = pass(&ctx, screen, vec![], 1.0, |ctx| {
                            let p = ctx.layer_painter(egui::LayerId::background());
                            if let Some((tone, text)) = short_text(&view(&state, host)) {
                                draw_note(&p, note, tone, &text);
                            }
                            status(ctx, &p, screen, area, &state, host);
                        });
                        let full = Rect::from_min_size(Pos2::ZERO, egui::vec2(w, h));
                        // Notes stay in their rect, the chip and card in the screen.
                        texts += check(
                            &out,
                            full.shrink2(egui::vec2(8.0, 0.0)),
                            &format!("status {at} host={host}"),
                        );
                        if let Some((tone, text)) = short_text(&view(&state, host)) {
                            let (_, out) = pass(&context(), screen, vec![], 1.0, |ctx| {
                                draw_note(
                                    &ctx.layer_painter(egui::LayerId::background()),
                                    note,
                                    tone,
                                    &text,
                                )
                            });
                            texts += check(&out, note, &format!("note {at}"));
                        }
                    }
                }
                let (_, out) = pass(&context(), screen, vec![], 1.0, |ctx| {
                    let _ = consent_prompt(ctx, screen, insets, "A host with a rather long name");
                });
                texts += check(&out, safe, "consent prompt");
                let (_, out) = pass(&context(), screen, vec![], 1.0, |ctx| {
                    let _ = backup_picker(ctx, screen, insets, &who, &mut 0.0);
                });
                texts += check(&out, safe, "picker");
                let (_, out) = pass(&context(), screen, vec![], 1.0, |ctx| {
                    let _ = backup_picker(ctx, screen, insets, &[], &mut 0.0);
                });
                texts += check(&out, safe, "empty picker");
                let lines = [
                    NEARBY_ONLY.to_string(),
                    REJOIN.to_string(),
                    not_on_wifi(&["A very long player name indeed".into(), "Mo".into()]),
                    BLUETOOTH_OFF.to_string(),
                ];
                let (_, out) = pass(&context(), screen, vec![], 1.0, |ctx| {
                    let _ = nearby_sheet(ctx, screen, insets, &lines);
                });
                texts += check(&out, safe, "protect sheet");
            }
        }
        assert!(texts > 200, "the test saw {texts} texts: it is not drawing");
    }
}

#[cfg(test)]
mod engine_tests {
    //! The screens over real QUIC loopback: a host and two joiners in a LAN
    //! room, the host and one joiner behind the real lobby screen in an
    //! `Engine`. The host picks a backup on the strip and the picker; the
    //! backup answers on the prompt; Cancel and Back work.
    use super::*;
    use crate::audio::Audio;
    use crate::cli::Options;
    use crate::engine::Engine;
    use crate::haptics::NoHaptics;
    use crate::online::host_link::HostLink;
    use crate::online::persona::{unix_now, APP_ID};
    use crate::online::session::{ArmingSetup, BackgroundSlot, OnlineMatch};
    use crate::platform::data_dir::Profile;
    use crate::ui::screens::lobby::{LobbyAction, LobbyScreen};
    use crate::ui::screens::test_support::online;
    use crate::ui::screens::Transition;
    use decented_net::{Identity, NetConfig, RoomInfo};
    use decented_signet::relay::FakeNetwork;
    use nostr::Keys;
    use std::time::{Duration, Instant};
    use twang_core::Tunables;
    use twang_session::net::QuicClient;
    use twang_session::{ClientPhase, PeerPersona};

    const SIZE: (f32, f32) = (450.0, 900.0);

    fn approved() -> Identity {
        let persona = Keys::generate();
        let runtime = Identity::ephemeral();
        let event = decented_signet::attestation::unsigned_attestation(
            APP_ID,
            &persona.public_key(),
            &nostr::PublicKey::from_byte_array(runtime.pubkey().to_bytes()),
            unix_now(),
        )
        .sign_with_keys(&persona)
        .unwrap();
        runtime.with_attestation(serde_json::to_string(&event).unwrap())
    }

    fn lan_cfg() -> NetConfig {
        NetConfig::new(
            std::env::temp_dir().join(format!("twang-app-migration-ui-{}", std::process::id())),
            APP_ID,
        )
        .lan_only()
    }

    fn setup(cfg: &NetConfig, id: &Identity) -> ArmingSetup {
        ArmingSetup {
            cfg: cfg.clone(),
            identity: id.clone(),
            background: BackgroundSlot::default(),
        }
    }

    fn is_armed(s: &MigrationState) -> bool {
        matches!(s, MigrationState::Armed { unprotected } if unprotected.is_empty())
    }

    fn engine(l: LobbyScreen, tag: &str) -> Engine {
        let o = online(tag, &FakeNetwork::new(), None);
        let dir = o.net_config().data_dir.clone();
        Engine::new(
            Box::new(l),
            Audio::silent(),
            Box::new(NoHaptics::default()),
            Profile {
                onboarded: true,
                ..Profile::default()
            },
            dir,
            Options::default(),
            o,
        )
    }

    struct Rig {
        host: Engine,
        backup: Engine,
        other: OnlineMatch,
        start: Instant,
        code: String,
    }

    impl Rig {
        /// The phone host, "Backup" and "Other", seated in a LAN room; the host and Backup are behind the lobby screen.
        fn new(tag: &str) -> Rig {
            let cfg = lan_cfg();
            let host_id = approved();
            let link = HostLink::new(decented_net::host(
                &cfg,
                &host_id,
                RoomInfo {
                    name: "Ui".into(),
                    max_players: 8,
                },
            ));
            let own = PeerPersona {
                pubkey: host_id.pubkey().to_bytes(),
                attestation: host_id.attestation().map(str::to_owned),
                inbox_relays: vec![],
            };
            let mut host = OnlineMatch::host(
                link.clone(),
                own,
                host_id.keys(),
                "Ui",
                "Host",
                Style::palette(0),
                Tunables::default(),
            );
            host.enable_migration(setup(&cfg, &host_id));
            let t = Instant::now();
            while !link.is_ready() {
                let _ = host.advance(0.0);
                assert!(
                    t.elapsed() < Duration::from_secs(10),
                    "the room never opened: {:?}",
                    link.failure()
                );
                std::thread::sleep(Duration::from_millis(2));
            }
            let addr =
                std::net::SocketAddr::from(([127, 0, 0, 1], link.local_addr().unwrap().port()));
            let (token, code) = (link.lan_token().unwrap(), link.code().unwrap());
            let join = |name: &str, colour: u8| {
                let id = approved();
                let quic = QuicClient::new(decented_net::join_addr(&cfg, &id, addr, &token));
                OnlineMatch::join_quic(
                    quic,
                    name,
                    Style::palette(colour),
                    id.keys(),
                    setup(&cfg, &id),
                    Some(code.as_str()),
                    Some((addr, token.clone())),
                )
            };
            let (mut backup, mut other) = (join("Backup", 1), join("Other", 2));
            let all = |what: &str,
                       done: &dyn Fn(&OnlineMatch, &OnlineMatch, &OnlineMatch) -> bool,
                       confirm: bool,
                       host: &mut OnlineMatch,
                       b: &mut OnlineMatch,
                       o: &mut OnlineMatch| {
                while !done(host, b, o) {
                    for m in [&mut *host, &mut *b, &mut *o] {
                        let _ = m.advance(0.0);
                    }
                    if confirm {
                        continue;
                    }
                    assert!(t.elapsed() < Duration::from_secs(20), "timed out: {what}");
                    std::thread::sleep(Duration::from_millis(2));
                }
            };
            all(
                "both joiners asked to confirm the host",
                &|_, b, o| {
                    [b, o]
                        .iter()
                        .all(|c| matches!(c.me().phase(), ClientPhase::ConfirmHost(_)))
                },
                false,
                &mut host,
                &mut backup,
                &mut other,
            );
            for c in [&mut backup, &mut other] {
                c.client_command(|client| client.confirm_host());
            }
            all(
                "everyone seated",
                &|h, b, o| {
                    h.lobby().is_some_and(|l| l.players.len() == 3)
                        && [b, o].iter().all(|c| {
                            matches!(c.me().phase(), ClientPhase::Lobby)
                                && c.me().my_slot().is_some()
                        })
                },
                false,
                &mut host,
                &mut backup,
                &mut other,
            );
            Rig {
                host: engine(LobbyScreen::with(host), &format!("{tag}-host")),
                backup: engine(LobbyScreen::joined(backup), &format!("{tag}-backup")),
                other,
                start: t,
                code,
            }
        }

        /// Ask the backup and answer yes on its prompt: every phone armed.
        fn arm(&mut self) {
            let slot = self.backup_slot();
            self.host.with_screen::<LobbyScreen>(|l, ctx| {
                l.act(LobbyAction::ChooseBackup(slot), ctx);
                Transition::None
            });
            self.until("the backup is asked", |r| {
                r.state_of(false) == MigrationState::ConsentRequested
            });
            for _ in 0..5 {
                self.step();
            }
            let p = probe(&self.backup.egui).expect("the prompt is up");
            Self::tap(&mut self.backup, p.yes.center());
            self.until("every phone armed", |r| {
                is_armed(&r.state_of(true))
                    && is_armed(&r.state_of(false))
                    && is_armed(&r.other.migration_state())
            });
        }

        fn frame(e: &mut Engine) {
            e.frame(
                1.0 / 60.0,
                Vec2::new(SIZE.0, SIZE.1),
                1.0,
                egui::RawInput::default(),
            );
        }

        /// One frame of every phone.
        fn step(&mut self) {
            Self::frame(&mut self.host);
            Self::frame(&mut self.backup);
            let _ = self.other.advance(0.0);
            std::thread::sleep(Duration::from_millis(2));
        }

        fn until(&mut self, what: &str, cond: impl Fn(&mut Rig) -> bool) {
            while !cond(self) {
                self.step();
                assert!(
                    self.start.elapsed() < Duration::from_secs(40),
                    "timed out: {what}; host {:?} backup {:?} other {:?}",
                    self.state_of(true),
                    self.state_of(false),
                    self.other.migration_state()
                );
            }
        }

        fn state_of(&mut self, host: bool) -> MigrationState {
            let mut s = MigrationState::Idle;
            let e = if host {
                &mut self.host
            } else {
                &mut self.backup
            };
            e.with_screen::<LobbyScreen>(|l, _| {
                s = l.session().map(|m| m.migration_state()).unwrap_or_default();
                Transition::None
            });
            s
        }

        /// A tap on `e` at `pos`: move, press, release, settle.
        fn tap(e: &mut Engine, pos: egui::Pos2) {
            for events in [
                vec![egui::Event::PointerMoved(pos)],
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                }],
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                }],
                vec![],
            ] {
                e.frame(
                    1.0 / 60.0,
                    Vec2::new(SIZE.0, SIZE.1),
                    1.0,
                    egui::RawInput {
                        events,
                        ..Default::default()
                    },
                );
            }
        }

        fn backup_slot(&mut self) -> Slot {
            let mut slot = 0;
            self.host.with_screen::<LobbyScreen>(|l, _| {
                slot = l
                    .session()
                    .unwrap()
                    .lobby()
                    .unwrap()
                    .players
                    .iter()
                    .find(|p| p.name == "Backup")
                    .unwrap()
                    .slot;
                Transition::None
            });
            slot
        }

        fn strip(&mut self) -> egui::Rect {
            Self::frame(&mut self.host);
            self.host
                .egui
                .data(|d| {
                    d.get_temp::<crate::ui::screens::lobby::LobbyProbe>(egui::Id::new(
                        crate::ui::screens::lobby::LOBBY_PROBE_ID,
                    ))
                })
                .expect("the lobby's probe")
                .strip
        }
    }

    /// With the test setting off (the default) the host's lobby has no
    /// "Protect this room" button, and nothing takes its place; turning the
    /// setting on brings it back.
    #[test]
    fn the_hosts_lobby_has_no_protect_button_until_the_test_setting_is_on() {
        let mut r = Rig::new("hidden");
        assert!(!r.host.profile.show_protect, "off by default");
        for _ in 0..30 {
            r.step();
        }
        assert_eq!(r.state_of(true), MigrationState::Idle);
        let none = r.strip();
        assert!(
            none.width() <= 0.0 && none.height() <= 0.0,
            "no pill, no gap: {none:?}"
        );
        r.host.profile.show_protect = true;
        let pill = r.strip();
        assert!(pill.width() > 0.0, "the setting brings the pill back");
        Rig::tap(&mut r.host, pill.center());
        assert!(probe(&r.host.egui).is_some(), "and it opens the picker");
    }

    /// The host presses "Protect this room", picks the one named Backup on the
    /// picker, sees Cancel while it waits, and presses it: the backup's
    /// question goes away and nothing is armed.
    #[test]
    fn the_hosts_buttons_protect_pick_and_cancel() {
        let mut r = Rig::new("buttons");
        // The test setting (developer panel) shows the button.
        r.host.profile.show_protect = true;
        for _ in 0..30 {
            r.step();
        }
        assert_eq!(r.state_of(true), MigrationState::Idle);
        let pill = r.strip();
        assert!(pill.width() > 0.0, "the host has a Protect this room pill");
        // The pill opens the picker; nothing is asked yet.
        Rig::tap(&mut r.host, pill.center());
        let probe = probe(&r.host.egui).expect("the picker is up");
        assert_eq!(r.state_of(true), MigrationState::Idle);
        assert_eq!(
            probe.choose.len(),
            2,
            "the two seated guests, no host and no bots"
        );
        // Choosing the first calls choose_backup: that person's phone is asked.
        Rig::tap(&mut r.host, probe.choose[0].center());
        assert!(
            matches!(r.state_of(true), MigrationState::Asking),
            "{:?}",
            r.state_of(true)
        );
        let asked = |r: &mut Rig| {
            r.state_of(false) == MigrationState::ConsentRequested
                || r.other.migration_state() == MigrationState::ConsentRequested
        };
        r.until("a phone is asked", |r| asked(r));
        // While it waits the strip shows Cancel; pressing it stops the attempt.
        let strip = r.strip();
        assert!(strip.height() > 40.0, "the progress strip: {strip:?}");
        Rig::tap(
            &mut r.host,
            strip_button_rect(strip, Cluster::Cancel).center(),
        );
        r.until("the attempt stops", |r| {
            !matches!(
                r.state_of(true),
                MigrationState::Asking | MigrationState::Arming
            )
        });
        let host = r.state_of(true);
        assert!(
            matches!(&host, MigrationState::Refused { reason } | MigrationState::Unprotected { reason } if reason.contains("cancel")),
            "{host:?}"
        );
        r.until("nobody is asked any more", |r| !asked(r));
    }

    /// The backup's person has the invite sheet open when asked: the question
    /// comes before it, and "Be the backup" arms every phone.
    #[test]
    fn the_consent_prompt_comes_to_the_front_and_be_the_backup_arms() {
        let mut r = Rig::new("yes");
        r.backup.with_screen::<LobbyScreen>(|l, _| {
            l.sheet_open = true;
            Transition::None
        });
        for _ in 0..10 {
            r.step();
        }
        let slot = r.backup_slot();
        r.host.with_screen::<LobbyScreen>(|l, ctx| {
            l.act(LobbyAction::ChooseBackup(slot), ctx);
            Transition::None
        });
        r.until("the backup is asked", |r| {
            r.state_of(false) == MigrationState::ConsentRequested
        });
        for _ in 0..10 {
            r.step();
        }
        let mut sheet = true;
        r.backup.with_screen::<LobbyScreen>(|l, _| {
            sheet = l.sheet_open;
            Transition::None
        });
        assert!(!sheet, "the sheet gave way to the question");
        let p = probe(&r.backup.egui).expect("the prompt is up");
        Rig::tap(&mut r.backup, p.yes.center());
        r.until("every phone armed", |r| {
            is_armed(&r.state_of(true))
                && is_armed(&r.state_of(false))
                && is_armed(&r.other.migration_state())
        });
        // Protected: the host's pill says so, and the backup's lobby card says it in a line
        // that touches no other text, at phone sizes.
        let pill = r.strip();
        assert!(pill.width() > 0.0);
        for (w, h) in [(320.0, 568.0), (360.0, 780.0), (450.0, 900.0)] {
            r.backup.opts.size = (w, h);
            let mut out = None;
            for _ in 0..3 {
                out = Some(r.backup.frame(
                    1.0 / 60.0,
                    Vec2::new(w, h),
                    1.0,
                    egui::RawInput::default(),
                ));
            }
            let mut texts = Vec::new();
            for cs in &out.unwrap().egui.shapes {
                tests::text_rects(&cs.shape, &mut texts);
            }
            let (_, line) = texts
                .iter()
                .find(|(s, _)| s == "Protected")
                .unwrap_or_else(|| {
                    panic!(
                        "{w} dp: no Protected line among {:?}",
                        texts.iter().map(|t| &t.0).collect::<Vec<_>>()
                    )
                });
            for (s, other) in &texts {
                let core = |r: Rect| r.shrink2(egui::vec2(1.0, r.height() * 0.17));
                assert!(
                    s == "Protected" || !core(*line).intersects(core(*other)),
                    "{w} dp: {s:?} {other:?} overlaps the Protected line {line:?}"
                );
            }
            assert!(line.min.x >= 0.0 && line.max.x <= w);
        }
    }

    /// The host drops out of an armed room: the backup takes over, and its lobby (which has no
    /// link of its own to read the room code from) shows the room's code.
    #[test]
    fn a_promoted_backup_shows_the_room_code() {
        let mut r = Rig::new("promoted");
        let code_of = |r: &mut Rig| {
            let mut c = None;
            r.backup.with_screen::<LobbyScreen>(|l, _| {
                c = l.code();
                Transition::None
            });
            c
        };
        assert_eq!(code_of(&mut r), None, "a joiner shows no code");
        r.arm();
        // The host is never advanced again: its phone is gone.
        let t = Instant::now();
        while !matches!(
            r.state_of(false),
            MigrationState::Resumed | MigrationState::UnprotectedAfterTakeover
        ) {
            Rig::frame(&mut r.backup);
            let _ = r.other.advance(0.0);
            assert!(
                t.elapsed() < Duration::from_secs(30),
                "the backup never took over: {:?}",
                r.state_of(false)
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            code_of(&mut r),
            Some(r.code.clone()),
            "the promoted phone shows the room's code"
        );
        // Drawn on the code card, in the host's grouping.
        let out = r.backup.frame(
            1.0 / 60.0,
            Vec2::new(SIZE.0, SIZE.1),
            1.0,
            egui::RawInput::default(),
        );
        let mut texts = Vec::new();
        for cs in &out.egui.shapes {
            tests::text_rects(&cs.shape, &mut texts);
        }
        let shown = decented_net::room::display_code(&r.code);
        assert!(
            texts.iter().any(|(s, _)| *s == shown),
            "{shown:?} among {:?}",
            texts.iter().map(|t| &t.0).collect::<Vec<_>>()
        );
    }

    /// Back on the question is "No thanks": the host is told no and nothing arms.
    #[test]
    fn back_on_the_consent_prompt_is_no_thanks() {
        let mut r = Rig::new("no");
        let slot = r.backup_slot();
        r.host.with_screen::<LobbyScreen>(|l, ctx| {
            l.act(LobbyAction::ChooseBackup(slot), ctx);
            Transition::None
        });
        r.until("the backup is asked", |r| {
            r.state_of(false) == MigrationState::ConsentRequested
        });
        r.backup.request_back();
        r.until("the host is told no", |r| {
            r.state_of(false) != MigrationState::ConsentRequested
                && matches!(
                    r.state_of(true),
                    MigrationState::Refused { .. } | MigrationState::Unprotected { .. }
                )
        });
        assert!(!is_armed(&r.state_of(true)) && !is_armed(&r.state_of(false)));
        // The lobby is still there, not left.
        let mut in_lobby = false;
        r.backup.with_screen::<LobbyScreen>(|_, _| {
            in_lobby = true;
            Transition::None
        });
        assert!(in_lobby);
    }

    /// The room HOST GAME opens has an online code (relays). A phone on the
    /// same Wi-Fi joins it; the host presses Protect and picks that phone.
    fn online_host_engine(tag: &str) -> Engine {
        let net = FakeNetwork::new();
        let mut o = online(tag, &net, Some("Hosty"));
        assert!(o.sign_in_blocking(Duration::from_secs(10)), "fake sign-in");
        o.offline_net = false;
        let dir = o.net_config().data_dir.clone();
        let mut e = Engine::new(
            Box::new(crate::ui::screens::home::HomeScreen::new()),
            Audio::silent(),
            Box::new(NoHaptics::default()),
            Profile {
                onboarded: true,
                ..Profile::default()
            },
            dir,
            Options::default(),
            o,
        );
        assert!(e.with_screen::<crate::ui::screens::home::HomeScreen>(|_, ctx| LobbyScreen::host(ctx)));
        e
    }

    fn lobby_link(e: &mut Engine) -> HostLink {
        let mut out = None;
        e.with_screen::<LobbyScreen>(|l, _| {
            out = l.session().and_then(|m| m.link()).cloned();
            Transition::None
        });
        out.expect("a hosted lobby")
    }

    fn host_state(e: &mut Engine) -> MigrationState {
        let mut s = MigrationState::Idle;
        e.with_screen::<LobbyScreen>(|l, _| {
            s = l.session().map(|m| m.migration_state()).unwrap_or_default();
            Transition::None
        });
        s
    }

    /// A phone on the Wi-Fi joins `link`'s room as "Backup" and is seated.
    fn join_seated(host: &mut Engine, link: &HostLink) -> OnlineMatch {
        let t = Instant::now();
        while !link.is_ready() {
            Rig::frame(host);
            assert!(t.elapsed() < Duration::from_secs(15), "the room never opened: {:?}", link.failure());
            std::thread::sleep(Duration::from_millis(2));
        }
        let cfg = lan_cfg();
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], link.local_addr().unwrap().port()));
        let token = link.lan_token().unwrap();
        let id = approved();
        let mut b = OnlineMatch::join_quic(
            QuicClient::new(decented_net::join_addr(&cfg, &id, addr, &token)),
            "Backup",
            Style::palette(1),
            id.keys(),
            setup(&cfg, &id),
            link.code().as_deref(),
            Some((addr, token.clone())),
        );
        let mut confirmed = false;
        loop {
            Rig::frame(host);
            let _ = b.advance(0.0);
            if !confirmed && matches!(b.me().phase(), ClientPhase::ConfirmHost(_)) {
                b.client_command(|client| client.confirm_host());
                confirmed = true;
            }
            if confirmed && matches!(b.me().phase(), ClientPhase::Lobby) && b.me().my_slot().is_some() {
                break;
            }
            assert!(t.elapsed() < Duration::from_secs(30), "Backup never got a seat: {:?}", b.me().phase());
            std::thread::sleep(Duration::from_millis(2));
        }
        b
    }

    fn slot_named(e: &mut Engine, name: &str) -> Slot {
        let mut slot = None;
        e.with_screen::<LobbyScreen>(|l, _| {
            slot = l.session().and_then(|m| m.lobby()).and_then(|v| v.players.iter().find(|p| p.name == name).map(|p| p.slot));
            Transition::None
        });
        slot.expect("seated on the host")
    }

    #[test]
    fn protect_works_from_the_room_host_game_opens() {
        let mut host = online_host_engine("protect-online");
        let link = lobby_link(&mut host);
        assert!(link.relays().1 > 0, "HOST GAME's room has an online code");
        host.with_screen::<LobbyScreen>(|l, ctx| l.act(LobbyAction::BotAdd, ctx));
        let mut early = join_seated(&mut host, &link);
        // Protect asks first: the room has to leave its online code.
        host.with_screen::<LobbyScreen>(|l, ctx| l.act(LobbyAction::Protect, ctx));
        let mut lines = Vec::new();
        host.with_screen::<LobbyScreen>(|l, _| {
            assert!(l.protect_sheet_open() && !l.picker_open(), "the sheet, not the picker");
            lines = l.protect_sheet_lines();
            Transition::None
        });
        assert_eq!(lines, vec![NEARBY_ONLY.to_string(), REJOIN.to_string()], "Backup came over the LAN");
        Rig::frame(&mut host);
        let p = probe(&host.egui).expect("the sheet is up");
        // Not now changes nothing.
        Rig::tap(&mut host, p.no.center());
        host.with_screen::<LobbyScreen>(|l, _| {
            assert!(!l.protect_sheet_open() && !l.picker_open() && l.has_online_code());
            assert!(!l.nearby_only(), "the online room shows its code");
            Transition::None
        });
        // Protect: the room reopens nearby-only, with its bot, and the picker opens.
        host.with_screen::<LobbyScreen>(|l, ctx| l.act(LobbyAction::Protect, ctx));
        Rig::frame(&mut host);
        let p = probe(&host.egui).expect("the sheet is up");
        Rig::tap(&mut host, p.yes.center());
        let link = lobby_link(&mut host);
        assert_eq!(link.relays().1, 0, "no online code any more");
        host.with_screen::<LobbyScreen>(|l, _| {
            assert!(!l.protect_sheet_open() && l.picker_open(), "on to the backup choice");
            assert_eq!(l.session().unwrap().bots(), 1, "the bot came along");
            Transition::None
        });
        // The phone in the old room lost it: it rejoins as a new phone would.
        let _ = early.advance(0.0);
        drop(early);
        // It joins the new room from Nearby, shows in the picker, and is asked.
        let mut backup = join_seated(&mut host, &link);
        host.with_screen::<LobbyScreen>(|l, _| {
            assert!(l.nearby_only(), "the reopened room offers no code, QR or invites");
            Transition::None
        });
        Rig::frame(&mut host);
        Rig::frame(&mut host);
        let p = probe(&host.egui).expect("the picker is up");
        assert_eq!(p.choose.len(), 1, "Backup can be chosen");
        let slot = slot_named(&mut host, "Backup");
        host.with_screen::<LobbyScreen>(|l, ctx| l.act(LobbyAction::ChooseBackup(slot), ctx));
        for _ in 0..5 {
            Rig::frame(&mut host);
            let _ = backup.advance(0.0);
        }
        let s = host_state(&mut host);
        assert!(matches!(s, MigrationState::Asking), "{s:?}");
    }
}
