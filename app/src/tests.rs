//! App-level tests: every screen's flow through its `act`, signed-out
//! gating, and end-to-end online play between two in-process engines with
//! fake My Signet personas over real localhost QUIC.

use std::time::{Duration, Instant};

use crate::audio::Audio;
use crate::cli::Options;
use crate::engine::Engine;
use crate::haptics::NoHaptics;
use crate::online::session::OnlineMatch;
use crate::online::Online;
use crate::platform::data_dir::Profile;
use crate::ui::screens::dev_panel::{DevAction, DevPanelScreen};
use crate::ui::screens::game::GameScreen;
use crate::ui::screens::home::{HomeAction, HomeScreen};
use crate::ui::screens::join::{JoinAction, JoinScreen, JoinStage};
use crate::ui::screens::lobby::{LobbyAction, LobbyScreen};
use crate::ui::screens::nearby::{NearbyAction, NearbyScreen};
use crate::ui::screens::notice::{NoticeAction, NoticeScreen};
use crate::ui::screens::results::{ResultsAction, ResultsScreen};
use crate::ui::screens::settings::{SettingsAction, SettingsScreen};
use crate::ui::screens::signin::{After, SignInAction, SignInScreen, Stage};
use crate::ui::screens::test_support::{online, online_at, temp_dir, Harness};
use crate::ui::screens::{Router, Screen, ScreenKind, Transition};
use decented_signet::relay::FakeNetwork;

pub(crate) const T: Duration = Duration::from_secs(20);

pub(crate) fn kind_of(t: &Transition) -> Option<ScreenKind> {
    match t {
        Transition::To(s) => Some(s.kind()),
        _ => None,
    }
}

/// Run `screen.update` until `done`, sleeping between frames (real network).
fn pump<S: Screen>(s: &mut S, h: &mut Harness, timeout: Duration, mut done: impl FnMut(&mut S, &Transition) -> bool) -> Transition {
    let deadline = Instant::now() + timeout;
    loop {
        h.online.tick(1.0 / 60.0);
        let t = s.update(&mut h.ctx(1.0 / 60.0, 0.0));
        if done(s, &t) {
            return t;
        }
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn signed_in_harness(name: &str) -> Harness {
    let net = FakeNetwork::new();
    let mut h = Harness::with_online(online("si", &net, Some(name)));
    assert!(h.online.sign_in_blocking(T), "fake sign-in");
    h.profile.onboarded = true;
    h
}

// ─── Gating and Home ────────────────────────────────────────────────────────

#[test]
fn signed_out_online_buttons_go_to_sign_in_and_nearby_and_practice_do_not() {
    let mut h = Harness::new();
    h.profile.onboarded = true;
    assert!(!h.online.signed_in());
    for (a, want) in [
        (HomeAction::Host, ScreenKind::SignIn),
        (HomeAction::Join, ScreenKind::SignIn),
        (HomeAction::Nearby, ScreenKind::Nearby),
        (HomeAction::Practice, ScreenKind::PracticeSetup),
        (HomeAction::HowToPlay, ScreenKind::Academy),
        (HomeAction::Settings, ScreenKind::Settings),
        (HomeAction::Profile, ScreenKind::SignIn),
    ] {
        let t = HomeScreen::new().act(a, &mut h.ctx(0.0, 0.0));
        assert_eq!(kind_of(&t), Some(want), "{a:?}");
    }
    // The sign-in screen remembers where it was going.
    let Transition::To(mut s) = HomeScreen::new().act(HomeAction::Host, &mut h.ctx(0.0, 0.0)) else { panic!() };
    let si = s.as_any_mut().downcast_mut::<SignInScreen>().unwrap();
    assert_eq!(si.then, After::Host);
    // From Host (or Join) the way past is nearby play; Back still goes home.
    assert_eq!(si.skip(), ("Play nearby without signing in", SignInAction::PlayNearby));
    let t = si.act(SignInAction::PlayNearby, &mut h.ctx(0.0, 0.0));
    assert_eq!(kind_of(&t), Some(ScreenKind::Nearby));
    let t = si.act(SignInAction::Skip, &mut h.ctx(0.0, 0.0));
    assert_eq!(kind_of(&t), Some(ScreenKind::Home));
    assert!(!h.online.signed_in());
    // Reached any other way it is a plain "Not now", home.
    for then in [After::Home, After::Settings] {
        assert_eq!(SignInScreen::welcome(then).skip(), ("Not now", SignInAction::Skip));
    }
}

/// Frame `e` until it settles on `want`, and return every screen seen on the way.
fn screens_until(e: &mut Engine, want: ScreenKind) -> Vec<ScreenKind> {
    let mut seen = vec![e.kind()];
    for _ in 0..1200 {
        frame(e);
        if seen.last() != Some(&e.kind()) {
            seen.push(e.kind());
        }
        if e.kind() == want {
            // Long enough for a first frame's redirect, if there were one.
            for _ in 0..30 {
                frame(e);
                if seen.last() != Some(&e.kind()) {
                    seen.push(e.kind());
                }
            }
            return seen;
        }
    }
    panic!("never reached {want:?}: {seen:?}");
}

/// The app as launched on a signed-out phone, with this profile and clipboard.
fn launched(tag: &str, profile: Profile, clipboard: Option<String>) -> Engine {
    let mut o = online(tag, &FakeNetwork::new(), None);
    o.platform = Box::new(crate::platform::os::RecordingPlatform { clipboard, ..Default::default() });
    let dir = o.net_config().data_dir.clone();
    Engine::new(Box::new(crate::ui::screens::splash::SplashScreen::new()), Audio::silent(), Box::new(NoHaptics::default()), profile, dir, Options::default(), o)
}

/// A first launch is Splash, the How to play card, Home: never sign-in,
/// whichever way the card is answered, and never again.
#[test]
fn a_first_launch_never_asks_for_sign_in() {
    for (tag, action, then) in [("fresh-skip", AcademyAction::Skip, ScreenKind::Home), ("fresh-learn", AcademyAction::Begin, ScreenKind::Academy)] {
        let mut e = launched(tag, Profile::default(), None);
        let mut seen = screens_until(&mut e, ScreenKind::Academy);
        assert!(e.router.screen().as_any_mut().downcast_mut::<AcademyScreen>().unwrap().is_offer());
        // Handled the moment Home saw it: killed on the card, the next launch is an ordinary one.
        assert!(e.profile.onboarded);
        assert!(Profile::load(&e.data_dir).onboarded, "saved before the card shows");
        e.with_screen::<AcademyScreen>(|s, ctx| s.act(action.clone(), ctx));
        assert_eq!(e.kind(), then, "{action:?}");
        if then == ScreenKind::Academy {
            // Out of the lessons and home, by Back.
            for _ in 0..6 {
                if e.kind() == ScreenKind::Home {
                    break;
                }
                e.with_screen::<AcademyScreen>(|s, ctx| s.back(ctx));
                seen.push(e.kind());
            }
        }
        seen.extend(screens_until(&mut e, ScreenKind::Home));
        assert!(!seen.contains(&ScreenKind::SignIn), "{action:?}: {seen:?}");
        // The next launch goes straight home.
        let saved = Profile::load(&e.data_dir);
        let mut again = launched(&format!("{tag}-again"), saved, None);
        assert_eq!(screens_until(&mut again, ScreenKind::Home), [ScreenKind::Splash, ScreenKind::Home]);
    }
}

/// An invite on the clipboard at the first launch is still offered, whether
/// focus comes before or after Home has marked the launch handled, and is
/// still online play: accepting it asks for sign-in.
#[test]
fn a_first_launch_invite_on_the_clipboard_is_offered_and_goes_through_sign_in() {
    for focus_first in [true, false] {
        let mut e = launched(&format!("fresh-clip-{focus_first}"), Profile::default(), Some(format!("join me! {GOOD_LINK}")));
        if focus_first {
            e.on_focus_gained();
        }
        let seen = screens_until(&mut e, ScreenKind::Academy);
        assert!(!seen.contains(&ScreenKind::SignIn), "{seen:?}");
        if !focus_first {
            assert!(e.profile.onboarded && e.online.pending_link.is_none());
            e.on_focus_gained();
            frame(&mut e);
        }
        assert!(e.link_prompt_showing(), "focus first: {focus_first}");
        let t = e.answer_link_prompt(true, twang_core::Vec2::new(450.0, 900.0), 1.0);
        let Transition::To(mut s) = t else { panic!("the invite was dropped") };
        let si = s.as_any_mut().downcast_mut::<SignInScreen>().expect("sign-in first");
        assert!(matches!(si.then, After::Invite(_)));
    }
}

#[test]
fn a_launch_link_is_offered_and_opens_join_once_signed_in() {
    let net = FakeNetwork::new();
    let mut o = online("link-home", &net, Some("Linky"));
    assert!(o.sign_in_blocking(T), "fake sign-in");
    o.pending_link = crate::online::invite_link::parse("https://decented.org/twang/join#ABCDEF.ff00");
    let mut e = engine_for(o, Box::new(HomeScreen::new()));
    frame(&mut e);
    assert!(e.link_prompt_showing(), "Join invite ABCDEF? is offered over Home");
    assert_eq!(e.kind(), ScreenKind::Home, "nothing happens until the player says so");
    let t = e.answer_link_prompt(true, twang_core::Vec2::new(450.0, 900.0), 1.0);
    let Transition::To(mut s) = t else { panic!("expected join") };
    let j = s.as_any_mut().downcast_mut::<JoinScreen>().expect("join screen");
    assert_eq!(j.code, "ABCDEF");
    assert!(matches!(j.stage, JoinStage::Connecting { .. }));
}

// ─── Sign-in ────────────────────────────────────────────────────────────────

#[test]
fn sign_in_flows_from_welcome_to_colour_to_hosting() {
    let net = FakeNetwork::new();
    let mut h = Harness::with_online(online("signin", &net, Some("Ada")));
    let mut s = SignInScreen::welcome(After::Host);
    assert!(s.act(SignInAction::OpenMySignet, &mut h.ctx(0.0, 0.0)).is_none(), "nothing to open yet");
    let _ = s.act(SignInAction::Begin, &mut h.ctx(0.0, 0.0));
    assert!(matches!(s.stage(), Stage::Waiting { .. }));
    pump(&mut s, &mut h, T, |s, _| {
        if matches!(s.stage(), Stage::Waiting { status: crate::ui::screens::signin::Status::Approve }) {
            // The link is offered only once the relays listen, and there is no QR.
            assert!(s.link().is_some_and(|u| u.starts_with("https://mysignet.app/?auth=1&")));
            assert!(s.nostrconnect_uri().is_none());
        }
        matches!(s.stage(), Stage::Done { .. })
    });
    assert_eq!(s.stage(), &Stage::Done { warning: None });
    assert!(h.online.ready_for_online());
    let _ = s.act(SignInAction::Color(5), &mut h.ctx(0.0, 0.0));
    assert_eq!(h.profile.color, 5);
    let t = s.act(SignInAction::Continue, &mut h.ctx(0.0, 0.0));
    assert_eq!(kind_of(&t), Some(ScreenKind::Lobby), "continues to hosting");
    // The persona name came from the handle My Signet shared.
    assert_eq!(h.online.display_name().as_deref(), Some("Ada"));
}

#[test]
fn sign_in_another_way_is_the_old_nostrconnect_pairing() {
    let net = FakeNetwork::new();
    let mut h = Harness::with_online(online("other-way", &net, Some("Cy")));
    let mut s = SignInScreen::welcome(After::Home);
    let _ = s.act(SignInAction::BeginOther, &mut h.ctx(0.0, 0.0));
    pump(&mut s, &mut h, T, |s, _| {
        if matches!(s.stage(), Stage::Waiting { status: crate::ui::screens::signin::Status::Approve }) {
            assert!(s.nostrconnect_uri().is_some_and(|u| u.starts_with("nostrconnect://")));
        }
        matches!(s.stage(), Stage::Done { .. })
    });
    assert_eq!(s.stage(), &Stage::Done { warning: None });
    assert!(h.online.ready_for_online());
    assert_eq!(h.online.display_name().as_deref(), Some("Cy"));
}

#[test]
fn a_persona_with_no_bunker_is_signed_in_with_a_plain_note_and_no_tick() {
    let net = FakeNetwork::new();
    let mut h = Harness::with_online(online("no-bunker", &net, Some("Kid")));
    h.online.fake_without_bunker();
    let mut s = SignInScreen::welcome(After::Host);
    let _ = s.act(SignInAction::Begin, &mut h.ctx(0.0, 0.0));
    pump(&mut s, &mut h, T, |s, _| matches!(s.stage(), Stage::DoneNoTick | Stage::Failed { .. }));
    assert_eq!(s.stage(), &Stage::DoneNoTick);
    assert!(h.online.signed_in());
    assert!(!h.online.can_verify() && !h.online.ready_for_online());
    assert_eq!(h.online.display_name().as_deref(), Some("Kid"));
    // No attestation, so no invite inbox and no contacts pairing either.
    assert!(!h.online.inbox_running(), "a persona with no bunker listens for no invites");
    assert!(h.online.pair_contacts().is_err());
    assert_eq!(crate::online::NO_BUNKER_TEXT, "Signed in. To play online, ask My Signet from the Play online screen.");
    // Online play needs My Signet's approval first, and nothing asks by itself.
    assert_eq!(h.online.prepare_online(), crate::online::OnlinePrep::NeedsPermission);
    // Nearby it is a guest: its own typed name, nothing it can't prove.
    assert!(h.online.plays_as_guest());
    assert_eq!(h.online.nearby_proof(), (None, Vec::new()));
    assert_eq!(h.online.nearby_name("Ria"), "Ria");
    assert!(!h.online.attesting());
    // Continue goes home, not into hosting.
    let t = s.act(SignInAction::Continue, &mut h.ctx(0.0, 0.0));
    assert_eq!(kind_of(&t), Some(ScreenKind::Home));
}

/// With no bunker the online gate opens Play online (never a toast, never an
/// ask by itself), and its stages follow the ask's events.
#[test]
fn a_persona_with_no_bunker_is_sent_to_play_online_and_its_stages_follow_the_ask() {
    use crate::ui::screens::play_online::{self, PlayOnlineAction, PlayOnlineScreen, Return};
    use decented_signet::{PermissionEvent, PersonaInfo};
    let net = FakeNetwork::new();
    let mut h = Harness::with_online(online("play-online", &net, Some("Kid")));
    h.online.fake_without_bunker();
    let mut s = SignInScreen::welcome(After::Home);
    let _ = s.act(SignInAction::Begin, &mut h.ctx(0.0, 0.0));
    pump(&mut s, &mut h, T, |s, _| {
        matches!(s.stage(), Stage::DoneNoTick | Stage::Failed { .. })
    });
    assert_eq!(s.stage(), &Stage::DoneNoTick);

    // The gates: Home's Host and Nearby's "Join with a code" open the screen; Nearby itself does not.
    assert_eq!(kind_of(&HomeScreen::new().act(HomeAction::Nearby, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Nearby));
    let t = NearbyScreen::new().act(NearbyAction::JoinWithCode, &mut h.ctx(0.0, 0.0));
    assert_eq!(kind_of(&t), Some(ScreenKind::PlayOnline));
    let t = HomeScreen::new().act(HomeAction::Host, &mut h.ctx(0.0, 0.0));
    assert_eq!(kind_of(&t), Some(ScreenKind::PlayOnline));
    let t = SettingsScreen::new().act(SettingsAction::AskOnline, &mut h.ctx(0.0, 0.0));
    assert_eq!(kind_of(&t), Some(ScreenKind::PlayOnline));
    assert!(!h.online.attesting());

    let mut p = PlayOnlineScreen::new(Return::Friends);
    assert_eq!(p.stage(), &play_online::Stage::Intro);
    assert!(p.link().is_none(), "nothing asked before the tap");
    assert!(play_online::intro_text("Kid").contains("They will know Kid plays Twang Thang."));
    let _ = p.act(PlayOnlineAction::Ask, &mut h.ctx(0.0, 0.0));
    assert_eq!(p.stage(), &play_online::Stage::Waiting { host: None });
    assert!(p.link().is_some());

    let info = PersonaInfo {
        persona: h.online.persona().unwrap(),
        runtime: h.online.runtime_pubkey(),
        valid_from: 1_800_000_000,
        valid_until: 1_800_000_000 + 90 * 86_400,
    };
    p.apply(
        PermissionEvent::Approved(info.clone()),
        &mut h.ctx(0.0, 0.0),
    );
    assert_eq!(
        p.stage(),
        &play_online::Stage::Approved {
            until: info.valid_until
        }
    );
    assert_eq!(
        play_online::approved_text(info.valid_until),
        "Online play allowed until 15 Apr 2027."
    );
    assert!(p.link().is_none(), "the ask is done");
    let t = p.act(PlayOnlineAction::Back, &mut h.ctx(0.0, 0.0));
    assert_eq!(
        kind_of(&t),
        Some(ScreenKind::Friends),
        "Continue goes back where the gate was"
    );

    let mut p = PlayOnlineScreen::new(Return::Home);
    let _ = p.act(PlayOnlineAction::Ask, &mut h.ctx(0.0, 0.0));
    p.apply(PermissionEvent::Denied, &mut h.ctx(0.0, 0.0));
    assert_eq!(p.stage(), &play_online::Stage::Denied);
    let _ = p.act(PlayOnlineAction::Ask, &mut h.ctx(0.0, 0.0));
    assert!(
        matches!(p.stage(), play_online::Stage::Waiting { .. }),
        "Ask again"
    );
    p.apply(PermissionEvent::TimedOut, &mut h.ctx(0.0, 0.0));
    assert_eq!(p.stage(), &play_online::Stage::TimedOut);
    let _ = p.act(PlayOnlineAction::Ask, &mut h.ctx(0.0, 0.0));
    p.apply(PermissionEvent::Failed { reason: "No relay would carry the request to My Signet\na.test: couldn't connect · b.test: unavailable (503)".into() }, &mut h.ctx(0.0, 0.0));
    assert_eq!(
        p.stage(),
        &play_online::Stage::Failed { reason: "No relay would carry the request to My Signet\na.test: couldn't connect\nb.test: unavailable (503)".into() }
    );
    let _ = p.act(PlayOnlineAction::Ask, &mut h.ctx(0.0, 0.0));
    let _ = p.act(PlayOnlineAction::Cancel, &mut h.ctx(0.0, 0.0));
    assert_eq!(p.stage(), &play_online::Stage::Intro);
    let t = p.act(PlayOnlineAction::Back, &mut h.ctx(0.0, 0.0));
    assert_eq!(kind_of(&t), Some(ScreenKind::Home));
    // Nothing was stored: still no approval.
    assert_eq!(
        h.online.prepare_online(),
        crate::online::OnlinePrep::NeedsPermission
    );
    assert!(h.online.online_allowed_until().is_none() && !h.online.permission_renewal_due());
}

#[test]
fn a_persona_with_a_bunker_gets_the_invite_inbox() {
    let net = FakeNetwork::new();
    let mut h = Harness::with_online(online("inbox-on", &net, Some("Eli")));
    let mut s = SignInScreen::welcome(After::Home);
    let _ = s.act(SignInAction::Begin, &mut h.ctx(0.0, 0.0));
    pump(&mut s, &mut h, T, |s, _| matches!(s.stage(), Stage::Done { .. }));
    assert!(h.online.inbox_running());
}

/// Anyone who sees the request link can answer it with their own persona, so
/// Done and Settings both show the key that signed the challenge, with a way
/// out. The fake My Signet signs the challenge as `persona_keys(name)`.
#[test]
fn done_and_settings_show_the_key_that_signed_the_challenge_and_a_way_out() {
    use crate::online::fake_signer::persona_keys;
    use crate::online::persona::short_npub;
    let net = FakeNetwork::new();
    let signer_key = persona_keys("Ada").public_key();
    let mut e = engine_for(online("who-done", &net, Some("Ada")), Box::new(SignInScreen::welcome(After::Home)));
    assert!(e.with_screen::<SignInScreen>(|s, ctx| s.act(SignInAction::Begin, ctx)));
    let deadline = Instant::now() + T;
    while !e.router.screen().as_any_mut().downcast_mut::<SignInScreen>().is_some_and(|s| matches!(s.stage(), Stage::Done { .. })) {
        assert!(Instant::now() < deadline, "never reached Done");
        frame(&mut e);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(e.online.persona(), Some(signer_key), "the signed-in persona is the authEvent's pubkey");
    assert!(paints(&mut e, &short_npub(&signer_key)), "Done shows that key");
    assert!(paints(&mut e, "Not you? Sign out"));
    // The link asks for a second tap, then signs out and goes back to the welcome.
    assert!(e.with_screen::<SignInScreen>(|s, ctx| s.act(SignInAction::SignOut, ctx)));
    assert!(e.online.signed_in(), "one tap only arms it");
    assert!(e.with_screen::<SignInScreen>(|s, ctx| s.act(SignInAction::SignOut, ctx)));
    assert!(!e.online.signed_in());
    assert_eq!(e.router.screen().as_any_mut().downcast_mut::<SignInScreen>().map(|s| s.stage().clone()), Some(Stage::Welcome));

    // Settings shows it too.
    let net = FakeNetwork::new();
    let mut o = online("who-settings", &net, Some("Ada"));
    assert!(o.sign_in_blocking(T));
    let mut e = engine_for(o, Box::new(SettingsScreen::new()));
    assert_eq!(e.online.persona(), Some(signer_key));
    for _ in 0..3 {
        frame(&mut e);
    }
    assert!(paints(&mut e, &short_npub(&signer_key)), "Settings shows the key");
    assert!(paints(&mut e, "Not you? Sign out"));
}

#[test]
fn sign_in_cancel_returns_to_welcome() {
    let mut h = Harness::new();
    let mut s = SignInScreen::welcome(After::Home);
    let _ = s.act(SignInAction::Begin, &mut h.ctx(0.0, 0.0));
    let _ = s.act(SignInAction::Cancel, &mut h.ctx(0.0, 0.0));
    assert_eq!(s.stage(), &Stage::Welcome);
    assert!(!h.online.signed_in());
}

#[test]
fn opening_my_signet_uses_the_platform() {
    let net = FakeNetwork::new();
    let mut h = Harness::with_online(online("open", &net, Some("Bea")));
    h.online.fake_delay = 60.0;
    let mut s = SignInScreen::welcome(After::Home);
    let _ = s.act(SignInAction::Begin, &mut h.ctx(0.0, 0.0));
    pump(&mut s, &mut h, T, |s, _| !matches!(s.stage(), Stage::Waiting { status: crate::ui::screens::signin::Status::Preparing }));
    let _ = s.act(SignInAction::OpenMySignet, &mut h.ctx(0.0, 0.0));
    let rec = h.online.platform.recorded().unwrap();
    assert_eq!(rec.opened.len(), 1);
    assert!(rec.opened[0].starts_with("https://mysignet.app/?auth=1&challenge="));
}

#[test]
fn opening_my_signet_the_other_way_uses_the_app_link() {
    let net = FakeNetwork::new();
    let mut h = Harness::with_online(online("open-other", &net, Some("Dee")));
    h.online.fake_delay = 60.0;
    let mut s = SignInScreen::welcome(After::Home);
    let _ = s.act(SignInAction::BeginOther, &mut h.ctx(0.0, 0.0));
    pump(&mut s, &mut h, T, |s, _| !matches!(s.stage(), Stage::Waiting { status: crate::ui::screens::signin::Status::Preparing }));
    let _ = s.act(SignInAction::OpenMySignet, &mut h.ctx(0.0, 0.0));
    let rec = h.online.platform.recorded().unwrap();
    assert!(rec.opened[0].starts_with("https://mysignet.app/?nostrconnect="));
}

// ─── Join ───────────────────────────────────────────────────────────────────

#[test]
fn join_keypad_takes_only_code_characters() {
    let mut h = signed_in_harness("Kay");
    let mut j = JoinScreen::new();
    for c in "ab1O0cI".chars() {
        let _ = j.act(JoinAction::Key(c), &mut h.ctx(0.0, 0.0));
    }
    assert_eq!(j.code, "ABC", "1, O, 0, I are not code characters");
    assert_eq!(j.hint(), Some("Codes never use I. Try again."), "told as it is typed, the last bad key was I");
    let _ = j.act(JoinAction::Key('7'), &mut h.ctx(0.0, 0.0));
    assert_eq!(j.hint(), Some("Codes are letters only, no numbers."));
    for c in [' ', '-'] {
        let _ = j.act(JoinAction::Key(c), &mut h.ctx(0.0, 0.0));
    }
    assert_eq!(j.code, "ABC", "spaces and hyphens are ignored");
    let _ = j.act(JoinAction::Submit, &mut h.ctx(0.0, 0.0));
    assert_eq!(j.stage, JoinStage::Entry, "an incomplete code doesn't submit");
    let _ = j.act(JoinAction::Backspace, &mut h.ctx(0.0, 0.0));
    assert_eq!(j.code, "AB");
    for c in "c-d e f g".chars() {
        let _ = j.act(JoinAction::Key(c), &mut h.ctx(0.0, 0.0));
    }
    assert_eq!(j.code, "ABCDEF", "capped at six");
    let _ = j.act(JoinAction::Submit, &mut h.ctx(0.0, 0.0));
    assert!(matches!(j.stage, JoinStage::Connecting { step: 0, .. }));
    // Nobody hosts that code on the (fake) relays: it fails with friendly text.
    pump(&mut j, &mut h, Duration::from_secs(40), |j, _| matches!(j.stage, JoinStage::Failed { .. }));
    let JoinStage::Failed { reason } = j.stage.clone() else { unreachable!() };
    assert!(!reason.contains('['), "stage suffix stripped: {reason}");
    let t = j.act(JoinAction::Nearby, &mut h.ctx(0.0, 0.0));
    assert_eq!(kind_of(&t), Some(ScreenKind::Nearby));
}

#[test]
fn the_join_paste_button_takes_a_bare_code_the_copied_line_or_a_link() {
    let mut h = signed_in_harness("Pat");
    let line = crate::online::invite_link::copy_line("KWTQPM").unwrap();
    for (clip, want) in [
        ("kwt qpm", Some("KWTQPM")),
        ("KWT-QPM", Some("KWTQPM")),
        (line.as_str(), Some("KWTQPM")),
        ("twangthang://join#KWTQPM", Some("KWTQPM")),
        ("https://decented.org/twang/join#KWTQPM.ff00", Some("KWTQPM")),
        ("see you at nine", None),
        ("K7W3QP", None),
    ] {
        let mut j = JoinScreen::new();
        let _ = h.online.platform.copy_text(clip);
        let _ = j.act(JoinAction::Paste, &mut h.ctx(0.0, 0.0));
        match want {
            Some(code) => {
                assert_eq!(j.code, code, "{clip:?}");
                assert_eq!(j.stage, JoinStage::Entry, "a paste fills the slots; the player taps Join");
            }
            None => {
                assert_eq!(j.code, "", "{clip:?}");
                assert_eq!(j.hint(), Some(crate::ui::screens::join::NO_CODE_ON_CLIPBOARD));
            }
        }
    }
}

#[test]
fn nearby_and_join_say_when_a_vpn_blocks_local_connections() {
    let mut h = signed_in_harness("Vee");
    assert!(!h.online.lan_blocked());
    h.online.force_lan_blocked = true;
    assert!(h.online.lan_blocked());
    assert_eq!(decented_net::VPN_BLOCKS_LAN, "Your VPN blocks local connections; turn it off or allow LAN to play nearby");
}

#[test]
fn confirm_step_can_be_declined() {
    let mut h = Harness::new();
    let mut j = JoinScreen::demo_confirm("Alex", "q8x2k4fd");
    let _ = j.act(JoinAction::Decline, &mut h.ctx(0.0, 0.0));
    assert_eq!(j.stage, JoinStage::Entry);
    let t = j.act(JoinAction::Back, &mut h.ctx(0.0, 0.0));
    assert_eq!(kind_of(&t), Some(ScreenKind::Home));
}

// ─── Lobby (demo transport) ─────────────────────────────────────────────────

#[test]
fn host_lobby_kicks_shares_invites_and_starts() {
    let mut h = signed_in_harness("Hosty");
    let m = OnlineMatch::demo_host("Hosty", 0, &[("Sam", 1), ("Jo", 2)], 1);
    let mut l = LobbyScreen::with(m).with_demo_code("KWTQPM");
    let lobby = l.session().unwrap().lobby().unwrap();
    assert_eq!((lobby.players.len(), lobby.pending.len()), (3, 1));
    // Share → the platform gets the invite link.
    let _ = l.act(LobbyAction::Share, &mut h.ctx(0.0, 0.0));
    let shared = h.online.platform.recorded().unwrap().shared.clone();
    assert_eq!(shared.len(), 1);
    assert_eq!(shared[0], "Join my Twang Thang game: KWT QPM  twangthang://join#KWTQPM", "the share text is the copy line, with a scheme link and no website");
    assert_eq!(crate::online::invite_link::extract_code(&shared[0]).as_deref(), Some("KWTQPM"));
    assert_eq!(l.invite_url().as_deref(), Some("twangthang://join#KWTQPM"), "the QR carries the scheme link");
    // Copy → the clipboard gets the same line, and a toast says so.
    let _ = l.act(LobbyAction::Copy, &mut h.ctx(0.0, 0.0));
    assert_eq!(h.online.platform.recorded().unwrap().copied, vec![shared[0].clone()]);
    assert_eq!(l.toast_text(), Some("Copied"));
    // Kick the pending joiner and one player.
    let pend = lobby.pending[0].peer;
    let _ = l.act(LobbyAction::KickPending(pend), &mut h.ctx(0.0, 0.0));
    let jo = lobby.players.iter().find(|p| p.name == "Jo").unwrap().slot;
    let _ = l.act(LobbyAction::Kick(jo), &mut h.ctx(0.0, 0.0));
    let after = l.session().unwrap().lobby().unwrap();
    assert_eq!((after.players.len(), after.pending.len()), (2, 0));
    // The host can't kick itself.
    let me = l.session().unwrap().my_slot();
    let _ = l.act(LobbyAction::Kick(me), &mut h.ctx(0.0, 0.0));
    assert_eq!(l.session().unwrap().lobby().unwrap().players.len(), 2);
    // Invite friends: a My Signet contact I haven't played with gets the code (share sheet).
    h.online.demo_contacts = Some(vec![decented_signet::Contact {
        id: "c".repeat(32),
        display_name: "Casey".into(),
        identities: vec![nostr::Keys::generate().public_key()],
        tier: Some(decented_signet::Tier::Kin),
        blocked: false,
    }]);
    let _ = l.act(LobbyAction::OpenInvites, &mut h.ctx(0.0, 0.0));
    assert!(l.sheet_open);
    let _ = l.act(LobbyAction::Friends(crate::ui::screens::friends_list::PanelAction::SendCode("c".repeat(32))), &mut h.ctx(0.0, 0.0));
    assert_eq!(h.online.platform.recorded().unwrap().shared.len(), 2);
    let _ = l.act(LobbyAction::CloseInvites, &mut h.ctx(0.0, 0.0));
    // Start → countdown → the game screen.
    let _ = l.act(LobbyAction::Start, &mut h.ctx(0.0, 0.0));
    let mut went = None;
    for _ in 0..120 {
        let t = l.update(&mut h.ctx(1.0 / 60.0, 0.0));
        if let Some(k) = kind_of(&t) {
            went = Some(k);
            break;
        }
    }
    assert_eq!(went, Some(ScreenKind::Game));
}

#[test]
fn lobby_leave_goes_home() {
    let mut h = Harness::new();
    let mut l = LobbyScreen::with(OnlineMatch::demo_host("Solo", 0, &[], 0));
    let _ = l.act(LobbyAction::Start, &mut h.ctx(0.0, 0.0));
    for _ in 0..10 {
        let _ = l.update(&mut h.ctx(1.0 / 60.0, 0.0));
    }
    assert!(!matches!(l.session().unwrap().me().phase(), twang_session::ClientPhase::Countdown | twang_session::ClientPhase::Playing), "one player can't start");
    let t = l.act(LobbyAction::Leave, &mut h.ctx(0.0, 0.0));
    assert_eq!(kind_of(&t), Some(ScreenKind::Home));
}

// ─── Nearby, Notice, Tutorial, Settings, Dev panel ──────────────────────────

#[test]
fn nearby_lists_rooms_and_routes() {
    let mut h = signed_in_harness("Nia");
    let room = decented_net::LanRoom {
        name: "Alex".into(),
        code: "KWTQPM".into(),
        player_count: 2,
        max_players: 8,
        addr: "127.0.0.1:9".parse().unwrap(),
        token: "00".repeat(32),
    };
    let mut n = NearbyScreen::with_rooms(vec![room]);
    let t = n.act(NearbyAction::Join(0), &mut h.ctx(0.0, 0.0));
    assert_eq!(kind_of(&t), Some(ScreenKind::Join));
    assert_eq!(kind_of(&NearbyScreen::new().act(NearbyAction::JoinWithCode, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Join));
    assert_eq!(kind_of(&NearbyScreen::new().act(NearbyAction::Back, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Home));
    // A live browser starts listening on the first update.
    let mut live = NearbyScreen::new();
    let _ = live.update(&mut h.ctx(1.0 / 60.0, 0.0));
    assert!(h.online.platform.recorded().unwrap().multicast, "multicast lock held while browsing");
    let _ = live.act(NearbyAction::Back, &mut h.ctx(0.0, 0.0));
    assert!(!h.online.platform.recorded().unwrap().multicast);
}

#[test]
fn notices_route_home_or_nearby() {
    let mut n = NoticeScreen::host_left();
    assert_eq!(kind_of(&n.act(NoticeAction::Home)), Some(ScreenKind::Home));
    let mut n = NoticeScreen::lost_connection("TimedOut");
    assert_eq!(kind_of(&n.act(NoticeAction::Nearby)), Some(ScreenKind::Nearby));
    assert_eq!(NoticeScreen::lost_connection("Kicked").kind, crate::ui::screens::notice::NoticeKind::Removed);
}

// ─── The Academy ────────────────────────────────────────────────────────────

use crate::game::academy::{lesson, AcademyProgress, CHAPTERS, LESSONS};
use crate::game::academy_pilot::Skill;
use crate::platform::input::TouchPhase;
use crate::ui::hud::HUD_H;
use crate::game::academy_run::Phase as LessonPhase;
use crate::ui::screens::academy::{AcademyAction, AcademyScreen, Beat, View};
use twang_core::Vec2;

/// Put (or move) the two thumbs at field points `a` and `b`, as a phone sees them.
fn thumbs_at(h: &mut Harness, a: Vec2, b: Vec2) {
    let vp = h.ctx(0.0, HUD_H).viewport;
    for (id, f) in [(1u64, a), (2u64, b)] {
        let p = vp.to_screen(f);
        h.thumbs.touch(id, TouchPhase::Started, p);
        h.thumbs.touch(id, TouchPhase::Moved, p);
    }
}

fn thumbs_up(h: &mut Harness) {
    for id in [1u64, 2u64] {
        h.thumbs.touch(id, TouchPhase::Ended, Vec2::ZERO);
    }
    h.thumbs.advance_clock(1.0); // frames here run faster than real time: let the lift grace pass
}

fn aca_frame(s: &mut AcademyScreen, h: &mut Harness) {
    let _ = s.update(&mut h.ctx(1.0 / 60.0, HUD_H));
}

fn aca_run(s: &mut AcademyScreen, h: &mut Harness, secs: f32) {
    for _ in 0..(secs * 60.0) as usize {
        aca_frame(s, h);
    }
}

/// An Academy screen on its own scratch data dir, so saved progress never meets another test's.
fn aca_harness(tag: &str) -> Harness {
    let mut h = Harness::new();
    h.data_dir = temp_dir(tag);
    std::fs::create_dir_all(&h.data_dir).unwrap();
    h
}

#[test]
fn a_lesson_is_split_then_alone_then_saves_and_moves_on() {
    let mut h = aca_harness("aca-flow");
    // Lesson 1 (Catch), played by the scripted right action (the thumbs never lift).
    let mut s = AcademyScreen::at_lesson(1).with_pilot(lesson(1).unwrap().skill);
    assert!(s.demo_playing(), "the demo is in the top half from the first frame");
    let mut phases = vec![s.run().unwrap().phase()];
    for _ in 0..(60 * 60) {
        aca_frame(&mut s, &mut h);
        if s.lesson_id() == Some(2) {
            break;
        }
        if let Some(r) = s.run() {
            if phases.last() != Some(&r.phase()) {
                phases.push(r.phase());
            }
        }
    }
    assert_eq!(phases, [LessonPhase::Split, LessonPhase::Rising, LessonPhase::Solo], "watch, then do");
    assert_eq!(s.lesson_id(), Some(2), "the next lesson starts by itself");
    let saved = AcademyProgress::load(&h.data_dir);
    assert!(saved.is_done(1) && !saved.is_done(2), "saved per lesson: {:?}", saved.done);
}

#[test]
fn the_demo_leads_the_player_and_goes_when_the_player_is_alone() {
    let mut h = aca_harness("aca-lead");
    let mut s = AcademyScreen::at_lesson(2).with_pilot(lesson(2).unwrap().skill);
    let (mut demo_first, mut player_first) = (None, None);
    for f in 0..(60 * 20) {
        aca_frame(&mut s, &mut h);
        let r = s.run().unwrap();
        if demo_first.is_none() && r.demo_sim().is_some_and(|d| !d.balls().is_empty()) {
            demo_first = Some(f);
        }
        if player_first.is_none() && s.ball_count() > 0 {
            player_first = Some(f);
        }
        if r.phase() == LessonPhase::Solo {
            break;
        }
    }
    assert!(demo_first.unwrap() < player_first.unwrap(), "the demo's ball comes first: {demo_first:?} {player_first:?}");
    assert!(!s.demo_playing() && s.run().unwrap().demo_alpha() == 0.0, "no demo once alone");
}

/// Seconds a pilot needs for every lesson of the Academy, start to start of the next (the demo,
/// the player's turn, the "Nice!" beat). Nobody presses anything.
fn academy_pilot_times(h: &mut Harness) -> Vec<(u8, f32)> {
    let mut out = Vec::new();
    for l in LESSONS.iter() {
        let mut s = AcademyScreen::at_lesson(l.id).with_pilot(l.skill);
        let mut t = 0.0f32;
        for _ in 0..(60 * 120) {
            aca_frame(&mut s, h);
            t += 1.0 / 60.0;
            if s.lesson_id() != Some(l.id) {
                break;
            }
        }
        assert!(s.lesson_id() != Some(l.id), "lesson {} ({}) never finished", l.id, l.title);
        out.push((l.id, t));
    }
    out
}

#[test]
fn the_academy_is_quick_for_a_pilot() {
    let mut h = aca_harness("aca-time");
    let times = academy_pilot_times(&mut h);
    let total: f32 = times.iter().map(|t| t.1).sum();
    eprintln!("ACADEMY_PILOT_SECS total {total:.1} over {} lessons", times.len());
    for (id, t) in &times {
        eprintln!("  {id:>2} {t:>5.1} s");
    }
    // 0.8.1 took 422.0 s by this measure and 0.8.3 about 166 s of sim time: 11 lessons and their
    // one-second "Nice!" beats now fit in about two and a half minutes.
    assert!(total <= 150.0, "the Academy takes a pilot {total:.1} s");
}

#[test]
fn chapter_one_plays_in_order_and_ends_on_a_card() {
    let mut h = aca_harness("aca-ch1");
    let mut s = AcademyScreen::at_lesson(1).with_own_pilots();
    let mut seen = vec![1u8];
    for _ in 0..(60 * 120) {
        aca_frame(&mut s, &mut h);
        if let Some(id) = s.lesson_id() {
            if seen.last() != Some(&id) {
                seen.push(id);
            }
        }
        if s.view == View::ChapterEnd(1) {
            break;
        }
    }
    assert_eq!(seen, [1, 2, 3, 4], "no buttons between lessons");
    assert_eq!(s.view, View::ChapterEnd(1), "the last lesson of the chapter ends on its card");
    let p = AcademyProgress::load(&h.data_dir);
    assert!((1..=4).all(|i| p.is_done(i)), "{:?}", p.done);
}

#[test]
fn after_a_lesson_the_player_goes_to_the_first_one_not_done() {
    let mut h = aca_harness("aca-next");
    // Lessons 2 and 3 are done already (a migrated save): finishing 1 goes to 4, not to 2.
    let mut p = AcademyProgress::default();
    p.complete(2);
    p.complete(3);
    p.save(&h.data_dir);
    let mut s = AcademyScreen::at_lesson(1).with_own_pilots();
    for _ in 0..(60 * 40) {
        aca_frame(&mut s, &mut h);
        if s.lesson_id() != Some(1) {
            break;
        }
    }
    assert_eq!(s.lesson_id(), Some(4), "Next goes to current(), not id + 1");
    // The chapter card's Next does the same: chapter 3 is done already, so Next from chapter 2 starts lesson 11.
    let mut all = AcademyProgress::default();
    for l in LESSONS.iter().filter(|l| l.id <= 10) {
        all.complete(l.id);
    }
    all.save(&h.data_dir);
    let mut s = AcademyScreen::at_chapter_end(2);
    aca_frame(&mut s, &mut h);
    let _ = s.act(AcademyAction::NextChapter, &mut h.ctx(0.0, 0.0));
    assert_eq!(s.lesson_id(), Some(11));
}

#[test]
fn a_missed_ball_costs_nothing_and_comes_back() {
    let mut h = aca_harness("aca-miss");
    // No thumbs at all: every ball goes past. A pilot never pauses.
    let mut s = AcademyScreen::at_lesson(2).with_pilot(Skill::idle());
    let mut said = false;
    let mut served = 0;
    let mut last = 0;
    for _ in 0..(60 * 20) {
        aca_frame(&mut s, &mut h);
        said |= s.hint() == Some(crate::game::academy_run::Hint::Retry);
        let n = s.ball_count();
        if n > last {
            served += 1;
        }
        last = n;
        assert_eq!(s.frame_params().flash[3], 0.0, "a miss is not a red flash");
        assert_eq!(s.lesson_id(), Some(2), "a miss does not end or restart the lesson");
    }
    assert!(said, "a miss says Try again");
    assert!(served >= 2, "the ball came back ({served} served)");
    assert!(AcademyProgress::load(&h.data_dir).done.is_empty(), "nothing is lost, nothing is saved");
}

#[test]
fn lifting_the_thumbs_pauses_and_putting_them_back_carries_on() {
    let mut h = aca_harness("aca-pause");
    let mut s = AcademyScreen::at_lesson(3);
    let hold = |h: &mut Harness, x: f32| thumbs_at(h, Vec2::new(x - 0.34, 0.25), Vec2::new(x + 0.34, 0.25));
    for _ in 0..(60 * 10) {
        let x = s.lowest_ball().map_or(0.5, |(p, v)| if v.y < -1e-3 { p.x + v.x * ((p.y - 0.4) / -v.y).max(0.0) } else { 0.5 }).clamp(0.34, 0.66);
        hold(&mut h, x);
        aca_frame(&mut s, &mut h);
        if s.lowest_ball().is_some_and(|(p, _)| p.y < 0.9) {
            break;
        }
    }
    let y = s.lowest_ball().expect("a ball is served").0.y;
    let t = s.lesson_secs();
    thumbs_up(&mut h);
    aca_run(&mut s, &mut h, 2.0);
    assert!(s.is_paused(), "thumbs up pauses");
    assert_eq!(s.lowest_ball().unwrap().0.y, y, "the ball froze");
    assert_eq!(s.lesson_secs(), t);
    hold(&mut h, 0.5);
    aca_run(&mut s, &mut h, 0.5);
    assert!(!s.is_paused());
    assert!(s.lowest_ball().is_none_or(|(p, _)| p.y < y), "and the ball moves again");
}

#[test]
fn nothing_starts_until_the_thumbs_are_down() {
    let mut h = aca_harness("aca-gate");
    // Catch waits for two thumbs ("Two thumbs down."): no ball, no pause.
    let mut s = AcademyScreen::at_lesson(1);
    aca_run(&mut s, &mut h, 3.0);
    assert!(s.run().unwrap().waiting_for_thumbs() && s.ball_count() == 0 && !s.is_paused());
    assert_eq!(s.run().unwrap().pre_line(), Some("Two thumbs down."));
    // Any other lesson holds still, with the circles up, until they are.
    let mut s = AcademyScreen::at_lesson(2);
    aca_run(&mut s, &mut h, 3.0);
    assert!(s.is_paused() && s.ball_count() == 0 && s.lesson_secs() == 0.0);
}

#[test]
fn lessons_and_chapters_unlock_in_order_and_continue_resumes() {
    let mut h = aca_harness("aca-unlock");
    let mut s = AcademyScreen::from_home();
    aca_frame(&mut s, &mut h);
    assert_eq!(s.view, View::Map);
    // Fresh: only lesson 1 and chapter 1 are open.
    let _ = s.act(AcademyAction::OpenChapter(2), &mut h.ctx(0.0, 0.0));
    assert_eq!(s.view, View::Map, "chapter 2 is locked");
    let _ = s.act(AcademyAction::OpenLesson(5), &mut h.ctx(0.0, 0.0));
    assert_eq!(s.view, View::Map, "lesson 5 is locked");
    let _ = s.act(AcademyAction::OpenChapter(1), &mut h.ctx(0.0, 0.0));
    assert_eq!(s.view, View::Chapter(1));
    let _ = s.act(AcademyAction::OpenLesson(2), &mut h.ctx(0.0, 0.0));
    assert_eq!(s.view, View::Chapter(1), "lessons open in order within a chapter");
    let _ = s.act(AcademyAction::OpenLesson(1), &mut h.ctx(0.0, 0.0));
    assert_eq!(s.lesson_id(), Some(1));
    // Chapter 1 done and part of chapter 2: Continue resumes at the first unfinished lesson.
    let mut p = AcademyProgress::default();
    for id in 1..=5 {
        p.complete(id);
    }
    p.save(&h.data_dir);
    let mut s = AcademyScreen::from_home();
    aca_frame(&mut s, &mut h);
    assert!(s.progress().unwrap().chapter_unlocked(2) && !s.progress().unwrap().chapter_unlocked(3));
    let _ = s.act(AcademyAction::Continue, &mut h.ctx(0.0, 0.0));
    assert_eq!(s.lesson_id(), Some(6));
    // A finished lesson can be replayed.
    let mut s = AcademyScreen::from_home();
    aca_frame(&mut s, &mut h);
    let _ = s.act(AcademyAction::OpenChapter(1), &mut h.ctx(0.0, 0.0));
    let _ = s.act(AcademyAction::OpenLesson(4), &mut h.ctx(0.0, 0.0));
    assert_eq!(s.lesson_id(), Some(4));
    assert_eq!(LESSONS.len(), 11);
    assert_eq!(CHAPTERS.len(), 4);
}

#[test]
fn a_newer_versions_progress_shows_empty_with_a_note_and_is_never_written() {
    let mut h = aca_harness("aca-future");
    let file = h.data_dir.join(AcademyProgress::FILE);
    let text = "{\"version\":9,\"done\":{\"catch\":true}}";
    std::fs::write(&file, text).unwrap();
    let mut s = AcademyScreen::from_home();
    assert_eq!(s.future_note(), None, "nothing is read before the first frame");
    aca_frame(&mut s, &mut h);
    assert_eq!(s.future_note(), Some("Progress from a newer version of Twang Thang isn't saved here."));
    assert!(s.progress().unwrap().done.is_empty() && s.progress().unwrap().current() == 1, "its ids are not read as ours");
    // A lesson can still be played through; it is not saved over the newer file.
    let _ = s.act(AcademyAction::Continue, &mut h.ctx(0.0, 0.0));
    let mut s = s.with_own_pilots();
    aca_run(&mut s, &mut h, 20.0);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text, "the newer file is untouched");
    // A normal save has no note.
    let mut h2 = aca_harness("aca-no-future");
    let mut s = AcademyScreen::from_home();
    aca_frame(&mut s, &mut h2);
    assert_eq!(s.future_note(), None);
}

#[test]
fn skip_and_back_leave_at_any_time() {
    let mut h = aca_harness("aca-skip");
    let mut c = h.ctx(0.0, HUD_H);
    // The map: Back goes to where it was opened from.
    assert_eq!(kind_of(&AcademyScreen::new().act(AcademyAction::Skip, &mut c)), Some(ScreenKind::Training));
    assert_eq!(kind_of(&AcademyScreen::new().back(&mut c)), Some(ScreenKind::Training));
    assert_eq!(kind_of(&AcademyScreen::from_home().act(AcademyAction::Skip, &mut c)), Some(ScreenKind::Home));
    assert_eq!(kind_of(&AcademyScreen::from_home().back(&mut c)), Some(ScreenKind::Home));
    // A lesson: Skip and Back go back to the map, in any phase.
    let mut s = AcademyScreen::at_lesson(9);
    assert!(s.act(AcademyAction::Skip, &mut c).is_none());
    assert_eq!(s.view, View::Map);
    let mut s = AcademyScreen::at_lesson(1);
    assert!(s.back(&mut c).is_none());
    assert_eq!(s.view, View::Map);
    // A chapter's lessons: Back to the map.
    let mut s = AcademyScreen::from_home().with_progress(AcademyProgress::default());
    let _ = s.act(AcademyAction::OpenChapter(1), &mut c);
    assert!(s.back(&mut c).is_none() && s.view == View::Map);
    // The first-launch offer: Skip goes Home, the big button starts lesson 1; leaving then goes Home.
    assert_eq!(kind_of(&AcademyScreen::offer().act(AcademyAction::Skip, &mut c)), Some(ScreenKind::Home));
    let mut o = AcademyScreen::offer();
    assert!(o.is_offer());
    assert!(o.act(AcademyAction::Begin, &mut c).is_none());
    assert!(!o.is_offer() && o.lesson_id() == Some(1));
    assert_eq!(kind_of(&o.act(AcademyAction::Skip, &mut c)), Some(ScreenKind::Home));
    // Both Home and Training open it.
    assert_eq!(kind_of(&HomeScreen::new().act(HomeAction::HowToPlay, &mut c)), Some(ScreenKind::Academy));
}

#[test]
fn chapter_end_cards_go_on_link_to_the_matching_drill_and_the_last_one_offers_the_next_steps() {
    let mut h = aca_harness("aca-end");
    let mut done = AcademyProgress::default();
    for id in 1..=4 {
        done.complete(id);
    }
    done.save(&h.data_dir);
    // Next starts the first lesson not done yet.
    let mut s = AcademyScreen::at_chapter_end(1);
    aca_frame(&mut s, &mut h);
    let _ = s.act(AcademyAction::NextChapter, &mut h.ctx(0.0, 0.0));
    assert_eq!(s.lesson_id(), Some(5));
    // Done leaves; the links open the drills: chapter 2 Catch, Fire and Snap, chapter 3 Split.
    assert_eq!(crate::game::academy::chapter(1).unwrap().link, crate::game::academy::Link::None);
    for (ch, drills) in [(2u8, vec![DrillKind::Catch, DrillKind::Fire, DrillKind::Snap]), (3, vec![DrillKind::Split])] {
        let links = match crate::game::academy::chapter(ch).unwrap().link {
            crate::game::academy::Link::Drills(d) => d.to_vec(),
            other => panic!("chapter {ch}: {other:?}"),
        };
        assert_eq!(links, drills, "chapter {ch}");
        for d in links {
            assert_eq!(kind_of(&AcademyScreen::at_chapter_end(ch).act(AcademyAction::Drill(d), &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Drill));
        }
    }
    assert_eq!(crate::game::academy::chapter(4).unwrap().link, crate::game::academy::Link::Practice);
    assert_eq!(kind_of(&AcademyScreen::at_chapter_end(1).act(AcademyAction::Done, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Training));
    // The final card: Climb, Practice game and Training (and Done).
    let mut f = AcademyScreen::at_chapter_end(4);
    assert_eq!(kind_of(&f.act(AcademyAction::Climb, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::ClimbMap));
    assert_eq!(kind_of(&f.act(AcademyAction::Practice, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Game));
    assert_eq!(kind_of(&f.act(AcademyAction::Training, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Training));
    assert_eq!(kind_of(&f.act(AcademyAction::Done, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Training));
}

#[test]
fn the_watch_lessons_have_a_demo_and_end_by_themselves() {
    let mut h = aca_harness("aca-watch");
    // Snaps: only the demo is on screen, nobody needs thumbs, and after one loop the chapter ends on its card.
    let mut s = AcademyScreen::at_lesson(7);
    aca_run(&mut s, &mut h, 2.0);
    assert!(s.demo_playing() && s.beat() == Some(Beat::Watch) && !s.is_paused());
    assert!(!s.run().unwrap().player_shown() && s.ball_count() == 0, "the player's field is not there");
    aca_run(&mut s, &mut h, 20.0);
    assert_eq!(s.view, View::ChapterEnd(2));
    assert!(AcademyProgress::load(&h.data_dir).is_done(7));
    // The hole: the same, and it ends chapter 3.
    let mut s = AcademyScreen::at_lesson(10);
    aca_run(&mut s, &mut h, 2.0);
    assert!(s.demo_playing());
    aca_run(&mut s, &mut h, 20.0);
    assert_eq!(s.view, View::ChapterEnd(3));
    // Wells and bumpers look first (full screen), then it is the player's own field.
    let mut s = AcademyScreen::at_lesson(8).with_pilot(lesson(8).unwrap().skill);
    aca_run(&mut s, &mut h, 1.0);
    assert!(s.demo_playing() && s.beat() == Some(Beat::Watch));
    aca_run(&mut s, &mut h, 12.0);
    assert!(!s.demo_playing() && s.run().unwrap().phase() == LessonPhase::Solo, "the demo hands over after one loop");
}

#[test]
fn first_launch_offers_how_to_play_once() {
    let mut h = Harness::new();
    assert!(!h.profile.onboarded);
    let t = HomeScreen::new().update(&mut h.ctx(1.0 / 60.0, 0.0));
    assert_eq!(kind_of(&t), Some(ScreenKind::Academy));
    assert!(h.profile.onboarded, "the one flag that remembers it");
    let Transition::To(mut s) = t else { unreachable!() };
    assert!(s.as_any_mut().downcast_mut::<AcademyScreen>().unwrap().is_offer());
    // Not again.
    assert!(HomeScreen::new().update(&mut h.ctx(1.0 / 60.0, 0.0)).is_none());
    // Sign-in, opened by choice, never leads there.
    for action in [SignInAction::Continue, SignInAction::Skip] {
        let mut h = Harness::new();
        let t = SignInScreen::welcome(After::Home).act(action, &mut h.ctx(0.0, 0.0));
        assert_eq!(kind_of(&t), Some(ScreenKind::Home), "{action:?}");
    }
}

#[test]
fn settings_shows_the_profile_answer_from_earlier_this_launch_without_asking_again() {
    let mut h = signed_in_harness("Pat");
    let me = h.online.persona().unwrap();
    let mut s = SettingsScreen::new();
    let _ = s.update(&mut h.ctx(1.0 / 60.0, 0.0));
    assert_eq!(s.profile_label(), "My Signet profile", "nothing known yet");
    h.online.profile_public = Some((me, true));
    let mut s = SettingsScreen::new();
    let _ = s.update(&mut h.ctx(1.0 / 60.0, 0.0));
    assert_eq!(
        s.profile_label(),
        "Public profile",
        "the earlier answer, no new check"
    );
    h.online.profile_public = Some((nostr::Keys::generate().public_key(), false));
    let mut s = SettingsScreen::new();
    let _ = s.update(&mut h.ctx(1.0 / 60.0, 0.0));
    assert_eq!(
        s.profile_label(),
        "My Signet profile",
        "another persona's answer is not shown"
    );
}

#[test]
fn settings_copy_touch_log_puts_the_header_and_the_lines_on_the_clipboard() {
    let mut h = Harness::new();
    h.thumbs.touch_with_force(3, TouchPhase::Started, Vec2::new(40.0, 880.0), Some(0.31));
    let mut s = SettingsScreen::new();
    let _ = s.act(SettingsAction::CopyTouchLog, &mut h.ctx(0.0, 0.0));
    let text = h.online.platform.read_clipboard().expect("copied");
    assert!(text.starts_with("Twang Thang touch log\nversion: v"), "{text}");
    assert!(text.contains("press #3 (40.0,880.0) force 0.31 -> slot 0 (free)"), "{text}");
    assert_eq!(s.toast_text(), Some("Touch log copied"));
}

#[test]
fn settings_up_and_down_reorder_the_relays_and_the_order_is_kept_and_used() {
    let mut h = signed_in_harness("Seth");
    let mut s = SettingsScreen::new();
    let before = h.profile.relays.clone();
    assert!(before.len() >= 3);
    let last = before.len() - 1;
    // Up on the top row and down on the bottom row change nothing.
    let _ = s.act(SettingsAction::MoveRelay(0, true), &mut h.ctx(0.0, 0.0));
    let _ = s.act(SettingsAction::MoveRelay(last, false), &mut h.ctx(0.0, 0.0));
    assert_eq!(h.profile.relays, before);
    // Down on the top row: the second relay is now the first choice.
    let _ = s.act(SettingsAction::MoveRelay(0, false), &mut h.ctx(0.0, 0.0));
    let mut want = before.clone();
    want.swap(0, 1);
    assert_eq!(h.profile.relays, want);
    assert_eq!(h.online.relays(), &want[..], "the services take the new order");
    assert_eq!(h.online.updates.check_relays()[..2], want[..2], "and the update check asks them in that order");
    // Up on the last row brings it one place forward.
    let _ = s.act(SettingsAction::MoveRelay(last, true), &mut h.ctx(0.0, 0.0));
    want.swap(last, last - 1);
    assert_eq!(h.profile.relays, want);
    // The order is in the saved profile.
    let loaded = crate::platform::data_dir::Profile::load(&h.data_dir);
    assert_eq!(loaded.relays, want, "the order survives a restart");
}

#[test]
fn a_relay_dot_tap_says_the_last_error_and_the_fallback_notice_follows_the_pool() {
    let mut h = signed_in_harness("Seth");
    let mut s = SettingsScreen::new();
    let pool = h.online.relay_pool();
    let top = h.profile.relays[0].clone();
    let _ = s.act(SettingsAction::ShowRelayHealth(0), &mut h.ctx(0.0, 0.0));
    assert!(s.toast_text().unwrap().contains("not tried yet"), "{:?}", s.toast_text());
    pool.record_failure(&top, "connection refused");
    assert_eq!(h.online.relay_view(&top).dot, decented_relays::Dot::Red);
    let _ = s.act(SettingsAction::ShowRelayHealth(0), &mut h.ctx(0.0, 0.0));
    let said = s.toast_text().unwrap().to_string();
    assert!(said.contains("connection refused") && said.contains(top.trim_start_matches("wss://")), "{said}");
    // The player's own list is all down: the defaults stand in, and it says so.
    h.profile.relays = vec!["wss://mine.example".to_string()];
    h.online.set_relays(h.profile.relays.clone());
    assert_eq!(h.online.relay_notice(), None);
    pool.record_failure("wss://mine.example", "timed out");
    assert_eq!(h.online.relay_notice(), Some("Your relays are unreachable; using defaults"));
    pool.record_success("wss://mine.example", None);
    assert_eq!(h.online.relay_notice(), None, "the notice goes when the player's relay is back");
}

#[test]
fn settings_custom_colour_opens_the_picker_saves_a_clamped_style_and_back_cancels() {
    use twang_session::Style;
    let mut h = signed_in_harness("Seth");
    let mut s = SettingsScreen::new();
    let before = h.profile.style;
    let _ = s.act(SettingsAction::OpenPicker, &mut h.ctx(0.0, 0.0));
    assert!(s.picker_open());
    // Back is Cancel while the picker is open: stays on Settings, nothing changes.
    let t = s.back(&mut h.ctx(0.0, 0.0));
    assert!(t.is_none(), "Back only closes the picker");
    assert!(!s.picker_open());
    assert_eq!(h.profile.style, before);
    // A second Back leaves Settings.
    assert_eq!(kind_of(&s.back(&mut h.ctx(0.0, 0.0))), Some(ScreenKind::Home));
    // Saving: a too-dark custom pair is lifted over the floor, `color` follows, picker closes.
    let mut s = SettingsScreen::new();
    let _ = s.act(SettingsAction::OpenPicker, &mut h.ctx(0.0, 0.0));
    let _ = s.act(SettingsAction::SetStyle(Style::two([10, 10, 60], [255, 140, 60])), &mut h.ctx(0.0, 0.0));
    assert!(!s.picker_open());
    assert!(h.profile.style.is_readable(), "clamped over the brightness floor");
    assert!(!h.profile.style.is_solid());
    assert_eq!(h.profile.color, h.profile.style.nearest_palette());
    // A picker save is kept in the saved list; a palette swatch is not.
    assert_eq!(h.profile.saved_styles, vec![h.profile.style]);
    // A palette swatch is still a solid palette style.
    let _ = s.act(SettingsAction::Color(6), &mut h.ctx(0.0, 0.0));
    assert_eq!(h.profile.style, Style::palette(6));
    assert_eq!(h.profile.color, 6);
    assert_eq!(h.profile.saved_styles.len(), 1, "a swatch is not kept");
    // Wearing a saved combo sets it without reordering; forgetting drops it. Bad indices do nothing.
    let kept = h.profile.saved_styles[0];
    let _ = s.act(SettingsAction::WearSaved(0), &mut h.ctx(0.0, 0.0));
    assert_eq!(h.profile.style, kept);
    let _ = s.act(SettingsAction::WearSaved(7), &mut h.ctx(0.0, 0.0));
    let _ = s.act(SettingsAction::ForgetSaved(7), &mut h.ctx(0.0, 0.0));
    assert_eq!(h.profile.saved_styles, vec![kept]);
    let _ = s.act(SettingsAction::ForgetSaved(0), &mut h.ctx(0.0, 0.0));
    assert!(h.profile.saved_styles.is_empty());
}

#[test]
fn sign_in_custom_colour_opens_the_picker_saves_and_back_cancels() {
    use twang_session::Style;
    let mut h = signed_in_harness("Ada");
    let mut s = SignInScreen::welcome(After::Home);
    let before = h.profile.style;
    let _ = s.act(SignInAction::OpenPicker, &mut h.ctx(0.0, 0.0));
    assert!(s.picker_open());
    assert!(s.back(&mut h.ctx(0.0, 0.0)).is_none(), "Back cancels the picker");
    assert!(!s.picker_open());
    assert_eq!(h.profile.style, before);
    let _ = s.act(SignInAction::OpenPicker, &mut h.ctx(0.0, 0.0));
    let _ = s.act(SignInAction::SetStyle(Style::two([255, 140, 60], [150, 120, 255])), &mut h.ctx(0.0, 0.0));
    assert!(!s.picker_open());
    assert_eq!(h.profile.style, Style::two([255, 140, 60], [150, 120, 255]).clamped());
    assert_eq!(h.profile.color, h.profile.style.nearest_palette());
    assert_eq!(h.profile.saved_styles, vec![h.profile.style], "a picker save is kept");
}

#[test]
fn saved_colours_can_be_edited_in_place_cancelled_and_removed_with_confirmation() {
    use twang_session::Style;
    let mut h = signed_in_harness("Saved colours");
    h.data_dir = temp_dir("saved-colour-management");
    let mut settings = SettingsScreen::new();
    let original = Style::two([255, 140, 60], [150, 120, 255]).clamped();
    let other = Style::two([90, 255, 160], [255, 100, 170]).clamped();
    let replacement = Style::two([255, 210, 70], [80, 210, 255]).clamped();
    h.profile.saved_styles = vec![original, other];
    h.profile.set_style(other);
    settings.act(SettingsAction::EditSaved(0), &mut h.ctx(0.0, 0.0));
    assert!(settings.picker_open());
    settings.back(&mut h.ctx(0.0, 0.0));
    assert_eq!(h.profile.saved_styles, vec![original, other], "cancel never changes the saved combo");
    settings.act(SettingsAction::EditSaved(0), &mut h.ctx(0.0, 0.0));
    settings.act(SettingsAction::SetStyle(replacement), &mut h.ctx(0.0, 0.0));
    assert_eq!(h.profile.saved_styles, vec![replacement, other], "editing preserves the position and the other combos");
    assert_eq!(h.profile.style, other, "editing a colour we are not wearing does not change our look");
    settings.act(SettingsAction::EditSaved(1), &mut h.ctx(0.0, 0.0));
    settings.act(SettingsAction::SetStyle(original), &mut h.ctx(0.0, 0.0));
    assert_eq!(h.profile.style, original, "editing the worn colour updates it too");
    assert_eq!(Profile::load(&h.data_dir).saved_styles, vec![replacement, original]);
    settings.act(SettingsAction::AskRemoveSaved(0), &mut h.ctx(0.0, 0.0));
    assert_eq!(h.profile.saved_styles.len(), 2, "asking never removes anything");
    settings.act(SettingsAction::CancelRemoveSaved, &mut h.ctx(0.0, 0.0));
    assert_eq!(h.profile.saved_styles.len(), 2);
    settings.act(SettingsAction::AskRemoveSaved(0), &mut h.ctx(0.0, 0.0));
    settings.act(SettingsAction::ForgetSaved(0), &mut h.ctx(0.0, 0.0));
    assert_eq!(Profile::load(&h.data_dir).saved_styles, vec![original]);
    assert_eq!(h.profile.style, original);
}

#[test]
fn editing_a_saved_colour_into_an_existing_combo_or_preset_keeps_the_list_unique() {
    use twang_session::Style;
    let a = Style::two([255, 140, 60], [150, 120, 255]).clamped();
    let b = Style::two([90, 255, 160], [255, 100, 170]).clamped();
    let mut profile = Profile { saved_styles: vec![a, b], ..Profile::default() };
    assert!(profile.replace_saved_style(a, b));
    assert_eq!(profile.saved_styles, vec![b]);
    assert!(!profile.replace_saved_style(a, a), "a removed entry cannot be edited by a stale action");
    assert!(profile.replace_saved_style(b, Style::palette(2)));
    assert!(profile.saved_styles.is_empty(), "presets already have their own swatches");
}

#[test]
fn settings_change_profile_relays_and_open_the_dev_panel() {
    let mut h = signed_in_harness("Seth");
    let mut s = SettingsScreen::new();
    let _ = s.act(SettingsAction::Color(6), &mut h.ctx(0.0, 0.0));
    let _ = s.act(SettingsAction::Music(0.25), &mut h.ctx(0.0, 0.0));
    let _ = s.act(SettingsAction::Haptics(false), &mut h.ctx(0.0, 0.0));
    assert_eq!((h.profile.color, h.profile.music_volume, h.profile.haptics), (6, 0.25, false));
    let n = h.profile.relays.len();
    let _ = s.act(SettingsAction::RemoveRelay(0), &mut h.ctx(0.0, 0.0));
    assert_eq!(h.profile.relays.len(), n - 1);
    assert_eq!(h.online.relays(), &h.profile.relays[..]);
    let _ = s.act(SettingsAction::RestoreRelays, &mut h.ctx(0.0, 0.0));
    assert_eq!(h.profile.relays.len(), n);
    // Adding: a bare host gets wss://, the list, the signet/net config and the
    // update check all take it, and it is saved.
    s.set_relay_input("Relay.Example.com");
    let _ = s.act(SettingsAction::AddRelay, &mut h.ctx(0.0, 0.0));
    assert_eq!(h.profile.relays.len(), n + 1);
    assert_eq!(h.profile.relays.last().map(String::as_str), Some("wss://relay.example.com"));
    assert_eq!(s.relay_input(), "", "the field clears after an add");
    assert_eq!(h.online.relays(), &h.profile.relays[..]);
    assert!(h.online.updates.check_relays().contains(&"wss://relay.example.com".to_string()), "the update check asks it too");
    assert!(h.online.updates.check_relays().contains(&crate::release::RELEASE_RELAYS[0].to_string()), "and still the release relays");
    // A repeat, a non-relay and a plain ws:// are refused with a toast, nothing added.
    for bad in ["wss://relay.example.com/", "nonsense", "ws://relay.other.com"] {
        s.set_relay_input(bad);
        let _ = s.act(SettingsAction::AddRelay, &mut h.ctx(0.0, 0.0));
        assert_eq!(h.profile.relays.len(), n + 1, "{bad} refused");
        assert!(s.toast_text().is_some(), "{bad}: said why");
        assert_eq!(s.relay_input(), bad, "the field keeps what was typed");
    }
    let _ = s.act(SettingsAction::RestoreRelays, &mut h.ctx(0.0, 0.0));
    assert_eq!(h.profile.relays.len(), n, "restore drops the added relay");
    assert!(!h.online.updates.check_relays().contains(&"wss://relay.example.com".to_string()));
    assert_eq!(kind_of(&s.act(SettingsAction::DevPanel, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::DevPanel));
    // Sign out takes two taps and rotates the runtime key.
    let before = h.online.runtime_pubkey();
    let _ = s.act(SettingsAction::SignOut, &mut h.ctx(0.0, 0.0));
    assert!(h.online.signed_in(), "first tap only arms");
    let _ = s.act(SettingsAction::SignOut, &mut h.ctx(0.0, 0.0));
    assert!(!h.online.signed_in());
    assert_ne!(h.online.runtime_pubkey(), before, "a new persona gets a new runtime key");
    assert_eq!(s.toast_text(), Some("Signed out."), "it is local: nothing to wait for");
    // The new key can sign in again.
    assert!(h.online.sign_in_blocking(T), "sign in again on the rotated key");
    assert_eq!(kind_of(&s.act(SettingsAction::Back, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Home));
}

#[test]
fn dev_panel_edits_tunables_for_the_next_practice() {
    let mut h = Harness::new();
    let mut d = DevPanelScreen::new();
    let _ = d.act(DevAction::Set("slack_width".into(), 0.27), &mut h.ctx(0.0, 0.0));
    assert!((h.online.dev.tunables.slack_width - 0.27).abs() < 1e-6);
    let t = d.act(DevAction::Play, &mut h.ctx(0.0, 0.0));
    let Transition::To(mut g) = t else { panic!() };
    assert!(g.as_any_mut().downcast_mut::<GameScreen>().is_some_and(|g| g.practice().is_some()));
    let _ = d.act(DevAction::Reset, &mut h.ctx(0.0, 0.0));
    assert_eq!(h.online.dev.tunables.slack_width, twang_core::Tunables::default().slack_width);
    assert_eq!(kind_of(&d.act(DevAction::Back, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Settings));
}

/// "Try in practice" from the panel: slider changes reach the running sim.
#[test]
fn dev_sliders_apply_live_in_practice() {
    let mut h = Harness::new();
    let mut d = DevPanelScreen::new();
    let Transition::To(mut g) = d.act(DevAction::Play, &mut h.ctx(0.0, 0.0)) else { panic!() };
    let sim_slack = |g: &mut Box<dyn Screen>| {
        let g = g.as_any_mut().downcast_mut::<GameScreen>().unwrap();
        g.practice().and_then(|p| p.tunables()).map(|t| t.slack_width)
    };
    for _ in 0..240 {
        let _ = g.update(&mut h.ctx(1.0 / 60.0, 0.0));
    }
    assert_eq!(sim_slack(&mut g), Some(twang_core::Tunables::default().slack_width));
    // Mid-practice: move a slider (what the TUNE overlay does).
    h.online.dev.tunables = crate::ui::screens::dev_panel::set_tunable(&h.online.dev.tunables, "slack_width", 0.29).unwrap();
    let _ = g.update(&mut h.ctx(1.0 / 60.0, 0.0));
    let got = sim_slack(&mut g).unwrap();
    assert!((got - 0.29).abs() < 1e-6, "the running sim took the new value: {got}");
}

// ─── Two engines, real localhost QUIC ───────────────────────────────────────

pub(crate) fn engine_for(online: Online, first: Box<dyn Screen>) -> Engine {
    let profile = Profile { onboarded: true, ..Profile::default() };
    let dir = online.net_config().data_dir.clone();
    Engine::new(first, Audio::silent(), Box::new(NoHaptics::default()), profile, dir, Options::default(), online)
}

pub(crate) fn frame(e: &mut Engine) {
    let out = e.frame(1.0 / 60.0, twang_core::Vec2::new(450.0, 900.0), 1.0, egui::RawInput::default());
    assert!(!out.quit);
}

/// Frame both engines until `done`, with real time passing.
pub(crate) fn run_both(a: &mut Engine, b: &mut Engine, timeout: Duration, what: &str, mut done: impl FnMut(&mut Engine, &mut Engine) -> bool) {
    let deadline = Instant::now() + timeout;
    while !done(a, b) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}: a={:?} b={:?}", a.kind(), b.kind());
        frame(a);
        frame(b);
        std::thread::sleep(Duration::from_millis(4));
    }
}

pub(crate) fn signed_in_engine(tag: &str, net: &FakeNetwork, persona: &str) -> Engine {
    let mut o = online(tag, net, Some(persona));
    assert!(o.sign_in_blocking(T), "{persona} signs in");
    engine_for(o, Box::new(HomeScreen::new()))
}

/// Host from Home; returns the host's LAN address + token once listening.
pub(crate) fn host_from_home(a: &mut Engine) -> (std::net::SocketAddr, String) {
    assert!(a.with_screen::<HomeScreen>(|s, ctx| s.act(HomeAction::Host, ctx)));
    assert_eq!(a.kind(), ScreenKind::Lobby);
    lobby_lan(a)
}

pub(crate) fn lobby_players(e: &mut Engine) -> usize {
    e.router.screen().as_any_mut().downcast_mut::<LobbyScreen>().and_then(|l| l.session()?.lobby()).map(|l| l.players.len()).unwrap_or(0)
}

/// The joiner's Confirm-host stage when its contacts are `contacts(host_persona)`.
fn confirm_stage_with(tag: &str, contacts: impl FnOnce(nostr::PublicKey) -> Vec<decented_signet::Contact>) -> JoinStage {
    let net = FakeNetwork::new();
    let mut a = signed_in_engine(&format!("{tag}-host"), &net, "Alex");
    let mut b = signed_in_engine(&format!("{tag}-joiner"), &net, "Sam");
    b.online.demo_contacts = Some(contacts(crate::online::fake_signer::persona_keys("Alex").public_key()));
    let (addr, token) = host_from_home(&mut a);
    assert!(b.with_screen::<HomeScreen>(|_, ctx| Transition::To(Box::new(JoinScreen::addr(ctx, addr, &token)))));
    run_both(&mut a, &mut b, T, "confirm screen", |_, b| {
        b.router.screen().as_any_mut().downcast_mut::<JoinScreen>().is_some_and(|j| matches!(j.stage, JoinStage::Confirm { .. }))
    });
    b.router.screen().as_any_mut().downcast_mut::<JoinScreen>().unwrap().stage.clone()
}

/// On the Confirm-host screen: the host's name carries the tick only when
/// the host's proven key is one of my contacts; a stranger who typed a
/// contact's name is plain.
#[test]
fn the_confirm_host_screen_ticks_only_a_contact_host() {
    let friend = |name: &str, key| decented_signet::Contact { id: "h".repeat(32), display_name: name.into(), identities: vec![key], tier: Some(decented_signet::Tier::Kith), blocked: false };
    // The host is my contact (under my own label for it): label, tick, tier.
    let JoinStage::Confirm { contact, .. } = confirm_stage_with("c-yes", |alex| vec![friend("Auntie Al", alex)]) else { unreachable!() };
    let c = contact.expect("a contact host");
    assert_eq!((c.name.as_str(), c.tier), ("Auntie Al", Some(decented_signet::Tier::Kith)));
    // A contact is called "Alex" too, but under another key: the host that
    // typed "Alex" is not that contact.
    let JoinStage::Confirm { contact, host, .. } = confirm_stage_with("c-lure", |_| vec![friend("Alex", nostr::Keys::generate().public_key())]) else { unreachable!() };
    assert_eq!((host.name.as_str(), contact), ("Alex", None));
}

#[test]
fn two_engines_host_join_confirm_start_play_and_finish() {
    let net = FakeNetwork::new();
    let mut a = signed_in_engine("host", &net, "Alex");
    let mut b = signed_in_engine("joiner", &net, "Sam");
    let (addr, token) = host_from_home(&mut a);
    assert!(b.with_screen::<HomeScreen>(|_, ctx| Transition::To(Box::new(JoinScreen::addr(ctx, addr, &token)))));
    assert_eq!(b.kind(), ScreenKind::Join);
    // The joiner reaches "Join Alex's game?" with the host's verified persona.
    run_both(&mut a, &mut b, T, "confirm screen", |_, b| {
        b.router.screen().as_any_mut().downcast_mut::<JoinScreen>().is_some_and(|j| matches!(j.stage, JoinStage::Confirm { .. }))
    });
    {
        let j = b.router.screen().as_any_mut().downcast_mut::<JoinScreen>().unwrap();
        let JoinStage::Confirm { host, key_prefix, verified, contact } = j.stage.clone() else { unreachable!() };
        assert_eq!(host.name, "Alex");
        assert!(verified, "host persona verified");
        assert_eq!(contact, None, "Alex is nobody's contact here: no tick");
        let alex = crate::online::fake_signer::persona_keys("Alex").public_key();
        assert_eq!(key_prefix, crate::online::persona::npub_prefix(&alex), "the prefix is the persona's, not the runtime key's");
    }
    // While confirming, the host lists a pending joiner.
    run_both(&mut a, &mut b, T, "pending on host", |a, _| {
        a.router.screen().as_any_mut().downcast_mut::<LobbyScreen>().and_then(|l| l.session()?.lobby()).is_some_and(|l| l.pending.len() == 1)
    });
    assert!(b.with_screen::<JoinScreen>(|s, ctx| s.act(JoinAction::Confirm, ctx)));
    run_both(&mut a, &mut b, T, "both in the lobby", |a, b| b.kind() == ScreenKind::Lobby && lobby_players(a) == 2 && lobby_players(b) == 2);
    // Persona names on both sides.
    let names: Vec<String> = {
        let l = b.router.screen().as_any_mut().downcast_mut::<LobbyScreen>().unwrap();
        l.session().unwrap().lobby().unwrap().players.iter().map(|p| p.name.clone()).collect()
    };
    assert!(names.contains(&"Alex".to_string()) && names.contains(&"Sam".to_string()), "{names:?}");
    // Each side verified the other's persona itself, once the other proved
    // presence (seat presence takes an epoch and a round trip).
    run_both(&mut a, &mut b, T, "both seats proven present", |a, b| {
        let seen = |e: &mut Engine| e.router.screen().as_any_mut().downcast_mut::<LobbyScreen>().and_then(|l| l.session()).map(|m| m.verified_personas().len());
        seen(a) == Some(1) && seen(b) == Some(1)
    });
    let attested = a.router.screen().as_any_mut().downcast_mut::<LobbyScreen>().unwrap().session().unwrap().verified_personas();
    assert_eq!(attested.len(), 1);
    assert_eq!(attested[0].persona, crate::online::fake_signer::persona_keys("Sam").public_key());
    let seen = b.router.screen().as_any_mut().downcast_mut::<LobbyScreen>().unwrap().session().unwrap().verified_personas();
    assert_eq!(seen.len(), 1, "the joiner verified the host's seat");
    assert_eq!(seen[0].persona, crate::online::fake_signer::persona_keys("Alex").public_key());
    // Start: both reach the game scene.
    assert!(a.with_screen::<LobbyScreen>(|s, ctx| s.act(LobbyAction::Start, ctx)));
    run_both(&mut a, &mut b, T, "game scene", |a, b| a.kind() == ScreenKind::Game && b.kind() == ScreenKind::Game);
    // The match started with both seats proven present: each phone recorded the
    // other (and only the other) in its played-with book, with the name its
    // hello gave, the runtime key, the attestation and the inbox relays (v10).
    for (me, other, who, name) in [(&a, &b, "Sam", "Sam"), (&b, &a, "Alex", "Alex")] {
        let book = me.online.played_with().expect("signed in").list();
        assert_eq!(book.len(), 1, "{name}'s seat only: {book:?}");
        let e = &book[0];
        assert_eq!(e.persona_key(), Some(crate::online::fake_signer::persona_keys(who).public_key()));
        assert_eq!((e.name.as_str(), e.games), (name, 1));
        assert_eq!(e.runtime_key(), Some(other.online.runtime_pubkey()));
        assert_eq!(Some(e.attestation.as_str()), other.online.attestation_json().as_deref());
        assert_eq!(e.inbox_relays, other.online.inbox_relays(), "the other's inbox relays came through the match");
        assert!(!e.inbox_relays.is_empty());
    }
    // Play a little, then the joiner leaves: the host wins and gets results.
    let until = Instant::now() + Duration::from_secs(4);
    run_both(&mut a, &mut b, T, "play", |_, _| Instant::now() > until);
    assert!(b.with_screen::<GameScreen>(|g, _| g.leave_match()));
    assert_eq!(b.kind(), ScreenKind::Home);
    let deadline = Instant::now() + Duration::from_secs(30);
    while a.kind() != ScreenKind::Results {
        assert!(Instant::now() < deadline, "host never reached results (at {:?})", a.kind());
        frame(&mut a);
        std::thread::sleep(Duration::from_millis(4));
    }
    // Back to the lobby: the room opens again and a newcomer gets in.
    assert!(a.with_screen::<ResultsScreen>(|s, ctx| s.act_in(ResultsAction::BackToLobby, ctx)));
    assert_eq!(a.kind(), ScreenKind::Lobby);
    let (addr, token) = lobby_lan(&mut a);
    let mut c = signed_in_engine("joiner2", &net, "Kim");
    assert!(c.with_screen::<HomeScreen>(|_, ctx| Transition::To(Box::new(JoinScreen::addr(ctx, addr, &token)))));
    run_both(&mut a, &mut c, T, "newcomer's confirm screen", |_, c| {
        c.router.screen().as_any_mut().downcast_mut::<JoinScreen>().is_some_and(|j| matches!(j.stage, JoinStage::Confirm { .. }))
    });
    assert!(c.with_screen::<JoinScreen>(|s, ctx| s.act(JoinAction::Confirm, ctx)));
    run_both(&mut a, &mut c, T, "newcomer in the lobby", |a, c| c.kind() == ScreenKind::Lobby && lobby_players(a) == 2);
}

/// The hosted lobby's LAN address + current token, once listening.
pub(crate) fn lobby_lan(a: &mut Engine) -> (std::net::SocketAddr, String) {
    let deadline = Instant::now() + T;
    loop {
        frame(a);
        let got = {
            let s = a.router.screen().as_any_mut().downcast_mut::<LobbyScreen>().unwrap();
            let link = s.session().unwrap().link().unwrap().clone();
            link.is_ready().then(|| (link.local_addr(), link.lan_token())).and_then(|(a, t)| Some((a?, t?)))
        };
        if let Some((addr, token)) = got {
            return (std::net::SocketAddr::new(std::net::Ipv4Addr::LOCALHOST.into(), addr.port()), token);
        }
        assert!(Instant::now() < deadline, "host never listened");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn join_stage(e: &mut Engine) -> Option<JoinStage> {
    e.router.screen().as_any_mut().downcast_mut::<JoinScreen>().map(|j| j.stage.clone())
}

fn on_lobby<R>(e: &mut Engine, f: impl FnOnce(&mut LobbyScreen) -> R) -> Option<R> {
    e.router.screen().as_any_mut().downcast_mut::<LobbyScreen>().map(f)
}

/// What each seat's owner is, as this engine's lobby shows it.
fn seats(e: &mut Engine) -> Vec<crate::online::session::Seat> {
    use crate::online::session::Seat;
    on_lobby(e, |l| {
        let m = l.session().unwrap();
        let slots: Vec<_> = m.lobby().map(|l| l.players.iter().map(|p| p.slot).collect()).unwrap_or_default();
        slots.into_iter().map(|s| m.seat(s)).collect::<Vec<Seat>>()
    })
    .unwrap_or_default()
}

fn signed_out_engine(tag: &str, name: &str) -> Engine {
    let mut e = engine_for(online(tag, &FakeNetwork::new(), None), Box::new(HomeScreen::new()));
    e.profile.name = name.into();
    e
}

/// `b` opens Nearby with `a`'s room on the list and taps it, as far as the question.
fn tap_nearby_room(a: &mut Engine, b: &mut Engine, code: &str) {
    let (addr, token) = lobby_lan(a);
    let room = decented_net::LanRoom { name: "Host".into(), code: code.into(), player_count: 1, max_players: 8, addr, token };
    assert!(b.with_screen::<HomeScreen>(|s, ctx| s.act(HomeAction::Nearby, ctx)));
    assert_eq!(b.kind(), ScreenKind::Nearby, "Nearby opens with no sign-in");
    assert!(b.with_screen::<NearbyScreen>(|_, _| Transition::To(Box::new(NearbyScreen::with_rooms(vec![room])))));
    assert!(b.with_screen::<NearbyScreen>(|s, ctx| s.act(NearbyAction::Join(0), ctx)));
    run_both(a, b, T, "the join question", |_, b| matches!(join_stage(b), Some(JoinStage::Confirm { .. } | JoinStage::Failed { .. })));
}

/// Signed out, a player joins a signed-in host's room over the same Wi-Fi:
/// a guest under its typed name, on both phones, with no warning; and with a
/// guest seated the room can't be protected.
#[test]
fn a_signed_out_player_joins_a_signed_in_hosts_room_over_the_lan_as_a_guest() {
    use crate::online::session::Seat;
    let net = FakeNetwork::new();
    let mut a = signed_in_engine("host2", &net, "Ria");
    let mut b = signed_out_engine("anon", "Pip");
    let _ = host_from_home(&mut a);
    tap_nearby_room(&mut a, &mut b, "ABCDEF");
    let Some(JoinStage::Confirm { host, verified, .. }) = join_stage(&mut b) else { panic!("{:?}", join_stage(&mut b)) };
    assert!(verified && host.name == "Ria", "the host is signed in and shows it");
    assert!(b.with_screen::<JoinScreen>(|s, ctx| s.act(JoinAction::Confirm, ctx)));
    run_both(&mut a, &mut b, T, "the guest in the lobby", |a, b| b.kind() == ScreenKind::Lobby && lobby_players(a) == 2 && lobby_players(b) == 2);
    run_both(&mut a, &mut b, T, "both rosters settled", |a, b| [a, b].into_iter().all(|e| matches!(seats(e)[..], [Seat::Present(_), Seat::Guest])));
    let names = on_lobby(&mut a, |l| l.session().unwrap().lobby().unwrap().players.iter().map(|p| p.name.clone()).collect::<Vec<_>>()).unwrap();
    assert_eq!(names, ["Ria", "Pip"]);
    assert!(!on_lobby(&mut b, |l| l.session().unwrap().me().host_problem()).unwrap());
    // Never in the played-with book, on either phone.
    assert!(a.online.played_with().unwrap().list().is_empty());
    assert!(b.online.played_with().is_none_or(|p| p.list().is_empty()));
    // With a guest seated, "Protect this room" is not offered.
    assert!(on_lobby(&mut a, |l| l.session().unwrap().has_guests()).unwrap());
}

/// Both approvals run out while two signed-in players share a room. Each sees
/// the other of a nearby game as a guest, with no warning; a player who joined
/// by code is unverified, as before, on both phones. The host's own seat goes by
/// the room: neutral when it is nearby only, unverified when it is online.
#[test]
fn approvals_that_run_out_in_a_live_room_are_quiet_only_nearby() {
    use crate::online::session::{Seat, SEAT_CLOCK_AHEAD};
    for (nearby, online_room) in [(true, true), (true, false), (false, true)] {
        let net = FakeNetwork::new();
        let hub = decented_net::relay::FakeRelayHub::new();
        let mut a = signed_in_engine(&format!("lapse-host-{nearby}-{online_room}"), &net, "Ria");
        let mut b = signed_in_engine(&format!("lapse-join-{nearby}-{online_room}"), &net, "Pip");
        for e in [&mut a, &mut b] {
            e.online.rendezvous = crate::online::Rendezvous::Fake(hub.clone());
        }
        if online_room {
            let _ = host_from_home(&mut a);
        } else {
            assert!(a.with_screen::<HomeScreen>(|_, ctx| LobbyScreen::host_nearby(ctx)));
        }
        if nearby {
            tap_nearby_room(&mut a, &mut b, "ABCDEF");
        } else {
            run_both(&mut a, &mut b, T, "the code", |a, _| on_lobby(a, |l| l.code().is_some()).unwrap());
            let code = on_lobby(&mut a, |l| l.code()).flatten().unwrap();
            let link = crate::online::invite_link::InviteLink { code };
            assert!(b.with_screen::<HomeScreen>(|_, ctx| JoinScreen::from_link(ctx, &link)));
            run_both(&mut a, &mut b, T, "the join question", |_, b| matches!(join_stage(b), Some(JoinStage::Confirm { .. })));
        }
        assert!(b.with_screen::<JoinScreen>(|s, ctx| s.act(JoinAction::Confirm, ctx)));
        run_both(&mut a, &mut b, T, "both rosters proven", |a, b| [a, b].into_iter().all(|e| e.kind() == ScreenKind::Lobby && matches!(seats(e)[..], [Seat::Present(_), Seat::Present(_)])));
        SEAT_CLOCK_AHEAD.with(|s| s.set(decented_signet::attestation::VALIDITY_SECS + 60));
        for _ in 0..30 {
            frame(&mut a);
            frame(&mut b);
        }
        let (on_a, on_b) = (seats(&mut a), seats(&mut b));
        SEAT_CLOCK_AHEAD.with(|s| s.set(0));
        if nearby {
            assert_eq!((&on_a[1], &on_b[..]), (&Seat::Guest, &[Seat::Guest, Seat::Guest][..]));
        } else {
            assert!(matches!(on_a[1], Seat::Unverified(_)), "{on_a:?}");
            assert!(on_b.iter().all(|s| matches!(s, Seat::Unverified(_))), "{on_b:?}");
        }
        assert_eq!(matches!(on_a[0], Seat::Unverified(_)), online_room, "the host's own seat: {on_a:?}");
        assert_eq!(on_a[0] == Seat::Guest, !online_room, "the host's own seat: {on_a:?}");
        for e in [&mut a, &mut b] {
            let toast = on_lobby(e, |l| l.toast_text().map(str::to_owned)).unwrap();
            assert!(!nearby || toast.is_none(), "{toast:?}");
            assert!(!on_lobby(e, |l| l.session().unwrap().host_problem()).unwrap());
        }
    }
}

/// Nobody signed in at all: one hosts from Nearby, the other joins over the
/// Wi-Fi. No relay is named by either, and the room has no online code.
#[test]
fn two_signed_out_players_host_and_join_nearby_with_no_relay() {
    use crate::online::session::Seat;
    let mut a = signed_out_engine("anon-host", "Hal");
    let mut b = signed_out_engine("anon-join", "Pip");
    for e in [&a, &b] {
        let cfg = e.online.nearby_net_config();
        assert!(cfg.relays.is_empty() && cfg.inbox_relays.is_empty() && cfg.stun.is_empty(), "nothing to dial");
    }
    assert!(a.with_screen::<HomeScreen>(|s, ctx| s.act(HomeAction::Nearby, ctx)));
    assert!(a.with_screen::<NearbyScreen>(|s, ctx| s.act(NearbyAction::Host, ctx)));
    assert_eq!(a.kind(), ScreenKind::Lobby);
    tap_nearby_room(&mut a, &mut b, "");
    let Some(JoinStage::Confirm { host, verified, key_prefix, contact }) = join_stage(&mut b) else { panic!("{:?}", join_stage(&mut b)) };
    assert_eq!((host.name.as_str(), verified, key_prefix.as_str(), contact), ("Hal", false, "", None), "a name, and no claim beyond it");
    assert!(b.with_screen::<JoinScreen>(|s, ctx| s.act(JoinAction::Confirm, ctx)));
    run_both(&mut a, &mut b, T, "both in the lobby", |a, b| [a, b].into_iter().all(|e| e.kind() == ScreenKind::Lobby && seats(e)[..] == [Seat::Guest, Seat::Guest]));
    // Nothing about an online code: none to show, share or invite with.
    assert_eq!(on_lobby(&mut a, |l| l.nearby_only()), Some(true));
    for act in [LobbyAction::Share, LobbyAction::Copy, LobbyAction::OpenInvites, LobbyAction::ConnectContacts] {
        a.with_screen::<LobbyScreen>(|s, ctx| {
            assert!(s.act(act.clone(), ctx).is_none(), "{act:?}");
            Transition::None
        });
        frame(&mut a);
        assert_eq!((a.kind(), on_lobby(&mut a, |l| l.toast_text().is_none())), (ScreenKind::Lobby, Some(true)), "{act:?}");
    }
    let rec = a.online.platform.recorded().unwrap();
    assert!(rec.shared.is_empty() && rec.copied.is_empty());
}

/// A fake relay network that counts the times it is dialled.
struct CountedDials {
    net: FakeNetwork,
    dials: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl decented_signet::relay::Connector for CountedDials {
    fn connect(&self, urls: &[String]) -> std::sync::Arc<dyn decented_signet::relay::Relay> {
        if !urls.is_empty() {
            self.dials.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        self.net.connect(urls)
    }
}

/// An engine at Home on `dir`, with the count of every dial its My Signet services make.
fn counted_engine(dir: &std::path::Path, persona: &str) -> (Engine, impl Fn() -> usize + use<>) {
    let net = FakeNetwork::new();
    let dials = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let connector = std::sync::Arc::new(CountedDials { net: net.clone(), dials: dials.clone() });
    let mut o = Online::with_fake_connector(dir, net, connector, Some(persona), Box::new(crate::platform::os::RecordingPlatform::default()));
    o.fake_delay = 0.0;
    o.offline_net = true;
    o.lan_port = 0;
    (engine_for(o, Box::new(HomeScreen::new())), move || dials.load(std::sync::atomic::Ordering::SeqCst))
}

impl Engine {
    /// The sign-in screen has its link and waits for the player's approval.
    fn awaiting_approval(&mut self) -> bool {
        let approve = Stage::Waiting { status: crate::ui::screens::signin::Status::Approve };
        self.router.screen().as_any_mut().downcast_mut::<SignInScreen>().is_some_and(|s| *s.stage() == approve)
    }
}

fn frames_of(e: &mut Engine, n: usize) {
    for _ in 0..n {
        frame(e);
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Signed out, nothing dials My Signet's relays: not the launch, a solo game,
/// Settings, or a nearby game, hosting or joining. Nor does opening the sign-in page.
#[test]
fn signed_out_play_never_dials_my_signets_relays() {
    use crate::online::session::Seat;
    let (mut a, a_dials) = counted_engine(&temp_dir("quiet-host"), "Hal");
    let (mut b, b_dials) = counted_engine(&temp_dir("quiet-join"), "Pip");
    frames_of(&mut a, 20);
    frames_of(&mut b, 20);
    assert_eq!((a_dials(), b_dials()), (0, 0), "launch");

    let solo = crate::ui::screens::solo_game::SoloGameScreen::climb(1, "Max", b.profile.style, 10, twang_core::Tunables::default(), &b.opts);
    b.router.apply(Transition::To(Box::new(solo)));
    frames_of(&mut b, 60);
    b.router.apply(Transition::To(Box::new(SettingsScreen::new())));
    b.on_resume();
    frames_of(&mut b, 5);
    b.router.apply(Transition::To(Box::new(HomeScreen::new())));
    assert_eq!(b_dials(), 0, "solo and Settings");

    assert!(a.with_screen::<HomeScreen>(|s, ctx| s.act(HomeAction::Nearby, ctx)));
    assert!(a.with_screen::<NearbyScreen>(|s, ctx| s.act(NearbyAction::Host, ctx)));
    tap_nearby_room(&mut a, &mut b, "");
    assert!(b.with_screen::<JoinScreen>(|s, ctx| s.act(JoinAction::Confirm, ctx)));
    run_both(&mut a, &mut b, T, "both in the lobby", |a, b| [a, b].into_iter().all(|e| e.kind() == ScreenKind::Lobby && seats(e)[..] == [Seat::Guest, Seat::Guest]));
    frames_of(&mut a, 20);
    frames_of(&mut b, 20);
    assert_eq!((a_dials(), b_dials()), (0, 0), "a nearby game");

    b.router.apply(Transition::To(Box::new(HomeScreen::new())));
    assert!(b.with_screen::<HomeScreen>(|s, ctx| s.act(HomeAction::Host, ctx)));
    assert_eq!(b.kind(), ScreenKind::SignIn);
    frames_of(&mut b, 10);
    assert_eq!(b_dials(), 0, "the page alone asks for nothing");
}

/// Either way of signing in dials when it starts. Cancelling it, or leaving
/// its screen, closes the connection; the next try dials again.
#[test]
fn a_sign_in_dials_when_it_starts_and_hangs_up_when_it_is_cancelled() {
    let (mut e, dials) = counted_engine(&temp_dir("sign-in-dials"), "Pip");
    e.online.fake_delay = 60.0;
    for (begin, leave) in [(SignInAction::Begin, false), (SignInAction::BeginOther, false), (SignInAction::BeginOther, true), (SignInAction::Begin, true)] {
        let before = dials();
        e.router.apply(Transition::To(Box::new(SignInScreen::welcome(After::Home))));
        frames_of(&mut e, 3);
        assert_eq!(dials(), before, "{begin:?}");
        e.with_screen::<SignInScreen>(|s, ctx| s.act(begin, ctx));
        let deadline = Instant::now() + T;
        while dials() == before || !e.awaiting_approval() {
            assert!(Instant::now() < deadline, "{begin:?} never dialled");
            frames_of(&mut e, 1);
        }
        assert_eq!(e.online.signet_line_open(), begin == SignInAction::BeginOther, "the main connection carries the pairing only");
        if leave {
            e.router.apply(Transition::To(Box::new(HomeScreen::new())));
            frames_of(&mut e, 1);
        } else {
            e.with_screen::<SignInScreen>(|s, ctx| s.act(SignInAction::Cancel, ctx));
        }
        assert!(!e.online.signet_line_open() && !e.online.signed_in(), "{begin:?} leave {leave}");
        let after = dials();
        frames_of(&mut e, 20);
        assert_eq!(dials(), after, "and stays quiet");
    }
    e.online.fake_delay = 0.0;
    assert!(e.online.sign_in_blocking(T), "a sign-in after all that");
    frames_of(&mut e, 5);
    assert!(e.online.signet_line_open(), "signed in, it stays");
}

/// The app is killed part way through a sign-in: the next launch is quiet, and
/// a sign-in there works (on a new key). Signed in, a launch dials; signed
/// out again, it is quiet again, and one can sign in once more.
#[test]
fn a_sign_in_cut_short_a_relaunch_and_a_sign_out_dial_only_when_they_should() {
    let dir = temp_dir("cut-short");
    let key = {
        let (mut e, dials) = counted_engine(&dir, "Pip");
        e.online.fake_delay = 60.0;
        e.router.apply(Transition::To(Box::new(SignInScreen::welcome(After::Home))));
        e.with_screen::<SignInScreen>(|s, ctx| s.act(SignInAction::BeginOther, ctx));
        let deadline = Instant::now() + T;
        while !e.awaiting_approval() {
            assert!(Instant::now() < deadline);
            frames_of(&mut e, 1);
        }
        assert!(dials() > 0);
        e.online.runtime_pubkey()
    };
    {
        let (mut e, dials) = counted_engine(&dir, "Pip");
        frames_of(&mut e, 20);
        assert_eq!((dials(), e.online.signed_in(), e.online.runtime_pubkey()), (0, false, key));
        assert!(e.online.sign_in_blocking(T));
        assert!(dials() > 0 && e.online.inbox_running());
    }
    let (mut e, dials) = counted_engine(&dir, "Pip");
    frames_of(&mut e, 20);
    assert!(e.online.signed_in() && e.online.inbox_running() && dials() > 0, "signed in: as before");
    e.online.sign_out();
    frames_of(&mut e, 5);
    let out = dials();
    assert!(!e.online.signed_in() && !e.online.signet_line_open());
    frames_of(&mut e, 20);
    assert_eq!(dials(), out, "signed out: quiet");
    assert!(e.online.sign_in_blocking(T), "and in again");
    assert!(dials() > out);
}

/// The shipped services on a real socket: opening them signed out, or changing
/// the relays in Settings, connects to nothing; starting a sign-in does.
#[test]
fn the_live_services_connect_to_no_relay_until_a_sign_in_starts() {
    let relay = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    relay.set_nonblocking(true).unwrap();
    let url = format!("ws://{}", relay.local_addr().unwrap());
    let knocked = |wait: Duration| {
        let until = Instant::now() + wait;
        while Instant::now() < until {
            if let Ok((s, _)) = relay.accept() {
                return Some(s);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        None
    };
    let platform = Box::new(crate::platform::os::RecordingPlatform::default());
    let mut o = Online::new(&temp_dir("live-quiet"), vec![url.clone()], 0, platform);
    // (The update check is its own thing, and not what is measured here.)
    o.updates.enabled = false;
    o.tick(0.1);
    assert!(knocked(Duration::from_millis(400)).is_none(), "launch");
    o.set_relays(vec![format!("{url}/two")]);
    o.tick(0.1);
    assert!(knocked(Duration::from_millis(400)).is_none(), "a changed relay list");
    let si = o.sign_in();
    let held = knocked(T);
    assert!(held.is_some(), "a sign-in dials the player's relay");
    si.cancel();
    o.close_if_signed_out();
    assert!(!o.signet_line_open());
}

/// The network settings themselves, as the shipped app has them (the tests'
/// own never leave this machine): nearby play, hosting or joining, names no
/// relay, no STUN server and no fallback, signed in or out; online play does.
#[test]
fn nearby_play_configures_nothing_on_the_internet() {
    for persona in [None, Some("Ola")] {
        let mut o = online(&format!("cfg-{}", persona.is_some()), &FakeNetwork::new(), persona);
        if persona.is_some() {
            assert!(o.sign_in_blocking(T));
        }
        o.offline_net = false;
        let on = o.net_config();
        assert!(!on.relays.is_empty() && !on.stun.is_empty(), "the online settings do reach out");
        let near = o.nearby_net_config();
        assert!(near.relays.is_empty() && near.stun.is_empty() && !near.relay_fallback, "{persona:?}");
        assert!(near.advertise_relay.is_none() && near.additional_relay_ingresses.is_empty());
        if persona.is_none() {
            assert!(near.inbox_relays.is_empty(), "a guest names no inbox");
        }
        let armed = o.arming_setup_nearby().cfg;
        assert!(armed.relays.is_empty() && armed.stun.is_empty());
    }
}

/// "Join with a code" is online play wherever it is tapped, and an online
/// join still refuses a host it cannot verify, though both are on one Wi-Fi.
#[test]
fn joining_by_code_from_nearby_is_gated_and_a_code_join_still_needs_a_verified_host() {
    let mut h = Harness::new();
    h.profile.onboarded = true;
    let Transition::To(mut s) = NearbyScreen::new().act(NearbyAction::JoinWithCode, &mut h.ctx(0.0, 0.0)) else { panic!("no gate") };
    assert_eq!(s.as_any_mut().downcast_mut::<SignInScreen>().expect("sign-in").then, After::Join);

    // A host whose sign-in doesn't check out (it holds someone else's), or who has none. A
    // real room code dials it through the relays and is refused; the same room opened from
    // the Nearby list is a question, which says which of the two it is.
    let hub = decented_net::relay::FakeRelayHub::new();
    let mut b = signed_in_engine("code-join", &FakeNetwork::new(), "Cody");
    b.online.rendezvous = crate::online::Rendezvous::Fake(hub.clone());
    let someone_elses = crate::online::persona::test_keys::attest(&nostr::Keys::generate(), &nostr::Keys::generate().public_key(), crate::online::persona::unix_now());
    for shows in [Some(someone_elses), None] {
        let id = decented_net::Identity::ephemeral();
        let id = match &shows {
            Some(a) => id.with_attestation(a.clone()),
            None => id,
        };
        let room = decented_net::RoomInfo { name: "Hal".into(), max_players: 8 };
        let mut host = twang_session::net::QuicHost::new(decented_net::host_with_relay(&b.online.net_config(), &id, room, Some(Box::new(hub.client()))));
        let mut until = |b: &mut Engine, what: &str, done: &dyn Fn(&twang_session::net::QuicHost, Option<JoinStage>) -> bool| {
            let deadline = Instant::now() + T;
            while !done(&host, join_stage(b)) {
                assert!(Instant::now() < deadline, "timed out waiting for {what}: {:?}", join_stage(b));
                let _ = twang_session::transport::HostTransport::poll(&mut host);
                frame(b);
                std::thread::sleep(Duration::from_millis(2));
            }
            (host.code().map(str::to_owned), host.handle().map(|h| (h.local_addr(), h.lan_token())))
        };
        let answered = |s: Option<JoinStage>| matches!(s, Some(JoinStage::Confirm { .. } | JoinStage::Failed { .. }));
        let (code, lan) = until(&mut b, "the room", &|h, _| h.is_ready() && h.code().is_some());
        let (code, (Some(addr), token)) = (code.unwrap(), lan.unwrap()) else { panic!("no address") };

        assert!(b.with_screen::<HomeScreen>(|_, _| Transition::To(Box::new(JoinScreen::new()))));
        for c in code.chars() {
            b.with_screen::<JoinScreen>(|j, ctx| j.act(JoinAction::Key(c), ctx));
        }
        b.with_screen::<JoinScreen>(|j, ctx| j.act(JoinAction::Submit, ctx));
        until(&mut b, "the answer by code", &|_, s| answered(s));
        assert_eq!(join_stage(&mut b), Some(JoinStage::Failed { reason: crate::online::persona::HOST_UNVERIFIED_TEXT.into() }));
        // Trying again is the same online join.
        b.with_screen::<JoinScreen>(|j, ctx| j.act(JoinAction::Retry, ctx));
        until(&mut b, "the answer to a retry", &|_, s| answered(s));
        assert_eq!(join_stage(&mut b), Some(JoinStage::Failed { reason: crate::online::persona::HOST_UNVERIFIED_TEXT.into() }));

        let room = decented_net::LanRoom { name: "Hal \u{2714}".into(), code, player_count: 1, max_players: 8, addr: std::net::SocketAddr::new(std::net::Ipv4Addr::LOCALHOST.into(), addr.port()), token };
        assert!(b.with_screen::<JoinScreen>(|_, ctx| Transition::To(Box::new(JoinScreen::lan(ctx, &room)))));
        until(&mut b, "the answer nearby", &|_, s| answered(s));
        let Some(JoinStage::Confirm { host, verified, key_prefix, contact }) = join_stage(&mut b) else { panic!("{:?}", join_stage(&mut b)) };
        assert_eq!((verified, key_prefix.as_str(), contact), (false, "", None));
        let note = crate::ui::screens::join::confirm_note(verified, host.attestation.is_some());
        assert_eq!(note.contains("sign-in couldn't be checked"), shows.is_some(), "{note}");
        assert!(b.with_screen::<JoinScreen>(|_, _| Transition::To(Box::new(HomeScreen::new()))));
    }
}

/// `a` has played with `b`: `b`'s verified attestation, key, name and relays go in `a`'s book.
fn meet(a: &Online, b: &Online, name: &str) {
    a.played_with()
        .expect("signed in")
        .record(&b.attestation_json().expect("attested"), &b.runtime_pubkey(), name, &b.inbox_relays(), crate::online::persona::unix_now())
        .expect("recorded");
}

/// A guest can see the results of a nearby game, and an invite taken up from
/// there is online play like any other: sign-in first.
#[test]
fn an_invite_accepted_on_the_results_screen_is_gated() {
    let invite = decented_signet::Invite {
        payload: decented_signet::InvitePayload { host_name: "Max".into(), code: "ABCDEF".into(), expires_at: crate::online::persona::unix_now() + 600 },
        persona: nostr::Keys::generate().public_key(),
        runtime: nostr::Keys::generate().public_key(),
        name: "Max".into(),
        contact: None,
        id: "res".into(),
        new_runtime: None,
        attestation: String::new(),
    };
    for (mut h, want) in [(Harness::new(), ScreenKind::SignIn), (signed_in_harness("Rae"), ScreenKind::Join)] {
        h.online.push_invite(invite.clone());
        let mut r = ResultsScreen::new(OnlineMatch::demo_host("Hal", 0, &[("Pip", 1)], 0).into(), crate::game::Roster::default(), Options::default());
        let t = r.act_in(ResultsAction::AcceptInvite, &mut h.ctx(0.0, 0.0));
        assert_eq!(kind_of(&t), Some(want));
    }
}

/// Someone who is not in the book cannot put a banner on the screen.
#[test]
fn an_invite_from_someone_not_in_the_book_is_dropped() {
    let net = FakeNetwork::new();
    let a = signed_in_engine("inv-stranger", &net, "Ira");
    let mut b = signed_in_engine("inv-target", &net, "Tess");
    // Ira knows Tess (she holds Tess's attestation), but Tess never played with Ira.
    meet(&a.online, &b.online, "Tess");
    let entry = a.online.played_with().unwrap().by_persona(&b.online.persona().unwrap()).unwrap();
    let task = a.online.send_invite(&entry, "Ira", "KWTQPM", crate::online::persona::unix_now() + 600);
    assert_eq!(task.wait(T), Some(Ok(())), "it is sent: the sender cannot know");
    for _ in 0..80 {
        frame(&mut b);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(b.online.invites().is_empty(), "dropped silently");
}

/// An invite from someone the book knows on an older install: the book follows
/// them to the new install's key (the `new_runtime` wiring in `Online::tick`),
/// and no game is counted for it.
#[test]
fn an_invite_from_a_new_install_rekeys_the_book_entry() {
    let net = FakeNetwork::new();
    let mut a = signed_in_engine("rekey-lee", &net, "Lee");
    let b = signed_in_engine("rekey-max", &net, "Max");
    // Lee's book holds Max as he was on an older install key.
    let max = crate::online::fake_signer::persona_keys("Max");
    let old_rt = nostr::Keys::generate();
    let now = crate::online::persona::unix_now();
    let old_att = decented_signet::attestation::unsigned_attestation(crate::online::persona::APP_ID, &max.public_key(), &old_rt.public_key(), now - 3_600)
        .sign_with_keys(&max)
        .expect("sign");
    let book = a.online.played_with().expect("book");
    book.record(&serde_json::to_string(&old_att).unwrap(), &old_rt.public_key(), "Max", &[], now).expect("recorded");
    assert_eq!(book.by_persona(&max.public_key()).unwrap().runtime, old_rt.public_key().to_hex());
    // Max (on his new install) has played with Lee, and invites her.
    meet(&b.online, &a.online, "Lee");
    let entry = b.online.played_with().unwrap().by_persona(&a.online.persona().unwrap()).expect("Lee is in Max's book");
    let task = b.online.send_invite(&entry, "Max", "KWTQPM", now + 600);
    assert_eq!(task.wait(T), Some(Ok(())));
    let deadline = Instant::now() + T;
    while a.online.invites().is_empty() {
        assert!(Instant::now() < deadline, "the invite never arrived");
        frame(&mut a);
        std::thread::sleep(Duration::from_millis(5));
    }
    let e = book.by_persona(&max.public_key()).expect("still in the book");
    assert_eq!(e.runtime, b.online.runtime_pubkey().to_hex(), "the entry follows Max to his new key");
    assert_eq!(e.games, 1, "no game was counted for an invite");
    assert_eq!(e.name, "Max");
}

#[test]
fn an_invite_arrives_as_a_banner_and_joins_by_code() {
    let net = FakeNetwork::new();
    let hub = decented_net::relay::FakeRelayHub::new();
    let mut a = signed_in_engine("inv-host", &net, "Lee");
    let mut b = signed_in_engine("inv-guest", &net, "Max");
    for e in [&mut a, &mut b] {
        e.online.rendezvous = crate::online::Rendezvous::Fake(hub.clone());
    }
    // They have played together: each holds the other in the played-with book.
    meet(&a.online, &b.online, "Max");
    meet(&b.online, &a.online, "Lee");
    let _ = host_from_home(&mut a);
    let code = {
        let l = a.router.screen().as_any_mut().downcast_mut::<LobbyScreen>().unwrap();
        l.session().unwrap().link().unwrap().code().unwrap()
    };
    let entry = a.online.played_with().unwrap().by_persona(&b.online.persona().unwrap()).expect("Max is in Lee's book");
    let task = a.online.send_invite(&entry, "Lee", &code, crate::online::persona::unix_now() + 600);
    assert_eq!(task.wait(T), Some(Ok(())));
    run_both(&mut a, &mut b, T, "invite banner", |_, b| !b.online.invites().is_empty());
    let inv = &b.online.invites()[0];
    assert!(!inv.from_contact());
    assert_eq!(inv.display_sender(), "Lee", "a non-contact shows as the name in the book");
    assert!(b.with_screen::<HomeScreen>(|s, ctx| s.act(HomeAction::AcceptInvite, ctx)));
    assert_eq!(b.kind(), ScreenKind::Join);
    assert!(b.online.invites().is_empty(), "accepted invites leave the queue");
    run_both(&mut a, &mut b, Duration::from_secs(40), "confirm via code", |_, b| {
        b.router.screen().as_any_mut().downcast_mut::<JoinScreen>().is_some_and(|j| matches!(j.stage, JoinStage::Confirm { .. }))
    });
    assert!(b.with_screen::<JoinScreen>(|s, ctx| s.act(JoinAction::Confirm, ctx)));
    run_both(&mut a, &mut b, T, "joined via invite", |a, b| b.kind() == ScreenKind::Lobby && lobby_players(a) == 2);
}

#[test]
fn invitations_arrive_during_solo_play_and_review_pauses_without_losing_the_run() {
    use crate::ui::screens::solo_game::SoloGameScreen;
    let net = FakeNetwork::new();
    let a = signed_in_engine("solo-invite-sender", &net, "Lee");
    let mut b = signed_in_engine("solo-invite-player", &net, "Max");
    meet(&a.online, &b.online, "Max");
    meet(&b.online, &a.online, "Lee");
    b.router.apply(Transition::To(Box::new(SoloGameScreen::climb(1, "Max", b.profile.style, 10, twang_core::Tunables::default(), &b.opts))));
    let entry = a.online.played_with().unwrap().by_persona(&b.online.persona().unwrap()).unwrap();
    assert_eq!(a.online.send_invite(&entry, "Lee", "KWTQPM", crate::online::persona::unix_now() + 600).wait(T), Some(Ok(())));
    let deadline = Instant::now() + T;
    while b.foreground_invite().is_none() {
        frame(&mut b);
        assert!(Instant::now() < deadline, "solo play hid the incoming invitation");
        std::thread::sleep(Duration::from_millis(5));
    }
    let now = |engine: &mut Engine| engine.router.screen().as_any_mut().downcast_mut::<SoloGameScreen>().unwrap().practice().now();
    let before = now(&mut b);
    for _ in 0..10 { frame(&mut b); }
    assert!(now(&mut b) > before, "the banner never pauses play by itself");
    let id = b.foreground_invite().unwrap().id;
    let view = crate::ui::widgets::audit::take().into_iter().rev().find(|(label, ..)| label == "View").expect("in-game View button").1.center();
    tap_at(&mut b, view);
    assert!(b.invite_prompt_showing(), "the foreground banner accepts a real tap");
    let before = now(&mut b);
    for _ in 0..10 { frame(&mut b); }
    assert!(b.invite_prompt_showing());
    assert_eq!(now(&mut b), before, "reviewing freezes the solo simulation");
    let later = crate::ui::widgets::audit::take().into_iter().rev().find(|(label, ..)| label == "Not now").expect("Not now button").1.center();
    tap_at(&mut b, later);
    assert!(!b.invite_prompt_showing());
    assert_eq!(b.online.invites().len(), 1, "Not now keeps the invite available");
    for _ in 0..10 { frame(&mut b); }
    assert!(now(&mut b) > before, "Not now resumes the same run");
    b.review_invite(&id);
    let transition = b.answer_in_app_invite(true, twang_core::Vec2::new(450.0, 900.0), 1.0);
    assert_eq!(kind_of(&transition), Some(ScreenKind::Join), "only explicit confirmation leaves solo play");
    assert!(b.online.invites().is_empty());
}

#[test]
fn withdrawn_invitation_closes_its_review_and_cannot_join() {
    let net = FakeNetwork::new();
    let mut e = signed_in_engine("withdrawn-invite", &net, "Max");
    let sender = nostr::Keys::generate().public_key();
    e.online.push_invite(decented_signet::Invite {
        payload: decented_signet::InvitePayload { host_name: "Lee".into(), code: "KWTQPM".into(), expires_at: crate::online::persona::unix_now() + 600 },
        persona: sender, runtime: sender, name: "Lee".into(), contact: None, id: "withdrawn".into(), new_runtime: None, attestation: String::new(),
    });
    e.router.apply(Transition::To(Box::new(SettingsScreen::new())));
    e.review_invite("withdrawn");
    assert!(e.invite_prompt_showing());
    e.online.dismiss_invite("withdrawn");
    frame(&mut e);
    assert!(!e.invite_prompt_showing());
    assert!(e.foreground_invite().is_none());
    assert!(e.answer_in_app_invite(true, twang_core::Vec2::new(450.0, 900.0), 1.0).is_none());
    assert_eq!(e.kind(), ScreenKind::Settings);
}

#[test]
fn router_flow_still_reaches_home_from_splash() {
    let mut h = Harness::new();
    let mut router = Router::new(Box::new(crate::ui::screens::splash::SplashScreen::new()));
    for _ in 0..120 {
        if router.kind() == ScreenKind::Home {
            break;
        }
        let t = router.screen().update(&mut h.ctx(1.0 / 30.0, 0.0));
        router.apply(t);
    }
    assert_eq!(router.kind(), ScreenKind::Home);
}

// ─── System Back ────────────────────────────────────────────────────────────

fn back_to(s: &mut dyn Screen, h: &mut Harness) -> Option<ScreenKind> {
    kind_of(&s.back(&mut h.ctx(0.0, 0.0)))
}

#[test]
fn system_back_goes_up_from_every_screen() {
    use crate::ui::screens::practice_setup::PracticeSetupScreen;
    use crate::ui::screens::splash::SplashScreen;
    let mut h = signed_in_harness("Backy");
    // Home is the root: Back leaves the app.
    assert!(matches!(HomeScreen::new().back(&mut h.ctx(0.0, 0.0)), Transition::Quit));
    // Everything that hangs off Home goes up to Home.
    assert_eq!(back_to(&mut SplashScreen::new(), &mut h), Some(ScreenKind::Home));
    assert_eq!(back_to(&mut crate::ui::screens::solo::SoloScreen::new(), &mut h), Some(ScreenKind::Home));
    assert_eq!(back_to(&mut crate::ui::screens::friends::FriendsScreen::new(), &mut h), Some(ScreenKind::Home));
    // Solo: Quick match, Climb, Training go up to the Solo hub; How to Play and the drills to Training.
    assert_eq!(back_to(&mut PracticeSetupScreen::new(), &mut h), Some(ScreenKind::Solo));
    assert_eq!(back_to(&mut crate::ui::screens::climb::ClimbMapScreen::new(), &mut h), Some(ScreenKind::Solo));
    assert_eq!(back_to(&mut crate::ui::screens::training::TrainingScreen::new(), &mut h), Some(ScreenKind::Solo));
    assert_eq!(back_to(&mut AcademyScreen::new(), &mut h), Some(ScreenKind::Training));
    assert_eq!(back_to(&mut crate::ui::screens::training::DrillScreen::new(twang_core::DrillKind::Catch), &mut h), Some(ScreenKind::Training));
    assert_eq!(back_to(&mut NoticeScreen::host_left(), &mut h), Some(ScreenKind::Home));
    assert_eq!(back_to(&mut NoticeScreen::lost_connection("TimedOut"), &mut h), Some(ScreenKind::Home));
    assert_eq!(back_to(&mut SettingsScreen::new(), &mut h), Some(ScreenKind::Home));
    assert_eq!(back_to(&mut NearbyScreen::new(), &mut h), Some(ScreenKind::Home));
    assert_eq!(back_to(&mut JoinScreen::new(), &mut h), Some(ScreenKind::Home));
    // Sub-screens go to their parent.
    assert_eq!(back_to(&mut DevPanelScreen::new(), &mut h), Some(ScreenKind::Settings));
    // Sign-in: Welcome leaves; a pending approval is cancelled first.
    let mut si = SignInScreen::welcome(After::Host);
    assert_eq!(back_to(&mut si, &mut h), Some(ScreenKind::Home));
    let mut si = SignInScreen::welcome(After::Host);
    si.stage = Stage::Waiting { status: crate::ui::screens::signin::Status::Approve };
    assert!(si.back(&mut h.ctx(0.0, 0.0)).is_none());
    assert_eq!(si.stage, Stage::Welcome, "Back cancels the approval, like the Cancel button");
    si.stage = Stage::Waiting { status: crate::ui::screens::signin::Status::Signing };
    assert_eq!(back_to(&mut si, &mut h), Some(ScreenKind::Home), "Signing: the Later button");
    // A practice results screen leaves at once.
    let m = crate::game::MatchDriver::from(crate::game::PracticeMatch::new(crate::game::PracticeKind::Duel, twang_core::Difficulty::Easy, "Me", 0, 3));
    let mut r = ResultsScreen::new(m, crate::game::Roster::default(), Options::default());
    assert_eq!(back_to(&mut r, &mut h), Some(ScreenKind::Home));
}

#[test]
fn back_in_a_practice_match_opens_the_pause_menu_and_freezes_it() {
    let mut h = Harness::new();
    let mut g = GameScreen::new(crate::game::PracticeKind::Duel, twang_core::Difficulty::Easy, &h.profile, &h.opts);
    for _ in 0..30 {
        assert!(g.update(&mut h.ctx(1.0 / 60.0, 0.0)).is_none());
    }
    let t0 = g.driver().now();
    assert!(t0 > 0);
    assert!(g.back(&mut h.ctx(0.0, 0.0)).is_none(), "Back never leaves a match by itself");
    assert!(g.paused());
    for _ in 0..60 {
        let _ = g.update(&mut h.ctx(1.0 / 60.0, 0.0));
    }
    assert_eq!(g.driver().now(), t0, "a practice match waits behind the menu");
    // Back again resumes.
    assert!(g.back(&mut h.ctx(0.0, 0.0)).is_none());
    assert!(!g.paused());
    for _ in 0..30 {
        let _ = g.update(&mut h.ctx(1.0 / 60.0, 0.0));
    }
    assert!(g.driver().now() > t0);
    // Leaving is the menu's own button.
    assert_eq!(kind_of(&g.leave_match()), Some(ScreenKind::Home));
}

#[test]
fn back_on_home_quits_the_engine_and_elsewhere_it_does_not() {
    let net = FakeNetwork::new();
    let mut e = engine_for(online("back-home", &net, None), Box::new(crate::ui::screens::settings::SettingsScreen::new()));
    e.request_back();
    let out = e.frame(1.0 / 60.0, twang_core::Vec2::new(450.0, 900.0), 1.0, egui::RawInput::default());
    assert!(!out.quit);
    assert_eq!(e.kind(), ScreenKind::Home, "Settings goes up to Home");
    e.request_back();
    let out = e.frame(1.0 / 60.0, twang_core::Vec2::new(450.0, 900.0), 1.0, egui::RawInput::default());
    assert!(out.quit, "Back on Home exits the app");
}

#[test]
fn back_in_a_live_room_asks_twice_and_never_drops_it_silently() {
    let net = FakeNetwork::new();
    let mut a = signed_in_engine("back-lobby", &net, "Bea");
    let _ = host_from_home(&mut a);
    a.request_back();
    frame(&mut a);
    assert_eq!(a.kind(), ScreenKind::Lobby, "the first Back only asks");
    // The ask lapses.
    for _ in 0..(crate::ui::screens::BackArm::WINDOW * 60.0) as usize + 5 {
        frame(&mut a);
    }
    a.request_back();
    frame(&mut a);
    assert_eq!(a.kind(), ScreenKind::Lobby, "a late second Back is a new first Back");
    a.request_back();
    frame(&mut a);
    assert_eq!(a.kind(), ScreenKind::Home, "the second Back within the window leaves");
}

/// Two engines through lobby and into a live online match.
fn two_engines_in_a_match(net: &FakeNetwork) -> (Engine, Engine) {
    let mut a = signed_in_engine("m-host", net, "Alex");
    let mut b = signed_in_engine("m-joiner", net, "Sam");
    let (addr, token) = host_from_home(&mut a);
    assert!(b.with_screen::<HomeScreen>(|_, ctx| Transition::To(Box::new(JoinScreen::addr(ctx, addr, &token)))));
    run_both(&mut a, &mut b, T, "confirm screen", |_, b| {
        b.router.screen().as_any_mut().downcast_mut::<JoinScreen>().is_some_and(|j| matches!(j.stage, JoinStage::Confirm { .. }))
    });
    assert!(b.with_screen::<JoinScreen>(|s, ctx| s.act(JoinAction::Confirm, ctx)));
    run_both(&mut a, &mut b, T, "both in the lobby", |a, b| b.kind() == ScreenKind::Lobby && lobby_players(a) == 2);
    assert!(a.with_screen::<LobbyScreen>(|s, ctx| s.act(LobbyAction::Start, ctx)));
    run_both(&mut a, &mut b, T, "game scene", |a, b| a.kind() == ScreenKind::Game && b.kind() == ScreenKind::Game);
    (a, b)
}

fn paused(e: &mut Engine) -> bool {
    e.router.screen().as_any_mut().downcast_mut::<GameScreen>().unwrap().paused()
}

#[test]
fn back_in_a_live_online_match_opens_the_leave_menu_and_keeps_the_connection() {
    let net = FakeNetwork::new();
    let (mut a, mut b) = two_engines_in_a_match(&net);
    b.request_back();
    run_both(&mut a, &mut b, T, "pause menu", |_, b| paused(b));
    // Plenty of frames later the joiner is still in the match, and so is the host.
    let until = Instant::now() + Duration::from_secs(1);
    run_both(&mut a, &mut b, T, "a second", |_, _| Instant::now() > until);
    assert_eq!(b.kind(), ScreenKind::Game);
    assert_eq!(a.kind(), ScreenKind::Game, "the host never saw a leave");
    // Back again closes the menu; still in the match.
    b.request_back();
    run_both(&mut a, &mut b, T, "resumed", |_, b| !paused(b));
    assert_eq!(b.kind(), ScreenKind::Game);
}

// ─── Invite links on any screen ─────────────────────────────────────────────

const GOOD_LINK: &str = "https://decented.org/twang/join#ABCDEF.ff00";

pub(crate) fn engine_with_launch_links(tag: &str, persona: Option<&str>, links: &[&str], first: Box<dyn Screen>) -> Engine {
    let net = FakeNetwork::new();
    let mut o = online(tag, &net, persona);
    if persona.is_some() {
        assert!(o.sign_in_blocking(T), "fake sign-in");
    }
    o.platform = Box::new(crate::platform::os::RecordingPlatform { launch: links.iter().map(|s| s.to_string()).collect(), ..Default::default() });
    engine_for(o, first)
}

pub(crate) const SCREEN: twang_core::Vec2 = twang_core::Vec2::new(450.0, 900.0);

#[test]
fn a_link_during_a_match_waits_for_the_match_to_end_then_is_offered() {
    let m = crate::game::PracticeMatch::new(crate::game::PracticeKind::Duel, twang_core::Difficulty::Easy, "Me", 0, 3);
    let game = GameScreen::with_match(m.into(), &Options::default());
    let mut e = engine_with_launch_links("link-match", Some("Gail"), &[GOOD_LINK], Box::new(game));
    for _ in 0..90 {
        frame(&mut e);
    }
    assert_eq!(e.kind(), ScreenKind::Game);
    assert!(e.online.pending_link.is_some(), "the link is kept");
    assert!(!e.link_prompt_showing(), "no prompt over a live match");
    assert!(e.answer_link_prompt(true, SCREEN, 1.0).is_none(), "even a stray answer cannot abandon the match");
    assert!(e.online.pending_link.is_some());
    // Back opens the pause menu, not the link prompt.
    e.request_back();
    frame(&mut e);
    assert!(e.router.screen().as_any_mut().downcast_mut::<GameScreen>().unwrap().paused());
    assert!(e.online.pending_link.is_some());
    // The match ends: Results offers the link.
    let m = crate::game::PracticeMatch::new(crate::game::PracticeKind::Duel, twang_core::Difficulty::Easy, "Me", 0, 3);
    let results = ResultsScreen::new(m.into(), crate::game::Roster::default(), Options::default());
    assert!(e.router.apply(Transition::To(Box::new(results))));
    frame(&mut e);
    assert_eq!(e.kind(), ScreenKind::Results);
    assert!(e.link_prompt_showing(), "Join invite ABCDEF? now shows");
    // "Not now" keeps the screen and drops the link.
    assert!(e.answer_link_prompt(false, SCREEN, 1.0).is_none());
    assert_eq!(e.kind(), ScreenKind::Results);
    assert!(e.online.pending_link.is_none());
    assert!(!e.link_prompt_showing());
}

#[test]
fn accepting_a_link_from_a_sub_screen_joins_and_signed_out_goes_through_sign_in() {
    // Signed in, on Settings: Join opens the join flow.
    let mut e = engine_with_launch_links("link-settings", Some("Hana"), &[GOOD_LINK], Box::new(SettingsScreen::new()));
    frame(&mut e);
    assert!(e.link_prompt_showing());
    let t = e.answer_link_prompt(true, SCREEN, 1.0);
    assert_eq!(kind_of(&t), Some(ScreenKind::Join));
    // Signed out, on Nearby: sign in first, then the invite.
    let mut e = engine_with_launch_links("link-nearby", None, &[GOOD_LINK], Box::new(NearbyScreen::new()));
    frame(&mut e);
    assert!(e.link_prompt_showing());
    let t = e.answer_link_prompt(true, SCREEN, 1.0);
    assert_eq!(kind_of(&t), Some(ScreenKind::SignIn));
    assert!(!e.online.platform.recorded().unwrap().multicast, "the browse was let go");
}

/// One frame on the standard screen; true when `needle` is painted anywhere.
/// Whether one painted text is exactly `line` (a longer text holding it does not count).
fn paints_line(e: &mut Engine, line: &str) -> bool {
    fn text_is(shape: &egui::Shape, line: &str) -> bool {
        match shape {
            egui::Shape::Text(t) => t.galley.text() == line,
            egui::Shape::Vec(v) => v.iter().any(|s| text_is(s, line)),
            _ => false,
        }
    }
    let out = e.frame(1.0 / 60.0, SCREEN, 1.0, egui::RawInput::default());
    out.egui.shapes.iter().any(|c| text_is(&c.shape, line))
}

pub(crate) fn paints(e: &mut Engine, needle: &str) -> bool {
    fn text_in(shape: &egui::Shape, needle: &str) -> bool {
        match shape {
            egui::Shape::Text(t) => t.galley.text().contains(needle),
            egui::Shape::Vec(v) => v.iter().any(|s| text_in(s, needle)),
            _ => false,
        }
    }
    let out = e.frame(1.0 / 60.0, SCREEN, 1.0, egui::RawInput::default());
    assert!(!out.quit);
    out.egui.shapes.iter().any(|c| text_in(&c.shape, needle))
}

#[test]
fn a_link_in_a_lobby_is_offered_and_joining_leaves_the_room() {
    let net = FakeNetwork::new();
    let mut a = signed_in_engine("link-lobby", &net, "Ivo");
    let _ = host_from_home(&mut a);
    a.online.pending_link = crate::online::invite_link::parse(GOOD_LINK);
    for _ in 0..3 {
        frame(&mut a);
    }
    assert_eq!(a.kind(), ScreenKind::Lobby);
    assert!(a.link_prompt_showing(), "a lobby is not a live match: the prompt shows");
    assert!(paints(&mut a, "Join invite ABCDEF?"));
    assert!(paints(&mut a, "You'll leave this game."), "the prompt says joining leaves the room");
    // Back answers "Not now" first; the lobby is untouched and the link is gone.
    a.request_back();
    frame(&mut a);
    assert!(!a.link_prompt_showing());
    assert_eq!(a.kind(), ScreenKind::Lobby);
    assert!(a.online.pending_link.is_none());
    assert!(!paints(&mut a, "Join invite"));
    // A second link: "Not now" keeps the lobby, "Join" leaves it for the join flow.
    a.online.pending_link = crate::online::invite_link::parse(GOOD_LINK);
    frame(&mut a);
    assert!(a.answer_link_prompt(false, SCREEN, 1.0).is_none());
    assert_eq!(a.kind(), ScreenKind::Lobby);
    assert!(a.online.pending_link.is_none());
    a.online.pending_link = crate::online::invite_link::parse(GOOD_LINK);
    frame(&mut a);
    let t = a.answer_link_prompt(true, SCREEN, 1.0);
    assert_eq!(kind_of(&t), Some(ScreenKind::Join));
    assert!(a.online.pending_link.is_none());
}

#[test]
fn a_warm_https_link_and_a_scheme_link_both_prompt_in_a_lobby() {
    for (tag, link) in [("link-lobby-https", GOOD_LINK), ("link-lobby-scheme", "twangthang://join#ABCDEF.ff00")] {
        let net = FakeNetwork::new();
        let mut a = signed_in_engine(tag, &net, "Ivo");
        let _ = host_from_home(&mut a);
        for _ in 0..3 {
            frame(&mut a);
        }
        assert!(!a.link_prompt_showing());
        // The OS hands the link over while the room is up.
        let mut p = crate::platform::os::RecordingPlatform::default();
        p.launch.push_back(link.into());
        a.online.platform = Box::new(p);
        frame(&mut a);
        assert_eq!(a.kind(), ScreenKind::Lobby);
        assert!(a.link_prompt_showing(), "{link}");
        assert_eq!(a.online.pending_link.as_ref().map(|l| l.code.as_str()), Some("ABCDEF"));
        assert!(paints(&mut a, "You'll leave this game."), "{link}");
    }
}

#[test]
fn a_link_in_a_live_match_waits_until_it_ends() {
    let m = crate::game::PracticeMatch::new(crate::game::PracticeKind::Duel, twang_core::Difficulty::Easy, "Me", 0, 3);
    let game = GameScreen::with_match(m.into(), &Options::default());
    let mut e = engine_with_launch_links("link-live", Some("Ivo"), &["twangthang://join#ABCDEF.ff00"], Box::new(game));
    for _ in 0..30 {
        frame(&mut e);
    }
    assert_eq!(e.kind(), ScreenKind::Game);
    assert!(e.online.pending_link.is_some(), "queued");
    assert!(!e.link_prompt_showing());
    assert!(!paints(&mut e, "Join invite"));
}

#[test]
fn a_back_to_back_in_a_lobby_keeps_a_toast_up_until_it_lapses() {
    let net = FakeNetwork::new();
    let mut a = signed_in_engine("back-lobby-toast", &net, "Bea");
    let _ = host_from_home(&mut a);
    frame(&mut a);
    a.request_back();
    assert!(paints(&mut a, "Press Back again to leave the room."), "the first Back says what to do");
    for _ in 0..60 {
        frame(&mut a);
    }
    assert!(paints(&mut a, "Press Back again to leave the room."), "still up a second later");
    assert_eq!(a.kind(), ScreenKind::Lobby);
}

#[test]
fn back_on_home_asks_the_platform_to_leave_and_quits_only_when_it_says_so() {
    let net = FakeNetwork::new();
    // Desktop: the platform does not take over, so the loop ends.
    let mut e = engine_for(online("leave-desktop", &net, None), Box::new(HomeScreen::new()));
    e.request_back();
    let out = e.frame(1.0 / 60.0, SCREEN, 1.0, egui::RawInput::default());
    assert!(out.quit);
    assert_eq!(e.online.platform.recorded().unwrap().left, 1);
    // Android: the platform sends the game to the background; the loop (and
    // the process) carry on, and Home is still Home.
    let mut e = engine_for(online("leave-android", &net, None), Box::new(HomeScreen::new()));
    e.online.platform = Box::new(crate::platform::os::RecordingPlatform { background_on_leave: true, ..Default::default() });
    for _ in 0..2 {
        e.request_back();
        let out = e.frame(1.0 / 60.0, SCREEN, 1.0, egui::RawInput::default());
        assert!(!out.quit, "Back on Home must not end the native loop");
    }
    assert_eq!(e.online.platform.recorded().unwrap().left, 2);
    assert_eq!(e.kind(), ScreenKind::Home);
    // Back elsewhere never reaches the platform.
    let mut e = engine_for(online("leave-sub", &net, None), Box::new(SettingsScreen::new()));
    e.online.platform = Box::new(crate::platform::os::RecordingPlatform { background_on_leave: true, ..Default::default() });
    e.request_back();
    frame(&mut e);
    assert_eq!(e.online.platform.recorded().unwrap().left, 0);
    assert_eq!(e.kind(), ScreenKind::Home);
}

#[test]
fn a_bad_scheme_invite_says_so_and_a_good_one_prompts() {
    for bad in ["twangthang://join#nonsense", "twangthang://join", "twangthang://join#ABC23.ff00"] {
        let mut e = engine_with_launch_links("scheme-bad", Some("Kit"), &[bad], Box::new(HomeScreen::new()));
        frame(&mut e);
        assert_eq!(e.toast.as_ref().map(|(m, _)| m.as_str()), Some("That invite link isn't valid."), "{bad}");
        assert!(e.online.pending_link.is_none(), "{bad}");
        assert!(!e.link_prompt_showing());
    }
    let mut e = engine_with_launch_links("scheme-good", Some("Kit"), &["twangthang://join#ABCDEF.ff00"], Box::new(HomeScreen::new()));
    frame(&mut e);
    assert!(e.toast.is_none());
    assert!(e.link_prompt_showing());
    assert!(paints(&mut e, "Join invite ABCDEF?"));
    assert!(!paints(&mut e, "You'll leave this game."), "nothing live to leave on Home");
    let t = e.answer_link_prompt(true, SCREEN, 1.0);
    assert_eq!(kind_of(&t), Some(ScreenKind::Join));
}

#[test]
fn back_over_the_invite_prompt_dismisses_it_and_does_not_exit() {
    // Back in Home with a prompt up answers "Not now" and goes nowhere else.
    let mut h = engine_with_launch_links("link-back", Some("Jo"), &[GOOD_LINK], Box::new(HomeScreen::new()));
    frame(&mut h);
    assert!(h.link_prompt_showing());
    h.request_back();
    let out = h.frame(1.0 / 60.0, SCREEN, 1.0, egui::RawInput::default());
    assert!(!out.quit, "Back dismissed the prompt; it did not exit");
    assert!(!h.link_prompt_showing());
    assert_eq!(h.kind(), ScreenKind::Home);
}

#[test]
fn an_invalid_invite_link_says_so_and_the_signin_callback_does_not() {
    let mut e = engine_with_launch_links("link-bad", Some("Kit"), &["https://decented.org/twang/join#nonsense"], Box::new(HomeScreen::new()));
    frame(&mut e);
    let (msg, _) = e.toast.clone().expect("a toast");
    assert_eq!(msg, "That invite link isn't valid.");
    assert!(e.online.pending_link.is_none());
    assert!(!e.link_prompt_showing());
    let mut e = engine_with_launch_links("link-cb", Some("Lu"), &["twangthang://signin"], Box::new(HomeScreen::new()));
    frame(&mut e);
    assert!(e.toast.is_none(), "the My Signet callback is not an invite");
    // The toast goes away by itself.
    let mut e = engine_with_launch_links("link-bad2", Some("Mo"), &["https://decented.org/twang/join"], Box::new(HomeScreen::new()));
    frame(&mut e);
    assert!(e.toast.is_some());
    for _ in 0..300 {
        frame(&mut e);
    }
    assert!(e.toast.is_none());
}

#[test]
fn a_link_that_arrives_later_is_picked_up_too() {
    let mut e = engine_with_launch_links("link-late", Some("Ned"), &[], Box::new(SettingsScreen::new()));
    for _ in 0..10 {
        frame(&mut e);
    }
    assert!(!e.link_prompt_showing());
    // An App Link intent while the app runs (what Android's warm start does).
    let mut p = crate::platform::os::RecordingPlatform::default();
    p.launch.push_back(GOOD_LINK.into());
    e.online.platform = Box::new(p);
    frame(&mut e);
    assert!(e.link_prompt_showing());
}

// ─── First-launch clipboard ─────────────────────────────────────────────────

#[test]
fn the_clipboard_is_read_once_after_focus_and_only_on_first_launch() {
    let net = FakeNetwork::new();
    let mut o = online("clip", &net, None);
    o.platform = Box::new(crate::platform::os::RecordingPlatform { clipboard: Some(format!("join me! {GOOD_LINK} :)")), ..Default::default() });
    let dir = o.net_config().data_dir.clone();
    let mut e = Engine::new(Box::new(HomeScreen::new()), Audio::silent(), Box::new(NoHaptics::default()), Profile::default(), dir, Options::default(), o);
    for _ in 0..30 {
        frame(&mut e);
    }
    assert!(e.online.pending_link.is_none(), "nothing is read before the window has focus");
    e.on_focus_gained();
    assert_eq!(e.online.pending_link.as_ref().map(|l| l.code.as_str()), Some("ABCDEF"));
    // Once per launch: a later focus does not read again.
    e.online.pending_link = None;
    e.on_focus_gained();
    assert!(e.online.pending_link.is_none());
    // Not on a later launch (already onboarded).
    let net = FakeNetwork::new();
    let mut o = online("clip2", &net, None);
    o.platform = Box::new(crate::platform::os::RecordingPlatform { clipboard: Some(GOOD_LINK.into()), ..Default::default() });
    let mut e = engine_for(o, Box::new(HomeScreen::new()));
    e.on_focus_gained();
    assert!(e.online.pending_link.is_none());
}

/// Every match froze on "3 / GET READY". The first game
/// frame called `AndroidApp::set_window_flags`, which takes android-activity's
/// inner RwLock for writing while winit's `poll_events` holds it for reading
/// around our callbacks: a self-deadlock on the game thread. The Android code
/// isn't compiled off-device, so guard its source against the write-locking
/// `AndroidApp` methods.
#[test]
fn android_glue_never_takes_the_activity_write_lock() {
    let sources = [include_str!("platform/android.rs"), include_str!("haptics/android.rs"), include_str!("lib.rs"), include_str!("app.rs")];
    for src in sources {
        let code: String = src.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
        for m in [".set_window_flags(", ".enable_motion_axis(", ".disable_motion_axis(", ".set_ime_editor_info("] {
            assert!(!code.contains(m), "{m} deadlocks inside winit's poll_events on Android");
        }
    }
}

/// After an Android resume the rebuilt
/// egui_winit::State restarted its clock at 0, so egui time ran backwards and
/// Area contents (every button) stayed faded out. The engine's clock drives
/// egui, whatever time the window layer reports.
#[test]
fn egui_time_never_runs_backwards_across_a_resume() {
    let net = FakeNetwork::new();
    let mut e = engine_for(online("clock", &net, None), Box::new(HomeScreen::new()));
    let screen = twang_core::Vec2::new(450.0, 900.0);
    let mut last = f64::NEG_INFINITY;
    for i in 0..240 {
        // The window layer's clock: 100 s in, then a fresh State from 0.
        let reported = if i < 120 { 100.0 + i as f64 / 60.0 } else { (i - 120) as f64 / 60.0 };
        let raw = egui::RawInput { time: Some(reported), ..Default::default() };
        e.frame(1.0 / 60.0, screen, 1.0, raw);
        let t = e.egui.input(|inp| inp.time);
        assert!(t >= last, "egui time went backwards at frame {i}: {last} -> {t}");
        last = t;
    }
}


// ─── Signet: sign-in and sign-out ─────────────────────────────

/// Poll a sign-in handle to the end like the sign-in screen does (the fake
/// signer approves by itself). True once attested.
fn drive_sign_in(o: &mut Online, mut si: decented_signet::SignIn) -> bool {
    use decented_signet::SignInEvent;
    let deadline = Instant::now() + T;
    let mut retried = false;
    while Instant::now() < deadline {
        while let Some(ev) = si.poll() {
            match ev {
                SignInEvent::AwaitingApproval => o.awaiting_approval(&si),
                SignInEvent::Attested { .. } => {
                    o.signed_in_now();
                    return true;
                }
                SignInEvent::Failed { reason } => match o.retry_sign_in_after_key_used(&reason) {
                    Some(again) if !retried => {
                        retried = true;
                        si = again;
                        break;
                    }
                    _ => return false,
                },
                SignInEvent::AttestationFailed { .. } => return false,
                _ => {}
            }
        }
        o.tick(0.0);
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

/// (a) A key that an earlier sign-in used is replaced before the next sign-in
/// (a new runtime key at every sign-in), and the sign-in then succeeds.
#[test]
fn sign_in_after_a_refusal_rotates_the_key_and_succeeds() {
    let net = FakeNetwork::new();
    let mut o = online("refusal", &net, Some("Rae"));
    assert!(o.sign_in_blocking(T), "first sign-in");
    let first = o.runtime_pubkey();
    // Sign out behind the app's back, so the app still holds the retired key.
    let _ = o.signet().sign_out();
    assert!(!o.signed_in());
    assert!(o.signet().sign_in_refusal().is_some(), "the signet refuses this key now");
    assert_eq!(o.runtime_pubkey(), first, "the app has not rotated yet");
    assert!(o.sign_in_blocking(T), "the sign-in rotates the refused key first, then succeeds");
    assert_ne!(o.runtime_pubkey(), first, "a new runtime key at every sign-in");
    assert!(o.signed_in() && o.ready_for_online());
}

/// (a) A sign-in that still comes back `Failed { RUNTIME_KEY_USED }` rotates
/// once and retries once.
#[test]
fn a_key_used_failure_rotates_once_and_retries_once() {
    use decented_signet::RUNTIME_KEY_USED;
    let net = FakeNetwork::new();
    let mut o = online("keyused", &net, Some("Kit"));
    assert!(o.sign_in_blocking(T));
    let _ = o.signet().sign_out();
    let first = o.runtime_pubkey();
    let reason = RUNTIME_KEY_USED.to_string();
    assert!(o.retry_sign_in_after_key_used("some other failure").is_none(), "only the key refusal is retried");
    let again = o.retry_sign_in_after_key_used(&reason).expect("rotates and retries");
    assert_ne!(o.runtime_pubkey(), first);
    assert!(o.retry_sign_in_after_key_used(&reason).is_none(), "retried once only");
    assert!(drive_sign_in(&mut o, again), "the retry signs in");
    assert!(o.ready_for_online());
}

/// A phone that an earlier version published an attestation from: the upgrade
/// left the event id to take back, for `persona`.
fn stage_old_note(dir: &std::path::Path, persona: &str) {
    let signet = dir.join("signet");
    std::fs::create_dir_all(&signet).expect("signet dir");
    let key = crate::online::fake_signer::persona_keys(persona).public_key().to_hex();
    std::fs::write(signet.join("old-public-notes.json"), format!(r#"{{"v":1,"notes":{{"{key}":["{}"]}}}}"#, "ab".repeat(32))).expect("marker");
}

/// Settings -> "Remove my old public note": the row exists only for the persona
/// that has one, nothing happens until the tap, and the tap asks My Signet and
/// reports per relay and then the result.
#[test]
fn remove_my_old_public_note_is_a_tap_for_that_persona_only() {
    let net = FakeNetwork::new();
    let dir = temp_dir("oldnote");
    stage_old_note(&dir, "Mara");
    let mut h = Harness::with_online(online_at(dir.clone(), &net, Some("Mara")));
    h.profile.onboarded = true;
    assert!(!h.online.has_old_public_note(), "signed out: no row");
    assert!(h.online.sign_in_blocking(T), "sign in");
    assert!(h.online.has_old_public_note(), "the persona has an old note on this phone");
    // Never automatic: signing in and a few seconds of frames start nothing.
    for _ in 0..120 {
        h.online.tick(0.016);
    }
    assert!(h.online.removal_status().is_none(), "nothing runs until the person taps");
    let mut s = SettingsScreen::new();
    let _ = s.act(SettingsAction::RemoveOldNote, &mut h.ctx(0.0, 0.0));
    let first = h.online.removal_status().expect("started");
    assert!(first.busy);
    let deadline = Instant::now() + T;
    let done = loop {
        h.online.tick(0.016);
        let st = h.online.removal_status().expect("status");
        if !st.busy {
            break st;
        }
        assert!(Instant::now() < deadline, "the removal never finished: {st:?}");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(done.lines.iter().any(|l| l.contains("removed") || l.contains("Done") || l.contains("Couldn't")), "{done:?}");
    if done.done {
        assert!(!h.online.has_old_public_note(), "the ids are gone once the relays took it");
    }
    drop(h);
    // Another persona signing in on a phone that holds Mara's old note has none of its own.
    let dir = temp_dir("oldnote-other");
    stage_old_note(&dir, "Mara");
    let mut h = Harness::with_online(online_at(dir, &net, Some("Ned")));
    assert!(h.online.sign_in_blocking(T), "sign in as someone else");
    assert!(!h.online.has_old_public_note(), "the row shows only for the signed-in persona's own note");
}

/// The attestation is re-minted when the player goes online, never on launch:
/// a phone whose stored attestation is gone (deleted, or never kept) asks My
/// Signet only when the player taps Host or Join.
#[test]
fn a_missing_attestation_is_asked_for_only_when_going_online() {
    let net = FakeNetwork::new();
    let dir = temp_dir("remint");
    let mut o = online_at(dir.clone(), &net, Some("Nia"));
    assert!(o.sign_in_blocking(T));
    assert!(o.ready_for_online());
    drop(o);
    std::fs::remove_file(dir.join("signet").join("attestation.json")).expect("the stored attestation");
    // Relaunch on the same files.
    let mut h = Harness::with_online(online_at(dir, &net, Some("Nia")));
    h.profile.onboarded = true;
    assert!(h.online.signed_in(), "the session resumes");
    assert!(!h.online.ready_for_online());
    assert!(!h.online.attesting(), "launching does not ask My Signet");
    h.online.on_resume();
    assert!(!h.online.attesting(), "resuming does not either");
    // Host: now it asks, and says what to do.
    let mut home = HomeScreen::new();
    let t = home.act(HomeAction::Host, &mut h.ctx(0.0, 0.0));
    assert!(t.is_none(), "stays on Home");
    assert_eq!(home.toast_text(), Some("Confirm in My Signet to play online"));
    assert!(h.online.attesting(), "the ask is under way");
    let deadline = Instant::now() + T;
    while !h.online.ready_for_online() {
        h.online.tick(0.016);
        assert!(Instant::now() < deadline, "confirmed");
        std::thread::sleep(Duration::from_millis(5));
    }
    let t = home.act(HomeAction::Host, &mut h.ctx(0.0, 0.0));
    assert_eq!(kind_of(&t), Some(ScreenKind::Lobby), "now Host goes through");
}

// ─── Solo and Friends ───────────────────────────────────────────────────────

use crate::game::solo::{self, SoloProgress};
use crate::ui::screens::climb::{ClimbAction, ClimbMapScreen, ClimbResultAction, ClimbResultScreen};
use crate::ui::screens::endless::{EndlessResultAction, EndlessResultScreen};
use crate::ui::screens::friends::{FriendsAction, FriendsScreen};
use crate::ui::screens::solo::{SoloAction, SoloScreen};
use crate::ui::screens::solo_game::{ClimbRun, EndlessRun};
use crate::ui::screens::training::{DrillAction, DrillScreen, Phase, TrainingAction, TrainingScreen};
use twang_core::{DrillKind, Medal};

fn scratch_harness(tag: &str) -> Harness {
    let mut h = Harness::new();
    h.data_dir = temp_dir(tag);
    h.profile.onboarded = true;
    h
}

#[test]
fn home_has_two_primaries_and_everything_still_reachable() {
    let mut h = scratch_harness("home2");
    // The two primaries.
    assert_eq!(kind_of(&HomeScreen::new().act(HomeAction::PlaySolo, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Solo));
    assert_eq!(kind_of(&HomeScreen::new().act(HomeAction::PlayFriends, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Friends));
    // Friends keeps Host / Join / Nearby (signed out: Host and Join sign in first, remembering where they were going) and Contacts.
    assert_eq!(kind_of(&FriendsScreen::new().act(FriendsAction::Nearby, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Nearby));
    for (a, then) in [(FriendsAction::Host, After::Host), (FriendsAction::Join, After::Join)] {
        let Transition::To(mut s) = FriendsScreen::new().act(a, &mut h.ctx(0.0, 0.0)) else { panic!("{a:?}") };
        assert_eq!(s.kind(), ScreenKind::SignIn, "{a:?}");
        assert_eq!(s.as_any_mut().downcast_mut::<SignInScreen>().unwrap().then, then);
    }
    assert_eq!(kind_of(&FriendsScreen::new().act(FriendsAction::Friends, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::FriendsList));
    assert_eq!(kind_of(&FriendsScreen::new().act(FriendsAction::Back, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Home));
    // Signed in: Host goes through to the lobby.
    let mut h = signed_in_harness("Frieda");
    let t = FriendsScreen::new().act(FriendsAction::Host, &mut h.ctx(0.0, 0.0));
    assert_eq!(kind_of(&t), Some(ScreenKind::Lobby));
    // Solo: Climb, Endless, Training and Quick match.
    let mut h = scratch_harness("solo-hub");
    for (a, want) in [
        (SoloAction::Climb, ScreenKind::ClimbMap),
        (SoloAction::Endless, ScreenKind::Game),
        (SoloAction::Training, ScreenKind::Training),
        (SoloAction::Quick, ScreenKind::PracticeSetup),
        (SoloAction::Back, ScreenKind::Home),
    ] {
        let t = SoloScreen::new().act(a, &mut h.ctx(0.0, 0.0));
        assert_eq!(kind_of(&t), Some(want), "{a:?}");
    }
    // Training: How to Play and the six drills.
    assert_eq!(kind_of(&TrainingScreen::new().act(TrainingAction::HowToPlay)), Some(ScreenKind::Academy));
    for k in DrillKind::ALL {
        assert_eq!(kind_of(&TrainingScreen::new().act(TrainingAction::Drill(k))), Some(ScreenKind::Drill), "{k:?}");
    }
    assert_eq!(kind_of(&TrainingScreen::new().act(TrainingAction::Back)), Some(ScreenKind::Solo));
    // The Academy's own exits.
    assert_eq!(kind_of(&AcademyScreen::new().act(AcademyAction::Skip, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Training));
    assert_eq!(kind_of(&AcademyScreen::from_home().act(AcademyAction::Skip, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Home));
    // Quick match still starts a game and goes back to Solo.
    let mut setup = crate::ui::screens::practice_setup::PracticeSetupScreen::new();
    assert_eq!(kind_of(&setup.act(crate::ui::screens::practice_setup::SetupAction::Start)), Some(ScreenKind::Game));
    assert_eq!(kind_of(&setup.act(crate::ui::screens::practice_setup::SetupAction::Back)), Some(ScreenKind::Solo));
}

#[test]
fn the_climb_map_locks_what_is_ahead_and_plays_what_is_open() {
    let mut h = scratch_harness("map");
    let mut p = SoloProgress::default();
    p.record_climb(1, true, 0, 40_000);
    p.record_climb(2, true, 1, 50_000);
    let mut map = ClimbMapScreen::new().with_progress(p);
    // Level 4 is shut: a hint, no card.
    assert!(map.act(ClimbAction::Select(4), &mut h.ctx(0.0, 0.0)).is_none());
    assert_eq!(map.selected(), None);
    assert_eq!(map.toast_text(), Some("Win level 3 to open level 4"));
    // Level 3 is open: its card, then play.
    assert!(map.act(ClimbAction::Select(3), &mut h.ctx(0.0, 0.0)).is_none());
    assert_eq!(map.selected(), Some(3));
    // Back closes the card first, then leaves.
    assert!(map.back(&mut h.ctx(0.0, 0.0)).is_none());
    assert_eq!(map.selected(), None);
    assert_eq!(kind_of(&map.back(&mut h.ctx(0.0, 0.0))), Some(ScreenKind::Solo));
    assert_eq!(kind_of(&map.act(ClimbAction::Play(3), &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Game));
    assert!(map.act(ClimbAction::Play(5), &mut h.ctx(0.0, 0.0)).is_none(), "a locked level does not start");
    // A frame of the map with its data loaded centres on the level to play.
    let mut map = ClimbMapScreen::new();
    let _ = map.update(&mut h.ctx(1.0 / 60.0, 0.0));
    assert!(map.scroll >= 0.0);
}

#[test]
fn a_climb_result_saves_unlocks_and_offers_retry_and_next() {
    let mut h = scratch_harness("climb-result");
    let opts = h.opts.clone();
    let run = ClimbRun::of_match(1, true, 0, 45_000);
    let mut r = ClimbResultScreen::new(run, &h.data_dir, &opts);
    assert_eq!((r.outcome.stars, r.outcome.unlocked_next), (3, Some(2)));
    let saved = SoloProgress::load_or_default(&h.data_dir);
    assert_eq!(saved.level_record(1).stars, 3);
    assert!(saved.unlocked(2));
    // The stars come in one at a time.
    assert_eq!(r.revealed(), 0);
    let mut seen = vec![];
    for _ in 0..(60 * 3) {
        let _ = r.update(&mut h.ctx(1.0 / 60.0, 0.0));
        if seen.last() != Some(&r.revealed()) {
            seen.push(r.revealed());
        }
    }
    assert_eq!(seen, vec![0, 1, 2, 3]);
    assert_eq!(kind_of(&r.act(ClimbResultAction::Next, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Game));
    assert_eq!(kind_of(&r.act(ClimbResultAction::Retry, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Game));
    assert_eq!(kind_of(&r.act(ClimbResultAction::Map, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::ClimbMap));
    assert_eq!(kind_of(&r.back(&mut h.ctx(0.0, 0.0))), Some(ScreenKind::ClimbMap));
    // A loss: no stars, nothing saved, no Next.
    let mut lost = ClimbResultScreen::new(ClimbRun::of_match(2, false, 3, 30_000), &h.data_dir, &opts);
    assert_eq!(lost.outcome.stars, 0);
    assert!(lost.act(ClimbResultAction::Next, &mut h.ctx(0.0, 0.0)).is_none());
    assert_eq!(SoloProgress::load_or_default(&h.data_dir), saved);
    // The last level has no Next either.
    let mut last = ClimbResultScreen::new(ClimbRun::of_match(60, true, 1, 99_000), &h.data_dir, &opts);
    assert!(last.act(ClimbResultAction::Next, &mut h.ctx(0.0, 0.0)).is_none());
    assert_eq!(SoloProgress::load_or_default(&h.data_dir).level_record(60).stars, 2);
    // A challenge result: the stars are the tier it ended on, slips are not goals.
    let ch = ClimbRun { level: 3, won: true, conceded: 1, ms: 20_000, stars: 2, challenge: Some(crate::game::challenge::ChallengeKind::Rally) };
    let r = ClimbResultScreen::new(ch, &h.data_dir, &opts);
    assert_eq!(r.outcome.stars, 2);
    assert_eq!(SoloProgress::load_or_default(&h.data_dir).level_record(3).stars, 2);
    // After a boss, Next goes to the map so the new sector's intro card shows first.
    let mut boss = ClimbResultScreen::new(ClimbRun::of_match(10, true, 0, 60_000), &h.data_dir, &opts);
    assert_eq!(kind_of(&boss.act(ClimbResultAction::Next, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::ClimbMap));
    let mut seen = SoloProgress::load_or_default(&h.data_dir);
    seen.mark_intro_seen(crate::game::solo::Sector::Nebula);
    seen.save(&h.data_dir).unwrap();
    assert_eq!(kind_of(&boss.act(ClimbResultAction::Next, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Game));
    let _ = std::fs::remove_dir_all(&h.data_dir);
}

#[test]
fn an_endless_result_keeps_the_bests_and_counts_the_score_up() {
    let mut h = scratch_harness("endless-result");
    let mut r = EndlessResultScreen::new(EndlessRun { score: 9, peak_level: 7, secs: 130.0 }, &h.data_dir);
    assert!(r.outcome.new_best_score && r.outcome.new_best_peak && !r.outcome.reached_ace);
    for _ in 0..90 {
        let _ = r.update(&mut h.ctx(1.0 / 60.0, 0.0));
    }
    // A worse run does not lower the bests, and an Ace run says so.
    let r2 = EndlessResultScreen::new(EndlessRun { score: 3, peak_level: solo::ace_level(), secs: 400.0 }, &h.data_dir);
    assert!(!r2.outcome.new_best_score && r2.outcome.reached_ace);
    let p = SoloProgress::load_or_default(&h.data_dir);
    assert_eq!((p.endless.best_score, p.endless.peak_level), (9, solo::ace_level()));
    let mut r2 = r2;
    assert_eq!(kind_of(&r2.act(EndlessResultAction::Again, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Game));
    assert_eq!(kind_of(&r2.act(EndlessResultAction::Solo, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Solo));
    let _ = std::fs::remove_dir_all(&h.data_dir);
}

/// Every drill screen runs its intro, 3-2-1 and its minute (90 s for the Handicap
/// challenge) headless (a bot on the band), then shows a result. A medal drill saves
/// the best and the medal; the challenge saves nothing until you say so.
#[test]
fn each_drill_screen_runs_its_time_headless_and_produces_a_result() {
    for kind in DrillKind::ALL {
        let mut h = scratch_harness(&format!("drill-{kind:?}"));
        let mut s = DrillScreen::with_seed(kind, 5).autoplay();
        assert_eq!(s.phase, Phase::Intro);
        // The intro waits for Start; frames do not start the drill.
        for _ in 0..30 {
            assert!(s.update(&mut h.ctx(1.0 / 60.0, 0.0)).is_none());
        }
        assert_eq!(s.phase, Phase::Intro);
        assert_eq!(s.drill().drill().time_left(), kind.secs());
        assert!(s.act(DrillAction::Start, &mut h.ctx(0.0, 0.0)).is_none());
        assert_eq!(s.phase, Phase::Countdown);
        let mut frames = 0;
        while s.phase != Phase::Result {
            assert!(s.update(&mut h.ctx(1.0 / 60.0, 0.0)).is_none());
            frames += 1;
            assert!(frames < 60 * 100, "{kind:?} did not finish");
        }
        // 3 s of countdown, then the drill's time.
        assert!((frames as f32 / 60.0 - (3.0 + kind.secs())).abs() < 1.0, "{kind:?}: {frames} frames");
        match kind.medals() {
            Some(medals) => {
                let o = s.outcome.expect("a result");
                assert_eq!(o.score, s.drill().drill().score());
                assert_eq!(o.medal, medals.medal(o.score));
                assert!(o.new_best || o.score == 0);
                let saved = SoloProgress::load_or_default(&h.data_dir);
                assert_eq!(saved.drill(kind).best, o.score);
                assert_eq!(saved.drill_medal(kind), o.medal);
            }
            None => {
                assert!(s.outcome.is_none(), "the challenge has no score or medal");
                assert_eq!(SoloProgress::load_or_default(&h.data_dir).drill(kind), Default::default());
            }
        }
        // The result card animates, and its buttons work.
        for _ in 0..180 {
            let _ = s.update(&mut h.ctx(1.0 / 60.0, 0.0));
        }
        assert_eq!(kind_of(&s.act(DrillAction::Retry, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Drill));
        assert_eq!(kind_of(&s.act(DrillAction::Training, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Training));
        assert_eq!(kind_of(&s.back(&mut h.ctx(0.0, 0.0))), Some(ScreenKind::Training));
        let _ = std::fs::remove_dir_all(&h.data_dir);
    }
}

/// The challenge's result card offers the handicap: "Set as my handicap" saves it to
/// the profile (the field the lobby -/+ uses); "Not now" leaves the profile alone.
#[test]
fn the_handicap_challenge_result_saves_to_the_profile_only_when_asked() {
    use crate::platform::data_dir::Profile;
    for save in [true, false] {
        let mut h = scratch_harness(&format!("drill-handicap-save-{save}"));
        assert_eq!(h.profile.handicap, 10);
        // A hands-off run: every ball is lost, so the result is the floor, 0.5.
        let mut s = DrillScreen::with_seed(DrillKind::Handicap, 3).started();
        while s.phase != Phase::Result {
            let _ = s.update(&mut h.ctx(1.0 / 60.0, 0.0));
        }
        assert_eq!(s.handicap_result(), Some(5));
        // Saving needs a better number to show a change: offer 1.3.
        s.offer_handicap_for_test(13);
        let t = if save { s.act(DrillAction::SetHandicap, &mut h.ctx(0.0, 0.0)) } else { s.act(DrillAction::Training, &mut h.ctx(0.0, 0.0)) };
        assert_eq!(kind_of(&t), if save { None } else { Some(ScreenKind::Training) });
        let want = if save { 13 } else { 10 };
        assert_eq!(h.profile.handicap, want);
        assert_eq!(Profile::load(&h.data_dir).handicap, if save { 13 } else { Profile::default().handicap });
        assert_eq!(s.handicap_saved(), save);
        let _ = std::fs::remove_dir_all(&h.data_dir);
    }
}

#[test]
fn a_drill_pauses_and_a_better_run_flags_the_new_medal() {
    let mut h = scratch_harness("drill-pause");
    let mut s = DrillScreen::with_seed(DrillKind::Catch, 5).started().autoplay();
    for _ in 0..(60 * 5) {
        let _ = s.update(&mut h.ctx(1.0 / 60.0, 0.0));
    }
    assert_eq!(s.phase, Phase::Run);
    let left = s.drill().drill().time_left();
    assert!(left < 60.0);
    assert!(s.back(&mut h.ctx(0.0, 0.0)).is_none() && s.paused());
    for _ in 0..120 {
        let _ = s.update(&mut h.ctx(1.0 / 60.0, 0.0));
    }
    assert_eq!(s.drill().drill().time_left(), left, "the clock waits behind the menu");
    assert!(s.back(&mut h.ctx(0.0, 0.0)).is_none() && !s.paused());
    // Medal bookkeeping: bronze first, then silver is a new medal, a repeat of silver is not.
    let mut p = SoloProgress::default();
    let m = DrillKind::Fire.medals().unwrap();
    assert!(p.record_drill(DrillKind::Fire, m.bronze).new_medal);
    assert!(p.record_drill(DrillKind::Fire, m.silver).new_medal);
    let again = p.record_drill(DrillKind::Fire, m.silver);
    assert!(!again.new_medal && !again.new_best && again.medal == Medal::Silver);
    let _ = std::fs::remove_dir_all(&h.data_dir);
}

// ─── Settings: the scrolling body keeps the touches (device bug, 0.2.0) ─────

/// One synthetic tap (press, then release) at `p`, a frame each.
fn tap_at(e: &mut Engine, p: egui::Pos2) {
    for pressed in [true, false] {
        let raw = egui::RawInput {
            events: vec![
                egui::Event::PointerMoved(p),
                egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() },
            ],
            ..Default::default()
        };
        let out = e.frame(1.0 / 60.0, twang_core::Vec2::new(450.0, 900.0), 1.0, raw);
        assert!(!out.quit);
    }
}

/// Settings froze for the rest of the process once its header had been
/// pressed (the on-screen Back): the header is a full-screen Area in the same
/// egui order as the scrolling body, a press raised it above the body, and
/// egui keeps that order when both reappear, so every body touch (relay X,
/// the relay field, scrolling, switches) went to the header.
#[test]
fn settings_body_keeps_touches_after_the_header_is_pressed() {
    let net = decented_signet::relay::FakeNetwork::new();
    let mut e = engine_for(online("settings-layers", &net, None), Box::new(SettingsScreen::new()));
    for _ in 0..3 {
        frame(&mut e);
    }
    let body = egui::LayerId::new(egui::Order::Middle, egui::Id::new("settings-body"));
    let mid = egui::pos2(225.0, 600.0);
    assert_eq!(e.egui.layer_id_at(mid), Some(body), "a fresh Settings: the body is on top");
    let header_y = e.insets.top + 25.0;
    // The on-screen Back (top left), then back into Settings.
    tap_at(&mut e, egui::pos2(54.0, header_y));
    frame(&mut e);
    assert_eq!(e.kind(), crate::ui::screens::ScreenKind::Home);
    e.router.apply(crate::ui::screens::Transition::To(Box::new(SettingsScreen::new())));
    for _ in 0..3 {
        frame(&mut e);
    }
    assert_eq!(e.egui.layer_id_at(mid), Some(body), "after a header press the body still gets its touches");
    // A press on the header while Settings shows must not bury the body either.
    tap_at(&mut e, egui::pos2(225.0, header_y));
    frame(&mut e);
    assert_eq!(e.egui.layer_id_at(mid), Some(body));
}

/// The on-screen Back on the Friends (played-with)
/// screen did nothing. Its header and body were two full-screen Areas in one
/// egui order; the body, made later, sat over the Back button and took the
/// tap. Now both live in one Area, and a tap on Back goes up to PLAY FRIENDS.
#[test]
fn the_on_screen_back_on_the_played_with_screen_goes_up() {
    let net = decented_signet::relay::FakeNetwork::new();
    let mut e = engine_for(online("friends-back", &net, None), Box::new(crate::ui::screens::friends_list::FriendsListScreen::new()));
    for _ in 0..3 {
        frame(&mut e);
    }
    assert_eq!(e.kind(), ScreenKind::FriendsList);
    let header_y = e.insets.top + 25.0;
    tap_at(&mut e, egui::pos2(54.0, header_y));
    frame(&mut e);
    assert_eq!(e.kind(), ScreenKind::Friends, "the on-screen Back does what system Back does");
}

// ─── Friend links (v0.5.0) ──────────────────────────────────────────────────

mod friend_links {
    use super::*;
    use crate::online::friend_link;
    use crate::ui::screens::friend_link::{FriendLinkAction, FriendLinkScreen, QUESTION};
    use crate::ui::screens::friends_list::{FriendsListScreen, PanelAction};
    use decented_signet::FriendLink;

    fn now() -> u64 {
        crate::online::persona::unix_now()
    }

    fn some_link() -> FriendLink {
        FriendLink::new(nostr::Keys::generate().public_key(), vec!["wss://r.example".into()], "twangthang", now(), 7 * 86_400).unwrap()
    }

    fn to_friends(e: &mut Engine) {
        e.router.apply(Transition::To(Box::new(FriendsListScreen::new())));
        for _ in 0..3 {
            frame(e);
        }
        assert_eq!(e.kind(), ScreenKind::FriendsList);
    }

    fn set_clipboard(e: &mut Engine, text: &str) {
        e.online.platform = Box::new(crate::platform::os::RecordingPlatform { clipboard: Some(text.into()), ..Default::default() });
    }

    fn toast(e: &Engine) -> String {
        e.toast.as_ref().map(|(m, _)| m.clone()).unwrap_or_default()
    }

    #[test]
    fn a_link_is_shared_pasted_confirmed_added_and_both_sides_hear_of_it() {
        let net = FakeNetwork::new();
        // The tick is hers to type, and never drawn (below).
        let mut a = signed_in_engine("fl-ira", &net, "Ira \u{2714}");
        let mut b = signed_in_engine("fl-tess", &net, "Tess");
        to_friends(&mut a);
        to_friends(&mut b);

        // Ira shares a link.
        assert!(a.with_screen::<FriendsListScreen>(|s, ctx| s.act(PanelAction::ShareFriendLink, ctx)));
        let shared = a.online.platform.recorded().unwrap().shared.clone();
        assert_eq!(shared.len(), 1);
        assert!(shared[0].starts_with("Play Twang Thang with me: twangthang://friend#"), "{}", shared[0]);
        assert_eq!(a.online.friend_links().len(), 1);
        assert!(paints(&mut a, "1 friend link active · expires in"));
        assert!(paints(&mut a, "7 days"), "a fresh link lasts a week");

        // Tess pastes the whole line.
        set_clipboard(&mut b, &format!("hi!\n{}", shared[0]));
        assert!(b.with_screen::<FriendsListScreen>(|s, ctx| s.act(PanelAction::PasteFriendLink, ctx)));
        assert_eq!(b.kind(), ScreenKind::FriendLink);
        assert!(paints(&mut b, QUESTION));
        assert!(paints(&mut b, "Tess"), "the confirm screen shows her name");
        // Nothing has been sent yet.
        assert!(b.online.pending_friend_links().is_empty());
        assert!(b.with_screen::<FriendLinkScreen>(|s, ctx| s.act(FriendLinkAction::Send, ctx)));
        assert_eq!(b.kind(), ScreenKind::FriendsList);

        // Ira sees the request.
        run_both(&mut a, &mut b, T, "hello", |a, _| !a.online.friend_hellos().is_empty());
        assert!(paints(&mut a, "used your friend link"));
        assert!(paints(&mut a, "(their name)"), "the name is marked as their claim");
        assert!(paints(&mut a, "npub1"), "with the persona's short npub");
        assert!(paints(&mut b, "Waiting for your friend to add you · expires in"));
        let hello = a.online.friend_hellos().remove(0);
        assert_eq!(hello.name, "Tess");
        assert!(a.online.friends().is_empty(), "not added without a tap");
        assert!(a.with_screen::<FriendsListScreen>(|s, ctx| s.act(PanelAction::AcceptHello(hello.id.clone()), ctx)));

        // Both books have the other; Tess is told.
        run_both(&mut a, &mut b, T, "reply", |_, b| !b.online.friends().is_empty());
        assert_eq!(a.online.friends().len(), 1);
        assert_eq!(a.online.friends()[0].name, "Tess");
        assert_eq!(b.online.friends()[0].name, "Ira");
        assert!(a.online.friend_hellos().is_empty());
        assert!(b.online.pending_friend_links().is_empty());
        let mut told = false;
        for _ in 0..10 {
            told |= toast(&b).contains("Ira (npub1") && toast(&b).contains("added you");
            assert!(!toast(&b).contains('\u{2714}'), "{}", toast(&b));
            frame(&mut b);
        }
        assert!(told, "toast on the link user's side: {:?}", toast(&b));
        assert!(b.online.invites().is_empty(), "a friend reply is not a game invite");
        // Ira's row is gone and her list shows Tess, added today, with no games yet.
        assert!(paints(&mut a, "Tess"));
        assert!(paints(&mut a, "added today"));
        assert_eq!(a.online.friends()[0].entry.games, 0);
        assert!(paints(&mut b, "added today"));
    }

    #[test]
    fn declining_from_the_screen_adds_nobody() {
        let net = FakeNetwork::new();
        let mut a = signed_in_engine("fd-ira", &net, "Ira");
        let mut b = signed_in_engine("fd-tess", &net, "Tess");
        to_friends(&mut a);
        let link = a.online.create_friend_link().unwrap();
        b.online.use_friend_link(&link);
        run_both(&mut a, &mut b, T, "hello", |a, _| !a.online.friend_hellos().is_empty());
        let id = a.online.friend_hellos()[0].id.clone();
        assert!(a.with_screen::<FriendsListScreen>(|s, ctx| s.act(PanelAction::DeclineHello(id), ctx)));
        assert!(a.online.friend_hellos().is_empty());
        for _ in 0..30 {
            frame(&mut a);
            frame(&mut b);
            std::thread::sleep(Duration::from_millis(4));
        }
        assert!(a.online.friends().is_empty() && b.online.friends().is_empty());
        assert!(a.with_screen::<FriendsListScreen>(|s, ctx| s.act(PanelAction::CancelFriendLink(link.hash()), ctx)));
        assert!(a.online.friend_links().is_empty());
    }

    #[test]
    fn signed_out_the_screen_says_to_sign_in_and_a_link_goes_through_sign_in() {
        let net = FakeNetwork::new();
        let mut e = engine_for(online("fl-out", &net, None), Box::new(HomeScreen::new()));
        to_friends(&mut e);
        assert!(paints(&mut e, "Sign in to use friend links"));
        // A link opened while signed out goes to sign-in, then on to the confirm screen.
        let link = some_link();
        let mut h = Harness::new();
        let t = crate::ui::screens::friend_link::open(&mut h.ctx(0.0, 0.0), link.clone());
        let Transition::To(mut s) = t else { panic!("expected sign-in") };
        assert_eq!(s.kind(), ScreenKind::SignIn);
        assert_eq!(s.as_any_mut().downcast_mut::<SignInScreen>().unwrap().then, After::FriendLink(link));
    }

    #[test]
    fn a_friend_link_intent_opens_the_confirm_screen_and_bad_ones_are_said_so() {
        let link = some_link();
        let url = link.encode(friend_link::SHARE_PREFIX);
        let mut e = engine_with_launch_links("fl-intent", Some("Ivo"), &[&url], Box::new(HomeScreen::new()));
        for _ in 0..5 {
            frame(&mut e);
        }
        assert_eq!(e.kind(), ScreenKind::FriendLink);
        assert!(e.online.pending_friend_link.is_none());
        assert!(!e.link_prompt_showing(), "it is not an invite-code prompt");
        // Cancel sends nothing.
        assert!(e.with_screen::<FriendLinkScreen>(|s, ctx| s.act(FriendLinkAction::Cancel, ctx)));
        assert!(e.online.pending_friend_links().is_empty());

        let mut e = engine_with_launch_links("fl-bad", Some("Ivo"), &["twangthang://friend#nonsense"], Box::new(HomeScreen::new()));
        frame(&mut e);
        assert_eq!(e.kind(), ScreenKind::Home);
        assert_eq!(toast(&e), "That friend link isn't valid.");

        // Your own link is refused with words.
        let net = FakeNetwork::new();
        let mut o = online("fl-own", &net, Some("Ivo"));
        assert!(o.sign_in_blocking(T));
        let mine = o.create_friend_link().unwrap();
        let mut e = engine_for(o, Box::new(HomeScreen::new()));
        e.online.pending_friend_link = Some(mine);
        for _ in 0..3 {
            frame(&mut e);
        }
        assert_eq!(e.kind(), ScreenKind::FriendsList);
        assert_eq!(toast(&e), "That's your own friend link.");
    }

    #[test]
    fn a_friend_link_waits_while_a_match_is_live() {
        let link = some_link();
        let m = crate::game::PracticeMatch::new(crate::game::PracticeKind::Duel, twang_core::Difficulty::Easy, "Me", 0, 3);
        let game = GameScreen::with_match(m.into(), &Options::default());
        let mut e = engine_with_launch_links("fl-match", Some("Gail"), &[&link.encode(friend_link::SHARE_PREFIX)], Box::new(game));
        for _ in 0..60 {
            frame(&mut e);
        }
        assert_eq!(e.kind(), ScreenKind::Game);
        assert!(e.online.pending_friend_link.is_some(), "kept for later");
    }

    #[test]
    fn the_first_launch_clipboard_finds_a_friend_link_too() {
        let net = FakeNetwork::new();
        let link = some_link();
        let mut o = online("fl-clip", &net, None);
        o.platform = Box::new(crate::platform::os::RecordingPlatform { clipboard: Some(friend_link::copy_line(&link)), ..Default::default() });
        let dir = o.net_config().data_dir.clone();
        let mut e = Engine::new(Box::new(HomeScreen::new()), Audio::silent(), Box::new(NoHaptics::default()), Profile::default(), dir, Options::default(), o);
        e.on_focus_gained();
        assert_eq!(e.online.pending_friend_link.as_ref(), Some(&link));
        assert!(e.online.pending_link.is_none());
    }

    /// A stale game-invite banner came back after an upgrade. Nothing
    /// is persisted for invites; what can come back is a replayed wrap, so a
    /// listed invite is checked against its expiry every time it is read.
    #[test]
    fn an_invite_is_never_listed_past_its_expiry() {
        let net = FakeNetwork::new();
        let mut o = online("inv-expiry", &net, Some("Zed"));
        assert!(o.sign_in_blocking(T));
        let (p, r) = (nostr::Keys::generate().public_key(), nostr::Keys::generate().public_key());
        let mk = |id: &str, expires_at: u64| decented_signet::Invite {
            payload: decented_signet::InvitePayload { host_name: "Max".into(), code: "ABCDEF".into(), expires_at },
            persona: p,
            runtime: r,
            name: "Max".into(),
            contact: None,
            id: id.into(),
            new_runtime: None,
            attestation: String::new(),
        };
        o.push_invite(mk("expired", now() - 1));
        assert!(o.invites().is_empty(), "an already expired invite is never queued");
        o.push_invite(mk("short", now() + 1));
        assert_eq!(o.invites().len(), 1);
        std::thread::sleep(Duration::from_millis(1_200));
        assert!(o.invites().is_empty(), "lapsed between frames: not listed, whatever the cleanup did");
    }

    fn hello(name: &str, persona: nostr::PublicKey) -> decented_signet::FriendHello {
        decented_signet::FriendHello {
            id: "00".repeat(32),
            name: name.into(),
            link: "11".repeat(32),
            persona,
            runtime: nostr::Keys::generate().public_key(),
        }
    }

    /// A stranger with a forwarded link types "Mum". Only a persona that
    /// is one of my contacts gets my label and the tick.
    #[test]
    fn a_claimed_name_is_marked_and_only_a_contact_gets_the_tick() {
        use crate::ui::screens::friends_list::hello_view;
        let (mum, stranger) = (nostr::Keys::generate().public_key(), nostr::Keys::generate().public_key());
        let contacts = vec![decented_signet::Contact { id: "a".repeat(32), display_name: "Mum".into(), identities: vec![mum], tier: Some(decented_signet::Tier::Kin), blocked: false }];
        let v = hello_view(&hello("Mum", stranger), &contacts);
        assert_eq!((v.title.as_str(), v.tick, v.claimed), ("Mum", false, true));
        assert!(v.sub.starts_with("npub1") && v.sub.contains("used your friend link"), "{}", v.sub);
        assert_eq!(v.sub, format!("{} \u{b7} used your friend link", crate::online::persona::short_npub(&stranger)));
        // The real contact, who typed something else: my label, tick, tier; no claim mark.
        let v = hello_view(&hello("mummy", mum), &contacts);
        assert_eq!((v.title.as_str(), v.tick, v.claimed, v.tier), ("Mum", true, false, Some(decented_signet::Tier::Kin)));
        // No name at all.
        let v = hello_view(&hello("", stranger), &contacts);
        assert_eq!((v.title.as_str(), v.tick, v.claimed), ("Someone", false, false));
    }

    #[test]
    fn a_friend_with_no_games_reads_added_and_one_with_games_reads_when_played() {
        use crate::ui::screens::friends_list::when_text;
        assert_eq!(when_text(0, now(), now()), "added today");
        assert_eq!(when_text(0, now() - 86_400, now()), "added yesterday");
        assert_eq!(when_text(3, now(), now()), "today");
    }

    /// An invite you joined or dismissed is not shown again, even when
    /// the relay replays it after a restart.
    #[test]
    fn a_dismissed_invite_stays_gone_after_a_restart() {
        let net = FakeNetwork::new();
        let mut o = online("inv-handled", &net, Some("Zed"));
        assert!(o.sign_in_blocking(T));
        let dir = o.net_config().data_dir.clone();
        let (p, r) = (nostr::Keys::generate().public_key(), nostr::Keys::generate().public_key());
        let mk = |id: &str| decented_signet::Invite {
            payload: decented_signet::InvitePayload { host_name: "Max".into(), code: "ABCDEF".into(), expires_at: now() + 600 },
            persona: p,
            runtime: r,
            name: "Max".into(),
            contact: None,
            id: id.into(),
            new_runtime: None,
            attestation: String::new(),
        };
        o.push_invite(mk("joined"));
        o.push_invite(mk("dismissed"));
        o.push_invite(mk("waiting"));
        assert_eq!(o.invites().len(), 3);
        o.dismiss_invite("joined");
        o.dismiss_invite("dismissed");
        drop(o);

        let mut o = online_at(dir, &net, Some("Zed"));
        o.push_invite(mk("joined"));
        o.push_invite(mk("dismissed"));
        assert!(o.invites().is_empty(), "answered invites are not listed again");
        o.push_invite(mk("waiting"));
        assert_eq!(o.invites().len(), 1, "one nobody answered still is");
    }

    /// Ask the Play online screen on `e` and let the fake My Signet allow it.
    fn approve_play_online(e: &mut Engine) {
        use crate::ui::screens::play_online::{PlayOnlineAction, PlayOnlineScreen, Return, Stage as PStage};
        e.router.apply(Transition::To(Box::new(PlayOnlineScreen::new(Return::Home))));
        for _ in 0..3 {
            frame(e);
        }
        assert_eq!(e.kind(), ScreenKind::PlayOnline);
        assert!(e.with_screen::<PlayOnlineScreen>(|s, ctx| s.act(PlayOnlineAction::Ask, ctx)));
        let deadline = Instant::now() + T;
        let link = loop {
            frame(e);
            let s = e.router.screen().as_any_mut().downcast_mut::<PlayOnlineScreen>().unwrap();
            match s.link().filter(|l| !l.is_empty()) {
                Some(l) if matches!(s.stage(), PStage::Waiting { host: Some(_) }) => break l.to_string(),
                _ => {}
            }
            assert!(Instant::now() < deadline, "no link");
            std::thread::sleep(Duration::from_millis(4));
        };
        e.online.fake_approve_permission(&link);
        let deadline = Instant::now() + T;
        loop {
            frame(e);
            let s = e.router.screen().as_any_mut().downcast_mut::<PlayOnlineScreen>().unwrap();
            if matches!(s.stage(), PStage::Approved { .. }) {
                break;
            }
            assert!(Instant::now() < deadline, "not approved: {:?}", s.stage());
            std::thread::sleep(Duration::from_millis(4));
        }
    }

    /// A persona with no bunker that My Signet allowed to play online can use
    /// friend links, and its invite inbox starts at the approval.
    #[test]
    fn an_approved_persona_with_no_bunker_gets_friend_links_and_its_inbox() {
        let net = FakeNetwork::new();
        let mut a = signed_in_engine("flnb-ira", &net, "Ira");
        let mut o = online("flnb-tess", &net, Some("Tess"));
        o.fake_without_bunker();
        assert!(o.sign_in_with_signet_blocking(T));
        let mut b = engine_for(o, Box::new(HomeScreen::new()));
        assert!(!b.online.can_verify(), "no bunker");
        assert!(!b.online.inbox_running(), "no inbox before the approval");
        to_friends(&mut a);

        approve_play_online(&mut b);
        assert!(b.online.inbox_running(), "the inbox starts when the approval lands");
        assert_eq!(b.online.prepare_online(), crate::online::OnlinePrep::Ready);
        assert!(!b.online.can_verify(), "still no bunker");
        to_friends(&mut b);

        assert!(a.with_screen::<FriendsListScreen>(|s, ctx| s.act(PanelAction::ShareFriendLink, ctx)));
        let shared = a.online.platform.recorded().unwrap().shared.clone();
        set_clipboard(&mut b, &shared[0]);
        assert!(b.with_screen::<FriendsListScreen>(|s, ctx| s.act(PanelAction::PasteFriendLink, ctx)));
        assert_eq!(b.kind(), ScreenKind::FriendLink, "the gate opens the link screen, not Play online");
        assert!(b.with_screen::<FriendLinkScreen>(|s, ctx| s.act(FriendLinkAction::Send, ctx)));
        assert_eq!(b.kind(), ScreenKind::FriendsList);
        assert!(!toast(&b).contains("sign in with My Signet first"), "{:?}", toast(&b));

        run_both(&mut a, &mut b, T, "hello", |a, _| !a.online.friend_hellos().is_empty());
        let hello = a.online.friend_hellos().remove(0);
        assert_eq!(hello.name, "Tess");
        assert!(a.with_screen::<FriendsListScreen>(|s, ctx| s.act(PanelAction::AcceptHello(hello.id.clone()), ctx)));
        // The reply reaches Tess through her inbox.
        run_both(&mut a, &mut b, T, "reply", |_, b| !b.online.friends().is_empty());
        assert_eq!(b.online.friends()[0].name, "Ira");
    }

    /// Starts an ask on the Play online screen of a fresh Kid persona and
    /// returns the engine with the first link.
    fn play_online_waiting(tag: &str) -> (Engine, String) {
        use crate::ui::screens::play_online::{PlayOnlineAction, PlayOnlineScreen, Return};
        let net = FakeNetwork::new();
        let mut o = online(tag, &net, Some("Kid"));
        o.fake_without_bunker();
        assert!(o.sign_in_with_signet_blocking(T));
        let mut e = engine_for(o, Box::new(HomeScreen::new()));
        e.router.apply(Transition::To(Box::new(PlayOnlineScreen::new(Return::Home))));
        for _ in 0..3 {
            frame(&mut e);
        }
        assert!(e.with_screen::<PlayOnlineScreen>(|s, ctx| s.act(PlayOnlineAction::Ask, ctx)));
        let link = next_play_online_link(&mut e, None);
        (e, link)
    }

    /// Frames until the screen waits on a link other than `not`.
    fn next_play_online_link(e: &mut Engine, not: Option<&str>) -> String {
        use crate::ui::screens::play_online::{PlayOnlineScreen, Stage as PStage};
        let deadline = Instant::now() + T;
        loop {
            frame(e);
            let s = e.router.screen().as_any_mut().downcast_mut::<PlayOnlineScreen>().unwrap();
            if let (Some(l), PStage::Waiting { host: Some(_) }) = (s.link().filter(|l| !l.is_empty()), s.stage()) {
                if Some(l) != not {
                    return l.to_string();
                }
            }
            assert!(Instant::now() < deadline, "no link");
            std::thread::sleep(Duration::from_millis(4));
        }
    }

    fn link_t(link: &str) -> u64 {
        link.split('?').nth(1).unwrap().split('&').find_map(|kv| kv.strip_prefix("t=")).unwrap().parse().unwrap()
    }

    fn tap_open_my_signet(e: &mut Engine) {
        use crate::ui::screens::play_online::{PlayOnlineAction, PlayOnlineScreen};
        assert!(e.with_screen::<PlayOnlineScreen>(|s, ctx| s.act(PlayOnlineAction::OpenMySignet, ctx)));
    }

    /// My Signet drops a link whose time is over 300 s off. "Open My Signet"
    /// reopens a young link (100 s) and, past 240 s, mints a fresh one: the
    /// old ask is superseded, only the newest ask's answer counts, and the
    /// player's wait clock goes on from the first tap.
    #[test]
    fn open_my_signet_reopens_a_young_link_and_mints_a_fresh_one_when_it_is_old() {
        use crate::ui::screens::play_online::{PlayOnlineScreen, Stage as PStage};
        let (mut e, first) = play_online_waiting("fresh-link");
        assert!(paints(&mut e, "In My Signet"));
        assert!(paints(&mut e, "About 10 minutes left"));
        // 100 s on: the same link opens again, the same ask goes on.
        e.online.clock_ahead = 100;
        tap_open_my_signet(&mut e);
        assert_eq!(e.online.platform.recorded().unwrap().opened, vec![first.clone()]);
        assert_eq!(e.router.screen().as_any_mut().downcast_mut::<PlayOnlineScreen>().unwrap().link(), Some(first.as_str()));
        // 260 s on: a new link is minted and opened by itself.
        e.online.clock_ahead = 260;
        tap_open_my_signet(&mut e);
        let second = next_play_online_link(&mut e, Some(&first));
        assert_ne!(first, second);
        let now = e.online.clock_now();
        assert!(link_t(&second).abs_diff(unix_now_for_test()) <= 5, "the new link is stamped with the real time");
        assert!(link_t(&first).abs_diff(now) > 240, "the old one is too old to reopen");
        assert!(link_t(&second).abs_diff(now) <= 300, "My Signet would take the new one");
        let opened = e.online.platform.recorded().unwrap().opened.clone();
        assert_eq!(opened, vec![first.clone(), second.clone()], "the new link was opened without another tap");
        // One wait clock: 260 s of the 10 minutes are gone, not restarted.
        assert!(paints(&mut e, "About 6 minutes left"));
        // Only the newest ask's answer counts.
        e.online.fake_approve_permission(&first);
        for _ in 0..40 {
            frame(&mut e);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(matches!(e.router.screen().as_any_mut().downcast_mut::<PlayOnlineScreen>().unwrap().stage(), PStage::Waiting { .. }));
        e.online.fake_approve_permission(&second);
        let deadline = Instant::now() + T;
        loop {
            frame(&mut e);
            let s = e.router.screen().as_any_mut().downcast_mut::<PlayOnlineScreen>().unwrap();
            if matches!(s.stage(), PStage::Approved { .. }) {
                break;
            }
            assert!(Instant::now() < deadline, "the newest ask's approval was lost: {:?}", s.stage());
            std::thread::sleep(Duration::from_millis(4));
        }
    }

    fn unix_now_for_test() -> u64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
    }

    /// A link opened in time stays the ask until the player taps again: the
    /// screen does not change on its own at 280 s, and a guardian's late
    /// answer still lands.
    #[test]
    fn an_opened_play_online_link_keeps_waiting_until_the_player_taps_again() {
        use crate::ui::screens::play_online::{PlayOnlineScreen, Stage as PStage};
        let (mut e, link) = play_online_waiting("opened-link");
        tap_open_my_signet(&mut e);
        assert_eq!(e.online.platform.recorded().unwrap().opened, vec![link.clone()]);
        for secs in [280, 400, 659] {
            e.online.clock_ahead = secs;
            assert!(paints(&mut e, "Your guardian says yes") || paints(&mut e, "asks a guardian instead"), "{secs} s: the steps stay");
            let s = e.router.screen().as_any_mut().downcast_mut::<PlayOnlineScreen>().unwrap();
            assert_eq!(s.link(), Some(link.as_str()), "{secs} s: the ask was not replaced");
        }
        assert_eq!(e.online.platform.recorded().unwrap().opened.len(), 1);
        e.online.fake_approve_permission(&link);
        let deadline = Instant::now() + T;
        loop {
            frame(&mut e);
            let s = e.router.screen().as_any_mut().downcast_mut::<PlayOnlineScreen>().unwrap();
            if matches!(s.stage(), PStage::Approved { .. }) {
                break;
            }
            assert!(Instant::now() < deadline, "the late approval was lost: {:?}", s.stage());
            std::thread::sleep(Duration::from_millis(4));
        }
    }

    /// Back in the foreground during the wait: the relay is told to listen
    /// again at once, "Checking for the answer" shows until it does, and an
    /// answer that arrived meanwhile is still heard.
    #[test]
    fn coming_back_to_the_game_checks_for_the_answer_at_once() {
        use crate::ui::screens::play_online::{PlayOnlineScreen, Stage as PStage, CHECKING_TEXT};
        let (mut e, link) = play_online_waiting("checking");
        tap_open_my_signet(&mut e);
        assert!(!paints(&mut e, CHECKING_TEXT));
        e.on_resume();
        assert!(paints(&mut e, CHECKING_TEXT));
        assert!(paints(&mut e, "Come back here"));
        // The guardian said yes while the game was away.
        e.online.fake_approve_permission(&link);
        let deadline = Instant::now() + T;
        loop {
            frame(&mut e);
            let s = e.router.screen().as_any_mut().downcast_mut::<PlayOnlineScreen>().unwrap();
            if matches!(s.stage(), PStage::Approved { .. }) {
                break;
            }
            assert!(Instant::now() < deadline, "the answer was not heard: {:?}", s.stage());
            std::thread::sleep(Duration::from_millis(4));
        }
    }

    /// An answer stored by an older ask (here: the guardian answered a link
    /// that a newer ask has since replaced) still finishes the waiting
    /// screen, whichever ask stored it.
    #[test]
    fn a_stored_approval_ends_the_wait_whichever_ask_stored_it() {
        use crate::ui::screens::play_online::{PlayOnlineScreen, Stage as PStage};
        let (mut e, _first) = play_online_waiting("stored-elsewhere");
        // A second ask outside the screen supersedes the screen's, and is
        // approved: the screen's own ask ends without an Approved.
        let other = e.online.ask_online_permission();
        let deadline = Instant::now() + T;
        let other_link = loop {
            if !other.app_link().is_empty() {
                break other.app_link().to_string();
            }
            assert!(Instant::now() < deadline, "no link");
            std::thread::sleep(Duration::from_millis(4));
        };
        e.online.fake_approve_permission(&other_link);
        let deadline = Instant::now() + T;
        while !matches!(other.poll(), Some(decented_signet::PermissionEvent::Approved(_))) {
            assert!(Instant::now() < deadline, "the outside ask was not approved");
            std::thread::sleep(Duration::from_millis(4));
        }
        frame(&mut e);
        let s = e.router.screen().as_any_mut().downcast_mut::<PlayOnlineScreen>().unwrap();
        assert!(matches!(s.stage(), PStage::Approved { .. }), "{:?}", s.stage());
    }

    /// A renewal ("Ask again" while an approval is still valid) keeps waiting
    /// for the new answer: the old stored approval does not end it.
    #[test]
    fn a_renewal_waits_for_the_new_answer_not_the_old_approval() {
        use crate::ui::screens::play_online::{PlayOnlineAction, PlayOnlineScreen, Stage as PStage};
        let (mut e, first) = play_online_waiting("renewal");
        e.online.fake_approve_permission(&first);
        let deadline = Instant::now() + T;
        loop {
            frame(&mut e);
            let s = e.router.screen().as_any_mut().downcast_mut::<PlayOnlineScreen>().unwrap();
            if matches!(s.stage(), PStage::Approved { .. }) {
                break;
            }
            assert!(Instant::now() < deadline, "the first ask was not approved");
        }
        assert!(e.online.online_allowed_until().is_some());
        assert!(e.with_screen::<PlayOnlineScreen>(|s, ctx| s.act(PlayOnlineAction::Ask, ctx)));
        let second = next_play_online_link(&mut e, Some(&first));
        for _ in 0..20 {
            frame(&mut e);
        }
        let s = e.router.screen().as_any_mut().downcast_mut::<PlayOnlineScreen>().unwrap();
        assert!(matches!(s.stage(), PStage::Waiting { .. }), "the old approval ended the renewal: {:?}", s.stage());
        e.online.fake_approve_permission(&second);
        let deadline = Instant::now() + T;
        loop {
            frame(&mut e);
            let s = e.router.screen().as_any_mut().downcast_mut::<PlayOnlineScreen>().unwrap();
            if matches!(s.stage(), PStage::Approved { .. }) {
                break;
            }
            assert!(Instant::now() < deadline, "the renewal was not approved");
        }
    }

    /// With no answer the line clears by itself once the relay is listening.
    #[test]
    fn the_checking_line_clears_once_the_relay_is_listening() {
        use crate::ui::screens::play_online::CHECKING_TEXT;
        let (mut e, _link) = play_online_waiting("checking-clears");
        e.on_resume();
        assert!(paints(&mut e, CHECKING_TEXT));
        for _ in 0..90 {
            frame(&mut e);
        }
        assert!(!paints(&mut e, CHECKING_TEXT));
    }

}

// ─── Thumb offset (the player's grip) ───────────────────────────────────────

/// The profile's thumb offset runs on every field a person drives with their thumbs:
/// a practice match (and so a rematch on the same session), a drill, an Academy lesson.
/// A bot or pilot on the band keeps the defaults.
#[test]
fn the_profile_grip_runs_on_the_players_own_fields_and_not_on_a_bots() {
    use crate::game::PracticeKind;
    use twang_core::Grip;
    let mine = Grip { inset: 0.08, lift: 0.11 };
    let mut h = Harness::new();
    h.profile.set_grip(mine);
    // Practice: my field has it.
    let mut g = GameScreen::new(PracticeKind::Duel, twang_core::Difficulty::Easy, &h.profile, &h.opts);
    for _ in 0..30 {
        let _ = g.update(&mut h.ctx(1.0 / 60.0, 0.0));
    }
    let me = g.driver().me().sim().expect("my field runs");
    assert_eq!(me.grip(), Some(mine));
    // A drill, and its restart.
    let mut d = DrillScreen::with_seed(DrillKind::Catch, 5).started();
    let _ = d.update(&mut h.ctx(1.0 / 60.0, 0.0));
    assert_eq!(d.drill().drill().sim().grip(), Some(mine));
    // A bot-driven drill (--autoplay, demos) keeps the defaults.
    let mut d = DrillScreen::with_seed(DrillKind::Catch, 5).started().autoplay();
    let _ = d.update(&mut h.ctx(1.0 / 60.0, 0.0));
    assert_eq!(d.drill().drill().sim().grip(), None);
    // The Academy.
    let mut t = AcademyScreen::at_lesson(3);
    let _ = t.update(&mut h.ctx(1.0 / 60.0, 0.0));
    assert_eq!(t.sim_grip(), Some(mine));
    let mut t = AcademyScreen::at_lesson(3).with_pilot(Skill::catcher(1.0));
    let _ = t.update(&mut h.ctx(1.0 / 60.0, 0.0));
    assert_eq!(t.sim_grip(), None, "a pilot keeps the defaults");
}

/// Settings has the one row, and it opens the calibration screen.
#[test]
fn settings_thumb_offset_opens_the_calibration_screen_on_the_players_values() {
    let mut h = Harness::new();
    h.profile.set_grip(twang_core::Grip { inset: 0.1, lift: 0.02 });
    let mut s = SettingsScreen::new();
    let t = s.act(SettingsAction::ThumbOffset, &mut h.ctx(0.0, 0.0));
    assert_eq!(kind_of(&t), Some(ScreenKind::Calibrate));
    let Transition::To(mut next) = t else { unreachable!() };
    let cal = next.as_any_mut().downcast_mut::<crate::ui::screens::calibrate::CalibrateScreen>().unwrap();
    assert_eq!(cal.grip(), twang_core::Grip { inset: 0.1, lift: 0.02 });
}

// ─── Settings: Last crash ───────────────────────────────────────────────────

#[test]
fn settings_shows_the_last_crash_only_while_a_report_is_kept_and_copies_and_clears_it() {
    use crate::platform::crash;
    let net = FakeNetwork::new();
    let mut e = engine_for(online("crash-row", &net, None), Box::new(SettingsScreen::new()));
    let dir = crash::dir_for(&e.data_dir);
    crash::clear_in(&dir);
    frame(&mut e);
    assert!(!paints_line(&mut e, crate::ui::screens::settings::CRASH_NOTE), "no report, no row");

    crash::write_report_in(&dir, "Twang Thang crash report\ntitle: The game crashed: boom (app.rs:1)\nPANIC on thread 'main'\n").unwrap();
    crash::write_report_in(&dir, &crash::unexpected_close_report(&crash::Session { state: "running".into(), screen: "Game".into(), ..Default::default() }, "device: test\n")).unwrap();
    e.router.apply(Transition::To(Box::new(SettingsScreen::new())));
    frame(&mut e);
    assert!(paints(&mut e, crash::UNEXPECTED_CLOSE), "the newest report's title");
    assert!(paints_line(&mut e, &format!("2 reports kept. {}", crate::ui::screens::settings::CRASH_NOTE)));

    assert!(e.with_screen::<SettingsScreen>(|s, ctx| s.act(SettingsAction::CopyCrash, ctx)));
    let copied = e.online.platform.recorded().unwrap().copied.last().cloned().expect("copied");
    assert!(copied.contains(crash::UNEXPECTED_CLOSE) && copied.contains("boom") && copied.contains("last screen: Game"), "{copied}");

    assert!(e.with_screen::<SettingsScreen>(|s, ctx| s.act(SettingsAction::ClearCrash, ctx)));
    assert!(crash::reports_in(&dir).is_empty(), "Clear deletes the reports");
    assert!(!paints_line(&mut e, crate::ui::screens::settings::CRASH_NOTE), "and the row goes");
    assert!(!paints(&mut e, crash::UNEXPECTED_CLOSE));
}

// ─── Arcade ─────────────────────────────────────────────────────────────────

use crate::ui::screens::arcade::{ArcadeAction, ArcadeScreen};
use crate::ui::screens::arcade_run::{ArcadeRunAction, ArcadeRunScreen, Phase as ArcadePhase};
use twang_core::ArcadeKind;

/// Solo has an Arcade card; the list opens from it, a row starts its game, and Back climbs one step each time.
#[test]
fn the_solo_hub_opens_the_arcade_and_a_row_starts_its_game() {
    use crate::ui::screens::solo::{SoloAction, SoloScreen};
    let mut h = scratch_harness("arcade-nav");
    assert_eq!(kind_of(&SoloScreen::new().act(SoloAction::Arcade, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Arcade));
    for k in ArcadeKind::ALL {
        assert_eq!(kind_of(&ArcadeScreen::new().act(ArcadeAction::Play(k))), Some(ScreenKind::ArcadeRun), "{k:?}");
    }
    assert_eq!(kind_of(&ArcadeScreen::new().act(ArcadeAction::Back)), Some(ScreenKind::Solo));
    assert_eq!(back_to(&mut ArcadeScreen::new(), &mut h), Some(ScreenKind::Solo));
    assert_eq!(back_to(&mut crate::ui::screens::arcade_run::ArcadeRunScreen::new(ArcadeKind::Fog).started(), &mut h), None, "a run opens its pause menu");
    let _ = std::fs::remove_dir_all(&h.data_dir);
}

/// Every game runs headless behind the 3-2-1: a bot scores, then lets go, the next ball is a goal and the
/// run ends on the result card with the new best saved. A later run that scores nothing keeps the best.
#[test]
fn each_arcade_game_ends_on_a_goal_and_records_a_new_best() {
    for kind in ArcadeKind::ALL {
        let mut h = scratch_harness(&format!("arcade-{}", kind.key()));
        let mut s = ArcadeRunScreen::with_seed(kind, 3).autoplay();
        assert_eq!(s.phase, ArcadePhase::Countdown);
        // The 3-2-1 holds the game still.
        for _ in 0..60 {
            assert!(s.update(&mut h.ctx(1.0 / 60.0, 0.0)).is_none());
        }
        assert_eq!((s.phase, s.game().elapsed()), (ArcadePhase::Countdown, 0.0), "{kind:?}");
        let mut frames = 0;
        let goal = if kind == ArcadeKind::Juggler { 0 } else { 3 };
        while s.phase != ArcadePhase::Run || s.game().score() < goal {
            assert!(s.update(&mut h.ctx(1.0 / 60.0, 0.0)).is_none());
            frames += 1;
            assert!(frames < 60 * 150, "{kind:?} never scored 3 (score {})", s.game().score());
            assert!(!s.game().finished(), "{kind:?} ended before it scored 3 (score {})", s.game().score());
        }
        s.release_bot();
        while s.phase != ArcadePhase::Result {
            assert!(s.update(&mut h.ctx(1.0 / 60.0, 0.0)).is_none());
            frames += 1;
            assert!(frames < 60 * 300, "{kind:?} did not end on a goal");
        }
        assert!(s.game().finished(), "{kind:?}");
        let o = s.outcome.expect("a result");
        assert_eq!(o.score, s.game().score());
        assert!(o.score >= goal && o.new_best == (o.score > 0) && o.best == o.score, "{kind:?}: {o:?}");
        assert_eq!(SoloProgress::load_or_default(&h.data_dir).arcade_best(kind), o.score);
        // The card counts up and its buttons work.
        for _ in 0..120 {
            let _ = s.update(&mut h.ctx(1.0 / 60.0, 0.0));
        }
        assert_eq!(kind_of(&s.act(ArcadeRunAction::Again, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::ArcadeRun));
        assert_eq!(kind_of(&s.act(ArcadeRunAction::Arcade, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Arcade));
        assert_eq!(kind_of(&s.back(&mut h.ctx(0.0, 0.0))), Some(ScreenKind::Arcade));
        // A hands-off run cannot lower the best.
        let mut s2 = ArcadeRunScreen::with_seed(kind, 4).started();
        let mut frames = 0;
        while s2.phase != ArcadePhase::Result {
            let _ = s2.update(&mut h.ctx(1.0 / 60.0, 0.0));
            frames += 1;
            assert!(frames < 60 * 300, "{kind:?}: a hands-off run did not end");
        }
        let o2 = s2.outcome.expect("a result");
        assert_eq!((o2.new_best, o2.best), (o2.score > o.score, o.score.max(o2.score)), "{kind:?}: {o2:?} after {o:?}");
        assert_eq!(SoloProgress::load_or_default(&h.data_dir).arcade_best(kind), o.score.max(o2.score));
        let _ = std::fs::remove_dir_all(&h.data_dir);
    }
}

#[test]
fn an_arcade_run_pauses_behind_back_and_the_game_waits() {
    let mut h = scratch_harness("arcade-pause");
    let mut s = ArcadeRunScreen::with_seed(ArcadeKind::Squeeze, 5).started().autoplay();
    for _ in 0..(60 * 5) {
        let _ = s.update(&mut h.ctx(1.0 / 60.0, 0.0));
    }
    let at = s.game().elapsed();
    assert!(at > 4.0);
    assert!(s.back(&mut h.ctx(0.0, 0.0)).is_none() && s.paused());
    for _ in 0..120 {
        let _ = s.update(&mut h.ctx(1.0 / 60.0, 0.0));
    }
    assert_eq!(s.game().elapsed(), at, "the game waits behind the menu");
    assert!(s.back(&mut h.ctx(0.0, 0.0)).is_none() && !s.paused());
    let _ = std::fs::remove_dir_all(&h.data_dir);
}

/// A hosted match with only bots left: the host's End game button shows, the first tap
/// arms it for 3 s, the second ends the match and the results follow.
#[test]
fn the_host_ends_a_match_with_only_bots_left_with_two_taps() {
    use crate::ui::screens::game::EndGameUi;
    let mut h = Harness::new();
    let hud = crate::ui::hud::HUD_H;
    let step = |g: &mut GameScreen, h: &mut Harness, secs: f32| -> Option<Transition> {
        for _ in 0..(secs / 0.05).round() as usize {
            let t = g.update(&mut h.ctx(0.05, hud));
            if matches!(t, Transition::To(_)) {
                return Some(t);
            }
        }
        None
    };
    // The bots play on while we wait, and could (rarely) finish it themselves: try again then.
    for _ in 0..6 {
        let mut g = GameScreen::with_match(OnlineMatch::demo_bots_left("Host").into(), &Options::default());
        assert!(step(&mut g, &mut h, 0.05).is_none());
        if g.end_game_ui() != (EndGameUi::Button { armed: false }) {
            continue;
        }
        assert!(!g.tap_end_game(), "the first tap only arms it");
        assert_eq!(g.end_game_ui(), EndGameUi::Button { armed: true });
        // It stays armed for 3 s, then lapses.
        step(&mut g, &mut h, 1.5);
        if g.end_game_ui() != (EndGameUi::Button { armed: true }) {
            continue;
        }
        step(&mut g, &mut h, 2.0);
        if g.end_game_ui() != (EndGameUi::Button { armed: false }) {
            continue;
        }
        assert!(!g.tap_end_game());
        assert!(g.tap_end_game(), "the second tap ends the game");
        let phase = g.driver().online().and_then(|o| o.authority()).map(|a| a.phase());
        assert_eq!(phase, Some(twang_session::HostPhase::Ending));
        assert_eq!(g.end_game_ui(), EndGameUi::Hidden, "the match is over");
        assert!(!g.tap_end_game());
        let t = step(&mut g, &mut h, 20.0).expect("the results screen follows");
        assert_eq!(kind_of(&t), Some(ScreenKind::Results));
        return;
    }
    panic!("the bots always finished it first");
}

/// Everyone but the host is told, and has no button.
#[test]
fn a_joiner_with_only_bots_left_sees_the_line_and_cannot_end_it() {
    use crate::ui::screens::game::EndGameUi;
    let mut hostile = crate::online::session::testkit::Hostile::bots_left_joiner();
    let m = hostile.m.take().expect("match");
    assert!(m.only_bots_left() && !m.is_host());
    let mut g = GameScreen::with_match(m.into(), &Options::default());
    let mut h = Harness::new();
    g.update(&mut h.ctx(0.05, crate::ui::hud::HUD_H));
    assert_eq!(g.end_game_ui(), EndGameUi::Line);
    assert!(!g.tap_end_game());
    assert_eq!(g.end_game_ui(), EndGameUi::Line);
    // A practice match never shows it.
    let p = GameScreen::new(crate::game::PracticeKind::Duel, twang_core::Difficulty::Easy, &h.profile, &h.opts);
    assert_eq!(p.end_game_ui(), EndGameUi::Hidden);
}

/// A ghost's tap on a player's tab shows that player's field, whichever tab it is (not
/// just the next one); a tap on the strip between tabs still steps to the next; a tab
/// of someone who is out does nothing.
#[test]
fn tapping_a_spectator_tab_shows_that_player() {
    use crate::platform::input::TouchPhase;
    use crate::ui::hud::{HudLayout, HUD_H};
    let mut h = Harness::new();
    let opts = Options { seed: Some(2), pilot: Some(crate::game::pilot::PilotMode::Idle), ..Options::default() };
    let mut g = GameScreen::practice_with(crate::game::PracticeKind::Party, twang_core::Difficulty::Normal, "Me", 0u8, 10, twang_core::Tunables::default(), &opts);
    let mut frames = 0;
    while !g.driver().me().is_ghost() || g.driver().me().ghost_target().is_none() {
        g.update(&mut h.ctx(1.0 / 30.0, HUD_H));
        frames += 1;
        assert!(frames < 30 * 120, "an idle player is eliminated within two minutes");
    }
    let tap = |g: &mut GameScreen, h: &mut Harness, p: twang_core::Vec2| {
        h.thumbs.touch(7, TouchPhase::Started, p);
        h.thumbs.touch(7, TouchPhase::Ended, p);
        g.update(&mut h.ctx(1.0 / 30.0, HUD_H));
    };
    let vp = h.ctx(0.0, HUD_H).viewport;
    let mine = g.driver().my_slot();
    let alive = g.driver().me().opponents_of(mine);
    let seats = g.driver().me().start_info().unwrap().slots.len() - 1;
    let layout = HudLayout::new(&vp, seats);
    assert!(alive.len() >= 2, "at least two other players are still in: {alive:?}");
    // Every living tab selects exactly its own player, from any starting tab.
    for _ in 0..2 {
        for (i, &slot) in alive.iter().enumerate() {
            let c = layout.cards[i].center();
            tap(&mut g, &mut h, c);
            assert_eq!(g.driver().me().ghost_target(), Some(slot), "tab {i}");
        }
        // Going back down the row too: never "the next one".
        for (i, &slot) in alive.iter().enumerate().rev() {
            tap(&mut g, &mut h, layout.cards[i].center());
            assert_eq!(g.driver().me().ghost_target(), Some(slot), "tab {i} (reverse)");
        }
    }
    // The strip beside the tabs steps to the next player, in the tabs' order.
    let before = g.driver().me().ghost_target().unwrap();
    tap(&mut g, &mut h, twang_core::Vec2::new(2.0, vp.hud.min.y + 2.0));
    let at = alive.iter().position(|&s| s == before).unwrap();
    assert_eq!(g.driver().me().ghost_target(), Some(alive[(at + 1) % alive.len()]));
    // A tab of a player who is out does nothing.
    if let Some(i) = (alive.len()..seats).next() {
        let was = g.driver().me().ghost_target();
        tap(&mut g, &mut h, layout.cards[i].center());
        assert_eq!(g.driver().me().ghost_target(), was);
    }
}

#[test]
fn rivals_duels_record_once_and_leave_climb_and_arcade_untouched() {
    use crate::game::rivals::{Records, Rival};
    use crate::ui::screens::rivals::Challenge;
    let mut h = scratch_harness("rivals-duels");
    h.opts.seed = Some(17);
    let mut solo = SoloProgress::default();
    solo.record_climb(1, true, 1, 42_000);
    solo.record_arcade(ArcadeKind::Juggler, 37);
    solo.save(&h.data_dir).unwrap();
    let path = h.data_dir.join("solo.json");
    let before = std::fs::read(&path).unwrap();
    let menu = SoloScreen::new().act(SoloAction::Rivals, &mut h.ctx(0.0, 0.0));
    assert_eq!(kind_of(&menu), Some(ScreenKind::Rivals));
    for who in Rival::ALL {
        let Transition::To(mut game) = Challenge::single(who).play(&mut h.ctx(0.0, 0.0)) else { panic!() };
        assert_eq!(game.kind(), ScreenKind::Game);
        // No touches. Concede three lives through the real local Duel and result path.
        for _ in 0..60 * 180 {
            let tr = game.update(&mut h.ctx(1.0 / 60.0, 0.0));
            if !tr.is_none() {
                assert_eq!(kind_of(&tr), Some(ScreenKind::Rivals));
                break;
            }
        }
        let row = Records::load(&h.data_dir).unwrap().get(who);
        assert_eq!(row.wins + row.losses, 1, "{who:?}");
    }
    let saved = Records::load(&h.data_dir).unwrap();
    let Transition::To(mut game) = Challenge::single(Rival::Sniper).play(&mut h.ctx(0.0, 0.0)) else { panic!() };
    let leave = game.as_any_mut().downcast_mut::<GameScreen>().unwrap().leave_match();
    assert_eq!(kind_of(&leave), Some(ScreenKind::Rivals));
    assert_eq!(Records::load(&h.data_dir).unwrap(), saved);
    assert_eq!(std::fs::read(path).unwrap(), before);
    assert_eq!(SoloProgress::load_or_default(&h.data_dir).arcade_total(), 37);
    let _ = std::fs::remove_dir_all(h.data_dir);
}

#[test]
fn rivals_records_keep_unknown_or_damaged_saves_intact() {
    use crate::game::rivals::{Records, Rival};
    let h = scratch_harness("rivals-records");
    let dir = &h.data_dir;
    Records::record(dir, Rival::Wall, true).unwrap();
    Records::record(dir, Rival::Sniper, false).unwrap();
    let records = Records::load(dir).unwrap();
    assert_eq!(records.get(Rival::Wall).wins, 1);
    assert_eq!(records.get(Rival::Sniper).losses, 1);
    assert_eq!(records.get(Rival::Rusher), Default::default());
    let path = dir.join("rivals.json");
    let mut value = serde_json::to_value(records).unwrap();
    value["future"] = true.into();
    for bytes in [serde_json::to_vec(&value).unwrap(), b"{".to_vec()] {
        std::fs::write(&path, &bytes).unwrap();
        assert!(Records::record(dir, Rival::Wall, true).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
    assert!(!dir.join("solo.json").exists());
    let _ = std::fs::remove_dir_all(dir);
}
