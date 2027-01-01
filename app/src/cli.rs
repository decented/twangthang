//! Command-line options (desktop).
//!
//! ```text
//! twang-thang [--data-dir D] [--lan-port P] [--practice [duel|party]] [--autoplay] [--seed N]
//! twang-thang --screenshot out.png [--after-secs T] [--scene S] [--autoplay] [--seed N]
//!             [--size 450x900] [--ppp 2]
//! ```
//! Scenes: home, splash, setup, practice-duel, practice-party, results; the
//! staged moments wells, hole, hole-arrival, hold, taut, near-snap, goal-flash, ghost; and the online
//! screens signin, signed-in, lobby, lobby-bt, lobby-handicap, invite-sheet, join, confirm-host,
//! confirm-bluetooth, nearby, nearby-bt, nearby-bt-permission,
//! settings, settings-old-note, settings-signed-out, lobby-toast, dev-panel,
//! academy-map, academy-basics, academy-bounce, academy-catch, academy-snap, academy-split, academy-battlefield, academy-others, academy-end, academy-ready (the Academy), calibrate, invite-toast, host-left, play-online-intro, play-online-waiting (offline demos); and the solo screens solo,
//! friends, climb-map, climb-boss, climb-result, endless, endless-result,
//! training, drill-intro, drill-intro-split, drill-intro-lanes,
//! drill-intro-handicap, drill-catch, drill-fire, drill-snap, drill-split,
//! drill-lanes, drill-handicap, drill-handicap-result, drill-result.
//! Phone geometry: the reference phone is `--size 360x800 --ppp 3` (360 dp wide),
//! a wider phone `--size 412x915 --ppp 2.625`.
//! `--fake-signet NAME` (debug builds only) signs in as a test persona.
//! `--fake-ble` swaps Bluetooth for in-memory links (`platform::ble_fake`).

use crate::game::pilot::PilotMode;
use crate::game::PracticeKind;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShotScene {
    Splash,
    Home,
    Setup,
    PracticeDuel,
    PracticeParty,
    /// A party with gravity wells showing (the lanes show in every Party scene).
    Wells,
    /// The wells halfway through fading in.
    WellsFade,
    /// A party with the dimension hole fully open.
    Hole,
    /// A party with an incoming warning at the dimension hole.
    HoleArrival,
    Results,
    /// Slack band holding a charged ball.
    Hold,
    /// A ball held to about 0.8 hold charge: glowing, the ring most of the way round.
    HoldCharge,
    /// Taut band stretched to about 95% of `max_width`: the stretch warning, no ball.
    StretchWarn,
    /// The moment after a held-too-long snap: the "Held too long" label showing.
    SnappedHeld,
    /// Taut band with a ball about to bounce.
    Taut,
    /// Near-snap warning while pulling apart.
    NearSnap,
    /// Thumbs pinched and held: an overcharged band splitting balls.
    Pinch,
    /// The frames right after conceding a goal.
    GoalFlash,
    /// Eliminated: watching another field.
    Ghost,
    /// Eliminated, watching: a two-colour tab and a two-colour ghost bumper.
    GhostStyles,
    /// Sign-in waiting for My Signet (QR showing).
    SignIn,
    /// Sign-in done: "Signed in as …" + colour picker.
    SignedIn,
    /// Host lobby with 3 players and 1 pending joiner.
    Lobby,
    /// Settings scrolled to the end of the RELAYS card, with a long list of relays.
    SettingsRelays,
    /// The lobby's "Invite contacts" sheet.
    InviteSheet,
    /// The sheet with no contacts connected: the Connect button and Share.
    InviteSheetConnect,
    /// The sheet while a pairing waits for approval in My Signet.
    InviteSheetPairing,
    /// The sheet showing the verification code to type into My Signet.
    InviteSheetCode,
    /// The sheet after a pairing failed.
    InviteSheetFailed,
    /// Lobby with a present friend, an unverified seat and a seat being checked.
    LobbyPresence,
    /// The lobby with the "Something's wrong with this game's host" modal.
    LobbyProblem,
    /// Join: code slots + keypad.
    JoinKeypad,
    /// Join: "Join <name>'s game?".
    ConfirmHost,
    /// Nearby games on the LAN.
    Nearby,
    /// Nearby with nobody hosting (the empty state; where the VPN notice shows).
    NearbyEmpty,
    /// Join: the Bluetooth confirm step ("Bluetooth game · room 1A2B — Join?").
    ConfirmBluetooth,
    /// The host lobby on a phone with Bluetooth ready (the Bluetooth switch).
    LobbyBt,
    /// The host lobby with five seats: long names, handicaps from x0.5 to x1.5, two ready.
    LobbyHandicap,
    /// The host lobby of a nearby-only (protected) room: no code, QR or invites.
    LobbyNearby,
    /// Signed out: Home, the first launch's How to play card, the sign-in page
    /// as Host opens it, and a nearby lobby where nobody is signed in.
    HomeSignedOut,
    FirstLaunch,
    SignInHost,
    LobbySignedOut,
    /// A nearby game's results, the others in it not signed in.
    ResultsSignedOut,
    /// Nearby with Bluetooth ready and two Bluetooth games in range.
    NearbyBt,
    /// Nearby with Bluetooth permission still to ask for (the card).
    NearbyBtPermission,
    Settings,
    /// Settings, signed in, on a phone that holds an old public note: the
    /// "Remove my old public note" row.
    SettingsOldNote,
    /// Settings, signed out.
    SettingsSignedOut,
    /// Home with the "Update to vX" pill (a newer release is on offer).
    HomeUpdate,
    /// More games with the built-in catalog (Stampede, Cluster Flock and Axe'n'Stax).
    MoreGames,
    /// More games with a Get, an Update, an Open and a Coming soon card.
    MoreGamesDemo,
    /// Settings with the UPDATES card showing a release on offer.
    SettingsUpdate,
    DevPanel,
    /// The Academy: the map of chapters and staged lessons (Basics = Catch's split round, Bounce = Return
    /// with the roof half way up, Catch = Aim's lit third, Snap = Snaps, Split / Battlefield / Others = the
    /// full-screen look of Split, Wells and bumpers, and Lanes), chapter 2's end card and the final
    /// "You're ready!" card.
    AcademyMap,
    AcademyBasics,
    AcademyBounce,
    AcademyCatch,
    AcademySnap,
    AcademySplit,
    AcademyBattlefield,
    AcademyOthers,
    AcademyEnd,
    /// The Academy's last chapter card ("You're ready!").
    AcademyReady,
    /// Settings → Thumb offset: the calibration area.
    Calibrate,
    /// Home with an invite banner.
    InviteToast,
    /// "Host left the game".
    HostLeft,
    /// The Solo hub (Climb, Endless, Training, Quick match).
    SoloHub,
    Rivals,
    RivalScout,
    RivalLeague,
    RivalResult,
    RivalDuel,
    /// The Friends hub (Host, Join, Nearby, Friends).
    Friends,
    /// The people you've played with, with a few demo entries.
    FriendsList,
    /// Play online (no bunker): the intro, and waiting for My Signet.
    PlayOnlineIntro,
    PlayOnlineWaiting,
    /// Waiting, after coming back: "Checking for the answer…".
    PlayOnlineChecking,
    /// The Climb map with some stars won.
    ClimbMap,
    /// Climb level 10, the Orbit boss (a Party), mid-match.
    ClimbBoss,
    /// The map scrolled to a later sector (Pulsar).
    ClimbMapSector,
    /// A sector's one-card intro.
    ClimbIntro,
    /// A challenge's level card on the map.
    ClimbCard,
    /// A match's level card on the map (balls, wells, bumpers).
    ClimbCardMatch,
    /// A match with fixed wells and bumpers (Event Horizon).
    ClimbObstacles,
    /// Climb matches with drifting rocks: round a well, a long oval, twins, twins and wells.
    RocksWell,
    RocksOval,
    RocksTwin,
    RocksAll,
    /// A challenge of each kind.
    ChallengeTargets,
    ChallengeRally,
    ChallengePower,
    ChallengeSplit,
    ChallengeSurvive,
    ChallengePrecision,
    ChallengeCurve,
    ChallengeWallBank,
    ChallengeBumperBank,
    /// The card in front of a Climb challenge, and of a match.
    ClimbBriefing,
    ClimbBriefingMatch,
    /// Climb level 7 won flawlessly: the stars counted in.
    ClimbResult,
    /// Endless mid-run: the "Lv N" pill and the score.
    Endless,
    /// The Endless result card with a new best.
    EndlessResult,
    /// The Training list with medals.
    Training,
    /// A drill's intro card.
    DrillIntro,
    /// The intro cards of the Split, Lanes and Handicap drills.
    DrillIntroSplit,
    DrillIntroLanes,
    DrillIntroHandicap,
    /// Drills mid-run.
    DrillCatch,
    DrillFire,
    DrillSnap,
    DrillSplit,
    DrillLanes,
    DrillHandicap,
    /// The Handicap challenge's result card (the number on offer, Set / Not now).
    DrillHandicapResult,
    /// A drill's result card with the medal landing.
    DrillResult,
    /// The Arcade list (eight games with their bests).
    ArcadeList,
    /// One Arcade game a few seconds in, a bot playing (`arcade-squeeze`, `arcade-pileup`, ...).
    ArcadeRun(twang_core::ArcadeKind),
    /// An Arcade result card with a new best.
    ArcadeResult,
    /// Settings' colour picker open on a two-colour style.
    ColourPicker,
    /// A field with a two-colour band and a two-colour ball in flight.
    ColourBand,
    /// A lobby mixing custom and palette styles.
    LobbyStyles,
}

impl ShotScene {
    pub fn parse(s: &str) -> Option<ShotScene> {
        Some(match s {
            "splash" => ShotScene::Splash,
            "home" => ShotScene::Home,
            "setup" => ShotScene::Setup,
            "practice-duel" | "duel" => ShotScene::PracticeDuel,
            "practice-party" | "party" => ShotScene::PracticeParty,
            "wells" => ShotScene::Wells,
            "wells-fade" => ShotScene::WellsFade,
            "hole" => ShotScene::Hole,
            "hole-arrival" => ShotScene::HoleArrival,
            "results" => ShotScene::Results,
            "hold" => ShotScene::Hold,
            "hold-charge" => ShotScene::HoldCharge,
            "stretch-warn" => ShotScene::StretchWarn,
            "snapped-held" => ShotScene::SnappedHeld,
            "taut" => ShotScene::Taut,
            "colour-picker" | "color-picker" => ShotScene::ColourPicker,
            "colour-band" | "color-band" => ShotScene::ColourBand,
            "lobby-styles" => ShotScene::LobbyStyles,
            "near-snap" => ShotScene::NearSnap,
            "pinch" => ShotScene::Pinch,
            "goal-flash" | "goal" => ShotScene::GoalFlash,
            "ghost" => ShotScene::Ghost,
            "ghost-styles" => ShotScene::GhostStyles,
            "signin" | "sign-in" => ShotScene::SignIn,
            "signed-in" => ShotScene::SignedIn,
            "lobby" => ShotScene::Lobby,
            "settings-relays" => ShotScene::SettingsRelays,
            "invite-sheet" => ShotScene::InviteSheet,
            "invite-sheet-connect" => ShotScene::InviteSheetConnect,
            "invite-sheet-pairing" => ShotScene::InviteSheetPairing,
            "invite-sheet-code" => ShotScene::InviteSheetCode,
            "invite-sheet-failed" => ShotScene::InviteSheetFailed,
            "lobby-presence" => ShotScene::LobbyPresence,
            "lobby-problem" => ShotScene::LobbyProblem,
            "join" | "join-keypad" => ShotScene::JoinKeypad,
            "confirm-host" => ShotScene::ConfirmHost,
            "nearby" => ShotScene::Nearby,
            "nearby-empty" => ShotScene::NearbyEmpty,
            "confirm-bluetooth" | "confirm-bt" => ShotScene::ConfirmBluetooth,
            "lobby-bt" => ShotScene::LobbyBt,
            "lobby-handicap" => ShotScene::LobbyHandicap,
            "lobby-nearby" => ShotScene::LobbyNearby,
            "home-signed-out" => ShotScene::HomeSignedOut,
            "first-launch" => ShotScene::FirstLaunch,
            "signin-host" | "sign-in-host" => ShotScene::SignInHost,
            "lobby-signed-out" => ShotScene::LobbySignedOut,
            "results-signed-out" => ShotScene::ResultsSignedOut,
            "nearby-bt" => ShotScene::NearbyBt,
            "nearby-bt-permission" => ShotScene::NearbyBtPermission,
            "settings" => ShotScene::Settings,
            "settings-old-note" => ShotScene::SettingsOldNote,
            "settings-signed-out" => ShotScene::SettingsSignedOut,
            "home-update" => ShotScene::HomeUpdate,
            "more-games" | "games" => ShotScene::MoreGames,
            "more-games-demo" | "games-demo" => ShotScene::MoreGamesDemo,
            "settings-update" => ShotScene::SettingsUpdate,
            // The lobby's one-time warning toast for a seat that is not verified.
            "lobby-toast" => ShotScene::LobbyPresence,
            "dev-panel" | "dev" => ShotScene::DevPanel,
            "academy-map" | "academy" | "tutorial" | "howto" => ShotScene::AcademyMap,
            "academy-basics" | "academy-split-round" | "howto-5" => ShotScene::AcademyBasics,
            "academy-bounce" | "academy-rise" => ShotScene::AcademyBounce,
            "academy-catch" | "academy-aim" => ShotScene::AcademyCatch,
            "academy-snap" | "academy-snaps" => ShotScene::AcademySnap,
            "academy-split" => ShotScene::AcademySplit,
            "academy-battlefield" => ShotScene::AcademyBattlefield,
            "academy-others" => ShotScene::AcademyOthers,
            "academy-end" => ShotScene::AcademyEnd,
            "academy-ready" => ShotScene::AcademyReady,
            "calibrate" => ShotScene::Calibrate,
            "invite-toast" | "invite" => ShotScene::InviteToast,
            "host-left" => ShotScene::HostLeft,
            "solo" | "solo-hub" => ShotScene::SoloHub,
            "rivals" => ShotScene::Rivals,
            "rival-scout" => ShotScene::RivalScout,
            "rival-league" => ShotScene::RivalLeague,
            "rival-result" => ShotScene::RivalResult,
            "rival-duel" => ShotScene::RivalDuel,
            "friends" => ShotScene::Friends,
            "friends-list" => ShotScene::FriendsList,
            "play-online-intro" => ShotScene::PlayOnlineIntro,
            "play-online-waiting" => ShotScene::PlayOnlineWaiting,
            "play-online-checking" => ShotScene::PlayOnlineChecking,
            "climb-map" | "climb" => ShotScene::ClimbMap,
            "climb-boss" => ShotScene::ClimbBoss,
            "climb-map-sector" => ShotScene::ClimbMapSector,
            "climb-intro" => ShotScene::ClimbIntro,
            "climb-card" => ShotScene::ClimbCard,
            "climb-card-match" => ShotScene::ClimbCardMatch,
            "climb-obstacles" => ShotScene::ClimbObstacles,
            "rocks-well" => ShotScene::RocksWell,
            "rocks-oval" => ShotScene::RocksOval,
            "rocks-twin" => ShotScene::RocksTwin,
            "rocks-all" => ShotScene::RocksAll,
            "challenge-targets" => ShotScene::ChallengeTargets,
            "challenge-rally" => ShotScene::ChallengeRally,
            "challenge-power" => ShotScene::ChallengePower,
            "challenge-split" => ShotScene::ChallengeSplit,
            "challenge-survive" => ShotScene::ChallengeSurvive,
            "challenge-precision" => ShotScene::ChallengePrecision,
            "challenge-curve" => ShotScene::ChallengeCurve,
            "challenge-wall-bank" => ShotScene::ChallengeWallBank,
            "challenge-bumper-bank" => ShotScene::ChallengeBumperBank,
            "climb-briefing" => ShotScene::ClimbBriefing,
            "climb-briefing-match" => ShotScene::ClimbBriefingMatch,
            "climb-result" => ShotScene::ClimbResult,
            "endless" => ShotScene::Endless,
            "endless-result" => ShotScene::EndlessResult,
            "training" => ShotScene::Training,
            "drill-intro" => ShotScene::DrillIntro,
            "drill-intro-split" => ShotScene::DrillIntroSplit,
            "drill-intro-lanes" => ShotScene::DrillIntroLanes,
            "drill-intro-handicap" => ShotScene::DrillIntroHandicap,
            "drill-catch" => ShotScene::DrillCatch,
            "drill-fire" => ShotScene::DrillFire,
            "drill-snap" => ShotScene::DrillSnap,
            "drill-split" => ShotScene::DrillSplit,
            "drill-lanes" => ShotScene::DrillLanes,
            "drill-handicap" => ShotScene::DrillHandicap,
            "drill-handicap-result" => ShotScene::DrillHandicapResult,
            "drill-result" | "medal" => ShotScene::DrillResult,
            "arcade" => ShotScene::ArcadeList,
            "arcade-result" => ShotScene::ArcadeResult,
            other => return other.strip_prefix("arcade-").and_then(twang_core::ArcadeKind::from_key).map(ShotScene::ArcadeRun),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    pub data_dir: Option<PathBuf>,
    /// LAN beacon port (used by the online flows).
    pub lan_port: Option<u16>,
    /// Start straight into a practice game.
    pub practice: Option<PracticeKind>,
    pub screenshot: Option<PathBuf>,
    pub after_secs: f32,
    pub scene: ShotScene,
    /// A bot drives the local band.
    pub autoplay: bool,
    pub seed: Option<u64>,
    /// Scripted thumbs (screenshot staging).
    pub pilot: Option<PilotMode>,
    /// Logical screen size for screenshots.
    pub size: (f32, f32),
    pub ppp: f32,
    /// Debug builds only: sign in as this test persona against a built-in
    /// fake My Signet (no phone needed). Never accepted by release builds.
    pub fake_signet: Option<String>,
    /// In-memory Bluetooth (`platform::ble::platform(true)`) for desktop tests.
    pub fake_ble: bool,
    /// An invite link to open on launch (desktop stand-in for an App Link).
    pub invite: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            data_dir: None,
            lan_port: None,
            practice: None,
            screenshot: None,
            after_secs: 6.0,
            scene: ShotScene::PracticeParty,
            autoplay: false,
            seed: None,
            pilot: None,
            size: (450.0, 900.0),
            ppp: 2.0,
            fake_signet: None,
            fake_ble: false,
            invite: None,
        }
    }
}

pub const USAGE: &str = "usage: twang-thang [--data-dir D] [--lan-port P] [--practice [duel|party]] [--autoplay] [--seed N] [--invite LINK] [--fake-signet NAME (debug builds)] [--fake-ble]\n       twang-thang --screenshot out.png [--after-secs T] [--scene home|splash|setup|practice-duel|practice-party|results|hold|hold-charge|stretch-warn|snapped-held|taut|near-snap|pinch|goal-flash|ghost] [--autoplay] [--seed N] [--size WxH] [--ppp K]";

impl Options {
    pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Options, String> {
        let args: Vec<String> = args.into_iter().collect();
        let mut o = Options::default();
        let mut i = 0;
        let val = |i: &mut usize, flag: &str| -> Result<String, String> {
            *i += 1;
            args.get(*i).cloned().ok_or_else(|| format!("{flag} needs a value"))
        };
        while i < args.len() {
            let a = args[i].clone();
            match a.as_str() {
                "--data-dir" => o.data_dir = Some(PathBuf::from(val(&mut i, &a)?)),
                "--lan-port" => o.lan_port = Some(val(&mut i, &a)?.parse().map_err(|_| "bad --lan-port")?),
                "--practice" => {
                    let kind = match args.get(i + 1).map(|s| s.as_str()) {
                        Some("duel") => Some(PracticeKind::Duel),
                        Some("party") => Some(PracticeKind::Party),
                        _ => None,
                    };
                    if kind.is_some() {
                        i += 1;
                    }
                    o.practice = Some(kind.unwrap_or(PracticeKind::Party));
                }
                "--screenshot" => o.screenshot = Some(PathBuf::from(val(&mut i, &a)?)),
                "--after-secs" => o.after_secs = val(&mut i, &a)?.parse().map_err(|_| "bad --after-secs")?,
                "--scene" => {
                    let v = val(&mut i, &a)?;
                    o.scene = ShotScene::parse(&v).ok_or_else(|| format!("unknown scene {v}"))?;
                }
                "--autoplay" => o.autoplay = true,
                "--seed" => o.seed = Some(val(&mut i, &a)?.parse().map_err(|_| "bad --seed")?),
                "--size" => {
                    let v = val(&mut i, &a)?;
                    let (w, h) = v.split_once('x').ok_or("--size is WxH")?;
                    o.size = (w.parse().map_err(|_| "bad --size")?, h.parse().map_err(|_| "bad --size")?);
                }
                "--ppp" => o.ppp = val(&mut i, &a)?.parse().map_err(|_| "bad --ppp")?,
                #[cfg(debug_assertions)]
                "--fake-signet" => {
                    let name = val(&mut i, &a)?;
                    if name.trim().is_empty() {
                        return Err("--fake-signet needs a persona name".into());
                    }
                    o.fake_signet = Some(name);
                }
                "--invite" => o.invite = Some(val(&mut i, &a)?),
                "--fake-ble" => o.fake_ble = true,
                "-h" | "--help" => return Err(USAGE.into()),
                other => return Err(format!("unknown argument {other}\n{USAGE}")),
            }
            i += 1;
        }
        if !(0.5..=4.0).contains(&o.ppp) {
            return Err("--ppp must be 0.5..4".into());
        }
        Ok(o)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Result<Options, String> {
        Options::parse(s.split_whitespace().map(String::from))
    }

    #[test]
    fn parses_screenshot_flags() {
        let o = p("--screenshot out.png --after-secs 12.5 --scene near-snap --autoplay --seed 9 --size 412x915").unwrap();
        assert_eq!(o.screenshot, Some(PathBuf::from("out.png")));
        assert_eq!(o.after_secs, 12.5);
        assert_eq!(o.scene, ShotScene::NearSnap);
        assert!(o.autoplay);
        assert_eq!(o.seed, Some(9));
        assert_eq!(o.size, (412.0, 915.0));
    }

    #[test]
    fn practice_flag_takes_an_optional_kind() {
        assert_eq!(p("--practice").unwrap().practice, Some(PracticeKind::Party));
        assert_eq!(p("--practice duel --autoplay").unwrap().practice, Some(PracticeKind::Duel));
        assert!(p("--practice duel --autoplay").unwrap().autoplay);
        assert!(p("--bogus").is_err());
        assert!(p("--scene nowhere").is_err());
    }

    #[test]
    fn fake_signet_is_a_debug_only_flag() {
        let r = p("--fake-signet Alex --invite twangthang://join#ABCDEF");
        if cfg!(debug_assertions) {
            let o = r.unwrap();
            assert_eq!(o.fake_signet.as_deref(), Some("Alex"));
            assert_eq!(o.invite.as_deref(), Some("twangthang://join#ABCDEF"));
        } else {
            assert!(r.is_err(), "release builds must reject --fake-signet");
        }
        assert!(p("--scene confirm-host").is_ok());
        assert!(p("--fake-ble").unwrap().fake_ble);
        assert!(!p("").unwrap().fake_ble);
    }
}
