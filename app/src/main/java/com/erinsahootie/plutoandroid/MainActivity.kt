package com.erinsahootie.plutoandroid

/**
 * Browser shell UI: tab strip, address bar, navigation
 * controls, and the SurfaceView that displays engine frames.
 *
 * How the parts link: [MainActivity] owns the native handle
 * from [PlutoNative.create]; [MainActivity.PlutoChrome] wires
 * address-bar and button actions to [PlutoNative] calls, polls
 * [PlutoNative.frameSeq] on vsync, and blits
 * [PlutoNative.renderBitmap] damage into the SurfaceView.
 * Touch, pinch-zoom ([ZoomState]), scrollbars, and keyboard
 * input on that surface are forwarded back through
 * [PlutoNative] to the Rust core (`core/src/lib.rs`).
 */

import android.graphics.Bitmap
import android.graphics.Matrix
import android.graphics.Paint
import android.view.GestureDetector
import android.view.InputDevice
import android.view.MotionEvent
import android.view.ScaleGestureDetector
import android.view.VelocityTracker
import android.content.Intent
import android.os.Bundle
import android.util.Log
import android.view.Choreographer
import android.view.SurfaceHolder
import android.view.SurfaceView
import androidx.activity.ComponentActivity
import androidx.activity.enableEdgeToEdge
import androidx.activity.compose.setContent
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.gestures.scrollBy
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Density
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.PointerEventType
import androidx.compose.ui.input.pointer.PointerType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.positionChange
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.TimeUnit
import kotlin.math.roundToInt
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

// Pluto palette (house theme).
val PlutoBg = Color(0xFF2E2E2E)
val PlutoHover = Color(0xFF434343)
val PlutoAccent = Color(0xFF3E88FF)
val PlutoAccentSoft = Color(0xFFA1C0EB)
val PlutoPurple = Color(0xFFCF7DFF)

/**
 * Fixed tab-strip arrow. Tap pages one tab; press-and-hold
 * (past ~350ms) scrolls continuously until release or the
 * end of the strip. Dimmed and inert at its end.
 */
@Composable
private fun TabScrollArrow(
    label: String,
    description: String,
    enabled: Boolean,
    direction: Int,
    scrollState: ScrollState,
    stepPx: Int,
    holdStepPx: Float,
    onInteract: () -> Unit
) {
    var pressed by remember { mutableStateOf(false) }
    val scope = rememberCoroutineScope()
    Box(
        Modifier.width(36.dp).height(44.dp)
            .background(
                if (pressed) PlutoHover else Color.Transparent,
                RoundedCornerShape(8.dp))
            .semantics {
                role = Role.Button
                contentDescription = description
            }
            .pointerInput(enabled, direction) {
                if (!enabled) return@pointerInput
                detectTapGestures(onPress = {
                    pressed = true
                    try {
                    onInteract()
                    val pageJob = scope.launch {
                        scrollState.animateScrollTo(
                            (scrollState.value +
                                direction * stepPx)
                                .coerceIn(0, scrollState.maxValue))
                    }
                    val released = withTimeoutOrNull(350L) {
                        tryAwaitRelease()
                    }
                    if (released == null) {
                        // Held: continuous scroll till release.
                        pageJob.cancel()
                        val holdJob = scope.launch {
                            while (true) {
                                val moved = scrollState.scrollBy(
                                    direction * holdStepPx)
                                if (moved == 0f) break
                                delay(16L)
                            }
                        }
                        tryAwaitRelease()
                        holdJob.cancel()
                    }
                    } finally {
                        // Also runs when pointerInput(enabled)
                        // restarts mid-press (arrow hit its
                        // end): pressed must not stick lit.
                        pressed = false
                    }
                })
            },
        contentAlignment = Alignment.Center
    ) {
        Text(label, fontSize = 24.sp,
            color = if (enabled) Color.White
            else Color.White.copy(alpha = 0.25f))
    }
}

/**
 * Back / Forward arrow: big glyph, white when live, dim
 * grey when history has nowhere to go.
 */
@Composable
private fun NavArrow(label: String, enabled: Boolean,
                     onClick: () -> Unit) {
    IconButton(onClick = onClick, enabled = enabled,
        modifier = Modifier.size(36.dp)) {
        Text(label, fontSize = 30.sp,
            color = if (enabled) Color.White
                else Color(0xFF666666))
    }
}

/** Mouse hover enter/exit (touch/pen events ignored). */
private fun Modifier.mouseHover(onEnter: () -> Unit,
                                onExit: () -> Unit): Modifier =
    pointerInput(Unit) {
        awaitPointerEventScope {
            while (true) {
                val ev = awaitPointerEvent()
                if (ev.changes.none {
                        it.type == PointerType.Mouse })
                    continue
                when (ev.type) {
                    PointerEventType.Enter -> onEnter()
                    PointerEventType.Exit -> onExit()
                    else -> {}
                }
            }
        }
    }

/** Vertical swipe: onSwipe(total dy px) on release. */
private fun Modifier.verticalSwipe(
    onSwipe: (Float) -> Unit): Modifier =
    pointerInput(Unit) {
        var totalY = 0f
        detectVerticalDragGestures(
            onDragStart = { totalY = 0f },
            onVerticalDrag = { change, dy ->
                change.consume(); totalY += dy
            },
            onDragEnd = { onSwipe(totalY) })
    }

/**
 * Pinch-zoom transform over the rendered frame, plus the
 * display density used for the engine viewport.
 *
 * Two different scales, do not conflate:
 *  - density: engine viewport = surface / density, so CSS
 *    pixels are density-independent (mobile width ~400dp,
 *    readable text) while renderBitmap still renders at
 *    full surface pixels (core scale = width/viewport), so
 *    text stays crisp. Without this the viewport was the
 *    raw 1080px surface and pages rendered tiny-desktop.
 *  - scale/pan: visual pinch zoom (1x..5x) applied as a
 *    canvas matrix over the last frame; no engine relayout,
 *    redraw reuses the cached bitmap. Double-tap toggles
 *    2.5x / reset, Zoom button resets.
 */
class ZoomState {
    @Volatile var scale = 1f
    @Volatile var panX = 0f
    @Volatile var panY = 0f
    @Volatile var dirty = false
    @Volatile var density = 1f

    /** Keep the zoomed frame covering the surface (no gaps). */
    fun clampPan(w: Int, h: Int) {
        panX = panX.coerceIn(w - w * scale, 0f)
        panY = panY.coerceIn(h - h * scale, 0f)
    }
    /** Zoom keeping the focal point stationary on screen. */
    fun setScale(newScale: Float, fx: Float, fy: Float, w: Int, h: Int) {
        val ns = newScale.coerceIn(1f, 5f)
        if (ns == scale) return
        val ratio = ns / scale
        panX = fx - (fx - panX) * ratio
        panY = fy - (fy - panY) * ratio
        scale = ns
        clampPan(w, h)
        dirty = true
    }
    /** Pan the zoomed frame by a drag delta, then clamp. */
    fun panBy(dx: Float, dy: Float, w: Int, h: Int) {
        panX += dx; panY += dy
        clampPan(w, h)
        dirty = true
    }
    /** Return to 1x zoom with no pan (Zoom button / double-tap). */
    fun reset() {
        scale = 1f; panX = 0f; panY = 0f; dirty = true
    }
}

/**
 * Single-activity shell. Creates the native browser handle,
 * hosts the Compose chrome ([PlutoChrome]), and destroys the
 * handle with the activity. Incoming VIEW intents (links
 * opened from other apps) are captured for the chrome to
 * navigate to.
 */
class MainActivity : ComponentActivity() {
    companion object {
        private const val TAG = "pluto"
        // Failed render (e.g. GPU not up yet) retries the same
        // frame at most this often instead of every vsync.
        private const val RETRY_MS = 1000L
        // Rotation fires surfaceChanged several times (window
        // resize + chrome relayout: 1080x1771 -> 1853 -> 1886
        // in one flip). Sending every one to the engine meant
        // a full re-layout per intermediate size, plus a full
        // GPU render+readback of the OLD frame at each size,
        // all serialized — seconds of black/stale canvas in
        // both directions. Coalesce: only the size that
        // survives this quiet window reaches the engine; the
        // cached bitmap is stretched to the new surface
        // immediately as the interim frame.
        private const val RESIZE_DEBOUNCE_MS = 120L
        // After a resize, wait this long for the re-laid-out
        // frame before fetching the old frame at the new size
        // (a static page may never emit a new seq).
        private const val RESIZE_FRAME_WAIT_MS = 700L
        // Scrollbar auto-hide: with touch input it shows only
        // while scrolling (drag / fling / scrollbar drag) and
        // fades this long after the last scroll activity.
        // Once mouse input is detected it stays visible.
        private const val SCROLLBAR_HIDE_MS = 1200L
        // Tab strip auto-hide: it slides down from the top
        // on an event (Tabs button tap / swipe down, swipe
        // down from the content top edge at scroll-top,
        // mouse hover at the top) and slides back up this
        // long after the last tab interaction, unless the
        // mouse is hovering it. Page drag-scroll hides it
        // immediately. Tabs sit next to (below) the address
        // bar. Full-canvas option: the address bar joins
        // the same auto-hide, leaving the whole screen to
        // the page; top-edge swipe / mouse hover at the
        // top brings both back.
        private const val TABS_HIDE_MS = 4000L
    }
    private var handle: Long = -1
    // http/https link from another app (VIEW intent, cold
    // start or onNewIntent via singleTop). Compose consumes
    // it (navigate + clear); state so a warm-start link
    // recomposes instead of being read once and lost.
    private var incomingUrl by mutableStateOf<String?>(null)

    /** Record an http(s) VIEW-intent URL for the chrome. */
    private fun captureViewIntent(intent: Intent?) {
        if (intent?.action == Intent.ACTION_VIEW) {
            val u = intent.dataString
            if (!u.isNullOrBlank()) {
                Log.i(TAG, "VIEW intent url=$u")
                incomingUrl = u
            }
        }
    }

    /** Warm start: a new VIEW link arrives while running. */
    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        captureViewIntent(intent)
    }

    /** Create the native handle and install the Compose UI. */
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        captureViewIntent(intent)
        handle = PlutoNative.create(1080, 2400, filesDir.absolutePath)
        Log.i(TAG, "create handle=$handle dataDir=${filesDir.absolutePath}")
        if (handle < 0) Log.e(TAG, "PlutoNative.create failed")
        // Edge-to-edge + safeDrawing padding in the chrome:
        // the tab strip can never slide under the status
        // clock, whatever the theme/decor does.
        enableEdgeToEdge()
        setContent {
            // Cap font scale: at huge accessibility scales
            // sp text blew the chrome up until tabs/address
            // were unusable (device screenshot 2026-12-23).
            // 1.3 keeps text large/readable, layout intact.
            val d = LocalDensity.current
            CompositionLocalProvider(LocalDensity provides
                Density(d.density, d.fontScale.coerceAtMost(1.3f))) {
                PlutoChrome()
            }
        }
    }

    /** Destroy the native handle with the activity. */
    override fun onDestroy() {
        if (handle >= 0) PlutoNative.destroy(handle)
        // Reset so a stale handle cannot alias a later browser
        // reusing this slot in-process.
        handle = -1
        super.onDestroy()
    }

    /**
     * The whole browser chrome: auto-hiding tab strip,
     * address bar with Back/Forward/Reload, loading and
     * error status, and the engine SurfaceView with its
     * gesture, scrollbar, and render-on-change plumbing.
     * Every control here drives [PlutoNative]; page pixels
     * only ever arrive via [PlutoNative.renderBitmap].
     */
    @Composable
    private fun PlutoChrome() {
        var url by rememberSaveable { mutableStateOf("https://example.com") }
        // AndroidView factory runs once; read the URL through
        // this state so surfaceCreated never sees a stale value.
        val urlState = rememberUpdatedState(url)
        var tabs by rememberSaveable(
            saver = listSaver(save = { it.value },
                restore = { mutableStateOf(it) })) {
            mutableStateOf(listOf("Example")) }
        var activeTab by rememberSaveable { mutableIntStateOf(0) }
        var status by remember { mutableStateOf("Loading https://example.com …") }
        var loading by remember { mutableStateOf(true) }
        var loadFailed by remember { mutableStateOf(false) }
        // Session history (core-owned, commit-recorded):
        // polled below, drives the ‹ › buttons and whether
        // system Back traverses or exits the app.
        var canBack by remember { mutableStateOf(false) }
        var canForward by remember { mutableStateOf(false) }
        // Address field focus: committed URLs (link clicks,
        // Back/Forward, redirects) sync into the field only
        // while the user is not typing in it.
        var urlFocused by remember { mutableStateOf(false) }
        val urlFocusedState = rememberUpdatedState(urlFocused)
        val activeTabState = rememberUpdatedState(activeTab)
        val zoomState = remember { ZoomState() }
        var zoomUi by remember { mutableFloatStateOf(1f) }
        // Scrollbar state from core: x, y, maxX, maxY,
        // viewportW, viewportH (CSS px).
        var scrollUi by remember { mutableStateOf<FloatArray?>(null) }
        val scrollUiState = rememberUpdatedState(scrollUi)
        // Scrollbar visibility: touch = show only while
        // scrolling, fade out SCROLLBAR_HIDE_MS after the
        // last activity; mouse detected = always show
        // (latched for the session, desktop-style).
        var mouseDetected by remember { mutableStateOf(false) }
        // Finger drag / fling / scrollbar drag in progress.
        var scrollInteracting by remember { mutableStateOf(false) }
        var lastScrollAt by remember { mutableLongStateOf(0L) }
        var scrollbarVisible by remember { mutableStateOf(false) }
        LaunchedEffect(mouseDetected, scrollInteracting, lastScrollAt) {
            if (mouseDetected || scrollInteracting) {
                scrollbarVisible = true
            } else if (lastScrollAt > 0L) {
                delay(SCROLLBAR_HIDE_MS)
                scrollbarVisible = false
            }
        }
        val scrollbarAlpha by animateFloatAsState(
            if (scrollbarVisible) 1f else 0f, tween(250))
        // Tab strip auto-hide (see TABS_HIDE_MS). Starts
        // visible so it is discoverable, then slides up.
        // It is an overlay over the content top, NOT in
        // the Column: showing/hiding must not resize the
        // SurfaceView, or every toggle would send the
        // engine a resize + full re-layout (the rotation
        // thrash). Tabs slide down from under the address
        // bar; full-canvas hides both (see below).
        var tabsVisible by remember { mutableStateOf(true) }
        // Full-canvas option (persisted): address bar
        // auto-hides together with the tab strip.
        val chromePrefs = remember {
            getSharedPreferences("pluto-chrome", MODE_PRIVATE) }
        var fullCanvas by remember { mutableStateOf(
            chromePrefs.getBoolean("fullCanvas", false)) }
        var tabsInteractAt by remember {
            mutableLongStateOf(System.currentTimeMillis()) }
        var tabsHover by remember { mutableStateOf(false) }
        // Tab strip horizontal scroll (touch drag / fling,
        // no scrollbar drawn): fixed ‹ › arrows at both
        // ends of the bar page it by one tab width.
        val tabScrollState = rememberScrollState()
        val tabScrollStepPx = with(LocalDensity.current) {
            186.dp.roundToPx() }
        val tabHoldStepPx = with(LocalDensity.current) {
            8.dp.toPx() }
        var tabCountSeen by remember { mutableIntStateOf(1) }
        fun showTabs(why: String) {
            if (!tabsVisible) Log.i(TAG, "tabs show ($why)")
            tabsVisible = true
            tabsInteractAt = System.currentTimeMillis()
        }
        fun hideTabs(why: String) {
            if (tabsVisible) Log.i(TAG, "tabs hide ($why)")
            tabsVisible = false
            tabsHover = false
        }
        // Mouse left a tab control: auto-hide timer runs
        // from now (shared by Tabs button + tab strip).
        fun endTabsHover() {
            tabsHover = false
            tabsInteractAt = System.currentTimeMillis()
        }
        LaunchedEffect(tabsVisible, tabsInteractAt, tabsHover,
            scrollInteracting, urlFocused) {
            if (!tabsVisible) return@LaunchedEffect
            if (urlFocused) return@LaunchedEffect
            if (scrollInteracting) {
                hideTabs("page scroll")
                return@LaunchedEffect
            }
            if (tabsHover) return@LaunchedEffect
            delay(TABS_HIDE_MS)
            hideTabs("auto-hide")
        }
        // Dragging the tab strip counts as tab interaction:
        // keep it up while scrolling (auto-hide restarts
        // from the last scroll touch).
        LaunchedEffect(tabScrollState.isScrollInProgress) {
            if (tabScrollState.isScrollInProgress)
                showTabs("tab scroll")
        }
        // A newly added tab lands at the far right; scroll
        // it into view instead of leaving it off screen.
        LaunchedEffect(tabs.size) {
            if (tabs.size > tabCountSeen &&
                activeTab == tabs.lastIndex)
                // maxValue may not include the new tab yet
                // (layout pending); aim by tab-width estimate,
                // clamped by the scroll state itself.
                tabScrollState.animateScrollTo(
                    tabScrollStepPx * tabs.lastIndex)
            tabCountSeen = tabs.size
        }
        // For the SurfaceView factory (top-edge swipe /
        // mouse hover at the content top reveal the tabs).
        val onRevealTabs = rememberUpdatedState<() -> Unit>({
            showTabs("top edge")
        })
        // Callbacks for the SurfaceView factory (touch /
        // hover / generic-motion listeners live there).
        val onMouseDetected = rememberUpdatedState<() -> Unit>({
            if (!mouseDetected) {
                mouseDetected = true
                Log.i(TAG, "mouse input detected, scrollbar pinned visible")
            }
        })
        val onScrollInteracting = rememberUpdatedState<(Boolean) -> Unit>({
            scrollInteracting = it
            if (!it) lastScrollAt = System.currentTimeMillis()
        })
        val setZoomUi = rememberUpdatedState<(Float) -> Unit>({ zoomUi = it })
        fun go(u: String) {
            // New page starts unzoomed; pinch zoom is a
            // view transform on the old page, not the site.
            zoomState.reset(); zoomUi = 1f
            loading = true; loadFailed = false
            status = "Loading $u …"
            val r = PlutoNative.navigate(handle, u)
            Log.i(TAG, "navigate url=$u result=$r")
            if (r != 0) { loading = false; status = "Failed to start load (result $r): $u" }
        }
        fun goHistory(back: Boolean) {
            val r = if (back) PlutoNative.goBack(handle)
                else PlutoNative.goForward(handle)
            Log.i(TAG, "goHistory back=$back result=$r")
            if (r == 0) {
                zoomState.reset(); zoomUi = 1f
                loading = true; loadFailed = false
                status = if (back) "Going back …"
                    else "Going forward …"
            } else status = if (back) "Nothing to go back to"
                else "Nothing to go forward to"
        }
        // Reload the page core is on (or retry the last
        // failed typed navigation). Deliberately not
        // go(url): the address field may hold unsubmitted
        // text, and reloading must never navigate to it.
        fun reload() {
            zoomState.reset(); zoomUi = 1f
            loading = true; loadFailed = false
            status = "Reloading …"
            val r = PlutoNative.reload(handle)
            Log.i(TAG, "reload result=$r")
            if (r != 0) {
                loading = false
                status = "Nothing to reload"
            }
        }
        // External VIEW link (cold or warm start): load it
        // in this tab/history. Cold start may also fire the
        // surfaceCreated initial navigate at the default
        // URL first; this navigate lands after and wins.
        LaunchedEffect(incomingUrl) {
            incomingUrl?.let { u ->
                url = u
                go(u)
                incomingUrl = null
            }
        }
        // System Back traverses history while there is
        // somewhere to go; at the oldest entry it falls
        // through to the default (exit), like other browsers.
        // Fully qualified: same scope-ambiguity family as the
        // AnimatedVisibility fix, no import to resolve wrong.
        androidx.activity.compose.BackHandler(enabled = canBack) {
            goHistory(back = true)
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
                        }
                        PlutoNative.scrollState(handle)?.let { bytes ->
                            if (bytes.size >= 24) {
                                val buf = java.nio.ByteBuffer.wrap(bytes)
                                    .order(java.nio.ByteOrder.LITTLE_ENDIAN)
                                val st = FloatArray(6) { buf.getFloat(it * 4) }
                                val prev = scrollUi
                                if (prev == null || !prev.contentEquals(st)) {
                                    scrollUi = st
                                    // Actual scroll movement (drag,
                                    // fling, anchor jump, reset on
                                    // navigate) counts as activity:
                                    // keeps the scrollbar up, then
                                    // the hide timer runs from here.
                                    // First state (prev == null) is
                                    // not activity: start hidden.
                                    if (prev != null &&
                                        kotlin.math.abs(st[1] - prev[1]) > 0.5f)
                                        lastScrollAt =
                                            System.currentTimeMillis()
                                }
                            }
                        }
                        val u = PlutoNative.currentUrl(handle)
                        if (!u.isNullOrBlank() && u != lastUrl) {
                            lastUrl = u
                            Log.i(TAG, "currentUrl=$u")
                            if (loading) status = "Loading $u …"
                            // Keep the address bar honest after
                            // link clicks / Back / redirects,
                            // without fighting live typing.
                            if (!urlFocusedState.value) url = u
                        }
                        // Core-owned load state: commit/failure
                        // clears it even when the title never
                        // changes (reload, same-title pages).
                        when (PlutoNative.loadState(handle)) {
                            1 -> if (!loading) {
                                loading = true; loadFailed = false
                                status = "Loading …"
                            }
                            2 -> if (loading || !loadFailed) {
                                loading = false; loadFailed = true
                                val err = PlutoNative.loadError(handle)
                                status = "Load failed" +
                                    if (err.isNullOrBlank()) ""
                                    else ": $err"
                                Log.w(TAG, "load failed: $err")
                            }
                            else -> if (loading) {
                                loading = false
                                status = "Loaded" +
                                    (lastTitle?.let { ": $it" } ?: "")
                            }
                        }
                        val hs = PlutoNative.historyState(handle)
                        val nb = (hs and 1) != 0
                        val nf = (hs and 2) != 0
                        if (nb != canBack || nf != canForward) {
                            canBack = nb; canForward = nf
                            Log.i(TAG, "history canBack=$nb canForward=$nf")
                        }
                    }
                    handler.postDelayed(this, 150)
                }
            }
            handler.postDelayed(poll, 150)
            onDispose { handler.removeCallbacks(poll) }
        }
        Box(Modifier.fillMaxSize().background(PlutoBg)
            .windowInsetsPadding(WindowInsets.safeDrawing)) {
            // URL bar overlay at the top; the tab strip
            // auto-hides next to it (below it, over the
            // content top). Normally the address bar stays
            // pinned and content is padded below it; in
            // full-canvas mode it auto-hides with the tabs
            // and content takes the whole screen. Tabs
            // button: tap toggles, swipe down reveals /
            // swipe up hides, mouse hover reveals.
            androidx.compose.animation.AnimatedVisibility(
                visible = !fullCanvas || tabsVisible || urlFocused,
                enter = slideInVertically(tween(250)) { -it } + fadeIn(tween(250)),
                exit = slideOutVertically(tween(250)) { -it } + fadeOut(tween(250)),
                modifier = Modifier.align(Alignment.TopCenter)
                    .fillMaxWidth()
            ) {
            Row(Modifier.fillMaxWidth().background(PlutoBg)
                .padding(horizontal = 8.dp, vertical = 4.dp)
                .mouseHover(
                    onEnter = { tabsHover = true },
                    onExit = { endTabsHover() }),
                verticalAlignment = Alignment.CenterVertically) {
                NavArrow("‹", canBack) { goHistory(back = true) }
                NavArrow("›", canForward) { goHistory(back = false) }
                Surface(
                    color = if (tabsVisible) PlutoAccent else PlutoHover,
                    shape = RoundedCornerShape(8.dp),
                    modifier = Modifier.padding(end = 8.dp)
                        .border(2.dp, Color.White, RoundedCornerShape(8.dp))
                        .pointerInput(Unit) {
                            detectTapGestures(onTap = {
                                if (tabsVisible) hideTabs("Tabs tap")
                                else showTabs("Tabs tap")
                            })
                        }
                        .verticalSwipe { totalY ->
                            if (totalY > 40f) showTabs("Tabs swipe down")
                            else if (totalY < -40f) hideTabs("Tabs swipe up")
                        }
                        .mouseHover(
                            onEnter = {
                                tabsHover = true
                                showTabs("mouse hover Tabs")
                            },
                            onExit = { endTabsHover() })
                ) {
                    Text((if (tabsVisible) "▲ Tabs" else "▼ Tabs") +
                        if (tabs.size > 1) " (${tabs.size})" else "",
                        color = Color.White, fontSize = 18.sp,
                        modifier = Modifier.padding(
                            horizontal = 12.dp, vertical = 6.dp))
                }
                // Full-canvas toggle: ON = address bar
                // auto-hides with the tabs (whole screen
                // page, top-edge swipe brings chrome back);
                // OFF = address bar pinned.
                Surface(
                    color = if (fullCanvas) PlutoAccent else PlutoHover,
                    shape = RoundedCornerShape(8.dp),
                    modifier = Modifier.padding(end = 8.dp)
                        .border(2.dp, Color.White, RoundedCornerShape(8.dp))
                        .clickable {
                            fullCanvas = !fullCanvas
                            chromePrefs.edit()
                                .putBoolean("fullCanvas", fullCanvas)
                                .apply()
                            Log.i(TAG, "fullCanvas=$fullCanvas")
                            showTabs("Full toggle")
                        }
                        .semantics {
                            role = Role.Switch
                            contentDescription =
                                "Full canvas, address bar auto-hide"
                        }
                ) {
                    Text(if (fullCanvas) "⛶ Full" else "⛶",
                        color = Color.White, fontSize = 18.sp,
                        modifier = Modifier.padding(
                            horizontal = 10.dp, vertical = 6.dp))
                }
                Surface(
                    color = PlutoBg,
                    shape = RoundedCornerShape(8.dp),
                    modifier = Modifier.weight(1f).height(44.dp)
                        .border(2.dp,
                            if (urlFocused) PlutoAccent
                            else PlutoHover,
                            RoundedCornerShape(8.dp))
                ) {
                    Row(verticalAlignment =
                        Alignment.CenterVertically) {
                        BasicTextField(
                            value = url,
                            onValueChange = { url = it },
                            singleLine = true,
                            textStyle = LocalTextStyle.current
                                .copy(fontSize = 16.sp,
                                    color = Color.White),
                            cursorBrush = SolidColor(PlutoAccent),
                            keyboardOptions = KeyboardOptions(
                                imeAction = ImeAction.Go),
                            keyboardActions = KeyboardActions(
                                onGo = {
                                    go(url); hideTabs("Go") }),
                            modifier = Modifier.weight(1f)
                                .padding(start = 12.dp)
                                .onFocusChanged {
                                    urlFocused = it.isFocused })
                        // Trailing button swaps with focus:
                        // typing shows Go (→), at rest it is
                        // Reload (⟳) — the field already
                        // shows the loaded URL then, so Go
                        // would only re-navigate to it, and
                        // the swap costs no address width.
                        // Reload stays live while loading:
                        // re-tapping restarts a stuck load.
                        if (urlFocused) {
                            IconButton(
                                onClick = { go(url); hideTabs("Go") },
                                modifier = Modifier.size(36.dp)
                                    .semantics {
                                        contentDescription = "Go"
                                    }
                            ) {
                                Text("→", color = Color(0xFF9E9E9E),
                                    fontSize = 22.sp)
                            }
                        } else {
                            IconButton(
                                onClick = { reload() },
                                modifier = Modifier.size(36.dp)
                                    .semantics {
                                        contentDescription =
                                            "Reload page"
                                    }
                            ) {
                                Text("⟳", color = Color.White,
                                    fontSize = 22.sp)
                            }
                        }
                    }
                }
            }
            }
            // Loading bar + status live at the bottom of the
            // content (overlay below), only while fetching /
            // actively loading, small. Nothing at rest.
            // Web content: engine frame (RGBA bitmap seam) blitted
            // into the SurfaceView. Vulkan surface is next stage.
            Box(Modifier.fillMaxSize()
                .padding(top = if (fullCanvas) 0.dp else 60.dp)) {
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
                            // Last fetched frame (render thread only).
                            // Kept across size changes AND surface
                            // destroy/recreate: it is the interim
                            // frame stretched to the new surface
                            // while the engine re-lays out.
                            @Volatile var bitmap: Bitmap? = null
                            // Resize coalescing state.
                            val resizeHandler = android.os.Handler(
                                android.os.Looper.getMainLooper())
                            @Volatile var resizePending = false
                            @Volatile var sentVw = 0
                            @Volatile var sentVh = 0
                            @Volatile var seqAtResize = -1L
                            @Volatile var resizeSentAtMs = 0L
                            @Volatile var interimDirty = false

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
                                var fetchNeeded = sizeDirty || seq != renderedSeq
                                // While a resize is still coalescing,
                                // or the engine has not yet emitted
                                // the re-laid-out frame, fetching
                                // would render+readback the OLD
                                // frame at a throwaway size (the
                                // rotation slowdown). Stretch the
                                // cached bitmap instead; fetch once
                                // the new seq lands, or after the
                                // wait expires (static page).
                                if (fetchNeeded && bitmap != null &&
                                    seq == renderedSeq &&
                                    (resizePending ||
                                        (seq <= seqAtResize &&
                                            System.currentTimeMillis() -
                                                resizeSentAtMs <
                                                RESIZE_FRAME_WAIT_MS))) {
                                    fetchNeeded = false
                                }
                                if (!fetchNeeded && !zoomState.dirty &&
                                    !interimDirty) return
                                // Backoff applies even while sizeDirty:
                                // a failed render never clears it, so
                                // exempting sizeDirty here retried a
                                // broken first frame every vsync. A
                                // resize to a NEW size still retries
                                // once immediately (failed size differs);
                                // if that fails too, backoff resumes.
                                if (fetchNeeded && seq == failedSeq && !retryDue &&
                                    w == failedW && ht == failedH) return
                                val exec = renderThread ?: return
                                val gen = surfaceGen
                                renderBusy = true
                                try {
                                    exec.execute {
                                        try {
                                            renderOnce(w, ht, seq, gen, fetchNeeded)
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

                            fun renderOnce(w: Int, ht: Int, seq: Long, gen: Int, fetch: Boolean) {
                                if (!running || gen != surfaceGen) return
                                val zScale = zoomState.scale
                                val zPanX = zoomState.panX
                                val zPanY = zoomState.panY
                                if (!fetch && bitmap != null) {
                                    // Zoom-only or interim redraw:
                                    // reuse the cached frame (drawFrame
                                    // stretches it to the surface),
                                    // no engine render/readback.
                                    drawFrame(w, ht, seq, gen, zScale, zPanX, zPanY)
                                    if (surfaceW == w && surfaceH == ht)
                                        interimDirty = false
                                    return
                                }
                                val fetchStart = System.currentTimeMillis()
                                // Damage-encoded frame: 16-byte LE
                                // header (x,y,w,h dirty rect) +
                                // that rect's RGBA rows. Only the
                                // dirty region crosses JNI, gets
                                // copied, and gets drawn.
                                val enc = PlutoNative.renderBitmap(handle, w, ht)
                                if (enc == null || enc.size < 16) {
                                    Log.e(TAG, "renderBitmap null/short seq=$seq " +
                                        "${w}x$ht got=${enc?.size}")
                                    markFailed(seq, w, ht, gen)
                                    return
                                }
                                val hdr = java.nio.ByteBuffer.wrap(enc, 0, 16)
                                    .order(java.nio.ByteOrder.LITTLE_ENDIAN)
                                val dx = hdr.int; val dy = hdr.int
                                val dw = hdr.int; val dh = hdr.int
                                if (dw < 0 || dh < 0 || dx < 0 || dy < 0 ||
                                    dx + dw > w || dy + dh > ht ||
                                    enc.size != 16 + dw * dh * 4) {
                                    Log.e(TAG, "renderBitmap bad damage " +
                                        "$dx,$dy ${dw}x$dh for ${w}x$ht " +
                                        "bytes=${enc.size}")
                                    markFailed(seq, w, ht, gen)
                                    return
                                }
                                if (dw == 0 || dh == 0) {
                                    // Frame identical to the last:
                                    // no copy, no surface draw.
                                    Log.i(TAG, "fetch seq=$seq damage=none")
                                    if (gen != surfaceGen) return
                                    renderedSeq = seq
                                    if (surfaceW == w && surfaceH == ht) {
                                        sizeDirty = false; interimDirty = false
                                    }
                                    failedSeq = -1L
                                    return
                                }
                                var bmp = bitmap
                                val fullFrame = dx == 0 && dy == 0 &&
                                    dw == w && dh == ht
                                if (bmp == null || bmp.width != w ||
                                    bmp.height != ht || fullFrame) {
                                    if (!fullFrame) {
                                        // Region update but no cached
                                        // frame at this size to patch:
                                        // cannot composite — treat as
                                        // failure so backoff retries;
                                        // core sends full after a size
                                        // change, so this is a bug path.
                                        Log.e(TAG, "damage region without " +
                                            "cached ${w}x$ht frame")
                                        markFailed(seq, w, ht, gen)
                                        return
                                    }
                                    // Do not recycle the old bitmap
                                    // until the new frame is in hand:
                                    // it stays the interim frame if
                                    // anything below fails.
                                    if (bmp == null || bmp.width != w ||
                                        bmp.height != ht) {
                                        bmp = Bitmap.createBitmap(
                                            w, ht, Bitmap.Config.ARGB_8888)
                                    }
                                    // ARGB_8888 buffer layout is
                                    // RGBA bytes: copies straight in.
                                    bmp.copyPixelsFromBuffer(
                                        java.nio.ByteBuffer.wrap(
                                            enc, 16, dw * dh * 4))
                                    bitmap = bmp
                                } else {
                                    // Patch only the dirty rect into
                                    // the cached frame.
                                    val region = Bitmap.createBitmap(
                                        dw, dh, Bitmap.Config.ARGB_8888)
                                    region.copyPixelsFromBuffer(
                                        java.nio.ByteBuffer.wrap(
                                            enc, 16, dw * dh * 4))
                                    android.graphics.Canvas(bmp)
                                        .drawBitmap(region, dx.toFloat(),
                                            dy.toFloat(), null)
                                    region.recycle()
                                }
                                Log.i(TAG, "fetch seq=$seq damage=${dw}x$dh" +
                                    "@$dx,$dy of ${w}x$ht in " +
                                    "${System.currentTimeMillis() - fetchStart}ms")
                                drawFrame(w, ht, seq, gen, zScale, zPanX, zPanY,
                                    if (fullFrame) null
                                    else android.graphics.Rect(dx, dy, dx + dw, dy + dh))
                                if (gen != surfaceGen) return
                                renderedSeq = seq
                                if (surfaceW == w && surfaceH == ht) {
                                    sizeDirty = false; interimDirty = false
                                }
                                failedSeq = -1L
                            }

                            // damage: dirty rect in frame px, or
                            // null for a full draw. A damage draw
                            // locks only that region of the
                            // surface (transformed by stretch +
                            // zoom + pan, padded for filtering)
                            // and does not clear to black first.
                            fun drawFrame(w: Int, ht: Int, seq: Long, gen: Int,
                                          zScale: Float, zPanX: Float, zPanY: Float,
                                          damage: android.graphics.Rect? = null) {
                                val bmp = bitmap ?: return
                                if (!running || gen != surfaceGen) return
                                val sx = zScale * w / bmp.width
                                val sy = zScale * ht / bmp.height
                                val dirty = damage?.let { d ->
                                    val pad = 2
                                    android.graphics.Rect(
                                        (d.left * sx + zPanX).toInt() - pad,
                                        (d.top * sy + zPanY).toInt() - pad,
                                        (d.right * sx + zPanX).toInt() + pad + 1,
                                        (d.bottom * sy + zPanY).toInt() + pad + 1)
                                        .apply {
                                            intersect(0, 0, w, ht)
                                        }
                                }
                                val canvas = if (dirty != null && !dirty.isEmpty)
                                    surfaceHolder.lockCanvas(dirty)
                                else surfaceHolder.lockCanvas()
                                if (canvas == null) {
                                    Log.w(TAG, "lockCanvas null seq=$seq")
                                    markFailed(seq, w, ht, gen)
                                    return
                                }
                                try {
                                    if (dirty == null)
                                        canvas.drawColor(android.graphics.Color.BLACK)
                                    val m = Matrix()
                                    // Stretch a cached frame from the
                                    // old surface size to this one
                                    // (interim rotation frame); a
                                    // same-size frame scales by 1.
                                    m.postScale(sx, sy)
                                    m.postTranslate(zPanX, zPanY)
                                    canvas.drawBitmap(bmp, m,
                                        Paint(Paint.FILTER_BITMAP_FLAG))
                                } finally {
                                    surfaceHolder.unlockCanvasAndPost(canvas)
                                }
                                if (gen != surfaceGen) return
                                if (!firstRenderLogged) {
                                    firstRenderLogged = true
                                    Log.i(TAG, "first frame drawn seq=$seq ${w}x$ht")
                                }
                                // Clear only if zoom did not move
                                // again while we were drawing.
                                if (zoomState.scale == zScale &&
                                    zoomState.panX == zPanX &&
                                    zoomState.panY == zPanY) zoomState.dirty = false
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
                            // Send the coalesced resize to the
                            // engine (main thread). Only a viewport
                            // that actually changed is sent.
                            fun sendResize(vw: Int, vh: Int, gen: Int) {
                                if (gen != surfaceGen || !running) return
                                resizePending = false
                                if (vw == sentVw && vh == sentVh) {
                                    Log.i(TAG, "resize ${vw}x$vh unchanged, skipped")
                                    return
                                }
                                sentVw = vw; sentVh = vh
                                seqAtResize = PlutoNative.frameSeq(handle)
                                resizeSentAtMs = System.currentTimeMillis()
                                sizeDirty = true
                                Log.i(TAG, "resize viewport=${vw}x$vh seq=$seqAtResize")
                                PlutoNative.resize(handle, vw, vh)
                            }

                            override fun surfaceChanged(h: SurfaceHolder, f: Int, w: Int, ht: Int) {
                                if (w == surfaceW && ht == surfaceH) return
                                // Engine viewport in dp, not raw
                                // pixels: mobile-width layout,
                                // readable text, crisp render.
                                val density = resources.displayMetrics.density
                                    .coerceIn(1f, 4f)
                                zoomState.density = density
                                zoomState.clampPan(w, ht)
                                val vw = (w / density).roundToInt().coerceAtLeast(1)
                                val vh = (ht / density).roundToInt().coerceAtLeast(1)
                                Log.i(TAG, "surfaceChanged ${w}x$ht density=$density viewport=${vw}x$vh")
                                surfaceW = w; surfaceH = ht
                                // Interim: stretch the cached frame
                                // to the new surface on the next
                                // vsync instead of sitting black /
                                // stale while the engine re-lays out.
                                interimDirty = true
                                val gen = surfaceGen
                                resizeHandler.removeCallbacksAndMessages(null)
                                if (sentVw == 0) {
                                    // First size: no debounce, do
                                    // not delay first layout.
                                    sendResize(vw, vh, gen)
                                } else {
                                    resizePending = true
                                    resizeHandler.postDelayed(
                                        { sendResize(vw, vh, gen) },
                                        RESIZE_DEBOUNCE_MS)
                                }
                            }
                            override fun surfaceDestroyed(h: SurfaceHolder) {
                                // Invalidate any in-flight render first.
                                surfaceGen++
                                running = false
                                resizePending = false
                                resizeHandler.removeCallbacksAndMessages(null)
                                Choreographer.getInstance().removeFrameCallback(vsync)
                                val exec = renderThread; renderThread = null
                                exec?.shutdown()
                                if (exec != null &&
                                    !exec.awaitTermination(500, TimeUnit.MILLISECONDS)) {
                                    Log.w(TAG, "render thread busy at destroy")
                                }
                                // Keep the cached bitmap: if the
                                // surface recreates (rotation can
                                // destroy/recreate it), it is the
                                // interim frame, not a black canvas.
                                interimDirty = true
                                sizeDirty = true
                                surfaceW = 0; surfaceH = 0
                            }
                        })
                        val scaleDetector = ScaleGestureDetector(ctx,
                            object : ScaleGestureDetector.SimpleOnScaleGestureListener() {
                                override fun onScale(d: ScaleGestureDetector): Boolean {
                                    zoomState.setScale(zoomState.scale * d.scaleFactor,
                                        d.focusX, d.focusY, width, height)
                                    setZoomUi.value(zoomState.scale)
                                    return true
                                }
                            })
                        // Second tap of a double-tap must not
                        // also click the page (zooming a link
                        // navigated it). First tap still clicks:
                        // delaying it for tap-confirm would make
                        // every link feel laggy.
                        var suppressTap = false
                        val tapDetector = GestureDetector(ctx,
                            object : GestureDetector.SimpleOnGestureListener() {
                                override fun onDoubleTapEvent(e: MotionEvent): Boolean {
                                    if (e.actionMasked ==
                                        MotionEvent.ACTION_DOWN)
                                        suppressTap = true
                                    return super.onDoubleTapEvent(e)
                                }
                                override fun onDoubleTap(e: MotionEvent): Boolean {
                                    if (zoomState.scale > 1.01f) zoomState.reset()
                                    else zoomState.setScale(2.5f, e.x, e.y, width, height)
                                    setZoomUi.value(zoomState.scale)
                                    Log.i(TAG, "double-tap zoom=${zoomState.scale}")
                                    return true
                                }
                            })
                        var lastX = 0f; var lastY = 0f
                        var downX = 0f; var downY = 0f; var downAt = 0L
                        // Finger-drag scrolling (unzoomed): a
                        // drag past touch slop cancels the page
                        // pointer and becomes wheel deltas; a
                        // tap still clicks through. Fling keeps
                        // scrolling with decaying velocity.
                        var dragScrolling = false
                        var pinchActive = false
                        // Swipe down from the content top edge
                        // (at scroll-top, where a downward
                        // drag cannot scroll the page anyway)
                        // slides the tabs out instead of
                        // scrolling; the rest of that gesture
                        // is suppressed.
                        var edgeReveal = false
                        var velocity: VelocityTracker? = null
                        var flingVelY = 0f
                        var flingVelX = 0f
                        val flingStep = object : Runnable {
                            override fun run() {
                                if (!isAttachedToWindow) {
                                    flingVelX = 0f; flingVelY = 0f
                                    onScrollInteracting.value(false)
                                    return
                                }
                                flingVelX *= 0.92f; flingVelY *= 0.92f
                                if (kotlin.math.abs(flingVelX) < 60f &&
                                    kotlin.math.abs(flingVelY) < 60f) {
                                    // Fling done: scrollbar hide
                                    // timer starts now.
                                    flingVelX = 0f; flingVelY = 0f
                                    onScrollInteracting.value(false)
                                    return
                                }
                                val d = zoomState.density
                                PlutoNative.wheel(handle,
                                    width / 2f / d, height / 2f / d,
                                    -flingVelX * 0.016f / d,
                                    -flingVelY * 0.016f / d)
                                postDelayed(this, 16)
                            }
                        }
                        fun stopFling() {
                            removeCallbacks(flingStep)
                            if (flingVelX != 0f || flingVelY != 0f) {
                                flingVelX = 0f; flingVelY = 0f
                                // Tap stopped the fling: that is
                                // the end of scroll activity
                                // (a following drag re-raises it).
                                onScrollInteracting.value(false)
                            }
                        }
                        fun isMouseEvent(e: MotionEvent): Boolean =
                            e.getToolType(0) == MotionEvent.TOOL_TYPE_MOUSE ||
                                (e.source and InputDevice.SOURCE_MOUSE) ==
                                    InputDevice.SOURCE_MOUSE
                        // Mouse hover / wheel never reach the
                        // touch listener. Detecting either pins
                        // the scrollbar visible; the wheel also
                        // scrolls the page (CSS px per notch).
                        setOnHoverListener { _, e ->
                            if (isMouseEvent(e)) {
                                onMouseDetected.value()
                                // Mouse at the content top edge
                                // slides the tabs down.
                                if (e.y < 32f * zoomState.density)
                                    onRevealTabs.value()
                            }
                            false
                        }
                        setOnGenericMotionListener { _, e ->
                            if (isMouseEvent(e)) onMouseDetected.value()
                            if (e.actionMasked == MotionEvent.ACTION_SCROLL) {
                                val d = zoomState.density
                                PlutoNative.wheel(handle,
                                    e.x / d, e.y / d,
                                    e.getAxisValue(
                                        MotionEvent.AXIS_HSCROLL) * 60f,
                                    -e.getAxisValue(
                                        MotionEvent.AXIS_VSCROLL) * 60f)
                                true
                            } else false
                        }
                        fun engineTouch(action: Int, x: Float, y: Float) {
                            // Screen px -> frame px -> CSS px.
                            val ex = (x - zoomState.panX) / zoomState.scale / zoomState.density
                            val ey = (y - zoomState.panY) / zoomState.scale / zoomState.density
                            PlutoNative.touch(handle, action, ex, ey)
                        }
                        setOnTouchListener { _, e ->
                            if (isMouseEvent(e)) onMouseDetected.value()
                            scaleDetector.onTouchEvent(e)
                            tapDetector.onTouchEvent(e)
                            if (e.pointerCount > 1 || scaleDetector.isInProgress) {
                                if (!pinchActive) {
                                    pinchActive = true
                                    // Pinch takes over: cancel the
                                    // page pointer / drag-scroll /
                                    // fling the first finger started,
                                    // or the page is left with a
                                    // stuck-down pointer and the
                                    // scrollbar stuck visible.
                                    stopFling()
                                    if (dragScrolling) {
                                        dragScrolling = false
                                        onScrollInteracting.value(false)
                                    } else if (!suppressTap) {
                                        engineTouch(3, e.x, e.y)
                                    }
                                    velocity?.recycle(); velocity = null
                                }
                                true // pinch: do not forward to page
                            } else if (pinchActive &&
                                e.actionMasked != MotionEvent.ACTION_DOWN) {
                                // Fingers lifting out of a pinch:
                                // swallow until the next fresh down
                                // so the last finger-up is not a
                                // page click at the pinch point.
                                if (e.actionMasked ==
                                    MotionEvent.ACTION_UP ||
                                    e.actionMasked ==
                                    MotionEvent.ACTION_CANCEL)
                                    pinchActive = false
                                true
                            } else if (zoomState.scale > 1.01f) {
                                // Zoomed: drag pans; a short still
                                // tap still clicks through.
                                when (e.actionMasked) {
                                    MotionEvent.ACTION_DOWN -> {
                                        pinchActive = false
                                        lastX = e.x; lastY = e.y
                                        downX = e.x; downY = e.y
                                        downAt = e.eventTime
                                    }
                                    MotionEvent.ACTION_MOVE -> {
                                        zoomState.panBy(e.x - lastX, e.y - lastY,
                                            width, height)
                                        lastX = e.x; lastY = e.y
                                    }
                                    MotionEvent.ACTION_UP -> {
                                        val dx = e.x - downX; val dy = e.y - downY
                                        if (!suppressTap &&
                                            dx * dx + dy * dy < 24f * 24f &&
                                            e.eventTime - downAt < 300) {
                                            engineTouch(0, e.x, e.y)
                                            engineTouch(1, e.x, e.y)
                                        }
                                        suppressTap = false
                                    }
                                }
                                true
                            } else {
                                when (e.actionMasked) {
                                    MotionEvent.ACTION_DOWN -> {
                                        pinchActive = false
                                        stopFling()
                                        dragScrolling = false
                                        edgeReveal = false
                                        lastX = e.x; lastY = e.y
                                        downX = e.x; downY = e.y
                                        downAt = e.eventTime
                                        velocity?.recycle()
                                        velocity = VelocityTracker.obtain()
                                        velocity?.addMovement(e)
                                        if (!suppressTap)
                                            engineTouch(0, e.x, e.y)
                                    }
                                    MotionEvent.ACTION_MOVE -> {
                                        velocity?.addMovement(e)
                                        if (edgeReveal) {
                                            // Tabs revealed; swallow
                                            // the rest of the swipe.
                                        } else if (!dragScrolling &&
                                            downY < 56f * zoomState.density &&
                                            e.y - downY > 64f &&
                                            kotlin.math.abs(e.x - downX) <
                                                e.y - downY &&
                                            (scrollUiState.value?.get(1)
                                                ?: 0f) <= 1f) {
                                            edgeReveal = true
                                            engineTouch(3, e.x, e.y)
                                            Log.i(TAG, "top-edge swipe, " +
                                                "reveal tabs")
                                            onRevealTabs.value()
                                        } else if (!dragScrolling) {
                                            val dx = e.x - downX
                                            val dy = e.y - downY
                                            if (dx * dx + dy * dy > 24f * 24f) {
                                                dragScrolling = true
                                                onScrollInteracting
                                                    .value(true)
                                                // Release the page
                                                // pointer: this is a
                                                // scroll, not a drag
                                                // on page content.
                                                engineTouch(3, e.x, e.y)
                                                lastX = e.x; lastY = e.y
                                            }
                                        }
                                        if (dragScrolling) {
                                            val d = zoomState.density
                                            PlutoNative.wheel(handle,
                                                e.x / d, e.y / d,
                                                -(e.x - lastX) / d,
                                                -(e.y - lastY) / d)
                                            lastX = e.x; lastY = e.y
                                        }
                                    }
                                    MotionEvent.ACTION_UP -> {
                                        if (dragScrolling) {
                                            velocity?.addMovement(e)
                                            velocity?.computeCurrentVelocity(1000)
                                            flingVelX = velocity?.xVelocity ?: 0f
                                            flingVelY = velocity?.yVelocity ?: 0f
                                            if (kotlin.math.abs(flingVelX) > 300f ||
                                                kotlin.math.abs(flingVelY) > 300f) {
                                                Log.i(TAG, "fling vx=$flingVelX vy=$flingVelY")
                                                // Stays "interacting"
                                                // until the fling decays
                                                // (flingStep clears it).
                                                postDelayed(flingStep, 16)
                                            } else {
                                                flingVelX = 0f
                                                flingVelY = 0f
                                                onScrollInteracting
                                                    .value(false)
                                            }
                                        } else if (!edgeReveal &&
                                            !suppressTap) {
                                            engineTouch(1, e.x, e.y)
                                        }
                                        suppressTap = false
                                        velocity?.recycle(); velocity = null
                                        dragScrolling = false
                                        edgeReveal = false
                                    }
                                    MotionEvent.ACTION_CANCEL -> {
                                        if (edgeReveal) {
                                            // Already cancelled when
                                            // the tabs revealed.
                                        } else if (!dragScrolling &&
                                            !suppressTap)
                                            engineTouch(3, e.x, e.y)
                                        else if (dragScrolling)
                                            onScrollInteracting
                                                .value(false)
                                        suppressTap = false
                                        velocity?.recycle(); velocity = null
                                        dragScrolling = false
                                        edgeReveal = false
                                    }
                                    else -> engineTouch(e.actionMasked, e.x, e.y)
                                }
                                true
                            }
                        }
                    }
                },
                modifier = Modifier.fillMaxSize()
            )
            // Vertical scrollbar: only when the page can
            // scroll AND (mouse detected, or touch-scrolling
            // now / within the hide delay). Fades via alpha;
            // while hidden or fading out it is not composed
            // with pointer input, so the invisible rail never
            // eats page touches at the right edge. Press/drag
            // on the rail jumps and drags the thumb (thumb
            // centre follows finger).
            scrollUi?.let { st ->
                val maxY = st[3]; val viewH = st[5]
                if (maxY > 0f && viewH > 0f &&
                    (scrollbarVisible || scrollbarAlpha > 0.01f)) {
                    BoxWithConstraints(Modifier.fillMaxSize()
                        .graphicsLayer(alpha = scrollbarAlpha)) {
                        val trackH = maxHeight
                        val thumbFrac = (viewH / (viewH + maxY)).coerceIn(0.05f, 1f)
                        val thumbH = (trackH * thumbFrac).coerceAtLeast(48.dp)
                        val travel = (trackH - thumbH).coerceAtLeast(0.dp)
                        val frac = (st[1] / maxY).coerceIn(0f, 1f)
                        Box(Modifier.align(Alignment.CenterEnd)
                            .fillMaxHeight().width(22.dp)
                            .then(if (scrollbarVisible)
                                Modifier.pointerInput(Unit) {
                                awaitPointerEventScope {
                                    while (true) {
                                        val down = awaitFirstDown()
                                        if (down.type == PointerType.Mouse)
                                            onMouseDetected.value()
                                        // Dragging the scrollbar is
                                        // scroll activity: keep it
                                        // visible until release.
                                        onScrollInteracting.value(true)
                                        fun applyAt(yPx: Float) {
                                            val cur = scrollUiState.value
                                                ?: return
                                            val mY = cur[3]; val vH = cur[5]
                                            if (mY <= 0f || vH <= 0f) return
                                            val thumbPx = (size.height *
                                                (vH / (vH + mY)))
                                                .coerceAtLeast(48.dp.toPx())
                                            val travelPx =
                                                (size.height - thumbPx)
                                                    .coerceAtLeast(1f)
                                            val f = ((yPx - thumbPx / 2f) /
                                                travelPx).coerceIn(0f, 1f)
                                            val newY = f * mY
                                            // Optimistic thumb; core
                                            // poll confirms/clamps.
                                            val copy = cur.copyOf()
                                            copy[1] = newY
                                            scrollUi = copy
                                            PlutoNative.setScroll(
                                                handle, cur[0], newY)
                                        }
                                        applyAt(down.position.y)
                                        down.consume()
                                        while (true) {
                                            val event = awaitPointerEvent()
                                            val change = event.changes
                                                .firstOrNull() ?: break
                                            if (!change.pressed) break
                                            if (change.positionChange().y != 0f)
                                                applyAt(change.position.y)
                                            change.consume()
                                        }
                                        onScrollInteracting.value(false)
                                        Log.i(TAG, "scrollbar drag y=" +
                                            scrollUiState.value?.get(1))
                                    }
                                }
                                } else Modifier)) {
                            // Rail
                            Box(Modifier.align(Alignment.CenterEnd)
                                .fillMaxHeight().width(10.dp)
                                .background(PlutoHover.copy(alpha = 0.55f),
                                    RoundedCornerShape(5.dp)))
                            // Thumb
                            Box(Modifier.align(Alignment.TopEnd)
                                .offset(y = travel * frac)
                                .width(14.dp).height(thumbH)
                                .background(PlutoAccent,
                                    RoundedCornerShape(7.dp))
                                .border(1.dp, Color.White,
                                    RoundedCornerShape(7.dp)))
                        }
                    }
                }
            }
            // Horizontal scrollbar: same visibility rules as
            // the vertical rail; wide pages (desktop layouts,
            // tables) previously had no position indicator or
            // drag handle for x at all.
            scrollUi?.let { st ->
                val maxX = st[2]; val viewW = st[4]
                if (maxX > 0f && viewW > 0f &&
                    (scrollbarVisible || scrollbarAlpha > 0.01f)) {
                    BoxWithConstraints(Modifier.fillMaxSize()
                        .graphicsLayer(alpha = scrollbarAlpha)) {
                        val trackW = maxWidth
                        val thumbFrac = (viewW / (viewW + maxX))
                            .coerceIn(0.05f, 1f)
                        val thumbW = (trackW * thumbFrac)
                            .coerceAtLeast(48.dp)
                        val travel = (trackW - thumbW)
                            .coerceAtLeast(0.dp)
                        val frac = (st[0] / maxX).coerceIn(0f, 1f)
                        Box(Modifier.align(Alignment.BottomStart)
                            .fillMaxWidth().height(22.dp)
                            .then(if (scrollbarVisible)
                                Modifier.pointerInput(Unit) {
                                awaitPointerEventScope {
                                    while (true) {
                                        val down = awaitFirstDown()
                                        if (down.type ==
                                            PointerType.Mouse)
                                            onMouseDetected.value()
                                        onScrollInteracting.value(true)
                                        fun applyAt(xPx: Float) {
                                            val cur =
                                                scrollUiState.value
                                                    ?: return
                                            val mX = cur[2]
                                            val vW = cur[4]
                                            if (mX <= 0f ||
                                                vW <= 0f) return
                                            val thumbPx =
                                                (size.width *
                                                    (vW / (vW + mX)))
                                                    .coerceAtLeast(
                                                        48.dp.toPx())
                                            val travelPx =
                                                (size.width - thumbPx)
                                                    .coerceAtLeast(1f)
                                            val f = ((xPx -
                                                thumbPx / 2f) /
                                                travelPx)
                                                .coerceIn(0f, 1f)
                                            val newX = f * mX
                                            val copy = cur.copyOf()
                                            copy[0] = newX
                                            scrollUi = copy
                                            PlutoNative.setScroll(
                                                handle, newX, cur[1])
                                        }
                                        applyAt(down.position.x)
                                        down.consume()
                                        while (true) {
                                            val event =
                                                awaitPointerEvent()
                                            val change = event.changes
                                                .firstOrNull() ?: break
                                            if (!change.pressed) break
                                            if (change
                                                .positionChange().x
                                                != 0f)
                                                applyAt(
                                                    change.position.x)
                                            change.consume()
                                        }
                                        onScrollInteracting.value(false)
                                        Log.i(TAG, "h-scrollbar drag x=" +
                                            scrollUiState.value?.get(0))
                                    }
                                }
                                } else Modifier)) {
                            Box(Modifier.align(Alignment.BottomStart)
                                .fillMaxWidth().height(10.dp)
                                .background(
                                    PlutoHover.copy(alpha = 0.55f),
                                    RoundedCornerShape(5.dp)))
                            Box(Modifier.align(Alignment.BottomStart)
                                .offset(x = travel * frac)
                                .height(14.dp).width(thumbW)
                                .background(PlutoAccent,
                                    RoundedCornerShape(7.dp))
                                .border(1.dp, Color.White,
                                    RoundedCornerShape(7.dp)))
                        }
                    }
                }
            }
            if (zoomUi > 1.01f) {
                Button(
                    onClick = { zoomState.reset(); zoomUi = 1f },
                    colors = ButtonDefaults.buttonColors(containerColor = PlutoAccent),
                    modifier = Modifier.align(Alignment.TopEnd).padding(12.dp)
                ) { Text("Zoom (${(zoomUi * 100).roundToInt()}%)") }
            }
            // Bottom loading bar: only while fetching /
            // actively loading, small (3dp bar, 12sp status),
            // overlaid on the content's bottom edge so it
            // never takes layout space or shows at rest.
            if (loading || loadFailed) {
                Column(Modifier.align(Alignment.BottomCenter)
                    .fillMaxWidth()
                    .background(PlutoBg.copy(alpha = 0.85f))) {
                    if (loading) LinearProgressIndicator(
                        color = PlutoAccent, trackColor = PlutoHover,
                        modifier = Modifier.fillMaxWidth().height(3.dp))
                    Text(status, color = Color.White, fontSize = 12.sp,
                        maxLines = 1, softWrap = false,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.fillMaxWidth()
                            .padding(horizontal = 8.dp, vertical = 2.dp))
                }
            }
            // Tab strip overlay: next to the address bar,
            // slides down from under it
            // on a reveal event, slides back up on
            // auto-hide / swipe up / page scroll. Overlay,
            // not layout, so no SurfaceView resize.
            androidx.compose.animation.AnimatedVisibility(
                visible = tabsVisible,
                enter = slideInVertically(tween(250)) { -it } + fadeIn(tween(250)),
                exit = slideOutVertically(tween(250)) { -it } + fadeOut(tween(250)),
                modifier = Modifier.align(Alignment.TopCenter)
                    .fillMaxWidth()
                    .padding(top = if (fullCanvas) 52.dp else 0.dp)
            ) {
                Row(Modifier.fillMaxWidth()
                    .background(PlutoBg.copy(alpha = 0.97f))
                    .padding(horizontal = 4.dp, vertical = 8.dp)
                    .mouseHover(
                        onEnter = { tabsHover = true },
                        onExit = { endTabsHover() })
                    .verticalSwipe { totalY ->
                        if (totalY < -40f)
                            hideTabs("tabs swipe up")
                    },
                    verticalAlignment =
                        Alignment.CenterVertically) {
                    // Fixed left arrow: pages the tab strip
                    // back one tab; dimmed at the start.
                    TabScrollArrow("‹", "Scroll tabs left",
                        tabScrollState.canScrollBackward, -1,
                        tabScrollState, tabScrollStepPx,
                        tabHoldStepPx) { showTabs("tabs ‹") }
                    // Touch-drag / fling horizontal scroll,
                    // no scrollbar. + rides at the end of
                    // the tabs; arrows and ▲ stay fixed.
                    Row(Modifier.weight(1f)
                        .horizontalScroll(tabScrollState),
                        verticalAlignment =
                            Alignment.CenterVertically) {
                    tabs.forEachIndexed { i, title ->
                        val active = i == activeTab
                        val tabColor =
                            if (active) PlutoAccent else PlutoHover
                        Surface(
                            color = tabColor,
                            shape = RoundedCornerShape(8.dp),
                            modifier = Modifier.padding(end = 6.dp)
                                .widthIn(max = 180.dp)
                                .border(if (active) 3.dp else 0.dp, Color.White, RoundedCornerShape(8.dp))
                                .clickable {
                                    activeTab = i
                                    showTabs("tab select")
                                }
                        ) {
                            // Title: single line, capped width.
                            // Narrow right-edge fade ONLY when
                            // the title actually overflows (per
                            // design spec) — no always-on slab,
                            // no reserved fade padding, so a
                            // fitting title renders untouched
                            // and a long one can never widen/
                            // wrap the strip or shove +/▲ off.
                            Box {
                                var titleOverflow by remember(i, title, active) {
                                    mutableStateOf(false)
                                }
                                Text((if (active) "▶ " else "") + title,
                                    color = Color.White,
                                    fontSize = 16.sp,
                                    maxLines = 1, softWrap = false,
                                    overflow = TextOverflow.Clip,
                                    onTextLayout = {
                                        titleOverflow =
                                            it.hasVisualOverflow
                                    },
                                    modifier = Modifier.padding(
                                        start = 12.dp, end = 12.dp,
                                        top = 8.dp, bottom = 8.dp))
                                if (titleOverflow) {
                                    Box(Modifier.align(Alignment.CenterEnd)
                                        .width(16.dp).fillMaxHeight()
                                        .background(Brush.horizontalGradient(
                                            listOf(Color.Transparent, tabColor))))
                                }
                            }
                        }
                    }
                    TextButton(onClick = {
                        tabs = tabs + "New tab"; activeTab = tabs.lastIndex
                        go(url); showTabs("new tab")
                    }) {
                        Text("+", color = PlutoPurple, fontSize = 22.sp)
                    }
                    }
                    // Fixed right arrow: pages forward one
                    // tab; dimmed at the end.
                    TabScrollArrow("›", "Scroll tabs right",
                        tabScrollState.canScrollForward, 1,
                        tabScrollState, tabScrollStepPx,
                        tabHoldStepPx) { showTabs("tabs ›") }
                    TextButton(onClick = { hideTabs("▲ tap") },
                        contentPadding = PaddingValues(0.dp),
                        modifier = Modifier.width(40.dp)
                            .height(44.dp)) {
                        Text("▲", color = Color.White, fontSize = 20.sp)
                    }
                }
            }
            }
        }
    }
}
