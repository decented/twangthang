//! Bots in multiplayer: the host's `BotCrew` seats `BotPlayer`
//! clients on loopback links next to the people.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use twang_core::Difficulty;
use twang_session::proto::{self, ToClient};
use twang_session::*;

const FRAME_MS: u64 = 10;
const CAP_MS: u64 = 15 * 60 * 1000;

struct Human {
    s: ClientSession,
    bot: BotPlayer,
}

struct World {
    t: Arc<AtomicU64>,
    hub: LoopbackHub,
    host: HostAuthority,
    crew: BotCrew,
    humans: Vec<Human>,
}

impl World {
    /// A host with `humans` people (slot 0 is the host's own player, driven by a
    /// `BotPlayer` so a match can be played), and an empty crew.
    fn new(humans: usize, seed: u64) -> World {
        Self::with_cfg(
            humans,
            seed,
            HostConfig {
                seed: Some(seed),
                ..HostConfig::default()
            },
        )
    }

    fn with_cfg(humans: usize, seed: u64, cfg: HostConfig) -> World {
        let (clock, t) = LoopClock::manual();
        let hub = LoopbackHub::new(clock, seed);
        let host = HostAuthority::new(Box::new(hub.host()), cfg);
        let crew = BotCrew::new(hub.clone(), Difficulty::Normal, seed);
        let mut w = World {
            t,
            hub,
            host,
            crew,
            humans: Vec::new(),
        };
        for _ in 0..humans {
            w.join_human();
        }
        w
    }

    fn join_human(&mut self) -> usize {
        let i = self.humans.len();
        self.join_human_as(i as u8)
    }

    fn join_human_as(&mut self, style: impl Into<Style>) -> usize {
        let style = style.into();
        let i = self.humans.len();
        let c = self.hub.connect(LoopbackConfig::PERFECT);
        self.humans.push(Human {
            s: ClientSession::new(Box::new(c), &format!("Human {i}"), style),
            bot: BotPlayer::new(Difficulty::Normal, 5 + i as u64),
        });
        self.run_until(5_000, |w| w.humans[i].s.my_slot().is_some());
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

    fn run_for(&mut self, ms: u64) {
        self.run_until(ms, |_| false);
    }

    fn add_bots(&mut self, n: usize) {
        for _ in 0..n {
            let name = format!("Bot{}", self.crew.len() + 1);
            let d = self.crew.difficulty();
            self.crew.add_bot(&self.host, d, &name).expect("add a bot");
            let want = self.host.bot_count() + 1;
            assert!(
                self.run_until(5_000, |w| w.host.bot_count() == want),
                "the bot was not seated"
            );
        }
    }

    fn seats(&self) -> Vec<(u8, String, bool, bool)> {
        self.host
            .lobby()
            .players
            .iter()
            .map(|p| (p.slot, p.name.clone(), p.bot, p.ready))
            .collect()
    }

    fn all_results(&self) -> bool {
        self.host.phase() == HostPhase::Results
            && self
                .humans
                .iter()
                .all(|h| *h.s.phase() == ClientPhase::Results)
    }
}

#[test]
fn bots_are_added_and_removed_within_the_cap_of_eight() {
    let mut w = World::new(1, 1);
    w.add_bots(7);
    assert_eq!(
        (
            w.host.human_count(),
            w.host.bot_count(),
            w.host.player_count()
        ),
        (1, 7, 8)
    );
    // Eight seats: the eighth bot is refused, and no ninth seat appears.
    let err = w
        .crew
        .add_bot(&w.host, Difficulty::Normal, "Extra")
        .unwrap_err();
    assert!(err.contains("full"), "{err}");
    w.run_for(300);
    assert_eq!((w.host.bot_count(), w.crew.len()), (7, 7));
    // People plus bots: another person's seat counts against the bots.
    for _ in 0..3 {
        assert_eq!(w.crew.remove_bot(&w.host), Ok(true));
    }
    assert!(
        w.run_until(2_000, |w| w.host.bot_count() == 4),
        "{:?}",
        w.seats()
    );
    w.join_human();
    w.join_human();
    assert_eq!((w.host.human_count(), w.host.bot_count()), (3, 4));
    assert!(
        w.crew
            .add_bot(&w.host, Difficulty::Hard, "One more")
            .is_ok(),
        "7 seats used: room for one"
    );
    assert!(
        w.crew
            .add_bot(&w.host, Difficulty::Hard, "Too many")
            .is_err(),
        "8 seats used: full"
    );
    for _ in 0..5 {
        let _ = w.crew.remove_bot(&w.host);
    }
    assert!(
        w.run_until(2_000, |w| w.host.bot_count() == 0),
        "{:?}",
        w.seats()
    );
    assert_eq!(w.crew.remove_bot(&w.host), Ok(false), "none left");
    // The people kept their seats (the two newcomers took the freed ones, 5 and 6).
    assert_eq!(
        w.seats().iter().map(|s| s.0).collect::<Vec<_>>(),
        vec![0, 5, 6]
    );
}

#[test]
fn bots_are_seated_as_bots_with_no_identity_and_always_ready() {
    let mut w = World::new(1, 2);
    w.add_bots(2);
    let seats = w.seats();
    assert_eq!(seats.len(), 3);
    assert_eq!(
        (seats[0].2, seats[0].3),
        (false, false),
        "the person is not ready until they say so"
    );
    for s in &seats[1..] {
        assert!(s.2 && s.3, "a bot seat is a bot and ready: {s:?}");
    }
    let lobby = w.host.lobby();
    assert!(
        lobby.players[1..]
            .iter()
            .all(|p| p.handicap == 10 && p.rtt_ms.is_none()),
        "handicap 1.0, no link time"
    );
    for slot in [1u8, 2] {
        assert!(w.host.persona(slot).is_none(), "a bot has no persona");
        // Every client sees the flag, and reads the seat as a bot with no persona.
        assert!(w.humans[0].s.is_bot(slot));
        assert_eq!(w.humans[0].s.seat_presence(slot), SeatPresenceState::Bot);
        assert!(w.humans[0].s.verified_persona(slot).is_none());
    }
    assert!(!w.humans[0].s.is_bot(0));
    // The host's epoch has no bot in it (nothing to prove).
    let id = w.host.epoch_id();
    w.run_for(6_000);
    assert!(w.host.epoch_id() >= id);
}

#[test]
fn a_bot_does_not_need_a_persona_where_a_person_does() {
    let check = PersonaCheck::new(|_| Ok(()));
    let cfg = HostConfig {
        seed: Some(3),
        require_persona: Some(check),
        ..HostConfig::default()
    };
    let mut w = World::with_cfg(0, 3, cfg);
    // A person with no proven key is refused; the host's own bot is not.
    let c = w.hub.connect(LoopbackConfig::PERFECT);
    let mut stranger = ClientSession::new(Box::new(c), "Stranger", 1);
    w.add_bots(1);
    for _ in 0..50 {
        let now = w.now();
        stranger.update(now);
        w.step();
    }
    assert!(
        matches!(stranger.phase(), ClientPhase::Rejected(_)),
        "{:?}",
        stranger.phase()
    );
    assert_eq!((w.host.human_count(), w.host.bot_count()), (0, 1));
}

#[test]
fn a_person_joining_a_full_lobby_takes_the_newest_bots_seat() {
    let mut w = World::new(1, 4);
    w.add_bots(7);
    let before = w.seats();
    let newest = before
        .iter()
        .find(|s| s.1 == "Bot7")
        .expect("the newest bot")
        .0;
    assert_eq!(w.crew.names().last().copied(), Some("Bot7"));
    // The door stays open with bots in the room: the person connects and is seated.
    let i = w.join_human();
    assert_eq!(
        w.humans[i].s.my_slot(),
        Some(newest),
        "the newest bot's seat"
    );
    assert!(
        w.run_until(2_000, |w| w.crew.len() == 6),
        "the bot was dropped"
    );
    let after = w.seats();
    assert_eq!(after.len(), 8);
    assert_eq!((w.host.human_count(), w.host.bot_count()), (2, 6));
    assert!(after.iter().all(|s| s.1 != "Bot7"), "{after:?}");
    // The others did not move.
    for s in before.iter().filter(|s| s.0 != newest) {
        assert!(
            after.contains(s) || after.iter().any(|a| a.0 == s.0 && a.1 == s.1),
            "{s:?} moved: {after:?}"
        );
    }
    // A second person takes the next newest.
    let j = w.join_human();
    assert_eq!(
        w.humans[j].s.my_slot().map(|s| w
            .host
            .lobby()
            .players
            .iter()
            .any(|p| p.slot == s && !p.bot)),
        Some(true)
    );
    assert!(w.run_until(2_000, |w| w.crew.len() == 5));
    assert!(w.seats().iter().all(|s| s.1 != "Bot6"));
    // With no bots left, a full lobby is full.
    for _ in 0..5 {
        let _ = w.crew.remove_bot(&w.host);
    }
    w.run_for(300);
    for _ in 0..6 {
        w.join_human();
    }
    assert_eq!(w.host.human_count(), 8);
    let c = w.hub.connect(LoopbackConfig::PERFECT);
    let mut late = ClientSession::new(Box::new(c), "Late", 0);
    for _ in 0..100 {
        late.update(w.now());
        w.step();
    }
    assert!(
        matches!(
            late.phase(),
            ClientPhase::Failed(_) | ClientPhase::Rejected(_)
        ),
        "{:?}",
        late.phase()
    );
}

#[test]
fn one_person_and_one_bot_can_start_and_one_person_alone_cannot() {
    let mut w = World::new(1, 5);
    assert!(w.host.start(w.now()).is_err(), "need two");
    w.add_bots(1);
    w.host.start(w.now()).expect("one person and one bot start");
    assert!(
        w.run_until(5_000, |w| *w.humans[0].s.phase() == ClientPhase::Playing
            || *w.humans[0].s.phase() == ClientPhase::Countdown)
    );
    assert_eq!(w.host.summary().players, 2);
    assert_eq!(w.host.summary().mode.as_deref(), Some("Duel"));
}

#[test]
fn a_match_with_one_person_and_two_bots_plays_to_the_end() {
    let mut w = World::new(1, 6);
    w.add_bots(2);
    w.host.start(w.now()).expect("start");
    assert!(
        w.run_until(CAP_MS, |w| w.all_results()),
        "no results: {:#?}",
        w.host.summary()
    );
    let s = w.host.summary();
    assert!(s.completed);
    assert_eq!(s.players, 3);
    assert_eq!(s.mode.as_deref(), Some("Party"));
    assert_eq!(w.host.violations().1, 0, "{:?}", w.host.violations().0);
    assert!(s.counters.handoffs > 0, "the bots played: {:?}", s.counters);
    // Everyone has a result, bots included.
    assert_eq!(s.standings.len(), 3);
}

#[test]
fn bots_are_always_ready_so_the_rematch_starts_when_the_people_are() {
    let mut w = World::new(2, 7);
    w.add_bots(2);
    w.host.start(w.now()).expect("start");
    assert!(w.run_until(CAP_MS, |w| w.all_results()));
    // After the match every person is not ready; the bots still show ready.
    let seats = w.seats();
    assert!(seats.iter().filter(|s| !s.2).all(|s| !s.3), "{seats:?}");
    assert!(seats.iter().filter(|s| s.2).all(|s| s.3), "{seats:?}");
    // One person ready: no countdown yet.
    w.humans[0].s.set_ready(true);
    w.run_for(1_000);
    assert_eq!(w.host.rematch_broadcasts(), 0);
    // The second person readies: the 3-2-1 starts, with no help from the bots.
    w.humans[1].s.set_ready(true);
    assert!(
        w.run_until(1_000, |w| w
            .humans
            .iter()
            .all(|h| h.s.rematch_ends_at().is_some())),
        "no 3-2-1"
    );
    assert!(w.bots_show_ready());
    // At 0 the next match starts and plays to the end.
    assert!(w.run_until(10_000, |w| w.host.phase() == HostPhase::Playing));
    assert!(w.run_until(CAP_MS, |w| w.all_results()));
    assert_eq!(w.host.violations().1, 0, "{:?}", w.host.violations().0);
}

impl World {
    /// Every bot seat shows ready (no bot client ever sends a Ready: the host counts them).
    fn bots_show_ready(&self) -> bool {
        self.host
            .lobby()
            .players
            .iter()
            .filter(|p| p.bot)
            .all(|p| p.ready)
    }
}

#[test]
fn a_difficulty_change_applies_to_every_bot_and_the_next() {
    let mut w = World::new(1, 8);
    w.add_bots(2);
    assert_eq!(w.crew.difficulty(), Difficulty::Normal);
    w.crew.set_difficulty(Difficulty::Hard);
    w.add_bots(1);
    assert_eq!(w.crew.difficulty(), Difficulty::Hard);
    w.crew.add_bot(&w.host, Difficulty::Easy, "Soft").unwrap();
    assert_eq!(
        w.crew.difficulty(),
        Difficulty::Easy,
        "one difficulty for all"
    );
    assert_eq!(w.crew.len(), 4);
    // Not in a running match.
    w.run_for(300);
    w.host.start(w.now()).unwrap();
    w.run_for(100);
    assert!(w.crew.add_bot(&w.host, Difficulty::Easy, "Late").is_err());
    assert!(w.crew.remove_bot(&w.host).is_err());
}

#[test]
fn the_lobby_view_bot_flag_round_trips_and_a_lying_host_shows_no_identity() {
    let lobby = proto::LobbyView {
        room_name: "R".into(),
        players: (0..3u8)
            .map(|slot| proto::LobbyPlayer {
                slot,
                name: format!("P{slot}"),
                style: Style::palette(slot),
                ready: slot > 0,
                link: proto::LinkKind::Local,
                rtt_ms: None,
                handicap: 10,
                bot: slot == 2,
            })
            .collect(),
        pending: Vec::new(),
        host_slot: Some(0),
    };
    let bytes = proto::encode(&ToClient::Lobby(lobby.clone())).unwrap();
    match proto::decode::<ToClient>(&bytes).unwrap() {
        ToClient::Lobby(back) => {
            assert_eq!(back, lobby);
            assert_eq!(
                back.players.iter().map(|p| p.bot).collect::<Vec<_>>(),
                vec![false, false, true]
            );
        }
        other => panic!("{other:?}"),
    }
    // Live: the flag the host holds is the one a client reads.
    let mut w = World::new(2, 9);
    w.add_bots(1);
    assert!(
        w.run_until(1_000, |w| w.humans[1].s.lobby().is_some_and(|l| l
            .players
            .iter()
            .filter(|p| p.bot)
            .count()
            == 1))
    );
    let l = w.humans[1].s.lobby().unwrap();
    assert_eq!(
        l.players.iter().map(|p| p.bot).collect::<Vec<_>>(),
        vec![false, false, true]
    );
}

/// Bots are never epoch members, so seating or removing one starts no epoch; a person
/// joining still does.
#[test]
fn bot_seat_changes_start_no_presence_epoch_but_a_person_joining_does() {
    // A host key, so the lobby runs epochs at all.
    let cfg = HostConfig { seed: Some(12), host_pubkey: Some([0xAA; 32]), ..HostConfig::default() };
    let mut w = World::with_cfg(1, 12, cfg);
    assert!(w.run_until(5_000, |w| w.host.epoch_id() >= 1), "the lobby runs epochs");
    // Settle (the epoch gap), then churn bots well inside the 5 s heartbeat, which
    // would start an epoch on its own.
    w.run_for(600);
    let (id, t0) = (w.host.epoch_id(), w.now());
    for _ in 0..2 {
        w.add_bots(7);
        w.run_for(100);
        while w.crew.remove_bot(&w.host).unwrap() {
            w.run_for(20);
        }
        w.run_for(100);
    }
    w.run_for(700);
    assert!(w.now() - t0 < 4_000, "the churn fits inside the heartbeat: {} ms", w.now() - t0);
    assert_eq!(w.host.bot_count(), 0);
    assert_eq!(w.host.epoch_id(), id, "bot adds and removals start no epoch");
    // A person joining does.
    w.join_human();
    w.run_for(2_000);
    assert!(w.host.epoch_id() > id, "a person joining starts an epoch");
}

/// The host does not relay snapshots to bot links, and a match of one person and
/// three bots (some ghosts along the way) still plays to the end.
#[test]
fn bots_get_no_snapshot_relays_and_a_one_person_three_bot_match_still_plays() {
    let mut w = World::new(1, 21);
    w.add_bots(3);
    w.host.start(w.now()).expect("start");
    let done = w.run_until(CAP_MS, |w| w.all_results());
    assert!(done, "no results: {:#?}", w.host.summary());
    // Snapshots are cleared at the results, so sample a second match during play.
    let mut w = World::new(1, 21);
    w.add_bots(3);
    w.host.start(w.now()).expect("start");
    w.run_for(20_000);
    assert_eq!(w.crew.snapshots_held(), 0, "a bot link gets no snapshot relays");
    assert!(!w.humans[0].s.snapshots().is_empty(), "a person still does");
    assert!(w.host.counters().snapshots_relayed > 0);
    assert_eq!(w.host.violations().1, 0, "{:?}", w.host.violations().0);
}

fn style_of(w: &World, name: &str) -> Option<Style> {
    w.host.lobby().players.iter().find(|p| p.name == name).map(|p| p.style)
}

/// No two seats are `too_close`.
fn all_distinct(w: &World) -> bool {
    let ps = w.host.lobby().players;
    ps.iter().enumerate().all(|(i, a)| ps.iter().skip(i + 1).all(|b| !a.style.too_close(&b.style)))
}

#[test]
fn people_take_their_colour_from_bots_and_the_first_to_join_keeps_it() {
    let mut w = World::new(1, 9);
    w.add_bots(3);
    // The first bot asked for 3 and got it.
    assert_eq!(style_of(&w, "Bot1"), Some(Style::palette(3)));
    // A person asking for 3 takes it from the bot.
    let a = w.join_human_as(Style::palette(3));
    w.run_for(100);
    let name_a = format!("Human {a}");
    assert_eq!(style_of(&w, &name_a), Some(Style::palette(3)));
    assert_ne!(style_of(&w, "Bot1"), Some(Style::palette(3)));
    assert!(all_distinct(&w));
    // A later person asking for 3 does not get it.
    let b = w.join_human_as(Style::palette(3));
    w.run_for(100);
    let name_b = format!("Human {b}");
    assert_eq!(style_of(&w, &name_a), Some(Style::palette(3)));
    assert_ne!(style_of(&w, &name_b), Some(Style::palette(3)));
    assert!(all_distinct(&w));
    // When the first leaves, the next person in join order gets it, not a bot.
    w.humans.remove(a);
    assert!(w.run_until(2_000, |w| style_of(w, &name_a).is_none()));
    w.run_for(100);
    assert_eq!(style_of(&w, &name_b), Some(Style::palette(3)));
    assert!(all_distinct(&w));
    // In a full lobby, a person still gets their colour from the bots.
    w.add_bots(8 - w.host.lobby().players.len());
    let wanted = style_of(&w, "Bot2").expect("Bot2");
    let c = w.join_human_as(wanted);
    w.run_for(300);
    let slot = w.humans[c].s.my_slot().expect("seated");
    let got = w.host.lobby().players.iter().find(|p| p.slot == slot).map(|p| p.style);
    assert_eq!(got, Some(wanted));
    // Eight seats cannot all be told apart (Magenta and Coral are closer than 0.10), but no more than that one pair.
    let ps = w.host.lobby().players;
    let close = ps.iter().enumerate().flat_map(|(i, a)| ps.iter().skip(i + 1).filter(move |b| a.style.too_close(&b.style))).count();
    assert!(close <= 1, "{close} close pairs in {ps:?}");
}

#[test]
fn a_custom_style_is_kept() {
    let mut w = World::new(1, 11);
    let custom = Style::two([255, 140, 60], [150, 120, 255]);
    assert!(custom.is_readable());
    let a = w.join_human_as(custom);
    w.run_for(100);
    assert_eq!(style_of(&w, &format!("Human {a}")), Some(custom));
    let solid = Style::solid([200, 90, 255]);
    assert!(solid.is_readable());
    let b = w.join_human_as(solid);
    w.run_for(100);
    assert_eq!(style_of(&w, &format!("Human {b}")), Some(solid));
}

#[test]
fn a_near_duplicate_is_pushed_to_a_palette_colour() {
    let mut w = World::new(1, 12);
    let first = Style::solid([255, 140, 60]);
    let a = w.join_human_as(first);
    w.run_for(100);
    // One shade off the first: too close, so the later person gets a solid palette colour.
    let second = Style::solid([252, 142, 64]);
    assert!(first.too_close(&second));
    let b = w.join_human_as(second);
    w.run_for(100);
    let (sa, sb) = (style_of(&w, &format!("Human {a}")).unwrap(), style_of(&w, &format!("Human {b}")).unwrap());
    assert_eq!(sa, first, "the first to join keeps it");
    assert_ne!(sb, second);
    assert!(sb.is_solid() && (0..8).any(|i| Style::palette(i) == sb), "{sb:?} is not a palette colour");
    assert!(!sb.too_close(&sa));
    assert!(all_distinct(&w));
}

#[test]
fn a_pushed_player_gets_their_colour_back_when_the_clash_leaves_on_the_results_screen() {
    let mut w = World::new(1, 21);
    let first = Style::solid([255, 140, 60]);
    let second = Style::solid([252, 142, 64]);
    assert!(first.too_close(&second));
    let a = w.join_human_as(first);
    let b = w.join_human_as(second);
    w.run_for(100);
    let (na, nb) = (format!("Human {a}"), format!("Human {b}"));
    assert_eq!(style_of(&w, &na), Some(first));
    let pushed = style_of(&w, &nb).unwrap();
    assert_ne!(pushed, second, "the later one is pushed");
    w.host.start(w.now()).expect("start");
    assert!(w.run_until(CAP_MS, |w| w.all_results()));
    // The match is over; the colour-holder leaves from the results screen.
    w.humans[a].s.leave();
    let gone = w.humans.remove(a);
    drop(gone);
    assert!(w.run_until(5_000, |w| style_of(w, &na).is_none()));
    assert_eq!(w.host.phase(), HostPhase::Results);
    // The roster the clients hold already shows the new look.
    w.run_for(200);
    assert_eq!(style_of(&w, &nb), Some(second), "recoloured on the results screen");
    w.host.to_lobby();
    w.run_for(300);
    assert_eq!(w.host.phase(), HostPhase::Lobby);
    assert_eq!(style_of(&w, &nb), Some(second), "and still so in the lobby");
    // `b` sat after `a`, so its index fell by one.
    let seen = w.humans[b - 1].s.lobby().and_then(|l| l.players.iter().find(|p| p.name == nb).map(|p| p.style));
    assert_eq!(seen, Some(second), "the client sees it too");
    assert!(all_distinct(&w));
}

#[test]
fn two_tone_styles_are_compared_both_ways_round() {
    let mut w = World::new(1, 13);
    let (x, y) = ([255, 140, 60], [150, 120, 255]);
    let first = Style::two(x, y);
    let a = w.join_human_as(first);
    w.run_for(100);
    // The same two colours the other way round (and so the same midpoint) is the same look.
    let b = w.join_human_as(Style::two(y, x));
    w.run_for(100);
    let sb = style_of(&w, &format!("Human {b}")).unwrap();
    assert_eq!(style_of(&w, &format!("Human {a}")), Some(first));
    assert!(sb.is_solid(), "the flipped copy is pushed to a palette colour: {sb:?}");
    assert!(all_distinct(&w));
    // Ends that match crossed over, though the midpoints are far apart, are also the same look.
    let mut w = World::new(1, 14);
    let (p, q, r) = ([255, 140, 60], [150, 120, 255], [190, 255, 90]);
    let first = Style::two(p, q);
    // `a`: p to q. `b`: q to p-ish: each end within 0.10 of the other's opposite end.
    let near_p = [253, 142, 62];
    let near_q = [148, 122, 253];
    let c = w.join_human_as(first);
    w.run_for(100);
    let d = w.join_human_as(Style::two(near_q, near_p));
    w.run_for(100);
    let sd = style_of(&w, &format!("Human {d}")).unwrap();
    assert_ne!(sd, Style::two(near_q, near_p));
    assert_eq!(style_of(&w, &format!("Human {c}")), Some(first));
    // But a different second colour is a different look, and is kept.
    let e = w.join_human_as(Style::two(p, r));
    w.run_for(100);
    assert_eq!(style_of(&w, &format!("Human {e}")), Some(Style::two(p, r)));
}

#[test]
fn a_bot_is_never_close_to_a_person() {
    let mut w = World::new(1, 15);
    // A person whose custom colour sits right on a palette colour the bots would ask for.
    let near_bot1 = Style::solid([251, 190, 36]); // amber: Bot1 asks for palette 3
    let a = w.join_human_as(near_bot1);
    w.run_for(100);
    w.add_bots(4);
    w.run_for(200);
    let people = [format!("Human {a}"), "Human 0".to_string()];
    let ps = w.host.lobby().players;
    for b in ps.iter().filter(|p| p.bot) {
        assert!(b.style.is_solid() && (0..8).any(|i| Style::palette(i) == b.style), "bot {} is not a palette colour", b.name);
        for p in ps.iter().filter(|p| people.contains(&p.name)) {
            assert!(!b.style.too_close(&p.style), "{} is close to {}", b.name, p.name);
        }
    }
    assert!(all_distinct(&w));
    // And a person joining later takes the colour from the bot, not the other way round.
    let bot_colour = style_of(&w, "Bot2").unwrap();
    let c = w.join_human_as(bot_colour);
    w.run_for(100);
    assert_eq!(style_of(&w, &format!("Human {c}")), Some(bot_colour));
    assert!(all_distinct(&w));
}

#[test]
fn the_host_clamps_a_too_dark_colour() {
    let mut w = World::new(1, 16);
    let a = w.join_human_as(Style::two([0, 0, 0], [10, 10, 40]));
    w.run_for(100);
    let s = style_of(&w, &format!("Human {a}")).unwrap();
    assert_ne!(s, Style::two([0, 0, 0], [10, 10, 40]));
    assert!(s.is_readable(), "{s:?} is under the floor");
    // And a plain black one, which has no hue to keep.
    let b = w.join_human_as(Style::solid([1, 1, 1]));
    w.run_for(300);
    let sly = style_of(&w, &format!("Human {b}")).expect("seated");
    assert!(sly.is_readable(), "{sly:?} is under the floor");
}
