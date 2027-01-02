package com.erinsahootie.plutoandroid

/**
 * JNI bridge to pluto-android-core (`core/src/lib.rs`).
 *
 * This is the only seam between the Compose UI in
 * MainActivity.kt and the Rust engine: chrome actions call
 * [navigate]/[goBack]/[goForward]/[reload], the SurfaceView
 * polls [frameSeq] and pulls pixels with [renderBitmap], and
 * gestures forward through [touch]/[wheel]/[setScroll]/[key].
 * Each function maps 1:1 to a `Java_..._PlutoNative_*` symbol
 * in the core's `jni_bridge` module.
 */
object PlutoNative {
    init { System.loadLibrary("pluto_android_core") }
    /** dataDir = app private filesDir; engine HOME/TMPDIR live there. */
    external fun create(width: Int, height: Int, dataDir: String): Long
    /** Tear down the browser handle (activity onDestroy). */
    external fun destroy(handle: Long)
    /** Address-bar navigation. 0 = dispatched, -1 = rejected
     *  (see [loadError]) or bad handle. */
    external fun navigate(handle: Long, url: String): Int
    /** Session-history traversal (host-owned in core, entries
     *  recorded on commit). 0 = dispatched, -1 = nowhere to
     *  go / bad handle. */
    external fun goBack(handle: Long): Int
    external fun goForward(handle: Long): Int
    /** Reload the current page; after a failed typed
     *  navigation this retries that URL (core tracks the
     *  target, so unsubmitted address-bar text is never
     *  reloaded). 0 = dispatched, -1 = nothing to reload /
     *  no live engine / bad handle. */
    external fun reload(handle: Long): Int
    /** Bit 0 = can go back, bit 1 = can go forward. */
    external fun historyState(handle: Long): Int
    /** 0 idle, 1 loading, 2 failed. Core-owned: set on
     *  navigate/load-progress, cleared on commit/failure,
     *  so same-title loads cannot stick the loading bar. */
    external fun loadState(handle: Long): Int
    /** Failure reason when loadState()==2, else empty. */
    external fun loadError(handle: Long): String?
    /** Surface resized/rotated: set the engine viewport. */
    external fun resize(handle: Long, width: Int, height: Int)
    /** Tap/press on the page surface (viewport coords). */
    external fun touch(handle: Long, action: Int, x: Float, y: Float)
    /** Finger-drag scroll: wheel delta (CSS px) at viewport
     *  coords. Positive dy = finger dragged up, content moves
     *  up. Nested containers take theirs first in the worker;
     *  the leftover moves the viewport. */
    external fun wheel(handle: Long, x: Float, y: Float, dx: Float, dy: Float)
    /** Scrollbar drag: absolute viewport scroll (CSS px). */
    external fun setScroll(handle: Long, x: Float, y: Float)
    /** 24 bytes: 6 little-endian f32 — scroll x, y, max x,
     *  max y, viewport w, h (CSS px). Null on bad handle. */
    external fun scrollState(handle: Long): ByteArray?
    /** One typed character for the focused page element. */
    external fun key(handle: Long, codepoint: Int)

    /**
     * Frame sequence: 0 before the first frame, +1 per new
     * frame, -1 for a bad handle. Cheap; poll on vsync and
     * render only when it changes (static page = no renders).
     */
    external fun frameSeq(handle: Long): Long

    /**
     * Latest frame, damage-encoded: 16-byte little-endian
     * header (x, y, w, h dirty rect in surface px) + that
     * rect's RGBA8 rows. Full frame = rect is the whole
     * surface; w=h=0 = identical to the previous frame.
     * Null on error / no frame yet.
     */
    external fun renderBitmap(handle: Long, width: Int, height: Int): ByteArray?
    /** Null only if the JNI string allocation fails. */
    /** Current page title for the tab strip / window. */
    external fun title(handle: Long): String?
    /** Committed URL shown in the address bar. */
    external fun currentUrl(handle: Long): String?
}
