#!/usr/bin/env bash
# Build the rust provider APK and the sysroot data package it reads.
#
#   bash scripts/build-android-rust-provider.sh
#
# Two artifacts, because Android draws a line between the two (§P5.7):
#
#   com.atomcode.tools.rust    APK carrying rustc / cargo / rustdoc / clippy and the
#                              compiler driver in `nativeLibraryDir` — the only
#                              executable location on the device (a data-dir binary
#                              returns 126).
#   rust-sysroot-<ver>         data package: `lib/rustlib` — the target's rlibs and
#                              metadata (~539 MB), read at compile time and never
#                              executed. The rustc launcher points the compiler at
#                              it with `--sysroot`.
#
# Where the toolchain comes from: Termux publishes rust 1.100.1 for bionic. Measured
# on that deb: `bin/rustc` is a 4.7 KB stub whose NEEDED is
# `librustc_driver-<hash>.so` (83 MB, the compiler itself), and `cargo` needs
# `libssl.so.3` / `libcrypto.so.3` / `libz.so.1` — versioned sonames, which Gradle
# silently drops from jniLibs, so `split.sh` puts them in the data tree's `libs/`.
# The dependencies (libllvm, lld, clang headers, openssl, zlib, libc++) are further
# Termux packages; `split.sh` walks DT_NEEDED so the runtime closure travels along.
#
# Usage:
#   MIRROR=...            Termux mirror (default: TUNA; upstream drops large
#                         transfers on this network)
#   ANDROID_HOME=...      SDK
#   ANDROID_NDK_HOME=...  NDK; defaults to the newest under $ANDROID_HOME/ndk
#   SKIP_APK=1            stop before the Gradle build (jniLibs + data only)
set -euo pipefail
cd "$(dirname "$0")/.."
REPO=$PWD

MIRROR=${MIRROR:-https://mirrors.tuna.tsinghua.edu.cn/termux/apt/termux-main}
CACHE=${CACHE:-$REPO/.termux-cache}
PROVIDER=$REPO/android-rust
JNI=$PROVIDER/app/src/main/jniLibs/arm64-v8a
DIST=$REPO/dist

sdk=${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$REPO/.android-sdk}}
ndk=${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:-}}
if [ -z "$ndk" ] && [ -d "$sdk/ndk" ]; then
  ndk="$sdk/ndk/$(ls "$sdk/ndk" | sort -V | tail -1)"
fi
[ -n "$ndk" ] && [ -d "$ndk" ] || { echo "error: no NDK (set ANDROID_NDK_HOME)" >&2; exit 1; }
host_tag=linux-x86_64
case "$(uname -s)" in MINGW*|MSYS*|CYGWIN*) host_tag=windows-x86_64 ;; Darwin*) host_tag=darwin-x86_64 ;; esac

echo "→ packages"
MIRROR=$MIRROR bash scripts/termux/fetch.sh "$CACHE/rust" \
  rust rust-std-aarch64-linux-android libllvm lld clang libc++ openssl zlib libandroid-execinfo

echo "→ split (executables → jniLibs, read-only → data)"
rm -rf "$CACHE/rust-split"
ANDROID_NDK_HOME=$ndk bash scripts/termux/split.sh \
  "$CACHE/rust/root" "$CACHE/rust-split/jniLibs/arm64-v8a" "$CACHE/rust-split/data" \
  scripts/termux/manifests/rust.txt

# `ar` is not guaranteed on a Windows build host (measured: command not found), so
# the control-file probe is best effort and the fallback is the version we built
# against.
version=${ATOMCODE_RUST_VERSION:-}
if [ -z "$version" ] && command -v ar >/dev/null 2>&1; then
  version=$(ar p "$CACHE/rust/debs/rust.deb" control.tar.xz 2>/dev/null |
    tar -xJO ./control 2>/dev/null | awk -F': *' '/^Version:/{print $2}' | head -1 || true)
fi
version=${version:-1.100.1}
echo "→ rust $version"

echo "→ APK jniLibs"
rm -rf "$JNI"
mkdir -p "$JNI"
cp "$CACHE"/rust-split/jniLibs/arm64-v8a/* "$JNI"/

cc="$ndk/toolchains/llvm/prebuilt/$host_tag/bin/aarch64-linux-android${API:-26}-clang"
[ -x "$cc" ] || cc="$cc.cmd"
[ -e "$cc" ] || { echo "error: no NDK clang at $cc" >&2; exit 1; }
echo "→ rustc launcher"
"$cc" -O2 scripts/termux/launcher/rustc.c -o "$JNI/librustc.so"

mkdir -p "$DIST"
data="$CACHE/rust-split/data"
cat > "$data/manifest.json" <<EOF
{
  "schema": 1,
  "name": "rust-sysroot",
  "version": "$version",
  "entry": "",
  "links": { "rust": "" }
}
EOF
bundle="$DIST/rust-sysroot-$version-arm64.tar.gz"
echo "→ data package $bundle"
tar -czf "$bundle" -C "$data" manifest.json lib libs
echo "  size   $(du -h "$bundle" | cut -f1)"
echo "  sha256 $(sha256sum "$bundle" | cut -d' ' -f1)"

if [ "${SKIP_APK:-0}" = "1" ]; then
  echo "→ SKIP_APK=1, stopping before Gradle"
  exit 0
fi

# The provider project carries no wrapper of its own: borrow the app's, so both
# halves of the build use one Gradle distribution and one dependency cache.
if [ ! -f "$PROVIDER/gradlew" ]; then
  cp "$REPO/android/gradlew" "$PROVIDER/gradlew"
  cp "$REPO/android/gradlew.bat" "$PROVIDER/gradlew.bat" 2>/dev/null || true
  cp -r "$REPO/android/gradle" "$PROVIDER/gradle"
fi
printf 'sdk.dir=%s\n' "$(cd "$sdk" && pwd)" > "$PROVIDER/local.properties"
echo "→ gradle assembleDebug"
# Gradle refuses to build when ANDROID_HOME and ANDROID_SDK_ROOT disagree (they do
# on a machine with the SDK in two places), so both point at the same SDK here.
( cd "$PROVIDER" && ANDROID_HOME=$sdk ANDROID_SDK_ROOT=$sdk ./gradlew assembleDebug )
apk=$PROVIDER/app/build/outputs/apk/debug/app-debug.apk
cp "$apk" "$DIST/rust-provider-$version-arm64.apk"
echo "→ $DIST/rust-provider-$version-arm64.apk ($(du -h "$apk" | cut -f1))"
