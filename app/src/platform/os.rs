//! OS services the game needs beyond a window: opening links, the clipboard,
//! the share sheet, the link the app was launched with, the Wi-Fi multicast
//! lock and keep-screen-on.
//!
//! Every method is best effort and returns at once. Desktop shells out to the
//! usual tools (`xdg-open`, `wl-copy` / `xclip` / `xsel`); Android makes the
//! JNI calls described on each method (`platform/android.rs`).

use nostr_release_kit::testing::RecordingInstaller;
use nostr_release_kit::ApkInstaller;
use std::collections::VecDeque;

/// What happened when the player pressed "Share invite".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShareOutcome {
    /// The OS share sheet opened (Android).
    Shared,
    /// No share sheet here: the link went to the clipboard instead (desktop).
    Copied,
    Failed(String),
}

/// OS services. One instance, owned by the online services. It is also the app's
/// [`ApkInstaller`] (nostr-release-kit): downloading, verifying and installing an APK.
/// Every installer method has a "cannot" default, so a platform with no installer
/// (desktop) implements only `running_package`; Android delegates to the kit's
/// `AndroidInstaller`.
pub trait Platform: ApkInstaller {
    /// Short name for logs.
    fn name(&self) -> &'static str;

    /// Open `url` with whatever handles it. Used for the My Signet App Link
    /// (`https://mysignet.app/?nostrconnect=…`) and the contacts grant link.
    /// Android: `Intent(ACTION_VIEW, Uri.parse(url))` with
    /// `FLAG_ACTIVITY_NEW_TASK`, started from the NativeActivity.
    fn open_url(&mut self, url: &str) -> Result<(), String>;

    /// Put `text` on the clipboard. Android: `ClipboardManager.setPrimaryClip`.
    fn copy_text(&mut self, text: &str) -> Result<(), String>;

    /// The clipboard's text, if any (first-launch invite-link check).
    /// Android: `ClipboardManager.getPrimaryClip` (needs focus on Android 10+).
    fn read_clipboard(&mut self) -> Option<String>;

    /// Share an invite link. Android: `Intent.ACTION_SEND` (`text/plain`,
    /// `EXTRA_SUBJECT` = `subject`, `EXTRA_TEXT` = `text`) wrapped in
    /// `Intent.createChooser`. Desktop has no share sheet and copies instead.
    fn share_text(&mut self, subject: &str, text: &str) -> ShareOutcome;

    /// The URL this launch (or a later `onNewIntent`) was opened with, once:
    /// a `twangthang://join#CODE` link (or an old `https://decented.org/twang/join#…` App Link) or `twangthang://signin`.
    /// Android: the intent's `getData()`. Desktop: `--invite LINK`.
    fn take_launch_link(&mut self) -> Option<String>;

    /// Hold (true) or release (false) a Wi-Fi multicast lock while the LAN
    /// beacon is browsed or sent. Android: `WifiManager.createMulticastLock`
    /// + `acquire()` / `release()` (needs `CHANGE_WIFI_MULTICAST_STATE`).
    fn set_multicast_lock(&mut self, on: bool);

    /// Keep the screen awake during a match. Android:
    /// `Window.addFlags/clearFlags(FLAG_KEEP_SCREEN_ON)` on the UI thread.
    fn set_keep_screen_on(&mut self, on: bool);

    /// Back on Home: leave the app. Returns true when the platform has sent
    /// the game to the background and the native loop must keep running;
    /// false means "quit the event loop" (the default, and desktop). Android:
    /// `Activity.moveTaskToBack(true)`. Ending `android_main` there and
    /// relaunching in the same process aborts on some phones (SIGABRT in
    /// `InputQueue::detachLooper`).
    fn leave_app(&mut self) -> bool {
        false
    }

    /// The call log, when this is a [`RecordingPlatform`] (tests).
    fn recorded(&self) -> Option<&RecordingPlatform> {
        None
    }
}

/// The platform for this build.
pub fn platform(launch_link: Option<String>) -> Box<dyn Platform> {
    #[cfg(target_os = "android")]
    {
        let _ = launch_link;
        Box::new(AndroidPlatform::default())
    }
    #[cfg(not(target_os = "android"))]
    {
        Box::new(DesktopPlatform { launch_link })
    }
}

// ─── Desktop ────────────────────────────────────────────────────────────────

/// Linux desktop: external tools, never a hard dependency.
#[cfg(not(target_os = "android"))]
pub struct DesktopPlatform {
    launch_link: Option<String>,
}

#[cfg(not(target_os = "android"))]
fn pipe_to(cmd: &str, args: &[&str], text: &str) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new(cmd)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{cmd}: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(text.as_bytes()).map_err(|e| format!("{cmd}: {e}"))?;
    }
    // wl-copy / xclip fork to keep serving the selection; don't wait on them.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

// Desktop cannot install an APK: the kit's defaults, and no package name to check.
#[cfg(not(target_os = "android"))]
impl ApkInstaller for DesktopPlatform {
    fn running_package(&mut self) -> Option<String> {
        None
    }
}

#[cfg(not(target_os = "android"))]
impl Platform for DesktopPlatform {
    fn name(&self) -> &'static str {
        "desktop"
    }

    fn open_url(&mut self, url: &str) -> Result<(), String> {
        let mut child = std::process::Command::new("xdg-open")
            .arg(url)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("couldn't open a browser ({e})"))?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }

    fn copy_text(&mut self, text: &str) -> Result<(), String> {
        let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
        let tries: [(&str, &[&str]); 3] = if wayland {
            [("wl-copy", &[]), ("xclip", &["-selection", "clipboard"]), ("xsel", &["--clipboard", "--input"])]
        } else {
            [("xclip", &["-selection", "clipboard"]), ("xsel", &["--clipboard", "--input"]), ("wl-copy", &[])]
        };
        let mut last = String::from("no clipboard tool");
        for (cmd, args) in tries {
            match pipe_to(cmd, args, text) {
                Ok(()) => return Ok(()),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn read_clipboard(&mut self) -> Option<String> {
        let tries: [(&str, &[&str]); 3] =
            [("wl-paste", &["--no-newline"]), ("xclip", &["-selection", "clipboard", "-o"]), ("xsel", &["--clipboard", "--output"])];
        for (cmd, args) in tries {
            if let Ok(out) = std::process::Command::new(cmd).args(args).stderr(std::process::Stdio::null()).output() {
                if out.status.success() {
                    return String::from_utf8(out.stdout).ok().filter(|s| !s.trim().is_empty());
                }
            }
        }
        None
    }

    fn share_text(&mut self, _subject: &str, text: &str) -> ShareOutcome {
        match self.copy_text(text) {
            Ok(()) => ShareOutcome::Copied,
            Err(e) => ShareOutcome::Failed(e),
        }
    }

    fn take_launch_link(&mut self) -> Option<String> {
        self.launch_link.take()
    }

    fn set_multicast_lock(&mut self, _on: bool) {}

    fn set_keep_screen_on(&mut self, _on: bool) {}
}

// ─── Android ────────────────────────────────────────────────────────────────

/// Android: JNI calls into the framework (`platform/android.rs`).
#[cfg(target_os = "android")]
pub use super::android::AndroidPlatform;

// ─── Tests and screenshots ──────────────────────────────────────────────────

/// Records every call (tests, headless screenshots). Never touches the OS.
#[derive(Debug)]
pub struct RecordingPlatform {
    pub opened: Vec<String>,
    pub copied: Vec<String>,
    pub shared: Vec<String>,
    pub clipboard: Option<String>,
    pub launch: VecDeque<String>,
    pub multicast: bool,
    pub keep_on: bool,
    /// How many times the app was asked to leave (Back on Home).
    pub left: u32,
    /// What `leave_app` answers: true = "sent to the background" (Android),
    /// false = "quit" (desktop).
    pub background_on_leave: bool,
    /// The installer double (nostr-release-kit's): the certificate it answers with (`cert`),
    /// the jobs it was asked to start (`apk_started`), the status it answers (`apk`), the
    /// installed packages, and so on. Its own package is Twang Thang's.
    pub installer: RecordingInstaller,
}

impl Default for RecordingPlatform {
    fn default() -> Self {
        RecordingPlatform {
            opened: Vec::new(),
            copied: Vec::new(),
            shared: Vec::new(),
            clipboard: None,
            launch: VecDeque::new(),
            multicast: false,
            keep_on: false,
            left: 0,
            background_on_leave: false,
            // An install job that names no package is an update of this app.
            installer: RecordingInstaller { own_package: crate::release::OWN_PACKAGE.to_string(), ..RecordingInstaller::default() },
        }
    }
}

impl Platform for RecordingPlatform {
    fn name(&self) -> &'static str {
        "recording"
    }

    fn open_url(&mut self, url: &str) -> Result<(), String> {
        self.opened.push(url.to_string());
        Ok(())
    }

    fn copy_text(&mut self, text: &str) -> Result<(), String> {
        self.copied.push(text.to_string());
        self.clipboard = Some(text.to_string());
        Ok(())
    }

    fn read_clipboard(&mut self) -> Option<String> {
        self.clipboard.clone()
    }

    fn share_text(&mut self, _subject: &str, text: &str) -> ShareOutcome {
        self.shared.push(text.to_string());
        ShareOutcome::Copied
    }

    fn take_launch_link(&mut self) -> Option<String> {
        self.launch.pop_front()
    }

    fn set_multicast_lock(&mut self, on: bool) {
        self.multicast = on;
    }

    fn set_keep_screen_on(&mut self, on: bool) {
        self.keep_on = on;
    }

    fn leave_app(&mut self) -> bool {
        self.left += 1;
        self.background_on_leave
    }

    fn recorded(&self) -> Option<&RecordingPlatform> {
        Some(self)
    }
}

impl ApkInstaller for RecordingPlatform {
    fn can_install_apk(&self) -> bool {
        self.installer.can_install_apk()
    }

    fn running_package(&mut self) -> Option<String> {
        self.installer.running_package()
    }

    fn own_cert_sha256(&mut self) -> Option<String> {
        self.installer.own_cert_sha256()
    }

    fn apk_start(&mut self, job: &nostr_release_kit::ApkJob) -> Result<(), String> {
        self.installer.apk_start(job)
    }

    fn apk_status(&mut self) -> nostr_release_kit::ApkStatus {
        self.installer.apk_status()
    }

    fn apk_cancel(&mut self) {
        self.installer.apk_cancel();
    }

    fn apk_active_package(&mut self) -> Option<String> {
        self.installer.apk_active_package()
    }

    fn apk_open_install_settings(&mut self) {
        self.installer.apk_open_install_settings();
    }

    fn installed_version_code(&mut self, package: &str) -> Option<u32> {
        self.installer.installed_version_code(package)
    }

    fn open_package(&mut self, package: &str) -> bool {
        self.installer.open_package(package)
    }
}
