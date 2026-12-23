#!/usr/bin/env bash
# Build pluto-android-core cdylib (arm64-v8a) + debug APK.
# Toolchain locations overridable; defaults match the sandbox
# install (~/toolchains/pluto-android: jdk/ sdk/ ndk/ gradle/).
# On a normal machine set JAVA_HOME / ANDROID_HOME /
# ANDROID_NDK_HOME to the real installs (or
# PLUTO_ANDROID_TOOLCHAIN to a dir with jdk/ sdk/ ndk/).
set -euo pipefail
cd "$(dirname "$0")/.."
fail() { echo "FAIL: $*" >&2; exit 1; }
TC="${PLUTO_ANDROID_TOOLCHAIN:-$HOME/toolchains/pluto-android}"
export JAVA_HOME="${JAVA_HOME:-$TC/jdk}"
export ANDROID_HOME="${ANDROID_HOME:-$TC/sdk}"
export ANDROID_SDK_ROOT="$ANDROID_HOME"
export ANDROID_NDK_HOME="${ANDROID_NDK_HOME:-$TC/ndk}"
export PATH="$HOME/.cargo/bin:$JAVA_HOME/bin:$PATH"
API=26
NDK_BIN="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin"
export CC_aarch64_linux_android="$NDK_BIN/aarch64-linux-android${API}-clang"
export CXX_aarch64_linux_android="$NDK_BIN/aarch64-linux-android${API}-clang++"
export AR_aarch64_linux_android="$NDK_BIN/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CC_aarch64_linux_android"
# rquickjs-sys bindgen needs libclang + NDK sysroot headers.
export BINDGEN_EXTRA_CLANG_ARGS="--sysroot=$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/sysroot --target=aarch64-linux-android${API}"

# --- preflight: fail with the actual missing piece, not a
# --- cryptic cargo/gradle error three steps later.
command -v cargo >/dev/null || fail "cargo not on PATH (looked in ~/.cargo/bin too)"
[ -x "$CC_aarch64_linux_android" ] || fail \
  "NDK clang not found: $CC_aarch64_linux_android (set ANDROID_NDK_HOME or PLUTO_ANDROID_TOOLCHAIN)"
# vendor/pluto-engine is generated + gitignored; a fresh clone
# does not have it. Generate it if the Pluto checkout is there.
if [ ! -f vendor/pluto-engine/Cargo.toml ]; then
  echo "vendor/pluto-engine missing; running scripts/prepare-vendor.py"
  python3 scripts/prepare-vendor.py || fail \
    "prepare-vendor failed (set PLUTO_DIR to the Pluto checkout)"
fi
# core/Cargo.toml path-deps pluto-embed from a sibling layout:
# <parent>/infektedpc/pluto/crates/pluto-embed
[ -f ../infektedpc/pluto/crates/pluto-embed/Cargo.toml ] || fail \
  "pluto-embed not found at ../infektedpc/pluto/crates/pluto-embed (sibling layout expected; see core/Cargo.toml)"
# bindgen needs host libclang.so (sandbox: llvm-23).
if [ -d /usr/lib/llvm-23/lib ]; then
  mkdir -p "$TC/libclang"
  ln -sf /usr/lib/llvm-23/lib/libclang-23.so.1 "$TC/libclang/libclang.so"
  export LIBCLANG_PATH="$TC/libclang"
fi

cargo build --manifest-path core/Cargo.toml --features engine \
  --target aarch64-linux-android --release
mkdir -p app/src/main/jniLibs/arm64-v8a
cp core/target/aarch64-linux-android/release/libpluto_android_core.so \
   app/src/main/jniLibs/arm64-v8a/
ls -lh app/src/main/jniLibs/arm64-v8a/libpluto_android_core.so
sha256sum app/src/main/jniLibs/arm64-v8a/libpluto_android_core.so
# The core cdylib links the shared C++ STL (DT_NEEDED
# libc++_shared.so); without it in the APK the app dies at
# startup with UnsatisfiedLinkError (seen on-box 2026-12-22).
# jniLibs/ is gitignored, so package it here every build
# instead of relying on a manual copy. NDK layout varies:
# $ANDROID_NDK_HOME may be the NDK root itself or the SDK
# root may carry ndk/<version>/ underneath it.
STL=""
for cand in \
  "$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/sysroot/usr/lib/aarch64-linux-android/libc++_shared.so" \
  "$ANDROID_HOME"/ndk/*/toolchains/llvm/prebuilt/linux-x86_64/sysroot/usr/lib/aarch64-linux-android/libc++_shared.so; do
  if [ -f "$cand" ]; then STL="$cand"; break; fi
done
[ -n "$STL" ] || fail \
  "libc++_shared.so (aarch64) not found under ANDROID_NDK_HOME=$ANDROID_NDK_HOME or ANDROID_HOME=$ANDROID_HOME/ndk/*"
cp "$STL" app/src/main/jniLibs/arm64-v8a/libc++_shared.so
# AGP may not strip jniLibs it did not build ("Unable to
# strip ... packaging them as they are"); strip our copy.
if [ -x "$NDK_BIN/llvm-strip" ]; then
  "$NDK_BIN/llvm-strip" --strip-unneeded \
    app/src/main/jniLibs/arm64-v8a/libc++_shared.so
fi
ls -lh app/src/main/jniLibs/arm64-v8a/libc++_shared.so

if [ "${1:-}" = "--apk" ]; then
  [ -x "$JAVA_HOME/bin/java" ] || fail \
    "java not found: $JAVA_HOME/bin/java (set JAVA_HOME or PLUTO_ANDROID_TOOLCHAIN)"
  [ -d "$ANDROID_HOME" ] || fail \
    "Android SDK not found: $ANDROID_HOME (set ANDROID_HOME)"
  echo "sdk.dir=$ANDROID_HOME" > local.properties
  # gradle-wrapper.jar is NOT in the repo (manual gradlew from
  # the sandbox, where the daemon could not generate it), so
  # ./gradlew alone ClassNotFounds on a fresh box. Prefer the
  # wrapper when the jar exists, else a system gradle.
  if [ -f gradle/wrapper/gradle-wrapper.jar ]; then
    bash ./gradlew assembleDebug
  elif command -v gradle >/dev/null; then
    echo "NOTE: gradle-wrapper.jar missing; using system gradle ($(command -v gradle))"
    gradle assembleDebug
  else
    fail "no gradle-wrapper.jar and no system gradle; install Gradle 8.9 or run 'gradle wrapper' once to regenerate the wrapper"
  fi
  APK=app/build/outputs/apk/debug/app-debug.apk
  [ -f "$APK" ] || fail "assembleDebug reported success but $APK missing"
  ls -lh "$APK"
  sha256sum "$APK"
  if command -v unzip >/dev/null; then
    for lib in libpluto_android_core.so libc++_shared.so; do
      unzip -l "$APK" | grep -q "lib/arm64-v8a/$lib" \
        || fail "APK does not contain lib/arm64-v8a/$lib"
    done
    echo "APK contains arm64 libpluto_android_core.so + libc++_shared.so"
  else
    echo "NOTE: unzip not found; skipped APK native-lib check"
  fi
fi
