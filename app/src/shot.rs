//! Headless screenshot mode: run the real screens on a virtual clock (no
//! window, silent audio), wait for the requested moment, render once
//! offscreen and write a PNG.

use crate::audio::Audio;
use crate::cli::{Options, ShotScene};
use crate::game::rivals::Rival;
use crate::ui::screens::rivals::{Challenge as RivalChallenge, RivalsScreen};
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
        ShotScene::Rivals => Box::new(RivalsScreen::new()),
        ShotScene::RivalScout => Box::new(RivalsScreen::scout(RivalChallenge::single(Rival::Sniper))),
        ShotScene::RivalLeague => Box::new(RivalsScreen::scout(RivalChallenge::league())),
        ShotScene::RivalResult => Box::new(RivalsScreen::demo_result()),
        ShotScene::RivalDuel => {
            let mut m = crate::game::PracticeMatch::rival(Rival::Rusher, &profile.name, profile.style, opts.seed.unwrap_or(7));
            m.set_autopilot(true);
            m.start();
            Box::new(crate::ui::screens::game::GameScreen::rival(m, RivalChallenge::single(Rival::Rusher), opts))
        }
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
        ShotScene::PracticeDuel | ShotScene::PracticeParty | ShotScene::RivalDuel => kind == ScreenKind::Game && (s.max_ball_speed > 0.8 || elapsed > after + 8.0),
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

#[cfg(test)]
#[test]
#[ignore = "isolated software GPU only, writes staged physics PNGs under TMPDIR"]
fn asteroid_break_frames() -> Result<(), String> {
    use crate::game::{rocks, FieldView, GameScene, StyledRoster};
    use crate::platform::{Insets, Viewport};
    use crate::render::{color::Rgba, Canvas, FrameParams};
    use twang_core::{FieldEvent, FieldExtras, FieldLayout, FieldSim, Mode, StaticBumper};

    /// Square tiles, `across` to a row, for looking at a whole sequence at once.
    struct Sheet { tile: u32, across: u32, tiles: Vec<Vec<u8>> }
    impl Sheet {
        fn add(&mut self, frame: &[u8], width: u32, mid: Vec2) {
            let t = self.tile as usize;
            let (x0, y0) = ((mid.x as usize).saturating_sub(t / 2), (mid.y as usize).saturating_sub(t / 2));
            let tile = (0..t).flat_map(|y| {
                let o = ((y0 + y) * width as usize + x0) * 4;
                frame[o..o + t * 4].iter().copied()
            }).collect();
            self.tiles.push(tile);
        }
        /// `zoom` repeats pixels, so what is enlarged is what the phone shows.
        fn write(&self, path: &std::path::Path, zoom: u32) -> Result<(), String> {
            let (t, z) = (self.tile as usize, zoom as usize);
            let (w, h) = (t * z * self.across as usize, t * z * self.tiles.len().div_ceil(self.across as usize));
            let mut out = vec![0u8; w * h * 4];
            for (y, line) in out.chunks_exact_mut(w * 4).enumerate() {
                for (x, px) in line.chunks_exact_mut(4).enumerate() {
                    px[3] = 255;
                    if let Some(tile) = self.tiles.get(y / (t * z) * self.across as usize + x / (t * z)) {
                        let o = ((y / z % t) * t + x / z % t) * 4;
                        px.copy_from_slice(&tile[o..o + 4]);
                    }
                }
            }
            write_png(path, w as u32, h as u32, &out)
        }
    }

    // Real field and renderer, without a HUD, tutorial, or controller. Only
    // initial conditions are staged. All damage and trajectories come from step.
    let root = std::env::temp_dir().join("asteroid-break-frames");
    std::fs::create_dir(&root).map_err(|e| e.to_string())?;
    let gpu = Gpu::headless()?;
    let mut renderer = Renderer::new(&gpu.device, SHOT_FORMAT);
    let mut render = |canvas: &Canvas, screen: Vec2, ppp: f32, time: f32| -> Result<Vec<u8>, String> {
        let (w, h) = ((screen.x * ppp) as u32, (screen.y * ppp) as u32);
        let frame = Offscreen::new(&gpu.device, w, h);
        let params = FrameParams { time, ..FrameParams::default() };
        let mut enc = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("asteroid evidence") });
        renderer.render(&gpu.device, &gpu.queue, &mut enc, &frame.view, (w, h), screen, ppp, canvas, &params);
        gpu.queue.submit(std::iter::once(enc.finish()));
        frame.read_rgba(&gpu)
    };

    // Every shape a rock can have: its five pieces in their places are the rock.
    let side = Vec2::splat(400.0);
    let cell = |seed: usize| Vec2::new((seed % 10) as f32 + 0.5, (seed / 10) as f32 + 0.5) * 40.0;
    let (mut rock, mut pieces) = (Canvas::new(), Canvas::new());
    let (left, right) = (Rgba::hex(rocks::EMBERS[0]), Rgba::hex(rocks::EMBERS[5]));
    for seed in 0..97 {
        let (turn, r) = (seed as f32 * 0.37, 17.0);
        rock.rock(cell(seed), r, turn, seed as f32, 1.0, 4, left, right);
        for n in 0..5 {
            pieces.rock_piece(cell(seed) + rocks::pivot(n, turn) * r, r, turn, seed as f32, 1.0, n, 0.0, left, right);
        }
    }
    let (a, b) = (render(&rock, side, 3.0, 0.0)?, render(&pieces, side, 3.0, 0.0)?);
    // Only where a crack meets the outline do two soft edges fall on one pixel.
    let off = a.chunks_exact(4).zip(b.chunks_exact(4))
        .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 12)).count();
    eprintln!("rock against its pieces: {off} of {} pixels differ", a.len() / 4);
    write_png(&root.join("all-rocks.png"), 1200, 1200, &a)?;
    write_png(&root.join("all-pieces.png"), 1200, 1200, &b)?;
    assert!(off < 97 * 8, "the break shows");

    let roster = StyledRoster::default();
    let h = 1.0 / 120.0;
    let source = Vec2::new(0.5, 1.2);
    let field = |bumpers: Vec<StaticBumper>| {
        let mut sim = FieldSim::new(FieldLayout::new(Mode::Duel, vec![]), Tunables::default(), 0);
        sim.enable_local_asteroids(0);
        sim.set_extras(FieldExtras { no_schedule: true, bumpers, ..Default::default() });
        sim
    };
    let still = |at, look| StaticBumper { look, ..StaticBumper::still(at, 0.05) };
    // One ball into the first rock: its offset across the rock, its speed and what it does.
    let strike = |sim: &mut FieldSim, across: f32, speed: f32, points: u8| {
        let hp = sim.rock_hp(0);
        let from = source + Vec2::new(across, -(0.0049 - across * across).sqrt() - 0.5 * speed * h);
        sim.spawn_ball_at(1, from, Vec2::Y * speed, None);
        let events = sim.step(h);
        assert_eq!(events.iter().filter(|e| matches!(e, FieldEvent::StaticBumperHit { .. })).count(), 1);
        assert_eq!(sim.rock_hp(0), hp.saturating_sub(points), "{speed}");
        sim.remove_ball(1);
    };
    // The way one of the flights goes, to put a second rock in front of it.
    let aim = {
        let mut sim = field(vec![still(source, 11)]);
        strike(&mut sim, 0.0, 4.8, 10);
        let v = sim.chip_views().find(|c| c.index == 1).unwrap().velocity;
        source + v.normalize() * 0.3
    };
    for (w, height) in [(320, 480), (390, 844)] {
        let screen = Vec2::new(w as f32, height as f32);
        let ppp = 3.0;
        let vp = Viewport::new(screen, ppp, Insets::phone_default(), crate::ui::hud::HUD_H);
        let tile = |units: f32, across| Sheet { tile: (units * vp.scale() * ppp) as u32 / 2 * 2, across, tiles: vec![] };
        let (mut sheet, mut close) = (tile(0.56, 5), tile(0.19, 6));
        for look in [11, 1804, 3997] {
            for story in ["hits", "glancing", "exact", "chunk"] {
                if story != "hits" && look != 11 { continue; }
                let mut scene = GameScene::new(0);
                let chunk = story == "chunk";
                let mut sim = field(if chunk { vec![still(source, 11), still(aim, 23)] } else { vec![still(source, look)] });
                // `near`: also in the close-up, or only there.
                let mut shoot = |scene: &mut GameScene, sim: &FieldSim, name: &str, mid: Vec2, near: Option<bool>| -> Result<(), String> {
                    let view = FieldView::from_sim(sim, 0.0, vec![]);
                    let mut canvas = Canvas::new();
                    scene.draw(&mut canvas, &vp, &view, &roster, &[]);
                    let full = render(&canvas, screen, ppp, scene.time)?;
                    let at = vp.to_screen(mid) * ppp;
                    if near != Some(true) { sheet.add(&full, w * 3, at); }
                    if near.is_some() { close.add(&full, w * 3, at); }
                    if look == 11 && near != Some(true) {
                        write_png(&root.join(format!("{w}x{height}-{story}-{name}.png")), w, height, &render(&canvas, screen, 1.0, scene.time)?)?;
                    }
                    eprintln!("{w}x{height} {story} {name}: hp={:?} bursts={:?} flights={:?}", sim.rock_hp(0), view.rock_bursts,
                        view.fragments.iter().map(|c| (c.index, c.pos, c.velocity, c.age)).collect::<Vec<_>>());
                    Ok(())
                };
                if story == "hits" {
                    for hp in (1..=5).rev() {
                        if hp < 5 { strike(&mut sim, 0.0, 1.2, 1); }
                        assert_eq!(sim.rock_hp(0), hp);
                        scene.update(0.5, None, &roster);
                        shoot(&mut scene, &sim, &format!("hp{hp}"), source, Some(false))?;
                    }
                }
                let (watch, mid) = if chunk { (1, aim) } else { (0, source) };
                match story {
                    "hits" => strike(&mut sim, 0.0, 1.6, 2),
                    "glancing" => strike(&mut sim, 0.05, 4.8, 10),
                    "exact" => strike(&mut sim, 0.0, 2.6, 5),
                    _ => {
                        // Weakened by a ball of its own, then left to the chunk.
                        sim.spawn_ball_at(2, aim - Vec2::Y * 0.078, Vec2::Y * 2.0, None);
                        sim.step(h);
                        sim.remove_ball(2);
                        assert_eq!(sim.rock_hp(1), 2);
                        strike(&mut sim, 0.0, 4.8, 10);
                        let mut left = 120;
                        while sim.rock_hp(1) > 0 {
                            sim.step(h);
                            scene.update(h, None, &roster);
                            left -= 1;
                            assert!(left > 0, "the chunk missed");
                        }
                    }
                }
                let view = FieldView::from_sim(&sim, 0.0, vec![]);
                assert_eq!(view.fragments.iter().filter(|c| c.age == 0.0).count(), if story == "exact" { 0 } else { 5 });
                assert_eq!(sim.rock_hp(watch), 0);
                let mut tick = 0;
                for at in [0, 6, 18, 48, 120] {
                    while tick < at {
                        sim.step(h);
                        let view = FieldView::from_sim(&sim, 0.0, vec![]);
                        scene.update(h, Some(&view), &roster);
                        tick += 1;
                    }
                    // Go after the slowest once they have left the rock behind.
                    let slow = sim.chip_views().min_by(|a, b| a.velocity.length().total_cmp(&b.velocity.length()));
                    let mid = slow.filter(|_| at > 18).map_or(mid, |c| c.pos.clamp(Vec2::splat(0.28), Vec2::new(0.72, 1.72)));
                    shoot(&mut scene, &sim, &format!("age{:03}", at * 1000 / 120), mid, None)?;
                    // Beside the last of the whole rock, for the jump.
                    if story == "hits" && at == 0 {
                        shoot(&mut scene, &sim, "age000", source, Some(true))?;
                    }
                }
            }
        }
        sheet.write(&root.join(format!("{w}x{height}-sheet.png")), 1)?;
        close.write(&root.join(format!("{w}x{height}-close.png")), if w == 320 { 3 } else { 2 })?;
    }
    Ok(())
}

#[cfg(test)]
#[test]
#[ignore = "isolated software GPU only, writes edge comparisons under TMPDIR"]
fn asteroid_edge_pixels() -> Result<(), String> {
    use crate::game::{FieldView, GameScene, StyledRoster};
    use crate::platform::{Insets, Rect, Viewport};
    use crate::render::{color::Rgba, Canvas, FrameParams};
    use crate::ui::hud::{draw_mini_field, HUD_H};
    use twang_core::{ChipView, FieldLayout, FieldSim, Mode, RockSource};

    let root = std::env::temp_dir().join("asteroid-edge-frames");
    std::fs::create_dir(&root).map_err(|e| e.to_string())?;
    let gpu = Gpu::headless()?;
    let mut renderer = Renderer::new(&gpu.device, SHOT_FORMAT);
    let roster = StyledRoster::default();
    let sim = FieldSim::new(FieldLayout::new(Mode::Duel, vec![]), Tunables::default(), 0);
    let plain = FieldView::from_sim(&sim, 0.0, vec![]);
    let mut edges = plain.clone();
    // Deliberately cross all sides with partially visible shards, wholly
    // off-field shards and shock rings. The mini view maps them in reverse.
    for (p, dir) in [
        (Vec2::new(0.0, 1.3), -Vec2::X), (Vec2::new(1.0, 0.7), Vec2::X),
        (Vec2::new(0.3, 2.0), Vec2::Y), (Vec2::new(0.7, 0.0), -Vec2::Y),
    ] {
        edges.rock_bursts.push((p - dir * 0.03, 5, 0.07));
        for (index, distance) in [(0, 0.0), (3, 0.08)] {
            edges.fragments.push(ChipView {
                pos: p + dir * distance, velocity: dir * 4.0, age: 0.07, source: RockSource::Ghost(2),
                placement: 1, index, heading: Some(dir),
            });
        }
    }
    for (w, h) in [(320, 480), (390, 844)] {
        let screen = Vec2::new(w as f32, h as f32);
        let vp = Viewport::new(screen, 1.0, Insets::phone_default(), HUD_H);
        let frame = Offscreen::new(&gpu.device, w, h);
        for mini in [false, true] {
            let bounds = if mini {
                Rect::from_min_size(Vec2::new(110.0, 60.0), Vec2::new(56.0, 112.0))
            } else { vp.field };
            let name = if mini { "mini" } else { "full" };
            let mut shot = |view: &FieldView, bloom: bool| -> Result<Vec<u8>, String> {
                let mut canvas = Canvas::new();
                if mini {
                    draw_mini_field(&mut canvas, bounds, Some(view), &roster, Rgba::WHITE, 1.0, 0.0);
                } else {
                    GameScene::new(0).draw(&mut canvas, &vp, view, &roster, &[]);
                }
                // An unrelated marker after the clipped ranges must still draw.
                canvas.circle(Vec2::splat(10.0), 3.0, Rgba::WHITE);
                renderer.set_divisors(0, if bloom { 2 } else { 0 }, 1);
                let mut enc = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("asteroid edge") });
                renderer.render(&gpu.device, &gpu.queue, &mut enc, &frame.view, (w, h), screen, 1.0, &canvas, &FrameParams::default());
                gpu.queue.submit(std::iter::once(enc.finish()));
                frame.read_rgba(&gpu)
            };
            let baseline = shot(&plain, false)?;
            let clipped = shot(&edges, false)?;
            let mut changed = 0;
            for (i, (a, b)) in baseline.chunks_exact(4).zip(clipped.chunks_exact(4)).enumerate() {
                if a == b { continue; }
                let p = Vec2::new((i % w as usize) as f32 + 0.5, (i / w as usize) as f32 + 0.5);
                assert!(bounds.contains(p), "{name} {w} leaked at {p:?} beyond {bounds:?}");
                changed += 1;
            }
            assert!(changed > 0, "edge clipping discarded the entire {name} effect");
            assert!(clipped[4 * (10 * w as usize + 10)] > 100, "scissor was not restored");
            eprintln!("{name} {w}x{h}: {changed} changed pixels inside, zero outside");
            write_png(&root.join(format!("{name}-{w}x{h}-raw.png")), w, h, &clipped)?;
            write_png(&root.join(format!("{name}-{w}x{h}-bloom.png")), w, h, &shot(&edges, true)?)?;
        }
    }
    Ok(())
}

// Synthetic transport only. Deliver real protocol bytes at chosen local frames.
// No live host, wall clock, display or test hooks in the shipped game.
#[cfg(test)]
mod shard_receipt {
    use super::*;
    use crate::game::{FieldView, GameScene, StyledRoster};
    use crate::platform::{Insets, Thumbs, TouchPhase, Viewport};
    use crate::render::{color::Rgba, Canvas, FrameParams};
    use crate::ui::hud::{draw_mini_field, HudLayout, HUD_H};
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use twang_core::{BandState, FieldEvent, Mode, RockSource, ShardExit, SnapReason};
    use twang_session::proto::{self, MatchPhase, MatchStateView, PlayerState, StartInfo, ToClient, ToHost};
    use twang_session::transport::{ClientNetEvent, ClientTransport};
    use twang_session::{BotPlayer, ClientSession, SessionEvent};

    #[derive(Default, Clone)]
    struct Link {
        inbox: Arc<Mutex<VecDeque<ClientNetEvent>>>,
        frames: Arc<Mutex<Vec<Vec<u8>>>>,
    }

    impl ClientTransport for Link {
        fn poll(&mut self) -> Option<ClientNetEvent> { self.inbox.lock().unwrap().pop_front() }
        fn send_reliable(&mut self, _: Vec<u8>) {}
        fn send_lossy(&mut self, b: Vec<u8>) { self.frames.lock().unwrap().push(b); }
        fn rtt_ms(&self) -> Option<u32> { None }
        fn close(&mut self) {}
    }

    impl Link {
        fn push(&self, msg: ToClient) {
            self.inbox.lock().unwrap().push_back(ClientNetEvent::Reliable(proto::encode(&msg).unwrap()));
        }

        fn seat(slot: u8) -> (Self, ClientSession) {
            let link = Link::default();
            let mut s = ClientSession::new(Box::new(link.clone()), "Test", slot);
            link.inbox.lock().unwrap().push_back(ClientNetEvent::Connected { host: None });
            link.push(ToClient::Welcome { slot });
            link.push(ToClient::Start(StartInfo {
                seed: 42, mode: Mode::Party, slots: vec![0,1,2], start_at: 0,
                tunables: Tunables::default(), handicaps: vec![10;3],
            }));
            link.push(ToClient::State(MatchStateView {
                phase: MatchPhase::Playing, start_at: 0, elapsed_ms: 1000, balls_in_play: 0,
                players: (0..3).map(|slot| PlayerState {
                    slot, lives: if slot == 2 { 0 } else { 3 }, score: 0, alive: slot != 2, connected: true,
                }).collect(),
            }));
            s.update(1000);
            assert_eq!(s.sim().unwrap().layout().lanes, vec![1-slot]);
            (link, s)
        }

        fn deliver(&self, to: u8, slope: f32) {
            self.push(ToClient::Shards { delivery: 1, chips: vec![ShardExit {
                epoch: 42, from: 1-to, to, lane: (0,1), x: 0.5, source: RockSource::Ghost(2),
                placement: 5 + u32::from(to), index: 2, velocity: Vec2::new(-slope, 1.0).normalize() * 4.0,
                power: 5, secondary: false,
            }] });
        }

        // Relay the actual client's 10 Hz output. Only the host envelope changes.
        fn relay(&self, peer: &Self, drop_frame: bool) {
            for bytes in self.frames.lock().unwrap().drain(..) {
                if let ToHost::Snapshot(s) = proto::decode::<ToHost>(&bytes).unwrap() {
                    if !drop_frame {
                        let b = proto::encode(&ToClient::Snapshot(s)).unwrap();
                        peer.inbox.lock().unwrap().push_back(ClientNetEvent::Lossy(b));
                    }
                }
            }
        }
    }

    fn snaps(events: &[SessionEvent]) -> usize {
        events.iter().filter(|e| matches!(e,
            SessionEvent::Field(FieldEvent::BandSnapped { reason: SnapReason::Fragment, .. }))).count()
    }

    #[test]
    fn simultaneous_and_bot() {
        // Identical late reliable deliveries, duplicate on the next frame,
        // suppress all thumbnail traffic during the launch/contact window.
        for bot_seat in [false, true] {
            let mut seats = [Link::seat(0), Link::seat(1)];
            let mut bot = BotPlayer::new(Difficulty::Normal, 77);
            let mut hits = [vec![],vec![]];
            let mut bot_states = vec![];
            for tick in 1..=120 {
                let now = 1000 + tick * 1000 / 60;
                for (i,(link,s)) in seats.iter_mut().enumerate() {
                    if matches!(tick, 30 | 31) { link.deliver(i as u8, 0.0); }
                    if i == 1 && bot_seat {
                        bot.drive(s, now);
                    } else {
                        s.set_touches(&[Vec2::new(0.21,0.25),Vec2::new(0.79,0.25)]);
                    }
                    let count = snaps(&s.update(now));
                    if bot_seat && i == 1 && matches!(tick,30|60|69|80|100) {
                        bot_states.push((now,s.sim().unwrap().band_state()));
                    }
                    if tick == 31 { assert_eq!(s.sim().unwrap().shard_warnings().count(),1); }
                    for _ in 0..count { hits[i].push(now); }
                }
                for i in 0..2 {
                    seats[i].0.relay(&seats[1-i].0, (65..=90).contains(&tick));
                }
            }
            eprintln!("bot_seat={bot_seat} fragment snaps ms={hits:?} sampled_bot_band={bot_states:?}");
            assert_eq!(hits[0].len(),1);
            assert!(hits[0][0] >= 1500 + 650);
            if !bot_seat { assert_eq!(hits[0],hits[1]); }
            for (i,(_,s)) in seats.iter().enumerate() {
                assert!(hits[i].len() <= 1 && !s.sim().unwrap().shard_hazard());
                let pair = &s.snapshots()[&(1-i as u8)];
                assert!(pair.latest.1 > 2500);
                if !bot_seat { assert_eq!(pair.latest.0.band.as_ref().unwrap().state, BandState::Snapped); }
            }
        }
    }

    #[test]
    #[ignore = "software GPU only, isolated TMPDIR"]
    fn frames() -> Result<(),String> {
        let root = std::env::temp_dir().join("shard-receipt");
        std::fs::create_dir(&root).map_err(|e| e.to_string())?;
        let gpu = Gpu::headless()?;
        let mut renderer = Renderer::new(&gpu.device, SHOT_FORMAT);
        let roster = StyledRoster::default();
        let audio = Audio::silent();
        let mut haptics = NoHaptics::default();
        let t = Tunables::default();
        for (w,h) in [(320,480),(390,844)] {
            let screen = Vec2::new(w as f32,h as f32);
            let vp = Viewport::new(screen,1.0,Insets::phone_default(),HUD_H);
            let mini = HudLayout::mini_field(HudLayout::new(&vp,2).cards[0]);
            let target = Offscreen::new(&gpu.device,w,h);
            for hz in [30u64,60] {
                for (action, slope) in [("snap",0.0),("lift",0.0),("pinch",0.0),("left",-0.5),("right",0.5)] {
                    // The oblique cases use lifted hands so the shard can run
                    // out through the side after crossing the visible cue.
                    let lift = matches!(action, "lift" | "left" | "right");
                    let heading = Vec2::new(slope,-1.0).normalize();
                    let (wire,mut client) = Link::seat(0);
                    let (watch,mut observer) = Link::seat(1);
                    let mut scene = GameScene::new(0);
                    let mut thumbs = Thumbs::new();
                    thumbs.set_screen(screen);
                    thumbs.advance_clock(0.0);
                    let mut last = 1000;
                    let mut cue: Option<u64> = None;
                    let mut launch = None;
                    let mut end = None;
                    let mut remote_seen = false;
                    let mut count = 0;
                    let mut pop = false;
                    let label = format!("{w}x{h}-{hz}hz-{action}");
                    // Synthetic send at 1.0 s, delivery at 1.5 s. No warning clock
                    // runs in transit. Maximum speed, highest touch row.
                    for tick in 1..=2*hz {
                        let now = 1000 + tick*1000/hz;
                        let previous = last;
                        let dt = (now-last) as f32 / 1000.0;
                        last = now;
                        thumbs.advance_clock(dt as f64);
                        if now == 1500 { wire.deliver(0, slope); }
                        let react = tick == (3*hz).div_ceil(4);
                        for (id,sign) in [(0,-1.0),(1,1.0)] {
                            let pos = |r: f32| vp.to_screen(Vec2::new(0.5+sign*r,t.touch_zone_height()));
                            if tick == 1 { thumbs.touch(id,TouchPhase::Started,pos(0.29)); }
                            if react && lift { thumbs.touch(id,TouchPhase::Ended,pos(0.29)); }
                            if react && action == "pinch" { thumbs.touch(id,TouchPhase::Moved,pos(0.1)); }
                        }
                        let pts: Vec<_> = thumbs.field_points(client.sim().unwrap().shard_hazard())
                            .into_iter().map(|p| vp.to_field(p)).collect();
                        client.set_touches(&pts);
                        let events = client.update(now);
                        count += snaps(&events);
                        wire.relay(&watch,false);
                        observer.update(now);
                        let sim = client.sim().unwrap();
                        let local = FieldView::from_sim(sim,0.0,vec![]);
                        let snap = observer.snapshots()[&0].interpolated(now);
                        let remote = FieldView::from_snapshot(&snap,observer.layout_of(0).unwrap(),&t);
                        assert!(remote.shard_warnings.is_empty() && remote.shard_pops.is_empty());
                        for e in &events { scene.on_event(e,Some(&local),&roster,&audio,&mut haptics); }
                        scene.update(dt,Some(&local),&roster);
                        pop |= !local.shard_pops.is_empty();
                        if now < 1500 { assert!(!sim.shard_hazard()); continue; }
                        if !local.fragments.is_empty() && launch.is_none() {
                            launch = Some(now);
                            assert!(now - cue.unwrap() >= 650);
                            assert!((local.fragments[0].velocity - heading * 4.0).length() < 0.001);
                        }
                        if now == 2600 {
                            match action {
                                "snap" => assert_eq!(snap.band.as_ref().unwrap().state,BandState::Snapped),
                                "lift" | "left" | "right" => assert!(snap.band.is_none()),
                                _ => assert_eq!(snap.band.as_ref().unwrap().state,BandState::Overcharged),
                            }
                        }
                        let stage = if now == 1500 {
                            assert_eq!(local.shard_warnings.len(),1);
                            let (_,dir,p) = local.shard_warnings[0];
                            assert!((dir - heading).length() < 0.001 && p == 0.0);
                            "cue"
                        } else if now == 2000 {
                            assert!(local.shard_warnings[0].2 > 0.5);
                            "ready"
                        } else if !remote_seen && !remote.fragments.is_empty() {
                            remote_seen = true;
                            "flight"
                        } else if end.is_none() && !sim.shard_hazard() {
                            end = Some(now);
                            let first = cue.unwrap();
                            assert!(previous - first >= 650);
                            eprintln!("{label} contact_or_exit_window_ms=({},{}]",previous-first,now-first);
                            "outcome"
                        } else if now == 2600 {
                            "settled"
                        } else { continue };
                        // Composite the receiver and a different phone's real OppCard
                        // for inspection. The two views are separate in actual play.
                        let mut render = |full: &FieldView, card: &FieldView| -> Result<Vec<u8>,String> {
                            let mut c = Canvas::new();
                            scene.draw(&mut c,&vp,full,&roster,&pts);
                            draw_mini_field(&mut c,mini,Some(card),&roster,Rgba::WHITE,1.0,now as f32/1000.0);
                            let mut enc = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                                label: Some("shard receipt"),
                            });
                            renderer.render(&gpu.device,&gpu.queue,&mut enc,&target.view,(w,h),screen,
                                1.0,&c,&FrameParams::default());
                            gpu.queue.submit(std::iter::once(enc.finish()));
                            target.read_rgba(&gpu)
                        };
                        let pixels = render(&local,&remote)?;
                        write_png(&root.join(format!("{label}-{stage}-{now}.png")),w,h,&pixels)?;
                        if matches!(stage,"cue"|"ready"|"flight") {
                            let mut a = local.clone();
                            let mut b = remote.clone();
                            let bounds = if stage != "flight" {
                                a.shard_warnings.clear();
                                vp.field
                            } else {
                                b.fragments.clear();
                                mini
                            };
                            let control = render(&a,&b)?;
                            let mut bright = 0;
                            let mut peak = 0;
                            let mut rows = (h,0);
                            // Require visible pixels at the true leading point
                            // and BOTH trailing wings, at receipt and in motion.
                            let mut marks = [false; 3];
                            let arrow = local.shard_warnings.first().map(|&(origin, _, progress)| {
                                let tip = vp.to_screen(origin + heading * (0.22 + 0.16 * progress));
                                let axis = Vec2::new(heading.x,-heading.y);
                                let across = Vec2::new(-axis.y,axis.x);
                                let size = (vp.scale() * 0.052).clamp(3.0,15.0);
                                let back = tip - axis * size;
                                [tip, back + across * (0.85 * size), back - across * (0.85 * size)]
                            });
                            for (i,(p,q)) in pixels.chunks_exact(4).zip(control.chunks_exact(4)).enumerate() {
                                let x = i as u32 % w;
                                let y = i as u32 / w;
                                let xy = Vec2::new(x as f32+0.5,y as f32+0.5);
                                if !bounds.contains(xy) { continue; }
                                // Encoded RGB brightness difference, not a claim
                                // about physical panel brightness or accessibility.
                                let value = |c: &[u8]| (54*c[0] as i32+183*c[1] as i32+19*c[2] as i32)/256;
                                let delta = value(p)-value(q);
                                peak = peak.max(delta);
                                if delta >= 24 {
                                    bright += 1;
                                    rows = (rows.0.min(y),rows.1.max(y));
                                    if let Some(points) = arrow {
                                        for (mark,point) in marks.iter_mut().zip(points) {
                                            *mark |= xy.distance(point) <= 2.0;
                                        }
                                    }
                                }
                            }
                            eprintln!("{label} {stage} t={now} brighter_pixels={bright} peak={peak} rows={rows:?}");
                            assert!(bright > 0);
                            if stage != "flight" {
                                assert_eq!(marks,[true;3],"{label} {stage} missing inbound arrow pixels");
                                assert!(bright >= 12 && (rows.1-rows.0) as f32 >= vp.scale()*0.12);
                                if stage == "cue" { cue = Some(now); }
                            }
                        }
                    }
                    assert!(remote_seen);
                    assert_eq!((count,pop),match action {
                        "snap" => (1,false), "pinch" => (0,true), _ => (0,false),
                    });
                    let elapsed = end.unwrap() - cue.unwrap();
                    assert!(elapsed >= 650);
                    assert_eq!(client.sim().unwrap().splits_minted(),0);
                    eprintln!("{label} receipt=1500 visible={} launch={} outcome={} elapsed_ms={elapsed} snaps={count} pop={pop}",
                        cue.unwrap(),launch.unwrap(),end.unwrap());
                }
            }
        }
        Ok(())
    }
}
