# Pluto Android

Android browser with a native Kotlin/Jetpack Compose shell and web
content rendered by the Pluto engine.

**Licence:** GPL-3.0-or-later · **Status:** stage 2 in progress, not
device-proven

## Overview

Pluto Android is an Android browser: native Kotlin/Jetpack Compose
chrome in Pluto colours, with web content rendered by the Pluto engine
(a from-scratch Rust browser, `infektedpc/pluto` @ 4450646, tok-js
default JS, QuickJS deopt/fallback). This project lives outside the
Pluto folder; Pluto is a dependency, never edited from here. It is not
a port of the desktop shell, and it is not yet a device-proven browser.

## Features

- Engine wired in-process over JNI (10 symbols), with a
  render-to-bitmap seam into the shell.
- Render-on-change shell: Choreographer vsync plus the core frame
  sequence, so a static page produces zero renders and failed frames
  retry with 1s backoff.
- Session history owned by the host core: entries are recorded on
  navigation commit, `replace` is honoured, and traversal goes through
  `NavigateOptions::traversal`. The shell's ‹ › buttons and system
  Back drive it.
- Kotlin/Compose shell with a URL bar, a tab strip placeholder, and a
  SurfaceView for engine frames.

## Status

Stage 2 is in progress: the engine is wired in-process, JNI is real
(10 symbols), and the host proof is green. It is **not device-proven
yet**: `assembleDebug` and the install proof run on a normal machine
(see Installation and Development).

Proven so far:

- The Android cdylib builds clean for `aarch64-linux-android`
  (42M unstripped / 30M stripped, 10 JNI symbols).
- Manifest and resources are verified with `aapt2 link` (package
  `com.erinsahootie.plutoandroid`, launchable `.MainActivity`).

Not yet proven: running on a device, tok-js JIT behaviour under
Android SELinux, and any renderer child-process model. The staged
plan is:

1. Skeleton, audit, and spike.
2. NDK build: core cdylib for `aarch64-linux-android`, engine
   in-process, one page rendered to SurfaceView via wgpu/Vulkan.
3. Input: touch scroll/tap, keyboard/IME, URL bar navigation, history.
4. Tabs, downloads, permissions; `isolatedProcess` renderer if viable.
5. Signed APK sideload on a test device; Play distribution only if
   required.

## Installation

Prerequisites: Temurin JDK 21, Android command-line tools with
platform 35 / build-tools 35, NDK r27c, and Gradle 8.9. In the sandbox
these live under `~/toolchains/pluto-android` (`jdk/`, `sdk/`, `ndk/`,
`gradle/`, ~2.9G, downloads deleted; SDK pieces were installed from
official zips because `sdkmanager` cannot tunnel through the sandbox
proxy). Override the location with `PLUTO_ANDROID_TOOLCHAIN`.

Build the arm64 core library into `jniLibs`:

```sh
scripts/build-android.sh
```

Build the core library and run `assembleDebug`:

```sh
scripts/build-android.sh --apk
```

`assembleDebug` must run on a normal development machine. The
committed `gradlew` was written manually (the sandbox kills Gradle
daemon IPC: the client connects, then EOF 9ms after dispatch, in every
variant; the daemon log stops at the greeting), and
`gradle-wrapper.jar` is not in the repository, so `./gradlew` alone
fails on a fresh machine. `scripts/build-android.sh --apk` handles
this: it uses the wrapper when the jar exists, else a system Gradle,
else fails telling you to install Gradle 8.9 or run `gradle wrapper`
once. It also preflights the NDK, generates `vendor/pluto-engine` when
missing, and verifies the APK contains the arm64 core `.so`.

## Configuration

| Name | Default | Effect |
|---|---|---|
| `PLUTO_ANDROID_TOOLCHAIN` | `~/toolchains/pluto-android` | Location of the JDK, SDK, NDK, and Gradle used by the build script |
| `VK_ICD_FILENAMES` | unset | Vulkan ICD used by the host proof (see Development) |
| `PLUTO_REQUIRE_GPU` | unset | Set to `1` so the host proof requires a GPU instead of skipping |

## Architecture

- `core/` — Rust cdylib (`pluto-android-core`) with the JNI-facing API:
  create/destroy/navigate/goBack/goForward/historyState/resize/
  touch/wheel/setScroll/scrollState/key/frameSeq/renderBitmap/
  title/currentUrl. Session history is host-owned in core. It depends
  on Pluto crates by path for now; pinning git rev 4450646 is a TODO
  once a repository exists for that dependency.
- `app/` — Kotlin/Compose shell: URL bar, tab strip placeholder, and a
  SurfaceView for engine frames. Current palette: `#2E2E2E` /
  `#434343` / `#3E88FF` / `#A1C0EB` / `#CF7DFF`.
- `AUDIT.md` — crate portability audit and Android spike results.

Known hard problems, stated plainly:

1. Renderer-per-tab process model: Pluto spawns renderer/worker child
   processes (re-exec self, seccomp/chroot on Linux). Android apps
   cannot fork/exec arbitrary children; the options are in-process
   tabs first, then `android:isolatedProcess` services. Stage 1 is
   in-process.
2. tok-js JIT W^X: Android SELinux denies execmem for apps, so JIT
   code pages likely cannot be sealed executable. The fallback chain
   already exists: tok-js interpreter, then QuickJS deopt. This needs
   measuring on device.
3. C dependencies (ring, rquickjs/QuickJS, openh264) need the Android
   NDK clang; media (cpal/openh264) may be feature-gated off first.
4. wgpu on Android uses the Vulkan backend; SurfaceView and
   ANativeWindow surface creation from Rust (ndk crate) is stage 2
   work.

One upstream blocker is worked around without touching Pluto: the
desktop `renderer_process.rs` (x86_64 seccomp) does not compile for
Android, so `scripts/prepare-vendor.py` generates
`vendor/pluto-engine` (symlinks plus an Android stub; tabs run
in-process). rquickjs needs bindgen on Android (no prebuilt bindings);
the build script wires host libclang and the NDK sysroot.

## Development

Run the host proof:

```sh
VK_ICD_FILENAMES=/opt/meta-chromium/vk_swiftshader_icd.json \
PLUTO_REQUIRE_GPU=1 cargo test --manifest-path core/Cargo.toml --features engine
```

The host proof is green at stage 2. Device proof (`assembleDebug`,
install, and on-device rendering) remains outstanding and runs on a
normal development machine, not in the sandbox.

## Documentation

- [Crate portability audit](AUDIT.md)
- [Style guide](docs/STYLE.md)

## Licence

SPDX-License-Identifier: GPL-3.0-or-later. See [LICENSE](LICENSE).
