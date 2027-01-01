//! Layout checks at phone widths: every screen the screenshot tool knows is
//! rendered headless at 360 dp (the reference phone: 1080 px at 480 dpi) and 412 dp (a
//! wider phone), and the text egui was asked to draw is checked for
//!
//! * text running off the left or right edge of the screen,
//! * two different pieces of text drawn over each other,
//! * a button label wider than its button (see [`widgets::contained`]),
//!
//! plus the lobby's own rects (Back / title / mode pill, room code / QR, the
//! Bluetooth line). These are the faults seen on the reference phone: "‹ LEAVE" over
//! the title, the room code under the QR, "Bluetoot..", a clipped button.

use super::screens::lobby::{LobbyProbe, LOBBY_PROBE_ID};
use super::widgets;
use crate::cli::{Options, ShotScene};
use crate::shot;
use twang_core::ArcadeKind;
use egui::epaint::Shape;

/// One piece of text as drawn.
struct Text {
    s: String,
    rect: egui::Rect,
    /// The part of `rect` inside its clip rectangle: what is actually visible.
    visible: egui::Rect,
}

fn collect(shape: &Shape, clip: egui::Rect, out: &mut Vec<Text>) {
    match shape {
        Shape::Text(t) => {
            let rect = t.galley.rect.translate(t.pos.to_vec2());
            // Scrolled out of its region: not on screen.
            if rect.intersects(clip) && !t.galley.text().trim().is_empty() {
                out.push(Text { s: t.galley.text().to_string(), rect, visible: rect.intersect(clip) });
            }
        }
        Shape::Vec(v) => v.iter().for_each(|s| collect(s, clip, out)),
        _ => {}
    }
}

struct Rendered {
    texts: Vec<Text>,
    boxed: Vec<(String, egui::Rect, egui::Rect)>,
    probe: Option<LobbyProbe>,
}

fn render(scene: ShotScene, w: f32, h: f32, ppp: f32) -> Rendered {
    render_results_at(scene, w, h, ppp, 1.0)
}

/// [`render`]; a Results scene is taken `results_after` seconds into the results screen.
fn render_results_at(scene: ShotScene, w: f32, h: f32, ppp: f32, results_after: f32) -> Rendered {
    render_staged(scene, w, h, ppp, results_after, |_| {})
}

/// [`render_results_at`], changing the prepared engine first (a forced VPN notice, ...).
fn render_staged(scene: ShotScene, w: f32, h: f32, ppp: f32, results_after: f32, stage: impl FnOnce(&mut shot::Prepared)) -> Rendered {
    let opts = Options { scene, size: (w, h), ppp, ..Options::default() };
    let mut p = shot::prepare(opts).expect("scene prepared");
    stage(&mut p);
    widgets::audit::take();
    let (out, _, _) = shot::advance_results_at(&mut p, results_after);
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
    let mut texts = Vec::new();
    for cs in &out.egui.shapes {
        collect(&cs.shape, cs.clip_rect.intersect(screen), &mut texts);
    }
    let probe = p.engine.egui.data(|d| d.get_temp::<LobbyProbe>(egui::Id::new(LOBBY_PROBE_ID)));
    Rendered { texts, boxed: widgets::audit::take(), probe }
}

/// Scenes with something on top of something else on purpose (a sheet, a
/// modal, a toast over a list): only the edge checks apply.
fn overlay(scene: ShotScene) -> bool {
    matches!(scene, ShotScene::ColourPicker | ShotScene::InviteSheet | ShotScene::InviteSheetConnect | ShotScene::InviteSheetPairing | ShotScene::InviteSheetCode | ShotScene::InviteSheetFailed | ShotScene::LobbyProblem | ShotScene::LobbyPresence | ShotScene::ClimbCard | ShotScene::ClimbCardMatch)
}

/// Every screen the tool can stage that is a menu or a card, not a running game.
const SCREENS: &[ShotScene] = &[
    ShotScene::Splash,
    ShotScene::Home,
    ShotScene::HomeUpdate,
    ShotScene::MoreGames,
    ShotScene::MoreGamesDemo,
    ShotScene::InviteToast,
    ShotScene::Setup,
    ShotScene::SignIn,
    ShotScene::SignedIn,
    ShotScene::Lobby,
    ShotScene::LobbyBt,
    ShotScene::LobbyHandicap,
    ShotScene::LobbyNearby,
    ShotScene::LobbyPresence,
    ShotScene::LobbyProblem,
    ShotScene::InviteSheet,
    ShotScene::InviteSheetConnect,
    ShotScene::InviteSheetPairing,
    ShotScene::InviteSheetCode,
    ShotScene::InviteSheetFailed,
    ShotScene::JoinKeypad,
    ShotScene::ConfirmHost,
    ShotScene::ConfirmBluetooth,
    ShotScene::Nearby,
    ShotScene::NearbyBt,
    ShotScene::NearbyBtPermission,
    ShotScene::Settings,
    ShotScene::ColourPicker,
    ShotScene::LobbyStyles,
    ShotScene::SettingsOldNote,
    ShotScene::SettingsUpdate,
    ShotScene::SettingsSignedOut,
    ShotScene::DevPanel,
    ShotScene::AcademyMap,
    ShotScene::AcademyBasics,
    ShotScene::AcademyBounce,
    ShotScene::AcademyCatch,
    ShotScene::AcademySnap,
    ShotScene::AcademySplit,
    ShotScene::AcademyBattlefield,
    ShotScene::AcademyOthers,
    ShotScene::AcademyEnd,
    ShotScene::AcademyReady,
    ShotScene::HostLeft,
    ShotScene::SoloHub,
    ShotScene::Rivals,
    ShotScene::RivalScout,
    ShotScene::RivalResult,
    ShotScene::Friends,
    ShotScene::FriendsList,
    ShotScene::ClimbMap,
    ShotScene::ClimbMapSector,
    ShotScene::ClimbIntro,
    ShotScene::ClimbCard,
    ShotScene::ClimbCardMatch,
    ShotScene::ClimbBriefing,
    ShotScene::ClimbBriefingMatch,
    ShotScene::ClimbResult,
    ShotScene::EndlessResult,
    ShotScene::Training,
    ShotScene::DrillIntro,
    ShotScene::DrillIntroSplit,
    ShotScene::DrillIntroLanes,
    ShotScene::DrillIntroHandicap,
    ShotScene::DrillResult,
    ShotScene::DrillHandicapResult,
    ShotScene::ArcadeList,
    ShotScene::ArcadeResult,
    ShotScene::Results,
];

/// Running screens: their HUD text must stay on screen and clear of itself.
const RUNNING: &[ShotScene] = &[ShotScene::PracticeDuel, ShotScene::PracticeParty, ShotScene::Wells, ShotScene::Hole, ShotScene::HoleArrival, ShotScene::ClimbBoss, ShotScene::ClimbObstacles, ShotScene::ChallengeTargets, ShotScene::ChallengeRally, ShotScene::ChallengePower, ShotScene::ChallengeSplit, ShotScene::ChallengeSurvive, ShotScene::ChallengePrecision, ShotScene::ChallengeCurve, ShotScene::ChallengeWallBank, ShotScene::ChallengeBumperBank, ShotScene::Endless, ShotScene::DrillCatch, ShotScene::DrillFire, ShotScene::DrillSnap, ShotScene::DrillSplit, ShotScene::DrillLanes, ShotScene::DrillHandicap, ShotScene::ArcadeRun(ArcadeKind::Squeeze), ShotScene::ArcadeRun(ArcadeKind::PileUp), ShotScene::ArcadeRun(ArcadeKind::Juggler), ShotScene::ArcadeRun(ArcadeKind::Speedball), ShotScene::ArcadeRun(ArcadeKind::Pegs), ShotScene::ArcadeRun(ArcadeKind::Bullseye), ShotScene::ArcadeRun(ArcadeKind::Fog), ShotScene::ArcadeRun(ArcadeKind::Orbit)];

/// Phones to check: (dp wide, dp high, pixels per point).
const PHONES: &[(f32, f32, f32)] = &[(360.0, 800.0, 3.0), (412.0, 915.0, 2.625)];

fn check(scene: ShotScene, w: f32, h: f32, ppp: f32, problems: &mut Vec<String>) {
    check_rendered(&render(scene, w, h, ppp), scene, w, problems);
}

fn check_rendered(r: &Rendered, scene: ShotScene, w: f32, problems: &mut Vec<String>) {
    let at = format!("{scene:?} at {w} dp");
    for t in &r.texts {
        if t.rect.min.x < -0.5 || t.rect.max.x > w + 0.5 {
            problems.push(format!("{at}: {:?} runs off the screen ({:.1}..{:.1})", t.s, t.rect.min.x, t.rect.max.x));
        }
    }
    if !overlay(scene) {
        for (i, a) in r.texts.iter().enumerate() {
            for b in &r.texts[i + 1..] {
                if a.s == b.s {
                    continue; // the dark shadow under the same text
                }
                // A line box is taller than the letters in it: compare the middle
                // two thirds of each, so only visible overlap counts.
                let core = |r: egui::Rect| r.shrink2(egui::vec2(1.0, r.height() * 0.17));
                let (ra, rb) = (core(a.rect), core(b.rect));
                if ra.intersects(rb) {
                    problems.push(format!("{at}: {:?} {:?} overlaps {:?} {:?}", a.s, a.rect, b.s, b.rect));
                }
            }
        }
    }
    for (label, boxed, text) in &r.boxed {
        if text.min.x < boxed.min.x - 0.5 || text.max.x > boxed.max.x + 0.5 {
            problems.push(format!("{at}: button {label:?} text {text:?} spills out of {boxed:?}"));
        }
        // Other text must stay clear of the button: not run into it.
        if overlay(scene) {
            continue;
        }
        for t in &r.texts {
            let core = t.rect.shrink2(egui::vec2(1.0, t.rect.height() * 0.17));
            let inside = t.rect.min.x >= boxed.min.x - 1.0 && t.rect.max.x <= boxed.max.x + 1.0 && t.rect.min.y >= boxed.min.y - 4.0 && t.rect.max.y <= boxed.max.y + 4.0;
            if !inside && core.intersects(boxed.shrink(1.0)) {
                problems.push(format!("{at}: {:?} {:?} runs into the {label:?} button {boxed:?}", t.s, t.rect));
            }
        }
    }
}

/// The host lobby once "Protect this room" was refused (a demo room has no
/// network of its own): the strip with the reason sits between the bots row
/// and the player list, its text clear of everything, at each phone size.
#[test]
fn the_host_lobbys_protection_strip_fits_a_phone() {
    use super::screens::lobby::{LobbyAction, LobbyScreen};
    use super::screens::Transition;
    let mut problems = Vec::new();
    for &(w, h, ppp) in PHONES.iter().chain(&[(320.0, 640.0, 2.0)]) {
        let r = render_staged(ShotScene::Lobby, w, h, ppp, 1.0, |p| {
            p.engine.with_screen::<LobbyScreen>(|l, ctx| {
                l.act(LobbyAction::ChooseBackup(1), ctx);
                Transition::None
            });
        });
        check_rendered(&r, ShotScene::Lobby, w, &mut problems);
        let at = format!("the refused host lobby at {w} dp");
        let p = r
            .probe
            .as_ref()
            .expect("the host lobby leaves its layout probe");
        let bots = p.bots.as_ref().expect("the host has a bots row").row;
        if p.strip.height() < 40.0
            || p.strip.min.y < bots.max.y
            || p.strip.max.y > p.list_view.min.y
            || p.strip.min.x < 0.0
            || p.strip.max.x > w
        {
            problems.push(format!(
                "{at}: the strip {:?} is not between the bots row {bots:?} and the list {:?}",
                p.strip, p.list_view
            ));
        }
        for want in [
            "Can't protect this room",
            "Only a room this phone hosts on its Wi-Fi can be protected.",
        ] {
            if !r.texts.iter().any(|t| {
                t.s.starts_with(want.trim_end_matches('.')) && p.strip.contains_rect(t.visible)
            }) {
                problems.push(format!(
                    "{at}: no {want:?} inside the strip {:?} among {:?}",
                    p.strip,
                    r.texts.iter().map(|t| &t.s).collect::<Vec<_>>()
                ));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "layout problems:\n{}",
        problems.join("\n")
    );
}

/// The host lobby with the test setting "Show Protect this room (test)" off
/// (the default) has no "Protect this room" button and no gap where it was;
/// with it on the button is there, on the screen and clear of the list.
#[test]
fn the_host_lobby_shows_protect_this_room_only_behind_the_test_setting() {
    let mut problems = Vec::new();
    for &(w, h, ppp) in PHONES.iter().chain(&[(320.0, 640.0, 2.0)]) {
        for on in [false, true] {
            let r = render_staged(ShotScene::Lobby, w, h, ppp, 1.0, |p| {
                assert!(!p.engine.profile.show_protect, "off by default");
                p.engine.profile.show_protect = on;
            });
            if w >= 360.0 {
                check_rendered(&r, ShotScene::Lobby, w, &mut problems);
            }
            let at = format!("the host lobby at {w} dp, setting {}", if on { "on" } else { "off" });
            let p = r.probe.as_ref().expect("the host lobby leaves its layout probe");
            let shown = r.boxed.iter().any(|(label, ..)| label == "Protect this room");
            if on {
                if !shown || p.strip.width() <= 0.0 || p.strip.min.x < 0.0 || p.strip.max.x > w || p.strip.max.y > p.list_view.min.y + 40.0 {
                    problems.push(format!("{at}: the button is missing or misplaced (shown {shown}, pill {:?})", p.strip));
                }
            } else if shown || p.strip.width() > 0.0 || p.strip.height() > 0.0 {
                problems.push(format!("{at}: a Protect button or empty slot is there (shown {shown}, slot {:?})", p.strip));
            }
        }
    }
    assert!(problems.is_empty(), "layout problems:\n{}", problems.join("\n"));
}

#[test]
fn no_screen_runs_off_the_edge_or_over_itself_on_a_phone() {
    let mut problems = Vec::new();
    for &(w, h, ppp) in PHONES {
        for &scene in SCREENS.iter().chain(RUNNING) {
            check(scene, w, h, ppp, &mut problems);
        }
    }
    assert!(problems.is_empty(), "layout problems:\n{}", problems.join("\n"));
}

/// The host lobby on the reference phone: Back, the title and the mode pill each have
/// their own space; the room code stays left of the QR; "Bluetooth" is shown
/// in full and clear of its switch.
#[test]
fn the_host_lobby_header_and_room_code_card_do_not_collide() {
    for &(w, h, ppp) in PHONES.iter().chain(&[(320.0, 640.0, 2.0), (450.0, 900.0, 2.0)]) {
        for scene in [ShotScene::Lobby, ShotScene::LobbyBt] {
            let r = render(scene, w, h, ppp);
            let p = r.probe.expect("the host lobby leaves its layout probe");
            let at = format!("{scene:?} at {w} dp");
            assert!(!p.back.intersects(p.title), "{at}: Back {:?} overlaps the title {:?}", p.back, p.title);
            assert!(!p.title.intersects(p.pill), "{at}: the title {:?} overlaps the mode pill {:?}", p.title, p.pill);
            assert!(!p.code.intersects(p.qr), "{at}: the room code {:?} runs under the QR {:?}", p.code, p.qr);
            assert!(p.title.min.x >= 0.0 && p.pill.max.x <= w, "{at}: header on screen");
            if scene == ShotScene::LobbyBt {
                assert!(!p.bt_text.intersects(p.qr), "{at}: the Bluetooth line {:?} runs under the QR {:?}", p.bt_text, p.qr);
                // The switch's track is 48 wide, centred in its rect.
                let track = egui::Rect::from_center_size(p.bt_control.center(), egui::vec2(48.0, 28.0));
                assert!(!p.bt_text.intersects(track), "{at}: the Bluetooth line {:?} overlaps its switch {track:?}", p.bt_text);
                let label = r.texts.iter().find(|t| t.s.starts_with("Bluetooth")).expect("a Bluetooth label");
                assert!(!label.s.contains('…'), "{at}: the Bluetooth label is cut: {:?}", label.s);
            }
        }
    }
}

/// The sizing helpers themselves: a label that is too wide comes down in size
/// and spacing until it fits, and "Bluetooth" is always one of the wordings
/// that fits.
#[test]
fn fit_helpers_shrink_to_the_room_they_are_given() {
    let ctx = egui::Context::default();
    super::theme::install(&ctx);
    ctx.begin_pass(egui::RawInput::default());
    let p = ctx.layer_painter(egui::LayerId::background());
    for w in [60.0, 90.0, 140.0, 200.0, 328.0] {
        let r = widgets::spaced_fit(&p, egui::Pos2::new(180.0, 20.0), "INVITE CONTACTS", super::theme::ui_bold, 16.0, 11.0, 1.6, egui::Color32::WHITE, w);
        // Down to its smallest size it may still be too wide; then it is cut.
        assert!(r.width() <= w + 0.5, "spaced_fit({w}) gave {:?}", r);
    }
    let f = widgets::fit_choice(&p, &["Bluetooth · Let phones nearby join without Wi-Fi", "Bluetooth"], super::theme::body(12.5), 70.0);
    assert_eq!(f, "Bluetooth");
    let _ = ctx.end_pass();
}

/// The results podium on the reference phone: "1ST" / "2ND" / "3RD" and each "N pts"
/// never share a spot, at rest and while the podium rises (its first 0.7 s),
/// which is when "3RD" and "0 pts" were seen on top of each other.
#[test]
fn the_podium_places_and_points_stay_apart_while_it_rises() {
    let mut problems = Vec::new();
    for &(w, h, ppp) in PHONES.iter().chain(&[(320.0, 640.0, 2.0)]) {
        for step in 0..=15 {
            let at_s = step as f32 * 0.05;
            let r = render_results_at(ShotScene::Results, w, h, ppp, at_s);
            let places: Vec<&Text> = r.texts.iter().filter(|t| matches!(t.s.as_str(), "1ST" | "2ND" | "3RD")).collect();
            assert_eq!(places.len(), 3, "{w} dp at {at_s} s: the three place labels are drawn: {:?}", r.texts.iter().map(|t| &t.s).collect::<Vec<_>>());
            for place in places {
                let core = |r: egui::Rect| r.shrink2(egui::vec2(1.0, r.height() * 0.17));
                for other in r.texts.iter().filter(|o| o.s != place.s) {
                    if core(place.visible).intersects(core(other.visible)) && other.visible.width() > 0.0 && other.visible.height() > 0.0 {
                        problems.push(format!("{w} dp at {at_s:.2} s: {:?} {:?} overlaps {:?} {:?}", place.s, place.visible, other.s, other.visible));
                    }
                }
            }
        }
    }
    assert!(problems.is_empty(), "podium problems:\n{}", problems.join("\n"));
}

/// Solo > Quick Match: the touch hint ("Two thumbs make the band...") is wider
/// than a 360 dp phone on one line, so it wraps. The desktop scene never shows
/// the touch wording, so lay it out here: every line inside the screen with a
/// margin, centred, and no more than two lines.
#[test]
fn the_quick_match_touch_hint_wraps_inside_a_phone_screen() {
    use super::screens::practice_setup::{hint_text, hint_width};
    let ctx = egui::Context::default();
    super::theme::install(&ctx);
    ctx.begin_pass(egui::RawInput::default());
    let p = ctx.layer_painter(egui::LayerId::background());
    let one_line = p.layout_no_wrap(hint_text(true).to_string(), super::theme::body(13.0), egui::Color32::WHITE).size().x;
    assert!(one_line > 330.0, "the hint is long ({one_line:.0} wide): on one line it would clip a 360 dp phone");
    for w in [320.0, 360.0, 412.0] {
        for touch in [true, false] {
            let mut job = egui::text::LayoutJob::simple(hint_text(touch).to_string(), super::theme::body(13.0), egui::Color32::WHITE, hint_width(w));
            job.halign = egui::Align::Center;
            let g = p.layout_job(job);
            let rect = g.rect.translate(egui::vec2(w * 0.5, 0.0));
            assert!(rect.min.x >= 16.0 && rect.max.x <= w - 16.0, "{w} dp, touch {touch}: hint {rect:?} must sit inside the screen");
            assert!(g.rows.len() <= 2, "{w} dp, touch {touch}: {} lines", g.rows.len());
        }
    }
}

/// The lobby's "Invite contacts" sheet with the Connect button (and its pairing
/// steps) at 320, 360 and 412 dp: every button is whole on screen, tall enough to
/// tap, clear of the other buttons, and no text runs into a button.
#[test]
fn the_invite_sheet_connect_button_and_pairing_steps_fit_a_phone() {
    let scenes = [ShotScene::InviteSheetConnect, ShotScene::InviteSheetPairing, ShotScene::InviteSheetCode, ShotScene::InviteSheetFailed];
    for (w, h, ppp) in [(320.0, 640.0, 2.0), (360.0, 800.0, 3.0), (412.0, 915.0, 2.625)] {
        for scene in scenes {
            let r = render(scene, w, h, ppp);
            let at = format!("{scene:?} at {w} dp");
            // The audit holds every frame since the sheet opened (it rises over
            // 0.25 s): the last record of each button is where it ended up.
            let mut sheet_buttons: Vec<&(String, egui::Rect, egui::Rect)> = Vec::new();
            for b in r.boxed.iter().filter(|(l, ..)| matches!(l.as_str(), "Connect contacts" | "Share invite link" | "Open My Signet" | "Open web My Signet" | "Continue" | "Cancel" | "Try again")) {
                sheet_buttons.retain(|x| x.0 != b.0);
                sheet_buttons.push(b);
            }
            let want = match scene {
                ShotScene::InviteSheetConnect => vec!["Connect contacts"],
                ShotScene::InviteSheetPairing => vec!["Cancel"],
                ShotScene::InviteSheetCode => vec!["Continue", "Cancel"],
                _ => vec!["Try again", "Cancel"],
            };
            for name in &want {
                assert!(sheet_buttons.iter().any(|(l, ..)| l == name), "{at}: no {name:?} button among {:?}", r.boxed.iter().map(|b| &b.0).collect::<Vec<_>>());
            }
            if scene == ShotScene::InviteSheetPairing {
                assert!(sheet_buttons.iter().any(|(l, ..)| l.starts_with("Open")), "{at}: no Open My Signet button");
            }
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
            for (i, (label, b, text)) in sheet_buttons.iter().enumerate() {
                assert!(screen.contains_rect(*b), "{at}: {label:?} {b:?} is not whole on screen");
                assert!(b.height() >= 44.0 && b.width() >= 120.0, "{at}: {label:?} {b:?} is too small to tap");
                assert!(text.min.x >= b.min.x - 0.5 && text.max.x <= b.max.x + 0.5, "{at}: {label:?} text spills out");
                for (l2, b2, _) in &sheet_buttons[i + 1..] {
                    assert!(!b.intersects(*b2), "{at}: {label:?} {b:?} overlaps {l2:?} {b2:?}");
                }
                // The sheet's own lines (the lobby shows through behind it).
                for t in r.texts.iter().filter(|t| ["Connect your", "Connect My Signet", "Nobody yet", "Approve in", "My Signet opens", "Scan the code", "Type this", "Press Continue", "Couldn't connect", "No answer", "Fetching"].iter().any(|p| t.s.starts_with(p))) {
                    let core = t.rect.shrink2(egui::vec2(1.0, t.rect.height() * 0.17));
                    assert!(!core.intersects(b.shrink(1.0)), "{at}: {:?} {:?} runs into {label:?} {b:?}", t.s, t.rect);
                    assert!(t.rect.min.x >= -0.5 && t.rect.max.x <= w + 0.5, "{at}: {:?} off screen", t.s);
                }
            }
        }
    }
}

#[test]
fn friend_selection_and_sharing_buttons_stay_visible_on_small_phones() {
    for (w, h, ppp) in [(320.0, 640.0, 2.0), (360.0, 800.0, 3.0), (412.0, 915.0, 2.625)] {
        for (scene, play, share) in [
            (ShotScene::FriendsList, "Play with 0 friends", "Share game with someone new"),
            (ShotScene::InviteSheet, "Invite 0 friends", "Share code or download"),
        ] {
            let r = render(scene, w, h, ppp);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
            let button = |name: &str| r.boxed.iter().rev().find(|(label, ..)| label == name)
                .unwrap_or_else(|| panic!("{scene:?} at {w}: missing {name}"));
            let (_, primary, _) = button(play);
            let (_, secondary, _) = button(share);
            assert!(!primary.intersects(*secondary));
            for name in [play, share] {
                let (_, rect, text) = button(name);
                assert!(screen.contains_rect(*rect), "{scene:?} at {w}: {name} is off screen: {rect:?}");
                assert!(rect.height() >= 42.0);
                assert!(text.min.x >= rect.min.x - 0.5 && text.max.x <= rect.max.x + 0.5,
                    "{scene:?} at {w}: {name} text spills outside its button");
            }
        }
    }
}

#[test]
fn profile_status_request_can_be_reopened_or_cancelled_on_small_phones() {
    use super::screens::settings::{SettingsAction, SettingsScreen};
    for (w, h, ppp) in [(320.0, 640.0, 2.0), (360.0, 800.0, 3.0), (412.0, 915.0, 2.625)] {
        for cancelled in [false, true] {
            let rendered = render_staged(ShotScene::Settings, w, h, ppp, 1.0, |prepared| {
                let engine = &mut prepared.engine;
                assert!(engine.online.persona().is_some());
                engine.with_screen::<SettingsScreen>(|screen, ctx| screen.act(SettingsAction::CheckPublicProfile, ctx));
                // Deliver the asynchronous OpenSigner event through a normal frame.
                let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
                loop {
                    widgets::audit::take();
                    engine.frame(1.0 / 60.0, twang_core::Vec2::new(w, h), ppp, egui::RawInput::default());
                    if widgets::audit::take().iter().any(|(label, ..)| label == "Open My Signet") { break; }
                    assert!(std::time::Instant::now() < until, "no pending-request controls");
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                if cancelled {
                    engine.with_screen::<SettingsScreen>(|screen, ctx| screen.act(SettingsAction::CancelPublicProfile, ctx));
                }
            });
            let has = |label: &str| rendered.boxed.iter().any(|(name, ..)| name == label);
            assert_eq!(has("Cancel"), !cancelled);
            assert_eq!(has("Open My Signet"), !cancelled);
            assert_eq!(has("Check status"), cancelled);
            for (label, button, text) in &rendered.boxed {
                if ["Cancel", "Open My Signet", "Check status"].contains(&label.as_str()) {
                    assert!(button.height() >= 43.5 && button.min.y >= 0.0 && button.max.y <= h, "{w}x{h}: {label} off screen");
                    assert!(text.min.x >= button.min.x - 0.5 && text.max.x <= button.max.x + 0.5);
                }
            }
        }
    }
}

#[test]
fn the_touch_log_button_fits_small_phones() {
    for (w, h, ppp) in [(320.0, 640.0, 2.0), (360.0, 800.0, 3.0), (412.0, 915.0, 2.625)] {
        let rendered = render_staged(ShotScene::Settings, w, h, ppp, 1.0, |_| {});
        let (_, button, text) = rendered.boxed.iter().rev().find(|(name, ..)| name == "Copy touch log").expect("touch log button");
        assert!(button.min.y >= 0.0 && button.max.y <= h, "{w} dp: Copy touch log is off screen");
        assert!(button.height() >= 43.5, "{w} dp: Copy touch log is too short to tap");
        assert!(text.min.x >= button.min.x - 0.5 && text.max.x <= button.max.x + 0.5, "{w} dp: Copy touch log text overflows");
    }
}

#[test]
fn saved_colour_management_controls_fit_small_phones() {
    use super::screens::settings::{SettingsAction, SettingsScreen};
    use super::screens::Transition;
    for (w, h, ppp) in [(320.0, 640.0, 2.0), (360.0, 800.0, 3.0), (412.0, 915.0, 2.625)] {
        for confirming in [false, true] {
            let rendered = render_staged(ShotScene::Settings, w, h, ppp, 1.0, |prepared| {
                prepared.engine.profile.saved_styles = vec![crate::render::color::Style::two([255, 140, 60], [150, 120, 255]).clamped()];
                prepared.engine.router.apply(Transition::To(Box::new(SettingsScreen::at_saved_colours())));
                if confirming {
                    prepared.engine.with_screen::<SettingsScreen>(|screen, ctx| screen.act(SettingsAction::AskRemoveSaved(0), ctx));
                }
            });
            let labels: &[&str] = if confirming { &["Remove", "Keep"] } else { &["Wear", "Edit", "Remove"] };
            for label in labels {
                let (_, button, text) = rendered.boxed.iter().rev().find(|(name, ..)| name == label).expect("saved-colour control");
                assert!(button.min.y >= 0.0 && button.max.y <= h, "{w} dp: {label} is off screen");
                assert!(button.height() >= 43.5, "{w} dp: {label} is too short to tap");
                assert!(text.min.x >= button.min.x - 0.5 && text.max.x <= button.max.x + 0.5, "{w} dp: {label} text overflows");
            }
        }
    }
}

#[test]
fn invitations_can_be_viewed_and_confirmed_over_solo_on_small_phones() {
    use super::screens::solo_game::SoloGameScreen;
    use super::screens::Transition;
    for (w, h, ppp) in [(320.0, 640.0, 2.0), (360.0, 800.0, 3.0), (412.0, 915.0, 2.625)] {
        for reviewing in [false, true] {
            let rendered = render_staged(ShotScene::InviteToast, w, h, ppp, 1.0, |prepared| {
                let engine = &mut prepared.engine;
                let game = SoloGameScreen::climb(1, "Player", engine.profile.style, 10, twang_core::Tunables::default(), &engine.opts);
                engine.router.apply(Transition::To(Box::new(game)));
                if reviewing {
                    let id = engine.online.invites()[0].id.clone();
                    engine.review_invite(&id);
                }
            });
            let labels: &[&str] = if reviewing { &["Join", "Not now"] } else { &["View"] };
            for label in labels {
                let (_, button, text) = rendered.boxed.iter().rev().find(|(name, ..)| name == label).expect("invite control");
                assert!(button.min.y >= 0.0 && button.max.y <= h);
                assert!(text.min.x >= button.min.x - 0.5 && text.max.x <= button.max.x + 0.5, "{w} dp: {label} text overflows");
            }
        }
    }
}

/// Settings with a long relay list (the three defaults plus a dozen of the player's
/// own): the end of the RELAYS card, with the "Add a relay" row, Add, Paste and
/// Restore defaults, stays on screen, whole and apart, at 320, 360 and 412 dp.
#[test]
fn the_relays_card_with_a_long_list_and_the_add_row_fits_a_phone() {
    for (w, h, ppp) in [(320.0, 640.0, 2.0), (360.0, 800.0, 3.0), (412.0, 915.0, 2.625)] {
        let r = render(ShotScene::SettingsRelays, w, h, ppp);
        let at = format!("SettingsRelays at {w} dp");
        // The audit holds every frame (the page scrolls into place over the first ones).
        let mut buttons: Vec<&(String, egui::Rect, egui::Rect)> = Vec::new();
        for b in r.boxed.iter().filter(|(l, ..)| matches!(l.as_str(), "Add" | "Paste" | "Restore defaults")) {
            buttons.retain(|x| x.0 != b.0);
            buttons.push(b);
        }
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
        for want in ["Add", "Paste", "Restore defaults"] {
            assert!(buttons.iter().any(|b| b.0 == want), "{at}: no {want:?} button");
        }
        for (i, (label, b, text)) in buttons.iter().enumerate() {
            assert!(screen.contains_rect(*b), "{at}: {label:?} {b:?} is not whole on screen");
            assert!(b.height() >= 40.0 && b.width() >= 60.0, "{at}: {label:?} {b:?} is too small to tap");
            assert!(text.min.x >= b.min.x - 0.5 && text.max.x <= b.max.x + 0.5, "{at}: {label:?} text spills out of {b:?}");
            for (l2, b2, _) in &buttons[i + 1..] {
                assert!(!b.intersects(*b2), "{at}: {label:?} {b:?} overlaps {l2:?} {b2:?}");
            }
        }
        // Add sits on the field's row, above Restore defaults / Paste.
        let get = |n: &str| buttons.iter().find(|b| b.0 == n).unwrap().1;
        assert!(get("Add").max.y <= get("Restore defaults").min.y, "{at}: the Add row is above Restore defaults");
        // Relay addresses are cut to fit, never run off the screen.
        for t in &r.texts {
            assert!(t.rect.min.x >= -0.5 && t.rect.max.x <= w + 0.5, "{at}: {:?} off screen", t.s);
        }
        // The version footer sits below the card, clear of Restore defaults and Paste
        // (it was once drawn over them at the end of the scroll).
        let version = r.texts.iter().rfind(|t| t.s.starts_with("Twang Thang v")).unwrap_or_else(|| panic!("{at}: no version footer"));
        for (label, b, _) in &buttons {
            assert!(!version.rect.intersects(*b), "{at}: the version footer {:?} runs over {label:?} {b:?}", version.rect);
        }
        assert!(version.rect.min.y >= get("Restore defaults").max.y, "{at}: the footer is below the buttons");
    }
}

/// Each relay row in the RELAYS card (health dot, address, up, down, remove) at
/// 320, 360 and 412 dp: every part is whole on screen and a tappable size, none
/// overlaps another, the address stops short of the arrows, and the top row's up
/// and the bottom row's down are drawn (disabled) in the same places as the rest.
#[test]
fn each_relay_row_has_room_for_its_dot_address_arrows_and_remove() {
    for (w, h, ppp) in [(320.0, 640.0, 2.0), (360.0, 800.0, 3.0), (412.0, 915.0, 2.625)] {
        let r = render(ShotScene::SettingsRelays, w, h, ppp);
        let at = format!("SettingsRelays at {w} dp");
        // The page scrolls into place over the first frames: the last frame's boxes count.
        let mut parts: Vec<&(String, egui::Rect, egui::Rect)> = Vec::new();
        for b in r.boxed.iter().filter(|(l, ..)| l.starts_with("relay ")) {
            parts.retain(|x| x.0 != b.0);
            parts.push(b);
        }
        let get = |i: usize, what: &str| parts.iter().find(|b| b.0 == format!("relay {i} {what}")).map(|b| (b.1, b.2));
        let rows: Vec<usize> = (0..40).take_while(|i| get(*i, "dot").is_some()).collect();
        assert!(rows.len() >= 15, "{at}: the three defaults and a dozen more are listed ({} rows)", rows.len());
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
        let mut seen_rows = 0;
        for i in rows {
            let (dot, _) = get(i, "dot").unwrap();
            let (text_box, text) = get(i, "text").unwrap_or_else(|| panic!("{at}: row {i} has no address"));
            let (up, up_glyph) = get(i, "up").unwrap_or_else(|| panic!("{at}: row {i} has no up arrow"));
            let (down, down_glyph) = get(i, "down").unwrap_or_else(|| panic!("{at}: row {i} has no down arrow"));
            let (rm, rm_glyph) = get(i, "remove").unwrap_or_else(|| panic!("{at}: row {i} has no remove"));
            // Rows scrolled out of the visible region are skipped; the rest must be whole.
            if !screen.contains_rect(dot) || !screen.contains_rect(rm) {
                continue;
            }
            seen_rows += 1;
            let who = format!("{at}: relay row {i}");
            let targets = [("dot", dot), ("up", up), ("down", down), ("remove", rm)];
            for (j, (n1, r1)) in targets.iter().enumerate() {
                assert!(screen.contains_rect(*r1), "{who}: {n1} {r1:?} is not whole on screen");
                assert!(r1.width() >= 32.0 && r1.height() >= 32.0, "{who}: {n1} {r1:?} is too small to tap");
                for (n2, r2) in &targets[j + 1..] {
                    assert!(!r1.intersects(*r2), "{who}: {n1} {r1:?} overlaps {n2} {r2:?}");
                }
            }
            for (n, glyph, boxed) in [("up", up_glyph, up), ("down", down_glyph, down), ("remove", rm_glyph, rm)] {
                assert!(boxed.contains_rect(glyph), "{who}: the {n} glyph {glyph:?} spills out of {boxed:?}");
            }
            assert!(text.min.x >= dot.max.x - 0.5, "{who}: the address {text:?} starts inside the dot {dot:?}");
            assert!(text.max.x <= up.min.x + 0.5, "{who}: the address {text:?} runs under the up arrow {up:?}");
            assert!(text.max.x <= text_box.max.x + 0.5 && text_box.max.x <= up.min.x, "{who}: the address box {text_box:?}");
            // Same columns on every row.
            let (up0, _) = get(0, "up").unwrap();
            assert!((up.min.x - up0.min.x).abs() < 0.5, "{who}: the arrows line up with the first row's");
        }
        assert!(seen_rows >= 3, "{at}: at least a few relay rows were on screen ({seen_rows})");
    }
}

/// The lobby with five seats (long names, x0.5 .. x1.5, two ready) at 320, 360 and
/// 412 dp: every seat shows its handicap next to its name, only my seat has the -/+
/// buttons, and the name, the handicap, the buttons, READY and the kick buttons
/// each have their own room inside the row.
#[test]
fn the_lobby_seat_rows_show_every_handicap_and_fit_a_phone() {
    for (w, h, ppp) in [(320.0, 800.0, 2.0), (360.0, 800.0, 3.0), (412.0, 915.0, 2.625)] {
        let r = render(ShotScene::LobbyHandicap, w, h, ppp);
        let p = r.probe.expect("the lobby leaves its layout probe");
        let at = format!("LobbyHandicap at {w} dp");
        assert_eq!(p.seats.len(), 5, "{at}: five seats");
        for want in ["\u{d7}0.5", "\u{d7}1.5", "\u{d7}1.0", "\u{d7}1.2"] {
            assert!(r.texts.iter().any(|t| t.s == want), "{at}: no {want:?} among {:?}", r.texts.iter().map(|t| &t.s).collect::<Vec<_>>());
        }
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
        for (i, s) in p.seats.iter().enumerate() {
            let who = format!("{at}: seat {i} ({})", s.slot);
            assert!(s.row.min.x >= 0.0 && s.row.max.x <= w, "{who}: row on screen");
            // The name, then the handicap, then " you", all before the right-hand parts.
            assert!(!s.name.intersects(s.handicap), "{who}: name {:?} overlaps handicap {:?}", s.name, s.handicap);
            assert!(s.handicap.min.x >= s.name.max.x, "{who}: the handicap {:?} sits after the name {:?}", s.handicap, s.name);
            for (label, rect) in [("name", s.name), ("handicap", s.handicap), ("you", s.you)] {
                if rect != egui::Rect::NOTHING {
                    assert!(rect.max.x <= s.name_right + 0.5, "{who}: {label} {rect:?} runs past {}", s.name_right);
                    assert!(rect.min.x >= s.row.min.x && screen.contains_rect(rect), "{who}: {label} {rect:?} off the row/screen");
                }
            }
            if s.you != egui::Rect::NOTHING {
                assert!(!s.you.intersects(s.handicap), "{who}: you/handicap");
            }
            // Right-hand parts: whole inside the row, right of the name area, apart from each other.
            let parts: Vec<(&str, egui::Rect)> = [("minus", s.minus), ("plus", s.plus), ("ready", s.ready), ("kick", s.kick)].into_iter().filter_map(|(l, r)| r.map(|r| (l, r))).collect();
            for (j, (label, rect)) in parts.iter().enumerate() {
                assert!(s.row.contains_rect(*rect), "{who}: {label} {rect:?} outside the row {:?}", s.row);
                assert!(rect.min.x >= s.name_right - 0.5, "{who}: {label} {rect:?} inside the name area (ends {})", s.name_right);
                for (l2, r2) in &parts[j + 1..] {
                    assert!(!rect.intersects(*r2), "{who}: {label} {rect:?} overlaps {l2} {r2:?}");
                }
            }
            if i == 0 {
                let (minus, plus) = (s.minus.expect("my seat has -"), s.plus.expect("my seat has +"));
                assert!(minus.width() >= 32.0 && minus.height() >= 32.0 && plus.width() >= 32.0 && plus.height() >= 32.0, "{who}: -/+ are thumb sized: {minus:?} {plus:?}");
                assert!(s.row.height() >= 40.0);
                assert!(s.kick.is_none(), "{who}: no kick on my own seat");
            } else {
                assert!(s.minus.is_none() && s.plus.is_none(), "{who}: only my seat has -/+");
            }
        }
        // The name is never cut to nothing: a letter and the ellipsis at least.
        for s in &p.seats {
            assert!(s.name.width() >= 12.0, "{at}: slot {} name {:?} is gone", s.slot, s.name);
        }
    }
}

/// A joiner's own seat is the tightest: -/+ plus the link label, signal bars and "NNN ms",
/// and READY. At 320, 360 and 412 dp the geometry still leaves the name room, and the
/// parts do not overlap.
#[test]
fn a_joiners_own_seat_row_keeps_room_for_the_name_at_phone_widths() {
    use super::screens::lobby::{seat_geometry, SeatKind, STEP_BTN};
    use twang_session::proto::LinkKind;
    let ctx = egui::Context::default();
    super::theme::install(&ctx);
    ctx.begin_pass(egui::RawInput::default());
    let p = ctx.layer_painter(egui::LayerId::background());
    for w in [320.0f32, 360.0, 412.0] {
        let r = egui::Rect::from_min_size(egui::pos2(16.0, 300.0), egui::vec2(w - 32.0, 48.0));
        for (link, ready, rtt) in [(LinkKind::Relayed, true, Some(999)), (LinkKind::Direct, true, Some(999)), (LinkKind::Lan, true, Some(12)), (LinkKind::Direct, false, None), (LinkKind::Bluetooth, true, Some(250))] {
            let g = seat_geometry(&p, r, SeatKind { me: true, host: false, link, ready, rtt_ms: rtt });
            let at = format!("{w} dp {link:?} ready {ready} rtt {rtt:?}");
            let (minus, plus) = g.stepper.expect("-/+");
            assert!(minus.width() == STEP_BTN && !minus.intersects(plus), "{at}");
            assert!(r.contains_rect(minus) && r.contains_rect(plus), "{at}: buttons inside the row");
            assert!(plus.max.x <= r.max.x - 14.0 + 0.5, "{at}: right margin");
            assert!(g.bars_right <= minus.min.x, "{at}: bars clear of -");
            assert!(g.ready.is_none(), "{at}: my own READY is the big button, not a pill");
            // 50 for the orb, then at least room for "Ja…" and "x1.0": the handicap and a few letters of the name.
            let room = g.name_right - (r.min.x + 50.0);
            assert!(room >= 60.0, "{at}: only {room:.0} left for the name, its mark and the handicap");
        }
        // Another seat, READY, seen by the host (with its kick button): the tightest of those.
        for (host, link, rtt) in [(true, LinkKind::Relayed, Some(999)), (true, LinkKind::Direct, Some(999)), (false, LinkKind::Direct, Some(999)), (true, LinkKind::Bluetooth, Some(250))] {
            let g = seat_geometry(&p, r, SeatKind { me: false, host, link, ready: true, rtt_ms: rtt });
            let at = format!("{w} dp other seat, host view {host}, {link:?}");
            let rd = g.ready.expect("READY pill");
            assert!(rd.max.x <= g.label_right && g.name_right <= rd.min.x, "{at}: READY {rd:?} between the name and the link label");
            if let Some(k) = g.kick {
                assert!(k.min.x >= g.label_right, "{at}: kick {k:?} right of the link label");
            }
            let room = g.name_right - (r.min.x + 50.0);
            assert!(room >= 50.0, "{at}: only {room:.0} left for the name, its mark and the handicap");
        }
    }
    let _ = ctx.end_pass();
}

/// Results show each player's handicap, small, in its own spot clear of the name and the
/// GOALS column, at 320, 360 and 412 dp.
#[test]
fn the_results_table_shows_each_players_handicap_clear_of_the_name_and_goals() {
    for (w, h, ppp) in [(320.0, 640.0, 2.0), (360.0, 800.0, 3.0), (412.0, 915.0, 2.625)] {
        let r = render(ShotScene::Results, w, h, ppp);
        let at = format!("Results at {w} dp");
        // The profile's x1.2 is mine; the bots play at x1.0.
        let mine: Vec<&Text> = r.texts.iter().filter(|t| t.s == "\u{d7}1.2").collect();
        let bots: Vec<&Text> = r.texts.iter().filter(|t| t.s == "\u{d7}1.0").collect();
        assert_eq!(mine.len(), 1, "{at}: my handicap once: {:?}", r.texts.iter().map(|t| &t.s).collect::<Vec<_>>());
        assert!(!bots.is_empty(), "{at}: the bots' x1.0");
        // Small: smaller than the names (14 pt) and the stat numbers.
        for t in mine.iter().chain(&bots) {
            assert!(t.rect.height() < 16.0, "{at}: {:?} is small", t.rect);
            assert!(t.rect.min.x >= 0.0 && t.rect.max.x <= w, "{at}: on screen");
        }
    }
}

/// Quick match shows your handicap, read-only, with the note that it is changed in a
/// lobby, inside the screen at 320, 360 and 412 dp.
#[test]
fn quick_match_shows_my_handicap_read_only_and_where_to_change_it() {
    for (w, h, ppp) in [(320.0, 640.0, 2.0), (360.0, 800.0, 3.0), (412.0, 915.0, 2.625)] {
        let r = render(ShotScene::Setup, w, h, ppp);
        let at = format!("Setup at {w} dp");
        let line = r.texts.iter().find(|t| t.s.contains("\u{d7}1.2")).unwrap_or_else(|| panic!("{at}: no handicap line in {:?}", r.texts.iter().map(|t| &t.s).collect::<Vec<_>>()));
        assert!(line.s.contains("change in lobby"), "{at}: {:?}", line.s);
        assert!(line.rect.min.x >= 16.0 && line.rect.max.x <= w - 16.0, "{at}: {:?} inside the screen", line.rect);
        assert!(line.rect.max.y <= h, "{at}: on screen");
        // No button on it: it is read-only.
        assert!(!r.boxed.iter().any(|(l, ..)| l.contains("andicap")), "{at}: handicap is not a button here");
    }
}

#[test]
fn custom_match_controls_fit_phone_widths_and_keep_start_visible() {
    use super::screens::practice_setup::{PracticeSetupScreen, SetupAction};
    for (w, h, ppp) in [(320.0, 480.0, 2.0), (320.0, 640.0, 2.0), (360.0, 800.0, 3.0), (412.0, 915.0, 2.625)] {
        let r = render_staged(ShotScene::Setup, w, h, ppp, 1.0, |p| {
            p.engine.with_screen::<PracticeSetupScreen>(|s, _| s.act(SetupAction::Custom));
        });
        let mut problems = Vec::new();
        check_rendered(&r, ShotScene::Setup, w, &mut problems);
        assert!(problems.is_empty(), "{w}x{h}: {}", problems.join("\n"));
        let start = r.boxed.iter().find(|b| b.0 == "Start custom match").expect("custom Start is present").1;
        assert!(start.max.y <= h && start.min.x >= 16.0 && start.max.x <= w - 16.0);
    }
}

/// Phones narrower and shorter than the usual two, for the screens that must fit
/// a 320 dp wide, 640 dp high handset.
const SMALL_PHONES: &[(f32, f32, f32)] = &[(320.0, 640.0, 2.0), (360.0, 640.0, 3.0), (360.0, 800.0, 3.0), (412.0, 915.0, 2.625)];

/// The Training list shows The Academy and all six drills at once, whatever the
/// phone: every row inside the screen, none over another, the title above them,
/// no text over text or running into a button.
#[test]
fn the_training_list_fits_all_its_rows_at_320_360_and_412_dp() {
    let labels = ["Academy", "Catch", "Fire", "Snap control", "Split", "Lanes", "Handicap"];
    let mut problems = Vec::new();
    for &(w, h, ppp) in SMALL_PHONES {
        check(ShotScene::Training, w, h, ppp, &mut problems);
        let r = render(ShotScene::Training, w, h, ppp);
        let at = format!("Training at {w}x{h} dp");
        let rows: Vec<egui::Rect> = labels.iter().map(|l| r.boxed.iter().find(|b| b.0 == *l).unwrap_or_else(|| panic!("{at}: no {l:?} row")).1).collect();
        let title = r.texts.iter().find(|t| t.s.starts_with("Short drills")).map(|t| t.rect).expect("the subtitle under the title");
        for (l, row) in labels.iter().zip(&rows) {
            assert!(row.min.x >= 0.0 && row.max.x <= w && row.min.y >= 0.0 && row.max.y <= h, "{at}: row {l:?} {row:?} leaves the screen");
            assert!(row.min.y >= title.max.y, "{at}: row {l:?} {row:?} runs up under the subtitle {title:?}");
            assert!(row.height() >= 52.0, "{at}: row {l:?} is only {} high", row.height());
        }
        for (i, a) in rows.iter().enumerate() {
            for b in &rows[i + 1..] {
                assert!(!a.intersects(*b), "{at}: rows {a:?} and {b:?} overlap");
            }
        }
    }
    assert!(problems.is_empty(), "layout problems:\n{}", problems.join("\n"));
}

/// The new drills' intro and run screens and the challenge's result card on a 320 dp
/// phone (and the two usual ones): nothing off the edge or over anything else.
#[test]
fn the_split_lanes_and_handicap_drills_fit_a_320_dp_phone() {
    let scenes = [
        ShotScene::DrillIntroSplit,
        ShotScene::DrillIntroLanes,
        ShotScene::DrillIntroHandicap,
        ShotScene::DrillSplit,
        ShotScene::DrillLanes,
        ShotScene::DrillHandicap,
        ShotScene::DrillHandicapResult,
    ];
    let mut problems = Vec::new();
    for &(w, h, ppp) in SMALL_PHONES {
        for scene in scenes {
            check(scene, w, h, ppp, &mut problems);
            // Cards and buttons also stay inside the screen's height.
            let r = render(scene, w, h, ppp);
            for t in &r.texts {
                if t.rect.min.y < -0.5 || t.rect.max.y > h + 0.5 {
                    problems.push(format!("{scene:?} at {w}x{h} dp: {:?} runs off the bottom or top ({:?})", t.s, t.rect));
                }
            }
            for (label, boxed, _) in &r.boxed {
                if boxed.min.y < 0.0 || boxed.max.y > h {
                    problems.push(format!("{scene:?} at {w}x{h} dp: button {label:?} {boxed:?} leaves the screen"));
                }
            }
        }
    }
    assert!(problems.is_empty(), "layout problems:\n{}", problems.join("\n"));
}

/// Home's small row (How to play and More games, side by side) and the More games
/// screen, with and without the update pill, at 320, 360 and 412 dp: both links
/// are whole on screen, tappable, apart from each other and from Settings and the
/// pill, and the cards' text and buttons stay inside the screen's width.
#[test]
fn home_more_games_and_the_games_screen_fit_320_360_and_412_dp() {
    let mut problems = Vec::new();
    for &(w, h, ppp) in SMALL_PHONES {
        for scene in [ShotScene::Home, ShotScene::HomeUpdate] {
            check(scene, w, h, ppp, &mut problems);
            let r = render(scene, w, h, ppp);
            let at = format!("{scene:?} at {w}x{h} dp");
            let find = |label: &str| r.boxed.iter().rev().find(|b| b.0 == label).unwrap_or_else(|| panic!("{at}: no {label:?} button")).1;
            let (settings, howto, games) = (find("Settings"), find("How to play"), find("More games"));
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
            let expected = format!("Alpha · {}", crate::util::version_label());
            let footer = r.texts.iter().find(|t| t.s == expected).unwrap_or_else(|| panic!("{at}: missing {expected:?}"));
            assert!(screen.contains_rect(footer.rect) && footer.visible == footer.rect, "{at}: clipped Alpha build label");
            assert!(footer.rect.min.y >= howto.max.y.max(games.max.y), "{at}: Alpha build label overlaps menu links");
            for (name, b) in [("Settings", settings), ("How to play", howto), ("More games", games)] {
                assert!(screen.contains_rect(b), "{at}: {name} {b:?} is not whole on screen");
                assert!(b.height() >= 40.0, "{at}: {name} {b:?} is too short to tap");
            }
            assert!(howto.width() >= 100.0 && games.width() >= 100.0, "{at}: the small links are too narrow ({howto:?}, {games:?})");
            assert!(!howto.intersects(games), "{at}: How to play {howto:?} overlaps More games {games:?}");
            assert!(howto.min.y >= settings.max.y && games.min.y >= settings.max.y, "{at}: the small row sits under Settings");
            if scene == ShotScene::HomeUpdate {
                let pill = find("Update to v0.2.0");
                assert!(screen.contains_rect(pill), "{at}: the update pill {pill:?} is not whole on screen");
                assert!(pill.min.y >= howto.max.y && pill.min.y >= games.max.y, "{at}: the pill {pill:?} sits under the small row");
                assert!(footer.rect.min.y >= pill.max.y, "{at}: Alpha build label overlaps update pill");
            }
        }
        for scene in [ShotScene::MoreGames, ShotScene::MoreGamesDemo] {
            check(scene, w, h, ppp, &mut problems);
            let r = render(scene, w, h, ppp);
            let at = format!("{scene:?} at {w}x{h} dp");
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
            assert!(r.boxed.iter().any(|b| b.0 == "‹ Back"), "{at}: no Back button");
            // The first card's button is on screen, whole, and a thumb tap.
            let first = r.boxed.iter().find(|b| matches!(b.0.as_str(), "Coming soon" | "Get")).unwrap_or_else(|| panic!("{at}: no card button"));
            assert!(screen.contains_rect(first.1) && first.1.height() >= 40.0, "{at}: {:?}", first.1);
        }
    }
    assert!(problems.is_empty(), "layout problems:\n{}", problems.join("\n"));
}

/// The colour picker (hue ring, square, preview, End A/B chips, Save/Cancel) fits a
/// 320 dp phone: its text stays inside the screen and clear of itself, and Save and
/// Cancel are whole, on screen and a thumb tap tall.
#[test]
fn the_colour_picker_screen_fits_320_360_and_412_dp() {
    let mut problems = Vec::new();
    for &(w, h, ppp) in SMALL_PHONES {
        check(ShotScene::ColourPicker, w, h, ppp, &mut problems);
        let r = render(ShotScene::ColourPicker, w, h, ppp);
        let at = format!("ColourPicker at {w}x{h} dp");
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
        for label in ["Save", "Cancel"] {
            let b = r.boxed.iter().rev().find(|b| b.0.eq_ignore_ascii_case(label)).unwrap_or_else(|| panic!("{at}: no {label:?} button")).1;
            assert!(screen.contains_rect(b), "{at}: {label} {b:?} is not whole on screen");
            assert!(b.height() >= 40.0, "{at}: {label} {b:?} is too short to tap");
        }
    }
    assert!(problems.is_empty(), "layout problems:\n{}", problems.join("\n"));
}

/// A full lobby (8 players) scrolls: at the end of the list the last row sits whole
/// above the big READY button, and at the top the first row starts under the PLAYERS label.
#[test]
fn a_full_lobby_list_scrolls_to_end_with_its_last_row_above_the_ready_button() {
    use super::screens::lobby::LOBBY_SCROLL_ID;
    for (w, h, ppp) in [(320.0, 640.0, 2.0), (360.0, 740.0, 2.0), (412.0, 915.0, 2.625)] {
        let at = format!("LobbyStyles at {w}x{h} dp");
        let end = render_staged(ShotScene::LobbyStyles, w, h, ppp, 1.0, |p| {
            p.engine.egui.data_mut(|d| d.insert_temp(egui::Id::new(LOBBY_SCROLL_ID), f32::MAX));
        });
        let pr = end.probe.expect("the lobby leaves its layout probe");
        assert_eq!(pr.seats.len(), 8, "{at}: eight seats");
        let last = pr.seats.last().unwrap().row;
        assert!(last.max.y <= pr.start.min.y, "{at}: the last row {last:?} runs under the READY button {:?}", pr.start);
        // (On a tall phone all eight fit and nothing scrolls.)
        assert!(w > 400.0 || last.max.y >= pr.start.min.y - 14.0, "{at}: the list stops short of the button ({last:?} vs {:?})", pr.start);
        let top = render(ShotScene::LobbyStyles, w, h, ppp).probe.expect("probe");
        let first = top.seats[0].row;
        assert!(first.min.y >= top.list_view.min.y, "{at}: the first row {first:?} starts above the list window {:?}", top.list_view);
        assert!(top.seats[0].row.max.y <= top.start.min.y, "{at}: the first row is under the button");
    }
}

/// The version label names the exact build ("v0.2.1 · ff5ed5f", "+dirty" for
/// a build with uncommitted changes) and stays one line at 320 dp: at the
/// bottom of Home, at the bottom of Settings and in Settings' UPDATES card
/// (whose line ends before the check spinner).
#[test]
fn the_build_label_fits_one_line_at_320_dp() {
    let label = crate::util::version_label();
    assert!(label.starts_with(&format!("v{} · ", env!("CARGO_PKG_VERSION"))), "{label}");
    let worst = format!("v{} · 0123abc+dirty", env!("CARGO_PKG_VERSION"));
    let ctx = egui::Context::default();
    super::theme::install(&ctx);
    ctx.begin_pass(egui::RawInput::default());
    let p = ctx.layer_painter(egui::LayerId::background());
    let width = |s: String, font: egui::FontId| p.layout_no_wrap(s, font, egui::Color32::WHITE).size().x;
    let w = 320.0;
    let home = width(format!("Alpha · {worst}"), super::theme::body(12.0));
    assert!(home <= w - 32.0, "Home: {home}");
    let footer = width(format!("Twang Thang {worst}"), super::theme::body(12.0));
    assert!(footer <= w - 32.0, "Settings footer: {footer}");
    // UPDATES card: text from card x + 18 to the spinner (card right - 38).
    let card = width(format!("Installed {worst}"), super::theme::ui_bold(15.0));
    assert!(card <= (w - 32.0) - 18.0 - 38.0, "Installed line: {card}");
    let _ = ctx.end_pass();
}

/// The lobby's Copy button at 320, 360 and 412 dp: whole on screen, a thumb tap,
/// inside the code card, clear of the room code and the QR, and the
/// "Tell friends" text beside it (when it fits) clear of both.
#[test]
fn the_lobby_copy_button_sits_under_the_code_clear_of_the_qr_at_320_360_and_412_dp() {
    for (w, h, ppp) in [(320.0, 640.0, 2.0), (360.0, 800.0, 3.0), (412.0, 915.0, 2.625)] {
        for scene in [ShotScene::Lobby, ShotScene::LobbyBt] {
            let r = render(scene, w, h, ppp);
            let p = r.probe.expect("the host lobby leaves its layout probe");
            let at = format!("{scene:?} at {w} dp");
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
            assert!(screen.contains_rect(p.copy), "{at}: Copy {:?} is not whole on screen", p.copy);
            assert!(p.copy.width() >= 60.0 && p.copy.height() >= 32.0, "{at}: Copy {:?} is too small to tap", p.copy);
            assert!(!p.copy.intersects(p.code), "{at}: Copy {:?} overlaps the room code {:?}", p.copy, p.code);
            assert!(!p.copy.intersects(p.qr), "{at}: Copy {:?} overlaps the QR {:?}", p.copy, p.qr);
            assert!(p.copy.min.y > p.code.max.y - 6.0, "{at}: Copy {:?} sits under the code {:?}", p.copy, p.code);
            if p.tell != egui::Rect::NOTHING {
                assert!(!p.tell.intersects(p.copy) && !p.tell.intersects(p.qr), "{at}: the Tell-friends text {:?}", p.tell);
            }
            if scene == ShotScene::LobbyBt {
                assert!(!p.copy.intersects(p.bt_text) && !p.copy.intersects(p.bt_control), "{at}: Copy {:?} runs into the Bluetooth line", p.copy);
            }
            let copy = r.boxed.iter().rev().find(|b| b.0 == "Copy").unwrap_or_else(|| panic!("{at}: no Copy button was drawn"));
            assert!(copy.2.min.x >= copy.1.min.x - 0.5 && copy.2.max.x <= copy.1.max.x + 0.5, "{at}: the Copy label spills out of its button");
        }
    }
}

/// The Join keypad with Paste and the 24 letters, with and without the VPN
/// notice, at 320, 360 and 412 dp: Paste is whole and a tap, the notice stays
/// on screen and clear of the title and the code slots.
#[test]
fn the_join_paste_button_and_the_vpn_notice_fit_at_320_360_and_412_dp() {
    for (w, h, ppp) in [(320.0, 640.0, 2.0), (360.0, 800.0, 3.0), (412.0, 915.0, 2.625)] {
        for blocked in [false, true] {
            let r = render_staged(ShotScene::JoinKeypad, w, h, ppp, 1.0, |p| p.engine.online.force_lan_blocked = blocked);
            let at = format!("JoinKeypad at {w} dp, VPN blocked {blocked}");
            let paste = r.boxed.iter().rev().find(|b| b.0 == "Paste").unwrap_or_else(|| panic!("{at}: no Paste button"));
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
            assert!(screen.contains_rect(paste.1), "{at}: Paste {:?} is not whole on screen", paste.1);
            assert!(paste.1.height() >= 44.0 && paste.1.width() >= 100.0, "{at}: Paste {:?} is too small", paste.1);
            assert!(paste.2.min.x >= paste.1.min.x - 0.5 && paste.2.max.x <= paste.1.max.x + 0.5, "{at}: Paste label spills out");
            for t in &r.texts {
                assert!(t.rect.min.x >= -0.5 && t.rect.max.x <= w + 0.5, "{at}: {:?} off screen", t.s);
            }
            for (i, a) in r.texts.iter().enumerate() {
                for b in &r.texts[i + 1..] {
                    if a.s == b.s {
                        continue;
                    }
                    let core = |r: egui::Rect| r.shrink2(egui::vec2(1.0, r.height() * 0.17));
                    assert!(!core(a.rect).intersects(core(b.rect)), "{at}: {:?} {:?} overlaps {:?} {:?}", a.s, a.rect, b.s, b.rect);
                }
            }
            let notice = r.texts.iter().find(|t| t.s.starts_with("Your VPN blocks local connections"));
            assert_eq!(notice.is_some(), blocked, "{at}: the VPN notice shows only when blocked");
            if let Some(n) = notice {
                assert_eq!(n.s, decented_net::VPN_BLOCKS_LAN);
                let slots_top = r.texts.iter().filter(|t| (t.s == "K" || t.s == "W" || t.s == "T") && t.rect.height() > 30.0).map(|t| t.rect.min.y).fold(f32::MAX, f32::min);
                assert!(n.rect.max.y <= slots_top, "{at}: the notice {:?} runs into the code slots", n.rect);
            }
        }
    }
}

/// Nearby says so when a VPN blocks local connections, within the screen.
#[test]
fn nearby_shows_the_vpn_notice_inside_the_screen_at_320_360_and_412_dp() {
    for (w, h, ppp) in [(320.0, 640.0, 2.0), (360.0, 800.0, 3.0), (412.0, 915.0, 2.625)] {
        // No rooms are listed in this staging, so the empty state (and the notice) shows.
        let r = render_staged(ShotScene::NearbyEmpty, w, h, ppp, 1.0, |p| p.engine.online.force_lan_blocked = true);
        let at = format!("NearbyEmpty at {w} dp");
        let n = r.texts.iter().find(|t| t.s.starts_with("Your VPN blocks")).unwrap_or_else(|| panic!("{at}: no VPN notice in {:?}", r.texts.iter().map(|t| &t.s).collect::<Vec<_>>()));
        assert!(n.rect.min.x >= 0.0 && n.rect.max.x <= w && n.rect.max.y <= h, "{at}: notice {:?}", n.rect);
    }
}

/// The phones a nearby screen is checked on, short ones included.
const NEARBY_PHONES: [(f32, f32, f32); 5] = [(320.0, 568.0, 2.0), (320.0, 640.0, 2.0), (360.0, 640.0, 3.0), (360.0, 800.0, 3.0), (412.0, 915.0, 2.625)];

fn show(p: &mut shot::Prepared, s: impl super::screens::Screen + 'static) {
    p.engine.router.apply(super::screens::Transition::To(Box::new(s)));
}

/// Nearby for a signed-out player: the name field, the games, the Bluetooth
/// card, "Host a nearby game" and "Join with a code instead" all fit and stay
/// clear of each other, on short phones too.
#[test]
fn nearby_with_its_name_field_and_host_button_fits_320_360_and_412_dp() {
    let mut problems = Vec::new();
    for (w, h, ppp) in NEARBY_PHONES {
        for scene in [ShotScene::Nearby, ShotScene::NearbyEmpty, ShotScene::NearbyBt, ShotScene::NearbyBtPermission] {
            for empty in [false, true] {
                let r = render_staged(scene, w, h, ppp, 1.0, |p| {
                    assert!(p.engine.online.plays_as_guest(), "{scene:?} is staged signed out");
                    p.engine.profile.name = crate::platform::data_dir::Profile::default().name;
                    if empty && scene == ShotScene::NearbyBtPermission {
                        show(p, super::screens::nearby::NearbyScreen::with_rooms(Vec::new()).with_ble(Vec::new(), crate::platform::ble::BleState::NeedsPermission));
                    }
                });
                check_rendered(&r, scene, w, &mut problems);
                for label in ["Host a nearby game", "Join with a code instead"] {
                    let b = r.boxed.iter().find(|(l, ..)| l == label).unwrap_or_else(|| panic!("{scene:?} at {w}x{h}: no {label:?}"));
                    assert!(b.1.max.y <= h, "{scene:?} at {w}x{h}: {label:?} {:?}", b.1);
                }
                assert!(r.texts.iter().any(|t| t.s.starts_with("Your name")), "{scene:?} at {w}x{h}: no name field");
                if !matches!(scene, ShotScene::NearbyEmpty) && !(empty && scene == ShotScene::NearbyBtPermission) {
                    let join = r.boxed.iter().find(|(l, ..)| l == "Join").unwrap_or_else(|| panic!("{scene:?} at {w}x{h}: no row to join"));
                    assert!(join.1.height() >= 30.0, "{scene:?} at {w}x{h}: the first game is cut off: {:?}", join.1);
                }
            }
        }
    }
    assert!(problems.is_empty(), "layout problems:\n{}", problems.join("\n"));
}

/// A nearby-only lobby hosted signed out: the quiet line under the card's
/// wording, "not signed in" on each seat, no code and no warning.
#[test]
fn a_signed_out_nearby_lobby_fits_320_360_and_412_dp() {
    use super::screens::lobby::{LobbyScreen, NEARBY_SIGNED_OUT, NOT_SIGNED_IN};
    let mut problems = Vec::new();
    for (w, h, ppp) in [(320.0, 640.0, 2.0), (360.0, 740.0, 2.0), (412.0, 915.0, 2.625)] {
        // JoinKeypad: any scene staged signed out.
        let r = render_staged(ShotScene::JoinKeypad, w, h, ppp, 1.0, |p| {
            assert!(!p.engine.online.signed_in());
            let m = crate::online::session::OnlineMatch::demo_signed_out_lobby("Bartholomew1", &[("Wilhelmina22", 1), ("Jo", 3)]);
            show(p, LobbyScreen::with(m).with_demo_nearby());
        });
        check_rendered(&r, ShotScene::LobbyNearby, w, &mut problems);
        let at = format!("at {w}x{h}: {:?}", r.texts.iter().map(|t| &t.s).collect::<Vec<_>>());
        assert!(r.texts.iter().any(|t| t.s == NEARBY_SIGNED_OUT), "{at}");
        assert!(r.texts.iter().filter(|t| t.s == NOT_SIGNED_IN).count() >= 2, "{at}");
        assert!(!r.texts.iter().any(|t| t.s.contains("unverified") || t.s.contains("ROOM CODE")), "{at}");
    }
    assert!(problems.is_empty(), "layout problems:\n{}", problems.join("\n"));
}

/// The screens a signed-out player meets, as `--scene` stages them; the results
/// say "not signed in" on every guest's row.
#[test]
fn the_signed_out_scenes_fit_320_360_and_412_dp() {
    let mut problems = Vec::new();
    for (w, h, ppp) in [(320.0, 640.0, 2.0), (360.0, 740.0, 2.0), (412.0, 915.0, 2.625)] {
        for scene in [ShotScene::HomeSignedOut, ShotScene::FirstLaunch, ShotScene::SignInHost, ShotScene::LobbySignedOut, ShotScene::ResultsSignedOut] {
            let r = render_staged(scene, w, h, ppp, 1.0, |p| assert!(!p.engine.online.signed_in(), "{scene:?}"));
            check_rendered(&r, scene, w, &mut problems);
            let said = r.texts.iter().filter(|t| t.s == super::screens::lobby::NOT_SIGNED_IN).count();
            let seats = if matches!(scene, ShotScene::LobbySignedOut | ShotScene::ResultsSignedOut) { 3 } else { 0 };
            assert_eq!(said, seats, "{scene:?} at {w}x{h}: {:?}", r.texts.iter().map(|t| &t.s).collect::<Vec<_>>());
        }
    }
    assert!(problems.is_empty(), "layout problems:\n{}", problems.join("\n"));
}

/// The question before joining a host who is not signed in, and sign-in with
/// the way past it that Host and Join offer.
#[test]
fn the_guest_host_question_and_the_sign_in_way_past_fit_320_360_and_412_dp() {
    use super::screens::join::JoinScreen;
    use super::screens::signin::{After, SignInScreen, WITHOUT_SIGN_IN};
    let mut problems = Vec::new();
    for (w, h, ppp) in NEARBY_PHONES {
        let r = render_staged(ShotScene::JoinKeypad, w, h, ppp, 1.0, |p| show(p, JoinScreen::demo_confirm_guest("Bartholomew1")));
        // (That card, like every join question, is laid out for 640 dp and up.)
        if h >= 640.0 {
            check_rendered(&r, ShotScene::ConfirmHost, w, &mut problems);
        }
        assert!(r.texts.iter().any(|t| t.s.eq_ignore_ascii_case("not signed in")));
        for (then, skip) in [(After::Host, "Play nearby without signing in"), (After::Join, "Play nearby without signing in"), (After::Home, "Not now")] {
            let r = render_staged(ShotScene::JoinKeypad, w, h, ppp, 1.0, |p| show(p, SignInScreen::welcome(then.clone())));
            check_rendered(&r, ShotScene::SignIn, w, &mut problems);
            assert!(r.texts.iter().any(|t| t.s == WITHOUT_SIGN_IN), "{then:?} at {w}x{h}");
            assert!(r.boxed.iter().any(|(l, ..)| l == skip), "{then:?} at {w}x{h}");
        }
    }
    assert!(problems.is_empty(), "layout problems:\n{}", problems.join("\n"));
}

/// Settings signed out: the PROFILE card holds the name nearby players see and
/// the colour, so a new player finds both without signing in.
#[test]
fn signed_out_settings_show_the_name_and_colour_at_320_360_and_412_dp() {
    let mut problems = Vec::new();
    for (w, h, ppp) in [(320.0, 640.0, 2.0), (360.0, 800.0, 3.0), (412.0, 915.0, 2.625)] {
        let r = render_staged(ShotScene::SettingsSignedOut, w, h, ppp, 1.0, |p| p.engine.profile.name = crate::platform::data_dir::Profile::default().name);
        check_rendered(&r, ShotScene::SettingsSignedOut, w, &mut problems);
        assert!(r.texts.iter().any(|t| t.s.starts_with("Your name")), "at {w}: {:?}", r.texts.iter().map(|t| &t.s).collect::<Vec<_>>());
    }
    assert!(problems.is_empty(), "layout problems:\n{}", problems.join("\n"));
}

/// The Climb's map, its level cards, its intro card and the challenge screens fit a 320 dp
/// phone as well as the others.
#[test]
fn the_climb_map_cards_and_challenges_fit_320_360_and_412_dp() {
    let mut problems = Vec::new();
    let scenes = [
        ShotScene::ClimbMap,
        ShotScene::ClimbMapSector,
        ShotScene::ClimbIntro,
        ShotScene::ClimbCard,
        ShotScene::ClimbCardMatch,
        ShotScene::ClimbObstacles,
        ShotScene::ChallengeTargets,
        ShotScene::ChallengeRally,
        ShotScene::ChallengePower,
        ShotScene::ChallengeSplit,
        ShotScene::ChallengeSurvive,
        ShotScene::ChallengePrecision,
        ShotScene::ChallengeCurve,
    ];
    for (w, h, ppp) in [(320.0, 640.0, 2.0), (360.0, 800.0, 3.0), (412.0, 915.0, 2.625)] {
        for scene in scenes {
            check(scene, w, h, ppp, &mut problems);
        }
    }
    assert!(problems.is_empty(), "layout problems:\n{}", problems.join("\n"));
}

/// The Play online waiting screen (three steps, the time left, the relay, and
/// "Checking for the answer" after a return) at 320, 360 and 412 dp: nothing
/// runs off the screen, over itself or into the buttons.
#[test]
fn the_play_online_waiting_screen_fits_320_360_and_412_dp() {
    let mut problems = Vec::new();
    for (w, h, ppp) in [(320.0, 640.0, 2.0), (360.0, 740.0, 2.0), (412.0, 915.0, 2.625)] {
        check(ShotScene::PlayOnlineWaiting, w, h, ppp, &mut problems);
        check(ShotScene::PlayOnlineChecking, w, h, ppp, &mut problems);
        // Every line of text ends above the buttons (the check above allows
        // a little give).
        let primary_top = h - 150.0 - 31.0;
        for scene in [ShotScene::PlayOnlineWaiting, ShotScene::PlayOnlineChecking] {
            for t in render(scene, w, h, ppp).texts {
                let label = t.s.to_uppercase() == t.s || t.s == "Cancel";
                if !label && t.rect.max.y > primary_top - 4.0 {
                    problems.push(format!("{scene:?} at {w} dp: {:?} reaches {:.1}, the buttons start at {primary_top}", t.s, t.rect.max.y));
                }
            }
        }
    }
    assert!(problems.is_empty(), "layout problems:\n{}", problems.join("\n"));
}

/// The shortest phone we draw for: 320 x 480 dp.
const TINY: (f32, f32, f32) = (320.0, 480.0, 2.0);

/// The Arcade list shows all eight games at once, even on a 320 x 480 dp phone: every
/// row inside the screen and clear of the title and of each other, each row's name, rule
/// and best inside it, no text over text.
#[test]
fn the_arcade_list_shows_all_eight_rows_at_320x480_and_on_the_usual_phones() {
    let mut problems = Vec::new();
    for &(w, h, ppp) in SMALL_PHONES.iter().chain(std::iter::once(&TINY)) {
        check(ShotScene::ArcadeList, w, h, ppp, &mut problems);
        let r = render(ShotScene::ArcadeList, w, h, ppp);
        let at = format!("Arcade list at {w}x{h} dp");
        let rows: Vec<(&str, egui::Rect)> = ArcadeKind::ALL.iter().map(|k| (k.name(), r.boxed.iter().find(|b| b.0 == k.name()).unwrap_or_else(|| panic!("{at}: no {:?} row", k.name())).1)).collect();
        assert_eq!(rows.len(), 8, "{at}");
        // The title is drawn a letter at a time.
        let title = r.texts.iter().filter(|t| t.s.chars().count() == 1 && "ARCDE".contains(t.s.as_str()) && t.rect.min.y < rows[0].1.min.y).map(|t| t.rect).reduce(|a, b| a.union(b)).expect("the title");
        for (name, row) in &rows {
            assert!(row.min.x >= 0.0 && row.max.x <= w && row.min.y >= 0.0 && row.max.y <= h, "{at}: row {name:?} {row:?} leaves the screen");
            assert!(row.min.y >= title.max.y, "{at}: row {name:?} {row:?} runs up under the title {title:?}");
            assert!(row.height() >= 36.0, "{at}: row {name:?} is only {} high", row.height());
        }
        for (i, (_, a)) in rows.iter().enumerate() {
            for (_, b) in &rows[i + 1..] {
                assert!(!a.intersects(*b), "{at}: rows {a:?} and {b:?} overlap");
            }
        }
        // Each rule is whole on its row (shrunk to fit, not cut).
        for k in ArcadeKind::ALL {
            assert!(r.texts.iter().any(|t| t.s == k.rule()), "{at}: the rule of {:?} was cut or is missing", k.name());
        }
    }
    assert!(problems.is_empty(), "layout problems:\n{}", problems.join("\n"));
}

/// The Solo hub's six cards (Climb, Endless, Training, Arcade, Rivals, Quick match) fit a 320 x 480 dp
/// phone: each inside the screen, none over another, and the card text clear of itself.
#[test]
fn the_solo_hub_fits_six_cards_at_320x480_and_on_the_usual_phones() {
    let labels = ["Climb", "Endless", "Training", "Arcade", "Rivals", "Quick match"];
    let mut problems = Vec::new();
    for &(w, h, ppp) in SMALL_PHONES.iter().chain(std::iter::once(&TINY)) {
        check(ShotScene::SoloHub, w, h, ppp, &mut problems);
        let r = render(ShotScene::SoloHub, w, h, ppp);
        let at = format!("Solo hub at {w}x{h} dp");
        let cards: Vec<egui::Rect> = labels.iter().map(|l| r.boxed.iter().find(|b| b.0 == *l).unwrap_or_else(|| panic!("{at}: no {l:?} card")).1).collect();
        for (l, c) in labels.iter().zip(&cards) {
            assert!(c.min.x >= 0.0 && c.max.x <= w && c.min.y >= 0.0 && c.max.y <= h, "{at}: card {l:?} {c:?} leaves the screen");
            assert!(c.height() >= 52.0, "{at}: card {l:?} is only {} high", c.height());
        }
        for (i, a) in cards.iter().enumerate() {
            for b in &cards[i + 1..] {
                assert!(!a.intersects(*b), "{at}: cards {a:?} and {b:?} overlap");
            }
        }
    }
    assert!(problems.is_empty(), "layout problems:\n{}", problems.join("\n"));
}

#[test]
fn public_arcade_sharing_is_hidden_for_private_profiles_and_fits_small_phones() {
    use super::screens::arcade_run::ArcadeRunScreen;
    for (w, h, ppp) in [(320.0, 480.0, 2.0), (320.0, 640.0, 2.0), (360.0, 800.0, 3.0), (412.0, 915.0, 2.625)] {
        for (public, composer) in [(false, false), (true, false), (true, true), (false, true)] {
            let r = render_staged(ShotScene::ArcadeResult, w, h, ppp, 2.0, |prepared| {
                let engine = &mut prepared.engine;
                assert!(engine.online.sign_in_blocking(std::time::Duration::from_secs(10)));
                let persona = engine.online.persona().unwrap();
                engine.with_screen::<ArcadeRunScreen>(|screen, _| { screen.stage_sharing(persona, public, composer); super::screens::Transition::None });
            });
            let has = |label: &str| r.boxed.iter().any(|(name, ..)| name == label);
            assert_eq!(has("Post to Nostr"), public && !composer);
            assert_eq!(has("Continue in My Signet"), public && composer);
            assert!(!has("Post"), "posting needs its separate permission first");
            assert!(!has("Submit to Gamestr"), "Gamestr is not registered yet");
            if composer { assert!(has("Cancel")); }
            for (label, button, text) in &r.boxed {
                assert!(button.min.y >= 0.0 && button.max.y <= h, "{w}x{h}: {label} leaves screen");
                assert!(text.min.x >= button.min.x - 0.5 && text.max.x <= button.max.x + 0.5, "{w}x{h}: {label} overflows");
            }
        }
    }
}

#[test]
fn multiplayer_results_never_offer_sharing_without_every_participants_public_proof() {
    for scene in [ShotScene::Results, ShotScene::ClimbResult, ShotScene::EndlessResult] {
        let r = render(scene, 360.0, 800.0, 3.0);
        assert!(r.boxed.iter().all(|(label, ..)| !["Post to Nostr", "Submit to Gamestr"].contains(&label.as_str())));
    }
}

/// The Arcade result card (a new best) and every game's HUD at 320 x 480 dp: text on screen and apart.
#[test]
fn the_arcade_result_and_run_screens_fit_320x480() {
    let mut problems = Vec::new();
    let (w, h, ppp) = TINY;
    let scenes = std::iter::once(ShotScene::ArcadeResult).chain(ArcadeKind::ALL.iter().map(|k| ShotScene::ArcadeRun(*k)));
    for scene in scenes {
        check(scene, w, h, ppp, &mut problems);
        let r = render(scene, w, h, ppp);
        for t in &r.texts {
            if t.rect.min.y < -0.5 || t.rect.max.y > h + 0.5 {
                problems.push(format!("{scene:?} at {w}x{h} dp: {:?} runs off the bottom or top ({:?})", t.s, t.rect));
            }
        }
        for (label, boxed, _) in &r.boxed {
            if boxed.min.y < 0.0 || boxed.max.y > h {
                problems.push(format!("{scene:?} at {w}x{h} dp: button {label:?} {boxed:?} leaves the screen"));
            }
        }
    }
    assert!(problems.is_empty(), "layout problems:\n{}", problems.join("\n"));
}

/// The online match screen with only bots left, at 320 x 480 and the usual phones: the host's
/// End game button (armed or not) and everyone else's line sit on screen, wrapped inside their
/// box and clear of the other text.
#[test]
fn the_end_game_button_and_the_only_bots_line_fit_320x480_and_the_usual_phones() {
    use super::screens::game::{end_game_rect, EndGameUi, GameScreen};
    use crate::online::session::{testkit::Hostile, OnlineMatch};
    use crate::platform::{Insets, Viewport};

    let mut problems = Vec::new();
    for (w, h, ppp) in [TINY, (360.0, 740.0, 2.0), (412.0, 915.0, 2.0)] {
        for (name, arm) in [("host", false), ("host armed", true), ("joiner", false)] {
            // The scripted host stays up for the joiner: a dropped link would end the match screen.
            let mut _hostile = None;
            let g = if name == "joiner" {
                let mut hostile = Hostile::bots_left_joiner();
                let m = hostile.m.take().unwrap();
                _hostile = Some(hostile);
                GameScreen::with_match(m.into(), &Options::default())
            } else {
                GameScreen::with_match(OnlineMatch::demo_bots_left("Host").into(), &Options::default())
            };
            let net = decented_signet::relay::FakeNetwork::new();
            let o = super::screens::test_support::online("end-game-layout", &net, None);
            let dir = o.net_config().data_dir.clone();
            let mut e = crate::engine::Engine::new(Box::new(g), crate::audio::Audio::silent(), Box::new(crate::haptics::NoHaptics::default()), crate::platform::data_dir::Profile { onboarded: true, ..Default::default() }, dir, Options::default(), o);
            let screen = twang_core::Vec2::new(w, h);
            for _ in 0..3 {
                e.frame(0.05, screen, ppp, egui::RawInput::default());
            }
            if arm {
                let gs = e.router.screen().as_any_mut().downcast_mut::<GameScreen>().unwrap();
                assert!(!gs.tap_end_game());
            }
            // The bots could have finished the match during those frames; say so, not "Hidden".
            if name != "joiner" {
                let gs = e.router.screen().as_any_mut().downcast_mut::<GameScreen>().unwrap();
                assert!(gs.driver().me().only_bots_left(), "{name}: the match ended before the check (see OnlineMatch::demo_bots_left)");
            }
            let want = match name {
                "joiner" => EndGameUi::Line,
                _ => EndGameUi::Button { armed: arm },
            };
            assert_eq!(e.router.screen().as_any_mut().downcast_mut::<GameScreen>().unwrap().end_game_ui(), want, "{name}");
            widgets::audit::take();
            let out = e.frame(0.01, screen, ppp, egui::RawInput::default());
            let scr = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
            let mut texts = Vec::new();
            for cs in &out.egui.shapes {
                collect(&cs.shape, cs.clip_rect.intersect(scr), &mut texts);
            }
            let vp = Viewport::new(twang_core::Vec2::new(w, h), ppp, Insets::phone_default(), crate::ui::hud::HUD_H);
            let r = end_game_rect(&vp);
            let at = format!("{name} at {w}x{h}");
            if r.min.x < 0.0 || r.max.x > w || r.min.y < 0.0 || r.max.y > h {
                problems.push(format!("{at}: the control {r:?} leaves the screen"));
            }
            if r.min.y < h * 0.7 {
                problems.push(format!("{at}: the control {r:?} is not low on the screen"));
            }
            let boxed = widgets::audit::take();
            // What is drawn inside the control: the button's label (spaced letters), or the line.
            let inside = |t: &Text| t.rect.center().x >= r.min.x && t.rect.center().x <= r.max.x && t.rect.center().y >= r.min.y && t.rect.center().y <= r.max.y;
            if name == "joiner" {
                let ours: Vec<&Text> = texts.iter().filter(|t| inside(t)).collect();
                if !ours.iter().any(|t| t.s == "Only bots left. The host can end the game, or the bots play it out.") {
                    problems.push(format!("{at}: the line is not drawn: {:?}", ours.iter().map(|t| &t.s).collect::<Vec<_>>()));
                }
                for t in &ours {
                    if t.rect.min.x < r.min.x + 8.0 || t.rect.max.x > r.max.x - 8.0 || t.rect.min.y < r.min.y || t.rect.max.y > r.max.y {
                        problems.push(format!("{at}: {:?} {:?} spills out of {r:?}", t.s, t.rect));
                    }
                }
            } else {
                match boxed.iter().find(|(_, b, _)| *b == r) {
                    None => problems.push(format!("{at}: no button at {r:?}: {boxed:?}")),
                    Some((_, b, t)) => {
                        if t.min.x < b.min.x + 4.0 || t.max.x > b.max.x - 4.0 {
                            problems.push(format!("{at}: the label {t:?} is cramped in {b:?}"));
                        }
                    }
                }
            }
            for t in texts.iter().filter(|t| !inside(t)) {
                let core = t.rect.shrink2(egui::vec2(1.0, t.rect.height() * 0.17));
                if core.intersects(r) {
                    problems.push(format!("{at}: {:?} {:?} runs into the control {r:?}", t.s, t.rect));
                }
            }
        }
    }
    assert!(problems.is_empty(), "layout problems:\n{}", problems.join("\n"));
}

#[test]
fn rivals_show_the_computer_label_and_fit_small_phones() {
    let mut problems = Vec::new();
    for &(w, h, ppp) in SMALL_PHONES.iter().chain(std::iter::once(&TINY)) {
        for scene in [ShotScene::Rivals, ShotScene::RivalScout, ShotScene::RivalResult] {
            check(scene, w, h, ppp, &mut problems);
            let r = render(scene, w, h, ppp);
            assert!(r.texts.iter().any(|t| t.s.to_lowercase().contains("computer")), "{scene:?} at {w}x{h}");
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Everything drawn, run together: spaced headings are painted a letter at a time.
fn all_text(r: &Rendered) -> String {
    r.texts.iter().map(|t| t.s.as_str()).collect::<String>().to_lowercase()
}

#[test]
fn the_rivals_list_offers_all_three_and_no_league() {
    for &(w, h, ppp) in SMALL_PHONES.iter().chain(std::iter::once(&TINY)) {
        let r = render(ShotScene::Rivals, w, h, ppp);
        let mut cards: Vec<&str> = r.boxed.iter().map(|b| b.0.as_str()).filter(|l| !l.contains("Back") && *l != widgets::TRIAL_BADGE).collect();
        // A button is noted once for each frame drawn.
        let mut seen = std::collections::HashSet::new();
        cards.retain(|l| seen.insert(*l));
        assert_eq!(cards, ["Computer · Wall", "Computer · Sniper", "Computer · Rusher"], "{w}x{h}");
        let hub = all_text(&render(ShotScene::SoloHub, w, h, ppp));
        assert!(hub.contains("three computer opponents"), "{w}x{h}: {hub}");
        // Short cards leave the names out when there is no room for them.
        assert!(h < 800.0 || hub.contains("wall, sniper and rusher"), "{w}x{h}: {hub}");
        for scene in [ShotScene::SoloHub, ShotScene::Rivals, ShotScene::RivalScout, ShotScene::RivalResult] {
            let text = all_text(&render(scene, w, h, ppp));
            assert!(!text.contains("league"), "{scene:?} at {w}x{h}: {text}");
        }
    }
}

#[test]
fn the_trial_badge_is_clear_of_everything_on_the_rivals_screens() {
    for &(w, h, ppp) in SMALL_PHONES.iter().chain(std::iter::once(&TINY)) {
        for scene in [ShotScene::SoloHub, ShotScene::Rivals, ShotScene::RivalScout, ShotScene::RivalResult] {
            let r = render(scene, w, h, ppp);
            let at = format!("{scene:?} at {w}x{h}");
            assert!(r.texts.iter().any(|t| t.s == widgets::TRIAL_BADGE), "{at}: no badge");
            let pill = r.boxed.iter().find(|b| b.0 == widgets::TRIAL_BADGE).expect("badge pill").1;
            assert!(pill.min.x >= 0.0 && pill.max.x <= w && pill.min.y >= 0.0 && pill.max.y <= h, "{at}: {pill:?} leaves the screen");
            for t in r.texts.iter().filter(|t| t.s != widgets::TRIAL_BADGE) {
                let core = t.rect.shrink2(egui::vec2(1.0, t.rect.height() * 0.17));
                assert!(!core.intersects(pill), "{at}: {:?} {:?} is under the badge {pill:?}", t.s, t.rect);
            }
            if scene == ShotScene::SoloHub {
                let card = r.boxed.iter().find(|b| b.0 == "Rivals").expect("Rivals card").1;
                assert!(card.contains_rect(pill), "{at}: {pill:?} is not on the Rivals card {card:?}");
            }
        }
    }
}
