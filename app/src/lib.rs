//! Twang Thang — the app (desktop Linux + Android).
//!
//! Module map:
//! * [`platform`] — screen layout/letterbox, pointer→thumb input, data dir, profile.
//! * [`render`]   — custom wgpu 2D renderer: instanced SDF shapes, HDR, bloom, particles, starfield.
//! * [`audio`]    — procedural sounds + one mixing rodio source; silent fallback.
//! * [`haptics`]  — the `Haptics` trait; desktop no-op, Android stub (JNI to do).
//! * [`game`]     — practice matches (host + bots over loopback), field view, scene + effects.
//! * [`online`]   — My Signet persona, invites, the persona-gated QUIC transports, online matches.
//! * [`ui`]       — egui theme/fonts, widgets, HUD, the screen state machine (`ui::screens`).
//! * [`release`]  — Twang Thang's values for nostr-release-kit (in-app updates and More games over nostr).
//! * [`engine`]   — the shared frame driver: one platform-independent frame (screens + egui + canvas).
//! * [`app`]      — winit window, surface, input routing; [`shot`] — headless screenshots.

pub mod app;
pub mod audio;
pub mod cli;
pub mod engine;
pub mod game;
pub mod games;
pub mod haptics;
pub mod keeps;
pub mod online;
pub mod platform;
pub mod release;
pub mod render;
pub mod shot;
pub mod ui;
pub mod util;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_ble;
#[cfg(test)]
mod tests_keeps;

use cli::Options;
use engine::Engine;
use platform::data_dir::Profile;
use std::path::PathBuf;
use ui::screens::practice_setup::PracticeSetupScreen;
use ui::screens::splash::SplashScreen;
use ui::screens::{Screen, Transition};

/// The first screen for these options.
fn first_screen(opts: &Options, profile: &Profile) -> Box<dyn Screen> {
    if let Some(kind) = opts.practice {
        if let Transition::To(s) = PracticeSetupScreen::new().start_with(profile, opts, kind) {
            return s;
        }
    }
    Box::new(SplashScreen::new())
}

/// The online services for this launch: real relays, or (debug builds,
/// `--fake-signet NAME`) a built-in fake My Signet for that persona.
fn build_online(opts: &Options, data_dir: &std::path::Path, profile: &Profile) -> online::Online {
    let lan_port = opts.lan_port.unwrap_or(decented_net::DEFAULT_LAN_PORT);
    let platform = platform::os::platform(opts.invite.clone());
    #[cfg(debug_assertions)]
    if let Some(name) = &opts.fake_signet {
        log::warn!("fake My Signet: signing in as test persona {name:?}");
        let mut o = online::Online::with_fake_network(data_dir, decented_signet::relay::FakeNetwork::new(), Some(name), platform);
        o.lan_port = lan_port;
        o.ble = platform::ble::platform(opts.fake_ble);
        // Room codes still meet on the real relays, so two instances can find each other.
        o.set_relays(profile.relays.clone());
        return o;
    }
    let mut o = online::Online::new(data_dir, profile.relays.clone(), lan_port, platform);
    o.ble = platform::ble::platform(opts.fake_ble);
    o
}

fn build_engine(opts: Options, data_dir: PathBuf) -> Engine {
    let profile = Profile::load(&data_dir);
    let audio = audio::Audio::new(profile.music_volume, profile.effects_volume);
    let haptics = haptics::platform(profile.haptics);
    let first = first_screen(&opts, &profile);
    let online = build_online(&opts, &data_dir, &profile);
    // The first-launch clipboard check (an invite link copied from the landing
    // page) waits for input focus: `Engine::on_focus_gained`.
    Engine::new(first, audio, haptics, profile, data_dir, opts, online)
}

/// Desktop entry point. Returns the process exit code.
#[cfg(not(target_os = "android"))]
pub fn run_desktop() -> i32 {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info,wgpu_core=warn,wgpu_hal=warn,naga=warn,egui_wgpu=error")).init();
    platform::crash::set_game_thread();
    install_panic_hook();
    let opts = match Options::parse(std::env::args().skip(1)) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if opts.screenshot.is_some() {
        return match shot::run(opts) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("screenshot failed: {e}");
                1
            }
        };
    }
    let data_dir = opts.data_dir.clone().unwrap_or_else(platform::data_dir::default_dir);
    platform::crash::set_data_dir(&data_dir);
    platform::crash::begin_session();
    let quit_after = std::env::var("TWANG_QUIT_AFTER").ok().and_then(|v| v.parse::<f32>().ok());
    let engine = build_engine(opts, data_dir);
    let event_loop = match winit::event_loop::EventLoop::new() {
        Ok(el) => el,
        Err(e) => {
            eprintln!("no display: {e}");
            return 1;
        }
    };
    let mut app = app::App::new(engine);
    app.quit_after = quit_after;
    let ran = app::run(event_loop, app);
    platform::crash::note_ended("event loop ended");
    match ran {
        Ok(app) => {
            if let Some(f) = app.fps.average() {
                eprintln!("average fps: {f:.1}");
            }
            0
        }
        Err(e) => {
            eprintln!("event loop error: {e}");
            1
        }
    }
}

/// Route every panic (message, location, backtrace) through `log::error!`
/// and into a crash report file on this phone ([`platform::crash`], shown in
/// Settings as "Last crash"; never sent anywhere). On Android stderr goes
/// nowhere, and a panic on the game thread is caught by android-activity,
/// which only logs it and finishes the activity: without this the game just
/// closes. Installed once per process; the previous hook still runs
/// afterwards (desktop stderr).
pub fn install_panic_hook() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // The game thread by id: android-activity's is unnamed.
            let game = platform::crash::on_game_thread();
            let expect = platform::crash::effective_expectation(platform::crash::expected_panic(), &panic_message(info));
            if expect == platform::crash::Expected::Silent {
                // Caught on purpose and retried later (a surface Android is
                // tearing down): not a crash, no report.
                log::warn!("panic caught on purpose: {}", panic_summary(info));
                prev(info);
                return;
            }
            let report = platform::crash::redact(&panic_report(info, game, &std::backtrace::Backtrace::force_capture()));
            log::error!("{report}");
            // Only an unexpected panic on the game thread ends the game.
            let fatal = game && expect == platform::crash::Expected::No;
            platform::crash::record_panic(&platform::crash::panic_title_for(expect, fatal, &thread_label(), &panic_summary(info)), &report, fatal);
            prev(info);
        }));
    });
}

fn thread_label() -> String {
    std::thread::current().name().unwrap_or("<unnamed>").to_string()
}

/// One line: the message (redacted before it is cut), cut short, and where.
fn panic_summary(info: &std::panic::PanicHookInfo) -> String {
    let msg = platform::crash::redact(&panic_message(info));
    let mut short: String = msg.lines().next().unwrap_or("").chars().take(90).collect();
    if let Some(l) = info.location() {
        short.push_str(&format!(" ({}:{})", l.file().rsplit('/').next().unwrap_or(""), l.line()));
    }
    short
}

fn panic_message(info: &std::panic::PanicHookInfo) -> String {
    platform::crash::payload_message(info.payload())
}

/// The text the panic hook logs: thread, message, location, backtrace.
pub fn panic_report(info: &std::panic::PanicHookInfo, game_thread: bool, bt: &std::backtrace::Backtrace) -> String {
    let msg = panic_message(info);
    let at = info.location().map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column())).unwrap_or_else(|| "unknown location".into());
    let thread = if game_thread { "the game thread".to_string() } else { format!("thread '{}'", thread_label()) };
    format!("PANIC on {thread} at {at}: {msg}\nbacktrace:\n{bt:#}")
}

/// Android entry point (NativeActivity loads the cdylib and calls this).
///
/// Runs once per process: the game loop ends when its activity is destroyed,
/// and then the process ends, so the next launch gets a fresh one (winit
/// cannot build a second `EventLoop` in a process). See
/// [`platform::lifecycle`].
#[cfg(target_os = "android")]
#[no_mangle]
pub fn android_main(android: android_activity::AndroidApp) {
    // android-activity runs this on an unnamed thread: the panic hook knows
    // the game thread by this id.
    platform::crash::set_game_thread();
    android_logger::init_once(android_logger::Config::default().with_max_level(log::LevelFilter::Info).with_tag("twangthang"));
    install_panic_hook();
    let data_dir = android.internal_data_path().unwrap_or_else(|| PathBuf::from("."));
    platform::crash::set_data_dir(&data_dir);
    if !platform::lifecycle::claim_event_loop() {
        // A new activity while this process's loop still runs (or ran). It
        // can't have a loop, and the old one must not be handed its activity:
        // end the process, the next launch starts clean.
        log::warn!("lifecycle: android_main again in a process that already ran the game; ending the process");
        platform::crash::record(
            "The game closed: Android started a second game screen while it was running",
            "lifecycle: android_main ran again in a process whose game loop was still running (or had ended); the process was ended so the next launch starts clean.",
        );
        platform::crash::note_ended("second android_main");
        std::process::exit(0);
    }
    platform::crash::begin_session();
    // android-activity catches a panic from here, only logs it and finishes
    // the activity, leaving the process alive with its one event loop spent:
    // the game closes with no crash dialog, and the next launch in that
    // process ends at once (above). So catch it here: the hook has written
    // the report; abort so Android records a crash and the next launch is a
    // fresh process.
    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_android(android, data_dir)));
    if run.is_err() {
        // The hook marked it already (unless the marker was busy then); the
        // next launch must not also call this a quiet close.
        platform::crash::note_event("panic", Some("panicked"));
        log::error!("lifecycle: the game thread panicked (report saved); aborting so the next launch starts fresh");
        std::process::abort();
    }
    log::info!("lifecycle: game loop ended; ending the process so the next launch starts fresh");
    std::process::exit(0);
}

/// The game on Android, from the platform glue to the end of the loop.
#[cfg(target_os = "android")]
fn run_android(android: android_activity::AndroidApp, data_dir: PathBuf) {
    use winit::platform::android::EventLoopBuilderExtAndroid;
    platform::android::init(&android);
    let engine = build_engine(Options::default(), data_dir);
    match winit::event_loop::EventLoop::builder().with_android_app(android).build() {
        Ok(event_loop) => match app::run(event_loop, app::App::new(engine)) {
            // Dropped here, before the exit: audio streams stop, the profile
            // was saved in `App::exiting`.
            Ok(app) => drop(app),
            Err(e) => {
                log::error!("event loop error: {e}");
                platform::crash::record("The game closed: its event loop failed", &format!("event loop error: {e}"));
            }
        },
        Err(e) => {
            log::error!("event loop: {e}");
            platform::crash::record("The game closed: its event loop couldn't start", &format!("event loop: {e}"));
        }
    }
    platform::crash::note_ended("game loop ended");
}
