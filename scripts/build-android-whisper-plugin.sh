#!/usr/bin/env bash
# Build the whisper transcription plugin for Android arm64 and pack it as a bundle.
#
#   WHISPER_SRC=/path/to/whisper.cpp-1.7.4 bash scripts/build-android-whisper-plugin.sh
#   → dist/whisper-<ver>-arm64.tar.gz  (lib/libwhisper.so + model/ggml-tiny.bin + package.json)
#
# Why a library: on Android this app may not `execve` anything from its data
# directory (measured: exit 126 from the real app process), so a transcription
# engine has to be a `pluginhost` library — `dlopen` from that directory IS
# allowed. The daemon hands the recording's path in argv[1] and reads stdout as
# the transcript (`packages.rs::transcribe_audio`).
#
# The model rides inside the package: an engine without weights is a button that
# can only fail. `ggml-tiny.bin` is ~75 MB and is downloaded once.
#
# Needs: NDK r26+, cmake + ninja, and the whisper.cpp source tree. The source is
# NOT vendored (5 MB of C++ fetched on demand, like the other build inputs).
set -euo pipefail
cd "$(dirname "$0")/.."

API="${ATOMCODE_ANDROID_API:-26}"
VERSION="${ATOMCODE_WHISPER_VERSION:-1.0.0}"
MODEL_URL="https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-tiny.bin"
WHISPER_SRC="${WHISPER_SRC:-$PWD/../whisper.cpp-1.7.4}"
MODEL="${WHISPER_MODEL:-$WHISPER_SRC/models/ggml-tiny.bin}"

ndk="${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:-}}"
if [ -z "$ndk" ] && [ -n "${ANDROID_HOME:-}" ] && [ -d "$ANDROID_HOME/ndk" ]; then
  ndk="$ANDROID_HOME/ndk/$(ls "$ANDROID_HOME/ndk" | sort -V | tail -1)"
fi
[ -n "$ndk" ] && [ -d "$ndk" ] || { echo "error: Android NDK not found (set ANDROID_NDK_HOME)" >&2; exit 1; }

case "$(uname -s)" in
  MINGW*|MSYS*|CYGWIN*) HOST_TAG="windows-x86_64" ;;
  Darwin*)              HOST_TAG="darwin-x86_64" ;;
  *)                    HOST_TAG="linux-x86_64" ;;
esac
BIN="$ndk/toolchains/llvm/prebuilt/$HOST_TAG/bin"
if [ "$HOST_TAG" = "windows-x86_64" ]; then
  CC="$BIN/clang.exe"
  CXX="$BIN/clang++.exe"
else
  CC="$BIN/clang"
  CXX="$BIN/clang++"
fi
[ -x "$CXX" ] || { echo "error: missing $CXX" >&2; exit 1; }
[ -d "$WHISPER_SRC" ] || { echo "error: whisper.cpp source not found at $WHISPER_SRC (set WHISPER_SRC)" >&2; exit 1; }

echo "→ cross-compiling whisper.cpp for aarch64-linux-android$API"
BUILD="$PWD/target/whisper-android"
cmake -S "$WHISPER_SRC" -B "$BUILD" -G Ninja \
  -DCMAKE_TOOLCHAIN_FILE="$ndk/build/cmake/android.toolchain.cmake" \
  -DANDROID_ABI=arm64-v8a \
  -DANDROID_PLATFORM="android-$API" \
  -DCMAKE_BUILD_TYPE=Release \
  -DBUILD_SHARED_LIBS=OFF \
  -DWHISPER_BUILD_EXAMPLES=OFF \
  -DWHISPER_BUILD_TESTS=OFF \
  -DWHISPER_BUILD_SERVER=OFF \
  -DGGML_OPENMP=OFF \
  -DGGML_BLAS=OFF \
  -DGGML_NATIVE=OFF
cmake --build "$BUILD" --target whisper ggml -j4

OUT="dist/whisper"
rm -rf "$OUT"
mkdir -p "$OUT/lib" "$OUT/model"

echo "→ linking libwhisper.so"
"$CXX" --target="aarch64-linux-android$API" -shared -fPIC -O2 -std=c++17 \
  -I"$WHISPER_SRC/include" -I"$WHISPER_SRC/ggml/include" \
  -static-libstdc++ \
  -o "$OUT/lib/libwhisper.so" scripts/whisper-plugin/plugin.cpp \
  "$BUILD/src/libwhisper.a" "$BUILD"/ggml/src/*.a

if [ ! -s "$OUT/model/ggml-tiny.bin" ]; then
  echo "→ downloading the tiny model (~75 MB)"
  if [ -s "$MODEL" ]; then
    cp "$MODEL" "$OUT/model/ggml-tiny.bin"
  else
    curl -L --ssl-no-revoke --retry 3 --max-time 900 -o "$OUT/model/ggml-tiny.bin" "$MODEL_URL"
  fi
fi
[ -s "$OUT/model/ggml-tiny.bin" ] || { echo "error: the model did not arrive" >&2; exit 1; }

cat > "$OUT/package.json" <<JSON
{
  "name": "whisper",
  "version": "$VERSION",
  "description": "本地语音转写：whisper.cpp tiny 模型随包（pluginhost 插件，stdout 即转写结果）",
  "transcribe": true,
  "entry": "lib/libwhisper.so",
  "symbol": "plugin_main",
  "aliases": ["whisper"]
}
JSON

VERSIONED="dist/whisper-$VERSION-arm64.tar.gz"
tar -czf "$VERSIONED" -C "$OUT" .
echo "ok: $VERSIONED ($(du -h "$VERSIONED" | cut -f1))"
