//! Bluetooth play end to end on the desktop, no phones: three engines in one
//! process share a fake radio (`platform::ble_fake`). One hosts, two find the
//! game with `seen()`, connect, and wait at the door until the host accepts
//! each; a match then plays to completion on autopilot with the Bluetooth
//! seats shown as present. Also guests (nobody signed in) and the
//! Bluetooth permission states in Nearby.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::audio::Audio;
use crate::cli::Options;
use crate::engine::Engine;
use crate::haptics::NoHaptics;
use crate::online::host_link::BtStatus;
use crate::online::session::Who;
use crate::online::Online;
use crate::platform::ble::{Ble, BleSeen, BleState};
use crate::platform::ble_fake::{FakeAir, FakeBle};
use crate::platform::data_dir::Profile;
use crate::ui::screens::home::{HomeAction, HomeScreen};
use crate::ui::screens::join::{JoinAction, JoinScreen, JoinStage};
use crate::ui::screens::lobby::{LobbyAction, LobbyScreen};
use crate::ui::screens::nearby::{NearbyAction, NearbyScreen};
use crate::ui::screens::test_support::{online, online_at, temp_dir, Harness};
use crate::ui::screens::{Screen, ScreenKind, Transition};
use decented_signet::relay::FakeNetwork;
use twang_session::proto::LinkKind;

const T: Duration = Duration::from_secs(30);

/// An engine whose owner already chose "Bluetooth" for hosting on this device.
fn engine(tag: &str, net: &FakeNetwork, persona: &str, ble: Arc<dyn Ble>) -> Engine {
    engine_with(tag, net, persona, ble, Profile { onboarded: true, bluetooth_host: true, ..Profile::default() })
}

fn engine_with(tag: &str, net: &FakeNetwork, persona: &str, ble: Arc<dyn Ble>, profile: Profile) -> Engine {
    let mut o: Online = online(tag, net, Some(persona));
    assert!(o.sign_in_blocking(T), "{persona} signs in");
    o.ble = ble;
    let dir = o.net_config().data_dir.clone();
    let opts = Options { autoplay: true, ..Options::default() };
    Engine::new(Box::new(HomeScreen::new()), Audio::silent(), Box::new(NoHaptics::default()), profile, dir, opts, o)
}

fn frame(e: &mut Engine) {
    let out = e.frame(1.0 / 60.0, twang_core::Vec2::new(450.0, 900.0), 1.0, egui::RawInput::default());
    assert!(!out.quit);
}

fn run(engines: &mut [&mut Engine], timeout: Duration, what: &str, mut done: impl FnMut(&mut [&mut Engine]) -> bool) {
    let deadline = Instant::now() + timeout;
    while !done(engines) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}: {:?}", engines.iter().map(|e| e.kind()).collect::<Vec<_>>());
        for e in engines.iter_mut() {
            frame(e);
        }
        std::thread::sleep(Duration::from_millis(4));
    }
}

fn lobby<R>(e: &mut Engine, f: impl FnOnce(&mut LobbyScreen) -> R) -> Option<R> {
    e.router.screen().as_any_mut().downcast_mut::<LobbyScreen>().map(f)
}

fn join_stage(e: &mut Engine) -> Option<JoinStage> {
    e.router.screen().as_any_mut().downcast_mut::<JoinScreen>().map(|j| j.stage.clone())
}

fn nearby_ble(e: &mut Engine) -> Vec<BleSeen> {
    e.router.screen().as_any_mut().downcast_mut::<NearbyScreen>().map(|n| n.ble.clone()).unwrap_or_default()
}

/// A joiner opens Nearby, taps the one Bluetooth row and says yes to the
/// room; only that dials. It is not seated yet. Returns the room name the
/// host's welcome carried.
fn knock(host: &mut Engine, joiner: &mut Engine, host_room: &str) -> String {
    if joiner.kind() != ScreenKind::Nearby {
        assert!(joiner.with_screen::<HomeScreen>(|_, _| Transition::To(Box::new(NearbyScreen::new()))));
    }
    run(&mut [host, joiner], T, "the Bluetooth game in Nearby", |es| !nearby_ble(es[1]).is_empty());
    let seen = nearby_ble(joiner);
    assert_eq!(seen.len(), 1, "exactly one game in range");
    assert_eq!(seen[0].advert.room_label(), host_room, "the row shows the room id the host advertised");
    let prompts = lobby(host, |l| l.join_prompts().len()).unwrap();
    assert!(joiner.with_screen::<NearbyScreen>(|s, ctx| s.act(NearbyAction::Join(0), ctx)));
    assert_eq!(joiner.kind(), ScreenKind::Join);
    // "Join room XXXX?" at once, before anything is dialed.
    let Some(JoinStage::ConfirmBluetooth { room, .. }) = join_stage(joiner) else { panic!("{:?}", join_stage(joiner)) };
    assert_eq!(room, host_room);
    for _ in 0..30 {
        frame(host);
        frame(joiner);
    }
    assert_eq!(dialed(joiner), Some(false), "the joiner dialed before its tap");
    assert_eq!(lobby(host, |l| l.join_prompts().len()), Some(prompts), "something reached the host before the joiner's tap");
    assert!(matches!(join_stage(joiner), Some(JoinStage::ConfirmBluetooth { .. })));
    assert!(joiner.with_screen::<JoinScreen>(|s, ctx| s.act(JoinAction::Confirm, ctx)));
    assert_eq!(dialed(joiner), Some(true));
    // What the host's welcome carried, before the host accepts anything.
    run(&mut [host, joiner], T, "the host's welcome", |es| welcome(es[1]).is_some());
    welcome_room_name(joiner)
}

/// Whether the join screen has a session (dialed), or `None` off it.
fn dialed(e: &mut Engine) -> Option<bool> {
    e.router.screen().as_any_mut().downcast_mut::<JoinScreen>().map(|j| j.session().is_some())
}

/// The host as the joiner's link proved it so far, while on the join screen.
fn welcome(e: &mut Engine) -> Option<twang_session::transport::HostIdentity> {
    let j = e.router.screen().as_any_mut().downcast_mut::<JoinScreen>()?;
    j.session()?.me().host_identity().cloned()
}

/// At the door (on the join screen): the host key the joiner knows, and how
/// many seats it holds a verified persona for.
fn at_the_door(e: &mut Engine) -> Option<(Option<[u8; 32]>, usize)> {
    let j = e.router.screen().as_any_mut().downcast_mut::<JoinScreen>()?;
    let m = j.session()?;
    Some((m.me().host_key(), m.verified_personas().len()))
}

#[test]
fn three_phones_play_a_whole_match_over_fake_bluetooth_with_the_host_accepting_each() {
    let net = FakeNetwork::new();
    let air = FakeAir::new();
    let mut host = engine("bt-host", &net, "Alex", Arc::new(FakeBle::new(air.clone())));
    let mut j1 = engine("bt-j1", &net, "Sam", Arc::new(FakeBle::new(air.clone())));
    let mut j2 = engine("bt-j2", &net, "Kim", Arc::new(FakeBle::new(air.clone())));
    // A short match: one life each.
    host.online.dev.tunables.lives = 1;

    assert!(host.with_screen::<HomeScreen>(|s, ctx| s.act(HomeAction::Host, ctx)));
    assert_eq!(host.kind(), ScreenKind::Lobby);
    // The Bluetooth door opens by itself on a ready radio: one game, two doors.
    run(&mut [&mut host], T, "Bluetooth advertising", |es| lobby(es[0], |l| matches!(l.bt_status(), BtStatus::On { .. })).unwrap());
    let BtStatus::On { room } = lobby(&mut host, |l| l.bt_status()).unwrap() else { unreachable!() };
    assert_eq!(room.len(), 4);

    knock(&mut host, &mut j1, &room);
    run(&mut [&mut host, &mut j1], T, "the host's prompt for Sam", |es| lobby(es[0], |l| !l.join_prompts().is_empty()).unwrap());
    let prompts = lobby(&mut host, |l| l.join_prompts()).unwrap();
    assert_eq!(prompts.len(), 1);
    // Not a contact: the name it typed, plain, no tick, and the verified key line.
    // Never the radio's label.
    let sam = crate::online::fake_signer::persona_keys("Sam").public_key();
    assert!(matches!(&prompts[0].who, Who::Verified(info) if info.persona == sam), "{:?}", prompts[0]);
    let who = lobby(&mut host, |l| l.prompt_identity(&prompts[0])).unwrap();
    assert!(!who.tick() && who.name == "Sam", "{who:?}");
    assert!(who.aside.as_deref().is_some_and(|a| a.starts_with("verified key \u{b7} npub1")), "{who:?}");
    // Not seated yet: only the host's own seat, and the joiner is still at the door.
    for _ in 0..30 {
        frame(&mut host);
        frame(&mut j1);
    }
    assert_eq!(lobby(&mut host, |l| l.session().unwrap().lobby().unwrap().players.len()), Some(1), "Bluetooth joiners wait for Accept");
    assert_eq!(j1.kind(), ScreenKind::Join);

    // Kim is one of the host's contacts: her prompt names her by the host's
    // own label for her, with the tick, as her seat will (and only hers).
    let kim = crate::online::fake_signer::persona_keys("Kim").public_key();
    host.online.demo_contacts = Some(vec![decented_signet::Contact {
        id: "k".repeat(32),
        display_name: "Kim from school".into(),
        identities: vec![kim],
        tier: Some(decented_signet::Tier::Kin),
        blocked: false,
    }]);
    knock(&mut host, &mut j2, &room);
    run(&mut [&mut host, &mut j1, &mut j2], T, "two prompts, Kim's by name", |es| {
        lobby(es[0], |l| {
            let ps = l.join_prompts();
            ps.len() == 2 && ps.iter().any(|p| l.prompt_identity(p).name == "Kim from school")
        })
        .unwrap()
    });
    for p in lobby(&mut host, |l| l.join_prompts()).unwrap() {
        let who = lobby(&mut host, |l| l.prompt_identity(&p)).unwrap();
        match &p.who {
            Who::Verified(info) if info.persona == kim => {
                assert!(who.tick(), "{who:?}");
                assert_eq!((who.name.as_str(), who.aside.as_deref()), ("Kim from school", None));
            }
            // Sam is no contact: what it typed, no tick, and the dim key line.
            _ => {
                assert!(!who.tick(), "{who:?}");
                assert_eq!(who.name, "Sam");
                assert!(who.aside.as_deref().is_some_and(|a| a.starts_with("verified key \u{b7} npub1")), "{who:?}");
            }
        }
    }

    // The host accepts both.
    for p in lobby(&mut host, |l| l.join_prompts()).unwrap() {
        assert!(host.with_screen::<LobbyScreen>(|s, ctx| s.act(LobbyAction::AcceptPending(p.peer), ctx)));
    }
    run(&mut [&mut host, &mut j1, &mut j2], T, "all three in the lobby", |es| {
        es[1].kind() == ScreenKind::Lobby && es[2].kind() == ScreenKind::Lobby && lobby(es[0], |l| l.session().unwrap().lobby().unwrap().players.len()) == Some(3)
    });
    let players = lobby(&mut host, |l| l.session().unwrap().lobby().unwrap().players).unwrap();
    assert_eq!(players.iter().filter(|p| p.link == LinkKind::Bluetooth).count(), 2, "{players:?}");
    // Both Bluetooth seats prove presence and verify, as on LAN.
    run(&mut [&mut host, &mut j1, &mut j2], T, "Bluetooth seats Present", |es| {
        let rows = lobby(es[0], |l| l.seat_rows()).unwrap();
        rows.iter().filter(|r| !r.me && r.seat.is_present()).count() == 2
    });
    // The seat names Kim from the same source as her prompt did.
    let rows = lobby(&mut host, |l| l.seat_rows()).unwrap();
    assert!(rows.iter().any(|r| r.shown_name() == "Kim from school" && r.tick()), "{rows:?}");
    let sam_row = rows.iter().find(|r| r.name == "Sam").expect("Sam's seat");
    assert!(!sam_row.tick() && sam_row.shown.key_line.is_some(), "{sam_row:?}");
    let host_view = lobby(&mut j1, |l| l.session().unwrap().verified_personas().len()).unwrap();
    assert!(host_view >= 1, "the joiner sees the host's persona in the lobby after being accepted");

    // Play to the end on autopilot.
    assert!(host.with_screen::<LobbyScreen>(|s, ctx| s.act(LobbyAction::Start, ctx)));
    run(&mut [&mut host, &mut j1, &mut j2], T, "the game scene", |es| es.iter().all(|e| e.kind() == ScreenKind::Game));
    run(&mut [&mut host, &mut j1, &mut j2], Duration::from_secs(240), "the match to finish", |es| es.iter().all(|e| e.kind() == ScreenKind::Results));
}

#[test]
fn a_declined_bluetooth_joiner_is_dropped_and_never_seated() {
    let net = FakeNetwork::new();
    let air = FakeAir::new();
    let mut host = engine("bt-host2", &net, "Ria", Arc::new(FakeBle::new(air.clone())));
    let mut j1 = engine("bt-jx", &net, "Jax", Arc::new(FakeBle::new(air.clone())));
    assert!(host.with_screen::<HomeScreen>(|s, ctx| s.act(HomeAction::Host, ctx)));
    run(&mut [&mut host], T, "advertising", |es| lobby(es[0], |l| matches!(l.bt_status(), BtStatus::On { .. })).unwrap());
    let BtStatus::On { room } = lobby(&mut host, |l| l.bt_status()).unwrap() else { unreachable!() };
    knock(&mut host, &mut j1, &room);
    run(&mut [&mut host, &mut j1], T, "prompt", |es| lobby(es[0], |l| !l.join_prompts().is_empty()).unwrap());
    let peer = lobby(&mut host, |l| l.join_prompts()[0].peer).unwrap();
    assert!(host.with_screen::<LobbyScreen>(|s, ctx| s.act(LobbyAction::KickPending(peer), ctx)));
    // The joiner is told no (its link is closed), and the room stays at one seat.
    run(&mut [&mut host, &mut j1], T, "joiner dropped", |es| matches!(join_stage(es[1]), Some(JoinStage::Failed { .. })));
    assert_eq!(lobby(&mut host, |l| l.session().unwrap().lobby().unwrap().players.len()), Some(1));
    assert!(lobby(&mut host, |l| l.join_prompts().is_empty()).unwrap());
}

#[test]
fn nearby_walks_the_player_through_bluetooth_permission_and_hides_it_when_unsupported() {
    let net = FakeNetwork::new();
    let mut h = Harness::with_online(online("bt-near", &net, Some("Nia")));
    assert!(h.online.sign_in_blocking(T));
    let fake = Arc::new(FakeBle::new(FakeAir::new()));
    h.online.ble = fake.clone();
    let mut n = NearbyScreen::new();

    fake.set_state(BleState::NeedsPermission);
    let _ = n.update(&mut h.ctx(1.0 / 60.0, 0.0));
    assert_eq!(n.ble_state, BleState::NeedsPermission);
    assert!(n.ble.is_empty());
    // "Turn on Bluetooth play" asks for permission, then the radio is ready and scans.
    let _ = n.act(NearbyAction::BluetoothPermission, &mut h.ctx(0.0, 0.0));
    fake.set_state(BleState::Ready);
    let _ = n.update(&mut h.ctx(1.0 / 60.0, 0.0));
    assert_eq!(n.ble_state, BleState::Ready);

    fake.set_state(BleState::Off);
    let _ = n.update(&mut h.ctx(1.0 / 60.0, 0.0));
    assert_eq!(n.ble_state, BleState::Off);
    let _ = n.act(NearbyAction::BluetoothEnable, &mut h.ctx(0.0, 0.0));

    fake.set_state(BleState::PermissionDenied);
    let _ = n.update(&mut h.ctx(1.0 / 60.0, 0.0));
    assert_eq!(n.ble_state, BleState::PermissionDenied);

    // No Bluetooth on the device: nothing about it appears.
    let mut h2 = Harness::with_online(online("bt-none", &net, Some("Nia")));
    let mut n2 = NearbyScreen::new();
    let _ = n2.update(&mut h2.ctx(1.0 / 60.0, 0.0));
    assert_eq!(n2.ble_state, BleState::Unsupported);
    assert!(n2.ble.is_empty());
    assert_eq!(crate::ui::screens::nearby::HELP_TEXT, "No Wi-Fi? Use Bluetooth, or join one phone's hotspot.");
}

/// An engine whose owner never signed in, known only by the name typed on it.
fn signed_out(tag: &str, name: &str, ble: Arc<dyn Ble>) -> Engine {
    let mut o = online(tag, &FakeNetwork::new(), None);
    o.ble = ble;
    let dir = o.net_config().data_dir.clone();
    let profile = Profile { onboarded: true, bluetooth_host: true, name: name.into(), ..Profile::default() };
    Engine::new(Box::new(HomeScreen::new()), Audio::silent(), Box::new(NoHaptics::default()), profile, dir, Options { autoplay: true, ..Options::default() }, o)
}

/// Signed out, a player finds a Bluetooth game, waits for the host's Accept
/// and is seated as a guest: with a signed-in host's ordinary room, and with
/// a host who is not signed in either.
#[test]
fn a_signed_out_player_joins_over_bluetooth_whether_or_not_the_host_is_signed_in() {
    use crate::online::session::Seat;
    for host_signed_in in [true, false] {
        let air = FakeAir::new();
        let radio = || Arc::new(FakeBle::new(air.clone()));
        let mut host = if host_signed_in { engine("bt-g-host", &FakeNetwork::new(), "Alex", radio()) } else { signed_out("bt-g-host-out", "Hal", radio()) };
        let mut pip = signed_out("bt-g-pip", "Pip", radio());
        if host_signed_in {
            assert!(host.with_screen::<HomeScreen>(|s, ctx| s.act(HomeAction::Host, ctx)));
        } else {
            assert!(host.with_screen::<HomeScreen>(|s, ctx| s.act(HomeAction::Nearby, ctx)));
            assert!(host.with_screen::<NearbyScreen>(|s, ctx| s.act(NearbyAction::Host, ctx)));
        }
        assert_eq!(host.kind(), ScreenKind::Lobby);
        run(&mut [&mut host], T, "advertising", |es| lobby(es[0], |l| matches!(l.bt_status(), BtStatus::On { .. })).unwrap());
        let BtStatus::On { room } = lobby(&mut host, |l| l.bt_status()).unwrap() else { unreachable!() };
        knock(&mut host, &mut pip, &room);
        run(&mut [&mut host, &mut pip], T, "the host's prompt", |es| lobby(es[0], |l| !l.join_prompts().is_empty()).unwrap());
        for _ in 0..30 {
            frame(&mut host);
            frame(&mut pip);
        }
        assert_eq!(pip.kind(), ScreenKind::Join, "a guest waits for Accept like anyone else");
        let p = lobby(&mut host, |l| l.join_prompts()).unwrap().remove(0);
        assert_eq!((&p.who, p.hello_name.as_str()), (&Who::Guest, "Pip"));
        assert!(host.with_screen::<LobbyScreen>(|s, ctx| s.act(LobbyAction::AcceptPending(p.peer), ctx)));
        run(&mut [&mut host, &mut pip], T, "the guest in the lobby", |es| es[1].kind() == ScreenKind::Lobby);
        run(&mut [&mut host, &mut pip], T, "both seats settled", |es| {
            es.iter_mut().all(|e| {
                lobby(e, |l| {
                    let m = l.session().unwrap();
                    let Some(room) = m.lobby() else { return false };
                    let seats: Vec<Seat> = room.players.iter().map(|p| m.seat(p.slot)).collect();
                    matches!((&seats[..], host_signed_in), ([Seat::Present(_), Seat::Guest], true) | ([Seat::Guest, Seat::Guest], false))
                })
                .unwrap()
            })
        });
        assert!(!lobby(&mut pip, |l| l.session().unwrap().me().host_problem()).unwrap());
    }
}

/// Nearby play never asks for anything. A stored, valid attestation is shown,
/// whatever the refresh clock says, and nothing is refreshed for it (that
/// would be a doomed relay request off-grid); without one the player is a guest.
#[test]
fn nearby_play_shows_a_stored_valid_attestation_and_is_a_guest_without_one() {
    let net = FakeNetwork::new();
    let mut o = online("bt-offgrid", &net, Some("Ola"));
    // Signed out: a guest, under the name on this phone.
    assert!(o.plays_as_guest());
    assert_eq!(o.nearby_name("Typed"), "Typed");
    assert_eq!(o.nearby_proof(), (None, Vec::new()));
    assert!(o.sign_in_blocking(T));
    assert!(!o.plays_as_guest());
    assert_eq!(o.nearby_name("Typed"), "Ola");
    assert_eq!(o.nearby_proof(), (o.attestation_json(), o.inbox_relays()));
    assert!(o.nearby_proof().0.is_some());
    assert!(!o.attesting(), "no refresh gates or starts nearby");
}

/// Signed in, but with no attestation to show: a guest, and the persona's
/// name is not used (nobody could check it).
#[test]
fn a_persona_without_an_attestation_is_a_guest_nearby() {
    let net = FakeNetwork::new();
    let dir = temp_dir("bt-offgrid-missing");
    let mut o = online_at(dir.clone(), &net, Some("Ola"));
    assert!(o.sign_in_blocking(T));
    assert!(!o.plays_as_guest(), "it was ready before the attestation went");
    drop(o);
    // The stored attestation is gone (a phone restored without it): the session resumes, unattested.
    std::fs::remove_file(dir.join("signet").join("attestation.json")).expect("the stored attestation");
    let o = online_at(dir, &net, Some("Ola"));
    assert!(o.signed_in(), "the session resumes");
    assert!(o.plays_as_guest());
    assert_eq!((o.nearby_name("Typed"), o.nearby_proof()), ("Typed".to_string(), (None, Vec::new())));
}

/// An attestation that has run out is not shown nearby, though it is still
/// stored (the test moves this device's clock past its `valid_until`).
#[test]
fn an_expired_attestation_is_never_sent_nearby() {
    let net = FakeNetwork::new();
    let mut o = online("bt-offgrid-expired", &net, Some("Ola"));
    assert!(o.sign_in_blocking(T));
    assert!(!o.plays_as_guest(), "a fresh attestation is valid");
    // 91 days on: past the 90-day validity.
    o.clock_ahead = 91 * 86_400;
    assert!(o.attestation_json().is_some(), "still stored");
    assert!(o.plays_as_guest());
    assert_eq!(o.nearby_proof(), (None, Vec::new()));
    o.clock_ahead = 0;
    assert!(!o.plays_as_guest(), "back inside the window it is fine again");
}

/// A guest at the Accept prompt is the name it typed, plainly "not signed
/// in": no key, no tick, and never one of my contacts.
#[test]
fn the_accept_prompt_names_a_guest_by_its_typed_name_and_says_it_is_not_signed_in() {
    use crate::online::session::{JoinPrompt, OnlineMatch};
    let lobby = LobbyScreen::with(OnlineMatch::demo_host("Host", 0, &[], 0));
    let who = lobby.prompt_identity(&JoinPrompt { peer: 7, who: Who::Guest, hello_name: "Mum".into() });
    assert_eq!((who.name.as_str(), who.aside.as_deref(), who.contact.is_none(), who.tick()), ("Mum", Some("not signed in"), true, false));
    assert_ne!(who.colour, crate::ui::theme::DANGER);
    // Nothing usable typed: the default name, never blank.
    assert!(!lobby.prompt_identity(&JoinPrompt { peer: 7, who: Who::Guest, hello_name: " \u{200b}".into() }).name.trim().is_empty());
}

#[test]
fn the_accept_prompt_names_an_unverified_joiner_by_its_key_and_says_so() {
    use crate::online::persona::short_npub;
    use crate::online::session::{JoinPrompt, OnlineMatch};
    let lobby = LobbyScreen::with(OnlineMatch::demo_host("Host", 0, &[], 0));
    let pk = nostr::Keys::generate().public_key();
    // A typed name is only ever an aside beside the key and "unverified".
    let pr = JoinPrompt { peer: 7, who: Who::Unverified { npub: short_npub(&pk) }, hello_name: "Mum".into() };
    let who = lobby.prompt_identity(&pr);
    assert!(!who.tick(), "no verified mark");
    assert!(who.name.starts_with(&short_npub(&pk)) && who.name.contains("unverified"), "{who:?}");
}

/// What the host's welcome called the room, as the knocking joiner holds it
/// before the host has accepted anything.
fn welcome_room_name(e: &mut Engine) -> String {
    welcome(e).expect("the host's welcome").name
}

/// Before Accept, anyone in range gets the host's signed welcome. It names
/// the room by its radio id, never the host's own name.
#[test]
fn the_bluetooth_welcome_before_accept_does_not_name_the_host() {
    let net = FakeNetwork::new();
    let air = FakeAir::new();
    let mut host = engine("bt-host-a1", &net, "Alexandrina", Arc::new(FakeBle::new(air.clone())));
    let mut j1 = engine("bt-j-a1", &net, "Sam", Arc::new(FakeBle::new(air.clone())));
    assert_eq!(host.online.display_name().as_deref(), Some("Alexandrina"));
    assert!(host.with_screen::<HomeScreen>(|s, ctx| s.act(HomeAction::Host, ctx)));
    run(&mut [&mut host], T, "advertising", |es| lobby(es[0], |l| matches!(l.bt_status(), BtStatus::On { .. })).unwrap());
    let BtStatus::On { room } = lobby(&mut host, |l| l.bt_status()).unwrap() else { unreachable!() };
    let name = knock(&mut host, &mut j1, &room);
    assert!(!name.contains("Alexandrina"), "the welcome leaked the host's name: {name:?}");
    assert_eq!(name, format!("Bluetooth game · room {room}"));
}

/// The welcome is signed with the door's one-time key, never the game key.
/// The joiner learns the game key, and sees a verified host, only once the
/// host accepts it and binds that key to the door.
#[test]
fn the_bluetooth_door_key_is_not_the_game_key_and_the_host_is_verified_only_after_accept() {
    let net = FakeNetwork::new();
    let air = FakeAir::new();
    let mut host = engine("bt-host-d1", &net, "Alex", Arc::new(FakeBle::new(air.clone())));
    let mut j1 = engine("bt-j-d1", &net, "Sam", Arc::new(FakeBle::new(air.clone())));
    assert!(host.with_screen::<HomeScreen>(|s, ctx| s.act(HomeAction::Host, ctx)));
    run(&mut [&mut host], T, "advertising", |es| lobby(es[0], |l| matches!(l.bt_status(), BtStatus::On { .. })).unwrap());
    let BtStatus::On { room } = lobby(&mut host, |l| l.bt_status()).unwrap() else { unreachable!() };
    knock(&mut host, &mut j1, &room);
    let game_key = host.online.runtime_keys().public_key();
    let door = welcome(&mut j1).expect("the welcome").pubkey;
    assert_ne!(door, game_key.to_hex(), "the welcome was signed with the game key");
    run(&mut [&mut host, &mut j1], T, "the host's prompt", |es| lobby(es[0], |l| !l.join_prompts().is_empty()).unwrap());
    for _ in 0..30 {
        frame(&mut host);
        frame(&mut j1);
    }
    // Waiting at the door: no game key, no verified host.
    assert_eq!(at_the_door(&mut j1), Some((None, 0)), "the joiner knew the host before Accept");
    let p = lobby(&mut host, |l| l.join_prompts()).unwrap().remove(0);
    assert!(host.with_screen::<LobbyScreen>(|s, ctx| s.act(LobbyAction::AcceptPending(p.peer), ctx)));
    run(&mut [&mut host, &mut j1], T, "the joiner in the lobby", |es| es[1].kind() == ScreenKind::Lobby);
    let (key, shown) = lobby(&mut j1, |l| {
        let me = l.session().unwrap().me();
        (me.host_key(), me.host_identity().map(|h| h.pubkey.clone()))
    })
    .unwrap();
    assert_eq!(key, Some(game_key.to_bytes()), "bound to the game key after Accept");
    assert_eq!(shown, Some(game_key.to_hex()), "the host identity is the game key once bound");
    run(&mut [&mut host, &mut j1], T, "the host verified to the joiner", |es| {
        lobby(es[1], |l| !l.session().unwrap().verified_personas().is_empty()).unwrap()
    });
    assert!(!lobby(&mut j1, |l| l.session().unwrap().me().host_problem()).unwrap());
}

/// The Bluetooth door is off until the host turns it on, the choice is
/// remembered on the device, and turning it off closes the door and drops
/// anyone still waiting without touching players already seated.
#[test]
fn the_bluetooth_door_is_off_by_default_and_the_toggle_closes_it_without_dropping_seated_players() {
    let net = FakeNetwork::new();
    let air = FakeAir::new();
    let mut host = engine_with("bt-host-a5", &net, "Ria", Arc::new(FakeBle::new(air.clone())), Profile { onboarded: true, ..Profile::default() });
    let mut j1 = engine("bt-j1-a5", &net, "Jax", Arc::new(FakeBle::new(air.clone())));
    let mut j2 = engine("bt-j2-a5", &net, "Kim", Arc::new(FakeBle::new(air.clone())));
    let mut j3 = engine("bt-j3-a5", &net, "Zed", Arc::new(FakeBle::new(air.clone())));
    assert!(!host.profile.bluetooth_host, "off until chosen");

    // Hosting: no advertising, even with the radio ready.
    assert!(host.with_screen::<HomeScreen>(|s, ctx| s.act(HomeAction::Host, ctx)));
    assert!(j3.with_screen::<HomeScreen>(|_, _| Transition::To(Box::new(NearbyScreen::new()))));
    for _ in 0..90 {
        frame(&mut host);
        frame(&mut j3);
        std::thread::sleep(Duration::from_millis(4));
    }
    assert_eq!(lobby(&mut host, |l| l.bt_status()), Some(BtStatus::Off));
    assert!(nearby_ble(&mut j3).is_empty(), "nothing is advertised");

    // The host turns it on: the door opens, the choice is kept.
    assert!(host.with_screen::<LobbyScreen>(|s, ctx| s.act(LobbyAction::BluetoothOn, ctx)));
    assert!(host.profile.bluetooth_host);
    assert!(Profile::load(&host.data_dir).bluetooth_host, "remembered on the device");
    run(&mut [&mut host, &mut j3], T, "advertising", |es| lobby(es[0], |l| matches!(l.bt_status(), BtStatus::On { .. })).unwrap() && !nearby_ble(es[1]).is_empty());
    let BtStatus::On { room } = lobby(&mut host, |l| l.bt_status()).unwrap() else { unreachable!() };

    // One knocker is accepted and seated; another is left waiting.
    knock(&mut host, &mut j1, &room);
    run(&mut [&mut host, &mut j1], T, "the first prompt", |es| lobby(es[0], |l| !l.join_prompts().is_empty()).unwrap());
    let first = lobby(&mut host, |l| l.join_prompts()[0].peer).unwrap();
    assert!(host.with_screen::<LobbyScreen>(|s, ctx| s.act(LobbyAction::AcceptPending(first), ctx)));
    run(&mut [&mut host, &mut j1], T, "Jax seated", |es| es[1].kind() == ScreenKind::Lobby);
    knock(&mut host, &mut j2, &room);
    run(&mut [&mut host, &mut j1, &mut j2], T, "the second prompt", |es| lobby(es[0], |l| l.join_prompts().len() == 1).unwrap());

    // Off: advertising stops, the waiting knocker is dropped.
    assert!(host.with_screen::<LobbyScreen>(|s, ctx| s.act(LobbyAction::BluetoothOff, ctx)));
    assert!(!host.profile.bluetooth_host);
    assert!(!Profile::load(&host.data_dir).bluetooth_host, "the off choice is remembered too");
    assert_eq!(lobby(&mut host, |l| l.bt_status()), Some(BtStatus::Off));
    assert!(lobby(&mut host, |l| l.join_prompts().is_empty()).unwrap(), "waiting knockers are dropped");
    run(&mut [&mut host, &mut j1, &mut j2, &mut j3], T, "the waiting knocker dropped and nothing advertised", |es| {
        matches!(join_stage(es[2]), Some(JoinStage::Failed { .. })) && nearby_ble(es[3]).is_empty()
    });
    let Some(JoinStage::Failed { reason }) = join_stage(&mut j2) else { unreachable!() };
    assert_eq!(reason, "The host didn't let you in.");

    // The seated Bluetooth player is still playing: it can still ready up.
    assert_eq!(j1.kind(), ScreenKind::Lobby);
    assert!(j1.with_screen::<LobbyScreen>(|s, ctx| s.act(LobbyAction::Ready, ctx)));
    run(&mut [&mut host, &mut j1], T, "Jax's ready reaching the host", |es| {
        lobby(es[0], |l| l.session().unwrap().lobby().unwrap().players.iter().any(|p| p.link == LinkKind::Bluetooth && p.ready)).unwrap()
    });
    assert_eq!(lobby(&mut host, |l| l.session().unwrap().lobby().unwrap().players.len()), Some(2));

    // On again: a new door with its own room id; the seated player is unaffected.
    assert!(host.with_screen::<LobbyScreen>(|s, ctx| s.act(LobbyAction::BluetoothOn, ctx)));
    run(&mut [&mut host, &mut j1, &mut j3], T, "advertising again", |es| lobby(es[0], |l| matches!(l.bt_status(), BtStatus::On { .. })).unwrap() && !nearby_ble(es[2]).is_empty());
    assert_eq!(lobby(&mut host, |l| l.session().unwrap().lobby().unwrap().players.len()), Some(2));
    assert!(j1.with_screen::<LobbyScreen>(|s, ctx| s.act(LobbyAction::Ready, ctx)));
    run(&mut [&mut host, &mut j1], T, "Jax's ready taken back", |es| {
        lobby(es[0], |l| l.session().unwrap().lobby().unwrap().players.iter().all(|p| !p.ready)).unwrap()
    });
}
