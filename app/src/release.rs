//! Twang Thang's side of in-app updates and More games: the values and the
//! wiring, nothing else. The rules (the signed kind-30063 release event, the
//! pinned key, the canonical Blossom URLs, hash, size and certificate checks, the
//! `Updater` and `Catalog` state machines, the Android installer) are
//! nostr-release-kit's; `tools/release/release.json` configures the kit's
//! publisher for the same channel, package and key.
//!
//! One function builds the kit's `Config` ([`update_config`]) and one the
//! `CatalogConfig` ([`catalog_config`]); the engine and the pin tests both call
//! them, so what the tests pin is what ships.

use crate::games::CATALOG_ENTRIES;
use nostr::{Event, Filter};
use nostr_release_kit::{ApkInstaller, Catalog, CatalogConfig, Config, FetchReport, PendingFetch, ReleaseFetcher, Updater, Verdict};
use std::path::Path;
use std::time::Duration;

/// The `d` tag of this app's Android channel.
pub const RELEASE_CHANNEL: &str = "twangthang-android-apk";
/// Read for the release event; also what the publisher writes to (`tools/release/release.json`).
/// The player's own relays (Settings) are asked first, then these.
pub const RELEASE_RELAYS: [&str; 3] = ["wss://relay.damus.io", "wss://relay.ditto.pub", "wss://relay.primal.net"];
/// The release key's public half (npub19nr954rhfkwp6m7706vz2hd7zpjfgravkyxmc0jf7cespgn30rrs2c43xs).
/// Rotating it means shipping a new APK by hand: there is no in-band rotation.
/// The publisher refuses to sign with any other key.
pub const RELEASE_PUBKEY_HEX: &str = "2cc65a54774d9c1d6fde7e98255dbe1064940facb10dbc3e49f63300a27178c7";
/// This app's own package: the one installer's "owner" while Twang Thang updates itself.
pub const OWN_PACKAGE: &str = "org.decented.twangthang";
/// The name used in sentences ("Allow installs from Twang Thang ...").
pub const APP_NAME: &str = "Twang Thang";
/// The file next to `profile.json`: last check time and the best verified release event.
pub const STATE_FILE: &str = "update.json";

/// The kit's `Config` for this app. `state_dir`: where `update.json` lives (next to
/// `profile.json`); `None` keeps the state in memory only (screenshots: their staged
/// offers are throwaway-signed and must never reach a file).
pub fn update_config(state_dir: Option<&Path>) -> Config {
    // The versionCode is derived from the workspace version (build-apk.sh stamps the same formula);
    // `the_config_the_engine_builds_is_twangs_own` fails the build if it ever has none.
    let mut config = Config::new(RELEASE_CHANNEL, OWN_PACKAGE, APP_NAME, env!("CARGO_PKG_VERSION"))
        .expect("the workspace version has a versionCode and the constants are valid")
        .with_release_pubkey_hex(RELEASE_PUBKEY_HEX)
        .expect("RELEASE_PUBKEY_HEX is a valid x-only key");
    config.relays = RELEASE_RELAYS.iter().map(|s| s.to_string()).collect();
    // "v0.8.20 . <build>" on the Settings card.
    config.version_label = Some(crate::util::version_label());
    match state_dir {
        Some(dir) => config.with_state_file(dir.join(STATE_FILE)),
        None => config,
    }
}

/// The in-app updater, reading the relays through [`AppFetcher`]. The player's own relays
/// (`Updater::set_user_relays`) are asked before [`RELEASE_RELAYS`].
pub fn updater(state_dir: Option<&Path>) -> Updater {
    Updater::new(update_config(state_dir), Box::new(AppFetcher))
}

/// The kit's `CatalogConfig` for More games: [`CATALOG_ENTRIES`] and the release relays.
pub fn catalog_config() -> CatalogConfig {
    let mut config = CatalogConfig::new(CATALOG_ENTRIES.to_vec());
    config.relays = RELEASE_RELAYS.iter().map(|s| s.to_string()).collect();
    config
}

/// The More games screen's data, reading the relays through [`AppFetcher`].
pub fn catalog() -> Catalog {
    Catalog::new(catalog_config(), Box::new(AppFetcher))
}

// ─── Reading the relays ─────────────────────────────────────────────────────

/// The kit's relay reader: it asks for a read, `decented_signet`'s one-shot relay read does it.
/// The kit verifies every event itself, so nothing is trusted here.
pub struct AppFetcher;

struct Pending(decented_signet::Task<decented_signet::relay::FetchReport>);

impl PendingFetch for Pending {
    fn poll(&mut self) -> Option<FetchReport> {
        self.0.poll().map(|r| FetchReport { events: r.events, answered: r.answered, total: r.total })
    }
}

impl ReleaseFetcher for AppFetcher {
    fn start(&mut self, relays: Vec<String>, filters: Vec<Filter>, timeout: Duration) -> Box<dyn PendingFetch> {
        Box::new(Pending(decented_signet::relay::fetch_live(relays, filters, timeout)))
    }
}

// ─── The download link the invite share line carries ────────────────────────

/// A download link from a verified release of this app, including when this build is already
/// up to date (the invite share line and "Share game" use it). The kit's `Updater` keeps the
/// best verified release event in the state file but does not hand it out, so this reads the
/// offer, or else the saved event, and verifies it again with the kit's `parse_release`.
/// `None` for a release signed with another certificate than this install's, or when
/// nothing verified is known yet (the caller then starts a check).
pub fn download_url(updates: &Updater, installer: &mut dyn ApkInstaller) -> Option<String> {
    download_url_with(updates, installer.own_cert_sha256().as_deref())
}

fn download_url_with(updates: &Updater, own_cert: Option<&str>) -> Option<String> {
    let cfg = updates.config();
    let release = match updates.verdict() {
        Verdict::Offer(r) => r.clone(),
        _ => {
            let key = cfg.release_pubkey?;
            let bytes = std::fs::read(cfg.state_file.as_ref()?).ok()?;
            let saved: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
            let event: Event = serde_json::from_value(saved.get("event")?.clone()).ok()?;
            nostr_release_kit::parse_release(&event, &key, &cfg.channel)?
        }
    };
    if own_cert.is_some_and(|cert| cert != release.cert) {
        return None;
    }
    release.urls.first().cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::util::JsonUtil;
    use nostr::{EventBuilder, Keys, Kind, PublicKey, Tag};
    use nostr_release_kit::{parse_release, version_code_of};

    /// Twang Thang's signing certificate, as the publisher pins it (`tools/release/release.json`).
    const EXPECTED_CERT: &str = "ad02f430148557fb6501c97b16a9ef60681d12d533f7579035e6d62a83dec640";
    /// Stampede's release key: not Twang Thang's, so it must never be pinned as the release key here.
    const STAMPEDE_KEY: &str = "b754ca04fd9c09d17b8e12394ef67544475025bc446ac0e55267588c231288a8";
    const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn the_shipped_constants_are_twangs_own() {
        assert_eq!(RELEASE_CHANNEL, "twangthang-android-apk");
        assert_eq!(RELEASE_RELAYS, ["wss://relay.damus.io", "wss://relay.ditto.pub", "wss://relay.primal.net"]);
        assert_eq!(OWN_PACKAGE, "org.decented.twangthang");
        assert_eq!(APP_NAME, "Twang Thang");
        assert_eq!(RELEASE_PUBKEY_HEX, "2cc65a54774d9c1d6fde7e98255dbe1064940facb10dbc3e49f63300a27178c7");
        assert_eq!(nostr_release_kit::RELEASE_KIND, 30063);
        // Stampede's release key is not Twang Thang's: it must never be pinned here.
        assert_ne!(RELEASE_PUBKEY_HEX, STAMPEDE_KEY);
        assert!(CATALOG_ENTRIES.iter().all(|e| e.release_pubkey != Some(RELEASE_PUBKEY_HEX) && e.channel != RELEASE_CHANNEL && e.package != OWN_PACKAGE));
    }

    #[test]
    fn the_pinned_key_is_a_real_key() {
        assert!(PublicKey::from_hex(RELEASE_PUBKEY_HEX).is_ok());
        assert!(RELEASE_PUBKEY_HEX.bytes().any(|b| b != b'0'));
    }

    #[test]
    fn the_config_the_engine_builds_is_twangs_own() {
        let dir = std::path::Path::new("some/dir");
        let c = update_config(Some(dir));
        assert_eq!((c.channel.as_str(), c.own_package.as_str(), c.app_name.as_str()), (RELEASE_CHANNEL, OWN_PACKAGE, APP_NAME));
        assert_eq!(c.release_pubkey, Some(PublicKey::from_hex(RELEASE_PUBKEY_HEX).unwrap()));
        assert_ne!(c.release_pubkey, Some(PublicKey::from_hex(STAMPEDE_KEY).unwrap()));
        assert_eq!(c.relays, RELEASE_RELAYS.map(String::from).to_vec());
        assert_eq!(c.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(c.version_label, Some(crate::util::version_label()));
        assert_eq!(c.check_interval, Duration::from_secs(6 * 3600));
        assert_eq!(c.fetch_timeout, Duration::from_secs(8));
        assert_eq!(c.state_file, Some(dir.join("update.json")));
        assert_eq!(update_config(None).state_file, None, "screenshots keep nothing on disk");
        // The installed versionCode is the workspace version's, as build-apk.sh stamps it.
        assert_eq!(updater(None).installed_code(), version_code_of(env!("CARGO_PKG_VERSION")).unwrap());
        assert_eq!(c.version_code, updater(None).installed_code());
        assert!(updater(None).installed_code() > 0 && updater(None).configured());
    }

    #[test]
    fn the_update_check_asks_the_players_relays_first_then_the_release_relays_once_each() {
        let mut u = updater(None);
        assert_eq!(u.check_relays(), RELEASE_RELAYS.map(String::from).to_vec());
        u.set_user_relays(vec!["wss://relay.example.com".into(), "wss://RELAY.damus.io/".into()]);
        let want: Vec<String> = ["wss://relay.example.com", "wss://RELAY.damus.io/", "wss://relay.ditto.pub", "wss://relay.primal.net"].map(String::from).to_vec();
        assert_eq!(u.check_relays(), want);
    }

    #[test]
    fn the_catalog_config_carries_the_entries_and_the_release_relays() {
        let c = catalog_config();
        assert_eq!(c.entries, CATALOG_ENTRIES.to_vec());
        assert_eq!(c.relays, RELEASE_RELAYS.map(String::from).to_vec());
        let cat = catalog();
        assert_eq!(cat.entries().len(), 3);
        // Every entry names a real package that is not this app's own, and none repeats.
        assert_eq!(c.validate(OWN_PACKAGE), Ok(()));
        let filters = cat.filters();
        assert_eq!(filters.len(), 3, "one filter per ready entry");
        let json = filters.iter().map(|f| f.as_json()).collect::<Vec<_>>().join(" ");
        assert!(json.contains(CATALOG_ENTRIES[0].release_pubkey.unwrap()), "{json}");
        assert!(json.contains(CATALOG_ENTRIES[1].release_pubkey.unwrap()), "{json}");
        assert!(json.contains(CATALOG_ENTRIES[2].release_pubkey.unwrap()), "{json}");
        assert!(json.contains("30063") && json.contains("stampede-android-apk") && json.contains("gameflock-android-apk"), "{json}");
        assert!(json.contains("axenstax-android-apk"), "{json}");
        assert!(!json.contains("twangthang-android-apk"), "{json}");
    }

    /// `tools/release/release.json` configures the kit's publisher; it and the Rust constants
    /// must say the same thing, or the publisher would sign what the app does not trust.
    #[test]
    fn the_publisher_config_matches_the_apps_constants() {
        let json: serde_json::Value = serde_json::from_str(include_str!("../../tools/release/release.json")).unwrap();
        let c = update_config(None);
        assert_eq!(json["channel"], c.channel.as_str());
        assert_eq!(json["package"], c.own_package.as_str());
        assert_eq!(json["release_pubkey"], c.release_pubkey.unwrap().to_hex().as_str());
        assert_eq!(json["relays"], serde_json::json!(c.relays));
        assert_eq!(json["expected_cert_sha256"], EXPECTED_CERT);
        assert_eq!(json["mirrors"], serde_json::json!(["https://nostr.download"]));
        assert_eq!(json["version_source"], "semver", "the versionCode is derived the way build-apk.sh derives it");
        // The key FILE is never read here: only the names the publisher looks it up by.
        assert_eq!(json["key_file_env"], "TWANG_RELEASE_KEY_FILE");
        assert_eq!(json["key_file"], "~/.twang-release/release-key.hex");
        assert_eq!(json["blossom_note"], "Twang Thang release artifact upload");
    }

    /// A release event on Twang Thang's real channel, signed by a throwaway key.
    fn release_event(keys: &Keys, code: u32, cert: &str) -> Event {
        let tag = |parts: &[&str]| Tag::parse(parts.iter().copied()).expect("valid tag");
        let tags = vec![
            tag(&["d", RELEASE_CHANNEL]),
            tag(&["version", &format!("{}.{}.{}", code / 1_000_000, code / 1000 % 1000, code % 1000)]),
            tag(&["version_code", &code.to_string()]),
            tag(&["x", SHA]),
            tag(&["size", "9796461"]),
            tag(&["cert", cert]),
            tag(&["url", &format!("https://nostr.download/{SHA}.apk")]),
        ];
        EventBuilder::new(Kind::Custom(nostr_release_kit::RELEASE_KIND), "Notes.").tags(tags).sign_with_keys(keys).expect("signs")
    }

    fn pinned_updater(keys: &Keys, state_dir: Option<&Path>, installed: u32) -> Updater {
        let mut cfg = update_config(state_dir);
        cfg.release_pubkey = Some(keys.public_key());
        let mut u = Updater::new(cfg, Box::new(AppFetcher));
        u.set_installed(installed);
        u
    }

    #[test]
    fn an_event_on_twangs_channel_is_judged_through_the_real_config() {
        let keys = Keys::generate();
        let ev = release_event(&keys, 9_000_000, &"c".repeat(64));
        let r = parse_release(&ev, &keys.public_key(), RELEASE_CHANNEL).expect("the app accepts what the publisher signs");
        assert_eq!((r.version.as_str(), r.version_code, r.size), ("9.0.0", 9_000_000, 9_796_461));
        // The production key does not trust a throwaway-signed event: nothing is offered or remembered.
        let mut prod = updater(None);
        prod.set_installed(500);
        prod.apply_events(std::slice::from_ref(&ev), 5);
        assert!(matches!(prod.verdict(), Verdict::Unknown) && prod.pill().is_none());
        // With the throwaway key pinned in the otherwise real Config, the same event is an offer
        // for an older install and no offer for one that already has it.
        let mut u = pinned_updater(&keys, None, 500);
        u.apply_events(std::slice::from_ref(&ev), 5);
        assert!(matches!(u.verdict(), Verdict::Offer(o) if o.version_code == 9_000_000));
        assert_eq!(u.pill().as_deref(), Some("Update to v9.0.0"));
        let mut current = pinned_updater(&keys, None, 9_000_000);
        current.apply_events(std::slice::from_ref(&ev), 5);
        assert!(matches!(current.verdict(), Verdict::UpToDate));
    }

    #[test]
    fn the_catalog_judges_each_entry_by_its_own_key() {
        use nostr_release_kit::EntryStatus;
        let keys = Keys::generate();
        let report = FetchReport { events: vec![release_event(&keys, 1000, &"c".repeat(64))], answered: 1, total: 3 };
        // The shipped catalog pins other keys and channels: nothing is offered for any game.
        let mut prod = catalog();
        prod.apply_report(&report);
        for (i, e) in CATALOG_ENTRIES.iter().enumerate() {
            assert_eq!(prod.status(i), EntryStatus::NoRelease, "{}", e.name);
        }
    }

    #[test]
    fn the_permission_line_names_twang_thang() {
        use nostr_release_kit::ApkStatus;
        let keys = Keys::generate();
        let mut u = pinned_updater(&keys, None, 500);
        u.apply_events(&[release_event(&keys, 9_000_000, &"c".repeat(64))], 5);
        u.demo_install_state(ApkStatus::NeedsPermission);
        let v = u.view(6);
        assert_eq!(v.status, "Allow installs from Twang Thang in the settings page that opened, then tap Update again");
        assert_eq!(v.installed, crate::util::version_label());
    }

    #[test]
    fn a_staged_offer_never_reaches_the_state_file() {
        let dir = std::env::temp_dir().join(format!("twang-release-test-{}", std::process::id()));
        let mut file_backed = updater(Some(&dir));
        file_backed.demo_offer("0.3.0", "x");
        assert!(matches!(file_backed.verdict(), Verdict::Unknown), "a file-backed updater refuses a throwaway-signed offer");
        assert!(!dir.join(STATE_FILE).exists());
        let mut shots = updater(None);
        shots.demo_offer("0.3.0", "Faster starts.");
        assert!(matches!(shots.verdict(), Verdict::Offer(_)));
    }

    #[test]
    fn sharing_uses_only_a_verified_release_even_when_already_up_to_date() {
        let dir = std::env::temp_dir().join(format!("twang-share-test-{}", std::process::id()));
        let keys = Keys::generate();
        let url = format!("https://nostr.download/{SHA}.apk");
        let mut u = pinned_updater(&keys, Some(&dir), 2_000_000);
        assert_eq!(download_url_with(&u, None), None, "nothing known yet");
        // A release from another signer is not trusted, so never shared.
        u.apply_events(&[release_event(&Keys::generate(), 3_000_000, &"c".repeat(64))], 5_000_000);
        assert_eq!(download_url_with(&u, None), None, "untrusted release is never shared");
        // An up-to-date install still shares the verified release it saved.
        u.apply_events(&[release_event(&keys, 2_000_000, &"c".repeat(64))], 5_000_000);
        assert!(matches!(u.verdict(), Verdict::UpToDate));
        assert_eq!(download_url_with(&u, None), Some(url.clone()));
        assert_eq!(download_url_with(&u, Some(&"c".repeat(64))), Some(url));
        assert_eq!(download_url_with(&u, Some(&"d".repeat(64))), None, "a different signing identity is never shared");
        // After a restart the saved event is still there.
        let again = pinned_updater(&keys, Some(&dir), 2_000_000);
        assert!(download_url_with(&again, None).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
