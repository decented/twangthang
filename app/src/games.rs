//! "More games": the other decentralised games built on the kit, which the
//! player can get, open or update from inside Twang Thang.
//!
//! * **A catalog built into the app** ([`CATALOG_ENTRIES`]): no remote list and
//!   no new signing key. A new game appears in the next Twang release, as one more
//!   entry. Twang never lists itself.
//! * **The rules are nostr-release-kit's `Catalog`**: a release counts for the entry
//!   whose key AND channel it carries, no other; an entry with no key or no
//!   certificate is "Coming soon" and is never fetched; the release's certificate
//!   must equal the catalog's pinned one; the downloaded APK's package and signing
//!   certificate are checked against BOTH before the installer runs. See
//!   `crate::release` for the `Catalog` built from the entries here. This module
//!   keeps the entries, their icons, and how a card looks and acts.
//! * **When it is asked.** Nothing is fetched until the screen opens (never at
//!   launch, never in the background), on the player's relays and the release relays.
//! * **Privacy** (docs/KIT.md). No persona, npub or attestation is involved, and none
//!   is sent: the relay sees an anonymous request for public release events, as for
//!   the update check. Nothing records which games the player looked at or installed:
//!   there is no file here.

use nostr_release_kit::{ApkInstaller, ApkStatus, Catalog, CatalogEntry, EntryStatus, Fetch, Target, Updater};

/// The games, in the order shown (and as [`ICONS`] and [`TINTS`]). To be listed: publish
/// kind 30063 releases with `d=<game>-android-apk` from your own release key, then add
/// the entry (key and certificate) here, in every kit game's catalog (docs/KIT.md). Keep
/// the manifest `<queries>` in step.
pub const CATALOG_ENTRIES: &[CatalogEntry] = &[
    CatalogEntry {
        name: "Stampede",
        blurb: "Laser-eyed ostrich racing, arcade style.",
        package: "org.decented.stampede",
        channel: "stampede-android-apk",
        // Stampede's own release key (npub1ka2v5p8ansyaz7uwzgu5aan4g3r4qfdug34vpe2jvavgcgcj3z5qqa984j)
        // and its APK signing certificate, pinned 2026-10-13.
        release_pubkey: Some("b754ca04fd9c09d17b8e12394ef67544475025bc446ac0e55267588c231288a8"),
        cert: Some("eacd24505a50630e2a115226fe592518bc16cc2421cfc019372b58baeaf08aa9"),
    },
    CatalogEntry {
        name: "Cluster Flock",
        blurb: "Three-lane ostrich farm run, with ghost saboteurs.",
        package: "org.decented.gameflock",
        channel: "gameflock-android-apk",
        // Cluster Flock's own release key and its APK signing certificate (the key and
        // keystore that signed its published 0.2.0 and 0.2.1), pinned 2026-11-11.
        release_pubkey: Some("01b0f270e290f5cd48aa537392de04e4b22124c16d696de96158395a60343b0f"),
        cert: Some("46fd4f7a80b700cd7d951c04e38fa3344405759d53d161de3e4dd06120fb3ace"),
    },
    CatalogEntry {
        name: "Axe'n'Stax",
        blurb: "Build, mine and explore a world you own.",
        package: "com.axenstax.game",
        channel: "axenstax-android-apk",
        // Axe'n'Stax's own release key (npub1efp7wgvdqwjsug9s0a2044v20n6wlxkp4zp78gqsgf26gesqu5pqksl8py)
        // and its APK signing certificate (the release keystore that signed its published
        // 0.2.36), pinned 2026-11-13.
        release_pubkey: Some("ca43e7218d03a50e20b07f54fad58a7cf4ef9ac1a883e3a0104255a46600e502"),
        cert: Some("d27f95670c4c69720dc4b679b82cc54b0ad62b0e34b68a917a1e72ae88a1c642"),
    },
];

/// The entries' icons (PNG, bundled in the app), indexed like [`CATALOG_ENTRIES`].
pub const ICONS: [&[u8]; 3] = [
    include_bytes!("../assets/games/stampede.png"),
    include_bytes!("../assets/games/gameflock.png"),
    include_bytes!("../assets/games/axenstax.png"),
];

/// The tile colour behind the letter when an icon cannot be shown (0xRRGGBB), indexed like
/// [`CATALOG_ENTRIES`].
pub const TINTS: [u32; 3] = [0xd9783a, 0x3f8fe6, 0x566b5e];

/// What a card's one button says and does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardButton {
    /// Disabled: no key yet, or no release found.
    ComingSoon,
    /// Not installed, and a release was found.
    Get,
    /// Installed, and at least as new as the release.
    Open,
    /// Installed, and older than the release.
    Update,
}

impl CardButton {
    pub fn label(self) -> &'static str {
        match self {
            CardButton::ComingSoon => "Coming soon",
            CardButton::Get => "Get",
            CardButton::Open => "Open",
            CardButton::Update => "Update",
        }
    }

    pub fn enabled(self) -> bool {
        self != CardButton::ComingSoon
    }
}

/// The button of a card, from the kit's status for the entry.
pub fn card_button(status: &EntryStatus) -> CardButton {
    match status {
        EntryStatus::Get { .. } => CardButton::Get,
        EntryStatus::Open => CardButton::Open,
        EntryStatus::Update { .. } => CardButton::Update,
        EntryStatus::ComingSoon | EntryStatus::Checking | EntryStatus::CantReach | EntryStatus::NoRelease | EntryStatus::WrongKey { .. } => CardButton::ComingSoon,
    }
}

/// How bad a line under a card is (the screen colours it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Dim,
    Accent,
    Gold,
    Danger,
}

/// What a card shows of a game: the kit's entry plus its bundled art.
#[derive(Clone, Copy, Debug)]
pub struct GameEntry {
    pub name: &'static str,
    pub blurb: &'static str,
    /// Android package id.
    pub package: &'static str,
    /// A PNG, bundled (empty: none).
    pub icon: &'static [u8],
    /// The tile colour behind the letter when the icon cannot be shown (0xRRGGBB).
    pub tint: u32,
}

/// One card, as the screen draws it.
#[derive(Clone, Debug)]
pub struct CardView {
    pub entry: GameEntry,
    pub button: CardButton,
    /// The label on the button (it reads Cancel while the download runs).
    pub label: &'static str,
    pub enabled: bool,
    /// A line under the blurb: the version on offer, or where the install stands.
    pub line: Option<(String, Tone)>,
    /// Download progress 0..=1 while bytes arrive.
    pub progress: Option<f32>,
}

/// The state behind the games screen. Lives only while the screen does.
pub struct Games {
    catalog: Catalog,
    /// Icon and tile colour per entry, indexed like the catalog's entries.
    art: Vec<(&'static [u8], u32)>,
    note: Option<String>,
    /// Screenshots and layout checks: the staged state is not polled away.
    frozen: bool,
}

impl Games {
    /// The built-in catalog.
    pub fn new() -> Games {
        Games { catalog: crate::release::catalog(), art: ICONS.iter().copied().zip(TINTS).collect(), note: None, frozen: false }
    }

    /// A fixed set of cards, no network, no polling (screenshots and layout checks).
    #[cfg(not(target_os = "android"))]
    pub fn staged(catalog: Catalog, art: Vec<(&'static [u8], u32)>) -> Games {
        Games { catalog, art, note: None, frozen: true }
    }

    pub fn entries(&self) -> &[CatalogEntry] {
        self.catalog.entries()
    }

    /// The screen opened: when `network` allows (fake networks never reach out), start the
    /// one relay pass on `user_relays` then the release relays. Nothing listed: nothing is asked.
    pub fn begin(&mut self, user_relays: &[String], network: bool) {
        if network && !self.frozen {
            self.catalog.begin(user_relays);
        }
    }

    /// Frame hook: collect the relay pass, re-read what is installed.
    pub fn tick(&mut self, dt: f32, installer: &mut dyn ApkInstaller) {
        if !self.frozen {
            self.catalog.tick(dt, installer);
        }
    }

    /// The button of entry `i` now.
    pub fn button(&self, i: usize) -> CardButton {
        card_button(&self.catalog.status(i))
    }

    /// A line for the top of the screen (an install or open that did not start).
    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    /// What tapping entry `i` does. Installs go through the shared `updates` (one installer
    /// at a time), so a download goes on if the player leaves this screen's card, and is
    /// cancelled by [`Games::release`] when the screen closes.
    pub fn tap(&mut self, i: usize, updates: &mut Updater, installer: &mut dyn ApkInstaller) {
        self.note = None;
        let Some(entry) = self.catalog.entries().get(i) else { return };
        let (name, package) = (entry.name, entry.package);
        // The download under way: its button says Cancel.
        match updates.sibling_status(package).cloned() {
            Some(ApkStatus::Downloading { .. }) => {
                updates.cancel_install(installer);
                return;
            }
            Some(st) if st.active() => return,
            _ => {}
        }
        match self.button(i) {
            CardButton::ComingSoon => {}
            CardButton::Open => {
                if !self.catalog.open(i, installer) {
                    self.note = Some(format!("Couldn't open {name}."));
                }
            }
            CardButton::Get | CardButton::Update => {
                if own_update_busy(updates) {
                    self.note = Some("Twang Thang's own update is in progress. Try again when it is done.".into());
                    return;
                }
                if let Err(notice) = self.catalog.install(i, updates, installer) {
                    self.note = Some(notice);
                }
            }
        }
    }

    /// The screen is being left: cancel the install this screen started, whatever stage it is at
    /// (arriving, being copied to the installer, or parked at Android's prompt), so nobody is left
    /// following it, no prompt appears after the player left, and the one installer is free for
    /// Twang Thang's own update. Only when the installer's current attempt is a catalog game's:
    /// it never cancels Twang Thang's own update.
    pub fn release(&self, updates: &Updater, installer: &mut dyn ApkInstaller) {
        let Target::Sibling(package) = updates.target() else { return };
        if updates.install_status().active() && installer.apk_active_package().as_deref() == Some(package.as_str()) {
            installer.apk_cancel();
        }
    }

    /// Every card, as drawn.
    pub fn cards(&self, updates: &Updater) -> Vec<CardView> {
        let entries = self.catalog.entries();
        (0..entries.len())
            .map(|i| {
                let e = &entries[i];
                let (icon, tint) = self.art.get(i).copied().unwrap_or((&[] as &[u8], 0x6d7cff));
                let shown = GameEntry { name: e.name, blurb: e.blurb, package: e.package, icon, tint };
                let busy_elsewhere = entries.iter().enumerate().any(|(j, o)| j != i && updates.sibling_status(o.package).is_some_and(ApkStatus::active));
                card_view(shown, &self.catalog.status(i), updates.sibling_status(e.package), busy_elsewhere)
            })
            .collect()
    }

    /// The one-line status above the cards.
    pub fn status_line(&self) -> Option<(&'static str, Tone)> {
        match self.catalog.fetch() {
            Fetch::Running => Some(("Looking for games…", Tone::Dim)),
            Fetch::Unreached => Some(("Couldn't reach the relays", Tone::Danger)),
            Fetch::Idle | Fetch::Answered => None,
        }
    }
}

impl Default for Games {
    fn default() -> Self {
        Games::new()
    }
}

/// Twang Thang's own update is downloading or installing (the one installer is its).
fn own_update_busy(updates: &Updater) -> bool {
    updates.install_status().active() && *updates.target() == Target::SelfApp
}

/// One card from the kit's `status` for it, the install state for THIS game (`install`: `None`
/// while the installer's last job was for something else) and whether another game is installing.
pub fn card_view(entry: GameEntry, status: &EntryStatus, install: Option<&ApkStatus>, busy_elsewhere: bool) -> CardView {
    let button = card_button(status);
    let mut view = CardView { entry, button, label: button.label(), enabled: button.enabled() && !busy_elsewhere, line: None, progress: None };
    view.line = match status {
        EntryStatus::Update { version, size } => Some((format!("v{version} is out ({})", size_text(*size)), Tone::Accent)),
        EntryStatus::Get { version, size } => Some((format!("v{version} · {}", size_text(*size)), Tone::Dim)),
        _ => None,
    };
    // A download for this game overrides what the card says, but only for a game that has
    // something to get or open: a leftover state never changes a card with nothing to offer.
    if button == CardButton::ComingSoon {
        return view;
    }
    if let Some(st) = install {
        let (line, tone, progress) = match st {
            ApkStatus::Downloading { done, total } => {
                view.label = "Cancel";
                view.enabled = true;
                (format!("Downloading… {}%", percent(*done, *total)), Tone::Accent, Some((*done as f32 / (*total).max(1) as f32).clamp(0.0, 1.0)))
            }
            ApkStatus::Installing => ("Preparing the install…".to_string(), Tone::Accent, None),
            ApkStatus::WaitingForUser => ("Confirm in Android's prompt".to_string(), Tone::Accent, None),
            ApkStatus::NeedsPermission => ("Allow installs from Twang Thang in the settings page that opened, then tap again".to_string(), Tone::Gold, None),
            ApkStatus::Failed(m) => (m.clone(), Tone::Danger, None),
            ApkStatus::Idle | ApkStatus::Installed => (String::new(), Tone::Dim, None),
        };
        if !line.is_empty() {
            view.line = Some((line, tone));
        }
        view.progress = progress;
    }
    view
}

fn percent(done: u64, total: u64) -> u64 {
    done.saturating_mul(100).checked_div(total).map_or(0, |p| p.min(100))
}

fn size_text(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_000_000.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::release::OWN_PACKAGE;

    #[test]
    fn the_catalog_pins_are_well_formed() {
        assert_eq!(CATALOG_ENTRIES.len(), ICONS.len(), "one icon per entry");
        assert_eq!(CATALOG_ENTRIES.len(), TINTS.len(), "one tile colour per entry");
        for (e, icon) in CATALOG_ENTRIES.iter().zip(ICONS) {
            assert!(e.ready(), "{} should be fetchable", e.name);
            assert!(!e.name.is_empty() && !e.blurb.is_empty() && e.blurb.len() < 60 && !icon.is_empty());
            assert_ne!(e.package, OWN_PACKAGE, "the catalog omits Twang Thang itself");
        }
        assert_eq!(CATALOG_ENTRIES[0].package, "org.decented.stampede");
        assert_eq!(CATALOG_ENTRIES[0].channel, "stampede-android-apk");
        // Pinned keys and certificates, exactly as shipped.
        assert_eq!(CATALOG_ENTRIES[0].release_pubkey, Some("b754ca04fd9c09d17b8e12394ef67544475025bc446ac0e55267588c231288a8"));
        assert_eq!(CATALOG_ENTRIES[0].cert, Some("eacd24505a50630e2a115226fe592518bc16cc2421cfc019372b58baeaf08aa9"));
        assert_eq!(CATALOG_ENTRIES[0].name, "Stampede");
        assert_eq!(CATALOG_ENTRIES[0].blurb, "Laser-eyed ostrich racing, arcade style.");
        assert_eq!(CATALOG_ENTRIES[1].package, "org.decented.gameflock");
        assert_eq!(CATALOG_ENTRIES[1].channel, "gameflock-android-apk");
        assert_eq!(CATALOG_ENTRIES[1].release_pubkey, Some("01b0f270e290f5cd48aa537392de04e4b22124c16d696de96158395a60343b0f"));
        assert_eq!(CATALOG_ENTRIES[1].cert, Some("46fd4f7a80b700cd7d951c04e38fa3344405759d53d161de3e4dd06120fb3ace"));
        assert_eq!(CATALOG_ENTRIES[1].name, "Cluster Flock");
        assert_eq!(CATALOG_ENTRIES[1].blurb, "Three-lane ostrich farm run, with ghost saboteurs.");
        assert_eq!(CATALOG_ENTRIES[2].package, "com.axenstax.game");
        assert_eq!(CATALOG_ENTRIES[2].channel, "axenstax-android-apk");
        assert_eq!(CATALOG_ENTRIES[2].release_pubkey, Some("ca43e7218d03a50e20b07f54fad58a7cf4ef9ac1a883e3a0104255a46600e502"));
        assert_eq!(CATALOG_ENTRIES[2].cert, Some("d27f95670c4c69720dc4b679b82cc54b0ad62b0e34b68a917a1e72ae88a1c642"));
        assert_eq!(CATALOG_ENTRIES[2].name, "Axe'n'Stax");
        assert_eq!(CATALOG_ENTRIES[2].blurb, "Build, mine and explore a world you own.");
        // Each game has its own release key and certificate: a shared one would let
        // one game's release stand in for another's.
        for (i, a) in CATALOG_ENTRIES.iter().enumerate() {
            for b in &CATALOG_ENTRIES[i + 1..] {
                assert_ne!(a.release_pubkey, b.release_pubkey, "{} and {} share a key", a.name, b.name);
                assert_ne!(a.cert, b.cert, "{} and {} share a certificate", a.name, b.name);
            }
        }
    }

    #[test]
    fn the_manifest_queries_name_every_catalog_package() {
        let manifest = include_str!("../android/AndroidManifest.xml");
        for e in CATALOG_ENTRIES {
            assert!(manifest.contains(&format!("<package android:name=\"{}\" />", e.package)), "{} missing from <queries>", e.package);
        }
    }

    fn shown() -> GameEntry {
        GameEntry { name: "Game", blurb: "A game.", package: "org.example.game", icon: &[], tint: 0 }
    }

    #[test]
    fn the_button_has_four_states() {
        let get = EntryStatus::Get { version: "1.0.0".into(), size: 9_800_000 };
        let update = EntryStatus::Update { version: "1.0.0".into(), size: 9_800_000 };
        assert_eq!(card_button(&get), CardButton::Get);
        assert_eq!(card_button(&update), CardButton::Update);
        assert_eq!(card_button(&EntryStatus::Open), CardButton::Open);
        for st in [EntryStatus::ComingSoon, EntryStatus::Checking, EntryStatus::CantReach, EntryStatus::NoRelease, EntryStatus::WrongKey { version: "1.0.0".into() }] {
            assert_eq!(card_button(&st), CardButton::ComingSoon, "{st:?}");
        }
        assert!(!CardButton::ComingSoon.enabled() && CardButton::Get.enabled() && CardButton::Open.enabled() && CardButton::Update.enabled());
    }

    #[test]
    fn a_card_says_what_is_going_on() {
        let get = EntryStatus::Get { version: "1.0.0".into(), size: 9_800_000 };
        let v = card_view(shown(), &get, None, false);
        assert_eq!((v.line.as_ref().map(|l| l.0.as_str()), v.label, v.enabled), (Some("v1.0.0 · 9.8 MB"), "Get", true));
        let v = card_view(shown(), &EntryStatus::Update { version: "1.1.0".into(), size: 9_800_000 }, None, false);
        assert_eq!((v.line.as_ref().map(|l| l.0.as_str()), v.label), (Some("v1.1.0 is out (9.8 MB)"), "Update"));
        // A download shows its progress and turns the button into Cancel.
        let v = card_view(shown(), &get, Some(&ApkStatus::Downloading { done: 50, total: 100 }), false);
        assert_eq!((v.line.as_ref().map(|l| l.0.as_str()), v.label, v.progress, v.enabled), (Some("Downloading… 50%"), "Cancel", Some(0.5), true));
        let v = card_view(shown(), &get, Some(&ApkStatus::Failed("nope".into())), false);
        assert_eq!(v.line, Some(("nope".to_string(), Tone::Danger)));
        let v = card_view(shown(), &get, Some(&ApkStatus::NeedsPermission), false);
        assert_eq!(v.line.map(|l| l.1), Some(Tone::Gold));
        // Installed: Open, no line.
        let v = card_view(shown(), &EntryStatus::Open, None, false);
        assert_eq!((v.label, v.line.is_none(), v.enabled), ("Open", true, true));
        // Nothing to get: Coming soon, whatever install state is left over.
        let v = card_view(shown(), &EntryStatus::NoRelease, Some(&ApkStatus::Downloading { done: 1, total: 2 }), false);
        assert_eq!((v.label, v.enabled, v.line.is_none(), v.progress), ("Coming soon", false, true, None));
        // While another game installs, this card waits (one installer).
        let v = card_view(shown(), &get, None, true);
        assert!(!v.enabled);
    }

    #[test]
    fn nothing_is_asked_without_the_network_flag() {
        let mut g = Games::new();
        g.begin(&[], false);
        assert_eq!(g.status_line(), None, "no network flag: no lookup, nothing to wait for");
    }
}
