//! The screen state machine.
//!
//! Each screen is a `Box<dyn Screen>`. Every frame the app calls, in order:
//! [`Screen::update`] (logic), [`Screen::draw`] (GPU shapes, under the UI),
//! then [`Screen::ui`] (egui text/buttons, on top). Any of `update`/`ui` may
//! return a [`Transition`]; the first non-`None` one wins and the
//! [`Router`] swaps screens.
//!
//! **System Back** (the Android Back key, Esc on desktop) is [`Screen::back`]:
//! the engine calls it on the current screen, which answers with a
//! [`Transition`]. The default goes up to Home; a screen overrides it when its
//! parent is elsewhere or leaving needs care (Home quits, a match opens its
//! pause menu, a live room asks twice). Overrides call the same `act` the
//! on-screen Back button does, so the two cannot drift apart.
//!
//! **Adding a screen:** create `screens/my_screen.rs` with a struct that
//! implements [`Screen`] (give it a new [`ScreenKind`]), add `pub mod` below,
//! and return `Transition::To(Box::new(MyScreen::new(..)))` from wherever it is
//! entered (usually a Home button: see `home.rs`, `HomeAction`). Keep button
//! handling in an `act(Action) -> Transition` method so tests can drive the
//! flow without egui input.

pub mod academy;
pub mod arcade;
pub mod arcade_run;
pub mod briefing;
pub mod calibrate;
pub mod challenge;
pub mod climb;
pub mod dev_panel;
pub mod endless;
pub mod friend_link;
pub mod friends;
pub mod friends_list;
pub mod game;
pub mod home;
pub mod join;
pub mod keeps;
pub mod lobby;
pub mod migration;
pub mod more_games;
pub mod nearby;
pub mod notice;
pub mod play_online;
pub mod practice_setup;
pub mod results;
pub mod rivals;
pub mod settings;
pub mod signin;
pub mod solo;
pub mod solo_game;
pub mod splash;
pub mod training;

use crate::audio::Audio;
use crate::haptics::Haptics;
use crate::platform::data_dir::Profile;
use crate::platform::{Thumbs, Viewport};
use crate::render::{Canvas, FrameParams};
use crate::ui::backdrop::Backdrop;
use std::path::PathBuf;

/// Which screen is showing (telemetry, tests, routing).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenKind {
    Splash,
    Home,
    PracticeSetup,
    Game,
    Results,
    SignIn,
    Lobby,
    Join,
    Nearby,
    Settings,
    /// More games: the games catalog (get, open or update the other kit games).
    MoreGames,
    /// Settings → Thumb offset: the closed practice area.
    Calibrate,
    DevPanel,
    /// The Academy: chapters of lessons (How to play).
    Academy,
    /// PLAY SOLO: Climb, Endless, Training, Quick match.
    Solo,
    /// PLAY FRIENDS: Host, Join, Nearby, My Keeps, Friends.
    Friends,
    /// The people you've played with (the played-with book).
    FriendsList,
    /// My Keeps: Keeps you have been let into, one tap to rejoin.
    Keeps,
    /// A friend link, opened: send your details?
    FriendLink,
    /// The Climb level map.
    ClimbMap,
    /// The result card of a Climb level or an Endless run.
    SoloResult,
    /// The Training list.
    Training,
    /// Ask My Signet to play online (a persona with no bunker).
    PlayOnline,
    /// One training drill (intro, run, result).
    Drill,
    /// Local computer duels and a three-round league.
    Rivals,
    /// The Arcade list: eight high-score games.
    Arcade,
    /// One Arcade game (3-2-1, run, result).
    ArcadeRun,
    /// Host left / lost connection / other dead ends.
    Notice,
}

/// What the current screen wants next.
pub enum Transition {
    None,
    To(Box<dyn Screen>),
    Quit,
}

impl Transition {
    pub fn is_none(&self) -> bool {
        matches!(self, Transition::None)
    }

    /// Keep `self` unless it is `None`.
    pub fn or(self, other: Transition) -> Transition {
        if self.is_none() {
            other
        } else {
            self
        }
    }
}

/// Everything a screen may touch during a frame.
pub struct Ctx<'a> {
    /// Real frame time, seconds.
    pub dt: f32,
    /// App time, seconds.
    pub time: f64,
    pub viewport: Viewport,
    pub thumbs: &'a mut Thumbs,
    pub audio: &'a Audio,
    pub haptics: &'a mut dyn Haptics,
    pub profile: &'a mut Profile,
    pub data_dir: &'a PathBuf,
    pub backdrop: &'a mut Backdrop,
    /// Options from the command line (screenshots, autoplay, seed).
    pub opts: &'a crate::cli::Options,
    /// Persona, network config, invites, OS hooks.
    pub online: &'a mut crate::online::Online,
}

pub trait Screen {
    fn kind(&self) -> ScreenKind;

    /// For tests and tools that drive a specific screen's `act`.
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any;

    /// Height (points) of the HUD strip under the top inset; 0 = none.
    fn hud_height(&self) -> f32 {
        0.0
    }

    /// Logic for this frame.
    fn update(&mut self, ctx: &mut Ctx) -> Transition;

    /// GPU shapes (drawn over the nebula/starfield, under egui).
    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas);

    /// egui text and buttons.
    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition;

    /// Post-processing look (flash, bloom) for this frame.
    fn frame_params(&self) -> FrameParams {
        FrameParams::default()
    }

    /// In-game counters (screenshot staging waits on these).
    fn stage_stats(&self) -> Option<game::SceneStats> {
        None
    }

    /// System Back. Default: up to Home. Never drop a live connection
    /// silently: a match opens its pause/leave menu, a live room asks twice.
    fn back(&mut self, _ctx: &mut Ctx) -> Transition {
        Transition::To(Box::new(home::HomeScreen::new()))
    }

    /// Hold invite-link prompts while this screen is up (a live match or
    /// room, or the splash): the link stays queued and is offered afterwards.
    fn holds_link_prompts(&self) -> bool {
        false
    }

    /// Local play waits while an invitation is being reviewed. Network rooms keep advancing.
    fn pauses_for_invite(&self) -> bool {
        matches!(self.kind(), ScreenKind::Game | ScreenKind::Drill | ScreenKind::ArcadeRun | ScreenKind::Academy)
    }

    /// An extra line for the invite prompt when it shows over this screen,
    /// for a screen where joining means leaving something live.
    fn link_prompt_note(&self) -> Option<&'static str> {
        None
    }

    /// Let go of anything live (a room, a browse, a lock) because the player
    /// is being taken elsewhere by the engine, not by one of this screen's
    /// own buttons. The screen is dropped right after.
    fn release(&mut self, _ctx: &mut Ctx) {}

    /// The app went to the background or lost input focus (the engine calls
    /// this on `suspended` and `Focused(false)`). A screen that holds a
    /// "ready" claim on other players (the results screen) drops it.
    fn on_background(&mut self, _ctx: &mut Ctx) {}
}

/// Under "Join invite ABCDEF?" when taking the invite ends a live game.
pub const LEAVE_NOTE: &str = "You'll leave this game.";

/// "Press Back again to leave": a first Back arms, a second one within
/// [`BackArm::WINDOW`] seconds confirms. For live rooms, where a stray Back
/// must not drop the connection.
#[derive(Default)]
pub struct BackArm {
    left: f32,
}

impl BackArm {
    pub const WINDOW: f32 = 2.5;

    /// A Back press: true when it confirms an armed one.
    pub fn press(&mut self) -> bool {
        if self.left > 0.0 {
            self.left = 0.0;
            true
        } else {
            self.left = Self::WINDOW;
            false
        }
    }

    pub fn tick(&mut self, dt: f32) {
        self.left = (self.left - dt).max(0.0);
    }

    pub fn armed(&self) -> bool {
        self.left > 0.0
    }
}

/// Holds the current screen and applies transitions.
pub struct Router {
    current: Box<dyn Screen>,
}

impl Router {
    pub fn new(first: Box<dyn Screen>) -> Router {
        Router { current: first }
    }

    pub fn screen(&mut self) -> &mut dyn Screen {
        self.current.as_mut()
    }

    pub fn kind(&self) -> ScreenKind {
        self.current.kind()
    }

    /// The current screen's extra line for the invite prompt.
    pub fn link_prompt_note(&self) -> Option<&'static str> {
        self.current.link_prompt_note()
    }

    /// The current screen keeps invite-link prompts queued.
    pub fn holds_link_prompts(&self) -> bool {
        self.current.holds_link_prompts()
    }

    /// Apply a transition. Returns false when the app should quit.
    pub fn apply(&mut self, t: Transition) -> bool {
        match t {
            Transition::None => true,
            Transition::To(next) => {
                log::info!("screen: {:?} -> {:?}", self.current.kind(), next.kind());
                self.current = next;
                true
            }
            Transition::Quit => false,
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use crate::haptics::NoHaptics;
    use crate::platform::Insets;
    use twang_core::Vec2;

    /// Owns everything a `Ctx` borrows.
    pub struct Harness {
        pub thumbs: Thumbs,
        pub audio: Audio,
        pub haptics: NoHaptics,
        pub profile: Profile,
        pub data_dir: PathBuf,
        pub backdrop: Backdrop,
        pub opts: crate::cli::Options,
        pub online: crate::online::Online,
        pub time: f64,
    }

    /// A fresh scratch data dir per call.
    pub fn temp_dir(tag: &str) -> PathBuf {
        let mut b = [0u8; 6];
        getrandom_fill(&mut b);
        std::env::temp_dir().join(format!("twang-app-{tag}-{}", b.iter().map(|x| format!("{x:02x}")).collect::<String>()))
    }

    fn getrandom_fill(b: &mut [u8]) {
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
            ^ ((std::process::id() as u128) << 64)
            ^ (COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed) as u128 * 0x9E37_79B9);
        let mut r = crate::util::Rng::new(seed as u64 ^ (seed >> 64) as u64);
        for x in b {
            *x = r.next_u64() as u8;
        }
    }

    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

    /// Offline services: a fake relay network, a recording platform, and
    /// (debug) a fake My Signet for `persona`.
    pub fn online(tag: &str, net: &decented_signet::relay::FakeNetwork, persona: Option<&str>) -> crate::online::Online {
        online_at(temp_dir(tag), net, persona)
    }

    /// The same, on a given data dir (to prepare or reopen its files).
    pub fn online_at(dir: PathBuf, net: &decented_signet::relay::FakeNetwork, persona: Option<&str>) -> crate::online::Online {
        let mut o = crate::online::Online::with_fake_network(&dir, net.clone(), persona, Box::new(crate::platform::os::RecordingPlatform::default()));
        o.fake_delay = 0.0;
        o.offline_net = true;
        o.rendezvous = crate::online::Rendezvous::Fake(decented_net::relay::FakeRelayHub::new());
        let mut r = [0u8; 2];
        getrandom_fill(&mut r);
        o.lan_port = 30000 + (u16::from_le_bytes(r) % 20000);
        o
    }

    impl Harness {
        pub fn new() -> Harness {
            Self::with_online(online("h", &decented_signet::relay::FakeNetwork::new(), None))
        }

        pub fn with_online(online: crate::online::Online) -> Harness {
            Harness {
                online,
                thumbs: Thumbs::new(),
                audio: Audio::silent(),
                haptics: NoHaptics::default(),
                profile: Profile::default(),
                data_dir: std::env::temp_dir().join("twang-test-data"),
                backdrop: Backdrop::new(1),
                opts: crate::cli::Options::default(),
                time: 0.0,
            }
        }

        pub fn ctx(&mut self, dt: f32, hud: f32) -> Ctx<'_> {
            self.time += dt as f64;
            Ctx {
                dt,
                time: self.time,
                viewport: Viewport::new(Vec2::new(450.0, 900.0), 1.0, Insets::phone_default(), hud),
                thumbs: &mut self.thumbs,
                audio: &self.audio,
                haptics: &mut self.haptics,
                profile: &mut self.profile,
                data_dir: &self.data_dir,
                backdrop: &mut self.backdrop,
                opts: &self.opts,
                online: &mut self.online,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::Harness;
    use super::*;
    use crate::game::practice::PracticeKind;

    fn run_until(router: &mut Router, h: &mut Harness, kind: ScreenKind, max_frames: usize) -> bool {
        for _ in 0..max_frames {
            if router.kind() == kind {
                return true;
            }
            let hud = router.screen().hud_height();
            let mut ctx = h.ctx(1.0 / 30.0, hud);
            let t = router.screen().update(&mut ctx);
            assert!(router.apply(t));
        }
        router.kind() == kind
    }

    #[test]
    fn splash_home_practice_game_results_home() {
        let mut h = Harness::new();
        let mut router = Router::new(Box::new(splash::SplashScreen::new()));
        assert!(run_until(&mut router, &mut h, ScreenKind::Home, 120), "splash ends on its own");

        let t = home::HomeScreen::new().act(home::HomeAction::Practice, &mut h.ctx(0.0, 0.0));
        assert!(router.apply(t));
        assert_eq!(router.kind(), ScreenKind::PracticeSetup);

        let mut setup = practice_setup::PracticeSetupScreen::new();
        let t = setup.act(practice_setup::SetupAction::Kind(PracticeKind::Duel));
        assert!(t.is_none());
        let t = setup.act(practice_setup::SetupAction::Start);
        assert!(router.apply(t));
        assert_eq!(router.kind(), ScreenKind::Game);

        // Let a bot play for us: the match must end on its own.
        h.opts.autoplay = true;
        h.opts.seed = Some(7);
        let t = practice_setup::PracticeSetupScreen::new().start_with(&h.profile, &h.opts, PracticeKind::Duel);
        assert!(router.apply(t));
        assert!(run_until(&mut router, &mut h, ScreenKind::Results, 30 * 60 * 12), "a duel ends in results");

        // The bots are ready; the rematch (a 3-2-1 on this screen) starts once the player is too.
        for _ in 0..30 * 4 {
            let mut ctx = h.ctx(1.0 / 30.0, 0.0);
            let t = router.screen().update(&mut ctx);
            assert!(router.apply(t));
        }
        assert_eq!(router.kind(), ScreenKind::Results, "the bots alone don't start a rematch");
        let t = router.screen().as_any_mut().downcast_mut::<results::ResultsScreen>().expect("results").act(results::ResultsAction::Ready);
        assert!(t.is_none());
        assert!(run_until(&mut router, &mut h, ScreenKind::Game, 30 * 8), "Ready starts the 3-2-1 and then the rematch");
        // Leave goes home.
        let mk = || crate::game::MatchDriver::from(crate::game::PracticeMatch::new(PracticeKind::Duel, twang_core::Difficulty::Easy, "Me", 0, 3));
        let mut r = results::ResultsScreen::new(mk(), crate::game::Roster::default(), crate::cli::Options::default());
        let t = r.act(results::ResultsAction::Leave);
        assert!(router.apply(t));
        assert_eq!(router.kind(), ScreenKind::Home);
        assert!(!router.apply(Transition::Quit));
    }
}
