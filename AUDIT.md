# Pluto crate audit for Android (2026-12-17, Pluto @ 4450646)

Read-only audit of ~/workspace/infektedpc/pluto. Nothing there modified;
spike build output kept outside that tree.

## Verdict
Unusually portable. Record 161/162 already split the embed surface:
`pluto-embed` (host view API: EmbedConfig/EmbedView/EmbedRenderer,
wgpu device+texture handed in by host) and `pluto-engine` (factory,
worker spawn) have NO libcosmic/iced dependency. Only `pluto-browser`
(the desktop shell) links libcosmic + rfd. Android needs a new shell
(this project), not an engine rewrite.

## Spike: cargo check --target aarch64-linux-android
Toolchain: rustc 1.100.1, target added via rustup. No Android SDK/NDK
in sandbox (no aarch64-linux-android-clang).
- pluto-html: OK
- pluto-css: OK
- pluto-layout: OK (taffy + cosmic-text)
- pluto-embed: OK (pulls pluto-paint/wgpu 28, pluto-ipc, pluto-css;
  1m51s check) — wgpu's Android/Vulkan path type-checks.
- pluto-engine: BLOCKED at C deps — cc-rs: failed to find tool
  "aarch64-linux-android-clang". Expected: ring (pluto-net), rquickjs
  QuickJS C (pluto-js), openh264 C++ (pluto-media) need NDK clang.
  This is a toolchain absence, not a code verdict.
Not proven: linking a cdylib, running on device, JIT execmem,
renderer child processes. Never claim those without device proof.

## Crate map
Portable pure-Rust: pluto-html, pluto-css, pluto-layout, pluto-ipc,
pluto-paint (wgpu), pluto-embed, pluto-net (tokio/hyper/rustls;
ring needs NDK), pluto-js (rquickjs C + tok-js static lib via tokc;
tokc must target aarch64-linux-android — Tok targets today are
x86_64/riscv64, so tok-js-on-Android needs a Tok aarch64 target or
QuickJS-first on Android), pluto-media (symphonia pure; openh264 C++,
cpal ALSA -> AAudio/Oboe; feature-gate first), pluto-engine (spawn/
seccomp/chroot in renderer_process.rs is Linux-desktop shaped).
Desktop-only, excluded: pluto-browser (libcosmic/iced/rfd),
pluto-cli, pluto-wpt, pluto-ext (wasmtime; JIT/execmem on Android
also doubtful), pluto-ext-sdk/sample.

## Minimal embeddable surface for Android
pluto-android-core -> pluto-engine + pluto-embed (+ wgpu 28 pin).
Engine brings net/js/media/ipc/paint/layout/css/html transitively.
First cut may feature-gate media + extensions off.
