//! A room whose host has no seat (a Keep): remote people and bots only,
//! `HostAuthority::new_dedicated`, with the automatic rematch off. In-process
//! (loopback) links; the same room over Fray is in `keep_listener.rs`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use twang_core::Difficulty;
use twang_session::transport::{HostNetEvent, PeerKey};
use twang_session::*;

const FRAME_MS: u64 = 10;
const CAP_MS: u64 = 15 * 60 * 1000;

/// Wraps the loopback host end and records every `set_open` the authority makes.
struct Recording {
    inner: Box<dyn HostTransport>,
    opens: Arc<Mutex<Vec<bool>>>,
}
impl HostTransport for Recording {
    fn poll(&mut self) -> Option<HostNetEvent> {
        self.inner.poll()
    }
    fn send_reliable(&mut self, p: PeerKey, b: Vec<u8>) {
        self.inner.send_reliable(p, b)
    }
    fn send_lossy(&mut self, p: PeerKey, b: Vec<u8>) {
        self.inner.send_lossy(p, b)
    }
    fn kick(&mut self, p: PeerKey) {
        self.inner.kick(p)
    }
    fn disconnect(&mut self, p: PeerKey) {
        self.inner.disconnect(p)
    }
    fn confirm_timeout(&mut self, p: PeerKey) {
        self.inner.confirm_timeout(p)
    }
    fn set_open(&mut self, open: bool) {
        self.opens.lock().unwrap().push(open);
        self.inner.set_open(open)
    }
    fn set_open_keeping_token(&mut self, open: bool) {
        self.opens.lock().unwrap().push(open);
        self.inner.set_open_keeping_token(open)
    }
    fn rtt_ms(&self, p: PeerKey) -> Option<u32> {
        self.inner.rtt_ms(p)
    }
    fn shutdown(&mut self) {
        self.inner.shutdown()
    }
}

struct Human {
    s: ClientSession,
    bot: BotPlayer,
    events: Vec<SessionEvent>,
}

struct World {
    t: Arc<AtomicU64>,
    hub: LoopbackHub,
    host: HostAuthority,
    crew: BotCrew,
    humans: Vec<Human>,
    opens: Arc<Mutex<Vec<bool>>>,
}

impl World {
    fn new(humans: usize, seed: u64, auto_rematch: bool) -> World {
        let (clock, t) = LoopClock::manual();
        let hub = LoopbackHub::new(clock, seed);
        let opens = Arc::new(Mutex::new(Vec::new()));
        let transport = Recording { inner: Box::new(hub.host()), opens: opens.clone() };
        let keep = decented_net::Identity::ephemeral();
        let host = HostAuthority::new_dedicated(
            Box::new(transport),
            HostConfig {
                seed: Some(seed),
                // A key here must be cleared: nobody's seat is the host's.
                host_pubkey: Some([0xEE; 32]),
                auto_rematch,
                ..HostConfig::default()
            },
            keep.keys(),
        );
        let crew = BotCrew::new(hub.clone(), Difficulty::Normal, seed);
        let mut w = World { t, hub, host, crew, humans: Vec::new(), opens };
        for _ in 0..humans {
            w.join_human();
        }
        w
    }

    fn join_human(&mut self) -> usize {
        let i = self.humans.len();
        let c = self.hub.connect(LoopbackConfig::PERFECT);
        self.humans.push(Human {
            s: ClientSession::new(Box::new(c), &format!("Remote {i}"), i as u8),
            bot: BotPlayer::new(Difficulty::Normal, 5 + i as u64),
            events: Vec::new(),
        });
        assert!(self.run_until(5_000, |w| w.humans[i].s.my_slot().is_some()), "human {i} not seated");
        i
    }

    fn now(&self) -> u64 {
        self.t.load(Ordering::Relaxed)
    }

    fn step(&mut self) {
        let now = self.now() + FRAME_MS;
        self.t.store(now, Ordering::Relaxed);
        self.host.update(now);
        self.crew.update(now);
        for h in &mut self.humans {
            h.bot.drive(&mut h.s, now);
            let evs = h.s.update(now);
            h.events.extend(evs);
        }
    }

    fn run_until(&mut self, max_ms: u64, mut done: impl FnMut(&World) -> bool) -> bool {
        let end = self.now() + max_ms;
        while self.now() < end {
            if done(self) {
                return true;
            }
            self.step();
        }
        done(self)
    }

    fn all_results(&self) -> bool {
        self.host.phase() == HostPhase::Results && self.humans.iter().all(|h| *h.s.phase() == ClientPhase::Results)
    }

    fn last_open(&self) -> Option<bool> {
        self.opens.lock().unwrap().last().copied()
    }

    /// The transport peer seated at `human`'s slot.
    fn peer_of(&self, human: usize) -> PeerKey {
        let slot = self.humans[human].s.my_slot().expect("seated");
        self.host.peer_of_slot(slot).expect("a person on a link")
    }
}

#[test]
fn a_seatless_host_plays_to_results_with_the_automatic_rematch_off_and_returns_to_the_lobby_on_command() {
    let mut w = World::new(2, 21, false);
    assert!(w.host.host_slot().is_none(), "no seat for the host");
    assert!(!w.host.config().auto_rematch);
    assert_eq!(w.host.config().host_pubkey, None, "new_dedicated clears the host seat's key");
    assert_eq!(w.host.player_count(), 2);
    // The seat presence still runs: the host signs with the Keep's key.
    assert!(w.run_until(2_000, |w| w.host.epoch_id() > 0), "no seat-presence epoch");
    w.host.start(w.now()).expect("two remote seats are enough");
    assert_eq!(w.last_open(), Some(false));
    assert!(w.run_until(CAP_MS, |w| w.all_results()), "never reached Results: {:?}", w.host.phase());
    assert_eq!(w.host.violations().1, 0, "{:?}", w.host.violations().0);
    assert_eq!(w.host.summary().standings.len(), 2);

    // Everyone presses Ready on the results screen: with the switch off the host never starts a 3-2-1.
    let broadcasts = w.host.rematch_broadcasts();
    for h in &mut w.humans {
        h.s.set_ready(true);
    }
    for _ in 0..600 {
        w.step();
    }
    assert_eq!(w.host.rematch_broadcasts(), broadcasts, "no rematch countdown with auto_rematch off");
    assert_eq!(w.host.phase(), HostPhase::Results, "the room waits for the Keep");
    assert!(w.humans.iter().all(|h| h.s.rematch_ends_at().is_none()));

    // The Keep sends the room back.
    assert!(w.host.to_lobby());
    assert_eq!(w.last_open(), Some(true));
    assert!(w.run_until(2_000, |w| w.humans.iter().all(|h| *h.s.phase() == ClientPhase::Lobby)));
    for _ in 0..300 {
        w.step();
    }
    assert_eq!(w.host.phase(), HostPhase::Lobby);
    assert!(w.host.host_slot().is_none());
}

#[test]
fn the_automatic_rematch_still_runs_by_default_and_the_lobby_start_is_not_switched_off() {
    // Default: unchanged. Results, everyone ready: the host starts the 3-2-1 by itself.
    let mut w = World::new(2, 22, true);
    w.host.start(w.now()).unwrap();
    assert!(w.run_until(CAP_MS, |w| w.all_results()));
    for h in &mut w.humans {
        h.s.set_ready(true);
    }
    assert!(w.run_until(2_000, |w| w.humans.iter().all(|h| h.s.rematch_ends_at().is_some())), "default rematch did not run");

    // Off: the lobby's own start when everyone is ready is untouched.
    let mut w = World::new(2, 23, false);
    for h in &mut w.humans {
        h.s.set_ready(true);
    }
    assert!(
        w.run_until(2_000, |w| w.humans.iter().all(|h| h.s.rematch_ends_at().is_some())),
        "the lobby 3-2-1 must still start with auto_rematch off"
    );
}

#[test]
fn a_lone_person_plays_a_crew_bot_with_no_host_seat() {
    let mut w = World::new(1, 24, false);
    let d = w.crew.difficulty();
    w.crew.add_bot(&w.host, d, "Filler").expect("add bot");
    assert!(w.run_until(5_000, |w| w.host.bot_count() == 1));
    w.host.start(w.now()).expect("1 person + 1 bot");
    assert!(w.run_until(CAP_MS, |w| w.all_results()));
    assert_eq!(w.host.violations().1, 0);
    assert!(w.host.to_lobby());
}

#[test]
fn remove_peer_tells_the_player_why_and_frees_the_seat_in_the_lobby() {
    let mut w = World::new(3, 25, false);
    let victim = w.peer_of(1);
    let slot = w.humans[1].s.my_slot().unwrap();
    assert!(w.host.remove_peer(victim, "Your invite was revoked."));
    assert_eq!(w.host.player_count(), 2, "the seat is free at once");
    assert!(w.host.lobby().players.iter().all(|p| p.slot != slot));
    assert!(w.run_until(2_000, |w| {
        w.humans[1].events.iter().any(|e| matches!(e, SessionEvent::Removed { .. }))
    }));
    assert!(w.humans[1]
        .events
        .contains(&SessionEvent::Removed { reason: "Your invite was revoked.".into() }));
    // The others are untouched and the door is open for a new join.
    assert_eq!(w.last_open(), Some(true));
    let again = w.join_human();
    assert!(w.humans[again].s.my_slot().is_some());
    assert_eq!(w.host.player_count(), 3);
    // Nobody there, or a bot: false.
    assert!(!w.host.remove_peer(victim, "again"));
    assert!(!w.host.remove_peer(9_999, "nobody"));
    let d = w.crew.difficulty();
    w.crew.add_bot(&w.host, d, "Filler").unwrap();
    assert!(w.run_until(5_000, |w| w.host.bot_count() == 1));
    let bot_slot = w.host.lobby().players.iter().find(|p| p.bot).unwrap().slot;
    assert!(w.host.peer_of_slot(bot_slot).is_none(), "a bot has no link to remove");
}

#[test]
fn remove_peer_in_a_running_match_eliminates_the_player_as_any_leaver() {
    let mut w = World::new(3, 26, false);
    w.host.start(w.now()).unwrap();
    assert!(w.run_until(6_000, |w| w.host.phase() == HostPhase::Playing));
    let victim = w.peer_of(2);
    assert!(w.host.remove_peer(victim, "Removed by the Keep."));
    assert!(w.run_until(CAP_MS, |w| w.host.phase() == HostPhase::Results), "the match must still finish");
    assert_eq!(w.host.violations().1, 0, "{:?}", w.host.violations().0);
    assert!(w.humans[2].events.iter().any(|e| matches!(e, SessionEvent::Removed { .. })));
}
