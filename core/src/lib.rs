//! Pluto Android core: JNI-facing API + in-process engine.
//!
//! Stage 2: with `--features engine`, each handle owns a tokio
//! runtime and one in-process Pluto tab (`HeadlessTab`, the
//! embed factory — Android cannot fork renderer children, so
//! tabs are in-process first; isolatedProcess later). JS is
//! QuickJS-first on Android: Tok has no aarch64 target yet, so
//! tok-js cannot be built for Android today. When Tok gains
//! aarch64, flip `js_engine` back to the Pluto default.
//!
//! Rendering is render-to-bitmap for now: the latest embed
//! `Frame` is drawn with `EmbedRenderer` into a wgpu texture
//! and read back as RGBA for the Kotlin shell to blit into its
//! SurfaceView. Direct wgpu/Vulkan surface presentation is the
//! next stage; bitmap readback is the honest, testable seam.
//!
//! Without the `engine` feature this is the stage-1 lifecycle
//! skeleton only, so the crate checks anywhere.
//!
//! How the parts link to the UI: the Kotlin shell
//! (`MainActivity.kt`) drives this crate only through
//! `PlutoNative.kt`, whose `external fun`s resolve to the
//! `jni_bridge` symbols at the bottom of this file. Those wrap
//! the `pluto_android_*` C API, which operates on `Browser`
//! handles: navigation/history/load-state feed the address bar
//! and Back/Forward/Reload buttons, `frame_seq` +
//! `render_damage` feed the SurfaceView, and touch/wheel/
//! set-scroll/key forward page input. URL normalisation and
//! session history live here so the shell stays presentation.

use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Log to Android logcat (tag `pluto`); `eprintln!` goes
/// nowhere visible on Android, which is why the 2026-12-22
/// on-device navigation failure was completely silent in
/// logcat. Off Android this is plain stderr (host tests).
#[cfg(target_os = "android")]
fn plog_impl(msg: &str) {
    use std::ffi::CString;
    #[link(name = "log")]
    extern "C" {
        fn __android_log_write(prio: i32, tag: *const c_char, text: *const c_char) -> i32;
    }
    if let (Ok(tag), Ok(text)) = (CString::new("pluto"), CString::new(msg)) {
        // ANDROID_LOG_INFO = 4.
        unsafe { __android_log_write(4, tag.as_ptr(), text.as_ptr()) };
    }
}
#[cfg(not(target_os = "android"))]
fn plog_impl(msg: &str) {
    eprintln!("pluto: {msg}");
}

macro_rules! plog {
    ($($arg:tt)*) => { crate::plog_impl(&format!($($arg)*)) };
}
#[allow(unused_imports)] // used as crate::plog! in submodules
pub(crate) use plog;

/// Route Rust panics to logcat too: an engine-thread panic
/// (e.g. HeadlessTab's temp-HOME `expect` on a device whose
/// temp dir is not app-writable) otherwise kills navigation
/// with zero evidence. Installed once, chains the old hook.
fn install_panic_log_hook() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            plog!("PANIC: {info}");
            prev(info);
        }));
    });
}

/// The scheme of `url` (lowercased), if it has one — mirror
/// of desktop Pluto's `url_scheme` (pluto-engine page.rs):
/// valid scheme syntax before the first `:`, but a colon
/// followed only by digits up to `/`/`?`/`#`/end is a port,
/// so `localhost:8080` stays a bare host instead of reading
/// as the unknown scheme `localhost` (the old Android check
/// only exempted dotted hosts, so single-label host:port
/// broke, and any explicit scheme passed through).
fn url_scheme(url: &str) -> Option<String> {
    let (candidate, rest) = url.split_once(':')?;
    if candidate.is_empty()
        || !candidate
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic())
        || !candidate
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return None;
    }
    let port_part = rest.split(['/', '?', '#']).next().unwrap_or("");
    if !port_part.is_empty() && port_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // Empty port on a host-shaped candidate (`example.com:`,
    // `localhost:/path`) is a bare host with the port left
    // blank, not the unknown scheme `example.com`. A
    // single-label candidate stays a scheme, so
    // `javascript:` / `data:` are still rejected below, and
    // `example.com://…` stays scheme-shaped too.
    if port_part.is_empty()
        && !rest.starts_with("//")
        && (candidate.contains('.') || candidate.eq_ignore_ascii_case("localhost"))
    {
        return None;
    }
    Some(candidate.to_ascii_lowercase())
}

/// Address-bar query vs host, desktop rule: no scheme, and
/// either whitespace inside or a single word with no dot
/// (`localhost` and `host:port` are hosts, not queries).
fn is_search_query(input: &str) -> bool {
    if input.is_empty() || url_scheme(input).is_some() {
        return false;
    }
    if input.contains(char::is_whitespace) {
        return true;
    }
    !input.contains(':') && !input.contains('.') && !input.eq_ignore_ascii_case("localhost")
}

/// Validate the authority (`[userinfo@]host[:port]`) of an
/// http(s) URL and return it with an empty port's colon
/// dropped (`example.com:` -> `example.com`, as browsers
/// parse it). Everything else is preserved byte-for-byte —
/// host case, userinfo, IDN — for the engine's URL parser.
/// `Err` is the user-visible reason: a missing host, a
/// whitespace/control character in the host, an
/// unterminated/unbracketed/non-IPv6 bracketed literal, or a port that
/// is not a number in 0..=65535 used to reach the engine
/// and fail there with no explanation on the status line.
/// The authority is never echoed into the error (it may
/// carry a password); the port alone is safe to name.
fn checked_authority(authority: &str) -> Result<String, String> {
    if authority.is_empty() {
        return Err("Pluto cannot open that URL — it has no host".into());
    }
    if authority.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("Pluto cannot open that URL — invalid host".into());
    }
    let hostport = authority.rsplit('@').next().unwrap_or("");
    if hostport.is_empty() {
        // `https://@/` / `https://user@/path`: userinfo with
        // nothing after the `@` is no host at all. This used
        // to pass (zero colons = plain host) and fail in the
        // engine with no reason on the status line.
        return Err("Pluto cannot open that URL — it has no host".into());
    }
    let check_port = |port: &str| -> Result<(), String> {
        if port.bytes().all(|b| b.is_ascii_digit())
            && port.parse::<u32>().is_ok_and(|p| p <= 65535)
        {
            Ok(())
        } else {
            Err(format!(
                "Pluto cannot open that URL — invalid port \"{port}\" (ports are 0-65535)"
            ))
        }
    };
    if let Some(rest) = hostport.strip_prefix('[') {
        // IPv6 literal: `[::1]`, `[::1]:8080`, `[::1]:`.
        let Some((inside, after)) = rest.split_once(']') else {
            return Err(
                "Pluto cannot open that URL — invalid host (unterminated [IPv6] literal)"
                    .into(),
            );
        };
        if inside.is_empty() {
            return Err("Pluto cannot open that URL — it has no host".into());
        }
        // Brackets alone do not make an IPv6 literal:
        // `[hello]`, `[::1::2]` and `[127.0.0.1]` used to
        // pass here and fail opaquely in the engine, the
        // exact outcome this check exists to prevent.
        // Embedded IPv4 (`[::ffff:127.0.0.1]`) parses and
        // stays valid; zone IDs (`[fe80::1%25eth0]`) do
        // not parse, matching the engine URL parser.
        if inside.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(
                "Pluto cannot open that URL — invalid host (not a valid [IPv6] literal)"
                    .into(),
            );
        }
        return match after {
            "" => Ok(authority.to_string()),
            ":" => Ok(authority[..authority.len() - 1].to_string()),
            _ => match after.strip_prefix(':') {
                Some(port) => check_port(port).map(|()| authority.to_string()),
                None => Err("Pluto cannot open that URL — invalid host".into()),
            },
        };
    }
    if hostport.contains(['[', ']']) {
        return Err("Pluto cannot open that URL — invalid host".into());
    }
    match hostport.matches(':').count() {
        0 => Ok(authority.to_string()),
        1 => {
            let (host, port) = hostport.split_once(':').unwrap();
            if host.is_empty() {
                Err("Pluto cannot open that URL — it has no host".into())
            } else if port.is_empty() {
                Ok(authority[..authority.len() - 1].to_string())
            } else {
                check_port(port).map(|()| authority.to_string())
            }
        }
        // `::1` typed bare: colons can only be an IPv6
        // literal here, and that needs brackets in a URL.
        _ => Err(
            "Pluto cannot open that URL — invalid host (wrap an IPv6 address in [brackets])"
                .into(),
        ),
    }
}

/// `scheme://` + `rest` (already past any slashes), with
/// the authority checked and the path/query/fragment tail
/// preserved exactly as typed.
fn canonical_http(scheme: &str, rest: &str) -> Result<String, String> {
    let end = rest
        .find(['/', '\\', '?', '#'])
        .unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    Ok(format!("{scheme}://{}{tail}", checked_authority(authority)?))
}

/// What the shell typed -> what the engine loads, desktop
/// parity: bare host gets https://, a query goes to the
/// default search provider (DuckDuckGo, form-encoded), and
/// only http:/https:/about:blank may navigate — anything
/// else (`javascript:`, `data:`, `file:`, …) is rejected
/// here instead of reaching the fetch layer. `Err` carries
/// the user-visible reason for the shell status line.
/// Android input is often pasted or a VIEW payload, so
/// unambiguous slash damage is repaired the way browsers
/// parse special schemes (`https:host`, `https:///host`,
/// `///host`, backslash runs) and the scheme is
/// lowercased; a malformed authority is rejected here
/// with the reason instead of failing opaquely in-engine.
fn normalize_url(input: &str) -> Result<String, String> {
    let url = input.trim();
    if url.is_empty() {
        return Ok("about:blank".into());
    }
    // Protocol-relative (`//host/path`, pasted link or VIEW
    // payload): an https host. Without this it fell through
    // to the bare-host branch as `https:////host`, and a
    // single-label host (`//localhost`) read as a search
    // query. Any run of 2+ slashes/backslashes collapses
    // (`///host` used to become `https://///host`); a run
    // with nothing after it has no host and errors instead
    // of searching for `//`. Whitespace still means a
    // query, as below.
    let slash_run = url
        .bytes()
        .take_while(|b| matches!(b, b'/' | b'\\'))
        .count();
    if slash_run >= 2 && !url.contains(char::is_whitespace) {
        return canonical_http("https", &url[slash_run..]);
    }
    if is_search_query(url) {
        // application/x-www-form-urlencoded byte set, same
        // as desktop's form_urlencoded::byte_serialize.
        let mut encoded = String::new();
        for b in url.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                    encoded.push(b as char)
                }
                b' ' => encoded.push('+'),
                _ => encoded.push_str(&format!("%{b:02X}")),
            }
        }
        return Ok(format!("https://duckduckgo.com/?q={encoded}"));
    }
    match url_scheme(url).as_deref() {
        None => canonical_http("https", url),
        Some(scheme @ ("http" | "https")) => {
            // Repair the slash run after the scheme the way
            // browsers parse special schemes: `https:host`,
            // `https:/host`, `https:///host` and backslash
            // runs all mean `https://host`. These used to
            // pass through verbatim and fail in the engine.
            let rest = url.split_once(':').map(|(_, r)| r).unwrap_or("");
            canonical_http(scheme, rest.trim_start_matches(['/', '\\']))
        }
        Some("about") if url.eq_ignore_ascii_case("about:blank") => Ok("about:blank".into()),
        Some(scheme) => {
            // `example.com:abc` / `localhost:abc` read as a
            // scheme above, but in the address bar that is a
            // host with a mistyped port — say so instead of
            // claiming `example.com:` is a URL scheme.
            let (candidate, rest) = url.split_once(':').unwrap();
            let port = rest.split(['/', '?', '#']).next().unwrap_or("");
            if (candidate.contains('.') || candidate.eq_ignore_ascii_case("localhost"))
                && !port.is_empty()
                && !rest.starts_with("//")
            {
                Err(format!(
                    "Pluto cannot open that URL — invalid port \"{port}\" (ports are 0-65535)"
                ))
            } else {
                Err(format!(
                    "Pluto cannot open {scheme}: URLs — only http:, https:, and about:blank are allowed"
                ))
            }
        }
    }
}

/// Session history, host-owned (the embed API has no
/// back/forward: the desktop shell keeps the entries and
/// traverses with `NavigateOptions::traversal`, Android does
/// the same). Entries are recorded on navigation *commit*,
/// not on the typed navigate, so redirects record their
/// final URL and link clicks / JS navigations are captured.
/// `replace` commits (`location.replace()`) overwrite the
/// current entry instead of pushing. A traversal does not
/// move `index` until its commit lands, so a failed load
/// leaves history where it was; pressing Back again before
/// the commit steps from the pending target. A traversal
/// whose load failed (or whose dispatch died) is remembered
/// in `failed_traversal`: Reload retries that URL, and the
/// retry must land on that entry again — dispatching it as
/// a fresh navigation pushed a duplicate of the target and
/// truncated the forward tail the traversal would have kept.
#[derive(Debug, Default)]
struct History {
    entries: Vec<String>,
    index: Option<usize>,
    pending: Option<usize>,
    failed_traversal: Option<usize>,
}

impl History {
    /// Cap so a long session cannot grow entries unbounded.
    const MAX_ENTRIES: usize = 100;

    fn effective(&self) -> Option<usize> {
        self.pending.or(self.index)
    }
    fn pending_url(&self) -> Option<&str> {
        self.pending
            .and_then(|p| self.entries.get(p))
            .map(String::as_str)
    }
    fn can_back(&self) -> bool {
        self.effective().is_some_and(|i| i > 0)
    }
    fn can_forward(&self) -> bool {
        self.effective()
            .is_some_and(|i| i + 1 < self.entries.len())
    }
    /// A fresh typed navigation supersedes any traversal
    /// still in flight, and any failed one Reload could
    /// have retried: the typed URL is the new target, even
    /// when it happens to equal the failed entry.
    fn fresh_navigation(&mut self) {
        self.pending = None;
        self.failed_traversal = None;
    }
    /// Unstick `pending` (renderer died, dispatch took
    /// nothing) but remember the target: Reload re-arms it
    /// via `retry_traversal`. With nothing pending, an
    /// already-remembered failure stays remembered — a
    /// crash event arriving after the failure must not
    /// disarm the retry.
    #[cfg_attr(not(feature = "engine"), allow(dead_code))]
    fn cancel_traversal(&mut self) {
        if let Some(p) = self.pending.take() {
            self.failed_traversal = Some(p);
        }
    }
    /// Reload is retrying `url`: if that is the entry a
    /// failed traversal was headed to, re-arm it as
    /// `pending` so the retry dispatches (and commits) as
    /// a traversal landing on that entry, forward tail
    /// kept. A stale index whose entry no longer matches
    /// is dropped instead of landing Reload on whatever
    /// now sits there. Entries only mutate through
    /// commit/fresh/traversal, all of which clear
    /// `failed_traversal`, so a match is the same entry.
    fn retry_traversal(&mut self, url: &str) -> bool {
        let Some(i) = self.failed_traversal.take() else {
            return false;
        };
        if self.entries.get(i).map(String::as_str) != Some(url) {
            return false;
        }
        self.pending = Some(i);
        true
    }
    /// A traversal load failed: unstick `pending`, or the
    /// next commit (a link click on the page the user never
    /// left) would be read as the traversal landing and
    /// overwrite the pending entry, keeping a forward tail
    /// that should have been truncated. Only cancel when
    /// the failed URL is still the pending target — the
    /// user may already have pressed Back again, stepping
    /// to an older entry whose load is still in flight.
    /// The failed target is remembered for Reload (see
    /// `failed_traversal`); a duplicate failure event for
    /// it finds nothing pending and leaves that intact.
    #[cfg_attr(not(feature = "engine"), allow(dead_code))]
    fn cancel_traversal_if(&mut self, url: &str) -> bool {
        let hit = self
            .pending
            .and_then(|p| self.entries.get(p))
            .map(String::as_str)
            == Some(url);
        if hit {
            self.failed_traversal = self.pending.take();
        }
        hit
    }
    fn commit(&mut self, url: &str, replace: bool) {
        if url.is_empty() {
            // Nothing landed: a traversal in flight is a
            // failed one Reload may retry, as above.
            if let Some(p) = self.pending.take() {
                self.failed_traversal = Some(p);
            }
            return;
        }
        // A real page landed, wherever it came from: any
        // remembered failed traversal is superseded (its
        // Reload retry, if that is what landed, already
        // consumed it in `retry_traversal`).
        self.failed_traversal = None;
        // ...unless the pending traversal target IS the blank
        // entry: that commit is the traversal landing.
        let pending_is_blank = self
            .pending
            .and_then(|p| self.entries.get(p))
            .map(String::as_str)
            == Some("about:blank");
        if url == "about:blank"
            && (self.entries.is_empty() || (self.pending.is_some() && !pending_is_blank))
        {
            // The tab's initial blank page is not an entry, or
            // Back from the first real page would land on it.
            // A blank commit while a traversal is pending means
            // that traversal landed on / was superseded by a
            // blank page: cancel the pending step instead of
            // leaving `effective()` stuck on a phantom position.
            // An explicit blank after real pages (typed, link,
            // location.replace) is a real entry, as on desktop:
            // it falls through to the push/replace/dedup below,
            // or Back from blank would skip the page before it.
            self.pending = None;
            return;
        }
        if let Some(p) = self.pending.take() {
            if self.entries.get(p).map(String::as_str) == Some(url) {
                self.index = Some(p);
                return;
            }
            // Traversal redirected elsewhere: the landed URL
            // replaces the target entry (what browsers do on
            // a redirect during Back/Forward); forward
            // entries past it stay reachable.
            if let Some(slot) = self.entries.get_mut(p) {
                *slot = url.to_string();
            }
            self.index = Some(p);
            return;
        }
        if replace {
            if let Some(i) = self.index {
                self.entries[i] = url.to_string();
                return;
            }
        }
        // Reload / same-URL commit: no duplicate entry, or
        // Back would appear to do nothing once.
        if self
            .index
            .and_then(|i| self.entries.get(i))
            .map(String::as_str)
            == Some(url)
        {
            return;
        }
        let keep = self.index.map_or(0, |i| i + 1);
        self.entries.truncate(keep);
        self.entries.push(url.to_string());
        if self.entries.len() > Self::MAX_ENTRIES {
            let drop = self.entries.len() - Self::MAX_ENTRIES;
            self.entries.drain(..drop);
        }
        self.index = Some(self.entries.len() - 1);
    }
    fn back(&mut self) -> Option<String> {
        let cur = self.effective()?;
        if cur == 0 {
            return None;
        }
        // A new traversal supersedes a remembered failed
        // one; Reload now targets this step instead.
        self.failed_traversal = None;
        self.pending = Some(cur - 1);
        self.entries.get(cur - 1).cloned()
    }
    fn forward(&mut self) -> Option<String> {
        let cur = self.effective()?;
        if cur + 1 >= self.entries.len() {
            return None;
        }
        self.failed_traversal = None;
        self.pending = Some(cur + 1);
        self.entries.get(cur + 1).cloned()
    }
}

/// Viewport scroll state in CSS px, mirrored from the engine
/// thread for the shell's scrollbar: offset, maximum offset
/// (content - viewport, from the newest display list), and
/// the viewport size the maximum was derived against.
#[derive(Debug, Clone, Copy, Default)]
pub struct ScrollState {
    pub x: f32,
    pub y: f32,
    pub max_x: f32,
    pub max_y: f32,
    pub viewport_w: f32,
    pub viewport_h: f32,
}

/// Load outcomes drained from the engine thread, in arrival
/// order: a commit and a failure in the same poll window must
/// apply in the order they happened (fail-then-link-click
/// truncates forward; commit-then-fail must not cancel a
/// traversal that already landed).
#[cfg_attr(not(feature = "engine"), allow(dead_code))]
enum LoadEvent {
    Commit(String, bool),
    Failed(String),
    Crashed,
}

pub struct Browser {
    url: String,
    // What Reload re-dispatches. Tracked separately from
    // `url`: poll() overwrites `url` with the last
    // *committed* URL, so after a failed typed navigation
    // `url` is still the previous page and reloading it
    // would not retry the failure. A typed navigate sets
    // this on dispatch (retry target even if the load
    // fails); a commit overwrites it (redirects and link
    // clicks reload where they landed, not where they
    // aimed). A rejected scheme never touches it, and a
    // history traversal only updates it via its commit,
    // so Reload after a failed Back reloads the page the
    // user is still on.
    reload_url: String,
    // Read via JNI title() / engine poll; dead in the
    // non-engine skeleton build.
    #[cfg_attr(not(feature = "engine"), allow(dead_code))]
    title: String,
    width: i32,
    height: i32,
    scroll: ScrollState,
    history: History,
    // Core-owned load state for the shell loading bar:
    // true from navigate/progress until commit/failure.
    // (Shell used to clear on title change, so a load
    // landing on the same title spun the bar forever.)
    loading: bool,
    load_error: String,
    frame_seq: Arc<AtomicU64>,
    #[cfg(feature = "engine")]
    engine: Option<engine::Engine>,
}

static BROWSERS: Mutex<Vec<Option<Box<Browser>>>> = Mutex::new(Vec::new());

/// Per-handle frame sequence, parallel to `BROWSERS` but under
/// its own lock: `with_browser` holds the BROWSERS lock for the
/// whole (blocking) render, so the vsync-side `frame_seq` check
/// must never queue behind it. The engine thread bumps the
/// counter on every `FrameReady`; the shell renders only when
/// it changes, so a static page costs zero renders/readbacks.
static FRAME_SEQS: Mutex<Vec<Option<Arc<AtomicU64>>>> = Mutex::new(Vec::new());

fn frame_seq_counter(handle: i64) -> Option<Arc<AtomicU64>> {
    if handle < 0 {
        return None;
    }
    FRAME_SEQS.lock().ok()?.get(handle as usize)?.clone()
}

/// Render-size sanity cap: wgpu's default max texture dimension
/// is 8192 (exceeding it is a validation panic in the engine
/// thread), and an unbounded w*h*4 is an OOM / overflow vector
/// from a bogus surface size. Real surfaces are far below this.
fn valid_render_size(width: i32, height: i32) -> bool {
    width > 0
        && height > 0
        && width <= 8192
        && height <= 8192
        && (width as i64) * (height as i64) <= 32_000_000
}

/// Viewport (CSS px) clamp for create/resize: at least 1
/// (a zero/negative surface must not leave a 0 viewport the
/// scrollbar math divides by) and at most the render cap —
/// the shell derives CSS px as surface/density, so a bogus
/// density read used to hand the engine a near-i32::MAX
/// viewport to lay out against, while only the render size
/// was capped. No real surface exceeds 8192 CSS px.
fn clamp_viewport(width: i32, height: i32) -> (i32, i32) {
    (width.clamp(1, 8192), height.clamp(1, 8192))
}

/// Shell-supplied geometry (touch/wheel/scrollbar) must be
/// finite before it reaches the engine: a NaN scroll offset
/// (scrollbar math dividing by a zero maximum) would stick
/// the page at NaN — every later scroll comparison against
/// it is false — and poison the published scrollbar state.
fn all_finite(vals: &[f32]) -> bool {
    vals.iter().all(|v| v.is_finite())
}

/// Damage-only repaint encoding: 16-byte little-endian header
/// (x, y, w, h of the dirty rect in surface px) followed by
/// that rect's RGBA8 rows. The engine's DisplayList damage is
/// the content-bounds union, not a changed region, so the
/// changed region is computed here by diffing against the
/// previous frame. Full frame when there is no previous frame
/// at this size or the damage covers >90% (region copy would
/// cost more than it saves); w=h=0 when nothing changed, so
/// the shell can skip the copy and the surface draw entirely.
/// GPU render+readback are still full-frame (the embed
/// renderer has no damage-scissor API); what this saves is
/// the JNI transfer, the bitmap copy, and the surface blit —
/// the per-frame CPU costs on the shell side.
#[cfg_attr(not(feature = "engine"), allow(dead_code))]
fn encode_damage(prev: Option<&[u8]>, cur: &[u8], width: u32, height: u32) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let full = |cur: &[u8]| {
        let mut out = Vec::with_capacity(16 + cur.len());
        for v in [0u32, 0, width, height] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(cur);
        out
    };
    let Some(prev) = prev.filter(|p| p.len() == cur.len() && cur.len() == w * h * 4) else {
        return full(cur);
    };
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0usize, 0usize);
    for y in 0..h {
        let row = y * w * 4;
        let (prow, crow) = (&prev[row..row + w * 4], &cur[row..row + w * 4]);
        if prow == crow {
            continue;
        }
        y0 = y0.min(y);
        y1 = y + 1;
        // First/last changed pixel in the row.
        let first = (0..w).find(|&x| prow[x * 4..x * 4 + 4] != crow[x * 4..x * 4 + 4]);
        let last = (0..w)
            .rev()
            .find(|&x| prow[x * 4..x * 4 + 4] != crow[x * 4..x * 4 + 4]);
        if let (Some(f), Some(l)) = (first, last) {
            x0 = x0.min(f);
            x1 = x1.max(l + 1);
        }
    }
    if y1 == 0 {
        // Identical frame: header only.
        let mut out = Vec::with_capacity(16);
        for v in [0u32; 4] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        return out;
    }
    let (dw, dh) = (x1 - x0, y1 - y0);
    if dw * dh * 10 > w * h * 9 {
        return full(cur);
    }
    let mut out = Vec::with_capacity(16 + dw * dh * 4);
    for v in [x0 as u32, y0 as u32, dw as u32, dh as u32] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for y in y0..y1 {
        let start = (y * w + x0) * 4;
        out.extend_from_slice(&cur[start..start + dw * 4]);
    }
    out
}

fn with_browser<R>(handle: i64, f: impl FnOnce(&mut Browser) -> R) -> Option<R> {
    if handle < 0 {
        return None;
    }
    let mut all = BROWSERS.lock().ok()?;
    let slot = all.get_mut(handle as usize)?;
    let browser = slot.as_mut()?;
    Some(f(browser))
}

impl Browser {
    fn new(width: i32, height: i32, frame_seq: Arc<AtomicU64>, data_dir: &str) -> Self {
        #[cfg(not(feature = "engine"))]
        let _ = data_dir;
        // Clamp both ends (see clamp_viewport); the engine
        // is spawned with these same clamped dims below.
        let (width, height) = clamp_viewport(width, height);
        Self {
            url: "about:blank".into(),
            reload_url: "about:blank".into(),
            title: String::new(),
            width,
            height,
            scroll: ScrollState {
                viewport_w: width as f32,
                viewport_h: height as f32,
                ..Default::default()
            },
            history: History::default(),
            loading: false,
            load_error: String::new(),
            #[cfg(feature = "engine")]
            engine: engine::Engine::new(width, height, frame_seq.clone(), data_dir),
            frame_seq,
        }
    }
    fn frame_seq(&self) -> u64 {
        self.frame_seq.load(Ordering::Acquire)
    }
    /// Record a load failure the engine thread did not
    /// produce (rejected scheme, dead engine). In the
    /// engine build this must write through to the shared
    /// state: `poll()` overwrites `loading`/`load_error`
    /// from there on every call, so a Browser-local error
    /// was clobbered before Kotlin's next poll could read
    /// it — rejected schemes failed silently on device.
    fn set_load_error(&mut self, reason: String) {
        self.loading = false;
        #[cfg(feature = "engine")]
        if let Some(e) = &mut self.engine {
            e.note_load_state(false, &reason);
        }
        self.load_error = reason;
    }
    /// Mirror of `set_load_error` for dispatch success:
    /// without the write-through, a poll landing before the
    /// engine thread handles the Navigate command reads the
    /// previous load's stale error/loading from shared.
    #[cfg(feature = "engine")]
    fn set_loading(&mut self) {
        self.loading = true;
        self.load_error.clear();
        if let Some(e) = &mut self.engine {
            e.note_load_state(true, "");
        }
    }
    #[cfg_attr(not(feature = "engine"), allow(dead_code))]
    fn apply_load_event(&mut self, event: LoadEvent) {
        match event {
            LoadEvent::Commit(url, replace) => {
                if !url.is_empty() {
                    self.reload_url = url.clone();
                }
                self.history.commit(&url, replace)
            }
            // Failed traversal: stay on the current entry.
            LoadEvent::Failed(url) => {
                self.history.cancel_traversal_if(&url);
            }
            // Renderer died: nothing will commit, unstick.
            LoadEvent::Crashed => self.history.cancel_traversal(),
        }
    }
    /// Typed address-bar navigation: normalize/reject
    /// first. False when rejected or no live engine took
    /// it — the shell must see that, not a fake 0.
    fn navigate(&mut self, url: &str) -> bool {
        let url = match normalize_url(url) {
            Ok(url) => url,
            Err(reason) => {
                // Rejected scheme: surface it, keep the
                // current page/history untouched.
                plog!("navigate rejected: {reason}");
                self.set_load_error(reason);
                return false;
            }
        };
        self.dispatch(url, false)
    }
    /// Dispatch an already-trusted URL verbatim (typed
    /// input after `normalize_url`, or the reload target).
    /// Reload must not re-normalize: a page the engine
    /// committed may carry a scheme typed input may not
    /// (`data:`, `blob:`) or characters normalization
    /// would read as a search query, and re-running it
    /// turned Reload of such a page into a rejection or
    /// a DuckDuckGo search for the URL itself.
    /// `traversal` re-dispatches a pending Back/Forward
    /// step (reload pressed before its commit landed, or
    /// after that step failed and `reload` re-armed it):
    /// pending is kept so the commit lands on that entry
    /// instead of pushing a duplicate and truncating the
    /// forward tail, and the engine still fires popstate.
    fn dispatch(&mut self, url: String, traversal: bool) -> bool {
        plog!("navigate handle-url={url}");
        self.url = url.clone();
        // Retry target from dispatch, so Reload after a
        // failed load retries this URL (see reload_url).
        // Clearing the old failure here too: the engine
        // path re-clears via set_loading/set_load_error,
        // but the skeleton build had no such write and a
        // rejected scheme's error stuck across later good
        // navigations in host tests.
        self.reload_url = url.clone();
        self.load_error.clear();
        // History entry lands on commit (engine build), so
        // redirects/link clicks record the final URL. The
        // skeleton build has no commits: record here so the
        // history API is exercisable in host tests.
        if !traversal {
            self.history.fresh_navigation();
        }
        #[cfg(not(feature = "engine"))]
        {
            let _ = traversal;
            self.history.commit(&url, false);
        }
        #[cfg(feature = "engine")]
        {
            let ok = match &mut self.engine {
                Some(e) if traversal => e.navigate_traversal(&url),
                Some(e) => e.navigate(&url),
                None => {
                    plog!("navigate failed: no engine");
                    false
                }
            };
            if ok {
                self.set_loading();
            } else {
                if traversal {
                    self.history.cancel_traversal();
                }
                // Dispatch failed (no/dead engine): report
                // failed, not idle — the shell otherwise
                // shows "Loaded" for a page never requested.
                self.set_load_error(
                    "Pluto engine is not running — navigation was not dispatched"
                        .into(),
                );
            }
            ok
        }
        #[cfg(not(feature = "engine"))]
        {
            true
        }
    }
    /// Reload the current page (or retry the last failed
    /// typed/traversal navigation — see `reload_url`).
    /// Polls first so a commit that landed since the
    /// shell's last poll (redirect, link click) is the
    /// target, not the stale pre-commit URL. Dispatches
    /// verbatim (see `dispatch`), so history dedups the
    /// same-URL commit (no duplicate entry, forward tail
    /// kept); when the target is a traversal still in
    /// flight, that step is re-dispatched as a traversal
    /// rather than superseded, and likewise when it is a
    /// traversal whose load already failed — the retry
    /// re-arms that entry (`retry_traversal`) instead of
    /// pushing a duplicate and truncating forward. If the
    /// re-armed dispatch itself dies, `dispatch` cancels
    /// it back into the remembered failure, so the next
    /// Reload retries the same step again. False when
    /// there is nothing to reload or no live engine took it.
    fn reload(&mut self) -> bool {
        self.poll();
        let target = self.reload_url.clone();
        if target.is_empty() {
            self.set_load_error("Nothing to reload yet".into());
            return false;
        }
        plog!("reload url={target}");
        let traversal = self.history.pending_url() == Some(target.as_str())
            || self.history.retry_traversal(&target);
        self.dispatch(target, traversal)
    }
    fn resize(&mut self, width: i32, height: i32) {
        // Viewport is CSS px (surface / density from Kotlin);
        // renderBitmap size is surface px, scale is the ratio.
        let (width, height) = clamp_viewport(width, height);
        plog!("resize viewport {width}x{height}");
        self.width = width;
        self.height = height;
        // Keep the scrollbar viewport in step now, written
        // through to shared or the next poll() would revert
        // it to the pre-resize viewport until the engine
        // thread handles the Resize command.
        self.scroll.viewport_w = width as f32;
        self.scroll.viewport_h = height as f32;
        #[cfg(feature = "engine")]
        if let Some(e) = &mut self.engine {
            e.note_viewport(width, height);
            e.resize(width, height);
        }
    }
    fn poll(&mut self) {
        #[cfg(feature = "engine")]
        {
            let mut events = Vec::new();
            if let Some(e) = &mut self.engine {
                e.poll(
                    &mut self.url,
                    &mut self.title,
                    &mut self.scroll,
                    &mut events,
                    &mut self.loading,
                    &mut self.load_error,
                );
            }
            for event in events {
                self.apply_load_event(event);
            }
        }
        #[cfg(not(feature = "engine"))]
        let _ = &self.url;
    }
    /// Traverse session history. False when there is nowhere
    /// to go (or no live engine); the shell disables its
    /// buttons / system-Back from `history_state` instead of
    /// guessing.
    fn go_history(&mut self, back: bool) -> bool {
        self.poll();
        let url = if back {
            self.history.back()
        } else {
            self.history.forward()
        };
        let Some(url) = url else {
            return false;
        };
        self.traverse(url)
    }
    fn traverse(&mut self, url: String) -> bool {
        plog!("traverse url={url}");
        self.url = url.clone();
        // Retry target from dispatch, as in `dispatch`:
        // Reload while this traversal is in flight (or
        // after it fails) must target this entry, not the
        // page being left. The commit re-sets it anyway.
        self.reload_url = url.clone();
        #[cfg(feature = "engine")]
        {
            let ok = match &mut self.engine {
                Some(e) => e.navigate_traversal(&url),
                None => false,
            };
            if !ok {
                self.history.cancel_traversal();
                self.set_load_error(
                    "Pluto engine is not running — history traversal was not dispatched"
                        .into(),
                );
            } else {
                self.set_loading();
            }
            ok
        }
        #[cfg(not(feature = "engine"))]
        {
            // Skeleton: no commit will arrive, land it now.
            self.history.commit(&url, false);
            true
        }
    }
    /// Bit 0 = can go back, bit 1 = can go forward.
    fn history_state(&mut self) -> i32 {
        self.poll();
        (self.history.can_back() as i32)
            | ((self.history.can_forward() as i32) << 1)
    }
    /// 0 idle, 1 loading, 2 failed (see load_error).
    fn load_state(&mut self) -> i32 {
        self.poll();
        if self.loading { 1 }
        else if !self.load_error.is_empty() { 2 }
        else { 0 }
    }
    fn render_rgba(&mut self, width: u32, height: u32) -> Option<Vec<u8>> {
        self.render(width, height, true)
    }
    /// Damage-encoded frame (see `encode_damage`) for the JNI
    /// shell: only the dirty rect crosses to Kotlin.
    #[cfg_attr(not(feature = "engine"), allow(dead_code))]
    fn render_damage(&mut self, width: u32, height: u32) -> Option<Vec<u8>> {
        self.render(width, height, false)
    }
    fn render(&mut self, width: u32, height: u32, full: bool) -> Option<Vec<u8>> {
        if width == 0 || height == 0 || width > 8192 || height > 8192 {
            return None;
        }
        self.poll();
        #[cfg(feature = "engine")]
        {
            self.engine.as_mut()?.render(width, height, full)
        }
        #[cfg(not(feature = "engine"))]
        {
            let _ = (width, height, full);
            None
        }
    }
}

/// Create a browser view. Returns handle >= 0, or -1 on failure.
/// # Safety: called from JNI only.
#[no_mangle]
pub extern "C" fn pluto_android_create(width: i32, height: i32) -> i64 {
    create_with_data_dir(width, height, "")
}

/// `data_dir` is the app's private files dir (Kotlin
/// `filesDir`): the engine needs an app-writable HOME/TMPDIR
/// on Android — there is no global /tmp an app may write,
/// and HeadlessTab's temp-HOME creation panics without one,
/// killing the engine thread before any navigation.
fn create_with_data_dir(width: i32, height: i32, data_dir: &str) -> i64 {
    install_panic_log_hook();
    plog!("create {width}x{height} data_dir={data_dir:?}");
    let mut all = match BROWSERS.lock() {
        Ok(g) => g,
        Err(_) => return -1,
    };
    let counter = Arc::new(AtomicU64::new(0));
    let browser = Box::new(Browser::new(width, height, counter.clone(), data_dir));
    #[cfg(feature = "engine")]
    if browser.engine.is_none() {
        plog!("create failed: engine did not start");
        return -1;
    }
    let idx = if let Some(i) = all.iter().position(|s| s.is_none()) {
        all[i] = Some(browser);
        i
    } else {
        all.push(Some(browser));
        all.len() - 1
    };
    // Set the frame-seq slot while still holding BROWSERS, so a
    // reused slot is never observable as a live browser with a
    // missing/stale seq counter. Lock order is always
    // BROWSERS -> FRAME_SEQS (destroy follows it too);
    // frame_seq_counter takes FRAME_SEQS alone and never nests
    // the other way, so this cannot deadlock.
    if let Ok(mut seqs) = FRAME_SEQS.lock() {
        if seqs.len() <= idx {
            seqs.resize_with(idx + 1, || None);
        }
        seqs[idx] = Some(counter);
    }
    idx as i64
}

/// # Safety: handle from pluto_android_create.
#[no_mangle]
pub extern "C" fn pluto_android_destroy(handle: i64) {
    if handle < 0 {
        return;
    }
    let taken = {
        let Ok(mut all) = BROWSERS.lock() else { return };
        // Same lock order as create: BROWSERS -> FRAME_SEQS.
        // Removing the seq first means vsync sees -1 (bad
        // handle) rather than a seq for a dying browser.
        if let Ok(mut seqs) = FRAME_SEQS.lock() {
            if let Some(slot) = seqs.get_mut(handle as usize) {
                *slot = None;
            }
        }
        match all.get_mut(handle as usize) {
            Some(slot) => slot.take(),
            None => None,
        }
    };
    // Drop outside the lock: Browser drop shuts down and joins
    // the engine thread, which must not block other handles'
    // navigate/resize/render behind BROWSERS. A render already
    // in flight holds BROWSERS, so destroy still waits for it
    // before taking the slot — no use-after-free.
    drop(taken);
}

/// Frame sequence for `handle`: 0 before the first frame,
/// incremented on every new frame, -1 for a bad handle. Cheap
/// and lock-light (never queues behind a render); the shell
/// polls this on vsync and renders only on change.
#[no_mangle]
pub extern "C" fn pluto_android_frame_seq(handle: i64) -> i64 {
    frame_seq_counter(handle)
        .map(|c| c.load(Ordering::Acquire) as i64)
        .unwrap_or(-1)
}

/// # Safety
/// `url` must be a valid NUL-terminated UTF-8 string, or null.
#[no_mangle]
pub unsafe extern "C" fn pluto_android_navigate(handle: i64, url: *const c_char) -> i32 {
    if url.is_null() {
        return -1;
    }
    let url = unsafe { CStr::from_ptr(url) }.to_string_lossy().into_owned();
    match with_browser(handle, |b| b.navigate(&url)) {
        Some(true) => 0,
        _ => -1,
    }
}

/// Back through session history: 0 = traversal dispatched,
/// -1 = nowhere to go / bad handle.
#[no_mangle]
pub extern "C" fn pluto_android_go_back(handle: i64) -> i32 {
    go_history(handle, true)
}

/// Forward through session history: 0 / -1 as go_back.
#[no_mangle]
pub extern "C" fn pluto_android_go_forward(handle: i64) -> i32 {
    go_history(handle, false)
}

fn go_history(handle: i64, back: bool) -> i32 {
    match with_browser(handle, |b| b.go_history(back)) {
        Some(true) => 0,
        _ => -1,
    }
}

/// Reload the current page / retry the last failed typed
/// navigation: 0 = dispatched, -1 = nothing to reload,
/// no live engine, or bad handle.
#[no_mangle]
pub extern "C" fn pluto_android_reload(handle: i64) -> i32 {
    match with_browser(handle, |b| b.reload()) {
        Some(true) => 0,
        _ => -1,
    }
}

/// History availability bitmask: bit 0 can-back, bit 1
/// can-forward; 0 on a bad handle.
#[no_mangle]
pub extern "C" fn pluto_android_history_state(handle: i64) -> i32 {
    with_browser(handle, |b| b.history_state()).unwrap_or(0)
}

/// Load state: 0 idle, 1 loading, 2 failed; 0 bad handle.
#[no_mangle]
pub extern "C" fn pluto_android_load_state(handle: i64) -> i32 {
    with_browser(handle, |b| b.load_state()).unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn pluto_android_resize(handle: i64, width: i32, height: i32) {
    let _ = with_browser(handle, |b| b.resize(width, height));
}

/// Touch: MotionEvent action 0=down 1=up 2=move 3=cancel, page coords.
/// Non-finite coords are dropped (see all_finite).
#[no_mangle]
pub extern "C" fn pluto_android_touch(handle: i64, action: i32, x: f32, y: f32) {
    if !all_finite(&[x, y]) {
        return;
    }
    let _ = with_browser(handle, |b| {
        #[cfg(feature = "engine")]
        if let Some(e) = &mut b.engine {
            e.touch(action, x, y);
        }
        #[cfg(not(feature = "engine"))]
        let _ = (b, action, x, y);
    });
}

/// Finger-drag scroll: a wheel delta in CSS px at viewport
/// coords (x, y). Goes to the worker whole (nested scroll
/// containers first); the leftover viewport delta returns as
/// ScrollViewport and moves the host scroll the renderer
/// applies. Positive dy scrolls content up (finger dragged
/// up), matching wheel-down.
#[no_mangle]
pub extern "C" fn pluto_android_wheel(handle: i64, x: f32, y: f32, dx: f32, dy: f32) {
    if !all_finite(&[x, y, dx, dy]) {
        return;
    }
    let _ = with_browser(handle, |b| {
        #[cfg(feature = "engine")]
        if let Some(e) = &mut b.engine {
            e.wheel(x, y, dx, dy);
        }
        #[cfg(not(feature = "engine"))]
        let _ = (b, x, y, dx, dy);
    });
}

/// Scrollbar drag: set the viewport scroll outright (CSS px,
/// clamped host-side to the page maximum).
#[no_mangle]
pub extern "C" fn pluto_android_set_scroll(handle: i64, x: f32, y: f32) {
    if !all_finite(&[x, y]) {
        return;
    }
    let _ = with_browser(handle, |b| {
        #[cfg(feature = "engine")]
        if let Some(e) = &mut b.engine {
            e.set_scroll(x, y);
        }
        #[cfg(not(feature = "engine"))]
        let _ = (b, x, y);
    });
}

/// Scroll state for the shell's scrollbar: writes 6 f32
/// (x, y, max_x, max_y, viewport_w, viewport_h, CSS px) to
/// `out`. Returns 6, or -1 on a bad handle / short buffer.
/// # Safety
/// `out` must be writable for `out_len` f32, or null.
#[no_mangle]
pub unsafe extern "C" fn pluto_android_scroll_state(
    handle: i64,
    out: *mut f32,
    out_len: i32,
) -> i32 {
    if out.is_null() || out_len < 6 {
        return -1;
    }
    match with_browser(handle, |b| {
        b.poll();
        b.scroll
    }) {
        Some(st) => {
            let vals = [st.x, st.y, st.max_x, st.max_y, st.viewport_w, st.viewport_h];
            unsafe { std::ptr::copy_nonoverlapping(vals.as_ptr(), out, 6) };
            6
        }
        None => -1,
    }
}

/// Key: Unicode codepoint, or -1 backspace / -2 enter.
#[no_mangle]
pub extern "C" fn pluto_android_key(handle: i64, codepoint: i32) {
    let _ = with_browser(handle, |b| {
        #[cfg(feature = "engine")]
        if let Some(e) = &mut b.engine {
            e.key(codepoint);
        }
        #[cfg(not(feature = "engine"))]
        let _ = (b, codepoint);
    });
}

/// Returns 0 if a frame is available, 1 if nothing new, -1 error.
/// Bitmap seam: see pluto_android_render_rgba. Vulkan surface
/// presentation is the next stage.
/// # Safety
/// `window` must outlive the call (currently unused).
#[no_mangle]
pub unsafe extern "C" fn pluto_android_render(handle: i64, _window: *mut c_void) -> i32 {
    with_browser(handle, |b| {
        b.poll();
        if b.frame_seq() > 0 {
            0
        } else {
            1
        }
    })
    .unwrap_or(-1)
}

/// Render latest frame as RGBA8 into `out`. Returns bytes
/// written, 0 if no frame yet, -1 on error / small buffer.
/// # Safety
/// `out` must be writable for `out_len` bytes, or null.
#[no_mangle]
pub unsafe extern "C" fn pluto_android_render_rgba(
    handle: i64,
    width: i32,
    height: i32,
    out: *mut u8,
    out_len: i32,
) -> i32 {
    if out.is_null() || out_len < 0 || !valid_render_size(width, height) {
        return -1;
    }
    let need = (width as usize) * (height as usize) * 4;
    if (out_len as usize) < need {
        return -1;
    }
    match with_browser(handle, |b| b.render_rgba(width as u32, height as u32)) {
        Some(Some(bytes)) if bytes.len() == need => {
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), out, need) };
            need as i32
        }
        Some(_) => 0,
        None => -1,
    }
}

#[cfg(feature = "engine")]
mod engine {
    //! Engine thread: HeadlessTab is !Send (its HomeGuard holds
    //! a MutexGuard), so the tab + runtime + GPU live on one
    //! dedicated thread; handles talk to it over channels.
    use pluto_embed::{
        Compositor, EmbedConfig, EmbedEvent, EmbedRenderer, EmbedView, Frame, JsEngineKind,
        NavigateOptions,
    };
    use pluto_engine::headless::HeadlessTab;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{mpsc, Arc, Mutex};
    use std::time::Duration;

    #[derive(Default)]
    pub struct Shared {
        pub url: String,
        pub title: String,
        pub scroll: crate::ScrollState,
        // Load outcomes not yet drained into the Browser's
        // session history by poll(), in arrival order.
        pub events: Vec<crate::LoadEvent>,
        pub loading: bool,
        pub load_error: String,
    }

    enum Cmd {
        // (url, traversal?) — traversal = Back/Forward, fires
        // popstate after commit in the worker.
        Navigate(String, bool),
        Resize(i32, i32),
        Touch(i32, f32, f32),
        // Finger-drag wheel: viewport coords + CSS-px delta.
        Wheel(f32, f32, f32, f32),
        // Scrollbar drag: absolute CSS-px offset.
        SetScroll(f32, f32),
        Key(i32),
        // (width, height, full-frame?, reply). Full = raw RGBA
        // for the C seam; otherwise damage-encoded for JNI.
        Render(u32, u32, bool, mpsc::Sender<Option<Vec<u8>>>),
        Shutdown,
    }

    pub struct Engine {
        tx: mpsc::Sender<Cmd>,
        shared: Arc<Mutex<Shared>>,
        join: Option<std::thread::JoinHandle<()>>,
    }

    struct Gpu {
        device: wgpu::Device,
        queue: wgpu::Queue,
        renderer: EmbedRenderer,
        // Render target + readback staging cached per size
        // (portrait/landscape pair): recreating an ~8MB
        // texture+buffer on every frame made rotation and
        // every scroll frame pay allocation + first-touch.
        targets: Vec<(u32, u32, wgpu::Texture, wgpu::Buffer)>,
    }

    impl Engine {
        pub fn new(
            width: i32,
            height: i32,
            frame_seq: Arc<AtomicU64>,
            data_dir: &str,
        ) -> Option<Self> {
            let (tx, rx) = mpsc::channel::<Cmd>();
            let shared = Arc::new(Mutex::new(Shared {
                url: "about:blank".into(),
                ..Default::default()
            }));
            let shared2 = shared.clone();
            let data_dir = data_dir.to_string();
            let join = std::thread::Builder::new()
                .name("pluto-engine".into())
                .stack_size(32 * 1024 * 1024)
                .spawn(move || {
                    // A panic here must be visible in logcat,
                    // not a silently dead navigation path.
                    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        run(rx, shared2, frame_seq, width, height, &data_dir)
                    }));
                    if r.is_err() {
                        crate::plog!("engine thread panicked; navigation is dead");
                    } else {
                        crate::plog!("engine thread exited");
                    }
                });
            match join {
                Ok(join) => Some(Self { tx, shared, join: Some(join) }),
                Err(e) => {
                    crate::plog!("engine thread spawn failed: {e}");
                    None
                }
            }
        }
        pub fn navigate(&mut self, url: &str) -> bool {
            self.send_navigate(url, false)
        }
        pub fn navigate_traversal(&mut self, url: &str) -> bool {
            self.send_navigate(url, true)
        }
        fn send_navigate(&mut self, url: &str, traversal: bool) -> bool {
            match self.tx.send(Cmd::Navigate(url.to_string(), traversal)) {
                Ok(()) => true,
                Err(_) => {
                    crate::plog!("navigate failed: engine thread gone");
                    false
                }
            }
        }
        pub fn resize(&mut self, width: i32, height: i32) {
            let _ = self.tx.send(Cmd::Resize(width, height));
        }
        pub fn touch(&mut self, action: i32, x: f32, y: f32) {
            let _ = self.tx.send(Cmd::Touch(action, x, y));
        }
        pub fn wheel(&mut self, x: f32, y: f32, dx: f32, dy: f32) {
            let _ = self.tx.send(Cmd::Wheel(x, y, dx, dy));
        }
        pub fn set_scroll(&mut self, x: f32, y: f32) {
            let _ = self.tx.send(Cmd::SetScroll(x, y));
        }
        pub fn key(&mut self, codepoint: i32) {
            let _ = self.tx.send(Cmd::Key(codepoint));
        }
        /// Write a Browser-side load state (rejected scheme,
        /// dispatch success/failure) into shared, the single
        /// source `poll` reads back — see Browser::set_load_error.
        pub fn note_viewport(&mut self, width: i32, height: i32) {
            if let Ok(mut s) = self.shared.lock() {
                s.scroll.viewport_w = width as f32;
                s.scroll.viewport_h = height as f32;
            }
        }
        pub fn note_load_state(&mut self, loading: bool, error: &str) {
            if let Ok(mut s) = self.shared.lock() {
                s.loading = loading;
                s.load_error = error.to_string();
            }
        }
        pub fn poll(
            &mut self,
            url: &mut String,
            title: &mut String,
            scroll: &mut crate::ScrollState,
            events: &mut Vec<crate::LoadEvent>,
            loading: &mut bool,
            load_error: &mut String,
        ) {
            if let Ok(mut s) = self.shared.lock() {
                if !s.url.is_empty() {
                    *url = s.url.clone();
                }
                *title = s.title.clone();
                *scroll = s.scroll;
                events.append(&mut s.events);
                *loading = s.loading;
                *load_error = s.load_error.clone();
            }
        }
        pub fn render(&mut self, width: u32, height: u32, full: bool) -> Option<Vec<u8>> {
            let (tx, rx) = mpsc::channel();
            if self.tx.send(Cmd::Render(width, height, full, tx)).is_err() {
                crate::plog!("render request failed, engine thread gone");
                return None;
            }
            match rx.recv_timeout(Duration::from_secs(30)) {
                Ok(out) => out,
                Err(e) => {
                    crate::plog!("render reply failed: {e}");
                    None
                }
            }
        }
    }

    impl Drop for Engine {
        fn drop(&mut self) {
            let _ = self.tx.send(Cmd::Shutdown);
            if let Some(j) = self.join.take() {
                let _ = j.join();
            }
        }
    }

    fn run(
        rx: mpsc::Receiver<Cmd>,
        shared: Arc<Mutex<Shared>>,
        frame_seq: Arc<AtomicU64>,
        width: i32,
        height: i32,
        data_dir: &str,
    ) {
        // Android has no app-writable global /tmp and no HOME:
        // point both at the app's private files dir BEFORE
        // HeadlessTab creates its temp HOME under temp_dir()
        // (that `expect` panicking is a silent dead engine).
        if !data_dir.is_empty() {
            let tmp = std::path::Path::new(data_dir).join("tmp");
            let home = std::path::Path::new(data_dir).join("home");
            for dir in [&tmp, &home] {
                if let Err(e) = std::fs::create_dir_all(dir) {
                    crate::plog!("create {} failed: {e}", dir.display());
                }
            }
            // SAFETY: set once at engine start, before the tab
            // (the only HOME/TMPDIR reader) spawns.
            unsafe {
                std::env::set_var("TMPDIR", &tmp);
                std::env::set_var("HOME", &home);
            }
            crate::plog!("TMPDIR={} HOME={}", tmp.display(), home.display());
        } else {
            crate::plog!("no data_dir: HOME/TMPDIR left as-is (host build?)");
        }
        let Ok(rt) = tokio::runtime::Builder::new_multi_thread().enable_all().build() else {
            crate::plog!("tokio runtime build failed, engine not started");
            return;
        };
        let config = EmbedConfig {
            width: width.max(1) as f32,
            height: height.max(1) as f32,
            visible: true,
            dark_theme: true,
            javascript: true,
            js_engine: JsEngineKind::QuickJs, // QuickJS-first: no Tok aarch64 yet
            // Kept despite clippy needless_update: upstream
            // EmbedConfig gaining a field must not break this.
            ..Default::default()
        };
        let (mut vw, mut vh) = (config.width, config.height);
        // Host-owned viewport scroll (the desktop shell's
        // pattern): the worker takes wheel deltas, nested
        // containers first, and returns the leftover as
        // ScrollViewport; this holder clamps it against the
        // newest list's maximum and the renderer applies it.
        // Before this, render always passed scroll (0,0), so
        // no drag could ever move the page.
        let mut compositor = Compositor::new();
        let mut last_wheel: Option<std::time::Instant> = None;
        // Publish scroll state for the shell's scrollbar.
        macro_rules! publish_scroll {
            () => {{
                let (sx, sy) = compositor.scroll();
                let (mx, my) = compositor.max_scroll();
                if let Ok(mut s) = shared.lock() {
                    s.scroll = crate::ScrollState {
                        // Never publish a non-finite offset:
                        // it poisons the shell's scrollbar
                        // math the same way a NaN input would.
                        x: if sx.is_finite() { sx } else { 0.0 },
                        y: if sy.is_finite() { sy } else { 0.0 },
                        // Unbounded until a list lands; the
                        // shell must not draw a thumb for it.
                        max_x: if mx.is_finite() { mx } else { 0.0 },
                        max_y: if my.is_finite() { my } else { 0.0 },
                        viewport_w: vw,
                        viewport_h: vh,
                    };
                }
            }};
        }
        publish_scroll!();
        crate::plog!("spawning HeadlessTab {width}x{height}");
        let mut tab = rt.block_on(async { HeadlessTab::spawn_with_config(config) });
        crate::plog!("HeadlessTab spawned");
        let mut frame: Option<Frame> = None;
        let mut gpu: Option<Gpu> = None;
        // Previous rendered RGBA (w, h, bytes) for damage diff.
        let mut prev_rgba: Option<(u32, u32, Vec<u8>)> = None;
        let mut dead_logged = false;
        // A non-Resize command pulled while coalescing queued
        // resizes; processed next iteration, order preserved.
        let mut pending: Option<Cmd> = None;
        loop {
            // Drain engine events.
            rt.block_on(async {
                loop {
                    match tokio::time::timeout(Duration::from_millis(1), tab.next_embed_event()).await {
                        Ok(Some(event)) => match event {
                            EmbedEvent::FrameReady(f) => {
                                // New list = new scroll maximum;
                                // submit re-clamps the offset.
                                compositor.submit(
                                    f.epoch,
                                    f.display.clone(),
                                    f.resources.clone(),
                                );
                                publish_scroll!();
                                let seq = frame_seq.fetch_add(1, Ordering::Release) + 1;
                                if seq <= 3 {
                                    crate::plog!("frame ready seq={seq} epoch={}", f.epoch);
                                }
                                frame = Some(f);
                            }
                            EmbedEvent::NavigationCommitted {
                                url, status, replace,
                            } => {
                                crate::plog!(
                                    "committed {url} ({status}) replace={replace}");
                                if let Ok(mut s) = shared.lock() {
                                    s.events.push(crate::LoadEvent::Commit(
                                        url.clone(), replace));
                                    s.url = url;
                                    s.loading = false;
                                    s.load_error.clear();
                                }
                            }
                            EmbedEvent::TitleChanged { title } => {
                                crate::plog!("title {title:?}");
                                if let Ok(mut s) = shared.lock() {
                                    s.title = title;
                                }
                            }
                            EmbedEvent::LoadProgress { received, total } => {
                                // Page-initiated loads (link
                                // clicks) have no Navigate cmd;
                                // progress is their start signal.
                                // A final received==total event
                                // must not re-arm the bar after
                                // the commit cleared it.
                                if total.is_none_or(|t| received < t) {
                                    if let Ok(mut s) = shared.lock() {
                                        s.loading = true;
                                    }
                                }
                            }
                            EmbedEvent::LoadFailed { url, reason } => {
                                crate::plog!("load failed {url}: {reason}");
                                if let Ok(mut s) = shared.lock() {
                                    // Drain cancels a pending
                                    // traversal to this URL.
                                    s.events.push(crate::LoadEvent::Failed(url));
                                    s.loading = false;
                                    s.load_error = reason;
                                }
                            }
                            EmbedEvent::Crashed { reason } => {
                                crate::plog!("renderer crashed: {reason}");
                                if let Ok(mut s) = shared.lock() {
                                    s.events.push(crate::LoadEvent::Crashed);
                                    s.loading = false;
                                    s.load_error = reason;
                                }
                            }
                            EmbedEvent::ScrollViewport { dx, dy }
                                if crate::all_finite(&[dx, dy]) =>
                            {
                                let before = compositor.scroll();
                                compositor.scroll_by(dx, dy);
                                if compositor.scroll() != before {
                                    publish_scroll!();
                                    // Same list, new offset: bump
                                    // the seq so the shell fetches
                                    // a re-render at the new scroll.
                                    frame_seq.fetch_add(1, Ordering::Release);
                                }
                            }
                            _ => {}
                        },
                        Ok(None) => {
                            if !dead_logged {
                                dead_logged = true;
                                crate::plog!("engine event channel closed: tab is dead");
                            }
                            break;
                        }
                        Err(_) => break,
                    }
                }
            });
            let cmd = match pending.take() {
                Some(c) => Ok(c),
                None => rx.recv_timeout(Duration::from_millis(10)),
            };
            match cmd {
                Ok(Cmd::Navigate(url, traversal)) => {
                    crate::plog!("engine navigate {url} traversal={traversal}");
                    compositor.reset_scroll();
                    publish_scroll!();
                    if let Ok(mut s) = shared.lock() {
                        s.loading = true;
                        s.load_error.clear();
                    }
                    EmbedView::navigate_with(
                        &mut tab,
                        &url,
                        NavigateOptions {
                            traversal,
                            ..Default::default()
                        },
                    );
                }
                Ok(Cmd::Resize(mut w, mut h)) => {
                    // Coalesce resizes already queued behind
                    // this one (rotation bursts): only the
                    // last size is worth a full re-layout.
                    while let Ok(next) = rx.try_recv() {
                        match next {
                            Cmd::Resize(nw, nh) => {
                                w = nw;
                                h = nh;
                            }
                            other => {
                                pending = Some(other);
                                break;
                            }
                        }
                    }
                    let (nw, nh) = (w.max(1) as f32, h.max(1) as f32);
                    if nw == vw && nh == vh {
                        crate::plog!("resize {nw}x{nh} unchanged, skipped");
                    } else {
                        vw = nw;
                        vh = nh;
                        publish_scroll!();
                        let t = std::time::Instant::now();
                        EmbedView::resize(&mut tab, vw, vh);
                        crate::plog!(
                            "resize {vw}x{vh} dispatched in {}ms",
                            t.elapsed().as_millis()
                        );
                    }
                }
                Ok(Cmd::Touch(action, x, y)) => {
                    use pluto_embed::{InputEvent, Modifiers, PointerKind};
                    let kind = match action {
                        0 => PointerKind::Down,
                        // 1=up, 3=cancel: both release the
                        // pointer, else a cancelled gesture
                        // leaves it stuck down in the engine.
                        1 | 3 => PointerKind::Up,
                        2 => PointerKind::Move,
                        _ => continue,
                    };
                    // Viewport -> page coords: the worker
                    // hit-tests against its layout tree, so
                    // add the host scroll offset (desktop
                    // page_coords does the same).
                    let (sx, sy) = compositor.scroll();
                    EmbedView::input(&mut tab, InputEvent::Pointer {
                        kind, x: x + sx, y: y + sy,
                        button: if kind == PointerKind::Move { None } else { Some(0) },
                        buttons: if kind == PointerKind::Up { 0 } else { 1 },
                        modifiers: Modifiers { shift: false, ctrl: false, alt: false, meta: false },
                        timestamp_ms: 0,
                        pointer_id: 1,
                    });
                }
                Ok(Cmd::Wheel(x, y, dx, dy)) => {
                    use pluto_embed::{DeltaMode, InputEvent, Modifiers, WheelPhase};
                    // Gesture phase from idle gap, like the
                    // desktop shell: >200ms begins a gesture.
                    let now = std::time::Instant::now();
                    let phase = match last_wheel {
                        Some(last)
                            if now.duration_since(last)
                                < std::time::Duration::from_millis(200) =>
                        {
                            WheelPhase::Changed
                        }
                        _ => WheelPhase::Began,
                    };
                    last_wheel = Some(now);
                    let (sx, sy) = compositor.scroll();
                    EmbedView::input(&mut tab, InputEvent::Wheel {
                        x: x + sx,
                        y: y + sy,
                        dx,
                        dy,
                        delta_mode: DeltaMode::Pixel,
                        phase,
                        modifiers: Modifiers {
                            shift: false,
                            ctrl: false,
                            alt: false,
                            meta: false,
                        },
                        timestamp_ms: 0,
                    });
                }
                Ok(Cmd::SetScroll(x, y)) => {
                    // Scrollbar drag: host offset moves now,
                    // worker mirror follows so fixed/sticky
                    // layout and window.scrollY agree.
                    let before = compositor.scroll();
                    compositor.set_scroll(x, y);
                    let (sx, sy) = compositor.scroll();
                    if (sx, sy) != before {
                        EmbedView::set_scroll(&mut tab, sx, sy);
                        publish_scroll!();
                        frame_seq.fetch_add(1, Ordering::Release);
                        crate::plog!(
                            "scrollbar set_scroll {sx:.0},{sy:.0} max {:?}",
                            compositor.max_scroll()
                        );
                    }
                }
                Ok(Cmd::Key(codepoint)) => {
                    use pluto_embed::{InputEvent, Modifiers};
                    let key = match codepoint {
                        -1 => "Backspace".to_string(),
                        -2 => "Enter".to_string(),
                        c if c > 0 => match char::from_u32(c as u32) {
                            Some(ch) => ch.to_string(),
                            None => continue,
                        },
                        _ => continue,
                    };
                    for pressed in [true, false] {
                        EmbedView::input(&mut tab, InputEvent::Key {
                            key: key.clone(),
                            code: key.clone(),
                            pressed,
                            repeat: false,
                            modifiers: Modifiers { shift: false, ctrl: false, alt: false, meta: false },
                            timestamp_ms: 0,
                        });
                    }
                }
                Ok(Cmd::Render(w, h, full, reply)) => {
                    let scroll = compositor.scroll();
                    let out = frame.clone().and_then(|f| {
                        render_frame(&rt, &mut gpu, &f, (vw, vh), scroll, w, h)
                    });
                    let out = out.map(|rgba| {
                        let encoded = if full {
                            rgba.clone()
                        } else {
                            let prev = prev_rgba
                                .as_ref()
                                .filter(|(pw, ph, _)| *pw == w && *ph == h)
                                .map(|(_, _, bytes)| bytes.as_slice());
                            let enc = crate::encode_damage(prev, &rgba, w, h);
                            let dw = u32::from_le_bytes(
                                enc[8..12].try_into().unwrap_or([0; 4]));
                            let dh = u32::from_le_bytes(
                                enc[12..16].try_into().unwrap_or([0; 4]));
                            crate::plog!(
                                "damage {dw}x{dh} of {w}x{h} ({} bytes vs {})",
                                enc.len(),
                                rgba.len()
                            );
                            enc
                        };
                        prev_rgba = Some((w, h, rgba));
                        encoded
                    });
                    let _ = reply.send(out);
                }
                Ok(Cmd::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
        rt.block_on(tab.shutdown());
    }

    fn render_frame(
        rt: &tokio::runtime::Runtime,
        gpu: &mut Option<Gpu>,
        frame: &Frame,
        viewport: (f32, f32),
        scroll: (f32, f32),
        width: u32,
        height: u32,
    ) -> Option<Vec<u8>> {
        if gpu.is_none() {
            let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
                backends: wgpu::Backends::all(),
                ..Default::default()
            });
            let adapter = rt.block_on(async {
                instance.request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::LowPower,
                    compatible_surface: None,
                    force_fallback_adapter: false,
                }).await
            });
            let adapter = match adapter {
                Ok(a) => a,
                Err(e) => {
                    crate::plog!("wgpu adapter request failed: {e}");
                    return None;
                }
            };
            let device_queue = rt.block_on(async {
                adapter.request_device(&wgpu::DeviceDescriptor {
                    label: Some("pluto-android-core"),
                    required_features: wgpu::Features::empty(),
                    required_limits: wgpu::Limits::default(),
                    memory_hints: wgpu::MemoryHints::Performance,
                    trace: wgpu::Trace::Off,
                    experimental_features: wgpu::ExperimentalFeatures::disabled(),
                }).await
            });
            let (device, queue) = match device_queue {
                Ok(dq) => dq,
                Err(e) => {
                    crate::plog!("wgpu device request failed: {e}");
                    return None;
                }
            };
            let renderer = EmbedRenderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
            *gpu = Some(Gpu { device, queue, renderer, targets: Vec::new() });
        }
        let gpu = gpu.as_mut()?;
        let padded_row = (width * 4).div_ceil(256) * 256;
        let idx = match gpu.targets.iter().position(|(w, h, _, _)| {
            *w == width && *h == height
        }) {
            Some(i) => i,
            None => {
                let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("pluto-android frame"),
                    size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                });
                let staging = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("pluto-android readback"),
                    size: (padded_row * height) as u64,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                // Keep at most the portrait/landscape pair.
                if gpu.targets.len() >= 2 {
                    gpu.targets.remove(0);
                }
                gpu.targets.push((width, height, texture, staging));
                gpu.targets.len() - 1
            }
        };
        let texture = &gpu.targets[idx].2;
        let staging = &gpu.targets[idx].3;
        let target = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("pluto-android encoder"),
        });
        gpu.renderer.render(
            &gpu.device, &gpu.queue, &mut encoder, &target, frame,
            viewport, scroll, (0, 0, width, height),
            width as f32 / viewport.0.max(1.0),
        );
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        gpu.queue.submit([encoder.finish()]);
        let (tx, rx) = mpsc::channel();
        staging.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        if let Err(e) = gpu.device.poll(wgpu::PollType::wait_indefinitely()) {
            crate::plog!("wgpu device poll failed: {e:?}");
            return None;
        }
        match rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                crate::plog!("readback buffer map failed: {e:?}");
                return None;
            }
            Err(e) => {
                crate::plog!("readback map reply lost: {e}");
                return None;
            }
        }
        let mapped = staging.slice(..).get_mapped_range();
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for row in 0..height as usize {
            let start = row * padded_row as usize;
            rgba.extend_from_slice(&mapped[start..start + (width * 4) as usize]);
        }
        drop(mapped);
        staging.unmap();
        Some(rgba)
    }
}


#[cfg(feature = "engine")]
mod jni_bridge {
    //! Real JNI symbols for PlutoNative (stage 1 exported only
    //! C names, which Kotlin `external fun` never resolves).
    //! Each symbol is a thin marshalling wrapper over the
    //! `pluto_android_*` C API / `Browser` method of the same
    //! name; the UI contract for each is documented on the
    //! matching `external fun` in `PlutoNative.kt`.
    use super::*;
    use jni::objects::{JClass, JString};
    use jni::sys::{jbyteArray, jint, jlong, jstring};
    use jni::JNIEnv;

    #[no_mangle]
    pub extern "system" fn Java_com_erinsahootie_plutoandroid_PlutoNative_create(
        mut env: JNIEnv, _class: JClass, width: jint, height: jint, data_dir: JString,
    ) -> jlong {
        let data_dir: String = match env.get_string(&data_dir) {
            Ok(s) => s.into(),
            Err(e) => {
                crate::plog!("create: bad data_dir string: {e}");
                String::new()
            }
        };
        create_with_data_dir(width, height, &data_dir)
    }
    #[no_mangle]
    pub extern "system" fn Java_com_erinsahootie_plutoandroid_PlutoNative_destroy(
        _env: JNIEnv, _class: JClass, handle: jlong,
    ) {
        pluto_android_destroy(handle)
    }
    #[no_mangle]
    pub extern "system" fn Java_com_erinsahootie_plutoandroid_PlutoNative_navigate(
        mut env: JNIEnv, _class: JClass, handle: jlong, url: JString,
    ) -> jint {
        let Ok(url) = env.get_string(&url) else {
            crate::plog!("navigate: bad url string");
            return -1;
        };
        let url: String = url.into();
        match with_browser(handle, |b| b.navigate(&url)) {
            Some(true) => 0,
            _ => {
                crate::plog!("navigate failed handle={handle} url={url}");
                -1
            }
        }
    }
    #[no_mangle]
    pub extern "system" fn Java_com_erinsahootie_plutoandroid_PlutoNative_goBack(
        _env: JNIEnv, _class: JClass, handle: jlong,
    ) -> jint {
        pluto_android_go_back(handle)
    }
    #[no_mangle]
    pub extern "system" fn Java_com_erinsahootie_plutoandroid_PlutoNative_goForward(
        _env: JNIEnv, _class: JClass, handle: jlong,
    ) -> jint {
        pluto_android_go_forward(handle)
    }
    #[no_mangle]
    pub extern "system" fn Java_com_erinsahootie_plutoandroid_PlutoNative_reload(
        _env: JNIEnv, _class: JClass, handle: jlong,
    ) -> jint {
        pluto_android_reload(handle)
    }
    /// Bit 0 can-back, bit 1 can-forward (see History).
    #[no_mangle]
    pub extern "system" fn Java_com_erinsahootie_plutoandroid_PlutoNative_historyState(
        _env: JNIEnv, _class: JClass, handle: jlong,
    ) -> jint {
        pluto_android_history_state(handle)
    }
    /// 0 idle, 1 loading, 2 failed (loadError has reason).
    #[no_mangle]
    pub extern "system" fn Java_com_erinsahootie_plutoandroid_PlutoNative_loadState(
        _env: JNIEnv, _class: JClass, handle: jlong,
    ) -> jint {
        pluto_android_load_state(handle)
    }
    #[no_mangle]
    pub extern "system" fn Java_com_erinsahootie_plutoandroid_PlutoNative_loadError(
        env: JNIEnv, _class: JClass, handle: jlong,
    ) -> jstring {
        let err = with_browser(handle, |b| { b.poll(); b.load_error.clone() })
            .unwrap_or_default();
        match env.new_string(err) {
            Ok(s) => s.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }
    #[no_mangle]
    pub extern "system" fn Java_com_erinsahootie_plutoandroid_PlutoNative_resize(
        _env: JNIEnv, _class: JClass, handle: jlong, width: jint, height: jint,
    ) {
        pluto_android_resize(handle, width, height)
    }
    #[no_mangle]
    pub extern "system" fn Java_com_erinsahootie_plutoandroid_PlutoNative_touch(
        _env: JNIEnv, _class: JClass, handle: jlong, action: jint, x: f32, y: f32,
    ) {
        pluto_android_touch(handle, action, x, y)
    }
    #[no_mangle]
    pub extern "system" fn Java_com_erinsahootie_plutoandroid_PlutoNative_wheel(
        _env: JNIEnv, _class: JClass, handle: jlong,
        x: f32, y: f32, dx: f32, dy: f32,
    ) {
        pluto_android_wheel(handle, x, y, dx, dy)
    }
    #[no_mangle]
    pub extern "system" fn Java_com_erinsahootie_plutoandroid_PlutoNative_setScroll(
        _env: JNIEnv, _class: JClass, handle: jlong, x: f32, y: f32,
    ) {
        pluto_android_set_scroll(handle, x, y)
    }
    /// 24 bytes: 6 little-endian f32 (x, y, max_x, max_y,
    /// viewport_w, viewport_h) — same byte-seam as the damage
    /// header, no float-array JNI needed. Null on bad handle.
    #[no_mangle]
    pub extern "system" fn Java_com_erinsahootie_plutoandroid_PlutoNative_scrollState(
        env: JNIEnv, _class: JClass, handle: jlong,
    ) -> jbyteArray {
        let mut vals = [0f32; 6];
        let n = unsafe {
            pluto_android_scroll_state(handle, vals.as_mut_ptr(), 6)
        };
        if n != 6 {
            return std::ptr::null_mut();
        }
        let mut bytes = Vec::with_capacity(24);
        for v in vals {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        match env.byte_array_from_slice(&bytes) {
            Ok(arr) => arr.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }
    #[no_mangle]
    pub extern "system" fn Java_com_erinsahootie_plutoandroid_PlutoNative_key(
        _env: JNIEnv, _class: JClass, handle: jlong, codepoint: jint,
    ) {
        pluto_android_key(handle, codepoint)
    }
    #[no_mangle]
    pub extern "system" fn Java_com_erinsahootie_plutoandroid_PlutoNative_renderBitmap(
        env: JNIEnv, _class: JClass, handle: jlong, width: jint, height: jint,
    ) -> jbyteArray {
        if !valid_render_size(width, height) {
            crate::plog!("renderBitmap bad size {width}x{height}");
            return std::ptr::null_mut();
        }
        match with_browser(handle, |b| b.render_damage(width as u32, height as u32)) {
            Some(Some(bytes)) => match env.byte_array_from_slice(&bytes) {
                Ok(arr) => arr.into_raw(),
                Err(e) => {
                    crate::plog!("renderBitmap byte array alloc failed: {e}");
                    std::ptr::null_mut()
                }
            },
            Some(None) => {
                crate::plog!("renderBitmap no frame rendered (seq {})",
                    pluto_android_frame_seq(handle));
                std::ptr::null_mut()
            }
            None => {
                crate::plog!("renderBitmap bad handle {handle}");
                std::ptr::null_mut()
            }
        }
    }
    #[no_mangle]
    pub extern "system" fn Java_com_erinsahootie_plutoandroid_PlutoNative_frameSeq(
        _env: JNIEnv, _class: JClass, handle: jlong,
    ) -> jlong {
        pluto_android_frame_seq(handle)
    }
    #[no_mangle]
    pub extern "system" fn Java_com_erinsahootie_plutoandroid_PlutoNative_title(
        env: JNIEnv, _class: JClass, handle: jlong,
    ) -> jstring {
        let title = with_browser(handle, |b| { b.poll(); b.title.clone() }).unwrap_or_default();
        match env.new_string(title) {
            Ok(s) => s.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }
    #[no_mangle]
    pub extern "system" fn Java_com_erinsahootie_plutoandroid_PlutoNative_currentUrl(
        env: JNIEnv, _class: JClass, handle: jlong,
    ) -> jstring {
        let url = with_browser(handle, |b| { b.poll(); b.url.clone() }).unwrap_or_default();
        match env.new_string(url) {
            Ok(s) => s.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normalize_url_adds_scheme_to_bare_hosts() {
        let ok = |s: &str| normalize_url(s).unwrap();
        assert_eq!(ok("google.com"), "https://google.com");
        assert_eq!(ok(" example.com/path "), "https://example.com/path");
        assert_eq!(ok("example.com:8080/x"), "https://example.com:8080/x");
        // Single-label host:port is a host, not a scheme
        // (regression: old check exempted only dotted hosts).
        assert_eq!(ok("localhost:8080/x"), "https://localhost:8080/x");
        assert_eq!(ok("localhost"), "https://localhost");
        assert_eq!(ok("https://example.com"), "https://example.com");
        assert_eq!(ok("http://127.0.0.1:9/"), "http://127.0.0.1:9/");
        assert_eq!(ok("about:blank"), "about:blank");
        assert_eq!(ok(""), "about:blank");
        // Protocol-relative input (pasted link / VIEW intent
        // payload): https host, not https:////host, and a
        // single-label host is not a search query.
        assert_eq!(ok("//example.com/path"), "https://example.com/path");
        assert_eq!(ok("//localhost:8080/x"), "https://localhost:8080/x");
        assert_eq!(ok("//localhost"), "https://localhost");
        // Queries go to the desktop-default provider.
        assert_eq!(
            ok("rust browser"),
            "https://duckduckgo.com/?q=rust+browser"
        );
        assert_eq!(ok("rust"), "https://duckduckgo.com/?q=rust");
        assert_eq!(
            ok("c++ & rust?"),
            "https://duckduckgo.com/?q=c%2B%2B+%26+rust%3F"
        );
        // Non-http(s) schemes never reach the fetch layer.
        for bad in [
            "javascript:alert(1)",
            "JAVASCRIPT:alert(1)",
            "data:text/html,hi",
            "file:///etc/passwd",
            "ftp://example.com/",
            "about:config",
        ] {
            assert!(normalize_url(bad).is_err(), "reject {bad}");
        }
    }

    #[test]
    fn normalize_url_repairs_slashes_and_rejects_bad_authority() {
        let ok = |s: &str| normalize_url(s).unwrap();
        // Slash damage after a special scheme / leading a
        // protocol-relative paste is repaired, not passed
        // to the engine to fail on.
        assert_eq!(ok("https:example.com/path"), "https://example.com/path");
        assert_eq!(ok("https:/example.com"), "https://example.com");
        assert_eq!(ok("https:///example.com"), "https://example.com");
        assert_eq!(ok("https:\\\\example.com"), "https://example.com");
        assert_eq!(ok("///example.com/path"), "https://example.com/path");
        assert_eq!(ok("\\\\example.com"), "https://example.com");
        // Scheme lowercased; host/path case preserved.
        assert_eq!(
            ok("HTTPS://EXAMPLE.COM/Path"),
            "https://EXAMPLE.COM/Path"
        );
        // Empty port is a host, not an unknown scheme, and
        // the dangling colon is dropped.
        assert_eq!(ok("example.com:"), "https://example.com");
        assert_eq!(ok("localhost:/x"), "https://localhost/x");
        assert_eq!(ok("https://example.com:/x"), "https://example.com/x");
        // Userinfo and bracketed IPv6 keep working.
        assert_eq!(
            ok("https://user:pass@example.com:8443/"),
            "https://user:pass@example.com:8443/"
        );
        assert_eq!(ok("[::1]:8080/x"), "https://[::1]:8080/x");
        assert_eq!(ok("https://[::1]/"), "https://[::1]/");
        // Embedded-IPv4 IPv6 literal is still a literal.
        assert_eq!(
            ok("https://[::ffff:127.0.0.1]:8080/"),
            "https://[::ffff:127.0.0.1]:8080/"
        );
        // Malformed authority: rejected here with a reason
        // instead of an opaque engine load failure.
        for (bad, why) in [
            ("https://", "no host"),
            ("https:", "no host"),
            ("https:?q=1", "no host"),
            ("//", "no host"),
            ("https://:8080/", "no host"),
            (":8080", "no host"),
            // Userinfo with nothing after the `@`.
            ("https://@/", "no host"),
            ("https://user@/path", "no host"),
            ("https://user:pass@/", "no host"),
            ("example.com:abc", "invalid port"),
            ("localhost:abc/x", "invalid port"),
            ("example.com:99999", "invalid port"),
            ("https://example.com:99999/", "invalid port"),
            ("https://user:pass@example.com:abc/", "invalid port"),
            ("https://exa mple.com/", "invalid host"),
            ("::1", "invalid host"),
            ("[::1", "invalid host"),
            ("https://[::1]x/", "invalid host"),
            // Bracketed but not IPv6: used to reach the
            // engine and fail there with no reason.
            ("https://[hello]/", "invalid host"),
            ("https://[::1::2]/", "invalid host"),
            ("https://[127.0.0.1]/", "invalid host"),
            ("https://[fe80::1%25eth0]/", "invalid host"),
        ] {
            let err = normalize_url(bad).unwrap_err();
            assert!(err.contains(why), "{bad}: {err}");
            assert!(!err.contains("pass"), "no credential echo: {err}");
        }
        // The empty-port host rule must not resurrect
        // rejected schemes or scheme-shaped dotted input.
        for bad in ["javascript:", "data:", "example.com://x"] {
            assert!(normalize_url(bad).is_err(), "reject {bad}");
        }
    }

    #[test]
    fn navigate_rejected_scheme_keeps_page_and_reports() {
        let h = pluto_android_create(800, 600);
        assert!(h >= 0);
        let good = std::ffi::CString::new("a.example").unwrap();
        assert_eq!(unsafe { pluto_android_navigate(h, good.as_ptr()) }, 0);
        let bad = std::ffi::CString::new("javascript:alert(1)").unwrap();
        assert_eq!(unsafe { pluto_android_navigate(h, bad.as_ptr()) }, -1);
        // Load state = failed with a reason, history intact,
        // and repeated polls (Kotlin polls every 150ms) do
        // not clobber the reason.
        assert_eq!(pluto_android_load_state(h), 2);
        assert_eq!(pluto_android_history_state(h), 0);
        assert_eq!(pluto_android_load_state(h), 2);
        let (url, err) = with_browser(h, |b| (b.url.clone(), b.load_error.clone()))
            .unwrap();
        assert_eq!(url, "https://a.example");
        assert!(err.contains("javascript:"), "reason: {err}");
        pluto_android_destroy(h);
    }

    #[test]
    fn reload_retries_typed_and_dedups_history() {
        let h = pluto_android_create(800, 600);
        assert!(h >= 0);
        let nav = |u: &str| {
            let c = std::ffi::CString::new(u).unwrap();
            unsafe { pluto_android_navigate(h, c.as_ptr()) }
        };
        let url = || with_browser(h, |b| b.url.clone()).unwrap();
        // Fresh browser: reload is the initial blank page,
        // dispatched, not an error.
        assert_eq!(pluto_android_reload(h), 0);
        assert_eq!(url(), "about:blank");
        assert_eq!(nav("a.example"), 0);
        assert_eq!(nav("b.example"), 0);
        // Reload re-dispatches the current page without a
        // duplicate history entry: Back still lands on a.
        assert_eq!(pluto_android_reload(h), 0);
        assert_eq!(url(), "https://b.example");
        assert_eq!(pluto_android_go_back(h), 0);
        assert_eq!(url(), "https://a.example");
        // Reload at a mid-history entry keeps the forward
        // tail (same-URL commit dedups, no truncate).
        assert_eq!(pluto_android_reload(h), 0);
        assert_eq!(pluto_android_history_state(h), 0b10);
        assert_eq!(pluto_android_go_forward(h), 0);
        assert_eq!(url(), "https://b.example");
        // A commit (redirect / link click) moves the reload
        // target to where the load landed.
        with_browser(h, |b| {
            b.apply_load_event(LoadEvent::Commit(
                "https://c.example/landed".into(),
                false,
            ))
        });
        assert_eq!(pluto_android_reload(h), 0);
        assert_eq!(url(), "https://c.example/landed");
        // A failed typed navigation is the retry target,
        // even though it never committed: simulate the
        // engine failure event after dispatch. (Skeleton
        // navigate commits at dispatch; the target rule is
        // what is under test, not the commit timing.)
        assert_eq!(nav("d.example"), 0);
        with_browser(h, |b| {
            b.apply_load_event(LoadEvent::Failed(
                "https://d.example".into(),
            ))
        });
        assert_eq!(pluto_android_reload(h), 0);
        assert_eq!(url(), "https://d.example");
        // A rejected scheme must not become the target:
        // reload still goes to the last real page and the
        // rejection error clears on the good dispatch.
        assert_eq!(nav("javascript:alert(1)"), -1);
        assert_eq!(pluto_android_load_state(h), 2);
        assert_eq!(pluto_android_reload(h), 0);
        assert_eq!(url(), "https://d.example");
        assert_eq!(pluto_android_load_state(h), 0);
        pluto_android_destroy(h);
        assert_eq!(pluto_android_reload(h), -1, "destroyed handle");
    }

    /// Reload dispatches the committed URL verbatim, not
    /// through typed-input normalization: a `data:` page
    /// the engine committed (link click) is not a typed
    /// `data:` the address bar must reject, and a
    /// committed URL normalization would read as a query
    /// must not become a search for itself. Reload during
    /// a pending Back traversal re-dispatches that step:
    /// its commit lands on the pending entry, keeping the
    /// forward tail instead of pushing a duplicate.
    #[cfg(not(feature = "engine"))]
    #[test]
    fn reload_committed_verbatim_and_pending_traversal() {
        let h = pluto_android_create(800, 600);
        assert!(h >= 0);
        let nav = |u: &str| {
            let c = std::ffi::CString::new(u).unwrap();
            unsafe { pluto_android_navigate(h, c.as_ptr()) }
        };
        let url = || with_browser(h, |b| b.url.clone()).unwrap();
        assert_eq!(nav("a.example"), 0);
        with_browser(h, |b| {
            b.apply_load_event(LoadEvent::Commit(
                "data:text/html,hello".into(),
                false,
            ))
        });
        assert_eq!(pluto_android_reload(h), 0, "data: reload not rejected");
        assert_eq!(url(), "data:text/html,hello");
        assert_eq!(pluto_android_load_state(h), 0);
        // No duplicate data: entry: Back still lands on a.
        assert_eq!(pluto_android_go_back(h), 0);
        assert_eq!(url(), "https://a.example");
        assert_eq!(pluto_android_go_forward(h), 0);
        assert_eq!(url(), "data:text/html,hello");
        pluto_android_destroy(h);

        // Pending traversal (engine timing simulated on a
        // bare Browser): at c, Back to b in flight, Reload.
        let mut b = Browser::new(800, 600, Arc::new(AtomicU64::new(0)), "");
        for u in ["https://a.example/", "https://b.example/", "https://c.example/"] {
            b.apply_load_event(LoadEvent::Commit(u.into(), false));
        }
        assert_eq!(b.history.back().as_deref(), Some("https://b.example/"));
        b.reload_url = "https://b.example/".into(); // traverse dispatch
        assert!(b.reload());
        assert_eq!(b.url, "https://b.example/");
        assert_eq!(b.history.entries.len(), 3, "no duplicate b");
        assert!(b.history.can_back() && b.history.can_forward(), "on b, c kept");
        assert_eq!(b.history.forward().as_deref(), Some("https://c.example/"));
    }

    /// Reload after a traversal load *failed*: pending was
    /// unstuck (still on the page never left), but the
    /// retry must land on the traversal's entry, not push
    /// a duplicate of it and truncate the forward tail.
    /// Engine timing simulated on a bare Browser, as above.
    #[cfg(not(feature = "engine"))]
    #[test]
    fn reload_after_failed_traversal_relands_on_entry() {
        let mut b = Browser::new(800, 600, Arc::new(AtomicU64::new(0)), "");
        for u in ["https://a.example/", "https://b.example/", "https://c.example/"] {
            b.apply_load_event(LoadEvent::Commit(u.into(), false));
        }
        // Back to b fails (twice: a duplicate failure event
        // must not disarm the retry). Still on c.
        assert_eq!(b.history.back().as_deref(), Some("https://b.example/"));
        b.reload_url = "https://b.example/".into(); // traverse dispatch
        b.apply_load_event(LoadEvent::Failed("https://b.example/".into()));
        b.apply_load_event(LoadEvent::Failed("https://b.example/".into()));
        assert!(b.history.can_back() && !b.history.can_forward(), "still on c");
        // Reload retries b as a traversal: lands on b, no
        // duplicate entry, c still reachable forward.
        assert!(b.reload());
        assert_eq!(b.url, "https://b.example/");
        assert_eq!(b.history.entries.len(), 3, "no duplicate b");
        assert!(b.history.can_back() && b.history.can_forward(), "on b, c kept");
        assert!(b.go_history(false));
        assert_eq!(b.url, "https://c.example/");
        // Same for a failed Forward step: back to b lands,
        // forward to c fails, Reload lands on c in place.
        assert!(b.go_history(true));
        assert_eq!(b.history.forward().as_deref(), Some("https://c.example/"));
        b.reload_url = "https://c.example/".into();
        b.apply_load_event(LoadEvent::Failed("https://c.example/".into()));
        assert!(b.history.can_back() && b.history.can_forward(), "still on b");
        assert!(b.reload());
        assert_eq!(b.history.entries.len(), 3, "no duplicate c");
        assert!(b.history.can_back() && !b.history.can_forward(), "on c");

        // History-level disarm rules: a fresh navigation or
        // a landed commit supersedes the remembered
        // failure, while cancelling a re-armed retry (its
        // dispatch died) remembers it again for next time.
        let mut h = History::default();
        for u in ["https://a.example/", "https://b.example/", "https://c.example/"] {
            h.commit(u, false);
        }
        assert_eq!(h.back().as_deref(), Some("https://b.example/"));
        assert!(h.cancel_traversal_if("https://b.example/"));
        h.fresh_navigation();
        assert!(!h.retry_traversal("https://b.example/"), "typed nav disarms");
        assert_eq!(h.back().as_deref(), Some("https://b.example/"));
        assert!(h.cancel_traversal_if("https://b.example/"));
        h.commit("https://d.example/", false); // link click from c
        assert!(!h.retry_traversal("https://b.example/"), "commit disarms");
        assert_eq!(h.back().as_deref(), Some("https://c.example/"));
        assert!(h.cancel_traversal_if("https://c.example/"));
        assert!(h.retry_traversal("https://c.example/"), "re-armed");
        h.cancel_traversal(); // re-armed dispatch died
        assert!(h.retry_traversal("https://c.example/"), "remembered again");
        h.commit("https://c.example/", false);
        assert!(h.can_back() && h.can_forward(), "landed on c, d kept");
    }

    #[test]
    fn lifecycle() {
        let h = pluto_android_create(800, 600);
        assert!(h >= 0);
        assert_eq!(pluto_android_frame_seq(h), 0, "no frame yet");
        pluto_android_resize(h, 1080, 2400);
        pluto_android_destroy(h);
        assert_eq!(pluto_android_frame_seq(h), -1, "destroyed handle");
        assert_eq!(pluto_android_frame_seq(9999), -1, "unknown handle");
        assert_eq!(unsafe { pluto_android_render(h, std::ptr::null_mut()) }, -1);
    }

    #[test]
    fn bad_handles_are_safe() {
        for h in [-1i64, -100, 9999] {
            assert_eq!(pluto_android_frame_seq(h), -1);
            assert_eq!(unsafe { pluto_android_render(h, std::ptr::null_mut()) }, -1);
            pluto_android_resize(h, 100, 100);
            pluto_android_touch(h, 0, 1.0, 2.0);
            pluto_android_wheel(h, 1.0, 2.0, 0.0, 10.0);
            pluto_android_set_scroll(h, 0.0, 10.0);
            let mut st = [0f32; 6];
            assert_eq!(
                unsafe { pluto_android_scroll_state(h, st.as_mut_ptr(), 6) },
                -1
            );
            pluto_android_key(h, 65);
            assert_eq!(pluto_android_go_back(h), -1);
            assert_eq!(pluto_android_go_forward(h), -1);
            assert_eq!(pluto_android_reload(h), -1);
            assert_eq!(pluto_android_history_state(h), 0);
            pluto_android_destroy(h); // must not panic / alias
            let mut out = [0u8; 16];
            assert_eq!(
                unsafe { pluto_android_render_rgba(h, 2, 2, out.as_mut_ptr(), 16) },
                -1
            );
        }
        assert_eq!(
            unsafe { pluto_android_navigate(0, std::ptr::null()) },
            -1,
            "null url"
        );
    }

    #[test]
    fn render_size_caps() {
        assert!(valid_render_size(1080, 2400));
        assert!(valid_render_size(8192, 100));
        assert!(!valid_render_size(0, 100));
        assert!(!valid_render_size(100, -1));
        assert!(!valid_render_size(8193, 100));
        assert!(!valid_render_size(8192, 8192), "pixel cap");
        let h = pluto_android_create(800, 600);
        let mut out = vec![0u8; 64];
        for (w, ht, len) in [(0, 4, 64), (4, 0, 64), (8193, 4, 64), (4, 4, -1), (4, 4, 10)] {
            assert_eq!(
                unsafe { pluto_android_render_rgba(h, w, ht, out.as_mut_ptr(), len) },
                -1,
                "reject {w}x{ht} len={len}"
            );
        }
        assert_eq!(
            unsafe { pluto_android_render_rgba(h, 4, 4, std::ptr::null_mut(), 64) },
            -1,
            "null out"
        );
        pluto_android_destroy(h);
    }

    #[test]
    fn damage_encoding() {
        let hdr = |enc: &[u8]| {
            let g = |i: usize| u32::from_le_bytes(enc[i..i + 4].try_into().unwrap());
            (g(0), g(4), g(8), g(12))
        };
        // 4x3 black frame; no prev -> full.
        let prev = vec![0u8; 4 * 3 * 4];
        let enc = encode_damage(None, &prev, 4, 3);
        assert_eq!(hdr(&enc), (0, 0, 4, 3));
        assert_eq!(enc.len(), 16 + prev.len());
        // Identical -> header only, zero rect.
        let enc = encode_damage(Some(&prev), &prev, 4, 3);
        assert_eq!(hdr(&enc), (0, 0, 0, 0));
        assert_eq!(enc.len(), 16);
        // One pixel at (2,1) -> 1x1 rect carrying that pixel.
        let mut cur = prev.clone();
        cur[(4 + 2) * 4] = 255; // (row 1 * width 4 + col 2) * 4 bytes
        let enc = encode_damage(Some(&prev), &cur, 4, 3);
        assert_eq!(hdr(&enc), (2, 1, 1, 1));
        assert_eq!(&enc[16..], &[255, 0, 0, 0]);
        // Two corners changed -> bounding rect, rows cropped.
        let mut cur = prev.clone();
        cur[0] = 9;
        cur[(2 * 4 + 3) * 4 + 1] = 7;
        // 4x3 damage is >90% of 4x3 -> full frame instead.
        let enc = encode_damage(Some(&prev), &cur, 4, 3);
        assert_eq!(hdr(&enc), (0, 0, 4, 3));
        // Size mismatch prev -> full.
        let enc = encode_damage(Some(&[0u8; 8]), &prev, 4, 3);
        assert_eq!(hdr(&enc), (0, 0, 4, 3));
    }

    #[test]
    fn slot_reuse_resets_frame_seq() {
        let h1 = pluto_android_create(800, 600);
        assert!(h1 >= 0);
        pluto_android_destroy(h1);
        assert_eq!(pluto_android_frame_seq(h1), -1);
        // Next create may reuse the slot; either way its seq
        // starts at 0 (no frame yet), never a stale counter.
        let h2 = pluto_android_create(800, 600);
        assert!(h2 >= 0);
        assert_eq!(pluto_android_frame_seq(h2), 0);
        pluto_android_destroy(h2);
        assert_eq!(pluto_android_frame_seq(h2), -1);
    }

    #[test]
    fn history_push_replace_truncate_traverse() {
        let mut h = History::default();
        assert!(!h.can_back() && !h.can_forward());
        h.commit("about:blank", false); // initial blank: no entry
        assert!(!h.can_back());
        h.commit("https://a.example/", false);
        h.commit("https://a.example/", false); // reload: no dup
        assert!(!h.can_back(), "one entry only");
        h.commit("https://b.example/", false);
        h.commit("https://c.example/", true); // replace b
        assert!(h.can_back() && !h.can_forward());
        // Back lands on a (b was replaced by c).
        assert_eq!(h.back().as_deref(), Some("https://a.example/"));
        // Pressing Back again pre-commit: nowhere further.
        assert_eq!(h.back(), None);
        assert!(h.can_forward(), "pending target can go forward");
        h.commit("https://a.example/", false); // traversal lands
        assert!(!h.can_back() && h.can_forward());
        assert_eq!(h.forward().as_deref(), Some("https://c.example/"));
        h.commit("https://c.example/", false);
        assert!(h.can_back() && !h.can_forward());
        // Back, then a fresh navigation truncates forward.
        assert_eq!(h.back().as_deref(), Some("https://a.example/"));
        h.commit("https://a.example/", false);
        h.fresh_navigation();
        h.commit("https://d.example/", false);
        assert!(h.can_back() && !h.can_forward(), "c truncated");
        assert_eq!(h.back().as_deref(), Some("https://a.example/"));
        h.commit("https://a.example/", false);
        assert_eq!(h.forward().as_deref(), Some("https://d.example/"));
        // Traversal that redirects: landed URL replaces the
        // target entry, forward tail stays reachable.
        h.commit("https://d.example/", false);
        assert_eq!(h.back().as_deref(), Some("https://a.example/"));
        h.commit("https://a2.example/", false); // redirect
        assert!(!h.can_back() && h.can_forward());
        assert_eq!(h.forward().as_deref(), Some("https://d.example/"));
        h.commit("https://d.example/", false);
        assert_eq!(h.back().as_deref(), Some("https://a2.example/"));
        // Cap: oldest entries drop, index stays on newest.
        let mut h = History::default();
        for i in 0..(History::MAX_ENTRIES + 5) {
            h.commit(&format!("https://e.example/{i}"), false);
        }
        assert_eq!(h.entries.len(), History::MAX_ENTRIES);
        assert_eq!(
            h.back().as_deref(),
            Some(format!("https://e.example/{}", History::MAX_ENTRIES + 3).as_str())
        );
    }

    /// Skeleton build records history on navigate (no engine
    /// commits), so the whole C history API is host-testable.
    #[cfg(not(feature = "engine"))]
    #[test]
    fn history_c_api() {
        let h = pluto_android_create(800, 600);
        assert!(h >= 0);
        assert_eq!(pluto_android_history_state(h), 0);
        assert_eq!(pluto_android_go_back(h), -1);
        for u in ["a.example", "https://b.example/"] {
            let c = std::ffi::CString::new(u).unwrap();
            assert_eq!(unsafe { pluto_android_navigate(h, c.as_ptr()) }, 0);
        }
        assert_eq!(pluto_android_history_state(h), 0b01, "can back");
        assert_eq!(pluto_android_go_back(h), 0);
        assert_eq!(pluto_android_history_state(h), 0b10, "can forward");
        assert_eq!(pluto_android_go_back(h), -1, "at oldest");
        assert_eq!(pluto_android_go_forward(h), 0);
        assert_eq!(pluto_android_history_state(h), 0b01);
        pluto_android_destroy(h);
        assert_eq!(pluto_android_history_state(h), 0, "destroyed");
    }

    /// Explicit about:blank after real pages is a real
    /// entry (desktop pushes it too): Back from blank lands
    /// on the page before it, Forward returns to blank.
    /// Only the initial blank (no entries yet) is skipped.
    #[test]
    fn history_explicit_blank_is_an_entry() {
        let mut h = History::default();
        h.commit("about:blank", false); // initial: no entry
        assert!(h.entries.is_empty());
        h.commit("https://a.example/", false);
        h.commit("https://b.example/", false);
        h.commit("about:blank", false);
        assert_eq!(h.entries.len(), 3);
        assert!(h.can_back() && !h.can_forward());
        // Reloading blank does not duplicate it.
        h.commit("about:blank", false);
        assert_eq!(h.entries.len(), 3);
        assert_eq!(h.back().as_deref(), Some("https://b.example/"));
        h.commit("https://b.example/", false);
        assert_eq!(h.forward().as_deref(), Some("about:blank"));
        h.commit("about:blank", false);
        assert!(h.can_back() && !h.can_forward(), "landed on blank");
        // location.replace() to blank rewrites in place.
        h.commit("https://c.example/", true);
        assert_eq!(h.entries.len(), 3);
        assert_eq!(h.back().as_deref(), Some("https://b.example/"));
    }

    #[test]
    fn load_state_c_api() {
        // Skeleton build commits synchronously: never stuck
        // in loading, never failed, 0 after destroy.
        let h = pluto_android_create(800, 600);
        assert!(h >= 0);
        assert_eq!(pluto_android_load_state(h), 0, "idle at start");
        let c = std::ffi::CString::new("a.example").unwrap();
        assert_eq!(unsafe { pluto_android_navigate(h, c.as_ptr()) }, 0);
        assert_eq!(pluto_android_load_state(h), 0, "idle after navigate");
        pluto_android_destroy(h);
        assert_eq!(pluto_android_load_state(h), 0, "destroyed");
    }

    #[test]
    fn history_failed_traversal_unsticks_pending() {
        let mut h = History::default();
        for u in ["https://a.example/", "https://b.example/", "https://c.example/"] {
            h.commit(u, false);
        }
        // Back to b, load fails: still on c, no phantom
        // position, and a link click from c truncates
        // nothing / overwrites nothing.
        assert_eq!(h.back().as_deref(), Some("https://b.example/"));
        assert!(h.cancel_traversal_if("https://b.example/"));
        assert!(h.can_back() && !h.can_forward(), "back on c");
        h.commit("https://d.example/", false);
        assert_eq!(h.back().as_deref(), Some("https://c.example/"));
        h.commit("https://c.example/", false);
        // Back twice pre-commit (c -> b -> a), then b's
        // failure arrives late: it must not cancel the
        // in-flight traversal to a.
        assert_eq!(h.back().as_deref(), Some("https://b.example/"));
        assert_eq!(h.back().as_deref(), Some("https://a.example/"));
        assert!(!h.cancel_traversal_if("https://b.example/"));
        h.commit("https://a.example/", false);
        assert!(!h.can_back() && h.can_forward(), "landed on a");
        // Blank commit mid-traversal cancels the pending
        // step instead of sticking effective() on it.
        assert_eq!(h.forward().as_deref(), Some("https://b.example/"));
        h.commit("about:blank", false);
        assert!(!h.can_back() && h.can_forward(), "still on a");
    }

    /// Arrival order in one poll window decides: fail-then-
    /// commit is a fresh navigation (forward truncated),
    /// commit-then-fail keeps the landed traversal.
    #[cfg(not(feature = "engine"))]
    #[test]
    fn load_event_ordering() {
        let mut b = Browser::new(800, 600, Arc::new(AtomicU64::new(0)), "");
        for u in ["https://a.example/", "https://b.example/", "https://c.example/"] {
            b.apply_load_event(LoadEvent::Commit(u.into(), false));
        }
        assert_eq!(b.history.back().as_deref(), Some("https://b.example/"));
        b.apply_load_event(LoadEvent::Failed("https://b.example/".into()));
        b.apply_load_event(LoadEvent::Commit("https://d.example/".into(), false));
        assert!(b.history.can_back() && !b.history.can_forward());
        assert_eq!(b.history.back().as_deref(), Some("https://c.example/"));
        b.apply_load_event(LoadEvent::Commit("https://c.example/".into(), false));
        // Traversal lands, then a failure for the same URL:
        // index stays on the landed entry.
        assert_eq!(b.history.back().as_deref(), Some("https://b.example/"));
        b.apply_load_event(LoadEvent::Commit("https://b.example/".into(), false));
        b.apply_load_event(LoadEvent::Failed("https://b.example/".into()));
        assert!(b.history.can_back() && b.history.can_forward(), "on b");
        // Crash unsticks a pending traversal.
        assert_eq!(b.history.back().as_deref(), Some("https://a.example/"));
        b.apply_load_event(LoadEvent::Crashed);
        assert!(b.history.can_back() && b.history.can_forward(), "still on b");
    }

    #[test]
    fn resize_clamps_and_syncs_scroll_viewport() {
        let h = pluto_android_create(-5, 0);
        assert!(h >= 0);
        let mut st = [0f32; 6];
        assert_eq!(unsafe { pluto_android_scroll_state(h, st.as_mut_ptr(), 6) }, 6);
        assert_eq!((st[4], st[5]), (1.0, 1.0), "create clamps viewport");
        pluto_android_resize(h, 412, 915);
        assert_eq!(unsafe { pluto_android_scroll_state(h, st.as_mut_ptr(), 6) }, 6);
        assert_eq!((st[4], st[5]), (412.0, 915.0), "resize syncs viewport");
        pluto_android_resize(h, 0, -1);
        assert_eq!(unsafe { pluto_android_scroll_state(h, st.as_mut_ptr(), 6) }, 6);
        assert_eq!((st[4], st[5]), (1.0, 1.0), "resize clamps viewport");
        pluto_android_destroy(h);
    }

    /// Shell geometry boundary: viewport dims clamp at the
    /// render cap too (not just at 1), and non-finite
    /// touch/wheel/scroll inputs are dropped instead of
    /// reaching the engine, where a NaN scroll offset would
    /// stick the page. Handle stays fully usable after.
    #[test]
    fn viewport_cap_and_nonfinite_input_guards() {
        assert_eq!(clamp_viewport(412, 915), (412, 915));
        assert_eq!(clamp_viewport(i32::MAX, 8193), (8192, 8192));
        assert_eq!(clamp_viewport(0, -7), (1, 1));
        assert!(all_finite(&[0.0, -1.5, 1e30]));
        assert!(!all_finite(&[f32::NAN]));
        assert!(!all_finite(&[1.0, f32::INFINITY]));
        assert!(!all_finite(&[f32::NEG_INFINITY, 1.0]));

        let h = pluto_android_create(i32::MAX, i32::MIN);
        assert!(h >= 0);
        let mut st = [0f32; 6];
        assert_eq!(unsafe { pluto_android_scroll_state(h, st.as_mut_ptr(), 6) }, 6);
        assert_eq!((st[4], st[5]), (8192.0, 1.0), "create caps viewport");
        pluto_android_resize(h, 100_000, 915);
        assert_eq!(unsafe { pluto_android_scroll_state(h, st.as_mut_ptr(), 6) }, 6);
        assert_eq!((st[4], st[5]), (8192.0, 915.0), "resize caps viewport");

        // Dropped, not dispatched, and no panic/poisoning:
        // the same handle still navigates and reports state.
        pluto_android_touch(h, 0, f32::NAN, 10.0);
        pluto_android_touch(h, 1, 10.0, f32::INFINITY);
        pluto_android_wheel(h, 10.0, 10.0, 0.0, f32::NAN);
        pluto_android_wheel(h, f32::NEG_INFINITY, 10.0, 0.0, 5.0);
        pluto_android_set_scroll(h, f32::NAN, f32::NAN);
        pluto_android_set_scroll(h, 0.0, f32::INFINITY);
        let c = std::ffi::CString::new("a.example").unwrap();
        assert_eq!(unsafe { pluto_android_navigate(h, c.as_ptr()) }, 0);
        assert_eq!(pluto_android_load_state(h), 0);
        assert_eq!(unsafe { pluto_android_scroll_state(h, st.as_mut_ptr(), 6) }, 6);
        assert!(st.iter().all(|v| v.is_finite()), "scroll state finite: {st:?}");
        pluto_android_destroy(h);
    }

    /// In-process engine proof: local HTTP page -> navigate ->
    /// frame -> RGBA. Needs wgpu adapter (SwiftShader sandbox:
    /// VK_ICD_FILENAMES=/opt/meta-chromium/vk_swiftshader_icd.json).
    #[cfg(feature = "engine")]
    #[test]
    fn engine_renders_local_page_to_rgba() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for _ in 0..8 {
                let Ok((mut stream, _)) = listener.accept() else { break };
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let body = "<!doctype html><title>pluto-android</title>\
                    <body style=\"margin:0;background:#ff0000\">\
                    <p style=\"color:#ffffff\">hello android</p></body>";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(), body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let h = pluto_android_create(800, 600);
        assert!(h >= 0);
        let c_url = std::ffi::CString::new(url.clone()).unwrap();
        assert_eq!(unsafe { pluto_android_navigate(h, c_url.as_ptr()) }, 0);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let mut rgba = None;
        while std::time::Instant::now() < deadline {
            let mut out = vec![0u8; 256 * 192 * 4];
            let n = unsafe { pluto_android_render_rgba(h, 256, 192, out.as_mut_ptr(), out.len() as i32) };
            if n == out.len() as i32 {
                rgba = Some(out);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let (title, current) = with_browser(h, |b| { b.poll(); (b.title.clone(), b.url.clone()) }).unwrap();
        assert_eq!(current, url, "navigation committed");
        assert_eq!(title, "pluto-android", "title event arrived");
        match rgba {
            Some(bytes) => {
                let center = (((192 - 8) * 256 + 128) * 4) as usize;
                assert_eq!(&bytes[center..center + 4], &[255, 0, 0, 255]);
                let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../build");
                let _ = std::fs::create_dir_all(&dir);
                let mut ppm = b"P6\n256 192\n255\n".to_vec();
                for px in bytes.chunks_exact(4) {
                    ppm.extend_from_slice(&px[..3]);
                }
                let _ = std::fs::write(dir.join("proof-local-page.ppm"), ppm);
            }
            None => {
                assert!(std::env::var_os("PLUTO_REQUIRE_GPU").is_none(),
                    "PLUTO_REQUIRE_GPU set but no frame rendered");
                crate::plog!("no wgpu adapter: pixel proof skipped");
            }
        }
        pluto_android_destroy(h);
    }
}
