package com.erinsahootie.plutoandroid

/** JNI bridge to pluto-android-core (core/src/lib.rs). */
object PlutoNative {
    init { System.loadLibrary("pluto_android_core") }
    external fun create(width: Int, height: Int): Long
    external fun destroy(handle: Long)
    external fun navigate(handle: Long, url: String): Int
    external fun resize(handle: Long, width: Int, height: Int)
    external fun touch(handle: Long, action: Int, x: Float, y: Float)
    external fun key(handle: Long, codepoint: Int)

    /** Latest frame as RGBA8 bytes (width*height*4), or null. */
    external fun renderBitmap(handle: Long, width: Int, height: Int): ByteArray?
    external fun title(handle: Long): String
    external fun currentUrl(handle: Long): String
}
