# Twang Thang

A neon-space energy-band party game for Android and desktop Linux. You stretch
a band of light between two thumbs. Pull them apart for a solid line that
bounces a ball back, tilt it to aim, pinch and hold to charge a shot. Each
player defends a lane, so a ball you send into the hole drops onto everyone
else's screen. You can play solo (Arcade, Climb, practice games against bots
and the Academy lessons), nearby over Bluetooth or the local network, or
online with friends. Only online play needs a My Signet sign-in.

Twang Thang is also the first game built on the decented game kit, a set of
libraries for decentralised games that respect privacy. The rules every kit
game follows are in [docs/KIT.md](docs/KIT.md).

## What the app connects to

- **Update check (Android).** At launch, at most once every six hours, the app
  asks three public Nostr relays (`RELEASE_RELAYS` in `app/src/release.rs`) and
  the relays set in Settings for a release event signed by the pinned release
  key. Opening the More games screen asks the same relays about the other
  games in `app/src/games.rs`.
- **Downloading an update.** Only when you tap to install, the APK is fetched
  from the https Blossom addresses named in that signed release event.
- **Crash reports** stay on the device. Settings shows the last one, which you
  can copy by hand; nothing is sent (`app/src/platform/crash.rs`).
- **Playing with other people.** Nearby play uses Bluetooth or the local
  network and needs no sign-in; a signed-out player shows the others only the
  name typed on the phone and this install's game key, and anyone on the same
  Wi-Fi can join an open room. Online play, friend links and My Signet sign-in use Nostr relays.
  Signed out, the game connects to no relay for My Signet until you start a sign-in.
  [docs/KIT.md](docs/KIT.md) says what may and may not go on a relay.

## Build and test on desktop Linux

You need Rust (CI pins 1.99.1) and these packages (Debian and Ubuntu names):

```sh
sudo apt-get install pkg-config libudev-dev libasound2-dev libxkbcommon-dev \
  libwayland-dev libx11-dev libxcursor-dev libxi-dev libxrandr-dev
```

Then:

```sh
cargo test --workspace --locked
cargo run --release -p twang-thang
cargo run --release -p twang-thang -- --practice party
```

`app/src/cli.rs` lists the other flags, including headless screenshots of
every screen. The release rules (the signed release event, the update and
More games logic, the publisher) are tested in nostr-release-kit; this
repository's `cargo test` pins the values it gives that library
(`app/src/release.rs`).

A few slow measurements are marked `#[ignore]`, so the command above skips
them. Run one by name with `-- --ignored --nocapture`:

- `cargo test --locked -p twang-session --test queue -- --ignored --nocapture`
  compares how stale a remote player's field snapshots get on a starved link at
  different send queue sizes. The game keeps that queue small
  (`LOSSY_SEND_QUEUE_BYTES` in `crates/twang-session/src/net.rs`); the figures
  are in the header of `crates/twang-session/tests/queue.rs`.
- `calibrate_v`, `flawless_curve` and `diag_challenge` in
  `app/src/game/climb_eval.rs` measure the Climb's difficulty tables
  (`app/src/game/levels.rs`).

## Source dependencies

The desktop build needs no sibling checkouts. Four external repositories come in
as git dependencies, each pinned to a full revision in the manifests:

- Fray (https://github.com/forgesworn/fray): `fray-net`, `fray-relays`,
  `fray-keep` and `fray-session`, plus `fray-netlab` for tests only.
- friend-link-kit (https://github.com/forgesworn/friend-link-kit):
  `decented-invite`, used through signet-play.
- signet-play (https://github.com/forgesworn/signet-play): `decented-signet`.
- nostr-release-kit (https://github.com/forgesworn/nostr-release-kit): in-app
  updates, More games and the release publisher.

Building the APK also compiles the kit's Java, so `tools/build-apk.sh` needs a
checkout of nostr-release-kit at the pinned revision (`../forgesworn/nostr-release-kit`
by default, or set `KIT`), and refuses any other revision.

`Cargo.lock` pins the resolved dependencies. See `docs/primitives.md` for the
revisions, the rule for Fray revisions and its current exception.

## Build the APK

The APK is built without Gradle. `TwangActivity` (a NativeActivity subclass, in
`app/android/java`) loads `libtwang_thang.so`, and every Android service is a JNI
call from Rust (`app/src/platform/android.rs`). The in-app installer's Java is
nostr-release-kit's, compiled in from the kit checkout. The pipeline is
`cargo-ndk → aapt2 → javac + d8 → zipalign → apksigner` (`tools/build-apk.sh`).

You need:
- the Rust target: `rustup target add aarch64-linux-android`
- `cargo install cargo-ndk` (tested with 4.1.2)
- a JDK (`javac`) on the PATH
- an Android SDK at `~/Android/Sdk` (or set `ANDROID_HOME`) with an NDK,
  build-tools 35+ and a platform. The script uses the newest of each.
- `keytool` (any JDK) and `zip`

To build (release profile, arm64-v8a):

```sh
export CARGO_TARGET_DIR=~/.cache/twangthang-target
tools/build-apk.sh
```

The output goes to `~/.cache/twangthang-android/out/twangthang_<version>_arm64-v8a.apk`,
with a symlink `twangthang.apk` next to it. Nothing is written into the repo.

- Unless the maintainer's release keystore is present, the APK is signed with a
  **throwaway debug key**, which the script generates on first use at
  `~/.cache/twangthang-android/debug.keystore`. That key is never committed and
  is not a release identity. `KEYSTORE=` picks another keystore.
- `PROFILE=debug` builds unoptimised workspace crates. They are too slow to play on.
- `ABI=x86_64` builds for an emulator.
- `JOBS` (default 4) and `NICE` (default 10) limit how much of the machine the
  build takes.

To install and run (adb is in `~/Android/Sdk/platform-tools`):

```sh
adb install -r ~/.cache/twangthang-android/out/twangthang.apk
adb shell am start -n org.decented.twangthang/.TwangActivity
adb logcat -s twangthang:V
```

To open links in the game:

```sh
# Invite link (cold start, or while the game is running)
adb shell am start -a android.intent.action.VIEW -d 'twangthang://join#KMTRWX' org.decented.twangthang
# My Signet sign-in callback
adb shell am start -a android.intent.action.VIEW -d 'twangthang://signin' org.decented.twangthang
```

To regenerate the launcher icon (Pillow and numpy), run
`python3 tools/icon/render-icon.py --preview /tmp/icon.png`. It writes every
mipmap density into `app/android/res`.

### Forks

A build from this repository still trusts the maintainer's release key, so it
would be offered the official updates, and Android refuses to install those
over an APK signed with a different key. A fork should change the package id
(`org.decented.twangthang`) and pin its own key as `RELEASE_PUBKEY_HEX` in
`app/src/release.rs` (and `release_pubkey` in `tools/release/release.json`).

## Maintainer: releasing an update

Only the maintainer needs this section. The game updates itself over Nostr. To
ship a release:

1. **Bump the workspace version** in `Cargo.toml` (`[workspace.package] version`).
   `tools/build-apk.sh` turns it into the APK's versionCode
   (`major*1000000 + minor*1000 + patch`, so 0.1.0 is 1000, 0.2.0 is 2000). The app only
   offers a release whose versionCode is higher than the installed one, so
   forgetting the bump means nobody is offered the update.
2. **Build** with `tools/build-apk.sh`, signed with the one persistent key.
   Use the same keystore for every release: Android refuses an update signed
   with a different certificate.
3. **Dry run**, then publish. The publisher is nostr-release-kit's, run with this
   repository's `tools/release/release.json` by `tools/release/publish.sh`. It
   needs Node 22+, `aapt2` and `apksigner` from the Android build-tools, and a
   checkout of the kit at the revision `app/Cargo.toml` pins (`../forgesworn/nostr-release-kit`
   by default, or set `KIT`; run `npm ci` once in its `tools/`). The versionCode
   is derived from `--version`, as the build derives it:

```sh
tools/release/publish.sh ~/.cache/twangthang-android/out/twangthang.apk \
  --version 0.2.0 --notes "What changed" --dry-run
tools/release/publish.sh ... same arguments without --dry-run
```

The release key is `~/.twang-release/release-key.hex` (or `TWANG_RELEASE_KEY_FILE`);
create it once with `tools/release/publish.sh --init-key`, which prints only the
public half; it is pinned as `RELEASE_PUBKEY_HEX` in `app/src/release.rs` and as
`release_pubkey` in `tools/release/release.json` (a test keeps the two equal).
The publisher refuses a key that is not the pinned one, and a signing certificate
other than `expected_cert_sha256`. Extra relays and tools come from the kit's
environment names `RELEASE_KIT_RELAYS`, `RELEASE_KIT_APKSIGNER` and `RELEASE_KIT_AAPT2`
(they replace `TWANG_RELEASE_RELAYS`, `TWANG_APKSIGNER` and `TWANG_AAPT2`).

The game is also listed on Zapstore; `zapstore.yaml` is the listing that
Zapstore's `zsp` publisher reads.

### App Link verification (not yet set up)

The manifest has an `autoVerify` intent filter for `https://decented.org/twang/join`.
Android only opens those links in the game without asking once
`https://decented.org/.well-known/assetlinks.json` exists:

```json
[{
  "relation": ["delegate_permission/common.handle_all_urls"],
  "target": {
    "namespace": "android_app",
    "package_name": "org.decented.twangthang",
    "sha256_cert_fingerprints": ["<SHA-256 of the signing certificate>"]
  }
}]
```

To get the fingerprint, run `apksigner verify --print-certs <apk>`. Use the
release key's fingerprint once there is one. Until the file exists, a test
device can be told to trust the link:

```sh
adb shell pm set-app-links --package org.decented.twangthang 1 all
```

## Notes on the Android port

- **Launch links.** The activity is `org.decented.twangthang.TwangActivity`
  (`singleTask`), a NativeActivity subclass whose only job is
  `onNewIntent { super.onNewIntent(i); setIntent(i); }`.
  - The game reads `getIntent()` over JNI at start-up, on resume and about every
    250 ms while frames run. A link goes to the "Join invite?" prompt and is then
    consumed with `setData(null)`, so it is handled once.
  - Stock NativeActivity drops `onNewIntent`, which is why this class exists.
  - The class is compiled by `tools/build-apk.sh` (javac + d8) from `app/android/java`, together with the kit's `android/java`.
- **System Back** is `Screen::back` on every screen: Home quits, a match opens its pause/leave menu, a live room asks twice, everything else goes up. An invite link opens a "Join invite?" prompt over any screen (queued during a match).
- **Immersive and cutout.** Fullscreen is immersive (bars come back with a swipe),
  portrait is locked, and the game draws under the camera cutout. It pads the top
  by the cutout inset, and never by less than 32 pt.
- **Backgrounded.** The surface is dropped and rebuilt, audio is muted, and the
  event loop sleeps.

## Licence, security and contributing

- Twang Thang is MIT-licensed: see [LICENSE](LICENSE).
- Third-party notices, including the bundled fonts (SIL Open Font License), are
  in [app/NOTICE](app/NOTICE).
- To report a security problem, see [SECURITY.md](SECURITY.md).
- To contribute, see [CONTRIBUTING.md](CONTRIBUTING.md).

## Developer reference

[Starting points for developers and coding assistants](llms.txt) · Build a Rust game with touch input, local practice and privacy-conscious multiplayer invitations.
