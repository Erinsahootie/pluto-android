# Pluto Android

Android browser: native Kotlin/Jetpack Compose chrome in Pluto colours,
web content rendered by the Pluto engine (Joel's from-scratch Rust
browser, infektedpc/pluto @ 4450646, tok-js default JS, QuickJS
deopt/fallback). This project lives OUTSIDE the Pluto folder; Pluto is
a dependency, never edited from here.

Status: stage 2 in progress — engine wired in-process, JNI real
(10 symbols), render-to-bitmap seam, render-on-change shell
(Choreographer vsync + core frame sequence; static page = zero
renders, failed frames retry with 1s backoff), host proof green.
NOT device-proven yet: assembleDebug + install proof run on a
normal machine (see below).

## Layout
- `core/` — Rust cdylib (`pluto-android-core`), JNI-facing API:
  create/destroy/navigate/resize/touch/key/frameSeq/renderBitmap/
  title/currentUrl. Depends on Pluto
  crates by path for now; TODO pin git rev 4450646 once a repo exists.
- `app/` — Kotlin/Compose shell: URL bar, tab strip placeholder,
  SurfaceView for engine frames. Palette #2E2E2E / #434343 / #3E88FF /
  #A1C0EB / #CF7DFF.
- `AUDIT.md` — crate portability audit + Android spike results.

## Hard bits
1. Renderer-per-tab process model: Pluto spawns renderer/worker child
   processes (re-exec self, seccomp/chroot on Linux). Android apps
   cannot fork/exec arbitrary children; options are in-process tabs
   first, then `android:isolatedProcess` services. Stage 1 = in-process.
2. tok-js JIT W^X: Android SELinux denies execmem for apps; JIT code
   pages likely cannot be sealed executable. Fallback chain already
   exists: tok-js interpreter, then QuickJS deopt. Measure on device.
3. C dependencies (ring, rquickjs/QuickJS, openh264) need the Android
   NDK clang; media (cpal/openh264) may be feature-gated off first.
4. wgpu on Android = Vulkan backend; SurfaceView + ANativeWindow
   surface creation from Rust (ndk crate) is stage 2 work.

## Staged plan
1. Skeleton + audit + spike (this commit).
2. NDK build: core cdylib for aarch64-linux-android, engine in-process,
   render one page to SurfaceView via wgpu/Vulkan.
3. Input: touch scroll/tap, keyboard/IME, URL bar navigation, history.
4. Tabs, downloads, permissions; isolatedProcess renderer if viable.
5. Signed APK sideload on Erin's phone; Play only if she wants it.

## Build
Sandbox toolchain (2026-12-17): Temurin JDK 21, Android cmdline
tools + platform 35/build-tools 35 (manual zip install; sdkmanager
cannot tunnel through the sandbox proxy), NDK r27c, Gradle 8.9 —
under ~/toolchains/pluto-android (jdk/ sdk/ ndk/ gradle/, ~2.9G,
downloads deleted). Override with PLUTO_ANDROID_TOOLCHAIN.
- scripts/build-android.sh          # arm64 cdylib -> jniLibs
- scripts/build-android.sh --apk    # + assembleDebug
Android cdylib: builds clean for aarch64-linux-android
(42M unstripped / 30M stripped, 10 JNI symbols). One upstream
blocker worked around without touching Pluto: desktop
renderer_process.rs (x86_64 seccomp) does not compile for
Android — scripts/prepare-vendor.py generates
vendor/pluto-engine (symlinks + Android stub; tabs run
in-process). rquickjs needs bindgen on Android (no prebuilt
bindings); build script wires host libclang + NDK sysroot.
APK: gradlew committed (written manually — sandbox kills
Gradle daemon IPC: client connects, EOF 9ms after dispatch,
every variant; daemon log stops at greeting) but
gradle-wrapper.jar is NOT in the repo, so ./gradlew alone
fails on a fresh box. scripts/build-android.sh --apk handles
this: it uses the wrapper when the jar exists, else a system
gradle, else fails telling you to install Gradle 8.9 or run
'gradle wrapper' once. It also preflights the NDK, generates
vendor/pluto-engine when missing, and verifies the APK
contains the arm64 core .so. assembleDebug must run on a
normal machine / Joel's box. Manifest+resources verified
with aapt2 link (package com.erinsahootie.plutoandroid,
launchable .MainActivity). sdkmanager also cannot tunnel
the sandbox proxy; SDK pieces installed from official zips.
Host proof: VK_ICD_FILENAMES=/opt/meta-chromium/vk_swiftshader_icd.json
PLUTO_REQUIRE_GPU=1 cargo test --manifest-path core/Cargo.toml --features engine
