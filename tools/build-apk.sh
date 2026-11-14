#!/usr/bin/env bash
#
# Build the Twang Thang Android APK without Gradle (adapted from Axe'n'Stax's
# tools/packaging/android/build-apk.sh, MIT).
#
# The Java is small (app/android/java): TwangActivity (NativeActivity +
# onNewIntent + permission answers) and the Bluetooth bridge (BtBridge,
# Framing). The in-app updater's Java (Updater, UpdateReceiver, ApkCheck, RedirectRule:
# download, verify, PackageInstaller) is nostr-release-kit's, compiled in from
# $KIT/android/java and tested on the host JDK with the kit's own tests and vectors;
# every other OS service is a JNI call from Rust. So the pipeline is
#   cargo-ndk -> aapt2 compile/link -> javac (+ host-JDK FramingTest, and a
#   check that BtBridge's native methods are exported by the .so) + d8 -> zip
#   in the .so and classes.dex -> zipalign -> apksigner.
#
# Usage:
#   tools/build-apk.sh                   # release profile, arm64-v8a
#   PROFILE=debug tools/build-apk.sh     # unoptimised workspace crates (slow on device)
#   ABI=x86_64 tools/build-apk.sh        # emulator
#   DIAG=1 tools/build-apk.sh            # diagnostic: unstripped .so + debuggable
#                                        # manifest, so `adb shell debuggerd -b <pid>`
#                                        # shows symbolised native stacks, and the
#                                        # debug.twang.dev knobs work. Never ship.
#                                        # Output is named ..._<abi>-diag.apk and the
#                                        # twangthang.apk symlink is left alone. With
#                                        # the release keystore it is refused unless
#                                        # ALLOW_DIAG_RELEASE_KEY=1 (a debuggable APK
#                                        # signed by the release key can be installed
#                                        # over a real copy and read by other apps).
#
# Outputs (outside the repo):
#   ${OUT:-~/.cache/twangthang-android/out}/twangthang_<version>_<abi>.apk
#   ...and a stable symlink twangthang.apk next to it (not for a DIAG build).
#
# Signing: release builds use the maintainer's keystore at
# ~/.twang-release/twangthang.keystore if it is present, otherwise a throwaway
# debug key at ~/.cache/twangthang-android/debug.keystore. APKs signed with the
# throwaway key can't update a copy signed with the release key. The release
# keystore is never committed.
#
# Environment (all optional): ANDROID_HOME (default ~/Android/Sdk),
# ANDROID_NDK_HOME (default: newest NDK), BUILD_TOOLS, PLATFORM, ABI, PROFILE,
# DIAG, ALLOW_DIAG_RELEASE_KEY, KIT (the nostr-release-kit checkout, at the revision
# app/Cargo.toml pins; default ../forgesworn/nostr-release-kit beside this repo),
# JOBS (default 4), NICE (default 10), CARGO_TARGET_DIR
# (default ~/.cache/twangthang-target), OUT, KEYSTORE.

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/.." && pwd)"
ANDROID_DIR="$REPO/app/android"
LIB=libtwang_thang.so
APP_ID=org.decented.twangthang
# nostr-release-kit: its android/java is compiled into the APK, its tests and vectors run below.
KIT="${KIT:-$REPO/../forgesworn/nostr-release-kit}"

# ── Config ──────────────────────────────────────────────────────────────────
SDK="${ANDROID_HOME:-$HOME/Android/Sdk}"
NDK="${ANDROID_NDK_HOME:-$(ls -d "$SDK"/ndk/* 2>/dev/null | sort -V | tail -1)}"
BUILD_TOOLS="${BUILD_TOOLS:-$(ls -d "$SDK"/build-tools/* 2>/dev/null | sort -V | tail -1)}"
PLATFORM="${PLATFORM:-$(ls -d "$SDK"/platforms/* 2>/dev/null | sort -V | tail -1)}"
ABI="${ABI:-arm64-v8a}"
PROFILE="${PROFILE:-release}"
JOBS="${JOBS:-4}"
NICE="${NICE:-10}"
CACHE="${XDG_CACHE_HOME:-$HOME/.cache}/twangthang-android"
OUT="${OUT:-$CACHE/out}"
RELEASE_KEYSTORE="$HOME/.twang-release/twangthang.keystore"
if [ -z "${KEYSTORE:-}" ] && [ -f "$RELEASE_KEYSTORE" ]; then KEYSTORE="$RELEASE_KEYSTORE"; fi
KEYSTORE="${KEYSTORE:-$CACHE/debug.keystore}"
DIAG="${DIAG:-0}"
# A debuggable build must not carry the release signature unless asked to: it would install
# over a real copy, and the release publisher would have to be the only thing stopping it going out.
if [ "$DIAG" = "1" ] && [ "${ALLOW_DIAG_RELEASE_KEY:-0}" != "1" ] \
    && { [ "$KEYSTORE" = "$RELEASE_KEYSTORE" ] || [ "$KEYSTORE" -ef "$RELEASE_KEYSTORE" ]; }; then
    echo "ERROR: DIAG=1 would sign a debuggable APK with the release keystore ($KEYSTORE)." >&2
    echo "       Build without it (the throwaway key is used) or set ALLOW_DIAG_RELEASE_KEY=1." >&2
    exit 1
fi
MIN_SDK="$(sed -n 's/.*minSdkVersion="\([0-9]*\)".*/\1/p' "$ANDROID_DIR/AndroidManifest.xml" | head -1)"

for tool in aapt2 zipalign apksigner; do
    [ -x "$BUILD_TOOLS/$tool" ] || { echo "ERROR: $tool not in $BUILD_TOOLS" >&2; exit 1; }
done
for tool in javac; do command -v "$tool" >/dev/null || { echo "ERROR: $tool not on PATH (a JDK is needed)" >&2; exit 1; }; done
[ -x "$BUILD_TOOLS/d8" ] || { echo "ERROR: d8 not in $BUILD_TOOLS" >&2; exit 1; }
[ -d "$KIT/android/java/dev/forgesworn/release" ] || { echo "ERROR: nostr-release-kit not found at $KIT (set KIT)" >&2; exit 1; }
# The kit's Java must come from the same revision as the Rust crate pinned in app/Cargo.toml.
KIT_REV="$(grep -o 'nostr-release-kit", rev = "[0-9a-f]*' "$REPO/app/Cargo.toml" | head -1 | grep -o '[0-9a-f]*$')"
KIT_HEAD="$(git -C "$KIT" rev-parse HEAD 2>/dev/null || true)"
[ -n "$KIT_REV" ] && [ "$KIT_HEAD" = "$KIT_REV" ] || { echo "ERROR: $KIT is at ${KIT_HEAD:-?}, app/Cargo.toml pins nostr-release-kit $KIT_REV (git -C \"$KIT\" checkout $KIT_REV)" >&2; exit 1; }
# ...and match it exactly: no uncommitted or untracked files in the parts of the kit this uses.
KIT_DIRTY="$(git -C "$KIT" status --porcelain -- android vectors tools 2>&1 || echo "git status failed")"
[ -z "$KIT_DIRTY" ] || { printf 'ERROR: %s has local changes; build only from a clean checkout of %s:\n%s\n' "$KIT" "$KIT_REV" "$KIT_DIRTY" >&2; exit 1; }
[ -f "$PLATFORM/android.jar" ] || { echo "ERROR: no android.jar in $PLATFORM" >&2; exit 1; }
[ -d "$NDK" ] || { echo "ERROR: NDK not found (set ANDROID_NDK_HOME)" >&2; exit 1; }
command -v cargo-ndk >/dev/null || { echo "ERROR: cargo-ndk missing (cargo install cargo-ndk)" >&2; exit 1; }
case "$PROFILE" in release|debug) ;; *) echo "ERROR: PROFILE must be release or debug" >&2; exit 1 ;; esac
case "$OUT" in "$REPO"|"$REPO"/*) echo "ERROR: OUT must be outside the repo (APKs are never committed)" >&2; exit 1 ;; esac

echo "ABI=$ABI PROFILE=$PROFILE JOBS=$JOBS minSdk=$MIN_SDK DIAG=$DIAG"
DEBUG_MODE=""
# TWANG_DIAG is compiled in (option_env!): only a DIAG build honours the
# debug.twang.dev render/autoplay knobs (app/src/render/perf.rs).
export TWANG_DIAG="$DIAG"
if [ "$DIAG" = "1" ]; then
    export CARGO_PROFILE_RELEASE_STRIP=false
    DEBUG_MODE="--debug-mode"
fi
echo "NDK=$(basename "$NDK") build-tools=$(basename "$BUILD_TOOLS") platform=$(basename "$PLATFORM")"

STAGE="$OUT/stage"
rm -rf "$STAGE"
mkdir -p "$STAGE/lib/$ABI"

# ── 1. Build the cdylib ─────────────────────────────────────────────────────
# -lc++abi is REQUIRED: rodio -> cpal -> oboe compiles C++, and cargo-ndk links
# libc++_static without libc++abi, so the link fails on __cxa_* symbols.
# RUSTFLAGS is set only for this command: with --target, cargo applies it to
# target artifacts only, so host (desktop) builds sharing the target dir are
# not invalidated.
echo ">>> [1/6] cargo ndk build ($PROFILE)"
export ANDROID_NDK_HOME="$NDK"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/.cache/twangthang-target}"
REL_FLAG=""
[ "$PROFILE" = "release" ] && REL_FLAG="--release"
( cd "$REPO" && RUSTFLAGS="${RUSTFLAGS:-} -Clink-arg=-lc++abi" nice -n "$NICE" \
    cargo ndk -t "$ABI" -P "$MIN_SDK" -o "$STAGE/lib_cargo" \
    build $REL_FLAG -p twang-thang --lib -j "$JOBS" )
cp "$STAGE/lib_cargo/$ABI/$LIB" "$STAGE/lib/$ABI/"
rm -rf "$STAGE/lib_cargo"
echo "    $LIB: $(du -h "$STAGE/lib/$ABI/$LIB" | cut -f1)"

# ── 2. Resources + manifest ─────────────────────────────────────────────────
# versionCode/versionName come from the workspace version (major*1e6 +
# minor*1e3 + patch), so they never drift from Cargo.toml.
VERSION="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' "$REPO/Cargo.toml" | head -1)"
[ -n "$VERSION" ] || { echo "ERROR: no [workspace.package] version in Cargo.toml" >&2; exit 1; }
IFS=. read -r V_MAJ V_MIN V_PAT <<< "$VERSION"
V_PAT="${V_PAT:-0}"
if [ "$V_MIN" -ge 1000 ] || [ "$V_PAT" -ge 1000 ]; then
    echo "ERROR: version $VERSION overflows the versionCode scheme" >&2; exit 1
fi
VERSION_CODE=$(( V_MAJ * 1000000 + V_MIN * 1000 + V_PAT ))

echo ">>> [2/6] aapt2 compile + link (versionCode=$VERSION_CODE versionName=$VERSION)"
"$BUILD_TOOLS/aapt2" compile --dir "$ANDROID_DIR/res" -o "$OUT/res.zip"
"$BUILD_TOOLS/aapt2" link \
    -I "$PLATFORM/android.jar" \
    --manifest "$ANDROID_DIR/AndroidManifest.xml" \
    -R "$OUT/res.zip" \
    --version-code "$VERSION_CODE" \
    --version-name "$VERSION" \
    -o "$OUT/unaligned.apk" \
    $DEBUG_MODE \
    --auto-add-overlay

# ── 3. Java -> classes.dex ─────────────────────────────────────────────────
# --release 11 is the lowest javac 21 accepts without a warning; d8 desugars
# for minSdk (lambdas included).
echo ">>> [3/6] javac + d8 (app/android/java + the kit's android/java -> classes.dex, minSdk=$MIN_SDK)"
mkdir -p "$STAGE/classes" "$STAGE/dex" "$STAGE/test-classes"
find "$ANDROID_DIR/java" "$KIT/android/java" -name '*.java' | sort > "$STAGE/sources.txt"
javac --release 11 -Xlint:all -d "$STAGE/classes" -cp "$PLATFORM/android.jar" @"$STAGE/sources.txt"

# Framing (pure java.io) and the kit's RedirectRule (which redirect targets an update
# download may follow) and ApkCheck (the package/certificate comparison that gates
# every install, tested against the vectors the kit's Rust mirror uses too) are
# unit-tested on the host JDK; the tests are not in the APK.
command -v java >/dev/null || { echo "ERROR: java not on PATH (a JDK is needed)" >&2; exit 1; }
javac --release 11 -Xlint:all -d "$STAGE/test-classes" \
    "$ANDROID_DIR/java/org/decented/twangthang/Framing.java" \
    "$ANDROID_DIR/test/org/decented/twangthang/FramingTest.java" \
    "$KIT/android/java/dev/forgesworn/release/ApkCheck.java" \
    "$KIT/android/test/dev/forgesworn/release/ApkCheckTest.java" \
    "$KIT/android/java/dev/forgesworn/release/RedirectRule.java" \
    "$KIT/android/test/dev/forgesworn/release/RedirectRuleTest.java"
java -cp "$STAGE/test-classes" org.decented.twangthang.FramingTest
java -cp "$STAGE/test-classes" dev.forgesworn.release.ApkCheckTest "$KIT/vectors/apk-check-vectors.tsv"
java -cp "$STAGE/test-classes" dev.forgesworn.release.RedirectRuleTest

# Every `native` method BtBridge declares must be a Java_* symbol the .so
# exports (ble_android.rs also registers them with RegisterNatives).
NM="$(ls "$NDK"/toolchains/llvm/prebuilt/*/bin/llvm-nm 2>/dev/null | head -1)"
[ -x "$NM" ] || { echo "ERROR: llvm-nm not found in the NDK" >&2; exit 1; }
"$NM" -D --defined-only "$STAGE/lib/$ABI/$LIB" | awk '{print $NF}' | grep '^Java_' | sort > "$STAGE/exported.txt"
javap -p -cp "$STAGE/classes" org.decented.twangthang.BtBridge \
    | sed -n 's/.* native [^ ]* \([A-Za-z0-9_]*\)(.*/Java_org_decented_twangthang_BtBridge_\1/p' | sort > "$STAGE/natives.txt"
[ -s "$STAGE/natives.txt" ] || { echo "ERROR: no native methods found in BtBridge" >&2; exit 1; }
MISSING="$(comm -23 "$STAGE/natives.txt" "$STAGE/exported.txt")"
[ -z "$MISSING" ] || { echo "ERROR: BtBridge natives not exported by $LIB:" >&2; echo "$MISSING" >&2; exit 1; }
# ...and the RegisterNatives table in ble_android.rs must name the same
# methods with the same descriptors.
javap -p -s -cp "$STAGE/classes" org.decented.twangthang.BtBridge \
    | awk '/ native /{n=$0; sub(/\(.*/,"",n); sub(/.* /,"",n); getline; sub(/.*descriptor: /,""); print n, $0}' \
    | sort > "$STAGE/java-sigs.txt"
sed -n 's/.*m("\([A-Za-z0-9_]*\)", "\([^"]*\)",.*/\1 \2/p' "$REPO/app/src/platform/ble_android.rs" | sort > "$STAGE/rust-sigs.txt"
if ! diff -u "$STAGE/java-sigs.txt" "$STAGE/rust-sigs.txt" >&2; then
    echo "ERROR: BtBridge native descriptors differ from ble_android.rs natives()" >&2; exit 1
fi
echo "    natives ok: $(tr '\n' ' ' < "$STAGE/natives.txt")"
D8_MODE=--release
[ "$DIAG" = "1" ] && D8_MODE=--debug
mapfile -t CLASS_FILES < <(find "$STAGE/classes" -name '*.class' | sort)
"$BUILD_TOOLS/d8" "$D8_MODE" --min-api "$MIN_SDK" --lib "$PLATFORM/android.jar" \
    --output "$STAGE/dex" "${CLASS_FILES[@]}"
[ -f "$STAGE/dex/classes.dex" ] || { echo "ERROR: d8 produced no classes.dex" >&2; exit 1; }

# ── 4. Native library + dex ─────────────────────────────────────────────────
echo ">>> [4/6] adding lib/$ABI/$LIB and classes.dex"
( cd "$STAGE" && zip -q -r "$OUT/unaligned.apk" lib )
zip -q -j "$OUT/unaligned.apk" "$STAGE/dex/classes.dex"

# ── 5. Align (16 KB pages for Android 15+ devices) ──────────────────────────
echo ">>> [5/6] zipalign"
"$BUILD_TOOLS/zipalign" -f -P 16 4 "$OUT/unaligned.apk" "$OUT/aligned.apk"

# ── 6. Sign (Twang Thang key, or a throwaway fallback) ──────────────────────
if [ ! -f "$KEYSTORE" ]; then
    echo ">>> generating throwaway debug keystore at $KEYSTORE"
    mkdir -p "$(dirname "$KEYSTORE")"
    keytool -genkeypair -keystore "$KEYSTORE" -storepass android -keypass android \
        -alias androiddebugkey -keyalg RSA -keysize 2048 -validity 10000 \
        -dname "CN=Android Debug,O=Android,C=US" >/dev/null 2>&1
fi
APK="$OUT/twangthang_${VERSION}_${ABI}.apk"
# A diagnostic build is its own file, so it can never be mistaken for (or replace) the shippable one.
[ "$DIAG" = "1" ] && APK="$OUT/twangthang_${VERSION}_${ABI}-diag.apk"
echo ">>> [6/6] apksigner ($KEYSTORE)"
"$BUILD_TOOLS/apksigner" sign \
    --ks "$KEYSTORE" --ks-pass pass:android --key-pass pass:android \
    --ks-key-alias androiddebugkey \
    --out "$APK" "$OUT/aligned.apk"

rm -f "$OUT/unaligned.apk" "$OUT/aligned.apk" "$OUT/res.zip" "$APK.idsig"
rm -rf "$STAGE"
# The stable name always points at a shippable build, never a DIAG one.
[ "$DIAG" = "1" ] || ln -sf "$(basename "$APK")" "$OUT/twangthang.apk"

echo
echo "BUILT: $APK ($(du -h "$APK" | cut -f1))"
"$BUILD_TOOLS/aapt2" dump badging "$APK" | grep -E "^(package|minSdkVersion|targetSdkVersion|application-label|native-code|uses-permission)" || true
echo
echo "  adb install -r $APK"
echo "  adb shell am start -n $APP_ID/.TwangActivity"
echo "  adb logcat -s twangthang:V release-kit:V"
