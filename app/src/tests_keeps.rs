//! Joining a Keep: by invite link, from My Keeps, and by a pass the Keep hands
//! a player after a join by code. Two engines in one process over real
//! localhost QUIC and Fray's in-memory relay (the way `tests.rs` plays online);
//! the screens' `act` methods for My Keeps; the launch-link prompt; and the
//! "removed by the Keep" notice.

use std::time::Duration;

use crate::engine::Engine;
use crate::keeps::{self, KeepInvite};
use crate::online::invite_link;
use crate::platform::os::RecordingPlatform;
use crate::tests::{engine_with_launch_links, frame, host_from_home, kind_of, lobby_players, paints, run_both, signed_in_engine, SCREEN, T};
use crate::ui::screens::friends::{FriendsAction, FriendsScreen};
use crate::ui::screens::home::HomeScreen;
use crate::ui::screens::join::{JoinAction, JoinScreen, JoinStage};
use crate::ui::screens::keeps::{KeepsAction, KeepsScreen};
use crate::ui::screens::lobby::LobbyScreen;
use crate::ui::screens::notice::{NoticeKind, NoticeScreen};
use crate::ui::screens::signin::{After, SignInScreen};
use crate::ui::screens::test_support::{online, temp_dir, Harness};
use crate::ui::screens::{ScreenKind, Transition};
use decented_net::relay::FakeRelayHub;
use decented_signet::relay::FakeNetwork;
use twang_session::format_invite_link;

const HOST: [u8; 32] = [0xab; 32];
const SECRET: [u8; 32] = [0x01; 32];

fn keep_link() -> String {
    format_invite_link(&HOST, &SECRET)
}

/// A hosting engine ("Alex", in a lobby) and a guest ("Sam", on Home) that
/// share one relay.
fn keep_and_guest(tag: &str) -> (Engine, Engine) {
    let net = FakeNetwork::new();
    let hub = FakeRelayHub::new();
    let mut a = signed_in_engine(&format!("{tag}-keep"), &net, "Alex");
    let mut b = signed_in_engine(&format!("{tag}-guest"), &net, "Sam");
    for e in [&mut a, &mut b] {
        e.online.rendezvous = crate::online::Rendezvous::Fake(hub.clone());
    }
    let _ = host_from_home(&mut a);
    (a, b)
}

/// Let `secret` in as a Keep invite.
fn add_invite(keep: &mut Engine, secret: [u8; 32]) {
    let lobby = keep.router.screen().as_any_mut().downcast_mut::<LobbyScreen>().expect("the Keep is in its lobby");
    let link = lobby.session().and_then(|m| m.link()).expect("a hosted room").clone();
    link.with_lan(|q| q.handle().expect("a listening room").add_invite(secret)).expect("the invite is added");
}

fn keep_key(keep: &Engine) -> [u8; 32] {
    keep.online.runtime_pubkey().to_bytes()
}

fn join_stage(e: &mut Engine) -> Option<JoinStage> {
    e.router.screen().as_any_mut().downcast_mut::<JoinScreen>().map(|j| j.stage.clone())
}

/// The guest joins the Keep by invite and confirms; both end up in the lobby.
fn join_by_invite(a: &mut Engine, b: &mut Engine, invite: KeepInvite) {
    assert!(b.with_screen::<HomeScreen>(|_, ctx| JoinScreen::from_keep(ctx, &invite, false)));
    assert_eq!(b.kind(), ScreenKind::Join);
    run_both(a, b, Duration::from_secs(40), "the confirm screen", |_, b| matches!(join_stage(b), Some(JoinStage::Confirm { .. })));
    assert!(b.with_screen::<JoinScreen>(|s, ctx| s.act(JoinAction::Confirm, ctx)));
    run_both(a, b, T, "the guest in the lobby", |a, b| b.kind() == ScreenKind::Lobby && lobby_players(a) == 2);
}

#[test]
fn an_invite_join_lands_in_the_lobby_and_saves_the_keep_once() {
    let (mut a, mut b) = keep_and_guest("invite-join");
    add_invite(&mut a, SECRET);
    let invite = KeepInvite { host_key: keep_key(&a), secret: SECRET };
    join_by_invite(&mut a, &mut b, invite);
    let dir = b.data_dir.clone();
    let saved = keeps::load(&dir);
    assert_eq!(saved.len(), 1, "joined by invite: saved");
    assert_eq!((saved[0].host_key.as_str(), saved[0].secret.as_str()), (twang_session::invite::hex_encode(&keep_key(&a)).as_str(), "01".repeat(32).as_str()));
    assert_eq!(saved[0].name, "Alex", "the name the Keep's welcome proved");
    // Saved once: the file is not written again while the lobby runs.
    let file = dir.join(keeps::FILE);
    std::fs::remove_file(&file).unwrap();
    for _ in 0..120 {
        frame(&mut a);
        frame(&mut b);
    }
    assert!(!file.exists(), "no second save");
}

/// The guest rejoins the Keep from My Keeps: straight to the lobby, the confirm never shown.
#[test]
fn rejoining_from_my_keeps_skips_the_confirm_that_an_invite_join_shows() {
    let (mut a, mut b) = keep_and_guest("mykeeps-rejoin");
    add_invite(&mut a, SECRET);
    let invite = KeepInvite { host_key: keep_key(&a), secret: SECRET };
    assert!(b.with_screen::<HomeScreen>(|_, ctx| JoinScreen::from_keep(ctx, &invite, true)));
    let mut asked = false;
    run_both(&mut a, &mut b, Duration::from_secs(40), "the guest in the lobby", |a, b| {
        asked |= matches!(join_stage(b), Some(JoinStage::Confirm { .. }));
        b.kind() == ScreenKind::Lobby && lobby_players(a) == 2
    });
    assert!(!asked, "a saved Keep is not asked about again");
    assert_eq!(keeps::load(&b.data_dir).len(), 1, "joined: saved");
}

#[test]
fn a_revoked_invite_says_the_keep_cannot_be_reached_not_that_the_code_was_not_found() {
    let (mut a, mut b) = keep_and_guest("invite-bad");
    add_invite(&mut a, SECRET);
    let wrong = KeepInvite { host_key: keep_key(&a), secret: [0x55; 32] };
    assert!(b.with_screen::<HomeScreen>(|_, ctx| JoinScreen::from_keep(ctx, &wrong, false)));
    run_both(&mut a, &mut b, Duration::from_secs(60), "the failure", |_, b| matches!(join_stage(b), Some(JoinStage::Failed { .. })));
    let Some(JoinStage::Failed { reason }) = join_stage(&mut b) else { unreachable!() };
    assert_eq!(reason, keeps::UNREACHABLE);
    assert!(keeps::load(&b.data_dir).is_empty(), "a Keep that did not let us in is not saved");
    // Back from a failed Keep join goes home, not to a code box.
    assert!(b.with_screen::<JoinScreen>(|s, ctx| s.act(JoinAction::Back, ctx)));
    assert_eq!(b.kind(), ScreenKind::Home);
}

/// Join the Keep's room by its LAN address, as a player who has no invite.
fn join_by_address(a: &mut Engine, b: &mut Engine) {
    let (addr, token) = {
        let lobby = a.router.screen().as_any_mut().downcast_mut::<LobbyScreen>().unwrap();
        let link = lobby.session().and_then(|m| m.link()).unwrap().clone();
        (std::net::SocketAddr::new(std::net::Ipv4Addr::LOCALHOST.into(), link.local_addr().unwrap().port()), link.lan_token().unwrap())
    };
    assert!(b.with_screen::<HomeScreen>(|_, ctx| Transition::To(Box::new(JoinScreen::addr(ctx, addr, &token)))));
    run_both(a, b, T, "the confirm screen", |_, b| matches!(join_stage(b), Some(JoinStage::Confirm { .. })));
    assert!(b.with_screen::<JoinScreen>(|s, ctx| s.act(JoinAction::Confirm, ctx)));
    run_both(a, b, T, "the guest in the lobby", |a, b| b.kind() == ScreenKind::Lobby && lobby_players(a) == 2);
}

/// What the Keep does: hand the guest in the lobby a pass for `host_key`.
fn send_pass(a: &mut Engine, b: &mut Engine, host_key: [u8; 32], secret: [u8; 32]) {
    let slot = b.router.screen().as_any_mut().downcast_mut::<LobbyScreen>().unwrap().session().unwrap().my_slot();
    let sent = a.router.screen().as_any_mut().downcast_mut::<LobbyScreen>().unwrap().session_mut().unwrap().authority_mut().map(|host| {
        let peer = host.peer_of_slot(slot).expect("the guest is a peer");
        host.send_keep_pass(peer, host_key, secret)
    });
    assert_eq!(sent, Some(true));
}

fn frames(a: &mut Engine, b: &mut Engine, n: usize) {
    for _ in 0..n {
        frame(a);
        frame(b);
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_keep_pass_is_saved_once_to_my_keeps_and_joins_nothing() {
    let (mut a, mut b) = keep_and_guest("pass");
    join_by_address(&mut a, &mut b);
    let dir = b.data_dir.clone();
    let file = dir.join(keeps::FILE);
    assert!(keeps::load(&dir).is_empty() && !file.exists(), "a player who joined a room by code has no Keeps");
    let host_key = keep_key(&a);
    // A pass for some other Keep's key is not this host's to give: dropped.
    send_pass(&mut a, &mut b, [0x77; 32], [0x88; 32]);
    frames(&mut a, &mut b, 60);
    assert!(!file.exists(), "a pass for another key saves nothing");
    // The host's own pass is saved.
    send_pass(&mut a, &mut b, host_key, [0xa5; 32]);
    let deadline = std::time::Instant::now() + T;
    while !file.exists() {
        assert!(std::time::Instant::now() < deadline, "the pass was never saved");
        frames(&mut a, &mut b, 1);
    }
    let saved = keeps::load(&dir);
    assert_eq!(saved.len(), 1);
    assert_eq!((saved[0].host_key.as_str(), saved[0].secret.as_str()), (twang_session::invite::hex_encode(&host_key).as_str(), "a5".repeat(32).as_str()));
    assert_eq!(saved[0].name, "Alex");
    assert_eq!(b.kind(), ScreenKind::Lobby, "a pass joins nothing and leaves the player where they are");
    assert_eq!(lobby_players(&mut a), 2);
    // Saved once: no write without a new pass, and a second copy adds no entry.
    std::fs::remove_file(&file).unwrap();
    frames(&mut a, &mut b, 120);
    assert!(!file.exists(), "no save without a new pass");
    send_pass(&mut a, &mut b, host_key, [0xa5; 32]);
    let deadline = std::time::Instant::now() + T;
    while !file.exists() {
        assert!(std::time::Instant::now() < deadline, "the second copy was never handled");
        frames(&mut a, &mut b, 1);
    }
    assert_eq!(keeps::load(&dir).len(), 1, "a second copy of the same pass does not duplicate");
    // A new secret for the same Keep replaces the old one.
    send_pass(&mut a, &mut b, host_key, [0xb6; 32]);
    let deadline = std::time::Instant::now() + T;
    while keeps::load(&dir).first().is_none_or(|k| k.secret != "b6".repeat(32)) {
        assert!(std::time::Instant::now() < deadline, "the new secret was never saved");
        frames(&mut a, &mut b, 1);
    }
    assert_eq!(keeps::load(&dir).len(), 1);
}

/// Any phone on the Wi-Fi can host a nearby game under any name. Its pass, even
/// for its own key, puts nothing in My Keeps, and playing with it leaves no record.
#[test]
fn a_keep_pass_from_an_unverified_nearby_host_is_not_saved() {
    let net = FakeNetwork::new();
    let mut a = crate::tests::engine_for(online("pass-out-host", &net, None), Box::new(HomeScreen::new()));
    a.profile.name = "Cousin".into();
    let mut b = signed_in_engine("pass-out-guest", &net, "Sam");
    assert!(a.with_screen::<HomeScreen>(|_, ctx| LobbyScreen::host_nearby(ctx)));
    let _ = crate::tests::lobby_lan(&mut a);
    join_by_address(&mut a, &mut b);
    let host_key = keep_key(&a);
    send_pass(&mut a, &mut b, host_key, [0xa5; 32]);
    frames(&mut a, &mut b, 150);
    assert_eq!(b.kind(), ScreenKind::Lobby);
    assert!(keeps::load(&b.data_dir).is_empty() && !b.data_dir.join(keeps::FILE).exists());
    assert!(b.online.played_with().unwrap().list().is_empty());
}

#[test]
fn a_player_the_keep_removes_is_told_so_with_the_keeps_reason() {
    let (mut a, mut b) = keep_and_guest("removed");
    join_by_address(&mut a, &mut b);
    let slot = b.router.screen().as_any_mut().downcast_mut::<LobbyScreen>().unwrap().session().unwrap().my_slot();
    let removed = a.router.screen().as_any_mut().downcast_mut::<LobbyScreen>().unwrap().session_mut().unwrap().authority_mut().map(|host| {
        let peer = host.peer_of_slot(slot).expect("the guest is a peer");
        host.remove_peer(peer, "Your invite was taken away.")
    });
    assert_eq!(removed, Some(true));
    run_both(&mut a, &mut b, T, "the notice", |_, b| b.kind() == ScreenKind::Notice);
    let n = b.router.screen().as_any_mut().downcast_mut::<NoticeScreen>().unwrap();
    assert_eq!(n.kind, NoticeKind::Removed);
    assert_eq!(n.title(), "REMOVED");
    assert_eq!(n.body(), "You were removed from this Keep.\nYour invite was taken away.");
    assert!(paints(&mut b, "Your invite was taken away."), "the screen shows the Keep's reason");
}

#[test]
fn the_removed_notice_cleans_and_cuts_the_keeps_words() {
    assert_eq!(NoticeScreen::removed("").body(), "You were removed from this Keep.");
    assert_eq!(NoticeScreen::removed("  \n\u{7} ").body(), "You were removed from this Keep.");
    let long = NoticeScreen::removed(&"x".repeat(500));
    assert_eq!(long.body().chars().count(), "You were removed from this Keep.\n".chars().count() + twang_session::proto::MAX_REMOVED_REASON_CHARS);
    assert_eq!(long.kind, NoticeKind::Removed);
    // The existing path for a bare kick is unchanged.
    assert_eq!(NoticeScreen::lost_connection("Kicked").body(), "The host removed you from the game.");
}

// ─── Launch links ───────────────────────────────────────────────────────────

#[test]
fn a_keep_link_is_offered_and_opens_the_join_screen() {
    let mut e = engine_with_launch_links("keep-link", Some("Ivo"), &[&keep_link()], Box::new(HomeScreen::new()));
    frame(&mut e);
    assert_eq!(e.online.pending_keep, Some(KeepInvite { host_key: HOST, secret: SECRET }));
    assert!(e.online.pending_link.is_none());
    assert!(e.link_prompt_showing());
    assert!(paints(&mut e, "Join Keep ABABAB?"));
    // The secret is never painted.
    assert!(!paints(&mut e, &"01".repeat(8)));
    let t = e.answer_link_prompt(true, SCREEN, 1.0);
    assert_eq!(kind_of(&t), Some(ScreenKind::Join));
    assert!(e.online.pending_keep.is_none());
}

#[test]
fn not_now_drops_a_keep_link_and_back_answers_not_now() {
    let mut e = engine_with_launch_links("keep-link-no", Some("Ivo"), &[&keep_link()], Box::new(HomeScreen::new()));
    frame(&mut e);
    assert!(e.answer_link_prompt(false, SCREEN, 1.0).is_none());
    assert!(e.online.pending_keep.is_none() && !e.link_prompt_showing());
    e.online.pending_keep = Some(KeepInvite { host_key: HOST, secret: SECRET });
    assert!(e.link_prompt_showing());
    e.request_back();
    frame(&mut e);
    assert!(e.online.pending_keep.is_none());
    assert_eq!(e.kind(), ScreenKind::Home);
}

#[test]
fn a_keep_link_signed_out_goes_through_sign_in_and_remembers_the_keep() {
    let mut e = engine_with_launch_links("keep-link-out", None, &[&keep_link()], Box::new(HomeScreen::new()));
    frame(&mut e);
    let Transition::To(mut s) = e.answer_link_prompt(true, SCREEN, 1.0) else { panic!("sign-in expected") };
    let si = s.as_any_mut().downcast_mut::<SignInScreen>().expect("the sign-in screen");
    assert_eq!(si.then, After::Keep(KeepInvite { host_key: HOST, secret: SECRET }));
}

#[test]
fn a_bad_keep_link_is_a_toast_and_the_newest_link_wins() {
    let e = &mut engine_with_launch_links("keep-link-bad", Some("Ivo"), &["twangthang://keep/abc/def"], Box::new(HomeScreen::new()));
    frame(e);
    assert!(e.online.pending_keep.is_none() && !e.link_prompt_showing());
    assert_eq!(e.toast.as_ref().map(|(m, _)| m.as_str()), Some("That invite link isn't valid."));
    // A room link waiting, then a Keep link: the Keep link replaces it, and the other way round.
    e.toast = None;
    e.online.pending_link = invite_link::parse("twangthang://join#ABCDEF");
    let mut p = RecordingPlatform::default();
    p.launch.push_back(keep_link());
    e.online.platform = Box::new(p);
    frame(e);
    assert!(e.online.pending_link.is_none());
    assert!(e.online.pending_keep.is_some());
    let mut p = RecordingPlatform::default();
    p.launch.push_back("twangthang://join#ABCDEF".into());
    e.online.platform = Box::new(p);
    frame(e);
    assert!(e.online.pending_keep.is_none());
    assert_eq!(e.online.pending_link.as_ref().map(|l| l.code.as_str()), Some("ABCDEF"));
}

// ─── My Keeps ───────────────────────────────────────────────────────────────

fn keeps_harness(tag: &str, signed_in: bool) -> Harness {
    let net = FakeNetwork::new();
    let mut h = Harness::with_online(online(tag, &net, signed_in.then_some("Kay")));
    if signed_in {
        assert!(h.online.sign_in_blocking(T), "fake sign-in");
    }
    h.profile.onboarded = true;
    h.data_dir = temp_dir(tag);
    h
}

#[test]
fn the_friends_hub_opens_my_keeps_even_signed_out() {
    let mut h = keeps_harness("hub", false);
    let t = FriendsScreen::new().act(FriendsAction::Keeps, &mut h.ctx(0.0, 0.0));
    assert_eq!(kind_of(&t), Some(ScreenKind::Keeps));
}

#[test]
fn forgetting_a_keep_needs_a_second_tap_and_is_saved() {
    let mut h = keeps_harness("forget", true);
    let (one, two) = ([1u8; 32], [3u8; 32]);
    keeps::record_join(&h.data_dir, &one, &[2; 32], Some("Cousin's Keep"), 100).unwrap();
    keeps::record_join(&h.data_dir, &two, &[4; 32], None, 200).unwrap();
    let mut s = KeepsScreen::new();
    assert!(s.act(KeepsAction::CancelForget, &mut h.ctx(0.0, 0.0)).is_none(), "loads the list");
    assert_eq!(s.keeps().iter().map(|k| k.name.as_str()).collect::<Vec<_>>(), ["Keep 030303", "Cousin's Keep"], "newest play first");
    let key = "01".repeat(32);
    // First tap asks; nothing is removed.
    assert!(s.act(KeepsAction::AskForget(key.clone()), &mut h.ctx(0.0, 0.0)).is_none());
    assert_eq!(s.confirming(), Some(key.as_str()));
    assert_eq!(keeps::load(&h.data_dir).len(), 2);
    // Cancel keeps it.
    s.act(KeepsAction::CancelForget, &mut h.ctx(0.0, 0.0));
    assert_eq!(s.confirming(), None);
    assert_eq!(keeps::load(&h.data_dir).len(), 2);
    // Ask again, confirm: gone from the screen and from the file.
    s.act(KeepsAction::AskForget(key.clone()), &mut h.ctx(0.0, 0.0));
    s.act(KeepsAction::Forget(key.clone()), &mut h.ctx(0.0, 0.0));
    assert_eq!(s.confirming(), None);
    assert_eq!(s.toast_text(), Some("Forgot Cousin's Keep."));
    assert_eq!(s.keeps().len(), 1);
    let left = keeps::load(&h.data_dir);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].host_key, "03".repeat(32));
    // Back goes up to the Friends hub.
    assert_eq!(kind_of(&s.act(KeepsAction::Back, &mut h.ctx(0.0, 0.0))), Some(ScreenKind::Friends));
}

#[test]
fn join_in_my_keeps_dials_the_saved_pass_and_asks_for_sign_in_when_signed_out() {
    let mut h = keeps_harness("join", true);
    keeps::record_join(&h.data_dir, &HOST, &SECRET, Some("Cousin"), 100).unwrap();
    let mut s = KeepsScreen::new();
    let t = s.act(KeepsAction::Join("ab".repeat(32)), &mut h.ctx(0.0, 0.0));
    assert_eq!(kind_of(&t), Some(ScreenKind::Join));
    // An entry that is not in the list joins nothing.
    let t = s.act(KeepsAction::Join("cd".repeat(32)), &mut h.ctx(0.0, 0.0));
    assert!(t.is_none());
    assert_eq!(s.toast_text(), Some(keeps::NOT_AN_INVITE));
    // Signed out: sign in first, then on to that Keep.
    let mut out = keeps_harness("join-out", false);
    keeps::record_join(&out.data_dir, &HOST, &SECRET, Some("Cousin"), 100).unwrap();
    let mut s = KeepsScreen::new();
    let Transition::To(mut next) = s.act(KeepsAction::Join("ab".repeat(32)), &mut out.ctx(0.0, 0.0)) else { panic!("sign-in expected") };
    let si = next.as_any_mut().downcast_mut::<SignInScreen>().expect("the sign-in screen");
    assert_eq!(si.then, After::Keep(KeepInvite { host_key: HOST, secret: SECRET }));
}

#[test]
fn paste_invite_reads_the_clipboard() {
    let mut h = keeps_harness("paste", true);
    let mut s = KeepsScreen::new();
    for (clip, say) in [
        (None, keeps::NO_INVITE_ON_CLIPBOARD),
        (Some("KWTQPM".to_string()), keeps::NO_INVITE_ON_CLIPBOARD),
        (Some("twangthang://keep/nope".to_string()), keeps::NOT_AN_INVITE),
    ] {
        h.online.platform = Box::new(RecordingPlatform { clipboard: clip, ..Default::default() });
        assert!(s.act(KeepsAction::Paste, &mut h.ctx(0.0, 0.0)).is_none());
        assert_eq!(s.toast_text(), Some(say));
    }
    h.online.platform = Box::new(RecordingPlatform { clipboard: Some(format!("Join my Keep: {}", keep_link())), ..Default::default() });
    let t = s.act(KeepsAction::Paste, &mut h.ctx(0.0, 0.0));
    assert_eq!(kind_of(&t), Some(ScreenKind::Join));
}

#[test]
fn my_keeps_draws_its_rows_and_the_empty_page() {
    let net = FakeNetwork::new();
    let mut o = online("keeps-draw", &net, Some("Kay"));
    assert!(o.sign_in_blocking(T));
    let dir = o.net_config().data_dir.clone();
    let mut e = crate::tests::engine_for(o, Box::new(KeepsScreen::new()));
    assert!(paints(&mut e, "No Keeps yet."), "the empty page says how to get one");
    keeps::record_join(&dir, &HOST, &SECRET, Some("Cousin's Keep"), keeps::unix_now() - 3 * 3600).unwrap();
    e.router.apply(Transition::To(Box::new(KeepsScreen::new())));
    frame(&mut e);
    assert!(paints(&mut e, "Cousin's Keep"));
    assert!(paints(&mut e, "ABABAB \u{b7} last played 3 h ago"));
    assert!(!paints(&mut e, &"01".repeat(8)), "the secret is never drawn");
}

// ─── The join screen ────────────────────────────────────────────────────────

#[test]
fn back_from_a_keep_join_started_in_my_keeps_returns_there() {
    let mut h = keeps_harness("join-back", true);
    let invite = KeepInvite { host_key: HOST, secret: SECRET };
    for (from_list, want) in [(true, ScreenKind::Keeps), (false, ScreenKind::Home)] {
        let Transition::To(mut s) = JoinScreen::from_keep(&mut h.ctx(0.0, 0.0), &invite, from_list) else { panic!("join screen expected") };
        let join = s.as_any_mut().downcast_mut::<JoinScreen>().expect("the join screen");
        assert!(matches!(join.stage, JoinStage::Connecting { .. }), "the join starts at once");
        assert_eq!(kind_of(&join.act(JoinAction::Back, &mut h.ctx(0.0, 0.0))), Some(want));
    }
}

#[test]
fn paste_on_the_code_screen_takes_a_keep_link_too() {
    let mut h = keeps_harness("join-paste", true);
    let mut join = JoinScreen::new();
    h.online.platform = Box::new(RecordingPlatform { clipboard: Some("twangthang://keep/short".into()), ..Default::default() });
    join.act(JoinAction::Paste, &mut h.ctx(0.0, 0.0));
    assert_eq!(join.hint(), Some(keeps::NOT_AN_INVITE));
    assert_eq!(join.stage, JoinStage::Entry);
    h.online.platform = Box::new(RecordingPlatform { clipboard: Some(keep_link()), ..Default::default() });
    join.act(JoinAction::Paste, &mut h.ctx(0.0, 0.0));
    assert!(matches!(join.stage, JoinStage::Connecting { .. }), "a Keep link pasted joins that Keep");
}
