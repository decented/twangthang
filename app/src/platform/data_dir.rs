//! Where the app keeps its files (identity, profile, settings).
//!
//! Desktop: `--data-dir`, else `$XDG_DATA_HOME/twangthang`, else
//! `$HOME/.local/share/twangthang`. Android: the activity's internal data path
//! (set by `android_main`).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use twang_session::Style;

/// What a profile file without a `style` deserialises to: black, which no clamped
/// style can be, so [`Profile::load`] knows to migrate from `color`.
fn unset_style() -> Style {
    Style::default()
}

/// The default desktop data directory.
pub fn default_dir() -> PathBuf {
    if let Some(x) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(x).join("twangthang");
    }
    if let Some(h) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(h).join(".local/share/twangthang");
    }
    PathBuf::from(".twangthang")
}

/// The player's name, colour and preferences. Stored as `profile.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    /// Display name, 12 characters max.
    pub name: String,
    /// Index into the eight player colours: the palette colour nearest `style`
    /// (kept in step with it so an older build reads something sensible, and read
    /// by older profile files that have no `style`).
    pub color: u8,
    /// How you look: one colour or two. Absent in an old file
    /// (`Style::default()`, black): [`Profile::load`] then takes it from `color`.
    #[serde(default = "unset_style")]
    pub style: Style,
    /// Custom colour combos kept from the picker, newest first (at most
    /// [`MAX_SAVED_STYLES`]; never a preset, never a duplicate).
    pub saved_styles: Vec<Style>,
    pub music_volume: f32,
    pub effects_volume: f32,
    pub haptics: bool,
    /// False until the first-launch sign-in / colour picker has been seen.
    pub onboarded: bool,
    /// Nostr relays for room codes, sign-in and invites (Settings).
    pub relays: Vec<String>,
    /// Host: let phones nearby join over Bluetooth. Off until the host turns
    /// it on in the lobby; the last choice is remembered on this device.
    pub bluetooth_host: bool,
    /// Your handicap in tenths (5..=15, 10 = 1.0): your default for
    /// every lobby and for your own field in practice, solo and quick match.
    pub handicap: u8,
    /// Thumb offset (Settings): how far each band end sits in from its
    /// thumb, in field units (0.0..=0.25; 0.15 = 15% of the screen width).
    pub grip_inset: f32,
    /// Thumb offset: how far each band end sits above that point (0.0..=0.15).
    pub grip_lift: f32,
    /// Test setting (developer panel): show "Protect this room" in the host's
    /// lobby. Off for everyone else; the current flow is to be replaced by
    /// automatic protection.
    pub show_protect: bool,
    /// Set by [`Profile::load`] when the file on disk could not be read or parsed and could
    /// not be set aside either: [`Profile::save`] then refuses, so the real file is not
    /// written over. Never saved.
    #[serde(skip)]
    pub(crate) save_blocked: bool,
}

/// The most colour combos the player can keep from the picker.
pub const MAX_SAVED_STYLES: usize = 8;

/// The most relays the player can have (a sanity cap, not a design limit).
pub const MAX_RELAYS: usize = 32;

/// The default relay list.
pub fn default_relays() -> Vec<String> {
    decented_net::DEFAULT_RELAYS.iter().map(|s| s.to_string()).collect()
}

impl Default for Profile {
    fn default() -> Self {
        Profile { name: "Player".into(), color: 0, style: Style::palette(0), saved_styles: Vec::new(), music_volume: 0.6, effects_volume: 0.9, haptics: true, onboarded: false, relays: default_relays(), bluetooth_host: false, handicap: twang_core::HANDICAP_DEFAULT, grip_inset: twang_core::Grip::default().inset, grip_lift: twang_core::Grip::default().lift, show_protect: false, save_blocked: false }
    }
}

/// A loaded volume: 0.0 to 1.0, the range the settings slider allows (a hand-edited or damaged
/// file may hold anything), or `default` if it is not a number.
fn clean_volume(v: f32, default: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        default
    }
}

/// A loaded relay list, cleaned: only `wss://` entries (a hand-edited file may hold
/// anything; plain `ws://` would send room codes and update queries in the clear), no
/// repeats (by normalised address), at most [`MAX_RELAYS`], and the defaults when
/// nothing is left.
pub fn clean_relays(mut list: Vec<String>) -> Vec<String> {
    list.retain(|r| r.starts_with("wss://"));
    let mut seen = Vec::new();
    list.retain(|r| {
        let k = decented_signet::normalize_relay_url(r);
        !seen.contains(&k) && {
            seen.push(k);
            true
        }
    });
    list.truncate(MAX_RELAYS);
    if list.is_empty() {
        list = default_relays();
    }
    list
}

/// Move an unparseable `path` to `<path>.bad`, or `.bad.1`, `.bad.2`, ... if that is
/// taken, so an earlier one is never replaced. The new name, or `None` if it could not
/// be moved (the file is then left where it is).
pub(crate) fn set_aside(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_string_lossy().into_owned();
    for n in 0..1000u32 {
        let suffix = if n == 0 { ".bad".to_string() } else { format!(".bad.{n}") };
        let to = path.with_file_name(format!("{name}{suffix}"));
        if to.symlink_metadata().is_ok() {
            continue;
        }
        return std::fs::rename(path, &to).ok().map(|_| to);
    }
    None
}

/// What the player typed in "Add a relay", as a relay address: `wss://host[:port][/path]`
/// or a bare host (`wss://` is added). Normalised (lower-case host, no default port, no
/// trailing slash). Plain `ws://` and anything else is refused.
pub fn parse_relay_input(input: &str) -> Result<String, String> {
    const BAD: &str = "That doesn't look like a relay address. Try wss://relay.example.com";
    let t = input.trim();
    if t.is_empty() || t.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(BAD.into());
    }
    let full = match t.split_once("://") {
        Some((scheme, _)) if scheme.eq_ignore_ascii_case("wss") => t.to_string(),
        Some(_) => return Err("Relays must use wss:// (encrypted).".into()),
        None => format!("wss://{t}"),
    };
    let rest = &full[full.find("://").map_or(0, |i| i + 3)..];
    if rest.contains(['?', '#', '\\']) {
        return Err(BAD.into());
    }
    let (authority, _path) = rest.split_once('/').map_or((rest, ""), |(a, p)| (a, p));
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if let Some(p) = port {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) || !p.parse::<u32>().is_ok_and(|n| (1..=65535).contains(&n)) {
            return Err(BAD.into());
        }
    }
    let label_ok = |l: &str| !l.is_empty() && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    let host_ok = host.split('.').all(label_ok) && (host.contains('.') || host.eq_ignore_ascii_case("localhost"));
    if !host_ok {
        return Err(BAD.into());
    }
    Ok(decented_signet::normalize_relay_url(&full))
}

/// Move relay `i` one place up (`up`) or down the list: the list is the
/// priority order, the top is tried first. Returns whether anything moved
/// (not at the end it was asked to move past, and `i` is in the list).
pub fn move_relay(list: &mut [String], i: usize, up: bool) -> bool {
    let j = if up { i.checked_sub(1) } else { i.checked_add(1) };
    match j {
        Some(j) if i < list.len() && j < list.len() => {
            list.swap(i, j);
            true
        }
        _ => false,
    }
}

/// Add what the player typed to `list`: parsed, not already there (same relay by
/// normalised address), and under [`MAX_RELAYS`]. Returns the relay as stored.
pub fn add_relay(list: &mut Vec<String>, input: &str) -> Result<String, String> {
    let url = parse_relay_input(input)?;
    if list.iter().any(|r| decented_signet::normalize_relay_url(r) == url) {
        return Err("That relay is already in the list.".into());
    }
    if list.len() >= MAX_RELAYS {
        return Err(format!("{MAX_RELAYS} relays is the most. Remove one first."));
    }
    list.push(url.clone());
    Ok(url)
}

impl Profile {
    const FILE: &'static str = "profile.json";

    /// My thumb offset, clamped into range (the field's [`twang_core::Grip`]).
    pub fn grip(&self) -> twang_core::Grip {
        twang_core::Grip::new(self.grip_inset, self.grip_lift)
    }

    /// Set how you look (clamped inside the brightness floor); `color` follows.
    pub fn set_style(&mut self, style: Style) {
        self.style = style.clamped();
        self.color = self.style.nearest_palette();
    }

    /// An old file has no `style`: take it from the palette index. Otherwise clamp it
    /// (a hand-edited file cannot make you invisible) and keep `color` in step.
    fn normalise_style(&mut self) {
        if self.style == Style::default() {
            self.style = Style::palette(self.color);
        } else {
            self.set_style(self.style);
        }
    }

    /// Keep a custom combo from the picker: clamped, newest first. A preset or one
    /// already kept is left alone (positions stay stable); the oldest drops off the end.
    pub fn remember_style(&mut self, s: Style) {
        let s = s.clamped();
        if (0..8u8).any(|i| Style::palette(i) == s) || self.saved_styles.contains(&s) {
            return;
        }
        self.saved_styles.insert(0, s);
        self.saved_styles.truncate(MAX_SAVED_STYLES);
    }

    /// Drop a kept combo.
    pub fn forget_style(&mut self, s: Style) {
        self.saved_styles.retain(|x| *x != s);
    }

    /// Edit a saved combo in place. Presets and duplicates need no second saved copy.
    pub fn replace_saved_style(&mut self, original: Style, replacement: Style) -> bool {
        let Some(index) = self.saved_styles.iter().position(|s| *s == original) else { return false };
        let replacement = replacement.clamped();
        if (0..8u8).any(|i| Style::palette(i) == replacement)
            || self.saved_styles.iter().enumerate().any(|(i, s)| i != index && *s == replacement)
        {
            self.saved_styles.remove(index);
        } else {
            self.saved_styles[index] = replacement;
        }
        true
    }

    /// A hand-edited file: clamp each kept combo, drop presets and duplicates, cap the list.
    fn normalise_saved_styles(&mut self) {
        let mut kept: Vec<Style> = Vec::new();
        for s in self.saved_styles.drain(..) {
            let s = s.clamped();
            if !(0..8u8).any(|i| Style::palette(i) == s) && !kept.contains(&s) {
                kept.push(s);
            }
        }
        kept.truncate(MAX_SAVED_STYLES);
        self.saved_styles = kept;
    }

    /// Keep `grip` as my thumb offset (clamped).
    pub fn set_grip(&mut self, grip: twang_core::Grip) {
        let g = grip.clamped();
        self.grip_inset = g.inset;
        self.grip_lift = g.lift;
    }

    /// Load from `dir`, or the default if absent. A file that reads but cannot be parsed is
    /// moved aside to `profile.json.bad` (then `.bad.1`, `.bad.2`, ...: never over an earlier
    /// one) so the next save cannot destroy it, and the defaults are used; if it cannot be
    /// moved either, the defaults refuse to save. A file that exists but cannot be READ (an
    /// I/O error other than not-found) is not moved at all: it stays exactly where it is, and
    /// the defaults refuse to save for this run.
    pub fn load(dir: &Path) -> Profile {
        Self::load_with(dir, set_aside)
    }

    /// [`Profile::load`], with the step that sets a bad file aside passed in (so a test can
    /// make it fail).
    fn load_with(dir: &Path, set_aside: impl Fn(&Path) -> Option<PathBuf>) -> Profile {
        let path = dir.join(Self::FILE);
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Profile::default(),
            Err(e) => {
                // Not set aside: a file that cannot be read is left exactly where it is.
                log::warn!("profile: {} could not be read ({e}); using defaults, settings will not be saved this run", Self::FILE);
                return Profile { save_blocked: true, ..Profile::default() };
            }
        };
        match serde_json::from_slice::<Profile>(&bytes) {
            Ok(mut p) => {
                p.name = twang_session::proto::clean_name(&p.name);
                p.color %= 8;
                p.normalise_style();
                p.normalise_saved_styles();
                p.handicap = twang_core::clamp_handicap(p.handicap);
                p.set_grip(p.grip());
                p.relays = clean_relays(p.relays);
                let defaults = Profile::default();
                p.music_volume = clean_volume(p.music_volume, defaults.music_volume);
                p.effects_volume = clean_volume(p.effects_volume, defaults.effects_volume);
                p
            }
            Err(e) => {
                // Where it failed, never what it said: the file holds the player's own settings.
                log::warn!("profile: {} is unreadable ({:?} at line {}, column {}); using defaults", Self::FILE, e.classify(), e.line(), e.column());
                Self::defaults_after_failure(&path, set_aside)
            }
        }
    }

    /// The defaults for a `path` that exists but could not be used: the file is set aside, or,
    /// if that fails, left where it is and the defaults are barred from saving.
    fn defaults_after_failure(path: &Path, set_aside: impl Fn(&Path) -> Option<PathBuf>) -> Profile {
        match set_aside(path) {
            Some(kept) => {
                log::warn!("profile: file kept as {}", kept.file_name().map_or("?".into(), |k| k.to_string_lossy()));
                Profile::default()
            }
            None => {
                log::warn!("profile: file could not be moved aside; settings will not be saved this run");
                Profile { save_blocked: true, ..Profile::default() }
            }
        }
    }

    /// Best-effort save (a failure is logged, never fatal). Written to a temporary file
    /// beside it, flushed to disk and renamed over the old one, so a process ending or a
    /// power cut mid-write leaves the old profile or the new one, never a torn or empty file
    /// (which would load as defaults: the relay list and settings gone).
    pub fn save(&self, dir: &Path) {
        if self.save_blocked {
            log::warn!("could not save profile: {} could not be read, so it is left as it is", Self::FILE);
            return;
        }
        let r = serde_json::to_vec_pretty(self).map_err(std::io::Error::other).and_then(|b| crate::game::solo::atomic_write(&dir.join(Self::FILE), &b));
        if let Err(e) = r {
            log::warn!("could not save profile: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_round_trips_and_survives_garbage() {
        let dir = std::env::temp_dir().join(format!("twang-profile-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(Profile::load(&dir), Profile::default());
        let mut p = Profile { name: "Zed".into(), ..Profile::default() };
        p.set_style(Style::palette(3));
        p.save(&dir);
        assert_eq!(Profile::load(&dir), p);
        // Saved by rename: an update replaces it, no temporary file is left.
        let q = Profile { name: "Ada".into(), ..p.clone() };
        q.save(&dir);
        assert_eq!(Profile::load(&dir), q);
        assert!(!dir.join(format!("{}.tmp", Profile::FILE)).exists());
        std::fs::write(dir.join("profile.json"), b"{not json").unwrap();
        assert_eq!(Profile::load(&dir), Profile::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_loaded_relay_list_keeps_only_wss() {
        let list = vec!["ws://plain.example.com".to_string(), "wss://relay.example.com".to_string(), "https://x.example.com".to_string()];
        assert_eq!(clean_relays(list), vec!["wss://relay.example.com".to_string()]);
        assert_eq!(clean_relays(vec!["ws://plain.example.com".to_string()]), default_relays(), "nothing left: the defaults");
        // Through a real load, too.
        let dir = std::env::temp_dir().join(format!("twang-wss-load-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = Profile { relays: vec!["ws://plain.example.com".into(), "wss://relay.example.com".into()], ..Profile::default() };
        p.save(&dir);
        assert_eq!(Profile::load(&dir).relays, vec!["wss://relay.example.com".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unparseable_profile_is_kept_aside_never_overwriting_an_earlier_one() {
        let dir = std::env::temp_dir().join(format!("twang-profile-bad-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("profile.json");
        for (n, text) in ["{not json 1", "{not json 2", "{not json 3"].iter().enumerate() {
            std::fs::write(&file, text).unwrap();
            assert_eq!(Profile::load(&dir), Profile::default());
            assert!(!file.exists(), "moved aside, not left to be saved over (round {n})");
        }
        assert_eq!(std::fs::read_to_string(dir.join("profile.json.bad")).unwrap(), "{not json 1");
        assert_eq!(std::fs::read_to_string(dir.join("profile.json.bad.1")).unwrap(), "{not json 2");
        assert_eq!(std::fs::read_to_string(dir.join("profile.json.bad.2")).unwrap(), "{not json 3");
        // Bytes that are not even text are set aside the same way.
        std::fs::write(&file, [0xff, 0xfe, 0x00]).unwrap();
        assert_eq!(Profile::load(&dir), Profile::default());
        assert!(dir.join("profile.json.bad.3").exists());
        // A good file is left exactly where it is.
        let good = Profile { name: "Zed".into(), ..Profile::default() };
        good.save(&dir);
        assert_eq!(Profile::load(&dir), good);
        assert!(file.exists() && !dir.join("profile.json.bad.4").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_profile_that_cannot_be_read_is_never_saved_over() {
        let dir = std::env::temp_dir().join(format!("twang-profile-unreadable-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("profile.json");
        // Reading fails (a directory stands where the file should be): not "missing".
        std::fs::create_dir_all(&file).unwrap();
        std::fs::write(file.join("inside"), b"settings").unwrap();
        // A read error is never set aside (the closure would panic), only refused for saving.
        let p = Profile::load_with(&dir, |_| panic!("a file that cannot be read is not set aside"));
        assert!(p.save_blocked);
        Profile { name: "Zed".into(), ..p }.save(&dir);
        assert_eq!(std::fs::read(file.join("inside")).unwrap(), b"settings", "left as it was");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "nothing written beside it");
        // The same through the real loader: nothing is renamed to .bad, and the save is still refused.
        let p = Profile::load(&dir);
        assert!(p.save_blocked);
        assert!(file.is_dir() && !dir.join("profile.json.bad").exists());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "nothing set aside");
        // A file that does not parse and cannot be moved is also left alone.
        std::fs::remove_dir_all(&file).unwrap();
        std::fs::write(&file, b"{not json").unwrap();
        let p = Profile::load_with(&dir, |_| None);
        assert!(p.save_blocked);
        p.save(&dir);
        assert_eq!(std::fs::read(&file).unwrap(), b"{not json");
        // Where it can be moved, it is, and the defaults save normally.
        let p = Profile::load(&dir);
        assert!(!p.save_blocked && !file.exists());
        p.save(&dir);
        assert_eq!(Profile::load(&dir), p);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn loaded_volumes_are_clamped_and_a_non_number_is_the_default() {
        let dir = std::env::temp_dir().join(format!("twang-profile-volume-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let d = Profile::default();
        let load = |text: &str| {
            std::fs::write(dir.join("profile.json"), text).unwrap();
            let p = Profile::load(&dir);
            (p.music_volume, p.effects_volume)
        };
        assert_eq!(load(r#"{"music_volume":40.0,"effects_volume":-3.0}"#), (1.0, 0.0));
        assert_eq!(load(r#"{"music_volume":0.25,"effects_volume":1.0}"#), (0.25, 1.0));
        assert_eq!(clean_volume(f32::NAN, 0.6), 0.6);
        assert_eq!(clean_volume(f32::INFINITY, 0.6), 0.6);
        // A file with no volumes keeps the defaults.
        assert_eq!(load(r#"{"name":"Zed"}"#), (d.music_volume, d.effects_volume));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_profile_is_not_an_error_and_creates_nothing() {
        let dir = std::env::temp_dir().join(format!("twang-profile-missing-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(Profile::load(&dir), Profile::default());
        assert!(!dir.exists(), "no directory made");
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(Profile::load(&dir), Profile::default());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "no file made");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_old_profile_with_color_and_no_style_migrates_to_that_palette_colour() {
        let dir = std::env::temp_dir().join(format!("twang-style-migrate-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("profile.json"), br#"{"name":"Old","color":5}"#).unwrap();
        let p = Profile::load(&dir);
        assert_eq!(p.style, Style::palette(5));
        assert_eq!(p.color, 5);
        // A custom style round-trips; a hand-edited dark one is clamped on load.
        let mut q = Profile { name: "New".into(), ..Profile::default() };
        q.set_style(Style::two([255, 140, 60], [150, 120, 255]));
        q.save(&dir);
        let r = Profile::load(&dir);
        assert_eq!(r.style, q.style);
        assert_eq!(r.color, q.style.nearest_palette());
        std::fs::write(dir.join("profile.json"), br#"{"name":"Dark","color":1,"style":{"a":[5,5,5],"b":[9,9,9]}}"#).unwrap();
        let d = Profile::load(&dir);
        assert!(d.style.is_readable(), "{:?}", d.style);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remembering_a_style_skips_presets_and_duplicates_keeps_newest_first_and_caps() {
        let mut p = Profile::default();
        p.remember_style(Style::palette(2));
        assert!(p.saved_styles.is_empty(), "a preset is not kept");
        let a = Style::two([255, 140, 60], [150, 120, 255]);
        let b = Style::two([60, 220, 140], [255, 90, 160]);
        p.remember_style(a);
        p.remember_style(b);
        assert_eq!(p.saved_styles, vec![b.clamped(), a.clamped()], "newest first");
        p.remember_style(a);
        assert_eq!(p.saved_styles, vec![b.clamped(), a.clamped()], "a duplicate leaves positions alone");
        for i in 0..12u8 {
            p.remember_style(Style::two([255, 100 + i * 10, 60], [150, 120, 255]));
        }
        assert_eq!(p.saved_styles.len(), MAX_SAVED_STYLES);
        assert_eq!(p.saved_styles[0], Style::two([255, 210, 60], [150, 120, 255]).clamped());
        // Forgetting removes just that one (and an unknown style does nothing).
        let keep = p.saved_styles[1];
        let gone = p.saved_styles[0];
        p.forget_style(gone);
        assert_eq!(p.saved_styles.len(), MAX_SAVED_STYLES - 1);
        assert_eq!(p.saved_styles[0], keep);
        p.forget_style(gone);
        assert_eq!(p.saved_styles.len(), MAX_SAVED_STYLES - 1);
    }

    #[test]
    fn saved_styles_load_clean_and_an_old_file_has_none() {
        let dir = std::env::temp_dir().join(format!("twang-saved-styles-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("profile.json"), br#"{"name":"Old","color":5}"#).unwrap();
        assert!(Profile::load(&dir).saved_styles.is_empty());
        let a = Style::two([255, 140, 60], [150, 120, 255]);
        let p = Profile { saved_styles: vec![Style::palette(1), a, a, Style::palette(4)], ..Profile::default() };
        std::fs::write(dir.join("profile.json"), serde_json::to_vec(&p).unwrap()).unwrap();
        assert_eq!(Profile::load(&dir).saved_styles, vec![a.clamped()], "presets and duplicates dropped");
        // A saved list round-trips, and a too-long hand-edited one is capped.
        let many: Vec<Style> = (0..20u8).map(|i| Style::two([255, 100 + i * 5, 60], [150, 120, 255])).collect();
        let q = Profile { saved_styles: many, ..Profile::default() };
        std::fs::write(dir.join("profile.json"), serde_json::to_vec(&q).unwrap()).unwrap();
        assert_eq!(Profile::load(&dir).saved_styles.len(), MAX_SAVED_STYLES);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_handicap_defaults_to_one_persists_and_is_clamped_on_load() {
        let dir = std::env::temp_dir().join(format!("twang-handicap-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(Profile::default().handicap, 10);
        // An older profile.json without the field loads at 1.0.
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("profile.json"), br#"{"name":"Old","color":2}"#).unwrap();
        assert_eq!(Profile::load(&dir).handicap, 10);
        Profile { handicap: 13, ..Profile::default() }.save(&dir);
        assert_eq!(Profile::load(&dir).handicap, 13);
        std::fs::write(dir.join("profile.json"), br#"{"handicap":99}"#).unwrap();
        assert_eq!(Profile::load(&dir).handicap, 15);
        std::fs::write(dir.join("profile.json"), br#"{"handicap":0}"#).unwrap();
        assert_eq!(Profile::load(&dir).handicap, 5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_thumb_offset_defaults_persists_and_is_clamped_on_load() {
        let dir = std::env::temp_dir().join(format!("twang-grip-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(Profile::default().grip(), twang_core::Grip { inset: 0.15, lift: 0.05 });
        // An older profile.json without the fields loads at the defaults.
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("profile.json"), br#"{"name":"Old","color":2}"#).unwrap();
        assert_eq!(Profile::load(&dir).grip(), twang_core::Grip::default());
        let mut p = Profile::default();
        p.set_grip(twang_core::Grip { inset: 0.09, lift: 0.11 });
        p.save(&dir);
        assert_eq!(Profile::load(&dir).grip(), twang_core::Grip { inset: 0.09, lift: 0.11 });
        std::fs::write(dir.join("profile.json"), br#"{"grip_inset":9.0,"grip_lift":-2.0}"#).unwrap();
        let q = Profile::load(&dir);
        assert_eq!((q.grip_inset, q.grip_lift), (0.25, twang_core::GRIP_LIFT_MIN), "clamped on load");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn relay_input_is_normalised_deduped_rejected_and_capped() {
        // Full addresses and bare hosts, tidied.
        assert_eq!(parse_relay_input("wss://Relay.Example.com/").as_deref(), Ok("wss://relay.example.com"));
        assert_eq!(parse_relay_input("  relay.example.com ").as_deref(), Ok("wss://relay.example.com"));
        assert_eq!(parse_relay_input("relay.example.com:7777").as_deref(), Ok("wss://relay.example.com:7777"));
        assert_eq!(parse_relay_input("wss://relay.example.com:443").as_deref(), Ok("wss://relay.example.com"));
        assert_eq!(parse_relay_input("WSS://a.b/nostr/v1/").as_deref(), Ok("wss://a.b/nostr/v1"));
        assert_eq!(parse_relay_input("localhost:4869").as_deref(), Ok("wss://localhost:4869"));
        // Not relays.
        for bad in ["", "   ", "relay", "ws://relay.example.com", "https://relay.example.com", "wss://", "wss://a b.com", "a..b.com", "-a.com", "relay.example.com:0", "relay.example.com:99999", "relay.example.com:x", "wss://a.com/x?y=1", "a.com#f", "wss://:80"] {
            assert!(parse_relay_input(bad).is_err(), "{bad:?} should be refused");
        }
        // Adding: stored normalised, the same relay under another spelling refused.
        let mut list = default_relays();
        assert_eq!(add_relay(&mut list, "Relay.Example.com").as_deref(), Ok("wss://relay.example.com"));
        assert_eq!(list.len(), 4);
        assert!(add_relay(&mut list, "wss://relay.example.com/").unwrap_err().contains("already"));
        assert!(add_relay(&mut list, "WSS://NOS.LOL:443").unwrap_err().contains("already"), "a default under another spelling");
        assert_eq!(list.len(), 4);
        assert!(add_relay(&mut list, "nope").is_err());
        assert_eq!(list.len(), 4);
        // Any number, up to the cap.
        for i in list.len()..MAX_RELAYS {
            add_relay(&mut list, &format!("r{i}.example.com")).unwrap();
        }
        assert_eq!(list.len(), MAX_RELAYS);
        let full = add_relay(&mut list, "one-more.example.com").unwrap_err();
        assert!(full.contains("32"), "{full}");
        assert_eq!(list.len(), MAX_RELAYS);
    }

    #[test]
    fn moving_a_relay_up_or_down_swaps_it_with_its_neighbour_and_stops_at_the_ends() {
        let mut l: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        assert!(!move_relay(&mut l, 0, true), "nothing above the top");
        assert!(!move_relay(&mut l, 2, false), "nothing below the bottom");
        assert!(!move_relay(&mut l, 9, true), "not in the list");
        assert_eq!(l, ["a", "b", "c"]);
        assert!(move_relay(&mut l, 1, true));
        assert_eq!(l, ["b", "a", "c"]);
        assert!(move_relay(&mut l, 1, false));
        assert_eq!(l, ["b", "c", "a"]);
    }

    #[test]
    fn a_reordered_relay_list_is_saved_and_loaded_in_that_order() {
        let dir = std::env::temp_dir().join(format!("twang-relay-order-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut p = Profile::default();
        add_relay(&mut p.relays, "relay.example.com").unwrap();
        let last = p.relays.len() - 1;
        for i in (1..=last).rev() {
            assert!(move_relay(&mut p.relays, i, true));
        }
        assert_eq!(p.relays[0], "wss://relay.example.com", "moved to the top");
        p.save(&dir);
        assert_eq!(Profile::load(&dir).relays, p.relays);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn added_relays_survive_a_save_and_load() {
        let dir = std::env::temp_dir().join(format!("twang-relays-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut p = Profile::default();
        add_relay(&mut p.relays, "relay.example.com").unwrap();
        add_relay(&mut p.relays, "wss://two.example.org:8443/nostr").unwrap();
        p.save(&dir);
        let q = Profile::load(&dir);
        assert_eq!(q.relays, p.relays);
        assert_eq!(q.relays.len(), 5);
        // A hand-edited file with repeats and an over-long list is tidied on load.
        let mut many: Vec<String> = (0..40).map(|i| format!("wss://m{i}.example.com")).collect();
        many.push("wss://M0.example.com/".into());
        let messy = Profile { relays: many, ..Profile::default() };
        messy.save(&dir);
        let l = Profile::load(&dir);
        assert_eq!(l.relays.len(), MAX_RELAYS);
        assert_eq!(l.relays.iter().filter(|r| r.to_lowercase().contains("m0.")).count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
