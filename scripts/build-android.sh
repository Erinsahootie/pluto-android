#!/usr/bin/env bash
# Build pluto-android-core cdylib (arm64-v8a) + debug APK.
# Toolchain locations overridable; defaults match the sandbox
# install (~/toolchains/pluto-android: jdk/ sdk/ ndk/ gradle/).
set -euo pipefail
cd "$(dirname "$0")/.."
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
if [ "${1:-}" = "--apk" ]; then
  echo "sdk.dir=$ANDROID_HOME" > local.properties
  ./gradlew assembleDebug
  ls -lh app/build/outputs/apk/debug/*.apk
fi
