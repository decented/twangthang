//! Frame pacing: full rate (vsync) in a match, a 30 fps cap everywhere else,
//! and the display refresh-rate hint that goes with each.
//!
//! A menu drawn at 60 fps costs as much GPU as a match and heated phones
//! to thermal SEVERE while they sat on Home. Menus now
//! draw at 30 fps; input or a screen change draws at full rate for a moment
//! so taps, scrolls and transitions still feel immediate.

use std::time::{Duration, Instant};

/// Frame rate asked of the display during a match.
pub const MATCH_FPS: f32 = 60.0;
/// Frame rate cap (and display hint) outside a match.
pub const MENU_FPS: f32 = 30.0;
/// Full rate lasts this long after input or a screen change.
pub const BOOST: Duration = Duration::from_millis(600);
/// The menu frame interval is shortened by this much so a frame started on
/// the timer still catches every second vsync of a 60 Hz panel (the
/// swapchain wait then sets the exact pace) instead of slipping to every third.
const SLACK: Duration = Duration::from_millis(4);

/// Decides when the next frame may start.
#[derive(Debug, Default)]
pub struct Pacer {
    last_frame: Option<Instant>,
    boost_until: Option<Instant>,
}

impl Pacer {
    /// Input arrived or the screen changed: draw at full rate for a moment.
    pub fn boost(&mut self, now: Instant) {
        self.boost_until = Some(now + BOOST);
    }

    /// A frame is starting now.
    pub fn frame_started(&mut self, now: Instant) {
        self.last_frame = Some(now);
    }

    /// When the next frame may start: `None` = now, otherwise wait until
    /// the instant given. `live` = a match (or its countdown) is on screen.
    pub fn next(&self, now: Instant, live: bool) -> Option<Instant> {
        if live || self.boost_until.is_some_and(|t| now < t) {
            return None;
        }
        let interval = Duration::from_secs_f32(1.0 / MENU_FPS).saturating_sub(SLACK);
        let due = self.last_frame? + interval;
        (now < due).then_some(due)
    }

    /// The refresh rate to ask the display for.
    pub fn display_hint(live: bool) -> f32 {
        if live {
            MATCH_FPS
        } else {
            MENU_FPS
        }
    }
}

/// Ask the display to run at `fps` for this window
/// (`ANativeWindow_setFrameRate`, API 30+). A 120 Hz panel left to itself
/// quantises a 60 fps game to 40; a menu at 30 fps lets it drop to 30 Hz.
/// False if the call is unavailable (below API 30) or failed.
#[cfg(target_os = "android")]
pub fn set_display_rate(window: &winit::window::Window, fps: f32) -> bool {
    use std::ffi::{c_char, c_int, c_void};
    use std::sync::OnceLock;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    type SetFrameRate = unsafe extern "C" fn(*mut c_void, f32, i8) -> i32;
    #[link(name = "dl")]
    extern "C" {
        fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }
    const RTLD_NOW: c_int = 2;
    // ANATIVEWINDOW_FRAME_RATE_COMPATIBILITY_DEFAULT: the app renders at this rate.
    const COMPAT_DEFAULT: i8 = 0;

    static SET: OnceLock<Option<SetFrameRate>> = OnceLock::new();
    let set = SET.get_or_init(|| {
        // SAFETY: both strings are NUL-terminated literals; dlsym's result is
        // either null or the address of the NDK function with this signature.
        unsafe {
            let lib = dlopen(c"libandroid.so".as_ptr(), RTLD_NOW);
            if lib.is_null() {
                return None;
            }
            let f = dlsym(lib, c"ANativeWindow_setFrameRate".as_ptr());
            (!f.is_null()).then(|| std::mem::transmute::<*mut c_void, SetFrameRate>(f))
        }
    });
    let Some(set) = set else { return false };
    let Ok(handle) = window.window_handle() else { return false };
    let RawWindowHandle::AndroidNdk(h) = handle.as_raw() else { return false };
    // SAFETY: the window handle is valid while the window lives, which
    // outlasts this call; the function only records a frame-rate vote.
    let rc = unsafe { set(h.a_native_window.as_ptr(), fps, COMPAT_DEFAULT) };
    rc == 0
}

/// Desktop: the compositor decides.
#[cfg(not(target_os = "android"))]
pub fn set_display_rate(_window: &winit::window::Window, _fps: f32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_match_never_waits() {
        let mut p = Pacer::default();
        let t0 = Instant::now();
        p.frame_started(t0);
        assert_eq!(p.next(t0 + Duration::from_millis(1), true), None);
    }

    #[test]
    fn menus_wait_for_the_30_fps_slot() {
        let mut p = Pacer::default();
        let t0 = Instant::now();
        assert_eq!(p.next(t0, false), None, "the first frame draws at once");
        p.frame_started(t0);
        let due = p.next(t0 + Duration::from_millis(5), false).expect("capped");
        let gap = due - t0;
        assert!(gap > Duration::from_millis(25) && gap < Duration::from_millis(34), "{gap:?}");
        assert_eq!(p.next(due, false), None);
    }

    #[test]
    fn input_draws_at_full_rate_then_falls_back() {
        let mut p = Pacer::default();
        let t0 = Instant::now();
        p.frame_started(t0);
        p.boost(t0);
        assert_eq!(p.next(t0 + Duration::from_millis(1), false), None);
        let later = t0 + BOOST + Duration::from_millis(1);
        p.frame_started(later);
        assert!(p.next(later + Duration::from_millis(1), false).is_some());
    }

    #[test]
    fn hint_is_60_in_a_match_and_30_elsewhere() {
        assert_eq!(Pacer::display_hint(true), 60.0);
        assert_eq!(Pacer::display_hint(false), 30.0);
    }
}
