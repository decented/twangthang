//! Results: podium (1st–3rd), per-player stats, a big Ready? toggle for
//! everyone and Leave. When all are ready a synchronised 3-2-1 overlays the screen and
//! the next match starts at its end. The online host can also press and
//! hold the big button for a second to start the next match now, ready or not. An online host also has "Back to lobby": everyone stays connected, and the
//! room code and LAN beacon open again for new players.
//!
//! Names follow `ui::who`: a player who is one of my contacts and is
//! `Present` in the room with a verified attestation is my label for them with
//! the verified tick and tier; everyone else is the name they typed, plain.

use super::game::GameScreen;
use super::home::HomeScreen;
use super::lobby::LobbyScreen;
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::haptics::Pulse;
use crate::cli::Options;
use crate::game::{MatchDriver, StyledRoster};
use crate::ui::screens::notice::NoticeScreen;
use twang_session::{ClientPhase, SessionEvent};
use crate::platform::Rect;
use crate::render::color::{self, Rgba, StyleColors};
use crate::render::Canvas;
use crate::ui::widgets::{self, rect_cs, ButtonStyle};
use crate::ui::hold::{self, Hold, HoldOut};
use crate::ui::theme;
use crate::ui::who::{self, tier_badge, Shown};
use crate::online::session::{CommandKey, CommandKind, Seat};
use decented_signet::Contact;
use egui::{Align2, Pos2};
use twang_core::Vec2;
use twang_session::proto::PlayerResult;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResultsAction {
    /// Toggle "ready for a rematch" (during the 3-2-1 it reads "Not ready" and only ever cancels it).
    Ready,
    /// Online host, button held for a second: start the next match now with everyone seated.
    ForceStart,
    /// Online host: back to the lobby with everyone (new players may join).
    BackToLobby,
    Leave,
    /// Accept the newest invite (leaves this match).
    AcceptInvite,
    DismissInvite,
}

pub struct ResultsScreen {
    m: Option<MatchDriver>,
    roster: StyledRoster,
    toast: Option<(String, f32)>,
    opts: Options,
    standings: Vec<PlayerResult>,
    winner: Option<u8>,
    me: u8,
    t: f32,
    /// Online: a first system Back arms; a second one leaves.
    back_arm: super::BackArm,
    /// My contacts, for naming the players (refreshed every couple of seconds).
    contacts: Vec<Contact>,
    contacts_t: f32,
    /// The rematch 3-2-1 number last beeped, and the countdown it belongs to
    /// (its end time changes when the host restarts it).
    last_beat: Option<u64>,
    last_end: Option<u64>,
    /// The next match began at the end of this screen's 3-2-1: the game screen opens on GO!.
    go: bool,
    /// Holds back the card for a short wait for the backup.
    mig_delay: super::migration::BehindDelay,
    /// Seconds during which further Ready taps are ignored (a double tap is one tap).
    tap_lock: f32,
    /// Online host: the big button's press-and-hold (a tap readies, a second's hold starts the match now).
    hold: Hold,
    /// How far the table is scrolled (points; only a very short screen scrolls it).
    scroll: f32,
}

/// After a Ready tap, further taps are ignored for this long (seconds).
pub const TAP_LOCK_SECS: f32 = 0.4;

/// How to name each standing. `seat_of` is the session's verdict on the
/// seat (`Present` only when proven in this room with a verified attestation).
/// My own row is just my name; no seat is a contact without being `Present`.
pub fn result_names(standings: &[PlayerResult], me: u8, seat_of: impl Fn(u8) -> Seat, contacts: &[Contact]) -> Vec<Shown> {
    standings
        .iter()
        .map(|pl| if pl.slot == me { Shown::plain(&pl.name) } else { who::shown(&pl.name, &seat_of(pl.slot), contacts) })
        .collect()
}

/// Why the winner won, when the match ended only because every other player left (their
/// connection dropped while they were still in it) and not because they were outplayed:
/// "<name> left the game — you win" for one, "Everyone else left — you win" for two or more.
/// `None` on a loser's screen, with no winner, and whenever any other player was shot out
/// or fell to an own goal. `names` runs parallel to `standings` (see [`result_names`]).
pub fn left_note(me: u8, winner: Option<u8>, standings: &[PlayerResult], names: &[Shown]) -> Option<String> {
    if winner != Some(me) {
        return None;
    }
    let others: Vec<usize> = (0..standings.len()).filter(|&i| standings[i].slot != me).collect();
    if others.is_empty() || !others.iter().all(|&i| standings[i].left()) {
        return None;
    }
    match others[..] {
        [i] => {
            let name = names.get(i).map(|n| n.name.as_str()).unwrap_or(&standings[i].name);
            Some(format!("{name} left the game — you win"))
        }
        _ => Some("Everyone else left — you win".to_string()),
    }
}

/// The line under the title, centred on `y`, kept inside the screen's side margins (a long
/// name shrinks, then is cut). Returns the rect it covers.
fn draw_sub(p: &egui::Painter, w: f32, y: f32, text: &str) -> egui::Rect {
    let (font, text) = widgets::fit_line(p, text, theme::ui_medium, 14.0, 11.0, w - 24.0);
    p.text(Pos2::new(w * 0.5, y), Align2::CENTER_CENTER, text, font, theme::TEXT_DIM)
}

struct Layout {
    title_y: f32,
    podium: [Rect; 3],
    table_top: f32,
    row_h: f32,
    /// Height of the window the rows show in: all of them, unless the screen is so short that the table scrolls.
    table_h: f32,
    /// How far the rows can scroll inside that window (0 when they all fit).
    max_scroll: f32,
    /// The big Ready? / Not ready toggle.
    ready: Rect,
    leave: Rect,
    /// False on a screen too short for the podium (the table has the room).
    show_podium: bool,
    /// Online host only (shares the bottom row with Leave).
    lobby: Rect,
}

impl ResultsScreen {
    pub fn new(m: MatchDriver, roster: StyledRoster, opts: Options) -> ResultsScreen {
        let r = m.me().results().cloned();
        let me = m.my_slot();
        ResultsScreen {
            standings: r.as_ref().map(|r| r.standings.clone()).unwrap_or_default(),
            winner: r.and_then(|r| r.winner),
            m: Some(m),
            roster,
            toast: None,
            opts,
            me,
            t: 0.0,
            back_arm: Default::default(),
            contacts: Vec::new(),
            contacts_t: f32::MAX,
            last_beat: None,
            last_end: None,
            go: false,
            mig_delay: Default::default(),
            tap_lock: 0.0,
            hold: Hold::default(),
            scroll: 0.0,
        }
    }

    /// Screenshot-only: gives the standings a kill shot each way so the OUT column
    /// shows both marks (the autoplay match need not produce them). Returns whether
    /// the standings already carried marks (so this changed nothing).
    pub(crate) fn demo_out_by(&mut self) -> bool {
        let me = self.me;
        if self.standings.iter().any(|r| r.out_by.is_some()) {
            return true;
        }
        let others: Vec<u8> = self.standings.iter().map(|r| r.slot).filter(|&s| s != me).collect();
        let Some(&first) = others.first() else { return true };
        let second = others.get(1).copied().unwrap_or(first);
        for r in &mut self.standings {
            if r.slot == first {
                r.out_by = Some(me);
            } else if r.slot == me {
                r.out_by = Some(second);
            }
        }
        false
    }

    /// The standings' names as drawn.
    pub fn names(&self) -> Vec<Shown> {
        let online = self.m.as_ref().and_then(|m| m.online());
        result_names(&self.standings, self.me, |slot| online.map_or(Seat::Unproven, |o| o.seat(slot)), &self.contacts)
    }

    /// Milliseconds left on the rematch 3-2-1 (everyone is ready), if it runs.
    pub fn countdown_ms(&self) -> Option<u64> {
        self.m.as_ref().and_then(|m| m.me().rematch_countdown_ms(m.now()))
    }

    /// Who is ready, from the host's roster (slot, ready).
    fn ready_of(&self, slot: u8) -> bool {
        self.m.as_ref().and_then(|m| m.me().lobby()).is_some_and(|l| l.players.iter().any(|p| p.slot == slot && p.ready))
    }

    /// The seated players (not me) who are not ready yet, from the host's roster.
    fn not_ready_names(&self) -> Vec<String> {
        let me = self.me;
        self.m.as_ref().and_then(|m| m.me().lobby()).map(|l| l.players.iter().filter(|p| p.slot != me && !p.ready).map(|p| who::plain(&p.name)).collect()).unwrap_or_default()
    }

    /// How many players the host's roster holds (me included).
    fn player_count(&self) -> usize {
        self.m.as_ref().and_then(|m| m.me().lobby()).map_or(0, |l| l.players.len())
    }

    pub fn is_ready(&self) -> bool {
        self.m.as_ref().is_some_and(|m| m.me().is_ready())
    }

    /// Button handling. Invite actions need the services: see [`Self::act_in`].
    pub fn act(&mut self, a: ResultsAction) -> Transition {
        match a {
            ResultsAction::Leave => {
                if let Some(mut m) = self.m.take() {
                    m.leave();
                }
                Transition::To(Box::new(HomeScreen::new()))
            }
            ResultsAction::Ready => {
                if self.tap_lock > 0.0 {
                    return Transition::None;
                }
                if let Some(m) = self.m.as_mut() {
                    // While the 3-2-1 runs the button only ever cancels: a second tap on a label that
                    // has not caught up with the first one must not ready the player again.
                    let counting = m.me().rematch_countdown_ms(m.now()).is_some();
                    let r = if counting { false } else { !m.me().is_ready() };
                    m.client_command_as(CommandKind::Tap(Some(CommandKey::Ready)), move |client| {
                        client.set_ready(r)
                    });
                    self.tap_lock = TAP_LOCK_SECS;
                }
                Transition::None
            }
            ResultsAction::ForceStart => {
                if let Some(o) = self.m.as_mut().and_then(|m| m.online_mut()) {
                    if let Err(e) = o.start() {
                        let msg = if e.contains("2 players") { "You need at least 2 players to start.".to_string() } else { e };
                        self.toast = Some((msg, 2.4));
                    }
                }
                Transition::None
            }
            ResultsAction::BackToLobby => {
                let Some(mut m) = self.m.take() else { return Transition::None };
                let res = m.online_mut().map(|o| o.to_lobby()).unwrap_or_else(|| Err("not online".into()));
                match res {
                    Ok(()) => match m.into_online() {
                        Some(o) => Transition::To(Box::new(LobbyScreen::with(o))),
                        None => Transition::None,
                    },
                    Err(e) => {
                        log::info!("back to lobby: {e}");
                        self.m = Some(m);
                        Transition::None
                    }
                }
            }
            ResultsAction::AcceptInvite | ResultsAction::DismissInvite => Transition::None,
        }
    }

    /// Online host: "Back to lobby" is offered.
    fn is_online_host(&self) -> bool {
        self.m.as_ref().and_then(|m| m.online()).is_some_and(|o| o.is_host())
    }

    /// Button handling with the online services (invites).
    pub fn act_in(&mut self, a: ResultsAction, ctx: &mut Ctx) -> Transition {
        match a {
            ResultsAction::AcceptInvite => {
                let Some(inv) = ctx.online.invites().first().cloned() else { return Transition::None };
                // An invite is online play. After a nearby game this player may not be ready for it.
                let link = crate::online::invite_link::InviteLink { code: inv.payload.code.clone() };
                match super::home::gate(super::signin::After::Invite(link), super::play_online::Return::Home, ctx) {
                    super::home::Gate::Ready => {}
                    super::home::Gate::Toast(why) => {
                        self.toast = Some((why.into(), 3.2));
                        return Transition::None;
                    }
                    super::home::Gate::Redirect(t) => {
                        if let Some(mut m) = self.m.take() {
                            m.leave();
                        }
                        return t;
                    }
                }
                ctx.online.dismiss_invite(&inv.id);
                if let Some(mut m) = self.m.take() {
                    m.leave();
                }
                super::join::JoinScreen::from_invite(ctx, &inv)
            }
            ResultsAction::DismissInvite => {
                if let Some(id) = ctx.online.invites().first().map(|i| i.id.clone()) {
                    ctx.online.dismiss_invite(&id);
                }
                Transition::None
            }
            ResultsAction::BackToLobby => {
                let t = self.act(a);
                if matches!(t, Transition::To(_)) {
                    ctx.online.platform.set_multicast_lock(true);
                }
                t
            }
            other => self.act(other),
        }
    }

    fn layout(&self, ctx: &Ctx) -> Layout {
        let vp = &ctx.viewport;
        layout_for(vp.screen, vp.insets.top, self.standings.len(), self.is_online_host())
    }
}

/// Layout tests put an `f32` here to scroll the table (taken once).
pub const RESULTS_SCROLL_ID: &str = "results-scroll";

/// The smallest a table row gets before the table scrolls instead.
const ROW_H_FLOOR: f32 = 22.0;

/// Where the name and the points sit inside a podium pillar `h` tall, and the points' font size: (name y, points y, name size, points size).
/// A short pillar takes smaller type, so the points stay on every pillar.
fn pillar_text(h: f32) -> (f32, f32, f32, f32) {
    if h < 60.0 {
        (13.0, 31.0, 13.0, 12.0)
    } else {
        (22.0, 46.0, 15.0, 14.0)
    }
}

/// The Results layout on a `screen` with `top` inset, for `n` standings rows. On a
/// short screen the podium shrinks and the title moves up, then the podium goes
/// altogether, so the table always ends above the Ready button.
/// Below that (no podium, rows at their floor) the table scrolls in a window.
fn layout_for(screen: Vec2, top: f32, n: usize, host: bool) -> Layout {
    let w = screen.x;
    let rows = n.max(1) as f32;
    // Room from the top of the screen to the foot of the table: the buttons sit at
    // their lowest (`screen.y - 50` for Leave) and Ready is 110 above that.
    let avail = screen.y - 170.0 - top;
    // The table is a 58 dp header block (offset from the podium base) plus the rows.
    let needs = |base_off: f32, row_h: f32| base_off + 58.0 + rows * row_h - avail;
    let (mut row_h, mut base_off, mut k, mut title_dy, mut show_podium) = (30.0_f32, 345.0_f32, 1.0_f32, 0.0_f32, true);
    // Up to 75 dp off the podium (it halves) and 16 off the title spacing.
    let squeeze = |row_h: f32| -> Option<(f32, f32, f32)> {
        let s = needs(345.0, row_h);
        (s <= 91.0).then(|| {
            let cut = s.min(75.0);
            (1.0 - cut / 150.0, -(s - cut), 345.0 - s)
        })
    };
    if needs(345.0, 30.0) > 0.0 {
        if let Some((kk, dy, off)) = squeeze(30.0) {
            (k, title_dy, base_off) = (kk, dy, off);
        } else if let Some((kk, dy, off)) = squeeze(26.0) {
            (row_h, k, title_dy, base_off) = (26.0, kk, dy, off);
        } else {
            // No room for a podium: title, then the table, rows as tall as fit.
            show_podium = false;
            row_h = ((avail - 112.0 - 30.0) / rows).clamp(ROW_H_FLOOR, 30.0);
            base_off = 112.0 - 28.0;
        }
    }
    // The rows' window: all of them, or (rows at their floor still too tall) what is left above READY, and they scroll.
    let all_h = rows * row_h;
    let table_h = if show_podium { all_h } else { all_h.min((avail - 112.0 - 30.0).max(3.0 * row_h)) };
    let max_scroll = (all_h - table_h).max(0.0);
    let title_y = top + 60.0 + title_dy;
    let base = top + base_off;
    let pw = ((w - 56.0) / 3.0).min(120.0);
    let heights = [150.0 * k, 112.0 * k, 86.0 * k];
    let xs = [w * 0.5, w * 0.5 - pw - 8.0, w * 0.5 + pw + 8.0];
    let podium = [0, 1, 2].map(|i| Rect { min: Vec2::new(xs[i] - pw * 0.5, base - heights[i]), max: Vec2::new(xs[i] + pw * 0.5, base) });
    let table_top = base + 28.0;
    // Two rows: the big Ready toggle, then Leave (an online host's Back to lobby beside it).
    let btn_y = (table_top + 30.0 + table_h + 70.0 + 76.0).max(screen.y - 110.0).min(screen.y - 50.0);
    let bw = (w - 60.0) * 0.5;
    let (leave, lobby) = if host {
        (
            rect_cs(Vec2::new(w * 0.5 + (bw + 12.0) * 0.5, btn_y), Vec2::new(bw, 56.0)),
            rect_cs(Vec2::new(w * 0.5 - (bw + 12.0) * 0.5, btn_y), Vec2::new(bw, 56.0)),
        )
    } else {
        let leave = rect_cs(Vec2::new(w * 0.5, btn_y), Vec2::new(bw * 2.0 + 12.0, 56.0));
        (leave, leave)
    };
    Layout {
        title_y,
        podium,
        table_top,
        row_h,
        table_h,
        max_scroll,
        ready: rect_cs(Vec2::new(w * 0.5, btn_y - 76.0), Vec2::new(bw * 2.0 + 12.0, 68.0)),
        leave,
        lobby,
        show_podium,
    }
}

impl Screen for ResultsScreen {
    /// Practice: Leave. Online the session is still up (rematch, lobby), so
    /// Back must be pressed twice.
    fn back(&mut self, _ctx: &mut Ctx) -> Transition {
        let online = self.m.as_ref().is_some_and(|m| m.online().is_some());
        if online && !self.back_arm.press() {
            self.toast = Some(("Press Back again to leave the game.".into(), super::BackArm::WINDOW));
            return Transition::None;
        }
        self.act(ResultsAction::Leave)
    }

    /// Online, the session is still up (rematch): taking an invite leaves it.
    fn link_prompt_note(&self) -> Option<&'static str> {
        self.m.as_ref().is_some_and(|m| m.online().is_some()).then_some(super::LEAVE_NOTE)
    }

    fn release(&mut self, _ctx: &mut Ctx) {
        let _ = self.act(ResultsAction::Leave);
    }

    /// The app went to the background or lost focus: a phone that is not looking
    /// is not ready, and must not hold up (or start) a rematch 3-2-1 for the others.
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
        ScreenKind::Results
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        if self.t == 0.0 {
            // Invites deferred during the match show here: check them fresh.
            ctx.online.refresh_contacts_if_stale();
        }
        self.t += ctx.dt;
        self.back_arm.tick(ctx.dt);
        self.tap_lock = (self.tap_lock - ctx.dt).max(0.0);
        self.contacts_t += ctx.dt;
        if self.contacts_t >= 2.0 {
            self.contacts_t = 0.0;
            self.contacts = ctx.online.contacts();
        }
        ctx.thumbs.take_taps();
        ctx.backdrop.speed01 = 0.0;
        if let Some((_, left)) = self.toast.as_mut() {
            *left -= ctx.dt;
            if *left <= 0.0 {
                self.toast = None;
            }
        }
        // The session keeps talking while results show (practice and online alike): players tick
        // Ready, the host runs the 3-2-1 and starts the next match, or goes back to the lobby.
        let Some(m) = self.m.as_mut() else { return Transition::None };
        let evs = m.advance(ctx.dt);
        for ev in evs {
            let n = match ev {
                SessionEvent::HostLeft => NoticeScreen::host_left(),
                SessionEvent::Removed { reason } => NoticeScreen::removed(&reason),
                SessionEvent::Disconnected(why) => NoticeScreen::lost_connection(&why),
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
        // One beat on each number of the rematch 3-2-1 (a restarted countdown beats again).
        let end = m.me().rematch_ends_at();
        if end != self.last_end {
            self.last_end = end;
            self.last_beat = None;
        }
        if let Some(ms) = m.me().rematch_countdown_ms(m.now()) {
            super::game::count_beat(ctx.audio, &mut self.last_beat, ms);
        }
        // At 0 the host started the match: straight into play (the 3-2-1 was this screen's).
        if matches!(m.me().phase(), ClientPhase::Countdown | ClientPhase::Playing) {
            let m = self.m.take().expect("match");
            let g = GameScreen::with_match(m, &self.opts);
            if self.go {
                ctx.audio.play(Sfx::Go);
                return Transition::To(Box::new(g.with_go()));
            }
            return Transition::To(Box::new(g));
        }
        // The host went back to the lobby.
        if m.online().is_some() && *m.me().phase() == ClientPhase::Lobby {
            if let Some(o) = self.m.take().and_then(MatchDriver::into_online) {
                ctx.online.platform.set_multicast_lock(true);
                return Transition::To(Box::new(LobbyScreen::joined(o)));
            }
        }
        Transition::None
    }

    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let l = self.layout(ctx);
        let rise = crate::util::ease_out_cubic((self.t / 0.7).min(1.0));
        for (i, r) in l.podium.iter().enumerate() {
            let Some(p) = self.standings.get(i).filter(|_| l.show_podium) else { continue };
            let look = p.style;
            let col = look.mid_rgba();
            let h = r.height() * rise;
            let top = r.max.y - h;
            let c = Vec2::new(r.center().x, top + h * 0.5);
            canvas.round_rect(c, Vec2::new(r.width() * 0.5, h * 0.5), 10.0, Rgba([0.012, 0.015, 0.04, 0.92]));
            canvas.soft_rect(c - Vec2::new(0.0, h * 0.25), Vec2::new(r.width() * 0.5 - 6.0, h * 0.25), 10.0, 18.0, col.intensity(0.035), 1.0);
            canvas.round_rect_line(c, Vec2::new(r.width() * 0.5, h * 0.5), 10.0, 1.5, col.intensity(0.8), 1.0);
            // The pillar's cap runs from the player's A colour to their B colour.
            const CAP_STEPS: usize = 8;
            let (cap_a, cap_b) = (Vec2::new(r.min.x + 10.0, top + 1.0), Vec2::new(r.max.x - 10.0, top + 1.0));
            for k in 0..CAP_STEPS {
                let (t0, t1) = (k as f32 / CAP_STEPS as f32, (k + 1) as f32 / CAP_STEPS as f32);
                canvas.polyline(&[cap_a.lerp(cap_b, t0), cap_a.lerp(cap_b, t1)], 1.6, look.at((t0 + t1) * 0.5).whiten(0.3).intensity(2.2), 1.0);
            }
            // Player orb above the pillar.
            let orb = Vec2::new(r.center().x, top - 40.0);
            let pulse = if i == 0 { 1.0 + 0.12 * (self.t * 3.0).sin() } else { 1.0 };
            canvas.glow(orb, 34.0 * pulse, col.intensity(if i == 0 { 0.9 } else { 0.5 }));
            canvas.circle_add(orb, 13.0, col.whiten(0.4).intensity(2.2));
            if i == 0 {
                // Crown sparks.
                for k in 0..5 {
                    let a = self.t * 1.3 + k as f32 * 1.2566;
                    let p2 = orb + Vec2::new(a.cos() * 26.0, a.sin() * 26.0 * 0.4 - 6.0);
                    canvas.circle_add(p2, 2.0, Rgba::hex(0xfbbf24).intensity(2.5));
                }
            }
        }
        // Row highlight for me.
        let w = ctx.viewport.screen.x;
        for (i, p) in self.standings.iter().enumerate() {
            if p.slot == self.me {
                let y = l.table_top + 30.0 + (i as f32 + 0.5) * l.row_h - self.scroll.clamp(0.0, l.max_scroll);
                // The canvas cannot clip: a row only part in the window gets no highlight.
                let (win_top, win_bottom) = (l.table_top + 30.0, l.table_top + 30.0 + l.table_h);
                if y - l.row_h * 0.5 >= win_top - 0.5 && y + l.row_h * 0.5 <= win_bottom + 0.5 {
                    canvas.round_rect(Vec2::new(w * 0.5, y), Vec2::new(w * 0.5 - 18.0, l.row_h * 0.5 - 1.0), 8.0, p.style.mid_rgba().intensity(0.06).alpha(1.0));
                }
            }
        }
        widgets::button_glow(canvas, l.ready, Rgba::hex(0x22d3ee), 0.9);
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let l = self.layout(ctx);
        let w = ctx.viewport.screen.x;
        let p = egui.layer_painter(egui::LayerId::background());
        // How host migration stands (protected, paused, reconnecting...), above the title.
        if let Some((state, host)) = self
            .m
            .as_ref()
            .and_then(|m| m.online())
            .map(|o| (o.migration_state(), o.is_host()))
        {
            let area = super::migration::results_note_area(w, ctx.viewport.insets.top);
            let state = self.mig_delay.state(&state, decented_signet::sharing::now_ms());
            super::migration::status(egui, &p, ctx.viewport.screen, area, &state, host);
        }
        let won = self.winner == Some(self.me);
        let title = if won { "VICTORY" } else { "RESULTS" };
        widgets::spaced_text(&p, Pos2::new(w * 0.5, l.title_y), title, theme::title(36.0), if won { theme::GOLD } else { theme::TEXT }, 4.0);
        let names = self.names();
        let sub = match self.winner {
            Some(s) if s == self.me => left_note(self.me, self.winner, &self.standings, &names).unwrap_or_else(|| "You were the last one standing".to_string()),
            Some(s) => {
                let shown = self.standings.iter().position(|pl| pl.slot == s).and_then(|i| names.get(i)).map(|n| n.name.as_str());
                format!("{} was the last one standing", shown.unwrap_or_else(|| self.roster.name(s)))
            }
            None => "No winner this time".to_string(),
        };
        draw_sub(&p, w, l.title_y + 34.0, &sub);
        let rise = crate::util::ease_out_cubic((self.t / 0.7).min(1.0));
        for (i, r) in l.podium.iter().enumerate() {
            let Some(pl) = self.standings.get(i).filter(|_| l.show_podium) else { continue };
            let top = r.max.y - r.height() * rise;
            let col = pl.style.text_egui();
            p.text(Pos2::new(r.center().x, top - 40.0), Align2::CENTER_CENTER, (i + 1).to_string(), theme::numbers(14.0), egui::Color32::from_rgb(6, 10, 24));
            let shown = &names[i];
            // The name and the points live inside the pillar: while it rises they are
            // revealed by it, never drawn below it where the place label is.
            let inside = p.with_clip_rect(egui::Rect::from_min_max(Pos2::new(r.min.x, top), Pos2::new(r.max.x, r.max.y)));
            // Shrunk to the pillar's width (then cut with "…"): a bare key used to be clipped at both edges.
            let (name_y, pts_y, name_max, pts_size) = pillar_text(r.height());
            let mark = if shown.tick() { 18.0 } else { 0.0 };
            let room = (r.width() - 12.0 - mark).max(30.0);
            let size = widgets::fit_size(&inside, &shown.name, theme::ui_bold, name_max, 11.0, room);
            let name = widgets::fit_text(&inside, &shown.name, theme::ui_bold(size), room);
            let ng = inside.layout_no_wrap(name, theme::ui_bold(size), theme::TEXT);
            let nx = r.center().x - (ng.size().x + mark) * 0.5;
            inside.galley(Pos2::new(nx, top + name_y - ng.size().y * 0.5), ng.clone(), theme::TEXT);
            if shown.tick() {
                widgets::verified_mark(&inside, Pos2::new(nx + ng.size().x + 11.0, top + name_y), 6.0);
            }
            inside.text(Pos2::new(r.center().x, top + pts_y), Align2::CENTER_CENTER, if pl.goals == 1 { "1 pt".to_string() } else { format!("{} pts", pl.goals) }, theme::stat(pts_size), col);
            // The place sits under the pillar, on its own line, so no pillar height can bring it onto the points.
            let place = ["1ST", "2ND", "3RD"][i];
            p.text(Pos2::new(r.center().x, r.max.y + 13.0), Align2::CENTER_CENTER, place, theme::numbers(12.0), theme::TEXT_FAINT);
        }
        // Stats table.
        let cols = COLS;
        let x_of = |f: f32| table_x(w, f);
        let hy = l.table_top + 14.0;
        p.text(Pos2::new(x_of(0.02), hy), Align2::LEFT_CENTER, "PLAYER", theme::ui_bold(10.5), theme::TEXT_FAINT);
        for (name, f) in cols.iter().copied().chain([("OUT", OUT_X)]) {
            p.text(Pos2::new(x_of(f), hy), Align2::CENTER_CENTER, name, theme::ui_bold(10.5), theme::TEXT_FAINT);
        }
        // Layout tests set the scroll through egui's memory.
        if let Some(sc) = egui.data_mut(|d| d.remove_temp::<f32>(egui::Id::new(RESULTS_SCROLL_ID))) {
            self.scroll = sc;
        }
        self.scroll = self.scroll.clamp(0.0, l.max_scroll);
        let scroll = self.scroll;
        // The rows are clipped to their window, so a half-visible row never paints over the header or READY.
        let win = egui::Rect::from_min_max(Pos2::new(0.0, l.table_top + 30.0), Pos2::new(w, l.table_top + 30.0 + l.table_h));
        let p = p.with_clip_rect(win);
        for (i, pl) in self.standings.iter().enumerate() {
            let y = l.table_top + 30.0 + (i as f32 + 0.5) * l.row_h - scroll;
            if y + l.row_h * 0.5 < win.min.y || y - l.row_h * 0.5 > win.max.y {
                continue;
            }
            widgets::style_disc(&p, Pos2::new(x_of(0.02) + 5.0, y), 5.0, &pl.style);
            // Ready tick, in the margin left of the row.
            let tick = Pos2::new(9.0, y);
            if self.ready_of(pl.slot) {
                let green = color::player_egui(2);
                let st = egui::Stroke::new(2.0_f32, green);
                p.line_segment([tick + egui::vec2(-3.5, 0.5), tick + egui::vec2(-1.0, 3.0)], st);
                p.line_segment([tick + egui::vec2(-1.0, 3.0), tick + egui::vec2(4.0, -3.5)], st);
            } else {
                p.circle_stroke(tick, 3.0, egui::Stroke::new(1.0_f32, theme::TEXT_FAINT));
            }
            let me = if pl.slot == self.me && pl.name != "You" { " (you)" } else { "" };
            let shown = &names[i];
            let right = goals_left(&p, &self.standings, x_of(cols[0].1)) - NAME_GAP;
            // Their handicap, small, in its own spot left of the GOALS column.
            let hc_font = theme::body(10.5);
            let hc_txt = crate::util::handicap_text(pl.handicap);
            let hc_w = p.layout_no_wrap(hc_txt.clone(), hc_font.clone(), egui::Color32::WHITE).size().x;
            p.text(Pos2::new(right, y + 1.0), Align2::RIGHT_CENTER, hc_txt, hc_font, if pl.handicap == twang_core::HANDICAP_DEFAULT { theme::TEXT_FAINT } else { theme::GOLD });
            // A guest's row says so, quietly, where a second line fits.
            let guest = self.m.as_ref().and_then(|m| m.online()).is_some_and(|o| o.seat(pl.slot) == Seat::Guest);
            let (x, name_right) = (x_of(0.02) + 16.0, right - hc_w - HANDICAP_GAP);
            let two_lines = guest && l.row_h >= 26.0 && guest_line(&p, x, y, name_right);
            name_cell(&p, shown, me, x, if two_lines { y - 5.0 } else { y }, name_right);
            let vals = [pl.goals, pl.stats.power_shots, pl.stats.catches, pl.stats.longest_rally];
            for ((_, f), v) in cols.iter().zip(vals) {
                p.text(Pos2::new(x_of(*f), y), Align2::CENTER_CENTER, v.to_string(), theme::stat(15.0), if v > 0 { theme::TEXT } else { theme::TEXT_FAINT });
            }
            // The kill-shot column: drawn apart from the numbers, relative to the viewer.
            let (fire, skull) = out_mark(self.me, pl, &self.standings);
            let ox = x_of(OUT_X);
            let (fire_x, skull_x) = if fire && skull { (ox - 9.0, ox + 9.0) } else { (ox, ox) };
            if fire {
                p.text(Pos2::new(fire_x, y), Align2::CENTER_CENTER, FIRE, theme::stat(15.0), theme::GOLD);
            }
            if skull {
                p.text(Pos2::new(skull_x, y), Align2::CENTER_CENTER, SKULL, theme::stat(15.0), theme::TEXT);
            }
        }
        let p = egui.layer_painter(egui::LayerId::background());
        // The rematch 3-2-1: over the podium and table, above the buttons.
        let countdown = self.countdown_ms();
        if let Some(ms) = countdown {
            let region = egui::Rect::from_min_max(Pos2::ZERO, Pos2::new(w, l.ready.min.y - 10.0));
            p.rect_filled(region, 0.0, egui::Color32::from_rgba_unmultiplied(3, 5, 14, 225));
            super::game::countdown_overlay(&p, region.center(), ms, if ms == 0 { "Starting…" } else { "Tap Not ready to cancel" });
        }
        let mut out = Transition::None;
        let mut scroll_by = 0.0_f32;
        let table_win = egui::Rect::from_min_max(Pos2::new(0.0, l.table_top + 30.0), Pos2::new(w, l.table_top + 30.0 + l.table_h));
        let ready = self.is_ready();
        let alone = self.player_count() < 2;
        let invite = ctx.online.invites().first().map(|i| (who::sender(i), invite_banner_sub(i.from_contact())));
        let online_host = self.is_online_host();
        let waiting = if online_host { hold::waiting_line(&self.not_ready_names()) } else { None };
        widgets::screen_area(egui, "results", |ui| {
            let mut act = None;
            // On a very short screen the table scrolls: dragging it or wheeling over it moves the rows.
            if l.max_scroll > 0.0 {
                let (from_table, dy, dragging, over, wheel) = ui.input(|i| (i.pointer.press_origin().is_some_and(|o| table_win.contains(o)), i.pointer.delta().y, i.pointer.is_decidedly_dragging(), i.pointer.hover_pos().is_some_and(|h| table_win.contains(h)), i.smooth_scroll_delta.y));
                scroll_by -= if from_table && dragging { dy } else { 0.0 } + if over { wheel } else { 0.0 };
            }
            let (label, sub, style) = if countdown == Some(0) {
                // The 0: the host is starting the match, there is nothing left to cancel.
                ("Starting…", None, ButtonStyle::Secondary(color::player_egui(2)))
            } else if countdown.is_some() && !ready {
                // Tapped: the 3-2-1 stays up until the host says it is cancelled.
                ("Cancelling…", None, ButtonStyle::Secondary(theme::DANGER))
            } else if countdown.is_some() {
                ("Not ready", Some("Tap to cancel the 3-2-1"), ButtonStyle::Secondary(theme::DANGER))
            } else if ready && alone {
                ("Ready", Some("Everyone else has left"), ButtonStyle::Secondary(color::player_egui(2)))
            } else if ready {
                ("Ready", Some(waiting.as_deref().unwrap_or("Waiting for the others…")), ButtonStyle::Secondary(color::player_egui(2)))
            } else if online_host {
                ("Ready?", Some("Tap for a rematch \u{b7} hold to start now"), ButtonStyle::Primary(theme::ACCENT))
            } else {
                ("Ready?", Some("Tap when you want a rematch"), ButtonStyle::Primary(theme::ACCENT))
            };
            let enabled = self.m.is_some() && countdown != Some(0);
            let resp = widgets::neon_button(ui, l.ready.to_egui(), "ready", label, sub, style, enabled);
            if online_host {
                // The host's button also reads a hold: a tap is Ready, a second starts the match now.
                let out = if enabled {
                    let rect = l.ready.to_egui();
                    let over = ui.input(|i| i.pointer.interact_pos()).is_none_or(|p| rect.contains(p));
                    self.hold.step_over(self.hold.down_on(&resp), over, ctx.dt)
                } else {
                    // Disabled (the 0): a press still down is called off, not released as a tap.
                    self.hold.cancel();
                    None
                };
                hold::paint_ring(ui.painter(), l.ready.to_egui(), self.hold.progress(), theme::ACCENT);
                match out {
                    Some(HoldOut::Tap) => act = Some(ResultsAction::Ready),
                    Some(HoldOut::Force) => {
                        ctx.haptics.pulse(Pulse::Fire);
                        act = Some(ResultsAction::ForceStart);
                    }
                    None => {}
                }
            } else if resp.clicked() {
                act = Some(ResultsAction::Ready);
            }
            if online_host && widgets::neon_button(ui, l.lobby.to_egui(), "to-lobby", "Back to lobby", None, ButtonStyle::Ghost, self.m.is_some()).clicked() {
                act = Some(ResultsAction::BackToLobby);
            }
            if let Some((name, sub)) = &invite {
                let r = egui::Rect::from_center_size(Pos2::new(w * 0.5, l.ready.min.y - 52.0), egui::vec2(w - 32.0, 58.0));
                match widgets::invite_banner(ui, r, name, sub) {
                    Some(true) => act = Some(ResultsAction::AcceptInvite),
                    Some(false) => act = Some(ResultsAction::DismissInvite),
                    None => {}
                }
            }
            if widgets::neon_button(ui, l.leave.to_egui(), "leave", "Leave", None, ButtonStyle::Secondary(theme::PANEL_EDGE), true).clicked() {
                act = Some(ResultsAction::Leave);
            }
            if let Some(a) = act {
                ctx.audio.play(Sfx::UiTick);
                out = self.act_in(a, ctx);
            }
        });
        if scroll_by != 0.0 {
            self.scroll = (self.scroll + scroll_by).clamp(0.0, l.max_scroll);
        }
        if let Some((msg, left)) = &self.toast {
            let l = self.layout(ctx);
            widgets::toast_above(egui, &ctx.viewport, l.ready.min.y, msg, *left);
        }
        out
    }
}

/// The numeric stats columns: header and fraction across the table. The kill-shot
/// column ([`OUT_X`]) sits to the right of them and is drawn apart.
const COLS: [(&str, f32); 4] = [("GOALS", 0.43), ("POWER", 0.56), ("CATCH", 0.69), ("RALLY", 0.81)];
/// Centre of the OUT column, across the table.
const OUT_X: f32 = 0.93;
/// A player whose last life the viewer took.
const FIRE: &str = "\u{1F525}";
/// The player who took the viewer's last life.
const SKULL: &str = "\u{1F480}";

/// Which marks `row` shows in the OUT column, as (fire, skull), for the viewer
/// `me`: fire if the viewer took this player's last life; skull if this player
/// took the viewer's. Blank on the viewer's own row.
fn out_mark(me: u8, row: &PlayerResult, standings: &[PlayerResult]) -> (bool, bool) {
    if row.slot == me {
        return (false, false);
    }
    let fire = row.out_by == Some(me);
    let skull = standings.iter().find(|r| r.slot == me).is_some_and(|mine| mine.out_by == Some(row.slot));
    (fire, skull)
}

/// x of fraction `f` across the stats table on a screen `w` wide.
fn table_x(w: f32, f: f32) -> f32 {
    18.0 + (w - 36.0) * f
}

/// Smallest gap between the end of a player's name cell and the GOALS values.
const NAME_GAP: f32 = 10.0;
/// …and between the end of the name cell and the handicap beside it.
const HANDICAP_GAP: f32 = 6.0;

/// Left edge of the widest GOALS value, the column being centred on `center`.
fn goals_left(p: &egui::Painter, standings: &[PlayerResult], center: f32) -> f32 {
    let widest = standings
        .iter()
        .map(|pl| p.layout_no_wrap(pl.goals.to_string(), theme::stat(15.0), egui::Color32::WHITE).size().x)
        .fold(0.0, f32::max);
    center - widest * 0.5
}

/// One row's name cell, left edge at `x`: the name (cut with an ellipsis, never
/// the " (you)"), then the verified tick and tier badge, all ending by `right`.
/// Returns the rect it covers.
fn name_cell(p: &egui::Painter, shown: &Shown, me: &str, x: f32, y: f32, right: f32) -> egui::Rect {
    let font = theme::ui_bold(14.0);
    let width = |t: &str| p.layout_no_wrap(t.to_string(), font.clone(), egui::Color32::WHITE).size().x;
    let badge = shown.contact.as_ref().filter(|_| shown.tick()).map(|c| tier_badge(c.tier));
    let extra = if shown.tick() { 22.0 } else { 0.0 } + badge.map_or(0.0, |b| p.layout_no_wrap(b.to_string(), theme::ui_bold(9.5), egui::Color32::WHITE).size().x + 2.0);
    let room = (right - x - extra - width(me)).max(0.0);
    let name = widgets::fit_text(p, &shown.name, font.clone(), room);
    let nr = p.text(Pos2::new(x, y), Align2::LEFT_CENTER, format!("{name}{me}"), font, theme::TEXT);
    let mut covered = nr;
    if shown.tick() {
        widgets::verified_mark(p, Pos2::new(nr.max.x + 11.0, y), 6.0);
        covered.max.x = nr.max.x + 17.0;
        if let Some(b) = badge {
            let br = p.text(Pos2::new(nr.max.x + 22.0, y + 1.0), Align2::LEFT_CENTER, b, theme::ui_bold(9.5), theme::GOLD);
            covered = covered.union(br);
        }
    }
    covered
}

/// "not signed in" under a guest's name, left edge at `x`. False, and nothing
/// drawn, when it would not end by `right`.
fn guest_line(p: &egui::Painter, x: f32, y: f32, right: f32) -> bool {
    let g = p.layout_no_wrap(super::lobby::NOT_SIGNED_IN.into(), theme::body(9.0), theme::TEXT_FAINT);
    let fits = x + g.size().x <= right;
    if fits {
        p.galley(Pos2::new(x, y + 7.5 - g.size().y * 0.5), g, theme::TEXT_FAINT);
    }
    fits
}

/// The banner's second line: a name from the played-with book is a stranger's
/// own typing, so it is marked as Home marks it.
fn invite_banner_sub(from_contact: bool) -> &'static str {
    if from_contact {
        "after this match"
    } else {
        "after this match \u{b7} not a contact"
    }
}

#[cfg(test)]
mod invite_sub_tests {
    use super::*;

    #[test]
    fn the_results_invite_banner_marks_a_sender_who_is_not_a_contact() {
        assert_eq!(invite_banner_sub(true), "after this match");
        assert!(invite_banner_sub(false).ends_with("not a contact"));
    }
}

#[cfg(test)]
mod a22_tests {
    //! (e) Results follow `ui::who`: the verified tick only beside a contact's own
    //! label for a seat that is Present; everyone else is the typed name.
    use super::*;
    use decented_signet::{PersonaInfo, Tier};
    use nostr::Keys;

    fn standing(slot: u8, name: &str) -> PlayerResult {
        PlayerResult { slot, name: name.into(), style: slot.into(), goals: 1, lives_left: 0, stats: Default::default(), handicap: 10, out_by: None }
    }

    fn present(persona: nostr::PublicKey) -> Seat {
        Seat::Present(PersonaInfo { persona, runtime: persona, valid_from: 0, valid_until: u64::MAX })
    }

    #[test]
    fn results_tick_only_a_present_contact() {
        let (jo, lure, mo, kim) = (Keys::generate().public_key(), Keys::generate().public_key(), Keys::generate().public_key(), Keys::generate().public_key());
        let contact = |id: char, name: &str, key, tier| Contact { id: id.to_string().repeat(32), display_name: name.into(), identities: vec![key], tier: Some(tier), blocked: false };
        // Auntie Jo typed "jojo"; my Sam is another key; Mo is my contact but unproven; Kim is checking.
        let book = vec![contact('j', "Auntie Jo", jo, Tier::Kin), contact('s', "Sam", Keys::generate().public_key(), Tier::Kin), contact('m', "Mo", mo, Tier::Kith), contact('k', "Kim", kim, Tier::Kith)];
        let standings = vec![standing(0, "Alex"), standing(1, "jojo"), standing(2, "Sam"), standing(3, "Mo"), standing(4, "Kim")];
        let seat_of = |slot: u8| match slot {
            1 => present(jo),
            2 => present(lure),
            3 => Seat::Unproven,
            4 => Seat::Checking,
            _ => present(Keys::generate().public_key()),
        };
        let names = result_names(&standings, 0, seat_of, &book);
        // A Present contact: my label, the tick, the tier.
        assert_eq!(names[1].name, "Auntie Jo");
        assert!(names[1].tick());
        assert_eq!(names[1].contact.as_ref().map(|c| c.tier), Some(Some(Tier::Kin)));
        // The lure typed a contact's name: plain, no tick, no tier.
        assert_eq!(names[2].name, "Sam");
        assert!(!names[2].tick() && names[2].contact.is_none());
        // Contacts who are not Present: no tick, the typed name.
        assert_eq!((names[3].name.as_str(), names[3].tick()), ("Mo", false));
        assert_eq!((names[4].name.as_str(), names[4].tick()), ("Kim", false));
        // Me: just my name.
        assert!(!names[0].tick());
        assert_eq!(names.iter().filter(|n| n.tick()).count(), 1);
    }
}

#[cfg(test)]
mod table_tests {
    //! The name cell never touches the GOALS values, however long the name,
    //! on a 360 dp phone and narrower.
    use super::*;
    use crate::ui::who::SeatContact;

    fn painter() -> (egui::Context, egui::Painter) {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        ctx.begin_pass(egui::RawInput::default());
        let p = ctx.layer_painter(egui::LayerId::background());
        (ctx, p)
    }

    #[test]
    fn the_name_cell_keeps_clear_of_the_goals_column_at_360_dp() {
        let (_ctx, p) = painter();
        let contact = SeatContact { id: "a".repeat(32), name: "Auntie Jo".into(), tier: Some(decented_signet::Tier::Kin) };
        let shown = [
            Shown::plain("Throwaway"),
            Shown::plain("Throwaway with a very long name indeed"),
            Shown { name: "Auntie Jo with a very long label".into(), contact: Some(contact), key_line: None },
        ];
        for w in [320.0_f32, 360.0, 412.0] {
            for (me, goals) in [(" (you)", 3), (" (you)", 12), ("", 12)] {
                let standings = vec![PlayerResult { slot: 0, name: "x".into(), style: 0.into(), goals, lives_left: 0, stats: Default::default(), handicap: 10, out_by: None }];
                let center = table_x(w, 0.43);
                let limit = goals_left(&p, &standings, center);
                for s in &shown {
                    // Tick + tier badge + " (you)" + a name at 320 dp has no room for even one letter.
                    if w < 350.0 && s.tick() && !me.is_empty() {
                        continue;
                    }
                    let right = limit - NAME_GAP;
                    let cell = name_cell(&p, s, me, table_x(w, 0.02) + 16.0, 100.0, right);
                    assert!(cell.max.x <= limit - NAME_GAP + 0.5, "{w} dp, {:?}{me}: the name cell ends at {} but the goals value starts at {limit}", s.name, cell.max.x);
                }
            }
        }
        // The OUT column sits right of RALLY and inside the screen at 320 dp (room for both marks).
        let rally = COLS.iter().find(|(n, _)| *n == "RALLY").unwrap().1;
        assert!(OUT_X > rally);
        let out_x = table_x(320.0, OUT_X);
        assert!(out_x > table_x(320.0, rally), "OUT must be right of RALLY");
        assert!(out_x + 9.0 + 9.0 <= 320.0, "OUT (both marks) ends at {} past the 320 dp screen", out_x + 18.0);
        // The reference phone case: a short name keeps its whole text and its " (you)".
        let standings = vec![PlayerResult { slot: 0, name: "Throwaway".into(), style: 0.into(), goals: 3, lives_left: 0, stats: Default::default(), handicap: 10, out_by: None }];
        let limit = goals_left(&p, &standings, table_x(360.0, 0.43));
        let cell = name_cell(&p, &Shown::plain("Throwaway"), " (you)", table_x(360.0, 0.02) + 16.0, 100.0, limit - NAME_GAP);
        assert!(limit - cell.max.x >= NAME_GAP - 0.5, "gap {}", limit - cell.max.x);
        // A cut name keeps "(you)" and shows the ellipsis.
        let cut = widgets::fit_text(&p, "Throwaway with a very long name indeed", theme::ui_bold(14.0), 60.0);
        assert!(cut.ends_with('…'));
    }
}

#[cfg(test)]
mod fit_tests {
    use super::*;

    /// On every size, with 1, 4 and 8 players (and a status-bar inset), the rows' window
    /// ends above the Ready button, and a podium that is shown clears the subtitle. Where
    /// the rows cannot all fit at the floor height, the table scrolls and every row can
    /// be scrolled into view.
    /// The host-migration chip (one row, the longest heading) stays above the
    /// title on every screen.
    #[test]
    fn the_migration_chip_stays_above_the_title() {
        use crate::online::session::MigrationState;
        use crate::ui::screens::migration;
        let ctx = egui::Context::default();
        crate::ui::theme::install(&ctx);
        for (w, h) in [(320.0_f32, 480.0_f32), (320.0, 568.0), (360.0, 640.0), (412.0, 915.0), (450.0, 1000.0)] {
            for n in [1usize, 4, 8] {
                for top in [0.0_f32, 28.0, 48.0] {
                    let l = layout_for(Vec2::new(w, h), top, n, true);
                    for state in [MigrationState::Resumed, MigrationState::UnprotectedAfterTakeover, MigrationState::Armed { unprotected: vec!["Kim: late".into(), "Mo: late".into()] }, MigrationState::Refused { reason: "Arming is LAN-only: this room was opened with an online code.".into() }] {
                        let (tone, text) = migration::compact_text(&migration::view(&state, false)).unwrap();
                        ctx.begin_pass(egui::RawInput::default());
                        let p = ctx.layer_painter(egui::LayerId::background());
                        let r = migration::chip(&p, migration::results_note_area(w, top), tone, &text, 1);
                        let _ = ctx.end_pass();
                        // The title's capitals reach about 14 dp above its centre.
                        assert!(r.max.y <= l.title_y - 14.0, "{w}x{h}, {n}, inset {top}: the chip ({r:?}) reaches the title at {}", l.title_y);
                        assert!(r.min.x >= 0.0 && r.max.x <= w);
                    }
                }
            }
        }
    }

    #[test]
    fn the_table_ends_above_the_ready_button_on_short_screens() {
        for (w, h) in [(320.0_f32, 480.0_f32), (320.0, 568.0), (320.0, 640.0), (360.0, 640.0), (360.0, 740.0), (412.0, 915.0)] {
            for n in [1usize, 4, 8] {
                for top in [0.0_f32, 28.0] {
                    for host in [false, true] {
                        let l = layout_for(Vec2::new(w, h), top, n, host);
                        let last_bottom = l.table_top + 30.0 + l.table_h;
                        assert!(last_bottom <= l.ready.min.y, "{w}x{h}, {n} players, inset {top}: the table ends at {last_bottom}, Ready starts at {}", l.ready.min.y);
                        assert!(l.leave.max.y <= h, "{w}x{h}: Leave runs off the screen");
                        assert!(l.row_h >= ROW_H_FLOOR || l.show_podium, "{w}x{h}: rows below the floor");
                        // Either every row fits, or the table scrolls far enough to show the last one.
                        assert!((l.table_h + l.max_scroll - n as f32 * l.row_h).abs() < 0.01, "{w}x{h}, {n}: window {} + scroll {} is not all the rows", l.table_h, l.max_scroll);
                        if l.max_scroll == 0.0 {
                            assert!(l.table_h >= n as f32 * l.row_h - 0.01);
                        } else {
                            assert!(!l.show_podium && l.row_h == ROW_H_FLOOR, "{w}x{h}, {n}: scrolls before the rows reached the floor");
                            assert!(l.table_h >= 2.0 * l.row_h, "{w}x{h}, {n}: the window shows under two rows");
                        }
                        if l.show_podium {
                            let orbit_top = l.podium[0].min.y - 40.0 - 20.0;
                            assert!(orbit_top >= l.title_y + 34.0 + 8.0, "{w}x{h}, {n}: the podium's medal ({orbit_top}) touches the subtitle");
                            assert!(l.podium[0].max.y + 13.0 + 8.0 <= l.table_top, "{w}x{h}: the place label crowds the table");
                            // The points line is inside every pillar, whatever its height.
                            for r in &l.podium {
                                let (name_y, pts_y, _, pts_size) = pillar_text(r.height());
                                assert!(name_y + 7.0 < pts_y - pts_size * 0.5, "{w}x{h}: name and points overlap");
                                assert!(pts_y + pts_size * 0.5 + 2.0 <= r.height(), "{w}x{h}, {n}: the points line ({pts_y}) falls off a {} dp pillar", r.height());
                            }
                        }
                    }
                }
            }
        }
    }

    /// 8 players on a 320x480 screen: the table scrolls, with rows at the floor.
    #[test]
    fn eight_players_on_a_320_by_480_screen_scroll_at_the_floor_height() {
        let l = layout_for(Vec2::new(320.0, 480.0), 28.0, 8, false);
        assert!(!l.show_podium);
        assert_eq!(l.row_h, ROW_H_FLOOR);
        assert!(l.max_scroll > 0.0, "{} dp window for 8 rows", l.table_h);
        // A 320x568 screen still fits all 8 rows without scrolling.
        let tall = layout_for(Vec2::new(320.0, 568.0), 28.0, 8, false);
        assert_eq!(tall.max_scroll, 0.0);
    }
}

#[cfg(test)]
mod left_tests {
    //! A win only because every other player left says so under VICTORY: "<name> left the
    //! game — you win" for one, "Everyone else left — you win" for two or more. An outplayed
    //! rival, a loser's screen and a win with a leaver among shot-out rivals read as before.
    use super::*;
    use crate::ui::screens::test_support::Harness;

    fn row(slot: u8, name: &str, out_by: Option<u8>) -> PlayerResult {
        PlayerResult { slot, name: name.into(), style: slot.into(), goals: 1, lives_left: 0, stats: Default::default(), handicap: 10, out_by }
    }
    fn left(slot: u8, name: &str) -> PlayerResult {
        row(slot, name, Some(slot))
    }
    fn note(me: u8, winner: Option<u8>, standings: &[PlayerResult]) -> Option<String> {
        let names = result_names(standings, me, |_| Seat::Unproven, &[]);
        left_note(me, winner, standings, &names)
    }

    #[test]
    fn one_player_who_left_is_named() {
        let st = [row(1, "Sam", None), left(0, "Alex")];
        assert_eq!(note(1, Some(1), &st).as_deref(), Some("Alex left the game \u{2014} you win"));
    }

    #[test]
    fn two_or_more_who_left_read_as_everyone_else() {
        let st = [row(2, "Sam", None), left(1, "Alex"), left(0, "Bo")];
        assert_eq!(note(2, Some(2), &st).as_deref(), Some("Everyone else left \u{2014} you win"));
        let st = [row(3, "Sam", None), left(2, "A"), left(1, "B"), left(0, "C")];
        assert_eq!(note(3, Some(3), &st).as_deref(), Some("Everyone else left \u{2014} you win"));
    }

    #[test]
    fn a_normal_win_and_every_other_screen_show_nothing() {
        // Outplayed: shot out, an own goal, or still standing when the host called it.
        let st = [row(1, "Sam", None), row(0, "Alex", Some(1))];
        assert_eq!(note(1, Some(1), &st), None);
        let st = [row(1, "Sam", None), row(0, "Alex", None)];
        assert_eq!(note(1, Some(1), &st), None);
        // One shot out and one left: not "everyone left".
        let st = [row(2, "Sam", None), left(1, "Alex"), row(0, "Bo", Some(2))];
        assert_eq!(note(2, Some(2), &st), None);
        // The loser's screen, someone else's win, and no winner.
        let st = [row(1, "Sam", None), left(0, "Alex")];
        assert_eq!(note(0, Some(1), &st), None);
        assert_eq!(note(1, None, &st), None);
        // Alone in the standings (nobody else to have left).
        assert_eq!(note(1, Some(1), &[row(1, "Sam", None)]), None);
    }

    #[test]
    fn the_name_is_the_one_the_results_screen_shows() {
        let st = [row(1, "Sam", None), left(0, "Alex")];
        let contact = |name: &str| Shown { name: name.into(), contact: None, key_line: None };
        let names = [contact("Sam"), contact("Auntie Jo")];
        assert_eq!(left_note(1, Some(1), &st, &names).as_deref(), Some("Auntie Jo left the game \u{2014} you win"));
    }

    #[test]
    fn the_line_fits_the_screen_whatever_the_name() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        for w in [320.0_f32, 360.0, 412.0] {
            for name in ["WWWWWWWWWWWW", "\u{1F600}\u{1F600}\u{1F600}\u{1F600}\u{1F600}\u{1F600}\u{1F600}\u{1F600}\u{1F600}\u{1F600}\u{1F600}\u{1F600}", "Throwaway with a very long contact label"] {
                let st = [row(1, "Sam", None), left(0, name)];
                let text = note(1, Some(1), &st).unwrap();
                ctx.begin_pass(egui::RawInput::default());
                let p = ctx.layer_painter(egui::LayerId::background());
                let r = draw_sub(&p, w, 100.0, &text);
                let _ = ctx.end_pass();
                assert!(r.min.x >= 12.0 - 0.5 && r.max.x <= w - 12.0 + 0.5, "{w} dp, {name:?}: the line spans {}..{}", r.min.x, r.max.x);
            }
        }
    }

    /// The finished-match results screen of an online host, with its standings replaced.
    fn screen_with(standings: Vec<PlayerResult>, winner: Option<u8>, me: u8) -> ResultsScreen {
        let mut m = crate::online::session::OnlineMatch::demo_host("Alex", 0, &[("Sam", 1)], 0);
        m.set_autopilot(true);
        m.start().unwrap();
        for _ in 0..(600.0 / 0.05) as usize {
            let _ = m.advance(0.05);
            if *m.me().phase() == ClientPhase::Results {
                break;
            }
        }
        let mut r = ResultsScreen::new(m.into(), crate::game::Roster::default(), Options::default());
        r.standings = standings;
        r.winner = winner;
        r.me = me;
        r
    }

    fn drawn(r: &mut ResultsScreen) -> Vec<String> {
        let mut h = Harness::new();
        let ectx = egui::Context::default();
        theme::install(&ectx);
        let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(450.0, 900.0))), ..Default::default() };
        ectx.begin_pass(raw);
        let mut c = h.ctx(1.0 / 30.0, 0.0);
        let _ = r.ui(&ectx, &mut c);
        let out = ectx.end_pass();
        fn collect(shape: &egui::epaint::Shape, out: &mut Vec<String>) {
            match shape {
                egui::epaint::Shape::Text(t) => out.push(t.galley.text().to_string()),
                egui::epaint::Shape::Vec(v) => v.iter().for_each(|s| collect(s, out)),
                _ => {}
            }
        }
        let mut seen = Vec::new();
        for cs in &out.shapes {
            collect(&cs.shape, &mut seen);
        }
        seen
    }

    #[test]
    fn the_winners_screen_says_why_under_victory_and_a_normal_win_does_not() {
        let mut r = screen_with(vec![row(1, "Sam", None), left(0, "Alex")], Some(1), 1);
        let seen = drawn(&mut r);
        assert!(seen.iter().any(|t| t == "Alex left the game \u{2014} you win"), "{seen:?}");
        assert!(!seen.iter().any(|t| t == "You were the last one standing"), "{seen:?}");

        let mut r = screen_with(vec![row(2, "Sam", None), left(1, "Alex"), left(0, "Bo")], Some(2), 2);
        assert!(drawn(&mut r).iter().any(|t| t == "Everyone else left \u{2014} you win"));

        let mut r = screen_with(vec![row(1, "Sam", None), row(0, "Alex", Some(1))], Some(1), 1);
        let seen = drawn(&mut r);
        assert!(seen.iter().any(|t| t == "You were the last one standing"), "{seen:?}");
        assert!(!seen.iter().any(|t| t.contains("left")), "{seen:?}");

        // The player who left sees no such line (nor would they be on this screen).
        let mut r = screen_with(vec![row(1, "Sam", None), left(0, "Alex")], Some(1), 0);
        let seen = drawn(&mut r);
        assert!(!seen.iter().any(|t| t.contains("you win") || t.contains("left the game")), "{seen:?}");
        assert!(seen.iter().any(|t| t == "Sam was the last one standing"), "{seen:?}");
    }
}

#[cfg(test)]
mod out_tests {
    use super::*;

    fn row(slot: u8, out_by: Option<u8>) -> PlayerResult {
        PlayerResult { slot, name: format!("P{slot}"), style: slot.into(), goals: 1, lives_left: 0, stats: Default::default(), handicap: 10, out_by }
    }

    #[test]
    fn out_marks_follow_the_viewer() {
        // Slot 1 is me; I got slot 0 out; slot 2 got me out; slot 3 went on its own.
        let st = [row(0, Some(1)), row(1, Some(2)), row(2, None), row(3, None)];
        assert_eq!(out_mark(1, &st[0], &st), (true, false), "I took their last life");
        assert_eq!(out_mark(1, &st[2], &st), (false, true), "they took mine");
        assert_eq!(out_mark(1, &st[1], &st), (false, false), "my own row is blank");
        assert_eq!(out_mark(1, &st[3], &st), (false, false), "own goal or disconnect: blank");
        // Both ways at once (a ball in flight after elimination).
        let both = [row(0, Some(1)), row(1, Some(0))];
        assert_eq!(out_mark(1, &both[0], &both), (true, true));
    }
}

#[cfg(test)]
mod ready_tests {
    //! Everyone gets a big Ready? toggle; when all are ready the rematch 3-2-1 overlays the
    //! screen with "Not ready" to cancel it.
    use super::*;
    use crate::game::{PracticeKind, PracticeMatch};
    use crate::ui::screens::test_support::Harness;
    use twang_core::Difficulty;

    struct Seen {
        text: String,
        rect: egui::Rect,
    }

    fn collect(shape: &egui::epaint::Shape, out: &mut Vec<Seen>) {
        match shape {
            egui::epaint::Shape::Text(t) => out.push(Seen { text: t.galley.text().to_string(), rect: t.galley.rect.translate(t.pos.to_vec2()) }),
            egui::epaint::Shape::Vec(v) => v.iter().for_each(|s| collect(s, out)),
            _ => {}
        }
    }

    /// One frame of the screen: its update, then what its `ui` drew.
    fn frame(r: &mut ResultsScreen, h: &mut Harness, ectx: &egui::Context) -> (Transition, Vec<Seen>) {
        widgets::audit::take();
        let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(450.0, 900.0))), ..Default::default() };
        ectx.begin_pass(raw);
        let mut c = h.ctx(1.0 / 30.0, 0.0);
        let t = r.update(&mut c);
        let _ = r.ui(ectx, &mut c);
        let out = ectx.end_pass();
        let mut seen = Vec::new();
        for cs in &out.shapes {
            collect(&cs.shape, &mut seen);
        }
        // Button labels are recorded by the widgets' layout audit.
        seen.extend(widgets::audit::take().into_iter().map(|(text, _, rect)| Seen { text, rect }));
        (t, seen)
    }

    fn has(seen: &[Seen], s: &str) -> bool {
        seen.iter().any(|t| t.text == s)
    }

    #[test]
    fn everyone_sees_ready_and_the_countdown_shows_not_ready_under_a_big_number() {
        let mut h = Harness::new();
        let ectx = egui::Context::default();
        theme::install(&ectx);
        let mut m = PracticeMatch::new(PracticeKind::Duel, Difficulty::Easy, "Me", 0, 7);
        m.set_autopilot(true);
        m.start();
        let mut t = 0.0;
        while !m.finished() && t < 600.0 {
            m.advance(0.05);
            t += 0.05;
        }
        assert!(m.finished());
        let mut r = ResultsScreen::new(m.into(), crate::game::Roster::default(), Options::default());
        let (_, seen) = frame(&mut r, &mut h, &ectx);
        assert!(has(&seen, "Ready?"), "a Ready? toggle: {:?}", seen.iter().map(|s| &s.text).collect::<Vec<_>>());
        assert!(!has(&seen, "Rematch"), "no host-only Rematch button");
        assert!(!has(&seen, "Not ready") && !has(&seen, "Tap Not ready to cancel"));
        // The bots are ready (let a few frames pass); nothing counts down until I am.
        for _ in 0..90 {
            let (t, seen) = frame(&mut r, &mut h, &ectx);
            assert!(matches!(t, Transition::None));
            assert!(!has(&seen, "Tap Not ready to cancel"));
        }
        assert!(r.countdown_ms().is_none() && !r.is_ready());
        // Tap Ready?: everyone is ready, so the 3-2-1 starts.
        assert!(matches!(r.act(ResultsAction::Ready), Transition::None));
        let mut seen = Vec::new();
        for _ in 0..30 {
            seen = frame(&mut r, &mut h, &ectx).1;
            if r.countdown_ms().is_some() {
                break;
            }
        }
        let ms = r.countdown_ms().expect("the countdown started");
        assert!(ms > 1_000, "{ms}");
        assert!(has(&seen, "Not ready"), "the button reads Not ready");
        assert!(has(&seen, "Tap Not ready to cancel"));
        let big = seen.iter().find(|s| matches!(s.text.as_str(), "3" | "2" | "1") && s.rect.height() > 60.0).expect("the big number");
        // The overlay sits above the button, which stays tappable.
        let l = r.layout(&h.ctx(0.0, 0.0));
        let cancel = seen.iter().find(|s| s.text == "Tap Not ready to cancel").unwrap();
        assert!(cancel.rect.max.y < l.ready.min.y && big.rect.max.y < l.ready.min.y);
        assert!(l.ready.height() >= 64.0, "a big button");
        // Not ready cancels it for everyone (once the 400 ms after the Ready tap are over).
        for _ in 0..13 {
            frame(&mut r, &mut h, &ectx);
        }
        assert!(matches!(r.act(ResultsAction::Ready), Transition::None));
        for _ in 0..30 {
            seen = frame(&mut r, &mut h, &ectx).1;
        }
        assert!(r.countdown_ms().is_none());
        assert!(has(&seen, "Ready?") && !has(&seen, "Tap Not ready to cancel"));
        // Ready again: it restarts from 3 and runs to the match.
        assert!(matches!(r.act(ResultsAction::Ready), Transition::None));
        let mut to_game = false;
        for _ in 0..30 * 6 {
            if let Transition::To(s) = frame(&mut r, &mut h, &ectx).0 {
                assert_eq!(s.kind(), ScreenKind::Game);
                to_game = true;
                break;
            }
        }
        assert!(to_game, "at 0 the screen hands over to the match");
    }
    /// A finished practice duel on the results screen (the bots are ready).
    fn results_screen(h: &mut Harness, ectx: &egui::Context) -> ResultsScreen {
        let mut m = PracticeMatch::new(PracticeKind::Duel, Difficulty::Easy, "Me", 0, 7);
        m.set_autopilot(true);
        m.start();
        let mut t = 0.0;
        while !m.finished() && t < 600.0 {
            m.advance(0.05);
            t += 0.05;
        }
        assert!(m.finished());
        let mut r = ResultsScreen::new(m.into(), crate::game::Roster::default(), Options::default());
        for _ in 0..90 {
            frame(&mut r, h, ectx);
        }
        r
    }

    #[test]
    fn during_the_countdown_the_button_only_cancels_and_a_double_tap_is_one_tap() {
        let mut h = Harness::new();
        let ectx = egui::Context::default();
        theme::install(&ectx);
        let mut r = results_screen(&mut h, &ectx);
        r.act(ResultsAction::Ready);
        for _ in 0..30 {
            frame(&mut r, &mut h, &ectx);
            if r.countdown_ms().is_some() {
                break;
            }
        }
        assert!(r.countdown_ms().is_some() && r.is_ready());
        for _ in 0..13 {
            frame(&mut r, &mut h, &ectx); // past the 400 ms after the Ready tap
        }
        // Tap Not ready, then tap again at once (the label has not caught up yet): still not ready.
        r.act(ResultsAction::Ready);
        assert!(!r.is_ready());
        r.act(ResultsAction::Ready);
        assert!(!r.is_ready(), "a second tap inside the 400 ms is ignored");
        // Even once the lock is over, while a 3-2-1 shows the button sends Not ready, never Ready.
        for _ in 0..13 {
            frame(&mut r, &mut h, &ectx);
        }
        assert!(r.countdown_ms().is_none(), "the host cancelled it");
        r.act(ResultsAction::Ready);
        assert!(r.is_ready(), "with no countdown the button is the Ready toggle again");
        for _ in 0..30 {
            frame(&mut r, &mut h, &ectx);
            if r.countdown_ms().is_some() {
                break;
            }
        }
        assert!(r.countdown_ms().is_some());
        // The tap is still in flight (local flag false, the countdown still up): another tap never re-readies.
        r.m.as_mut().unwrap().client_command(|client| client.set_ready(false));
        for _ in 0..13 {
            r.tap_lock = 0.0;
            r.act(ResultsAction::Ready);
            assert!(!r.is_ready());
        }
    }

    /// An online host's results screen after a played match, with `guests` still seated.
    fn online_results(guests: &[(&str, u8)]) -> ResultsScreen {
        let mut m = crate::online::session::OnlineMatch::demo_host("Alex", 0, guests, 0);
        m.set_autopilot(true);
        m.start().unwrap();
        for _ in 0..(600.0 / 0.05) as usize {
            let _ = m.advance(0.05);
            if *m.me().phase() == ClientPhase::Results {
                break;
            }
        }
        assert_eq!(*m.me().phase(), ClientPhase::Results);
        ResultsScreen::new(m.into(), crate::game::Roster::default(), Options::default())
    }

    #[test]
    fn the_online_hosts_hold_starts_the_next_match_now_with_the_unready_and_one_countdown() {
        let mut h = Harness::new();
        let ectx = egui::Context::default();
        theme::install(&ectx);
        let mut r = online_results(&[("Sam", 1)]);
        assert!(r.is_online_host());
        for _ in 0..3 {
            frame(&mut r, &mut h, &ectx);
        }
        assert!(!r.ready_of(r.me) && r.player_count() == 2, "nobody is ready");
        // The gesture: a one-second hold is the force; the release afterwards toggles nothing.
        let mut asked = Vec::new();
        for _ in 0..70 {
            asked.extend(r.hold.step(true, 1.0 / 60.0));
        }
        asked.extend(r.hold.step(false, 1.0 / 60.0));
        assert_eq!(asked, vec![HoldOut::Force]);
        let _ = r.act(ResultsAction::ForceStart);
        let mut went = false;
        for _ in 0..40 {
            let (t, _) = frame(&mut r, &mut h, &ectx);
            if matches!(t, Transition::To(_)) {
                went = true;
                break;
            }
        }
        assert!(went, "the next match began without waiting for Sam");
        assert!(!r.go, "and its own 3-2-1 is the game screen's: one countdown");
    }

    #[test]
    fn a_forced_start_from_results_needs_two_seats() {
        let mut h = Harness::new();
        let ectx = egui::Context::default();
        theme::install(&ectx);
        let mut r = online_results(&[("Sam", 1)]);
        let sam = r.m.as_ref().and_then(|m| m.me().lobby()).unwrap().players.iter().find(|p| p.name == "Sam").unwrap().slot;
        r.m.as_mut().unwrap().online_mut().unwrap().kick(sam);
        for _ in 0..5 {
            frame(&mut r, &mut h, &ectx);
        }
        let _ = r.act(ResultsAction::ForceStart);
        assert_eq!(r.toast.as_ref().map(|t| t.0.as_str()), Some("You need at least 2 players to start."));
    }

    #[test]
    fn going_to_the_background_on_results_sends_not_ready() {
        let mut h = Harness::new();
        let ectx = egui::Context::default();
        theme::install(&ectx);
        let mut r = results_screen(&mut h, &ectx);
        r.act(ResultsAction::Ready);
        for _ in 0..3 {
            frame(&mut r, &mut h, &ectx);
        }
        assert!(r.is_ready() && r.ready_of(r.me));
        let mut c = h.ctx(0.0, 0.0);
        r.on_background(&mut c);
        assert!(!r.is_ready(), "my flag is down at once");
        for _ in 0..30 {
            frame(&mut r, &mut h, &ectx);
        }
        assert!(!r.ready_of(r.me), "and the host's roster agrees");
        assert!(r.countdown_ms().is_none());
    }
}

#[cfg(test)]
mod scroll_tests {
    //! On a screen too short for 8 rows (320x480) the table scrolls: a drag
    //! on it moves the rows until the last one shows above READY, and a drag
    //! that starts on a row never presses a button it ends over.
    use super::*;
    use crate::audio::Audio;
    use crate::cli::Options;
    use crate::engine::Engine;
    use crate::game::{PracticeKind, PracticeMatch};
    use crate::haptics::NoHaptics;
    use crate::platform::data_dir::Profile;
    use crate::ui::screens::test_support::online;
    use decented_signet::relay::FakeNetwork;
    use twang_core::Difficulty;

    const SIZE: (f32, f32) = (320.0, 480.0);

    fn eight_row_engine() -> Engine {
        let mut m = PracticeMatch::new(PracticeKind::Duel, Difficulty::Easy, "Me", 0, 7);
        m.set_autopilot(true);
        m.start();
        let mut t = 0.0;
        while !m.finished() && t < 600.0 {
            m.advance(0.05);
            t += 0.05;
        }
        assert!(m.finished());
        let mut r = ResultsScreen::new(m.into(), crate::game::Roster::default(), Options::default());
        r.standings = (0..8u8).map(|s| PlayerResult { slot: s, name: format!("P{s}"), style: s.into(), goals: 1, lives_left: 0, stats: Default::default(), handicap: 10, out_by: None }).collect();
        let o = online("results-scroll", &FakeNetwork::new(), None);
        let dir = o.net_config().data_dir.clone();
        let mut e = Engine::new(Box::new(r), Audio::silent(), Box::new(NoHaptics::default()), Profile { onboarded: true, ..Profile::default() }, dir, Options::default(), o);
        e.opts.size = SIZE;
        e
    }

    fn step(e: &mut Engine, pos: Pos2, button: Option<bool>) {
        let mut events = vec![egui::Event::PointerMoved(pos)];
        if let Some(pressed) = button {
            events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
        }
        e.frame(1.0 / 60.0, Vec2::new(SIZE.0, SIZE.1), 1.0, egui::RawInput { events, ..Default::default() });
    }

    /// Press at `from`, move in 8-point steps to `to` (a frame each), release there.
    fn drag(e: &mut Engine, from: Pos2, to: Pos2) {
        step(e, from, None);
        step(e, from, Some(true));
        let n = ((to - from).length() / 8.0).ceil().max(1.0) as usize;
        for i in 1..=n {
            step(e, from + (to - from) * (i as f32 / n as f32), None);
        }
        step(e, to, Some(false));
        step(e, to, None);
    }

    /// (table window top, bottom, max scroll, READY's rectangle, scroll now, rows)
    fn state(e: &mut Engine) -> (f32, f32, f32, egui::Rect, f32, usize) {
        let mut out = None;
        e.with_screen::<ResultsScreen>(|s, ctx| {
            let l = s.layout(ctx);
            out = Some((l.table_top + 30.0, l.table_top + 30.0 + l.table_h, l.max_scroll, l.ready.to_egui(), s.scroll, s.standings.len()));
            Transition::None
        });
        out.unwrap()
    }

    #[test]
    fn dragging_the_table_brings_the_last_row_into_view_above_ready() {
        let mut e = eight_row_engine();
        step(&mut e, Pos2::new(5.0, 5.0), None);
        let (top, bottom, max, ready, scroll, n) = state(&mut e);
        assert!(max > 0.0, "8 rows scroll at 320x480");
        assert_eq!(scroll, 0.0);
        assert!(bottom <= ready.min.y, "the rows' window ends above READY: {bottom} vs {}", ready.min.y);
        // Before: the last row's bottom edge is below the window.
        let row_h = (max + (bottom - top)) / n as f32;
        assert!(top + n as f32 * row_h - scroll > bottom + 0.5, "the last row starts hidden");
        // Drag up from low in the window, further than the table can move.
        let x = 160.0;
        drag(&mut e, Pos2::new(x, bottom - 4.0), Pos2::new(x, bottom - 4.0 - (max + 24.0).min(bottom - top - 8.0)));
        let (_, _, _, _, moved, _) = state(&mut e);
        assert!(moved > 0.0, "the drag scrolled the table");
        // Drag again if the first was not long enough (the window may be short).
        for _ in 0..4 {
            if state(&mut e).4 >= max - 0.01 {
                break;
            }
            drag(&mut e, Pos2::new(x, bottom - 4.0), Pos2::new(x, top + 4.0));
        }
        let (top, bottom, max, ready, scroll, n) = state(&mut e);
        assert!((scroll - max).abs() < 0.01, "scrolled to the end: {scroll} of {max}");
        let last_bottom = top + n as f32 * row_h - scroll;
        assert!((last_bottom - bottom).abs() < 0.01 && last_bottom <= ready.min.y, "the last row ends at {last_bottom}, inside the window and above READY at {}", ready.min.y);
        // And back: dragging down returns the first row.
        drag(&mut e, Pos2::new(x, top + 4.0), Pos2::new(x, bottom - 4.0));
        drag(&mut e, Pos2::new(x, top + 4.0), Pos2::new(x, bottom - 4.0));
        assert!(state(&mut e).4 < max, "dragging down scrolls back");
    }

    #[test]
    fn a_drag_that_starts_on_a_row_never_presses_a_button() {
        let mut e = eight_row_engine();
        step(&mut e, Pos2::new(5.0, 5.0), None);
        let (top, bottom, _, ready, _, _) = state(&mut e);
        let leave = {
            let mut r = None;
            e.with_screen::<ResultsScreen>(|s, ctx| {
                r = Some(s.layout(ctx).leave.to_egui());
                Transition::None
            });
            r.unwrap()
        };
        let start = Pos2::new(160.0, (top + bottom) * 0.5);
        for end in [ready.center(), leave.center()] {
            drag(&mut e, start, end);
            let mut state_ok = false;
            e.with_screen::<ResultsScreen>(|s, _| {
                state_ok = !s.is_ready() && s.m.is_some();
                Transition::None
            });
            assert!(state_ok, "a drag from a row to {end:?} neither readied nor left");
            assert_eq!(e.kind(), ScreenKind::Results, "still on the results screen after a drag ending at {end:?}");
        }
        // Control: a plain tap on READY does ready up, so the test above could have failed.
        step(&mut e, ready.center(), None);
        step(&mut e, ready.center(), Some(true));
        step(&mut e, ready.center(), Some(false));
        step(&mut e, ready.center(), None);
        let mut readied = false;
        e.with_screen::<ResultsScreen>(|s, _| {
            readied = s.is_ready();
            Transition::None
        });
        assert!(readied, "a tap on READY is still a tap");
    }
}
