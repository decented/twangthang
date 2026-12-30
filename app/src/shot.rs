//! Headless screenshot mode: run the real screens on a virtual clock (no
//! window, silent audio), wait for the requested moment, render once
//! offscreen and write a PNG.

use crate::audio::Audio;
use crate::cli::{Options, ShotScene};
use crate::engine::{Engine, FrameOut};
use crate::game::pilot::PilotMode;
use crate::game::PracticeKind;
use crate::haptics::NoHaptics;
use crate::platform::data_dir::Profile;
use crate::render::capture::{write_png, Offscreen, SHOT_FORMAT};
use crate::render::{Gpu, Renderer};
use crate::ui::painter::EguiPainter;
use crate::ui::screens::game::{GameScreen, SceneStats};
use crate::ui::screens::home::HomeScreen;
use crate::ui::screens::practice_setup::PracticeSetupScreen;
use crate::ui::screens::results::ResultsScreen;
use crate::ui::screens::splash::SplashScreen;
use crate::ui::screens::{Screen, ScreenKind, Transition};
use crate::game::pilot::Pilot;
use crate::online::session::OnlineMatch;
use crate::online::Online;
use crate::platform::os::RecordingPlatform;
use crate::ui::screens::dev_panel::DevPanelScreen;
use crate::ui::screens::join::{JoinAction, JoinScreen};
use crate::ui::screens::friends_list::FriendsListScreen;
use crate::ui::screens::lobby::{LobbyAction, LobbyScreen};
use crate::ui::screens::more_games::{MoreGamesScreen, Return as GamesReturn};
use crate::ui::screens::nearby::NearbyScreen;
use crate::ui::screens::notice::NoticeScreen;
use crate::ui::screens::calibrate::CalibrateScreen;
use crate::ui::screens::settings::SettingsScreen;
use crate::ui::screens::signin::{After, SignInAction, SignInScreen, Stage, Status};
use crate::game::academy::AcademyProgress;
use crate::game::academy_pilot::Skill;
use crate::game::academy_run::Phase;
use crate::ui::screens::academy::AcademyScreen;
use crate::game::solo::SoloProgress;
use crate::ui::screens::challenge::ChallengeScreen;
use crate::ui::screens::climb::{ClimbMapScreen, ClimbResultScreen};
use crate::ui::screens::endless::EndlessResultScreen;
use crate::ui::screens::friends::FriendsScreen;
use crate::ui::screens::solo::SoloScreen;
use crate::ui::screens::solo_game::{ClimbRun, EndlessRun, SoloGameScreen};
use crate::ui::screens::arcade::ArcadeScreen;
use crate::ui::screens::arcade_run::ArcadeRunScreen;
use crate::ui::screens::training::{DrillScreen, TrainingScreen};
use crate::platform::ble::{BleAdvert, BleSeen, BleState};
use crate::platform::ble_fake::{FakeAir, FakeBle};
use std::path::{Path, PathBuf};
use std::time::Instant;
use twang_core::{ArcadeKind, Difficulty, DrillKind, Tunables, Vec2};

const DT: f32 = 1.0 / 60.0;
/// Give up waiting for a staged moment after this much virtual time.
const CAP_SECS: f32 = 900.0;

/// Test personas for the online screenshots (never real people).
const HOST: &str = "Alex";

/// Some progress for the solo screens: eight Climb levels won, an Endless best,
/// and a medal or two.
fn demo_progress() -> SoloProgress {
    let mut p = SoloProgress::default();
    for (n, conceded) in [(1, 0), (2, 0), (3, 1), (4, 0), (5, 2), (6, 1), (7, 0), (8, 1)] {
        p.record_climb(n, true, conceded, 41_000 + n as u32 * 3_700);
    }
    p.record_endless(14, 12);
    p.record_drill(DrillKind::Catch, 18);
    p.record_drill(DrillKind::Fire, 14);
    p.record_drill(DrillKind::Snap, 172);
    // Arcade bests: a few games played, the Squeeze best low enough for the result card to beat.
    for (k, best) in [(ArcadeKind::Squeeze, 9), (ArcadeKind::PileUp, 23), (ArcadeKind::Juggler, 31), (ArcadeKind::Pegs, 147), (ArcadeKind::Bullseye, 88)] {
        p.record_arcade(k, best);
    }
    p
}

/// The Climb level each challenge scene shows.
fn challenge_level(scene: ShotScene) -> usize {
    match scene {
        ShotScene::ChallengeTargets => 43,
        ShotScene::ChallengeRally => 46,
        ShotScene::ChallengePower => 36,
        ShotScene::ChallengeSplit => 38,
        ShotScene::ChallengeSurvive => 33,
        ShotScene::ChallengePrecision => 48,
        ShotScene::ChallengeWallBank => 23,
        ShotScene::ChallengeBumperBank => 28,
        _ => 53,
    }
}

fn is_challenge_scene(scene: ShotScene) -> bool {
    matches!(scene, ShotScene::ChallengeTargets | ShotScene::ChallengeRally | ShotScene::ChallengePower | ShotScene::ChallengeSplit | ShotScene::ChallengeSurvive | ShotScene::ChallengePrecision | ShotScene::ChallengeCurve | ShotScene::ChallengeWallBank | ShotScene::ChallengeBumperBank)
}

fn first_screen(opts: &Options, profile: &Profile, data_dir: &Path) -> Box<dyn Screen> {
    let game = |kind| -> Box<dyn Screen> { Box::new(GameScreen::new(kind, Difficulty::Normal, profile, opts)) };
    match opts.scene {
        ShotScene::Splash => Box::new(SplashScreen::new()),
        ShotScene::Home | ShotScene::HomeUpdate | ShotScene::InviteToast => Box::new(HomeScreen::new()),
        ShotScene::Setup => Box::new(PracticeSetupScreen::new()),
        ShotScene::MoreGames => Box::new(MoreGamesScreen::new(GamesReturn::Home)),
        ShotScene::MoreGamesDemo => Box::new(MoreGamesScreen::demo(GamesReturn::Home)),
        ShotScene::PracticeDuel => game(PracticeKind::Duel),
        ShotScene::Taut | ShotScene::Pinch | ShotScene::HoldCharge | ShotScene::StretchWarn | ShotScene::SnappedHeld => game(PracticeKind::Duel),
        ShotScene::SignIn | ShotScene::SignedIn => Box::new(SignInScreen::welcome(After::Home)),
        ShotScene::Lobby | ShotScene::InviteSheet | ShotScene::LobbyBt => {
            let m = OnlineMatch::demo_host(HOST, 0, &[("Sam", 1), ("Jo", 3)], 1);
            Box::new(LobbyScreen::with(m).with_demo_code("KWTQPM"))
        }
        ShotScene::LobbyNearby => {
            let m = OnlineMatch::demo_host(HOST, 0, &[("Sam", 1), ("Jo", 3)], 0);
            Box::new(LobbyScreen::with(m).with_demo_code("KWTQPM").with_demo_nearby())
        }
        ShotScene::LobbyHandicap => Box::new(LobbyScreen::with(OnlineMatch::demo_handicap_lobby("Bartholomew1")).with_demo_code("KWTQPM")),
        ShotScene::InviteSheetConnect | ShotScene::InviteSheetPairing | ShotScene::InviteSheetCode | ShotScene::InviteSheetFailed => {
            use crate::ui::pairing::PairState;
            let m = OnlineMatch::demo_host(HOST, 0, &[("Sam", 1), ("Jo", 3)], 1);
            let l = LobbyScreen::with(m).with_demo_code("KWTQPM");
            Box::new(match opts.scene {
                ShotScene::InviteSheetPairing => l.with_pairing_demo(PairState::Awaiting),
                ShotScene::InviteSheetCode => l.with_pairing_demo(PairState::Code("482 913".into())),
                ShotScene::InviteSheetFailed => l.with_pairing_demo(PairState::Failed("No answer from My Signet in time.".into())),
                _ => l,
            })
        }
        ShotScene::LobbyPresence => Box::new(LobbyScreen::with(OnlineMatch::demo_a22_lobby(HOST)).with_demo_code("KWTQPM")),
        ShotScene::LobbyProblem => {
            let mut l = LobbyScreen::with(OnlineMatch::demo_host(HOST, 0, &[("Sam", 1), ("Jo", 3)], 0)).with_demo_code("KWTQPM");
            l.problem = true;
            Box::new(l)
        }
        ShotScene::SettingsRelays => Box::new(SettingsScreen::at_relays()),
        ShotScene::JoinKeypad => Box::new(JoinScreen::new()),
        ShotScene::ConfirmHost => Box::new(JoinScreen::demo_confirm(HOST, "q8x2k4fd")),
        ShotScene::Nearby => Box::new(NearbyScreen::with_rooms(demo_rooms())),
        ShotScene::NearbyEmpty => Box::new(NearbyScreen::with_rooms(Vec::new())),
        ShotScene::NearbyBt => Box::new(NearbyScreen::with_rooms(demo_rooms()).with_ble(demo_ble_games(), BleState::Ready)),
        ShotScene::NearbyBtPermission => Box::new(NearbyScreen::with_rooms(demo_rooms()).with_ble(Vec::new(), BleState::NeedsPermission)),
        ShotScene::HomeSignedOut => Box::new(HomeScreen::new()),
        ShotScene::FirstLaunch => Box::new(AcademyScreen::offer()),
        ShotScene::SignInHost => Box::new(SignInScreen::welcome(After::Host)),
        ShotScene::LobbySignedOut => Box::new(LobbyScreen::with(OnlineMatch::demo_signed_out_lobby(HOST, &[("Sam", 1), ("Jo", 3)])).with_demo_nearby()),
        ShotScene::ResultsSignedOut => {
            let mut m = OnlineMatch::demo_signed_out_lobby(HOST, &[("Sam", 1), ("Bartholomew1", 3)]);
            m.set_autopilot(true);
            if m.start().is_ok() {
                // Everyone is a bot: the match plays itself out (ten minutes at the very most).
                for _ in 0..6_000 {
                    m.run_for(100);
                    if m.finished() {
                        break;
                    }
                }
            }
            Box::new(ResultsScreen::new(m.into(), Default::default(), opts.clone()))
        }
        ShotScene::ConfirmBluetooth => Box::new(JoinScreen::demo_confirm_bluetooth(2, "1A2B")),
        ShotScene::Settings | ShotScene::SettingsOldNote | ShotScene::SettingsSignedOut | ShotScene::SettingsUpdate => Box::new(SettingsScreen::new()),
        ShotScene::ColourPicker => Box::new(SettingsScreen::new().with_picker(profile.style)),
        ShotScene::ColourBand => game(PracticeKind::Duel),
        ShotScene::LobbyStyles => {
            use twang_session::Style;
            // A mix: custom two-colour and solid styles beside palette ones (the host moves any that are too close).
            let guests = [
                ("Sam", Style::two([60, 200, 255], [120, 255, 160])),
                ("Jo", Style::palette(2)),
                ("Kim", Style::two([255, 90, 170], [255, 230, 80])),
                ("Lee", Style::solid([200, 130, 255])),
                ("Mo", Style::palette(3)),
                ("Ty", Style::palette(6)),
                ("Bea", Style::palette(7)),
            ];
            Box::new(LobbyScreen::with(OnlineMatch::demo_host_styled(HOST, profile.style, &guests, 0)).with_demo_code("KWTQPM"))
        }
        ShotScene::DevPanel => Box::new(DevPanelScreen::new()),
        ShotScene::AcademyMap => Box::new(AcademyScreen::from_home()),
        // Scripted thumbs stand in for the player's. Catch's split round: the pilot bounces instead of catching,
        // so the player's round lasts and the demo's ball can be caught mid-flight in the top half.
        ShotScene::AcademyBasics => Box::new(AcademyScreen::at_lesson(1).with_pilot(Skill::track(0.38, 0.5))),
        // Return, played right: the shot is the moment the player's roof is half way up.
        ShotScene::AcademyBounce => Box::new(AcademyScreen::at_lesson(2).with_pilot(Skill::track(0.38, 0.5))),
        // Aim: the lit third on both roofs.
        ShotScene::AcademyCatch => Box::new(AcademyScreen::at_lesson(3).with_pilot(Skill::track(0.38, 0.5))),
        // Snaps: watch only, the demo's band snapping.
        ShotScene::AcademySnap => Box::new(AcademyScreen::at_lesson(7)),
        // The watch-first lessons: Split, Wells and bumpers, Lanes.
        ShotScene::AcademySplit => Box::new(AcademyScreen::at_lesson(9)),
        ShotScene::AcademyBattlefield => Box::new(AcademyScreen::at_lesson(8)),
        ShotScene::AcademyOthers => Box::new(AcademyScreen::at_lesson(11)),
        // Chapter 2's card has the most links above the low Next button; the last is the "ready" card.
        ShotScene::AcademyEnd => Box::new(AcademyScreen::at_chapter_end(2)),
        ShotScene::AcademyReady => Box::new(AcademyScreen::at_chapter_end(4)),
        ShotScene::Calibrate => Box::new(CalibrateScreen::new(profile.grip()).with_pilot(Pilot::new(PilotMode::Hold))),
        ShotScene::HostLeft => Box::new(NoticeScreen::host_left()),
        ShotScene::SoloHub => Box::new(SoloScreen::new()),
        ShotScene::Friends => Box::new(FriendsScreen::new()),
        ShotScene::FriendsList => Box::new(FriendsListScreen::new()),
        ShotScene::PlayOnlineIntro => Box::new(crate::ui::screens::play_online::PlayOnlineScreen::new(crate::ui::screens::play_online::Return::Friends)),
        ShotScene::PlayOnlineWaiting => Box::new(crate::ui::screens::play_online::PlayOnlineScreen::demo_waiting("relay.example.com")),
        ShotScene::PlayOnlineChecking => Box::new(crate::ui::screens::play_online::PlayOnlineScreen::demo_checking("relay.example.com")),
        ShotScene::ClimbMap => Box::new(ClimbMapScreen::new()),
        ShotScene::ClimbMapSector | ShotScene::ClimbIntro => Box::new(ClimbMapScreen::new()),
        ShotScene::ClimbCard => Box::new(ClimbMapScreen::new().with_selected(53)),
        ShotScene::ClimbCardMatch => Box::new(ClimbMapScreen::new().with_selected(54)),
        ShotScene::ClimbObstacles => Box::new(SoloGameScreen::climb(52, &profile.name, profile.style, profile.handicap, Tunables::default(), opts)),
        ShotScene::RocksWell | ShotScene::RocksOval | ShotScene::RocksTwin | ShotScene::RocksAll => {
            let n = match opts.scene {
                ShotScene::RocksWell => 34,
                ShotScene::RocksOval => 41,
                ShotScene::RocksTwin => 47,
                _ => 54,
            };
            Box::new(SoloGameScreen::climb(n, &profile.name, profile.style, profile.handicap, Tunables::default(), opts))
        }
        ShotScene::ChallengeTargets | ShotScene::ChallengeRally | ShotScene::ChallengePower | ShotScene::ChallengeSplit | ShotScene::ChallengeSurvive | ShotScene::ChallengePrecision | ShotScene::ChallengeCurve | ShotScene::ChallengeWallBank | ShotScene::ChallengeBumperBank => {
            let level = challenge_level(opts.scene);
            Box::new(ChallengeScreen::new(level, &profile.name, profile.color, opts))
        }
        ShotScene::ClimbBriefing => Box::new(ChallengeScreen::new(28, &profile.name, profile.color, opts).briefed()),
        ShotScene::ClimbBriefingMatch => Box::new(SoloGameScreen::climb(51, &profile.name, profile.style, profile.handicap, Tunables::default(), opts).briefed()),
        ShotScene::ClimbBoss => Box::new(SoloGameScreen::climb(10, &profile.name, profile.style, profile.handicap, Tunables::default(), opts)),
        ShotScene::ClimbResult => Box::new(ClimbResultScreen::new(ClimbRun::of_match(7, true, 0, 63_400), data_dir, opts)),
        // Part-way up the ramp: 7 goals and a minute and a half banked.
        ShotScene::Endless => Box::new(SoloGameScreen::endless(&profile.name, profile.style, profile.handicap, Tunables::default(), opts).with_banked_run(7, 95.0)),
        ShotScene::EndlessResult => Box::new(EndlessResultScreen::new(EndlessRun { score: 17, peak_level: 14, secs: 214.0 }, data_dir)),
        ShotScene::Training => Box::new(TrainingScreen::new()),
        ShotScene::DrillIntro => Box::new(DrillScreen::with_seed(DrillKind::Fire, 7)),
        ShotScene::DrillIntroSplit => Box::new(DrillScreen::with_seed(DrillKind::Split, 7)),
        ShotScene::DrillIntroLanes => Box::new(DrillScreen::with_seed(DrillKind::Lanes, 7)),
        ShotScene::DrillIntroHandicap => Box::new(DrillScreen::with_seed(DrillKind::Handicap, 7)),
        ShotScene::DrillCatch => Box::new(DrillScreen::with_seed(DrillKind::Catch, 7).started().autoplay()),
        ShotScene::DrillFire => Box::new(DrillScreen::with_seed(DrillKind::Fire, 7).started().autoplay()),
        ShotScene::DrillSnap => Box::new(DrillScreen::with_seed(DrillKind::Snap, 7).started().autoplay()),
        // The demo bot cannot pinch: a pinching pilot stands in for the player.
        ShotScene::DrillSplit => Box::new(DrillScreen::with_seed(DrillKind::Split, 7).started().with_pilot(Pilot::new(PilotMode::Pinch))),
        ShotScene::DrillLanes => Box::new(DrillScreen::with_seed(DrillKind::Lanes, 7).started().autoplay()),
        ShotScene::DrillHandicap => Box::new(DrillScreen::with_seed(DrillKind::Handicap, 7).started().autoplay()),
        ShotScene::DrillHandicapResult => Box::new(DrillScreen::with_seed(DrillKind::Handicap, 7).started().autoplay()),
        ShotScene::DrillResult => Box::new(DrillScreen::with_seed(DrillKind::Snap, 7).started().autoplay()),
        ShotScene::ArcadeList => Box::new(ArcadeScreen::new()),
        ShotScene::ArcadeRun(k) => Box::new(ArcadeRunScreen::with_seed(k, opts.seed.unwrap_or(7)).started().autoplay()),
        ShotScene::ArcadeResult => Box::new(ArcadeRunScreen::with_seed(ArcadeKind::Squeeze, 7).started().autoplay()),
        ShotScene::GhostStyles => {
            // Two bots with two-colour looks (a tab each), and me, out, dropping a two-colour bumper.
            let two = [(1, twang_session::Style::two([34, 211, 238], [244, 114, 182])), (3, twang_session::Style::two([251, 191, 36], [167, 139, 250]))];
            let g = GameScreen::new(PracticeKind::Party, Difficulty::Normal, profile, opts).with_demo_look(&two, true);
            Box::new(g)
        }
        _ => game(PracticeKind::Party),
    }
}

fn demo_rooms() -> Vec<decented_net::LanRoom> {
    let addr = |p: u16| std::net::SocketAddr::new(std::net::Ipv4Addr::new(192, 168, 1, 40).into(), p);
    vec![
        decented_net::LanRoom { name: "Alex".into(), code: "KWTQPM".into(), player_count: 3, max_players: 8, addr: addr(40111), token: "00".repeat(32) },
        decented_net::LanRoom { name: "Jo".into(), code: "MHRZST".into(), player_count: 1, max_players: 8, addr: addr(40222), token: "00".repeat(32) },
        decented_net::LanRoom { name: "Sam".into(), code: "XHKNZE".into(), player_count: 8, max_players: 8, addr: addr(40333), token: "00".repeat(32) },
    ]
}

fn demo_ble_games() -> Vec<BleSeen> {
    let seen = |id: &str, room: [u8; 4], colour: u8, rssi: i32| BleSeen { device_id: id.into(), advert: BleAdvert::new(room, colour), rssi, last_seen: Instant::now() };
    vec![seen("demo-1", [0x1A, 0x2B, 0x3C, 0x4D], 2, -52), seen("demo-2", [0x5E, 0x6F, 0x70, 0x81], 4, -71)]
}

fn persona_info(seed: &str) -> decented_signet::PersonaInfo {
    #[cfg(debug_assertions)]
    let pk = crate::online::fake_signer::persona_keys(seed).public_key();
    #[cfg(not(debug_assertions))]
    let pk = { let _ = seed; nostr::Keys::generate().public_key() };
    decented_signet::PersonaInfo { persona: pk, runtime: pk, valid_from: 0, valid_until: u64::MAX }
}

fn demo_contacts() -> Vec<decented_signet::Contact> {
    let c = |id: char, name: &str, tier| decented_signet::Contact {
        id: id.to_string().repeat(32),
        display_name: name.into(),
        identities: vec![persona_info(name).persona],
        tier: Some(tier),
        blocked: false,
    };
    use decented_signet::Tier;
    vec![c('a', "Riley", Tier::Kin), c('b', "Jordan", Tier::Kin), c('c', "Casey", Tier::Kith), c('d', "Taylor", Tier::Kith), c('e', "Quinn", Tier::Ken)]
}

/// A persona's keys for a demo seed (the same ones `demo_contacts` uses).
fn demo_persona_keys(seed: &str) -> nostr::Keys {
    #[cfg(debug_assertions)]
    {
        crate::online::fake_signer::persona_keys(seed)
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = seed;
        nostr::Keys::generate()
    }
}

/// The marker file a phone has once an upgrade found notes an earlier version
/// published for `persona`: one event id to take back.
fn write_old_note(data_dir: &Path, persona: &str) -> Result<(), String> {
    let dir = data_dir.join("signet");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let key = demo_persona_keys(persona).public_key().to_hex();
    let body = format!(r#"{{"v":1,"notes":{{"{key}":["{}"]}}}}"#, "ab".repeat(32));
    std::fs::write(dir.join("old-public-notes.json"), body).map_err(|e| e.to_string())
}

/// Fill the signed-in persona's played-with book with a few genuine entries
/// (verified attestations), newest first: Riley and Quinn are also My Signet
/// contacts; Pat is not, and has no name stored.
fn demo_book(engine: &mut Engine) {
    let Some(book) = engine.online.played_with() else { return };
    let now = crate::online::persona::unix_now();
    for (i, name) in ["Riley", "Quinn", "Pat", "Avery"].into_iter().enumerate() {
        let persona = demo_persona_keys(name);
        let runtime = nostr::Keys::generate();
        let unsigned = decented_signet::attestation::unsigned_attestation(crate::online::persona::APP_ID, &persona.public_key(), &runtime.public_key(), now);
        let Ok(ev) = unsigned.sign_with_keys(&persona) else { continue };
        let Ok(json) = serde_json::to_string(&ev) else { continue };
        let shown = if name == "Pat" { "" } else { name };
        let at = now.saturating_sub(i as u64 * 3600);
        let _ = book.record(&json, &runtime.public_key(), shown, &["wss://relay.demo.example".to_string()], at);
    }
}

/// Set up services and the first screen's state for a scene.
fn stage(engine: &mut Engine) {
    let scene = engine.opts.scene;
    let needs_persona = matches!(
        scene,
        ShotScene::Settings | ShotScene::ColourPicker | ShotScene::LobbyStyles | ShotScene::SettingsOldNote | ShotScene::SettingsUpdate | ShotScene::FriendsList | ShotScene::HomeUpdate | ShotScene::InviteToast | ShotScene::Lobby | ShotScene::LobbyBt | ShotScene::LobbyHandicap | ShotScene::LobbyNearby | ShotScene::InviteSheet | ShotScene::InviteSheetConnect | ShotScene::InviteSheetPairing | ShotScene::InviteSheetCode | ShotScene::InviteSheetFailed | ShotScene::DevPanel | ShotScene::Home | ShotScene::LobbyPresence | ShotScene::LobbyProblem | ShotScene::PlayOnlineIntro
    );
    if needs_persona && !engine.online.sign_in_blocking(std::time::Duration::from_secs(10)) {
        log::warn!("screenshot: fake sign-in did not finish");
    }
    match scene {
        ShotScene::SignIn => {
            engine.online.fake_delay = 1.0e9;
            engine.with_screen::<SignInScreen>(|s, ctx| s.act(SignInAction::Begin, ctx));
        }
        ShotScene::SignedIn => {
            engine.online.fake_delay = 0.2;
            engine.with_screen::<SignInScreen>(|s, ctx| s.act(SignInAction::Begin, ctx));
        }
        ShotScene::LobbyPresence => {
            // Auntie Jo is a contact who typed "jojo" (label and tick); my "Sam" is a
            // different key, so the seat that typed "Sam" is a lure (plain, no tick, the key
            // line); Riley is no contact (plain, key line); Mo (unproven) and Kim (checking)
            // are contacts but not Present, so no tick.
            let who = peek::<LobbyScreen, _>(engine, |l| l.session().map(|m| ["jojo", "Mo", "Kim"].map(|n| m.guest_persona(n)))).flatten();
            if let Some([jojo, mo, kim]) = who {
                use decented_signet::Tier;
                let c = |id: char, name: &str, persona, tier| decented_signet::Contact { id: id.to_string().repeat(32), display_name: name.into(), identities: vec![persona], tier: Some(tier), blocked: false };
                let other_sam = persona_info("Some other Sam").persona;
                engine.online.demo_contacts = Some(vec![c('j', "Auntie Jo", jojo, Tier::Kin), c('s', "Sam", other_sam, Tier::Kin), c('o', "Mo", mo, Tier::Kith), c('k', "Kim", kim, Tier::Kith)]);
            }
        }
        ShotScene::InviteSheetConnect | ShotScene::InviteSheetPairing | ShotScene::InviteSheetCode | ShotScene::InviteSheetFailed => {
            // Signed in, nobody connected yet: the sheet offers Connect.
            engine.with_screen::<LobbyScreen>(|s, ctx| s.act(LobbyAction::OpenInvites, ctx));
        }
        ShotScene::InviteSheet => {
            demo_book(engine);
            engine.online.demo_contacts = Some(demo_contacts());
            engine.with_screen::<LobbyScreen>(|s, ctx| s.act(LobbyAction::OpenInvites, ctx));
        }
        ShotScene::FriendsList => {
            demo_book(engine);
            engine.online.demo_contacts = Some(demo_contacts());
        }
        ShotScene::JoinKeypad => {
            engine.with_screen::<JoinScreen>(|s, ctx| {
                for c in "KWT".chars() {
                    let _ = s.act(JoinAction::Key(c), ctx);
                }
                Transition::None
            });
        }
        ShotScene::DevPanel => {
            if let Some(t) = crate::ui::screens::dev_panel::set_tunable(&engine.online.dev.tunables, "slack_width", 0.32) {
                engine.online.dev.tunables = t;
            }
        }
        ShotScene::InviteToast => {
            demo_book(engine);
            if let Some(e) = engine.online.played_with().and_then(|b| b.list().into_iter().next()) {
                let (Some(persona), Some(runtime)) = (e.persona_key(), e.runtime_key()) else { return };
                engine.online.push_invite(decented_signet::Invite {
                    payload: decented_signet::InvitePayload {
                        host_name: e.name.clone(),
                        code: "MHRZST".into(),
                        expires_at: crate::online::persona::unix_now() + 3600,
                    },
                    persona,
                    runtime,
                    name: e.name.clone(),
                    contact: Some(demo_contacts().remove(0)),
                    id: "demo-invite".into(),
                    new_runtime: None,
                    attestation: e.attestation.clone(),
                });
            }
        }
        _ => {}
    }
}

/// Scene-specific readiness beyond the time floor.
fn staged(engine: &mut Engine, scene: ShotScene) -> bool {
    match scene {
        // The OUT column needs marks on show; set them, and hold the shot one frame so it is drawn with them.
        ShotScene::Results => peek::<ResultsScreen, _>(engine, |s| s.demo_out_by()).unwrap_or(false),
        ShotScene::SignIn => peek::<SignInScreen, _>(engine, |s| matches!(s.stage(), Stage::Waiting { status: Status::Approve })).unwrap_or(false),
        ShotScene::SignedIn => peek::<SignInScreen, _>(engine, |s| matches!(s.stage(), Stage::Done { .. })).unwrap_or(false),
        // Catch, in the split: the demo's ball is in the top half and the player's round is on.
        ShotScene::AcademyBasics => peek::<AcademyScreen, _>(engine, |s| {
            s.lesson_id() == Some(1) && s.run().is_some_and(|r| r.phase() == Phase::Split && r.demo_sim().is_some_and(|d| d.balls().iter().any(|b| b.pos.y > 0.45 && b.pos.y < 0.8)) && !r.waiting_for_thumbs())
        })
        .unwrap_or(false),
        // Return, the roof half way up and the demo fading.
        ShotScene::AcademyBounce => peek::<AcademyScreen, _>(engine, |s| s.lesson_id() == Some(2) && s.run().is_some_and(|r| r.phase() == Phase::Rising && (0.4..0.6).contains(&r.rise()))).unwrap_or(false),
        // Aim, the demo's ball in the top half under its lit third.
        ShotScene::AcademyCatch => peek::<AcademyScreen, _>(engine, |s| {
            s.lesson_id() == Some(3) && s.run().is_some_and(|r| r.phase() == Phase::Split && !r.waiting_for_thumbs() && r.demo_sim().is_some_and(|d| d.balls().iter().any(|b| b.pos.y > 0.5 && b.pos.y < 0.8)))
        })
        .unwrap_or(false),
        // The demo's band has just snapped, its label up.
        ShotScene::AcademySnap => peek::<AcademyScreen, _>(engine, |s| s.lesson_id() == Some(7) && s.demo_snapped_within(0.3)).unwrap_or(false),
        // The full-screen look a little way into its loop.
        ShotScene::AcademySplit => peek::<AcademyScreen, _>(engine, |s| s.lesson_id() == Some(9) && s.run().is_some_and(|r| r.phase() == Phase::WatchFirst && r.demo_progress() > 0.55)).unwrap_or(false),
        ShotScene::AcademyBattlefield => peek::<AcademyScreen, _>(engine, |s| s.lesson_id() == Some(8) && s.run().is_some_and(|r| r.phase() == Phase::WatchFirst && r.demo_progress() > 0.5)).unwrap_or(false),
        ShotScene::AcademyOthers => peek::<AcademyScreen, _>(engine, |s| s.lesson_id() == Some(11) && s.run().is_some_and(|r| r.phase() == Phase::WatchFirst && r.demo_progress() > 0.5)).unwrap_or(false),
        ShotScene::ClimbResult => peek::<ClimbResultScreen, _>(engine, |s| s.revealed() == 3).unwrap_or(false),
        // A challenge a little way in: the countdown is over, a ball is in play and something has counted.
        sc if is_challenge_scene(sc) => peek::<ChallengeScreen, _>(engine, |s| !s.counting_down() && s.run().elapsed >= challenge_after(sc) && s.run().run().sim().balls().iter().any(|b| b.pos.y > 0.7 && b.pos.y < 1.5)).unwrap_or(false),
        // Mid-run, a little way in (Fire's targets start moving at 0:20).
        ShotScene::DrillCatch | ShotScene::DrillFire | ShotScene::DrillSnap | ShotScene::DrillSplit | ShotScene::DrillLanes | ShotScene::DrillHandicap => {
            let at = if scene == ShotScene::DrillFire { 26.0 } else { 15.0 };
            peek::<DrillScreen, _>(engine, |s| s.phase == crate::ui::screens::training::Phase::Run && s.drill().elapsed() >= at).unwrap_or(false)
        }
        // A little way in: enough returns that the game's own fixtures are up (Pile-up wants its portal), with a +N float on screen.
        ShotScene::ArcadeRun(k) => peek::<ArcadeRunScreen, _>(engine, |s| {
            let ex = s.game().sim().extras();
            if k == ArcadeKind::Juggler {
                return s.game().sim().balls().len() > 1 && s.game().sim().balls().iter().all(|b| b.pos.y>0.72);
            }
            if k == ArcadeKind::Pegs && s.game().elapsed() < 1.5 {
                return !s.game().approaching().is_empty();
            }
            if matches!(k, ArcadeKind::Bullseye | ArcadeKind::PileUp) && !s.game().warnings().is_empty() {
                return true;
            }
            let enough = match k {
                ArcadeKind::PileUp => !ex.portals.is_empty() && s.game().returns() >= 7,
                ArcadeKind::Orbit => s.game().masses().iter().any(|m| *m > 0.45),
                ArcadeKind::Pegs => s.game().score() >= 3,
                ArcadeKind::Bullseye => s.game().score() >= 6,
                ArcadeKind::Squeeze => s.game().returns() >= 22,
                ArcadeKind::Fog => s.game().returns() >= 16,
                _ => s.game().returns() >= 12,
            };
            s.phase == crate::ui::screens::arcade_run::Phase::Run && enough && s.float_showing() && s.ball_in_fog_fade()
        })
        .unwrap_or(false),
        // The bot beats the best on the card, then lets go; the card has counted up.
        ShotScene::ArcadeResult => peek::<ArcadeRunScreen, _>(engine, |s| {
            if s.phase == crate::ui::screens::arcade_run::Phase::Run && s.game().score() >= 14 {
                s.release_bot();
            }
            s.phase == crate::ui::screens::arcade_run::Phase::Result && s.result_age() >= 1.9
        })
        .unwrap_or(false),
        ShotScene::DrillResult | ShotScene::DrillHandicapResult => peek::<DrillScreen, _>(engine, |s| s.phase == crate::ui::screens::training::Phase::Result && s.result_age() >= 1.9).unwrap_or(false),
        _ => true,
    }
}

/// Seconds into a challenge that the picture is taken (so the counter has moved).
fn challenge_after(scene: ShotScene) -> f32 {
    match scene {
        ShotScene::ChallengeRally => 14.0,
        ShotScene::ChallengeSurvive => 8.0,
        ShotScene::ChallengeCurve => 12.0,
        _ => 6.0,
    }
}

fn peek<S: 'static, R>(engine: &mut Engine, f: impl FnOnce(&mut S) -> R) -> Option<R> {
    engine.router.screen().as_any_mut().downcast_mut::<S>().map(f)
}

/// Scenes that wait on real-time work (relays, sign-in) sleep a little per frame.
fn real_time(scene: ShotScene) -> bool {
    matches!(scene, ShotScene::SignIn | ShotScene::SignedIn)
}

/// Is this the moment to take the picture?
fn ready(scene: ShotScene, kind: ScreenKind, stats: Option<SceneStats>, elapsed: f32, after: f32, in_results: f32, results_after: f32) -> bool {
    if elapsed < after {
        return false;
    }
    let s = stats.unwrap_or_default();
    match scene {
        ShotScene::Splash | ShotScene::Home | ShotScene::Setup => true,
        ShotScene::PracticeDuel | ShotScene::PracticeParty => kind == ScreenKind::Game && (s.max_ball_speed > 0.8 || elapsed > after + 8.0),
        // The first wells come at 12 s (0.75 s fade): the full picture once they are in,
        // the other halfway through the fade-in.
        ShotScene::Wells => kind == ScreenKind::Game && s.wells_fade >= 1.0 && s.max_ball_speed > 0.5,
        ShotScene::WellsFade => kind == ScreenKind::Game && s.wells_fade > 0.4 && s.wells_fade < 0.6,
        // The first hole opens at 40 s; the picture wants it fully open with a ball going
        // upfield and none falling (so it is drawn at full brightness).
        ShotScene::Hole => kind == ScreenKind::Game && s.hole_bright,
        // A copy out of the hole is on its way to this field.
        ShotScene::HoleArrival => kind == ScreenKind::Game && s.hole_arrival,
        ShotScene::Results => kind == ScreenKind::Results && in_results >= results_after,
        ShotScene::ClimbBoss | ShotScene::ClimbObstacles | ShotScene::RocksWell | ShotScene::RocksOval | ShotScene::RocksTwin | ShotScene::RocksAll => kind == ScreenKind::Game && (s.max_ball_speed > 0.5 || elapsed > after + 30.0),
        ShotScene::Endless => kind == ScreenKind::Game && s.max_ball_speed > 0.5,
        ShotScene::Hold => s.held_for >= 0.3,
        // 1.2 s of the 1.5 s hold charge: 0.8.
        ShotScene::HoldCharge => s.held_for >= 1.2,
        // 95% of max_width: the stretch level is (0.95 - 0.85) / 0.15 = 0.67.
        ShotScene::StretchWarn => s.near_snap >= 0.6,
        // The "Held too long" label, a few frames after the snap so the shatter is in the air.
        ShotScene::SnappedHeld => crate::game::scene::current_notice().is_some_and(|n| n.text == "Held too long" && n.age >= 0.1),
        ShotScene::Taut => s.taut_ball_close,
        ShotScene::ColourBand => kind == ScreenKind::Game && s.my_ball_flying,
        ShotScene::NearSnap => s.near_snap >= 0.3,
        ShotScene::GoalFlash => s.goals_conceded >= 1 && s.since_goal >= 0.07,
        ShotScene::Ghost => s.ghost_for >= 1.5,
        ShotScene::GhostStyles => s.ghost_for >= 2.0,
        // Scrolls to the end of the RELAYS card over the first frames.
        ShotScene::SettingsRelays => elapsed >= 0.5,
        // The sheet rises over its first 0.25 s.
        ShotScene::InviteSheet | ShotScene::InviteSheetConnect | ShotScene::InviteSheetPairing | ShotScene::InviteSheetCode | ShotScene::InviteSheetFailed => elapsed >= 0.4,
        _ => true,
    }
}

/// A scene, staged and ready to be advanced to its moment.
pub(crate) struct Prepared {
    pub engine: Engine,
    pub scene: ShotScene,
    after: f32,
    pub screen: Vec2,
    pub ppp: f32,
    data_dir: PathBuf,
}

impl Drop for Prepared {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.data_dir);
    }
}

/// Build the engine for `opts.scene` (its screen, services and demo data) and
/// stage it. No window, no GPU: this is also what the layout tests drive.
pub(crate) fn prepare(mut opts: Options) -> Result<Prepared, String> {
    match opts.scene {
        ShotScene::Hold | ShotScene::HoldCharge | ShotScene::SnappedHeld => opts.pilot = Some(PilotMode::Hold),
        ShotScene::StretchWarn => opts.pilot = Some(PilotMode::Stretch),
        ShotScene::Taut => opts.pilot = Some(PilotMode::Taut),
        ShotScene::NearSnap => opts.pilot = Some(PilotMode::NearSnap),
        ShotScene::Pinch => opts.pilot = Some(PilotMode::Pinch),
        ShotScene::GoalFlash | ShotScene::Ghost | ShotScene::GhostStyles => opts.pilot = Some(PilotMode::Idle),
        ShotScene::Results | ShotScene::ColourBand => opts.autoplay = true,
        ShotScene::ClimbBoss | ShotScene::ClimbObstacles | ShotScene::RocksWell | ShotScene::RocksOval | ShotScene::RocksTwin | ShotScene::RocksAll | ShotScene::Endless => opts.autoplay = true,
        sc if is_challenge_scene(sc) => opts.autoplay = true,
        ShotScene::Wells | ShotScene::WellsFade | ShotScene::Hole | ShotScene::HoleArrival => opts.autoplay = true,
        ShotScene::PracticeDuel | ShotScene::PracticeParty => {}
        _ => {}
    }
    if opts.pilot.is_some() {
        // Scripted thumbs drive the band; the bot autopilot would override them.
        opts.autoplay = false;
    }
    if opts.seed.is_none() {
        // Fixed seeds that reach each staged moment quickly.
        // (Seed 3 has a bot sink into the hole at the first opening, so a copy comes to us.)
        opts.seed = Some(match opts.scene {
            ShotScene::Ghost | ShotScene::GhostStyles => 2,
            ShotScene::HoleArrival => 3,
            _ => 0x7A46,
        });
    }
    let mut profile = Profile { name: "You".into(), color: 0, onboarded: true, ..Profile::default() };
    if matches!(opts.scene, ShotScene::Setup | ShotScene::Results) {
        // A non-default handicap, so these screens show it.
        profile.handicap = 12;
    }
    if matches!(opts.scene, ShotScene::ColourPicker | ShotScene::ColourBand | ShotScene::LobbyStyles | ShotScene::GhostStyles) {
        // Orange to violet.
        profile.set_style(twang_session::Style::two([255, 140, 60], [150, 120, 255]));
    }
    if opts.scene == ShotScene::SettingsRelays {
        // Defaults plus a dozen of the player's own, some with long addresses.
        for r in ["relay.example.com", "nostr.wine", "a-very-long-relay-host-name.example.org", "relay.nostr.band:8443/v1/events", "eden.nostr.land", "nostr.mom", "relay.snort.social", "purplepag.es", "offchain.pub", "relay.current.fyi", "nostr-pub.wellorder.net", "relay.noswhere.com"] {
            let _ = crate::platform::data_dir::add_relay(&mut profile.relays, r);
        }
    }
    static SHOTS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = SHOTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let data_dir = std::env::temp_dir().join(format!("twangthang-shot-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data_dir);
    // Solo screens show some progress (the result cards record on top of it).
    if matches!(
        opts.scene,
        ShotScene::SoloHub | ShotScene::ClimbMap | ShotScene::ClimbMapSector | ShotScene::ClimbIntro | ShotScene::ClimbCard | ShotScene::ClimbCardMatch | ShotScene::ClimbBoss | ShotScene::ClimbResult | ShotScene::EndlessResult | ShotScene::Training | ShotScene::DrillIntro | ShotScene::DrillIntroSplit | ShotScene::DrillIntroLanes | ShotScene::DrillIntroHandicap | ShotScene::DrillCatch | ShotScene::DrillFire | ShotScene::DrillSnap | ShotScene::DrillSplit | ShotScene::DrillLanes | ShotScene::DrillHandicap | ShotScene::DrillHandicapResult | ShotScene::DrillResult | ShotScene::ArcadeList | ShotScene::ArcadeRun(_) | ShotScene::ArcadeResult
    ) {
        let mut p = demo_progress();
        if opts.scene == ShotScene::ArcadeList {
            p.arcade.insert("squeeze".into(), 236);
            p.arcade.insert("pileup".into(), 69);
            p.arcade.insert("fog".into(), 23);
        }
        // The later sectors: every level below the one being shown is won, all intros seen.
        let reached = match opts.scene {
            ShotScene::ClimbMapSector => Some(33),
            ShotScene::ClimbCard | ShotScene::ClimbCardMatch => Some(55),
            ShotScene::ClimbIntro => Some(11),
            _ => None,
        };
        if let Some(r) = reached {
            for n in 1..r {
                if p.level_record(n).stars == 0 {
                    p.record_climb(n, true, (n % 3) as u32, 40_000 + n as u32 * 1_900);
                }
            }
            for s in crate::game::solo::Sector::ALL {
                if !(opts.scene == ShotScene::ClimbIntro && s == crate::game::solo::Sector::Nebula) {
                    p.mark_intro_seen(s);
                }
            }
        } else {
            // The demo player has seen the Orbit card.
            p.mark_intro_seen(crate::game::solo::Sector::Orbit);
        }
        if matches!(opts.scene, ShotScene::ClimbResult) {
            // Level 7 is the one being won again, flawlessly.
            p.climb[6] = Default::default();
        }
        p.save(&data_dir).map_err(|e| e.to_string())?;
    }
    // The Academy map shows some progress: Chapter 1 done, Chapter 2 half way.
    if opts.scene == ShotScene::AcademyMap {
        let mut a = AcademyProgress::default();
        for id in 1..=5 {
            a.complete(id);
        }
        a.save(&data_dir);
    }
    let first = first_screen(&opts, &profile, &data_dir);
    #[cfg(debug_assertions)]
    let persona = Some(HOST);
    #[cfg(not(debug_assertions))]
    let persona: Option<&str> = None;
    // A phone that still holds an old public note (an earlier version published
    // one): a v0.3 attestation on disk, which the migration turns into a note to
    // take back. Written before the signet opens, as the old version left it.
    if opts.scene == ShotScene::SettingsOldNote {
        write_old_note(&data_dir, HOST)?;
    }
    let mut online = Online::with_fake_network(&data_dir, decented_signet::relay::FakeNetwork::new(), persona, Box::new(RecordingPlatform::default()));
    online.fake_delay = 0.0;
    if matches!(opts.scene, ShotScene::HomeUpdate | ShotScene::SettingsUpdate) {
        // demo_offer refuses a file-backed Updater (a throwaway-signed event must never reach update.json).
        online.updates = crate::release::updater(None);
        // The kit's staging methods exist on desktop builds only (its `testing` feature).
        #[cfg(not(target_os = "android"))]
        online.updates.demo_offer("0.2.0", "Faster bands, a calmer lobby, and Bluetooth fixes.");
    }
    let scene = opts.scene;
    // The Academy's lessons move on by themselves: their scenes wait for their own moment, not the default 6 s.
    let academy = matches!(scene, ShotScene::AcademyBasics | ShotScene::AcademyBounce | ShotScene::AcademyCatch | ShotScene::AcademySnap | ShotScene::AcademySplit | ShotScene::AcademyBattlefield | ShotScene::AcademyOthers);
    let after = if (academy || scene == ShotScene::ArcadeRun(ArcadeKind::Juggler)) && opts.after_secs == Options::default().after_secs { 0.0 } else { opts.after_secs };
    let screen = Vec2::new(opts.size.0, opts.size.1);
    let ppp = opts.ppp;
    let ble_state = match scene {
        ShotScene::LobbyBt | ShotScene::NearbyBt => Some(BleState::Ready),
        ShotScene::NearbyBtPermission => Some(BleState::NeedsPermission),
        _ => None,
    };
    if let Some(state) = ble_state {
        let ble = FakeBle::new(FakeAir::new());
        ble.set_state(state);
        online.ble = std::sync::Arc::new(ble);
    }
    let mut engine = Engine::new(first, Audio::silent(), Box::new(NoHaptics::default()), profile, data_dir.clone(), opts, online);
    stage(&mut engine);
    Ok(Prepared { engine, scene, after, screen, ppp, data_dir })
}

/// Run frames on the virtual clock to the scene's moment. Returns that frame's
/// output, the virtual seconds it took and every texture update on the way.
pub(crate) fn advance(p: &mut Prepared) -> (FrameOut, f32, egui::TexturesDelta) {
    advance_results_at(p, 1.0)
}

/// [`advance`], taking the Results scene `results_after` seconds after the
/// results screen opened (the podium rises over its first 0.7 s).
pub(crate) fn advance_results_at(p: &mut Prepared, results_after: f32) -> (FrameOut, f32, egui::TexturesDelta) {
    let (scene, after, screen, ppp) = (p.scene, p.after, p.screen, p.ppp);
    let engine = &mut p.engine;
    let mut elapsed = 0.0f32;
    let mut in_results = 0.0f32;
    let mut textures = egui::TexturesDelta::default();
    let out = loop {
        let mut out = engine.frame(DT, screen, ppp, egui::RawInput::default());
        textures.append(std::mem::take(&mut out.egui.textures_delta));
        elapsed += DT;
        if engine.kind() == ScreenKind::Results {
            in_results += DT;
        }
        let stats = engine.router.screen().stage_stats();
        if ready(scene, engine.kind(), stats, elapsed, after, in_results, results_after) && staged(engine, scene) {
            break out;
        }
        if real_time(scene) {
            std::thread::sleep(std::time::Duration::from_millis(4));
        }
        if elapsed > after + CAP_SECS {
            log::warn!("staged moment {scene:?} not reached; taking the shot anyway");
            break out;
        }
    };
    (out, elapsed, textures)
}

pub fn run(opts: Options) -> Result<(), String> {
    let path = opts.screenshot.clone().ok_or("no --screenshot path")?;
    let mut p = prepare(opts)?;
    let t0 = Instant::now();
    let (out, elapsed, textures) = advance(&mut p);
    let (screen, ppp, scene) = (p.screen, p.ppp, p.scene);
    let engine = &p.engine;
    log::info!("simulated {elapsed:.1} s in {:.1} s ({} frames)", t0.elapsed().as_secs_f32(), engine.frames);

    let gpu = Gpu::headless()?;
    let (w, h) = ((screen.x * ppp).round() as u32, (screen.y * ppp).round() as u32);
    let target = Offscreen::new(&gpu.device, w, h);
    let mut renderer = Renderer::new(&gpu.device, SHOT_FORMAT);
    let mut painter = EguiPainter::new(&gpu.device, SHOT_FORMAT);
    let mut enc = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("shot") });
    renderer.render(&gpu.device, &gpu.queue, &mut enc, &target.view, (w, h), screen, ppp, &engine.canvas, &out.params);
    let mut full = out.egui;
    full.textures_delta = textures;
    painter.paint(&engine.egui, &gpu.device, &gpu.queue, &mut enc, &target.view, (w, h), ppp, full);
    gpu.queue.submit(std::iter::once(enc.finish()));
    let rgba = target.read_rgba(&gpu)?;
    write_png(&path, w, h, &rgba)?;
    println!("wrote {} ({w}x{h}, scene {:?}, t={elapsed:.2}s, {} shapes)", path.display(), scene, engine.canvas.len());
    Ok(())
}
