//! An online match, driven the same way as a practice match.
//!
//! * **Host:** a `HostAuthority` over `MuxHostTransport` — the host player's
//!   own zero-latency loopback link next to the QUIC host
//!   ([`super::host_link::HostLink`]) — plus the host player's own
//!   `ClientSession` (pattern from `twang-headless`). The authority refuses
//!   joiners whose attestation doesn't verify for their proven key.
//! * **Joiner:** one `ClientSession` over the QUIC join.
//!
//! Either way, a seat shows a persona only when this client has proof that
//! the seat's owner is in the lobby now (seat presence:
//! `ClientSession::verified_persona`), **and** its attestation verifies here
//! into a [`PersonaBook`]. Nothing rests on the host's word: the raw relay of
//! `Persona` messages proves who a key belongs to, not that its owner is
//! connected, and the app never reads it. Every online session gets a
//! presence signer from the runtime identity keys; practice and offline
//! have none.
//!
//! A host can fill seats with bots: [`OnlineMatch::add_bot`] and
//! friends drive a `twang_session::BotCrew` on the host player's own loopback
//! hub, once a frame in `step`; a bot seat reads as [`Seat::Bot`] and is never
//! recorded in the played-with book.
//!
//! The clock is real time (ms since the match object was made), or a manual
//! clock advanced by `advance(dt)` for screenshots and demos. Demo players
//! ("extras") are loopback sessions with optional bots: they fill a lobby for
//! screenshots and screen tests without a network.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use decented_signet::{PersonaInfo, PlayedWithBook};
use decented_net::Keys;
use nostr::PublicKey;
use twang_core::{Difficulty, Slot, Tunables, Vec2};
use twang_session::host::MAX_PLAYERS;
use twang_session::presence::signer_from_keys;
use twang_session::proto::LobbyView;
use twang_session::transport::{ClientNetEvent, ClientTransport, HostIdentity, HostNetEvent, HostTransport, LinkPath, PeerKey};
use twang_session::{
    BotCrew, BotPlayer, ClientPhase, ClientSession, HostAuthority, HostConfig, HostPhase, LoopClock, LoopbackConfig, LoopbackHub,
    MuxHostTransport, PeerPersona, SeatPersona, SeatPresenceState, SessionEvent, Style,
};

use crate::game::practice::BOT_NAMES;

use super::host_link::HostLink;
use super::persona::{admission_check, short_npub, unix_now, verify_peer, PeerStatus, PersonaBook, APP_ID};

// Host migration (the armed room): a child module, so it drives this
// match's private parts. See `docs/host-migration.md`, "App wiring".
#[path = "armed.rs"]
mod armed;
pub use armed::{
    arming_state, ended_reason, paused_reason, ArmingSetup, BackgroundSlot, CommandKey,
    CommandKind, MigrationState, BACKUP_LOST, BEHIND, RESUMED_NOTICE_MS, SECOND_FAILURE, STARTING,
};

/// What the lobby may show for one seat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Seat {
    /// Proven present, and its attestation verifies for the seat's key: the
    /// persona may be shown (and matched against contacts).
    Present(PersonaInfo),
    /// Not proven yet (the first 5 s): the plain `Hello` name and a spinner;
    /// no persona, no contact match, no memory of any earlier display.
    Checking,
    /// Never proved to be in this lobby (the seat-presence proof did not
    /// come): the plain `Hello` name and an "unverified" mark; never matched
    /// against contacts. Merely unproven: the attestation was not even looked at.
    Unproven,
    /// Proven present, but the attestation does not verify for the seat's
    /// key (expired, forged, for another key): the plain `Hello` name
    /// and an "unverified" mark; never matched against contacts.
    Unverified(String),
    /// Proven present, and it presented no attestation: a guest, playing nearby
    /// without signing in (or whose approval ran out during a nearby game). The
    /// plain `Hello` name and a neutral "not signed in"; no tick, no warning,
    /// never matched against contacts and never recorded.
    Guest,
    /// One of the host's bots: a bot name and a robot badge, no
    /// persona, no tick, no warning, never matched against contacts and never
    /// recorded. The host's say-so; it carries no identity, so it cannot lend one.
    Bot,
}

impl Seat {
    pub fn is_present(&self) -> bool {
        matches!(self, Seat::Present(_))
    }
}

/// Which clock drives the match.
#[derive(Clone)]
pub(crate) enum Clock {
    Real(Instant),
    Manual(Arc<AtomicU64>),
}

impl Clock {
    fn loop_clock(&self) -> LoopClock {
        match self {
            Clock::Real(t) => LoopClock::Real(*t),
            Clock::Manual(a) => LoopClock::Manual(a.clone()),
        }
    }

    fn now(&self) -> u64 {
        match self {
            Clock::Real(t) => t.elapsed().as_millis() as u64,
            Clock::Manual(a) => a.load(Ordering::Relaxed),
        }
    }
}

/// Who a Bluetooth joiner at the door is, for the host's Accept prompt. Never
/// the link's label (radio-supplied) and never the typed name alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Who {
    /// The attestation verifies for the key the link proved.
    Verified(PersonaInfo),
    /// It doesn't: only the proven runtime key is known.
    Unverified { npub: String },
    /// There is none: a guest, known only by the name it typed.
    Guest,
}

/// One Bluetooth joiner waiting for Accept or Kick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinPrompt {
    pub peer: PeerKey,
    pub who: Who,
    /// Whatever it typed as its name: unproven, shown only beside `who`.
    pub hello_name: String,
}

enum Role {
    /// `own`: the host player's runtime key (its seat is pinned to it).
    Host { host: Box<HostAuthority>, link: Option<HostLink>, own: Option<[u8; 32]>, _hub: LoopbackHub },
    Joiner,
}

struct Extra {
    session: ClientSession,
    bot: Option<BotPlayer>,
    /// The attestation it joined with (demos match it against contacts).
    persona: Option<PeerPersona>,
}

pub struct OnlineMatch {
    role: Role,
    me: ClientSession,
    clock: Clock,
    frac_ms: f64,
    /// Bot names handed out so far (rotates the practice list).
    bot_names_used: usize,
    extras: Vec<Extra>,
    /// Host only: the bots that fill seats. Loopback clients on the
    /// host player's own hub, so the authority seats them next to the network
    /// peers; driven every frame in [`OnlineMatch::step`] and dropped with the
    /// match (when the host leaves the room closes and they go with it).
    crew: Option<BotCrew>,
    /// Demo-only second hub the extras connect through (kept alive).
    _demo_hub: Option<LoopbackHub>,
    /// Demo-only: the host's key (a loopback link proves none), for guests.
    demo_host_key: Option<[u8; 32]>,
    autopilot: Option<BotPlayer>,
    fed: f64,
    left: bool,
    /// The attestation of every seat that is proven present, as this client
    /// verified it. Seats that are not `Present` are never in it.
    book: PersonaBook,
    /// The signed-in persona's played-with book: every other seat that is
    /// proven present with a verified attestation goes into it when a match
    /// starts.
    played: Option<PlayedWithBook>,
    /// When (match clock, ms) the last step ran, to notice the app was paused.
    last_step: u64,
    /// The seats that were `Present` at the last step before a pause.
    last_present: BTreeMap<Slot, Seat>,
    /// After a pause: those seats, until when (match clock, ms). A pause is
    /// the app out of the foreground (the Android clipboard overlay, the shade,
    /// another app): no frames run, the clock does, and every freshness window
    /// of the seat-presence proof lapses, so a seat would flash "unverified"
    /// until the next epoch round trip. For a short while the last state stands.
    held: BTreeMap<Slot, Seat>,
    grace_until: u64,
    /// The host key the held seats were proven under. Another key (a
    /// takeover) ends the hold: the new host never proved those seats.
    held_host: Option<[u8; 32]>,
    /// Seat names as the match protocol gave them (`Hello`), by slot, kept
    /// from the last lobby so they are still known when the match starts.
    names: BTreeMap<Slot, String>,
    /// The start (`seed`, `start_at`) the played-with book was last fed for: a
    /// match counts once per seat however often a host repeats its `Start`.
    recorded_start: Option<(u64, u64)>,
    /// The "something's wrong with the host" notice was handed out already
    /// (once per connection; the lobby screen may be rebuilt on the same one).
    problem_raised: bool,
    /// Where a Keep's pass is saved (the app's data directory), when this
    /// device joined as a player. See [`OnlineMatch::set_keeps_dir`].
    keeps_dir: Option<PathBuf>,
    /// A joiner that dialled the game itself over the LAN door or Bluetooth.
    nearby: bool,
    /// The attestation a joiner's link showed the host, until the player has
    /// been told that the host could not check it.
    own_attestation: Option<String>,
    /// Host migration: this device's armed role and what it needs
    /// (`armed.rs`). Inactive unless [`OnlineMatch::enable_migration`] or
    /// [`OnlineMatch::join_quic`] set it up.
    mig: armed::Migration,
}

/// The inbox relay every demo guest carries (so a demo book can address an invite).
pub const DEMO_INBOX_RELAY: &str = "wss://relay.demo.example";

/// A step this much later than the last is a pause (the app was out of the foreground).
const PAUSE_GAP_MS: u64 = 1_500;
/// A longer gap is not a "short pause": nothing is held across it. With the
/// 15 s freshness window and the grace below, a seat shows as Present at most
/// about 40 s after its last proof (15 + 20 + 5).
const PAUSE_MAX_MS: u64 = 20_000;
/// How long the last seat state stands after a short pause.
const PAUSE_GRACE_MS: u64 = 5_000;

/// Long enough for a demo lobby's guests to prove presence: the host's first
/// epoch, a round trip for the signatures, and a margin (virtual ms).
const PRESENCE_SETTLE_MS: u64 = 6_000;

/// A demo lobby guest.
#[derive(Clone, Copy)]
struct DemoGuest<'a> {
    name: &'a str,
    style: Style,
    /// Has a presence signer (otherwise its seat can never be proven).
    signs: bool,
    /// Its handicap in tenths.
    handicap: u8,
}

#[cfg(test)]
thread_local! {
    /// Screen tests that must be reproducible pin every seed a demo room draws.
    static FIXED_SEED: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// The seed a test pinned for this thread's demo rooms, if any (never outside tests).
fn fixed_seed() -> Option<u64> {
    #[cfg(test)]
    {
        FIXED_SEED.with(|s| s.get())
    }
    #[cfg(not(test))]
    {
        None
    }
}

#[cfg(test)]
thread_local! {
    /// Tests set the clock seats are re-checked by this many seconds ahead.
    pub(crate) static SEAT_CLOCK_AHEAD: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Unix seconds now, for checking whether a seat's attestation is still good.
fn seat_clock() -> u64 {
    #[cfg(test)]
    {
        unix_now() + SEAT_CLOCK_AHEAD.with(|s| s.get())
    }
    #[cfg(not(test))]
    {
        unix_now()
    }
}

fn seed_now() -> u64 {
    if let Some(s) = fixed_seed() {
        return s;
    }
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1)
}

/// How a hosted room treats personas.
pub struct HostPersonas {
    /// The host player's own runtime key and attestation (its seat).
    pub own: Option<PeerPersona>,
    /// Refuse joiners whose attestation doesn't verify (real rooms).
    pub require: bool,
    /// ...except people close by, over the LAN or Bluetooth door, who play as
    /// guests (`HostConfig::nearby_guests`; rooms a phone hosts).
    pub nearby_guests: bool,
}

impl OnlineMatch {
    /// Host a real room over the QUIC host: `own` is this install's runtime
    /// key and attestation, `keys` the runtime keys (they sign this seat's
    /// presence); joiners without a valid attestation are refused, unless they
    /// are close by (the LAN or Bluetooth door): those play as guests.
    pub fn host(link: HostLink, own: PeerPersona, keys: &Keys, room_name: &str, my_name: &str, style: Style, tunables: Tunables) -> OnlineMatch {
        let personas = HostPersonas { own: Some(own), require: true, nearby_guests: true };
        Self::host_on(Clock::Real(Instant::now()), Box::new(link.clone()), Some(link), personas, Some(keys), room_name, my_name, style, tunables)
    }

    /// `keys`: the runtime keys that sign the host seat's presence (`None`:
    /// no signer, every seat reads unverified).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn host_on(
        clock: Clock,
        remote: Box<dyn HostTransport>,
        link: Option<HostLink>,
        personas: HostPersonas,
        keys: Option<&Keys>,
        room_name: &str,
        my_name: &str,
        style: Style,
        tunables: Tunables,
    ) -> OnlineMatch {
        let hub = LoopbackHub::new(clock.loop_clock(), seed_now());
        let mux = MuxHostTransport::new(hub.host(), remote);
        let own = personas.own.as_ref().map(|p| p.pubkey);
        let own_link = personas.own.as_ref().map(|p| (p.attestation.clone(), p.inbox_relays.clone()));
        let cfg = HostConfig {
            room_name: room_name.to_string(),
            tunables,
            seed: fixed_seed(),
            require_persona: personas.require.then(admission_check),
            host_pubkey: own,
            initial_balls: None,
            // Online, the first ball goes to a random field.
            first_ball_to: None,
            // A phone host rematches on its own when everyone is ready.
            auto_rematch: true,
            nearby_guests: personas.nearby_guests,
        };
        let mut host = HostAuthority::new(Box::new(mux), cfg);
        let mut me = ClientSession::new(Box::new(hub.connect_own(LoopbackConfig::PERFECT, personas.own)), my_name, style);
        if let Some((attestation, relays)) = &own_link {
            // The host seat's name and relays are in its epoch entry too.
            me.set_own_inbox_relays(attestation.as_deref(), relays);
        }
        match (keys, own) {
            (Some(k), Some(own_key)) if k.public_key().to_bytes() == own_key => {
                // The host signs its own seat; its loopback client only needs
                // to know it is the host's.
                let (pubkey, signer) = signer_from_keys(k);
                host.set_presence_signer(pubkey, signer);
                me.set_host_seat(pubkey);
            }
            (Some(_), _) => log::error!("[online] the runtime keys are not the host seat's key: no presence signer"),
            (None, _) => {}
        }
        let crew = BotCrew::new(hub.clone(), Difficulty::Normal, seed_now());
        let mut m = OnlineMatch {
            role: Role::Host { host: Box::new(host), link, own, _hub: hub },
            me,
            clock,
            frac_ms: 0.0,
            bot_names_used: 0,
            extras: Vec::new(),
            crew: Some(crew),
            _demo_hub: None,
            demo_host_key: None,
            autopilot: None,
            fed: 0.0,
            left: false,
            book: PersonaBook::default(),
            played: None,
            last_step: 0,
            last_present: BTreeMap::new(),
            held: BTreeMap::new(),
            grace_until: 0,
            held_host: None,
            names: BTreeMap::new(),
            recorded_start: None,
            problem_raised: false,
            keeps_dir: None,
            nearby: false,
            own_attestation: None,
            mig: armed::Migration::default(),
        };
        m.step(0);
        m
    }

    /// Join over `transport` (the QUIC join); `keys` are the runtime keys
    /// that sign this seat's presence.
    pub fn join(transport: Box<dyn ClientTransport>, my_name: &str, style: Style, keys: &Keys) -> OnlineMatch {
        Self::join_on(Clock::Real(Instant::now()), transport, my_name, style, Some(keys))
    }

    /// As [`OnlineMatch::join`] on any clock; `keys: None` joins without a
    /// presence signer (every seat reads unverified).
    pub(crate) fn join_on(clock: Clock, transport: Box<dyn ClientTransport>, my_name: &str, style: Style, keys: Option<&Keys>) -> OnlineMatch {
        let mut me = ClientSession::new(transport, my_name, style);
        if let Some(k) = keys {
            let (pubkey, signer) = signer_from_keys(k);
            me.set_presence_signer(pubkey, signer);
        }
        OnlineMatch {
            role: Role::Joiner,
            me,
            clock,
            frac_ms: 0.0,
            bot_names_used: 0,
            extras: Vec::new(),
            crew: None,
            _demo_hub: None,
            demo_host_key: None,
            autopilot: None,
            fed: 0.0,
            left: false,
            book: PersonaBook::default(),
            played: None,
            last_step: 0,
            last_present: BTreeMap::new(),
            held: BTreeMap::new(),
            grace_until: 0,
            held_host: None,
            names: BTreeMap::new(),
            recorded_start: None,
            problem_raised: false,
            keeps_dir: None,
            nearby: false,
            own_attestation: None,
            mig: armed::Migration::default(),
        }
    }

    /// A hosted lobby with loopback guests on a manual clock (screenshots,
    /// screen tests): `guests` join (with bots that play), `pending` stay on
    /// the confirm screen. Every guest proves presence, and the lobby has run
    /// long enough for all of them to show as present.
    pub fn demo_host(my_name: &str, color: u8, guests: &[(&str, u8)], pending: usize) -> OnlineMatch {
        let guests: Vec<(&str, Style)> = guests.iter().map(|(n, c)| (*n, Style::palette(*c))).collect();
        Self::demo_host_styled(my_name, Style::palette(color), &guests, pending)
    }

    /// As [`OnlineMatch::demo_host`], with each seat's look given as a [`Style`].
    pub fn demo_host_styled(my_name: &str, style: Style, guests: &[(&str, Style)], pending: usize) -> OnlineMatch {
        let guests: Vec<DemoGuest> = guests.iter().map(|(n, c)| DemoGuest { name: n, style: *c, signs: true, handicap: 10 }).collect();
        let mut m = Self::demo_lobby(my_name, style, &guests, pending);
        m.run_for(PRESENCE_SETTLE_MS);
        m
    }

    /// Five seats for the layout tests: me (a long name), then four guests with
    /// long names and handicaps from x0.5 to x1.5; two of them are ready.
    pub fn demo_handicap_lobby(my_name: &str) -> OnlineMatch {
        let g = |name, color, handicap| DemoGuest { name, style: Style::palette(color), signs: true, handicap };
        let guests = [g("Maximilian12", 1, 5), g("Wilhelmina", 3, 15), g("Sam", 5, 10), g("Jo", 6, 12)];
        let mut m = Self::demo_lobby(my_name, Style::palette(0), &guests, 0);
        m.run_for(PRESENCE_SETTLE_MS);
        for e in m.extras.iter_mut().filter(|e| e.session.lobby().is_some_and(|l| l.players.iter().any(|p| Some(p.slot) == e.session.my_slot() && (p.name == "Wilhelmina" || p.name == "Jo")))) {
            e.session.set_ready(true);
        }
        m.run_for(200);
        m
    }

    /// The seat-presence demo: the host, Sam (proves presence: `Present`),
    /// Jo (cannot prove it, joined long ago: `Unverified`) and Kim (cannot
    /// prove it, joined just now: `Checking`). Both Jo and Kim carry genuine
    /// attestations, as a ghost seat would.
    pub fn demo_presence_lobby(my_name: &str) -> OnlineMatch {
        let mut m = Self::demo_lobby(my_name, Style::palette(0), &[DemoGuest { name: "Sam", style: Style::palette(1), signs: true, handicap: 10 }, DemoGuest { name: "Jo", style: Style::palette(3), signs: false, handicap: 10 }], 0);
        m.run_for(PRESENCE_SETTLE_MS);
        let demo = m._demo_hub.take().expect("demo hub");
        m.add_guest(&demo, DemoGuest { name: "Kim", style: Style::palette(5), signs: false, handicap: 10 }, 2);
        m._demo_hub = Some(demo);
        m
    }

    /// The identity demo: the host, then "jojo", "Sam" and "Riley" (all `Present`),
    /// "Mo" (cannot prove presence: unproven) and "Kim" (just joined:
    /// `Checking`). Every guest carries a genuine attestation. Tests and the
    /// `lobby-presence` scene put "jojo" among the viewer's contacts under
    /// another label, and a *different* key under the label "Sam", so the
    /// "Sam" seat is a lure.
    pub fn demo_a22_lobby(my_name: &str) -> OnlineMatch {
        let guests = [
            DemoGuest { name: "jojo", style: Style::palette(1), signs: true, handicap: 10 },
            DemoGuest { name: "Sam", style: Style::palette(3), signs: true, handicap: 10 },
            DemoGuest { name: "Riley", style: Style::palette(5), signs: true, handicap: 10 },
            DemoGuest { name: "Mo", style: Style::palette(6), signs: false, handicap: 10 },
        ];
        let mut m = Self::demo_lobby(my_name, Style::palette(0), &guests, 0);
        m.run_for(PRESENCE_SETTLE_MS);
        let demo = m._demo_hub.take().expect("demo hub");
        m.add_guest(&demo, DemoGuest { name: "Kim", style: Style::palette(2), signs: false, handicap: 10 }, guests.len());
        m._demo_hub = Some(demo);
        m
    }

    /// Tests: the host (me, idle), one person who leaves as play begins and three bots,
    /// stepped until the people are out and only bots are left. A few tries: the bots'
    /// own play can knock one another out first (the match then just ends).
    #[cfg(test)]
    pub(crate) fn demo_bots_left(my_name: &str) -> OnlineMatch {
        for attempt in 0..8u64 {
            // Fixed seeds, one per try, so a failure here can be reproduced.
            FIXED_SEED.with(|s| s.set(Some(0xB075_0000 + attempt)));
            let guest = DemoGuest { name: "Sam", style: Style::palette(1), signs: true, handicap: 10 };
            let mut m = Self::demo_lobby(my_name, Style::palette(0), &[guest], 0);
            FIXED_SEED.with(|s| s.set(None));
            m.run_for(PRESENCE_SETTLE_MS);
            m.extras[0].bot = None;
            for _ in 0..3 {
                m.add_bot().expect("a bot");
            }
            m.run_for(500);
            m.start().expect("start");
            let mut guest_left = false;
            for _ in 0..12_000 {
                m.step(10);
                if !guest_left && *m.me.phase() == ClientPhase::Playing {
                    m.extras[0].session.leave();
                    guest_left = true;
                }
                if m.me.only_bots_left() {
                    // Hold it for a second more: a screen test then runs a few frames
                    // on it, and the bots must not finish the match under its feet.
                    m.run_for(1_000);
                    if m.me.only_bots_left() {
                        return m;
                    }
                    break;
                }
                // The bots finished it first (or the match is over): try the next seed.
                if matches!(*m.me.phase(), ClientPhase::Over | ClientPhase::Results) {
                    break;
                }
            }
        }
        panic!("never reached a match with only bots left");
    }

    /// The persona key behind the demo guest called `name` (tests and demo
    /// scenes: to put it among a viewer's contacts).
    pub(crate) fn guest_persona(&self, name: &str) -> PublicKey {
        let players = self.lobby().expect("lobby").players;
        let e = self
            .extras
            .iter()
            .find(|e| e.session.my_slot().is_some_and(|slot| players.iter().any(|p| p.slot == slot && p.name == name)))
            .expect("guest");
        let att = e.persona.as_ref().and_then(|p| p.attestation.clone()).expect("attestation");
        decented_signet::verify_attestation(APP_ID, att.as_bytes(), &PublicKey::from_slice(&e.persona.as_ref().unwrap().pubkey).unwrap(), unix_now()).expect("genuine").persona
    }

    /// Screen tests: the loopback guest called `name` taps Ready (or takes it back).
    #[cfg(test)]
    pub fn demo_guest_ready(&mut self, name: &str, ready: bool) {
        for e in self.extras.iter_mut().filter(|e| e.session.lobby().is_some_and(|l| l.players.iter().any(|p| Some(p.slot) == e.session.my_slot() && p.name == name))) {
            e.session.set_ready(ready);
        }
    }

    /// Run the lobby's clock forward `ms` (manual clock only).
    pub fn run_for(&mut self, ms: u64) {
        for _ in 0..ms / 10 {
            self.step(10);
        }
    }

    /// A nearby lobby where nobody is signed in: names typed on each phone, no attestations.
    pub fn demo_signed_out_lobby(my_name: &str, guests: &[(&str, u8)]) -> OnlineMatch {
        let clock = Clock::Manual(Arc::new(AtomicU64::new(1)));
        let demo = LoopbackHub::new(clock.loop_clock(), 77);
        let remote = Box::new(DemoRemote { inner: demo.host(), lan_only: true });
        let (host_keys, host_persona) = signed_out(demo_persona());
        let host_key = host_persona.pubkey;
        let personas = HostPersonas { own: Some(host_persona), require: false, nearby_guests: false };
        let mut m = Self::host_on(clock, remote, None, personas, Some(&host_keys), my_name, my_name, Style::palette(0), Tunables::default());
        m.demo_host_key = Some(host_key);
        for (i, (name, colour)) in guests.iter().enumerate() {
            m.add_guest_as(&demo, DemoGuest { name, style: Style::palette(*colour), signs: true, handicap: 10 }, i, signed_out(demo_persona()));
        }
        m.run_for(PRESENCE_SETTLE_MS);
        m._demo_hub = Some(demo);
        m
    }

    fn demo_lobby(my_name: &str, style: Style, guests: &[DemoGuest], pending: usize) -> OnlineMatch {
        let clock = Clock::Manual(Arc::new(AtomicU64::new(1)));
        let demo = LoopbackHub::new(clock.loop_clock(), 77);
        let remote = Box::new(DemoRemote { inner: demo.host(), lan_only: false });
        let (host_keys, host_persona) = demo_persona();
        let host_key = host_persona.pubkey;
        let personas = HostPersonas { own: Some(host_persona), require: false, nearby_guests: false };
        let mut m = Self::host_on(clock, remote, None, personas, Some(&host_keys), my_name, my_name, style, Tunables::default());
        m.demo_host_key = Some(host_key);
        for (i, g) in guests.iter().enumerate() {
            m.add_guest(&demo, *g, i);
        }
        for _ in 0..pending {
            let link = demo.connect(LoopbackConfig::PERFECT);
            let ident = HostIdentity { name: my_name.to_string(), pubkey: String::new(), npub: String::new(), attestation: None, inbox_relays: Vec::new() };
            let session = ClientSession::new(Box::new(Confirming { inner: Box::new(link), host: ident }), "Guest", 0);
            m.extras.push(Extra { session, bot: None, persona: None });
        }
        m.settle(|m| m.lobby().is_some_and(|l| l.pending.len() >= pending));
        m._demo_hub = Some(demo);
        m
    }

    /// A loopback guest with its own throwaway runtime key and genuine
    /// attestation. `signs: false` makes a seat that cannot prove presence.
    fn add_guest(&mut self, demo: &LoopbackHub, g: DemoGuest, i: usize) {
        self.add_guest_as(demo, g, i, demo_persona());
    }

    fn add_guest_as(&mut self, demo: &LoopbackHub, g: DemoGuest, i: usize, (keys, persona): (Keys, PeerPersona)) {
        let link = demo.connect_as(LoopbackConfig { latency_ms: 10 + 15 * i as u32, jitter_ms: 2, lossy_loss: 0.0 }, Some(persona.clone()));
        let mut session = ClientSession::new(Box::new(link), g.name, g.style);
        session.set_handicap(g.handicap);
        session.set_own_inbox_relays(persona.attestation.as_deref(), &persona.inbox_relays);
        if let Some(host_key) = self.demo_host_key {
            session.set_host_pubkey(host_key);
        }
        if g.signs {
            let (pubkey, signer) = signer_from_keys(&keys);
            session.set_presence_signer(pubkey, signer);
        }
        self.extras.push(Extra { session, bot: Some(BotPlayer::new(Difficulty::Normal, 31 + i as u64)), persona: Some(persona) });
        self.settle(|m| m.extras.last().is_some_and(|e| e.session.my_slot().is_some()));
    }

    fn settle(&mut self, done: impl Fn(&OnlineMatch) -> bool) {
        for _ in 0..400 {
            if done(self) {
                return;
            }
            self.step(10);
        }
        log::warn!("online demo: did not settle");
    }

    // ── Accessors ──

    /// This device hosts the room: the room it opened (armed or not), or the
    /// room it took over as the promoted backup.
    pub fn is_host(&self) -> bool {
        matches!(self.role, Role::Host { .. }) || self.mig.hosts()
    }

    /// The room's authority: the armed room's committed one once armed (or
    /// after a takeover), else the native one.
    pub fn authority(&self) -> Option<&HostAuthority> {
        if let Some(a) = self.mig.authority() {
            return Some(a);
        }
        match &self.role {
            Role::Host { host, .. } => Some(host),
            Role::Joiner => None,
        }
    }

    /// The host's authority, mutably, for tests that act as the Keep (send a
    /// pass, remove a player).
    #[cfg(test)]
    pub fn authority_mut(&mut self) -> Option<&mut HostAuthority> {
        match &mut self.role {
            Role::Host { host, .. } => Some(host),
            Role::Joiner => None,
        }
    }

    pub fn link(&self) -> Option<&HostLink> {
        match &self.role {
            Role::Host { link, .. } => link.as_ref(),
            Role::Joiner => None,
        }
    }

    /// What `slot` may show: the persona only when the seat is
    /// proven present *and* its attestation verifies for its key; the plain
    /// `Hello` name with a spinner while it is being checked; the plain name
    /// with an "unverified" mark otherwise.
    pub fn seat(&self, slot: Slot) -> Seat {
        let live = self.live_seat(slot);
        // Just back from a short pause: keep what the seat showed until the
        // proof has had its round trip again (never longer than the grace).
        if !live.is_present() && self.now() < self.grace_until && !self.me().host_problem() {
            if let Some(Seat::Present(info)) = self.held.get(&slot) {
                return Seat::Present(info.clone());
            }
        }
        live
    }

    /// [`OnlineMatch::seat`] without the pause grace: what the session proves now.
    fn live_seat(&self, slot: Slot) -> Seat {
        match self.me().seat_presence(slot) {
            SeatPresenceState::Bot => Seat::Bot,
            SeatPresenceState::Checking => Seat::Checking,
            SeatPresenceState::Unverified => Seat::Unproven,
            SeatPresenceState::Present if self.me().verified_persona(slot).is_some_and(|p| p.attestation.is_none()) => Seat::Guest,
            SeatPresenceState::Present => match self.book.status(slot) {
                PeerStatus::Verified(info) => Seat::Present(info),
                // An approval that ran out during a nearby game: they need none here.
                PeerStatus::Unverified(_) if self.book.lapsed(slot) && self.nearby_seat(slot) => Seat::Guest,
                PeerStatus::Unverified(why) => Seat::Unverified(why),
            },
        }
    }

    /// Whether `slot` plays nearby as this phone knows it: a joiner by what it
    /// dialled itself, the host by the door that player came through. The
    /// host's own seat came through no door: it is nearby only in a room with
    /// no online side, where nobody needs an approval.
    fn nearby_seat(&self, slot: Slot) -> bool {
        match &self.role {
            Role::Host { host, link, .. } if host.host_slot() == Some(slot) => link.as_ref().is_some_and(|l| l.is_ready() && l.relays().1 == 0),
            Role::Host { host, .. } => host.seat_is_nearby(slot),
            Role::Joiner => self.nearby,
        }
    }

    /// This phone dialled the game itself over the LAN door or Bluetooth (never
    /// a code, a link, an invite or a Keep). See [`ClientSession::dialled_nearby`].
    pub fn dialled_nearby(&mut self) {
        self.nearby = true;
        self.client_command(|client| client.dialled_nearby());
    }

    /// What this joiner's link told the host about its player.
    pub fn set_own_proof(&mut self, attestation: Option<String>, relays: Vec<String>) {
        self.own_attestation = attestation.clone();
        self.client_command(move |client| client.set_own_inbox_relays(attestation.as_deref(), &relays));
    }

    /// True once: this player showed the host a valid attestation, and their
    /// own seat came back without one.
    pub fn take_unchecked_sign_in(&mut self) -> bool {
        let Some(slot) = self.me().my_slot() else { return false };
        let Some(seat) = self.me().verified_persona(slot).filter(|p| p.attestation.is_none()) else { return false };
        let Ok(key) = PublicKey::from_slice(&seat.pubkey) else { return false };
        self.own_attestation.take().is_some_and(|a| verify_peer(Some(a.as_bytes()), &key, unix_now()).is_verified())
    }

    /// The host sent a lobby that seats this player wrongly, so no seat can
    /// be trusted (sticky for the connection).
    pub fn host_problem(&self) -> bool {
        self.me().host_problem()
    }

    /// True once per connection, the first time the host is found out: the
    /// screen shows its "something's wrong" modal on it. Rebuilding the
    /// lobby screen on the same connection does not raise it again.
    pub fn take_host_problem(&mut self) -> bool {
        if self.me().host_problem() && !self.problem_raised {
            self.problem_raised = true;
            return true;
        }
        false
    }

    /// Host: someone in the room (this player included) plays as a guest, with
    /// no attestation. Such a room can't be protected: the switch to the
    /// backup checks every person again.
    pub fn has_guests(&self) -> bool {
        let Some(host) = self.authority() else { return false };
        host.lobby().players.iter().any(|p| !p.bot && (host.persona(p.slot).is_none_or(|q| q.attestation.is_none()) || self.live_seat(p.slot) == Seat::Guest))
    }

    /// Personas of the other seats that are proven present and verified (not
    /// this player's own).
    pub fn verified_personas(&self) -> Vec<PersonaInfo> {
        let me = self.me().my_slot();
        self.book.verified().into_iter().filter(|(s, _)| Some(*s) != me).map(|(_, i)| i).collect()
    }

    /// Joiners the host refused for their persona since the last call.
    pub fn take_refusals(&mut self) -> Vec<String> {
        match &mut self.role {
            Role::Host { host, .. } => host.take_refusals(),
            Role::Joiner => Vec::new(),
        }
    }

    /// This player's client, read-only. After a takeover the promoted
    /// device's own seat lives inside the migration role; it is read there.
    pub fn me(&self) -> &ClientSession {
        self.mig.client().unwrap_or(&self.me)
    }

    /// All screen-driven client changes pass through this command boundary.
    /// In an armed room the command waits for the role's next client frame,
    /// which journals it before local adoption, and this returns
    /// `R::default()` (so a `place_bumper` tap reads `false` there).
    pub fn client_command<R: Default>(&mut self, command: impl FnOnce(&mut ClientSession) -> R + 'static) -> R {
        self.client_command_as(CommandKind::Once, command)
    }

    /// [`Self::client_command`], saying how the command may wait in an armed
    /// room: an idempotent setting keeps only its newest value, and a tap is
    /// dropped once its frame passed while the route was frozen or latched.
    pub fn client_command_as<R: Default>(
        &mut self,
        kind: CommandKind,
        command: impl FnOnce(&mut ClientSession) -> R + 'static,
    ) -> R {
        if self.mig.defers_commands() {
            let now = self.session_now();
            self.mig.defer(
                kind,
                now,
                Box::new(move |c: &mut ClientSession| {
                    let _ = command(c);
                }),
            );
            return R::default();
        }
        command(&mut self.me)
    }

    pub fn my_slot(&self) -> Slot {
        self.me().my_slot().unwrap_or(0)
    }

    /// The lobby: the host's own (authoritative, with pending joiners), or
    /// the last one the host sent.
    pub fn lobby(&self) -> Option<LobbyView> {
        if let Some(a) = self.mig.authority() {
            return Some(a.lobby());
        }
        match &self.role {
            Role::Host { host, .. } => Some(host.lobby()),
            Role::Joiner => self.me().lobby().cloned(),
        }
    }

    /// The match's game-facing time: the clock, held while a room arms and
    /// switches (the armed room resumes at the frozen lobby's time).
    pub fn now(&self) -> u64 {
        self.session_now()
    }

    pub fn has_left(&self) -> bool {
        self.left
    }

    // ── Commands ──

    pub fn start(&mut self) -> Result<(), String> {
        if let Some(queued) = self.mig.host_op(armed::HostOp::Start) {
            return queued;
        }
        let now = self.now();
        match &mut self.role {
            Role::Host { host, .. } => host.start(now),
            Role::Joiner => Err("only the host can start".into()),
        }
    }

    /// Host: from the results back to the lobby, keeping everyone; the room
    /// code and LAN beacon are advertised again.
    pub fn to_lobby(&mut self) -> Result<(), String> {
        if self.mig.authority().is_some_and(|a| a.phase() != HostPhase::Results) {
            return Err("no finished match".into());
        }
        if let Some(queued) = self.mig.host_op(armed::HostOp::ToLobby) {
            return queued;
        }
        let now = self.now();
        match &mut self.role {
            Role::Host { host, .. } if host.phase() == HostPhase::Results => {
                host.to_lobby();
                host.update(now);
                Ok(())
            }
            Role::Host { .. } => Err("no finished match".into()),
            Role::Joiner => Err("only the host can go back to the lobby".into()),
        }
    }

    pub fn kick(&mut self, slot: Slot) {
        if self.mig.host_op(armed::HostOp::Kick(slot)).is_some() {
            return;
        }
        if let Role::Host { host, .. } = &mut self.role {
            host.kick(slot);
        }
    }

    // ── Bots (host only) ──

    /// Bots in the room now (host; 0 for a joiner).
    pub fn bots(&self) -> usize {
        if let Some(n) = self.mig.bots() {
            return n;
        }
        self.crew.as_ref().map_or(0, |c| c.len())
    }

    /// The one difficulty every bot plays at (host).
    pub fn bot_difficulty(&self) -> Difficulty {
        self.crew.as_ref().map_or(Difficulty::Normal, |c| c.difficulty())
    }

    /// Most bots this lobby can take now: seats left after the people.
    pub fn bots_room(&self) -> usize {
        match &self.role {
            Role::Host { host, .. } => MAX_PLAYERS.saturating_sub(host.human_count()),
            Role::Joiner => 0,
        }
    }

    /// Host, lobby only: add a bot (a name from practice's list). People plus
    /// bots are at most 8.
    pub fn add_bot(&mut self) -> Result<(), String> {
        self.mig.bots_fixed()?;
        let (Role::Host { host, .. }, Some(crew)) = (&self.role, self.crew.as_mut()) else { return Err("only the host adds bots".into()) };
        let used = crew.names();
        let name = (0..BOT_NAMES.len() * 2)
            .map(|i| {
                let base = BOT_NAMES[(self.bot_names_used + i) % BOT_NAMES.len()];
                if i < BOT_NAMES.len() { base.to_string() } else { format!("{base} 2") }
            })
            .find(|n| !used.contains(&n.as_str()))
            .unwrap_or_else(|| "Bot".to_string());
        let difficulty = crew.difficulty();
        crew.add_bot(host, difficulty, &name)?;
        self.bot_names_used += 1;
        Ok(())
    }

    /// Host, lobby only: remove the most recently added bot.
    pub fn remove_bot(&mut self) -> Result<bool, String> {
        self.mig.bots_fixed()?;
        let (Role::Host { host, .. }, Some(crew)) = (&self.role, self.crew.as_mut()) else { return Err("only the host removes bots".into()) };
        crew.remove_bot(host)
    }

    /// Host: one difficulty for every bot, now and later.
    pub fn set_bot_difficulty(&mut self, d: Difficulty) {
        if self.mig.bots_fixed().is_err() {
            return;
        }
        if let Some(crew) = self.crew.as_mut() {
            crew.set_difficulty(d);
        }
    }

    /// The host's say-so that `slot` is a bot.
    pub fn is_bot(&self, slot: Slot) -> bool {
        self.me().is_bot(slot)
    }

    /// A match is in play and only bots are alive (as this phone sees it): the host
    /// may end the game, everyone else is told so.
    pub fn only_bots_left(&self) -> bool {
        self.me().only_bots_left()
    }

    /// Host: end a match with only bots left (the results follow as usual).
    /// False, and nothing happens, for a joiner or when a person is still alive.
    pub fn end_early(&mut self) -> bool {
        if let Some(queued) = self.mig.host_op(armed::HostOp::EndEarly) {
            return queued.is_ok();
        }
        let now = self.now();
        match &mut self.role {
            Role::Host { host, .. } => host.end_early(now),
            Role::Joiner => false,
        }
    }

    /// Host: Bluetooth joiners that confirmed and wait to be let in, oldest
    /// first. Each is named by its verified persona, else by its short npub.
    pub fn join_prompts(&self) -> Vec<JoinPrompt> {
        let Role::Host { host, .. } = &self.role else { return Vec::new() };
        host.join_requests()
            .into_iter()
            .map(|r| {
                let who = match r.persona.as_ref().and_then(|p| Some((PublicKey::from_slice(&p.pubkey).ok()?, p))) {
                    Some((_, p)) if p.attestation.is_none() => Who::Guest,
                    Some((pk, p)) => match verify_peer(p.attestation.as_deref().map(str::as_bytes), &pk, unix_now()) {
                        PeerStatus::Verified(info) => Who::Verified(info),
                        PeerStatus::Unverified(_) => Who::Unverified { npub: short_npub(&pk) },
                    },
                    None => Who::Unverified { npub: "no key".into() },
                };
                JoinPrompt { peer: r.peer, who, hello_name: r.hello_name }
            })
            .collect()
    }

    /// Host: let a waiting Bluetooth joiner in.
    pub fn accept_pending(&mut self, peer: PeerKey) -> bool {
        // An armed room seats nobody new.
        if self.mig.bots_fixed().is_err() {
            return false;
        }
        match &mut self.role {
            Role::Host { host, .. } => host.accept_pending(peer),
            Role::Joiner => false,
        }
    }

    pub fn kick_pending(&mut self, peer: PeerKey) {
        if let Role::Host { host, .. } = &mut self.role {
            host.kick_pending(peer);
        }
    }

    /// Host: the Bluetooth door is being switched off. Drop everyone waiting
    /// at it (not banned); players already seated are untouched.
    pub fn drop_waiting_bluetooth(&mut self) {
        if let Role::Host { host, .. } = &mut self.role {
            host.drop_waiting_bluetooth();
        }
    }

    pub fn set_touches(&mut self, touches: &[Vec2]) {
        if self.autopilot.is_some() {
            return;
        }
        if self.mig.defers_commands() {
            // Applied inside the armed role's next client frame.
            self.mig.set_touches(touches);
        } else {
            self.me.set_touches(touches);
        }
    }

    pub fn set_autopilot(&mut self, on: bool) {
        self.autopilot = on.then(|| BotPlayer::new(Difficulty::Normal, 0xB0B));
    }

    pub fn autopilot(&self) -> bool {
        self.autopilot.is_some()
    }

    /// Leave: the host closes the room ("Host left" for everyone), a joiner
    /// disconnects. Idempotent.
    pub fn leave(&mut self) {
        if self.left {
            return;
        }
        self.left = true;
        // The armed role first: a standby device's player leaving keeps its
        // standby running (see `armed.rs`); any other role is dropped.
        self.leave_migration();
        match &mut self.role {
            Role::Host { host, .. } => host.shutdown(),
            Role::Joiner => self.me.leave(),
        }
    }

    // ── The frame ──

    /// Advance (manual clock: by `dt`; real clock: to now). Returns the local
    /// player's events.
    pub fn advance(&mut self, dt: f32) -> Vec<SessionEvent> {
        let ms = match &self.clock {
            Clock::Manual(_) => {
                self.frac_ms += dt.max(0.0) as f64 * 1000.0;
                let whole = self.frac_ms.floor();
                self.frac_ms -= whole;
                whole as u64
            }
            Clock::Real(_) => 0,
        };
        self.step(ms)
    }

    fn step(&mut self, ms: u64) -> Vec<SessionEvent> {
        let prev = self.now();
        if let Clock::Manual(a) = &self.clock {
            a.fetch_add(ms, Ordering::Relaxed);
        }
        let now = self.now();
        if self.left {
            return Vec::new();
        }
        let gap = now.saturating_sub(self.last_step);
        if self.last_step > 0 && (PAUSE_GAP_MS..=PAUSE_MAX_MS).contains(&gap) {
            self.grace_until = now + PAUSE_GRACE_MS;
            self.held = std::mem::take(&mut self.last_present);
            self.held_host = self.me().host_key();
        }
        self.last_step = now;
        let mut evs = if self.mig.is_plain() {
            self.confirm_rejoin();
            if let Role::Host { host, .. } = &mut self.role {
                host.update(now);
            }
            if let Some(crew) = self.crew.as_mut() {
                crew.update(now);
            }
            for e in &mut self.extras {
                if let Some(b) = e.bot.as_mut() {
                    b.drive(&mut e.session, now);
                }
                e.session.update(now);
            }
            if let Some(ap) = self.autopilot.as_mut() {
                ap.drive(&mut self.me, now);
            }
            self.me.update(now)
        } else {
            // Arming, switching, armed, taking over or hosting after a
            // takeover: the role drives the authority and the client.
            self.drive_migration(now)
        };
        if let Some(reason) = self.mig.take_end_notice() {
            // A host that left after a takeover ends the room as a native
            // host's leave does.
            evs.push(if reason == armed::HOST_LEFT {
                SessionEvent::HostLeft
            } else {
                SessionEvent::Disconnected(reason)
            });
        }
        self.save_keep_passes(&evs);
        self.drop_held_for_changed_seats(&evs);
        // A host found lying, or another host after a takeover, keeps nothing
        // on screen that the live proof does not show.
        if self.me().host_problem() || self.me().host_key() != self.held_host {
            self.held.clear();
        }
        self.check_personas();
        if now >= self.grace_until {
            self.held.clear();
        }
        self.last_present = (0..MAX_PLAYERS as Slot).filter_map(|s| Some((s, self.live_seat(s))).filter(|(_, st)| st.is_present())).collect();
        if let Some(l) = self.lobby() {
            self.names = l.players.iter().map(|p| (p.slot, p.name.clone())).collect();
        }
        if evs.iter().any(|e| matches!(e, SessionEvent::CountdownStarted)) {
            self.record_played_with();
        }
        let real_ms = now.saturating_sub(prev);
        if let Some((st, step)) = self.me().sim().map(|sim| (sim.time(), sim.tunables().sim_step as f64)) {
            self.fed += (real_ms as f64 / 1000.0).min(0.1);
            if self.fed < st || self.fed - st > step + 1e-6 {
                self.fed = st;
            }
        }
        evs
    }

    /// A seat that changed hands while the app was paused is never held: the
    /// old occupant's label and tick must not land on the new one.
    /// The session reports every way a seat loses or changes its persona (a new
    /// key, a `Persona` without one, a `Lobby` that drops the slot) as
    /// `PersonaChanged`; a slot whose lobby name differs from before is dropped too.
    fn drop_held_for_changed_seats(&mut self, evs: &[SessionEvent]) {
        for e in evs {
            if let SessionEvent::PersonaChanged { slot } = e {
                self.held.remove(slot);
            }
        }
        if self.held.is_empty() {
            return;
        }
        let now_names: BTreeMap<Slot, String> = self.lobby().map(|l| l.players.iter().map(|p| (p.slot, p.name.clone())).collect()).unwrap_or_default();
        self.held.retain(|slot, _| now_names.get(slot).is_some_and(|n| self.names.get(slot) == Some(n)));
    }

    /// The personas of the other seats that are `Present` now, ignoring any
    /// pause hold: what every decision (not display) goes by.
    pub fn live_seated_personas(&self) -> std::collections::HashSet<nostr::PublicKey> {
        let me = self.me().my_slot();
        (0..MAX_PLAYERS as Slot)
            .filter(|s| Some(*s) != me)
            .filter_map(|s| if let Seat::Present(info) = self.live_seat(s) { Some(info.persona) } else { None })
            .collect()
    }

    /// Save the Keeps this match's host hands passes for to `dir` (My Keeps).
    /// Without it a pass is dropped. Set for a joined match only.
    pub fn set_keeps_dir(&mut self, dir: PathBuf) {
        self.keeps_dir = Some(dir);
    }

    /// A Keep that admitted this player sent a pass (the session only
    /// surfaces one whose host key is the key the link proved): save the Keep
    /// to My Keeps exactly as a completed invite join would, and join nothing.
    /// The same pass again changes nothing (`record_join` replaces by host key).
    /// Only from a host whose welcome carried an attestation that verifies: a
    /// nearby host may have none, and My Keeps is no place for a name it typed.
    fn save_keep_passes(&mut self, evs: &[SessionEvent]) {
        let Some(dir) = self.keeps_dir.as_deref() else { return };
        for ev in evs {
            let SessionEvent::KeepPass { host_key, secret } = ev else { continue };
            let vouched = self.me.host_identity().is_some_and(|h| {
                let key = PublicKey::from_hex(&h.pubkey);
                key.is_ok_and(|k| verify_peer(h.attestation.as_deref().map(str::as_bytes), &k, unix_now()).is_verified())
            });
            if !vouched {
                log::info!("keeps: a pass from a host that is not verified: not saved");
                continue;
            }
            let name = self.me.host_identity().map(|h| h.name.clone());
            match crate::keeps::record_join(dir, host_key, secret, name.as_deref(), crate::keeps::unix_now()) {
                Ok(true) => log::info!("keeps: saved {} from the Keep's pass", crate::keeps::describe(&crate::keeps::KeepInvite { host_key: *host_key, secret: *secret })),
                Ok(false) => {}
                Err(e) => log::warn!("keeps: could not save the Keep's pass: {e}"),
            }
        }
    }

    /// Hand the match the signed-in persona's played-with book.
    pub fn set_played_with(&mut self, book: Option<PlayedWithBook>) {
        self.played = book;
    }

    /// A match is starting: every other seat that is Present with a verified
    /// attestation goes into the played-with book (attestation, runtime key,
    /// the name its `Hello` gave, its inbox relays, now). Seats that are
    /// Checking, Unproven or Unverified are never recorded.
    fn record_played_with(&mut self) {
        let Some(book) = self.played.clone() else { return };
        // A host can repeat `Start`; a match counts once per seat.
        let started = self.me().start_info().map(|i| (i.seed, i.start_at));
        if started.is_some() && started == self.recorded_start {
            return;
        }
        self.recorded_start = started;
        let me = self.me().my_slot();
        let now = unix_now();
        for slot in 0..MAX_PLAYERS as Slot {
            // A bot seat is never recorded, whatever the host claims about it.
            if Some(slot) == me || self.me().is_bot(slot) {
                continue;
            }
            let Seat::Present(info) = self.live_seat(slot) else { continue };
            let Some(seat) = self.me().verified_persona(slot) else { continue };
            let Some(att) = seat.attestation.as_deref().and_then(|a| std::str::from_utf8(a).ok()) else { continue };
            let name = self.names.get(&slot).map(String::as_str).unwrap_or("");
            // The host's own relays are also in its signed welcome, which the
            // transport proved; prefer those to what the host relays about itself.
            let proven_host_relays = self
                .me()
                .host_identity()
                .filter(|h| h.pubkey == info.runtime.to_hex() && !h.inbox_relays.is_empty())
                .map(|h| h.inbox_relays.clone());
            let relays = proven_host_relays.as_deref().unwrap_or(&seat.inbox_relays);
            if let Err(e) = book.record(att, &info.runtime, name, relays, now) {
                log::info!("played-with: slot {slot} not recorded: {e}");
            }
        }
    }

    /// Verify the attestation of every seat that is proven present (cheap when
    /// unchanged). A seat that is `Checking` or `Unverified` is not offered to
    /// the book at all, so it can never show a persona, and nothing of an
    /// earlier display carries over to it.
    fn check_personas(&mut self) {
        let pin = self.persona_pin();
        let mut proven: BTreeMap<Slot, SeatPersona> = BTreeMap::new();
        for slot in 0..MAX_PLAYERS as Slot {
            if let Some(seat) = self.me().verified_persona(slot) {
                proven.insert(slot, seat.clone());
            }
        }
        self.book.refresh(&proven, pin, seat_clock());
    }

    /// The host's seat and the key it must carry: our own key when we host,
    /// else the host key our presence check uses (the one the host proved
    /// when we connected; the promoted standby's after a takeover).
    pub(crate) fn persona_pin(&self) -> Option<(Slot, [u8; 32])> {
        let pinned = match &self.role {
            Role::Host { own, .. } => *own,
            Role::Joiner => self.me().host_key(),
        };
        let host_slot = self.me().lobby().and_then(|l| l.host_slot);
        match (host_slot, pinned) {
            (Some(s), Some(k)) => Some((s, k)),
            _ => None,
        }
    }

    /// Seconds the local sim trails real time (render extrapolation).
    pub fn render_lead(&self) -> f32 {
        let Some(sim) = self.me().sim() else { return 0.0 };
        (self.fed - sim.time()).clamp(0.0, sim.tunables().sim_step as f64) as f32
    }

    /// Results are in (the host's and ours).
    pub fn finished(&self) -> bool {
        let mine = *self.me().phase() == ClientPhase::Results;
        if let Some(a) = self.mig.authority() {
            return mine && a.phase() == HostPhase::Results;
        }
        match &self.role {
            Role::Host { host, .. } => mine && host.phase() == HostPhase::Results,
            Role::Joiner => mine,
        }
    }
}

impl Drop for OnlineMatch {
    fn drop(&mut self) {
        self.leave();
        // A standby whose player left runs on with no screen: the match moves
        // to the install's background slot (`Online::tick` pumps it) instead.
        if let Some(slot) = self.mig.background_for_leaver() {
            let kept = std::mem::replace(self, OnlineMatch::placeholder());
            slot.keep(kept);
        }
    }
}

/// A throwaway runtime key with a genuine attestation from a throwaway
/// persona (demo lobbies show real verified marks, checked like any other).
fn demo_persona() -> (Keys, PeerPersona) {
    let runtime = Keys::generate();
    let persona = nostr::Keys::generate();
    let unsigned = decented_signet::attestation::unsigned_attestation(APP_ID, &persona.public_key(), &PublicKey::from_byte_array(runtime.public_key().to_bytes()), unix_now());
    let attestation = unsigned.sign_with_keys(&persona).ok().and_then(|ev| serde_json::to_string(&ev).ok());
    let peer = PeerPersona { pubkey: runtime.public_key().to_bytes(), attestation, inbox_relays: vec![DEMO_INBOX_RELAY.to_string()] };
    (runtime, peer)
}

/// The same key with nothing that says who holds it.
fn signed_out((runtime, peer): (Keys, PeerPersona)) -> (Keys, PeerPersona) {
    (runtime, PeerPersona { attestation: None, inbox_relays: Vec::new(), ..peer })
}

/// Demo remote: a loopback host that reports LAN / Direct paths and
/// plausible round-trip times, so a demo lobby looks like a real one.
struct DemoRemote {
    inner: twang_session::transport::LoopbackHost,
    /// A nearby room: every link is a LAN one.
    lan_only: bool,
}

impl DemoRemote {
    fn direct(&self, peer: PeerKey) -> bool {
        !self.lan_only && peer.is_multiple_of(2)
    }
}

impl HostTransport for DemoRemote {
    fn poll(&mut self) -> Option<HostNetEvent> {
        let ev = self.inner.poll()?;
        Some(match ev {
            HostNetEvent::Joined { peer, persona, nearby, .. } => {
                HostNetEvent::Joined { peer, path: if self.direct(peer) { LinkPath::Direct } else { LinkPath::Lan }, persona, nearby }
            }
            other => other,
        })
    }
    fn send_reliable(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        self.inner.send_reliable(peer, bytes)
    }
    fn send_lossy(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        self.inner.send_lossy(peer, bytes)
    }
    fn kick(&mut self, peer: PeerKey) {
        self.inner.kick(peer)
    }
    fn set_open(&mut self, open: bool) {
        self.inner.set_open(open)
    }
    fn set_open_keeping_token(&mut self, open: bool) {
        self.inner.set_open_keeping_token(open)
    }
    fn rtt_ms(&self, peer: PeerKey) -> Option<u32> {
        Some(if self.direct(peer) { 38 + peer * 9 } else { 4 + peer * 2 })
    }
    fn shutdown(&mut self) {
        self.inner.shutdown()
    }
}

/// A loopback join that asks for host confirmation (a QUIC join would): the
/// session waits on the confirm screen, so the host lists it as pending.
pub struct Confirming {
    pub inner: Box<dyn ClientTransport>,
    pub host: HostIdentity,
}

impl ClientTransport for Confirming {
    fn poll(&mut self) -> Option<ClientNetEvent> {
        self.inner.poll().map(|ev| match ev {
            ClientNetEvent::Connected { host: None } => ClientNetEvent::Connected { host: Some(self.host.clone()) },
            other => other,
        })
    }
    fn send_reliable(&mut self, bytes: Vec<u8>) {
        self.inner.send_reliable(bytes)
    }
    fn send_lossy(&mut self, bytes: Vec<u8>) {
        self.inner.send_lossy(bytes)
    }
    fn rtt_ms(&self) -> Option<u32> {
        self.inner.rtt_ms()
    }
    fn close(&mut self) {
        self.inner.close()
    }
}

#[cfg(test)]
pub(crate) mod testkit {
    //! A hostile host for the presence tests: the joiner under test runs on a
    //! manual clock; the "host" is a raw loopback endpoint the test scripts.
    use super::*;
    use crate::online::persona::test_keys::attest;
    use twang_session::presence::digest;
    use twang_session::proto::{self, EpochMember, LinkKind, LobbyPlayer, ToClient, ToHost};
    use twang_session::transport::LoopbackHost;

    pub struct Hostile {
        pub m: Option<OnlineMatch>,
        pub fake_host: LoopbackHost,
        pub peer: PeerKey,
        pub viewer: Keys,
        pub my_nonce: [u8; 32],
        pub host_rt: Keys,
        pub host_att: String,
    }

    /// A viewer (with a presence signer) joins a scripted host, confirms it
    /// and is seated at `my_slot`. Nothing is sent to it yet but the welcome.
    pub fn hostile_join(my_slot: Slot) -> Hostile {
        let clock = Clock::Manual(Arc::new(AtomicU64::new(1)));
        let hub = LoopbackHub::new(clock.loop_clock(), 1);
        let mut fake_host = hub.host();
        let (host_rt, host_persona, viewer) = (Keys::generate(), nostr::Keys::generate(), Keys::generate());
        let host_att = attest(&host_persona, &PublicKey::from_byte_array(host_rt.public_key().to_bytes()), unix_now());
        let ident = HostIdentity {
            name: "Host".into(),
            pubkey: host_rt.public_key().to_hex(),
            npub: String::new(),
            attestation: Some(host_att.clone()),
            inbox_relays: Vec::new(),
        };
        let link = Confirming { inner: Box::new(hub.connect(LoopbackConfig::PERFECT)), host: ident };
        let mut m = OnlineMatch::join_on(clock, Box::new(link), "Me", Style::palette(3), Some(&viewer));
        m.advance(0.0);
        assert!(matches!(m.me().phase(), ClientPhase::ConfirmHost(_)), "{:?}", m.me().phase());
        m.client_command(|client| client.confirm_host());
        m.advance(0.0);
        let mut peer = None;
        let mut my_nonce = None;
        while let Some(ev) = fake_host.poll() {
            match ev {
                HostNetEvent::Joined { peer: p, .. } => peer = Some(p),
                HostNetEvent::Reliable { bytes, .. } => {
                    if let Ok(ToHost::Hello { nonce, .. }) = proto::decode::<ToHost>(&bytes) {
                        my_nonce = Some(nonce);
                    }
                }
                _ => {}
            }
        }
        let mut h = Hostile {
            m: Some(m),
            fake_host,
            peer: peer.expect("the viewer joined"),
            viewer,
            my_nonce: my_nonce.expect("the viewer's Hello nonce"),
            host_rt,
            host_att,
        };
        h.send(&[ToClient::Welcome { slot: my_slot }]);
        h
    }

    impl Hostile {
        pub fn send(&mut self, msgs: &[ToClient]) {
            for msg in msgs {
                self.fake_host.send_reliable(self.peer, proto::encode(msg).expect("encode"));
            }
            self.m.as_mut().expect("match").advance(0.0);
        }

        pub fn persona(slot: Slot, runtime: &Keys, attestation: &str) -> ToClient {
            ToClient::Persona { slot, pubkey: Some(runtime.public_key().to_bytes()), part: 0, parts: 1, bytes: attestation.as_bytes().to_vec(), inbox_relays: Vec::new() }
        }

        pub fn lobby(names: &[(Slot, &str)]) -> ToClient {
            let player = |slot: Slot, name: &str| LobbyPlayer { slot, name: name.into(), style: slot.into(), ready: false, link: LinkKind::Lan, rtt_ms: None, handicap: 10, bot: false };
            ToClient::Lobby(LobbyView {
                room_name: "Host".into(),
                players: names.iter().map(|(s, n)| player(*s, n)).collect(),
                pending: Vec::new(),
                host_slot: Some(0),
            })
        }

        /// Seat 1 (a person) in a match of four: the host (0) and seat 1 are out, bots 2 and 3
        /// play on. The scripted host stays silent after this.
        pub fn bots_left_joiner() -> Hostile {
            use twang_session::proto::{MatchPhase, MatchStateView, PlayerState, StartInfo};
            let mut h = hostile_join(1);
            let seat = |slot: Slot, bot: bool| LobbyPlayer { slot, name: format!("S{slot}"), style: slot.into(), ready: true, link: LinkKind::Lan, rtt_ms: None, handicap: 10, bot };
            let lobby = ToClient::Lobby(LobbyView { room_name: "Host".into(), players: vec![seat(0, false), seat(1, false), seat(2, true), seat(3, true)], pending: Vec::new(), host_slot: Some(0) });
            let start = ToClient::Start(StartInfo { seed: 1, mode: twang_core::Mode::Party, slots: vec![0, 1, 2, 3], start_at: 0, tunables: Tunables::default(), handicaps: vec![10; 4] });
            let players = [(0, false), (1, false), (2, true), (3, true)].map(|(slot, alive)| PlayerState { slot, lives: if alive { 3 } else { 0 }, score: 0, alive, connected: true, rocks: 0 }).to_vec();
            let state = ToClient::State(MatchStateView { phase: MatchPhase::Playing, start_at: 0, elapsed_ms: 5_000, players, balls_in_play: 1 });
            h.send(&[lobby, start, state]);
            h.m.as_mut().expect("match").advance(0.1);
            h
        }

        /// An epoch entry for a seat `name` (no relays), as an honest host would list it.
        pub fn member(slot: Slot, pubkey: [u8; 32], nonce: [u8; 32], name: &str) -> EpochMember {
            EpochMember { slot, pubkey, nonce, info: twang_session::presence::info_hash(name, &[]) }
        }

        /// The host's own signature over `members` of epoch `id` (it holds its key).
        pub fn host_seat_presence(&self, id: u32, members: &[EpochMember]) -> ToClient {
            let (pk, sign) = twang_session::presence::signer_from_keys(&self.host_rt);
            ToClient::SeatPresence { slot: 0, epoch_id: id, sig: sign(&digest(&pk, id, members)) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(m: &mut OnlineMatch, secs: f32) {
        for _ in 0..(secs * 60.0) as usize {
            m.advance(1.0 / 60.0);
        }
    }

    /// After the Android clipboard overlay the host
    /// lobby flashed "unverified". The app does not run while it is paused but
    /// the clock does, so every freshness window of the seat-presence proof
    /// (15 s) has lapsed on the first frame back, and the proof needs a round
    /// trip to renew. The last state stands for a few seconds.
    #[test]
    fn a_short_pause_does_not_flash_present_seats_as_unverified() {
        let mut m = OnlineMatch::demo_host("Riley", 0, &[("Alex", 1), ("Sam", 2)], 0);
        let slots: Vec<Slot> = m.lobby().unwrap().players.iter().map(|p| p.slot).collect();
        assert!(slots.iter().all(|&s| m.seat(s).is_present()));
        // Paused for 20 s: the next frame sees the clock far ahead.
        m.step(20_000);
        assert!(slots.iter().any(|&s| !m.live_seat(s).is_present()), "the proof really does lapse over the pause (the cause of the flash)");
        assert!(slots.iter().all(|&s| m.seat(s).is_present()), "the screen keeps what it showed");
        // It renews within a few seconds, and the grace ends on its own.
        run(&mut m, 7.0);
        assert!(slots.iter().all(|&s| m.live_seat(s).is_present()), "the proof is back");
        m.step(9_000);
        assert!(slots.iter().all(|&s| m.seat(s).is_present()));
    }

    /// The hold is for the same person only: a seat whose persona changed
    /// over the pause is shown as what the session proves, not as the old
    /// occupant.
    #[test]
    fn a_seat_that_changed_hands_over_a_pause_is_not_held() {
        let mut m = OnlineMatch::demo_host("Riley", 0, &[("Alex", 1), ("Sam", 2)], 0);
        let slots: Vec<Slot> = m.lobby().unwrap().players.iter().map(|p| p.slot).collect();
        m.step(20_000);
        let changed = slots[1];
        assert!(!m.live_seat(changed).is_present() && m.seat(changed).is_present(), "held, as far as anyone knows");
        m.drop_held_for_changed_seats(&[SessionEvent::PersonaChanged { slot: changed }]);
        assert!(!m.seat(changed).is_present(), "its persona changed: nothing of the old occupant is shown");
        for &s in slots.iter().filter(|&&s| s != changed) {
            assert!(m.seat(s).is_present(), "the others are still held");
        }
    }

    /// Nothing is held across a long absence, and a seat that was never
    /// present is not made present by a pause.
    #[test]
    fn a_long_absence_holds_nothing() {
        let mut m = OnlineMatch::demo_presence_lobby("Alex");
        let present: Vec<Slot> = m.lobby().unwrap().players.iter().map(|p| p.slot).filter(|&s| m.seat(s).is_present()).collect();
        let others: Vec<Slot> = m.lobby().unwrap().players.iter().map(|p| p.slot).filter(|s| !present.contains(s)).collect();
        assert!(!present.is_empty() && !others.is_empty());
        m.step(20_000);
        for s in &others {
            assert!(!m.seat(*s).is_present(), "an unproven seat stays unproven over a pause");
        }
        let mut m = OnlineMatch::demo_host("Riley", 0, &[("Alex", 1)], 0);
        m.step(120_000);
        let alex = m.lobby().unwrap().players.iter().find(|p| p.name == "Alex").unwrap().slot;
        assert!(!m.live_seat(alex).is_present());
        assert!(!m.seat(alex).is_present(), "two minutes is not a short pause");
    }

    #[test]
    fn demo_lobby_has_guests_and_a_pending_joiner_and_plays() {
        let mut m = OnlineMatch::demo_host("Riley", 0, &[("Alex", 1), ("Sam", 2)], 1);
        let l = m.lobby().unwrap();
        assert_eq!(l.players.len(), 3, "{l:?}");
        assert_eq!(l.pending.len(), 1);
        assert!(l.players.iter().all(|p| m.seat(p.slot).is_present()), "demo personas prove presence and verify like real ones");
        // Kicking the pending joiner drops it from the lobby.
        let peer = l.pending[0].peer;
        m.kick_pending(peer);
        assert!(m.lobby().unwrap().pending.is_empty());
        m.set_autopilot(true);
        m.start().unwrap();
        run(&mut m, 5.0);
        assert_eq!(*m.me().phase(), ClientPhase::Playing);
        assert!(m.me().sim().is_some());
        m.leave();
        assert!(m.has_left());
    }

    // ── Seats, pauses and the played-with book, through a hostile host ──

    use super::testkit::{hostile_join, Hostile};
    use crate::online::persona::test_keys::attest;
    use crate::ui::screens::test_support::{online, Harness};
    use decented_signet::relay::FakeNetwork;
    use twang_session::presence::{digest, info_hash};
    use twang_session::proto::{self, EpochMember, ToClient};

    const SAM_RELAYS: [&str; 1] = ["wss://relay.sam.example/v1"];

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// A persona as an honest host sends it: the relays and a short first piece, then the rest.
    fn persona_with_relays(slot: Slot, rt: &Keys, attestation: &str, relays: &[&str]) -> Vec<ToClient> {
        let data = attestation.as_bytes();
        let first = if relays.is_empty() { proto::PERSONA_CHUNK } else { proto::PERSONA_FIRST_CHUNK };
        let (head, rest) = data.split_at(data.len().min(first));
        let mut chunks: Vec<&[u8]> = vec![head];
        chunks.extend(rest.chunks(proto::PERSONA_CHUNK));
        let parts = chunks.len() as u8;
        chunks
            .into_iter()
            .enumerate()
            .map(|(i, c)| ToClient::Persona {
                slot,
                pubkey: Some(rt.public_key().to_bytes()),
                part: i as u8,
                parts,
                bytes: c.to_vec(),
                inbox_relays: if i == 0 { strs(relays) } else { Vec::new() },
            })
            .collect()
    }

    /// Slots: 0 the host, 1 Sam (a real persona, proven or not), 2 the viewer.
    struct Room {
        h: Hostile,
        sam_rt: Keys,
        sam_att: String,
        host_pk: [u8; 32],
        book: PlayedWithBook,
        /// Keeps the book's data dir and fake network alive.
        _signed_in: Harness,
    }

    fn start_msg(start_at: u64) -> ToClient {
        ToClient::Start(proto::StartInfo {
            seed: 11,
            mode: twang_core::Mode::Party,
            slots: vec![0, 1, 2],
            start_at,
            tunables: Tunables::default(),
            handicaps: vec![10; 3],
        })
    }

    /// Sam signed an epoch listing the name "Sam" and `SAM_RELAYS`; the host shows
    /// `shown_name` and `shown_relays` for him. `sam_signs`: his presence signature is relayed too.
    fn room(shown_name: &str, shown_relays: &[&str], sam_signs: bool) -> Room {
        let mut h = hostile_join(2);
        let (sam, sam_rt) = (nostr::Keys::generate(), Keys::generate());
        let sam_att = attest(&sam, &PublicKey::from_byte_array(sam_rt.public_key().to_bytes()), unix_now());
        let host_pk = h.host_rt.public_key().to_bytes();
        let members = vec![
            Hostile::member(0, host_pk, [7; 32], "Host"),
            EpochMember { slot: 1, pubkey: sam_rt.public_key().to_bytes(), nonce: [8; 32], info: info_hash("Sam", &strs(&SAM_RELAYS)) },
            Hostile::member(2, h.viewer.public_key().to_bytes(), h.my_nonce, "Me"),
        ];
        let host_att = h.host_att.clone();
        let mut msgs = vec![Hostile::persona(0, &h.host_rt, &host_att)];
        msgs.extend(persona_with_relays(1, &sam_rt, &sam_att, shown_relays));
        msgs.extend([
            Hostile::lobby(&[(0, "Host"), (1, shown_name), (2, "Me")]),
            ToClient::Epoch { epoch_id: 1, members: members.clone() },
            h.host_seat_presence(1, &members),
        ]);
        if sam_signs {
            let (_, sign) = twang_session::presence::signer_from_keys(&sam_rt);
            msgs.push(ToClient::SeatPresence { slot: 1, epoch_id: 1, sig: sign(&digest(&host_pk, 1, &members)) });
        }
        h.send(&msgs);
        let net = FakeNetwork::new();
        let mut signed_in = Harness::with_online(online("session-room", &net, Some("Me")));
        assert!(signed_in.online.sign_in_blocking(std::time::Duration::from_secs(20)), "fake sign-in");
        let book = signed_in.online.played_with().expect("book");
        h.m.as_mut().expect("match").set_played_with(Some(book.clone()));
        Room { h, sam_rt, sam_att, host_pk, book, _signed_in: signed_in }
    }

    impl Room {
        fn m(&mut self) -> &mut OnlineMatch {
            self.h.m.as_mut().expect("match")
        }

        /// Messages the host sent that the app has not yet had a frame for.
        fn queue(&mut self, msgs: &[ToClient]) {
            for msg in msgs {
                self.h.fake_host.send_reliable(self.h.peer, proto::encode(msg).expect("encode"));
            }
        }

        /// The honest lobby, with `names` for the seats.
        /// Sam's entries in the book (the host's own seat is recorded like anyone's).
        fn sam_entries(&self) -> Vec<decented_signet::PlayedWithEntry> {
            self.book.list().into_iter().filter(|e| e.runtime == self.sam_rt.public_key().to_hex()).collect()
        }

        fn lobby_without_sam() -> ToClient {
            Hostile::lobby(&[(0, "Host"), (2, "Me")])
        }
    }

    /// A host that forwards other relays
    /// or another name than the seat signed can neither get the seat shown as
    /// present nor get anything into the played-with book. An honest forward is
    /// recorded, once, with what Sam sent.
    #[test]
    fn a_seat_shown_with_altered_relays_or_name_is_not_recorded_and_an_honest_one_is() {
        let altered: [(&str, &[&str]); 4] = [
            ("Sam", &["wss://attacker.example/v1"]),
            ("Sam", &[]),
            ("Sam", &["wss://relay.sam.example/v1", "wss://attacker.example/v1"]),
            ("Mum", &SAM_RELAYS),
        ];
        for (name, relays) in altered {
            let mut r = room(name, relays, true);
            assert!(!r.m().seat(1).is_present(), "{name} {relays:?}: shown as present");
            assert!(matches!(r.m().seat(1), Seat::Unproven), "{:?}", r.m().seat(1));
            assert!(r.m().seat(0).is_present(), "the rest of the lobby is fine");
            r.h.send(&[start_msg(5_000)]);
            assert!(r.sam_entries().is_empty(), "{name} {relays:?}: recorded {:?}", r.book.list());
        }
        let mut r = room("Sam", &SAM_RELAYS, true);
        assert!(r.m().seat(1).is_present());
        r.h.send(&[start_msg(5_000)]);
        let list = r.sam_entries();
        assert_eq!(list.len(), 1, "{list:?}");
        assert_eq!((list[0].name.as_str(), list[0].inbox_relays.clone(), list[0].games), ("Sam", strs(&SAM_RELAYS), 1));
        assert_eq!(list[0].runtime, r.sam_rt.public_key().to_hex());
        assert_eq!(list[0].attestation, r.sam_att);
    }

    /// Sam's approval runs out while the room is open. In a game this phone
    /// dialled nearby he becomes a guest, and is still recorded nowhere; online
    /// he is unverified, as ever.
    #[test]
    fn an_approval_that_runs_out_makes_a_guest_nearby_and_an_unverified_seat_online() {
        for nearby in [true, false] {
            let mut r = room("Sam", &SAM_RELAYS, true);
            if nearby {
                r.m().dialled_nearby();
            }
            assert!(r.m().seat(1).is_present());
            SEAT_CLOCK_AHEAD.with(|s| s.set(decented_signet::attestation::VALIDITY_SECS + 60));
            r.m().advance(0.0);
            let seat = r.m().seat(1);
            r.h.send(&[start_msg(5_000)]);
            SEAT_CLOCK_AHEAD.with(|s| s.set(0));
            assert_eq!(seat == Seat::Guest, nearby, "{seat:?}");
            assert_eq!(matches!(seat, Seat::Unverified(_)), !nearby, "{seat:?}");
            assert!(r.sam_entries().is_empty());
        }
        // An attestation that names another key was never valid: nearby or not, it is a warning.
        let mut r = room("Sam", &SAM_RELAYS, true);
        r.m().dialled_nearby();
        let other = attest(&nostr::Keys::generate(), &nostr::Keys::generate().public_key(), unix_now());
        let msgs = persona_with_relays(1, &r.sam_rt, &other, &SAM_RELAYS);
        r.h.send(&msgs);
        assert!(matches!(r.m().seat(1), Seat::Unverified(_)), "{:?}", r.m().seat(1));
        SEAT_CLOCK_AHEAD.with(|s| s.set(decented_signet::attestation::VALIDITY_SECS + 60));
        r.m().advance(0.0);
        let seat = r.m().seat(1);
        SEAT_CLOCK_AHEAD.with(|s| s.set(0));
        assert!(matches!(seat, Seat::Unverified(_)), "{seat:?}");
    }

    /// A ghost: a real persona's key and attestation on a seat nobody holds
    /// (no presence signature). It is never recorded; neither is a seat that is
    /// only held from before a pause when `Start` arrives.
    #[test]
    fn a_fake_seat_or_a_merely_held_seat_is_not_recorded() {
        let mut ghost = room("Sam", &SAM_RELAYS, false);
        assert!(!ghost.m().seat(1).is_present());
        ghost.h.send(&[start_msg(5_000)]);
        assert!(ghost.sam_entries().is_empty(), "a ghost on a host-controlled slot: {:?}", ghost.book.list());

        let mut r = room("Sam", &SAM_RELAYS, true);
        assert!(r.m().seat(1).is_present());
        // 18 s with no frames, then `Start` is the first thing the app sees: Sam is held for display only.
        r.queue(&[start_msg(30_000)]);
        r.m().step(18_000);
        assert!(r.m().seat(1).is_present(), "held on screen");
        assert!(!r.m().live_seat(1).is_present(), "but not live");
        assert!(r.sam_entries().is_empty(), "the book goes by live state: {:?}", r.book.list());
    }

    /// A repeated `Start` (or the same one again) does not raise `games`; a new match does.
    #[test]
    fn games_go_up_once_per_match_however_often_start_repeats() {
        let mut r = room("Sam", &SAM_RELAYS, true);
        r.h.send(&[start_msg(5_000)]);
        r.h.send(&[start_msg(5_000), start_msg(6_000), start_msg(7_000)]);
        assert_eq!(r.sam_entries()[0].games, 1, "repeated Starts mid-match");
        // Back to the lobby and the very same Start again: still the same match.
        r.h.send(&[ToClient::ToLobby, start_msg(5_000)]);
        assert_eq!(r.sam_entries()[0].games, 1, "the same start twice");
        // A genuinely new match (another start time) counts.
        r.h.send(&[ToClient::ToLobby, start_msg(9_000)]);
        assert_eq!(r.sam_entries()[0].games, 2);
    }

    /// A host found lying during a pause, or a new host key (a takeover
    /// promotes another key), ends the hold at once.
    #[test]
    fn a_host_problem_or_a_new_host_key_ends_the_pause_hold() {
        // While the app is paused, the host sends an epoch with a nonce this player never made.
        let mut r = room("Sam", &SAM_RELAYS, true);
        let (host_pk, me) = (r.host_pk, r.h.viewer.public_key().to_bytes());
        let lying = vec![
            Hostile::member(0, host_pk, [7; 32], "Host"),
            EpochMember { slot: 1, pubkey: r.sam_rt.public_key().to_bytes(), nonce: [8; 32], info: info_hash("Sam", &strs(&SAM_RELAYS)) },
            Hostile::member(2, me, [0xEE; 32], "Me"),
        ];
        r.queue(&[ToClient::Epoch { epoch_id: 2, members: lying }]);
        r.m().step(18_000);
        assert!(r.m().host_problem(), "the host was found out");
        assert!(!r.m().seat(0).is_present() && !r.m().seat(1).is_present(), "a lying host keeps no seat on screen");

        // Control: nothing changed over the pause, so the seats are held...
        let mut r = room("Sam", &SAM_RELAYS, true);
        r.m().step(18_000);
        assert!(!r.m().live_seat(1).is_present() && r.m().seat(1).is_present(), "held");
        // ... until the host key differs from the one they were proven under.
        r.m().held_host = Some([9; 32]);
        r.m().advance(1.0 / 60.0);
        assert!(!r.m().seat(0).is_present() && !r.m().seat(1).is_present(), "another host key ends the hold");
    }

    /// Through the real message path: what the host does during a pause is
    /// what the session sees on the first frame back, and the session itself
    /// reports vacancy.
    #[test]
    fn a_pause_holds_present_seats_for_five_seconds_but_not_a_seat_that_changed() {
        let assert_held = |r: &mut Room, what: &str| {
            assert!(!r.m().live_seat(0).is_present(), "{what}: the proof lapsed over the pause");
            assert!(r.m().seat(0).is_present(), "{what}: the host seat is held");
        };
        // Control: nothing changed, both held.
        let mut r = room("Sam", &SAM_RELAYS, true);
        r.m().step(18_000);
        assert_held(&mut r, "control");
        assert!(r.m().seat(1).is_present(), "Sam is held");
        // The hold lasts 5 s from the first frame back.
        for _ in 0..(4.5 * 60.0) as usize {
            r.m().advance(1.0 / 60.0);
        }
        assert!(r.m().seat(1).is_present() && r.m().seat(0).is_present(), "still held at 4.5 s");
        for _ in 0..(1.0 * 60.0) as usize {
            r.m().advance(1.0 / 60.0);
        }
        assert!(!r.m().seat(1).is_present() && !r.m().seat(0).is_present(), "gone after 5 s");

        // Sam is vacated during the pause: a Lobby update that drops him.
        let mut r = room("Sam", &SAM_RELAYS, true);
        r.queue(&[Room::lobby_without_sam()]);
        r.m().step(18_000);
        assert_held(&mut r, "lobby drop");
        assert!(!r.m().seat(1).is_present(), "vacated by a Lobby update");
        // Dropped and refilled by someone else, with no persona at all, or one with no key.
        for refill in [None, Some(ToClient::Persona { slot: 1, pubkey: None, part: 0, parts: 0, bytes: Vec::new(), inbox_relays: Vec::new() })] {
            let mut r = room("Sam", &SAM_RELAYS, true);
            let mut msgs = vec![Room::lobby_without_sam(), Hostile::lobby(&[(0, "Host"), (1, "Mallory"), (2, "Me")])];
            msgs.extend(refill);
            r.queue(&msgs);
            r.m().step(18_000);
            assert_held(&mut r, "refilled");
            assert!(!r.m().seat(1).is_present(), "Mallory is not shown as Sam");
        }
        // A Persona with no key for a seat that stays listed.
        let mut r = room("Sam", &SAM_RELAYS, true);
        r.queue(&[ToClient::Persona { slot: 1, pubkey: None, part: 0, parts: 0, bytes: Vec::new(), inbox_relays: Vec::new() }]);
        r.m().step(18_000);
        assert_held(&mut r, "no key");
        assert!(!r.m().seat(1).is_present());
        // The key changed: another persona on the slot.
        let mut r = room("Sam", &SAM_RELAYS, true);
        let (other, other_rt) = (nostr::Keys::generate(), Keys::generate());
        let att = attest(&other, &PublicKey::from_byte_array(other_rt.public_key().to_bytes()), unix_now());
        r.queue(&[Hostile::persona(1, &other_rt, &att)]);
        r.m().step(18_000);
        assert_held(&mut r, "new key");
        assert!(!r.m().seat(1).is_present(), "a seat whose key changed is not held");
        // Same key, another name: the lobby renamed him.
        let mut r = room("Sam", &SAM_RELAYS, true);
        r.queue(&[Hostile::lobby(&[(0, "Host"), (1, "Mum"), (2, "Me")])]);
        r.m().step(18_000);
        assert_held(&mut r, "renamed");
        assert!(!r.m().seat(1).is_present(), "a renamed seat is not held");
        // He leaves just after the app is back: the hold ends at once.
        let mut r = room("Sam", &SAM_RELAYS, true);
        r.m().step(18_000);
        assert!(r.m().seat(1).is_present());
        r.h.send(&[Room::lobby_without_sam()]);
        assert!(!r.m().seat(1).is_present());
        assert_eq!(r.host_pk, r.h.host_rt.public_key().to_bytes());
    }

    /// The pause window: under 1.5 s is not a pause, over 20 s is not a short one.
    #[test]
    fn only_a_gap_of_one_and_a_half_to_twenty_seconds_is_held() {
        for (gap, held) in [(1_000u64, false), (2_000, true), (20_000, true), (21_000, false)] {
            let mut r = room("Sam", &SAM_RELAYS, true);
            r.m().step(gap);
            // (Under 15 s the proof has not lapsed yet, so "held" is only visible past that.)
            let live = r.m().live_seat(0).is_present();
            let shown = r.m().seat(0).is_present();
            assert_eq!(shown, live || held, "gap {gap} ms: live {live}, shown {shown}");
            if gap > 16_000 {
                assert!(!live, "gap {gap} ms: the proof lapsed");
            }
        }
    }
    /// Bots in multiplayer, host side: the host adds and removes bots and
    /// sets one difficulty for them all; each bot seat is flagged in the lobby, is
    /// always ready, is read as `Seat::Bot` (no persona), and the match can start
    /// with one person and one bot.
    #[test]
    fn the_host_adds_and_removes_bots_and_they_are_seated_as_bots() {
        let mut m = OnlineMatch::demo_host("Riley", 0, &[], 0);
        assert_eq!((m.bots(), m.bots_room(), m.bot_difficulty()), (0, 7, Difficulty::Normal));
        assert!(m.start().is_err(), "alone: not enough players");
        m.add_bot().expect("one bot");
        run(&mut m, 1.0);
        let l = m.lobby().unwrap();
        assert_eq!(l.players.len(), 2);
        let bot = l.players.iter().find(|p| p.bot).expect("a bot seat");
        assert!(bot.ready && bot.handicap == 10 && bot.rtt_ms.is_none(), "{bot:?}");
        assert!(BOT_NAMES.contains(&bot.name.as_str()), "a practice bot name: {}", bot.name);
        assert_eq!(m.seat(bot.slot), Seat::Bot);
        assert!(m.is_bot(bot.slot) && !m.is_bot(m.my_slot()));
        assert!(m.me().verified_persona(bot.slot).is_none());
        // Up to eight seats, people and bots together.
        for _ in 0..6 {
            m.add_bot().expect("room");
        }
        run(&mut m, 1.0);
        assert_eq!((m.bots(), m.lobby().unwrap().players.len(), m.bots_room()), (7, 8, 7));
        let names: std::collections::BTreeSet<_> = m.lobby().unwrap().players.iter().map(|p| p.name.clone()).collect();
        assert_eq!(names.len(), 8, "every bot has its own name: {names:?}");
        assert!(m.add_bot().is_err(), "the lobby is full");
        // One difficulty for all.
        m.set_bot_difficulty(Difficulty::Hard);
        assert_eq!(m.bot_difficulty(), Difficulty::Hard);
        for _ in 0..3 {
            assert_eq!(m.remove_bot(), Ok(true));
        }
        run(&mut m, 1.0);
        assert_eq!((m.bots(), m.lobby().unwrap().players.len(), m.bot_difficulty()), (4, 5, Difficulty::Hard));
        // One person and one bot can start.
        for _ in 0..3 {
            m.remove_bot().unwrap();
        }
        run(&mut m, 1.0);
        assert_eq!(m.lobby().unwrap().players.len(), 2);
        m.start().expect("one person and one bot start");
        run(&mut m, 1.0);
        assert!(m.add_bot().is_err() && m.remove_bot().is_err(), "bots change in the lobby only");
    }

    /// A joiner reads the host's bot flag as a bot seat, and a host that calls a
    /// real, present persona's seat a bot gets that seat shown as a bot with no
    /// persona, and nothing in the played-with book.
    #[test]
    fn a_bot_seat_is_never_recorded_even_when_a_genuine_persona_sits_behind_it() {
        let mut r = room("Sam", &SAM_RELAYS, true);
        assert!(r.m().seat(1).is_present());
        let ToClient::Lobby(mut l) = Hostile::lobby(&[(0, "Host"), (1, "Sam"), (2, "Me")]) else { unreachable!() };
        l.players[1].bot = true;
        r.h.send(&[ToClient::Lobby(l)]);
        assert_eq!(r.m().seat(1), Seat::Bot);
        assert!(r.m().me().verified_persona(1).is_none(), "a bot claim shows no identity");
        assert!(!r.m().live_seat(1).is_present() && r.m().seat(0).is_present());
        r.h.send(&[start_msg(5_000)]);
        assert!(r.sam_entries().is_empty(), "never recorded: {:?}", r.book.list());
        assert!(!r.book.list().is_empty(), "control: the host's own seat is recorded");
    }
}
