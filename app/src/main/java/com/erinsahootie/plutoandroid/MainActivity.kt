package com.erinsahootie.plutoandroid

import android.graphics.Bitmap
import android.graphics.Rect
import android.os.Bundle
import android.util.Log
import android.view.Choreographer
import android.view.SurfaceHolder
import android.view.SurfaceView
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.TimeUnit

// Pluto palette (house theme).
val PlutoBg = Color(0xFF2E2E2E)
val PlutoHover = Color(0xFF434343)
val PlutoAccent = Color(0xFF3E88FF)
val PlutoAccentSoft = Color(0xFFA1C0EB)
val PlutoPurple = Color(0xFFCF7DFF)

class MainActivity : ComponentActivity() {
    companion object {
        private const val TAG = "pluto"
        // Failed render (e.g. GPU not up yet) retries the same
        // frame at most this often instead of every vsync.
        private const val RETRY_MS = 1000L
    }
    private var handle: Long = -1

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        handle = PlutoNative.create(1080, 2400, filesDir.absolutePath)
        Log.i(TAG, "create handle=$handle dataDir=${filesDir.absolutePath}")
        if (handle < 0) Log.e(TAG, "PlutoNative.create failed")
        setContent { PlutoChrome() }
    }

    override fun onDestroy() {
        if (handle >= 0) PlutoNative.destroy(handle)
        // Reset so a stale handle cannot alias a later browser
        // reusing this slot in-process.
        handle = -1
        super.onDestroy()
    }

    @Composable
    private fun PlutoChrome() {
        var url by remember { mutableStateOf("https://example.com") }
        // AndroidView factory runs once; read the URL through
        // this state so surfaceCreated never sees a stale value.
        val urlState = rememberUpdatedState(url)
        var tabs by remember { mutableStateOf(listOf("Example")) }
        var activeTab by remember { mutableIntStateOf(0) }
        var status by remember { mutableStateOf("Loading https://example.com …") }
        var loading by remember { mutableStateOf(true) }
        val activeTabState = rememberUpdatedState(activeTab)
        fun go(u: String) {
            loading = true; status = "Loading $u …"
            val r = PlutoNative.navigate(handle, u)
            Log.i(TAG, "navigate url=$u result=$r")
            if (r != 0) { loading = false; status = "Failed to start load (result $r): $u" }
        }
        // Poll the engine title: nothing else ever called
        // title(), so the tab label could never change.
        DisposableEffect(handle) {
            val handler = android.os.Handler(android.os.Looper.getMainLooper())
            var lastTitle: String? = null
            var lastUrl: String? = null
            val poll = object : Runnable {
                override fun run() {
                    if (handle >= 0) {
                        val t = PlutoNative.title(handle)
                        if (!t.isNullOrBlank() && t != lastTitle) {
                            lastTitle = t
                            Log.i(TAG, "tab title=$t")
                            tabs = tabs.toMutableList().also { val ai = activeTabState.value; if (ai in it.indices) it[ai] = t }
                            loading = false; status = "Loaded: $t"
                        }
                        val u = PlutoNative.currentUrl(handle)
                        if (!u.isNullOrBlank() && u != lastUrl) {
                            lastUrl = u
                            Log.i(TAG, "currentUrl=$u")
                            if (loading) status = "Fetching $u …"
                        }
                    }
                    handler.postDelayed(this, 500)
                }
            }
            handler.postDelayed(poll, 500)
            onDispose { handler.removeCallbacks(poll) }
        }
        Column(Modifier.fillMaxSize().background(PlutoBg)) {
            // Tab strip placeholder.
            Row(Modifier.fillMaxWidth().padding(8.dp)) {
                tabs.forEachIndexed { i, title ->
                    val active = i == activeTab
                    Surface(
                        color = if (active) PlutoAccent else PlutoHover,
                        shape = RoundedCornerShape(8.dp),
                        modifier = Modifier.padding(end = 6.dp)
                            .border(if (active) 3.dp else 0.dp, Color.White, RoundedCornerShape(8.dp))
                            .clickable { activeTab = i }
                    ) {
                        Text((if (active) "▶ " else "") + title, color = Color.White,
                            modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp))
                    }
                }
                TextButton(onClick = {
                    tabs = tabs + "New tab"; activeTab = tabs.lastIndex; go(url)
                }) {
                    Text("+", color = PlutoPurple)
                }
            }
            // URL bar.
            Row(Modifier.fillMaxWidth().padding(horizontal = 8.dp)) {
                OutlinedTextField(
                    value = url, onValueChange = { url = it },
                    singleLine = true,
                    keyboardOptions = KeyboardOptions(imeAction = ImeAction.Go),
                    keyboardActions = KeyboardActions(onGo = { go(url) }),
                    colors = OutlinedTextFieldDefaults.colors(
                        focusedBorderColor = PlutoAccent,
                        unfocusedBorderColor = PlutoHover,
                        focusedTextColor = Color.White,
                        unfocusedTextColor = Color.White
                    ),
                    modifier = Modifier.weight(1f)
                )
                Button(
                    onClick = { go(url) },
                    colors = ButtonDefaults.buttonColors(containerColor = PlutoAccent),
                    modifier = Modifier.padding(start = 8.dp)
                ) { Text("Go") }
            }
            if (loading) LinearProgressIndicator(
                color = PlutoAccent, trackColor = PlutoHover,
                modifier = Modifier.fillMaxWidth().padding(horizontal = 8.dp, vertical = 4.dp))
            Text(status, color = Color.White,
                modifier = Modifier.fillMaxWidth().background(PlutoHover)
                    .padding(horizontal = 12.dp, vertical = 8.dp))
            // Web content: engine frame (RGBA bitmap seam) blitted
            // into the SurfaceView. Vulkan surface is next stage.
            AndroidView(
                factory = { ctx ->
                    SurfaceView(ctx).apply {
                        val surfaceHolder = holder
                        surfaceHolder.addCallback(object : SurfaceHolder.Callback {
                            // Render-on-change: Choreographer checks the
                            // core frame sequence each vsync and only
                            // renders when it advanced (or size changed).
                            // Static page = zero renders/readbacks. The
                            // render itself runs on a single background
                            // thread so vsync/main never blocks on GPU
                            // readback; requests coalesce while busy.
                            @Volatile var running = false
                            @Volatile var surfaceW = 0
                            @Volatile var surfaceH = 0
                            @Volatile var sizeDirty = true
                            @Volatile var renderedSeq = -1L
                            @Volatile var failedSeq = -1L
                            @Volatile var failedAtMs = 0L
                            @Volatile var failedW = 0
                            @Volatile var failedH = 0
                            @Volatile var badHandleLogged = false
                            @Volatile var waitingFrameLogged = false
                            @Volatile var firstRenderLogged = false
                            @Volatile var navigatedOnce = false
                            // Bumped on surfaceDestroyed so a render
                            // still in flight for the old surface
                            // cannot post into / mark clean the new
                            // one.
                            @Volatile var surfaceGen = 0
                            var renderThread: java.util.concurrent.ExecutorService? = null
                            @Volatile var renderBusy = false
                            // Reused per surface size (render thread only).
                            var bitmap: Bitmap? = null
                            var pixels: IntArray? = null

                            val vsync = object : Choreographer.FrameCallback {
                                override fun doFrame(frameTimeNanos: Long) {
                                    if (!running) return
                                    Choreographer.getInstance().postFrameCallback(this)
                                    try {
                                        maybeRender()
                                    } catch (e: Exception) {
                                        Log.e(TAG, "maybeRender failed", e)
                                    }
                                }
                            }

                            // Record a failed frame for retry backoff.
                            // Stale-generation failures are dropped:
                            // they must not back off the new surface.
                            fun markFailed(seq: Long, w: Int, ht: Int, gen: Int) {
                                if (gen != surfaceGen) return
                                failedSeq = seq
                                failedAtMs = System.currentTimeMillis()
                                failedW = w
                                failedH = ht
                            }

                            fun maybeRender() {
                                if (renderBusy) return
                                val w = surfaceW; val ht = surfaceH
                                if (w <= 0 || ht <= 0) return
                                val seq = PlutoNative.frameSeq(handle)
                                if (seq < 0) {
                                    // Log once per surface, not 60x/sec:
                                    // a bad handle does not heal itself.
                                    if (!badHandleLogged) {
                                        badHandleLogged = true
                                        Log.e(TAG, "frameSeq bad handle $handle")
                                    }
                                    return
                                }
                                val retryDue = seq == failedSeq &&
                                    System.currentTimeMillis() - failedAtMs >= RETRY_MS
                                if (seq == 0L) {
                                    if (!waitingFrameLogged) {
                                        waitingFrameLogged = true
                                        Log.i(TAG, "waiting for first frame (seq=0)")
                                    }
                                    return // no frame yet; sizeDirty stays set
                                }
                                if (!sizeDirty && seq == renderedSeq) return
                                // Backoff applies even while sizeDirty:
                                // a failed render never clears it, so
                                // exempting sizeDirty here retried a
                                // broken first frame every vsync. A
                                // resize to a NEW size still retries
                                // once immediately (failed size differs);
                                // if that fails too, backoff resumes.
                                if (seq == failedSeq && !retryDue &&
                                    w == failedW && ht == failedH) return
                                val exec = renderThread ?: return
                                val gen = surfaceGen
                                renderBusy = true
                                try {
                                    exec.execute {
                                        try {
                                            renderOnce(w, ht, seq, gen)
                                        } catch (e: Exception) {
                                            Log.e(TAG, "render failed seq=$seq ${w}x$ht", e)
                                            markFailed(seq, w, ht, gen)
                                        } finally {
                                            renderBusy = false
                                        }
                                    }
                                } catch (e: RejectedExecutionException) {
                                    // surfaceDestroyed shut the executor
                                    // down between the null check and
                                    // execute(); do not wedge renderBusy.
                                    renderBusy = false
                                    Log.w(TAG, "render rejected, executor gone")
                                }
                            }

                            fun renderOnce(w: Int, ht: Int, seq: Long, gen: Int) {
                                if (!running || gen != surfaceGen) return
                                val rgba = PlutoNative.renderBitmap(handle, w, ht)
                                if (rgba == null || rgba.size != w * ht * 4) {
                                    Log.e(TAG, "renderBitmap null/wrong size seq=$seq " +
                                        "${w}x$ht got=${rgba?.size}")
                                    markFailed(seq, w, ht, gen)
                                    return
                                }
                                var bmp = bitmap
                                var px = pixels
                                if (bmp == null || bmp.width != w || bmp.height != ht) {
                                    bmp?.recycle()
                                    bmp = Bitmap.createBitmap(w, ht, Bitmap.Config.ARGB_8888)
                                    px = IntArray(w * ht)
                                    bitmap = bmp; pixels = px
                                }
                                for (i in px!!.indices) {
                                    val o = i * 4
                                    px[i] = (rgba[o + 3].toInt() and 0xff shl 24) or
                                        (rgba[o].toInt() and 0xff shl 16) or
                                        (rgba[o + 1].toInt() and 0xff shl 8) or
                                        (rgba[o + 2].toInt() and 0xff)
                                }
                                bmp!!.setPixels(px, 0, w, 0, 0, w, ht)
                                if (!running || gen != surfaceGen) return
                                val canvas = surfaceHolder.lockCanvas()
                                if (canvas == null) {
                                    Log.w(TAG, "lockCanvas null seq=$seq")
                                    markFailed(seq, w, ht, gen)
                                    return
                                }
                                try {
                                    canvas.drawBitmap(bmp!!, null, Rect(0, 0, w, ht), null)
                                } finally {
                                    surfaceHolder.unlockCanvasAndPost(canvas)
                                }
                                if (gen != surfaceGen) return
                                if (!firstRenderLogged) {
                                    firstRenderLogged = true
                                    Log.i(TAG, "first frame drawn seq=$seq ${w}x$ht")
                                }
                                renderedSeq = seq
                                if (surfaceW == w && surfaceH == ht) sizeDirty = false
                                failedSeq = -1L
                            }

                            override fun surfaceCreated(h: SurfaceHolder) {
                                Log.i(TAG, "surfaceCreated handle=$handle url=${urlState.value}")
                                renderThread = Executors.newSingleThreadExecutor()
                                running = true
                                sizeDirty = true
                                badHandleLogged = false
                                // Navigate once only: recreating the
                                // surface (background/foreground) must
                                // not reload the page and lose state.
                                // A failed navigate (bad handle) stays
                                // un-navigated and retries next create.
                                if (!navigatedOnce) {
                                    val r = PlutoNative.navigate(handle, urlState.value)
                                    Log.i(TAG, "initial navigate result=$r")
                                    if (r == 0) navigatedOnce = true
                                }
                                Choreographer.getInstance().postFrameCallback(vsync)
                            }
                            override fun surfaceChanged(h: SurfaceHolder, f: Int, w: Int, ht: Int) {
                                Log.i(TAG, "surfaceChanged ${w}x$ht")
                                surfaceW = w; surfaceH = ht
                                sizeDirty = true
                                PlutoNative.resize(handle, w, ht)
                            }
                            override fun surfaceDestroyed(h: SurfaceHolder) {
                                // Invalidate any in-flight render first.
                                surfaceGen++
                                running = false
                                Choreographer.getInstance().removeFrameCallback(vsync)
                                val exec = renderThread; renderThread = null
                                exec?.shutdown()
                                if (exec == null ||
                                    exec.awaitTermination(500, TimeUnit.MILLISECONDS)) {
                                    bitmap?.recycle(); bitmap = null; pixels = null
                                } else {
                                    Log.w(TAG, "render thread busy at destroy; bitmap not recycled")
                                }
                            }
                        })
                        setOnTouchListener { _, e ->
                            PlutoNative.touch(handle, e.actionMasked, e.x, e.y); true
                        }
                    }
                },
                modifier = Modifier.fillMaxSize().padding(top = 8.dp)
            )
        }
    }
}
