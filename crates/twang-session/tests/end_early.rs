//! The host calls a match with only bots left (`HostAuthority::end_early`): it
//! ends through the normal path, the bots placed by lives then goals then slot.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use twang_core::{Difficulty, Mode, Tunables};
use twang_session::proto::{
    self, LinkKind, LobbyPlayer, MatchPhase, MatchStateView, PlayerState, StartInfo, ToClient,
};
use twang_session::transport::{HostNetEvent, HostTransport, PeerKey};
use twang_session::*;

const FRAME_MS: u64 = 10;
const CAP_MS: u64 = 5 * 60 * 1000;

struct Human {
    s: ClientSession,
    bot: BotPlayer,
}

struct World {
    t: Arc<AtomicU64>,
    host: HostAuthority,
    crew: BotCrew,
    humans: Vec<Human>,
}

impl World {
    /// `humans` people (BotPlayer-driven so a match can run) and `bots` bot seats.
    fn new(humans: usize, bots: usize, seed: u64) -> World {
        let (clock, t) = LoopClock::manual();
        let hub = LoopbackHub::new(clock, seed);
        let host = HostAuthority::new(
            Box::new(hub.host()),
            HostConfig {
                seed: Some(seed),
                ..HostConfig::default()
            },
        );
        let crew = BotCrew::new(hub.clone(), Difficulty::Normal, seed);
        let mut w = World {
            t,
            host,
            crew,
            humans: Vec::new(),
        };
        for i in 0..humans {
            let c = hub.connect(LoopbackConfig::PERFECT);
            w.humans.push(Human {
                s: ClientSession::new(Box::new(c), &format!("Human {i}"), i as u8),
                bot: BotPlayer::new(Difficulty::Normal, 5 + i as u64),
            });
            w.run_until(5_000, |w| w.humans[i].s.my_slot().is_some());
        }
        for i in 0..bots {
            let d = w.crew.difficulty();
            w.crew
                .add_bot(&w.host, d, &format!("Bot{}", i + 1))
                .expect("add a bot");
            w.run_until(5_000, |w| w.host.bot_count() == i + 1);
        }
        w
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
            h.s.update(now);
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

    /// Start, and run to just past the 3-2-1.
    fn start_and_play(&mut self) {
        self.host.start(self.now()).expect("start");
        assert!(
            self.run_until(10_000, |w| w.host.phase() == HostPhase::Playing),
            "play began"
        );
    }
}

#[test]
fn it_is_refused_before_the_match_and_while_a_person_is_alive() {
    let mut w = World::new(2, 2, 11);
    // The lobby: nothing to end.
    assert!(!w.host.can_end_early());
    assert!(!w.host.end_early(w.now()));
    assert_eq!(w.host.phase(), HostPhase::Lobby);
    w.host.start(w.now()).expect("start");
    w.step();
    // The 3-2-1: not yet in play.
    assert_eq!(w.host.phase(), HostPhase::Countdown);
    assert!(!w.host.can_end_early());
    assert!(!w.host.end_early(w.now()));
    assert_eq!(w.host.phase(), HostPhase::Countdown);
    assert!(w.run_until(10_000, |w| w.host.phase() == HostPhase::Playing));
    // Both people and both bots alive.
    assert!(!w.host.can_end_early());
    assert!(!w.host.end_early(w.now()));
    assert_eq!(w.host.phase(), HostPhase::Playing);
    // One person gone, one still alive: still no.
    w.humans[0].s.leave();
    w.run_until(300, |_| false);
    assert!(!w.host.can_end_early(), "a person is still alive");
    assert!(!w.host.end_early(w.now()));
    assert_eq!(w.host.phase(), HostPhase::Playing);
    assert!(w.host.results().is_none());
}

#[test]
fn with_only_bots_left_the_host_ends_it_and_the_bots_are_ranked_by_lives() {
    let mut w = World::new(2, 3, 12);
    w.start_and_play();
    w.humans[0].s.leave();
    w.run_until(200, |_| false);
    w.humans[1].s.leave();
    assert!(
        w.run_until(1_000, |w| w.host.can_end_early()
            || w.host.phase() != HostPhase::Playing),
        "both people are out"
    );
    assert!(
        w.host.can_end_early(),
        "the bots are still playing: {:?}",
        w.host.phase()
    );
    let violations = w.host.violations().1;
    assert!(w.host.end_early(w.now()));
    assert_eq!(w.host.phase(), HostPhase::Ending);
    assert!(!w.host.can_end_early(), "it ends once");
    assert!(!w.host.end_early(w.now()));
    assert!(
        w.run_until(CAP_MS, |w| w.host.phase() == HostPhase::Results),
        "results"
    );
    let r = w.host.results().expect("results").clone();
    assert_eq!(r.standings.len(), 5);
    let is_bot = |slot: u8| {
        w.host
            .lobby()
            .players
            .iter()
            .any(|p| p.slot == slot && p.bot)
    };
    // Bots first, then the two people (the later leaver placed higher).
    let (bots, people) = r.standings.split_at(3);
    assert!(bots.iter().all(|p| is_bot(p.slot)), "{:?}", r.standings);
    assert!(people.iter().all(|p| !is_bot(p.slot)));
    assert_eq!(people[0].slot, w.humans[1].s.my_slot().unwrap());
    assert_eq!(people[1].slot, w.humans[0].s.my_slot().unwrap());
    // Lives left (more is better), then goals, then slot.
    let key = |p: &proto::PlayerResult| {
        (
            std::cmp::Reverse(p.lives_left),
            std::cmp::Reverse(p.goals),
            p.slot,
        )
    };
    assert!(
        bots.windows(2).all(|w| key(&w[0]) <= key(&w[1])),
        "{bots:?}"
    );
    assert_eq!(r.winner, Some(bots[0].slot));
    assert_eq!(w.host.violations().1, violations);
    // The match is over: nothing more to end.
    assert!(!w.host.can_end_early());
    assert!(!w.host.end_early(w.now()));
    assert_eq!(w.host.phase(), HostPhase::Results);
}

/// A scripted host (a raw loopback endpoint) puts a joiner into a match.
struct Script {
    host: twang_session::transport::LoopbackHost,
    peer: PeerKey,
    c: ClientSession,
    t: Arc<AtomicU64>,
}

impl Script {
    fn new() -> Script {
        let (clock, t) = LoopClock::manual();
        let hub = LoopbackHub::new(clock, 3);
        let mut host = hub.host();
        let mut c = ClientSession::new(Box::new(hub.connect(LoopbackConfig::PERFECT)), "Me", 0);
        c.update(1);
        let mut peer = None;
        while let Some(ev) = host.poll() {
            if let HostNetEvent::Joined { peer: p, .. } = ev {
                peer = Some(p);
            }
        }
        Script {
            host,
            peer: peer.expect("joined"),
            c,
            t,
        }
    }

    fn send(&mut self, m: ToClient) {
        self.host
            .send_reliable(self.peer, proto::encode(&m).unwrap());
        let now = self.t.fetch_add(10, Ordering::Relaxed) + 10;
        self.c.update(now);
    }

    fn state(&mut self, alive: &[(u8, bool)]) {
        let players = alive
            .iter()
            .map(|&(slot, alive)| PlayerState {
                slot,
                lives: alive as u8 * 3,
                score: 0,
                alive,
                connected: true,
                rocks: 0,
            })
            .collect();
        self.send(ToClient::State(MatchStateView {
            phase: MatchPhase::Playing,
            start_at: 0,
            elapsed_ms: 5_000,
            players,
            balls_in_play: 1,
        }));
    }
}

#[test]
fn a_client_sees_only_bots_left_from_the_lobby_flags_and_the_match_state() {
    let mut s = Script::new();
    s.send(ToClient::Welcome { slot: 0 });
    let seat = |slot: u8, bot: bool| LobbyPlayer {
        slot,
        name: format!("S{slot}"),
        style: slot.into(),
        ready: true,
        link: LinkKind::Lan,
        rtt_ms: None,
        handicap: 10,
        bot,
    };
    s.send(ToClient::Lobby(LobbyView {
        room_name: "R".into(),
        players: vec![seat(0, false), seat(1, false), seat(2, true), seat(3, true)],
        pending: vec![],
        host_slot: Some(1),
    }));
    assert!(!s.c.only_bots_left(), "no match yet");
    s.send(ToClient::Start(StartInfo {
        seed: 1,
        mode: Mode::Party,
        slots: vec![0, 1, 2, 3],
        start_at: 0,
        tunables: Tunables::default(),
        handicaps: vec![10; 4],
    }));
    s.state(&[(0, true), (1, true), (2, true), (3, true)]);
    s.c.update(s.t.load(Ordering::Relaxed) + 100);
    assert_eq!(*s.c.phase(), ClientPhase::Playing);
    assert!(!s.c.only_bots_left(), "everyone alive");
    s.state(&[(0, false), (1, true), (2, true), (3, true)]);
    assert!(!s.c.only_bots_left(), "the host's seat is alive");
    s.state(&[(0, false), (1, false), (2, true), (3, true)]);
    assert!(s.c.only_bots_left());
    assert!(s.c.is_ghost());
    s.state(&[(0, false), (1, false), (2, false), (3, true)]);
    assert!(
        s.c.only_bots_left(),
        "one bot left is still only bots (the host's end is the same)"
    );
}
