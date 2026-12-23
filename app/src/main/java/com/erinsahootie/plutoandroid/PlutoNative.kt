package com.erinsahootie.plutoandroid

/** JNI bridge to pluto-android-core (core/src/lib.rs). */
object PlutoNative {
    init { System.loadLibrary("pluto_android_core") }
    /** dataDir = app private filesDir; engine HOME/TMPDIR live there. */
    external fun create(width: Int, height: Int, dataDir: String): Long
    external fun destroy(handle: Long)
    external fun navigate(handle: Long, url: String): Int
    external fun resize(handle: Long, width: Int, height: Int)
    external fun touch(handle: Long, action: Int, x: Float, y: Float)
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
    external fun title(handle: Long): String?
    external fun currentUrl(handle: Long): String?
}
