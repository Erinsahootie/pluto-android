//! Android stub for Pluto's desktop renderer-process module.
//!
//! Upstream `renderer_process.rs` is Linux-desktop code: it
//! re-executes the host binary as a per-tab child and locks it
//! down with an x86_64 seccomp allow-list (`libc::SYS_open`
//! etc.), chroot and rlimits. None of that compiles for
//! aarch64-linux-android (48 errors, all in that one file),
//! and Android cannot re-exec the app binary anyway.
//!
//! Pluto Android runs tabs in-process (`HeadlessTab` /
//! `run_worker`), so the process model is stubbed: spawning a
//! renderer child fails with a clear error, which the engine
//! already handles (crash report / in-process fallback when
//! allowed). The real fix belongs upstream in Pluto —
//! `#[cfg(target_os = "android")]` around this module — and
//! needs maintainer approval; this stub keeps the Pluto
//! checkout untouched meanwhile.

use std::io;
use std::os::unix::io::RawFd;
use std::path::Path;
use std::time::Duration;

use pluto_ipc::{BrowserToRenderer, RendererToBrowser};

pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(15);
pub const TEST_HANG_ENV: &str = "PLUTO_TEST_RENDERER_HANG";

#[derive(Debug, Clone, Copy)]
pub struct RendererArgs {
    pub fd: RawFd,
    pub tab_id: u64,
    pub scripting: bool,
    pub tok_worker_helper_fd: Option<RawFd>,
}

/// Android apps are never invoked as a `--renderer` child.
pub fn parse_renderer_args_full() -> Option<RendererArgs> {
    None
}

/// Renderer-child entry point: unsupported on Android, so
/// this always reports failure instead of serving a tab.
pub fn run_renderer_child(
    _fd: RawFd,
    _tab_id: u64,
    _scripting: bool,
    _tok_worker_helper_fd: Option<RawFd>,
) -> i32 {
    eprintln!("[pluto-android] renderer child processes are not supported on Android");
    1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Closed {
    Clean,
    Killed,
}

pub struct RendererProcess {
    _private: (),
}

impl RendererProcess {
    /// Spawning a renderer child is unsupported on Android;
    /// tabs run in-process in the core instead.
    pub async fn spawn_with_engine(
        _exe: &Path,
        _envs: &[(&str, &str)],
        _tab_id: u64,
        _scripting: bool,
        _tok_workers: bool,
    ) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "renderer child processes are not supported on Android; tabs run in-process",
        ))
    }

    /// No child process exists to receive browser messages.
    pub async fn send(&mut self, _message: &BrowserToRenderer) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "no renderer child process on Android",
        ))
    }

    /// No child process exists to produce renderer messages.
    pub async fn recv(&mut self) -> io::Result<Option<RendererToBrowser>> {
        Ok(None)
    }

    /// Nothing to shut down; closing always succeeds cleanly.
    pub async fn close(self) -> Closed {
        Closed::Clean
    }

    /// Grace-period close; same no-op as `close` on Android.
    pub async fn close_with_grace(self, _grace: Duration) -> Closed {
        Closed::Clean
    }
}
