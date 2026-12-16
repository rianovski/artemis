package com.example.artemis.mobile

import android.app.Activity
import android.app.Application
import android.os.Build
import android.os.Bundle
import android.os.Debug
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.Process
import android.os.SystemClock
import android.view.FrameMetrics
import android.view.View
import android.view.ViewTreeObserver
import android.view.Window
import java.util.WeakHashMap

/**
 * Views (screens) and how they perform.
 *
 * - **TTID**: from the screen's creation to its first frame.
 * - **TTFD**: when the screen also has its data. The app may say so
 *   ([reportFullyDrawn]); otherwise it is the first frame after every request
 *   the screen started while loading has finished (`ttfd.source=network_idle`),
 *   or the first frame when it made none.
 * - **Jank**: slow (over 16 ms at 60 Hz, scaled to the refresh rate) and
 *   frozen (over 700 ms) frames, from FrameMetrics (Android 7+).
 * - CPU time and memory while the screen was on, and time spent on it.
 *
 * One view is active at a time: an Activity, a Fragment in it, or a named
 * route the app reports ([startView]); the newest wins.
 */
internal class ScreenTracker(
    private val telemetry: Telemetry,
    private val initUptime: Long,
    private val onViewChange: (ViewState?) -> Unit,
) : Application.ActivityLifecycleCallbacks {

    class ViewState(val name: String, val kind: String, val startUptime: Long, val startWall: Long) {
        val id: String = Session.newId().substring(0, 16)
        var ttidMs: Long = -1
        var ttfdMs: Long = -1
        var ttfdSource = ""
        var frames = 0
        var slowFrames = 0
        var frozenFrames = 0
        var inflight = 0
        var requests = 0
        var errors = 0
        var actions = 0
        var loading = true
        var lastRequestEnd = 0L
        val cpuStart: Long = Process.getElapsedCpuTime()
        var ended = false
    }

    @Volatile var current: ViewState? = null
        private set

    private val main = Handler(Looper.getMainLooper())
    private val frameThread by lazy { HandlerThread("artemis-frames").apply { start() } }
    private val frameListeners = WeakHashMap<Window, Window.OnFrameMetricsAvailableListener>()
    private var started = 0
    private var firstActivityCreated = -1L
    private var appStartReported = false
    private var backgroundedAt = -1L
    private var refreshRate = 60f

    fun currentName(): String = current?.name ?: ""

    // --- Views ---

    fun startView(name: String, kind: String, createdUptime: Long = SystemClock.uptimeMillis()) {
        stopView()
        val v = ViewState(name, kind, createdUptime, System.currentTimeMillis() - (SystemClock.uptimeMillis() - createdUptime))
        current = v
        telemetry.globals["screen.name"] = name
        telemetry.globals["view.id"] = v.id
        onViewChange(v)
    }

    fun stopView() {
        val v = current ?: return
        current = null
        end(v)
        onViewChange(null)
    }

    private fun end(v: ViewState) {
        if (v.ended) return
        v.ended = true
        val now = SystemClock.uptimeMillis()
        val rt = Runtime.getRuntime()
        val memoryMb = ((rt.totalMemory() - rt.freeMemory()) + Debug.getNativeHeapAllocatedSize()) / (1024 * 1024)
        val spent = now - v.startUptime
        val cpu = Process.getElapsedCpuTime() - v.cpuStart
        if (v.ttfdMs < 0 && v.ttidMs >= 0) {
            v.ttfdMs = v.ttidMs
            v.ttfdSource = if (v.requests == 0) "no_network" else "view_end"
        }
        telemetry.event(
            "screen.view",
            mapOf(
                "screen.name" to v.name,
                "screen.kind" to v.kind,
                "view.id" to v.id,
                "duration_ms" to v.ttidMs.takeIf { it >= 0 },
                "ttid_ms" to v.ttidMs.takeIf { it >= 0 },
                "ttfd_ms" to v.ttfdMs.takeIf { it >= 0 },
                "ttfd.source" to v.ttfdSource,
                "time_spent_ms" to spent,
                "frames.total" to v.frames,
                "frames.slow" to v.slowFrames,
                "frames.frozen" to v.frozenFrames,
                "refresh_rate" to refreshRate.toInt(),
                "cpu_ms" to cpu,
                "cpu.ticks_per_s" to if (spent > 0) cpu * 1000.0 / spent / 10.0 else null,
                "memory_mb" to memoryMb,
                "requests" to v.requests,
                "errors" to v.errors,
                "actions" to v.actions,
            ),
            timeMs = v.startWall,
        )
    }

    // --- Requests and errors, for TTFD and the view's counts ---

    fun requestStarted() {
        val v = current ?: return
        synchronized(v) {
            v.requests++
            if (v.loading) v.inflight++
        }
    }

    fun requestEnded(failed: Boolean) {
        val v = current ?: return
        synchronized(v) {
            if (failed) v.errors++
            if (v.loading && v.inflight > 0) {
                v.inflight--
                v.lastRequestEnd = SystemClock.uptimeMillis()
                if (v.inflight == 0) main.postDelayed({ settle(v) }, 150)
            }
        }
    }

    fun errorSeen() {
        current?.let { synchronized(it) { it.errors++ } }
    }

    fun actionSeen() {
        current?.let { synchronized(it) { it.actions++ } }
    }

    /** Network idle after loading: TTFD is the next frame. */
    private fun settle(v: ViewState) {
        synchronized(v) {
            if (!v.loading || v.inflight > 0 || v.ttidMs < 0 || v.ended) return
            v.loading = false
        }
        nextFrame {
            if (v.ttfdMs < 0) {
                v.ttfdMs = minOf(SystemClock.uptimeMillis() - v.startUptime, TTFD_CAP_MS)
                v.ttfdSource = "network_idle"
            }
        }
    }

    fun reportFullyDrawn() {
        val v = current ?: return
        nextFrame {
            v.loading = false
            v.ttfdMs = SystemClock.uptimeMillis() - v.startUptime
            v.ttfdSource = "manual"
        }
    }

    private fun firstFrame(v: ViewState) {
        if (v.ttidMs >= 0) return
        v.ttidMs = SystemClock.uptimeMillis() - v.startUptime
        // No request within a second of the first frame: it was all there.
        main.postDelayed({
            synchronized(v) {
                if (v.loading && v.requests == 0 && !v.ended) {
                    v.loading = false
                    v.ttfdMs = v.ttidMs
                    v.ttfdSource = "no_network"
                }
            }
        }, 1_000)
        main.postDelayed({
            synchronized(v) {
                if (v.loading && !v.ended) {
                    v.loading = false
                    v.ttfdMs = TTFD_CAP_MS
                    v.ttfdSource = "timeout"
                }
            }
        }, TTFD_CAP_MS)
    }

    private fun nextFrame(block: () -> Unit) {
        main.post {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.JELLY_BEAN) {
                android.view.Choreographer.getInstance().postFrameCallback { main.post(block) }
            } else {
                block()
            }
        }
    }

    private fun onFirstDraw(view: View, then: () -> Unit) {
        val listener = object : ViewTreeObserver.OnDrawListener {
            var done = false
            override fun onDraw() {
                if (done) return
                done = true
                // After this frame is handed off, not before it is drawn.
                main.postAtFrontOfQueue {
                    then()
                    try {
                        view.viewTreeObserver.removeOnDrawListener(this)
                    } catch (_: Throwable) {
                    }
                }
            }
        }
        try {
            view.viewTreeObserver.addOnDrawListener(listener)
        } catch (_: Throwable) {
        }
    }

    // --- Activities ---

    override fun onActivityCreated(activity: Activity, savedInstanceState: Bundle?) {
        val created = SystemClock.uptimeMillis()
        if (firstActivityCreated < 0) firstActivityCreated = created
        val warm = appStartReported && backgroundedAt >= 0
        val name = activity.javaClass.simpleName
        startView(name, "activity", created)
        val v = current
        refreshRate = refreshRateOf(activity)
        onFirstDraw(activity.window.decorView) {
            if (v != null && v === current) firstFrame(v)
            if (!appStartReported) {
                appStartReported = true
                reportAppStart(created, savedInstanceState != null)
            } else if (warm) {
                backgroundedAt = -1
                telemetry.event(
                    "app.start",
                    mapOf(
                        "start.type" to "warm",
                        "duration_ms" to (SystemClock.uptimeMillis() - created),
                        "screen.name" to name,
                    ),
                )
            }
        }
        trackFrames(activity.window)
        FragmentViews.register(activity, this)
    }

    private fun reportAppStart(firstCreated: Long, restored: Boolean) {
        val now = SystemClock.uptimeMillis()
        val processStart = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) Process.getStartUptimeMillis() else initUptime
        // A process started long before its first screen (by a push, a
        // service or a broadcast) is not a cold start the user waited for.
        val cold = firstCreated - processStart < 10_000
        telemetry.event(
            "app.start",
            mapOf(
                "start.type" to if (cold) "cold" else "warm",
                "start.restored" to restored,
                "duration_ms" to (now - if (cold) processStart else firstCreated),
                "phase.process_ms" to (initUptime - processStart).takeIf { cold },
                "phase.application_ms" to (firstCreated - initUptime).takeIf { cold },
                "phase.first_frame_ms" to (now - firstCreated),
                "screen.name" to currentName(),
            ),
        )
    }

    override fun onActivityStarted(activity: Activity) {
        started++
    }

    override fun onActivityResumed(activity: Activity) {
        val name = activity.javaClass.simpleName
        val v = current
        // Back on an activity: a new view without a TTID (it was not created).
        if (v == null || (v.kind == "activity" && v.name != name) || v.ended) {
            startView(name, "activity")
            current?.let { it.ttidMs = -1; it.loading = false }
        }
    }

    override fun onActivityPaused(activity: Activity) {
        stopView()
    }

    override fun onActivityStopped(activity: Activity) {
        started--
        if (started <= 0) {
            started = 0
            backgroundedAt = SystemClock.uptimeMillis()
            telemetry.flush()
        }
    }

    override fun onActivitySaveInstanceState(activity: Activity, outState: Bundle) {}

    override fun onActivityDestroyed(activity: Activity) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            frameListeners.remove(activity.window)?.let {
                try {
                    activity.window.removeOnFrameMetricsAvailableListener(it)
                } catch (_: Throwable) {
                }
            }
        }
    }

    // --- Fragments (called from FragmentViews) ---

    fun fragmentViewCreated(name: String, view: View) {
        val created = SystemClock.uptimeMillis()
        startView(name, "fragment", created)
        val v = current
        onFirstDraw(view) { if (v != null && v === current) firstFrame(v) }
    }

    fun fragmentResumed(name: String) {
        val v = current
        if (v == null || v.name != name) {
            startView(name, "fragment")
            current?.let { it.ttidMs = -1; it.loading = false }
        }
    }

    fun fragmentPaused(name: String) {
        if (current?.name == name) stopView()
    }

    // --- Frames ---

    private fun trackFrames(window: Window) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.N) return
        try {
            val slowNs = (1_000_000_000.0 / refreshRate * 1.5).toLong().coerceAtLeast(16_000_000L)
            val listener = Window.OnFrameMetricsAvailableListener { _, metrics, _ ->
                val total = metrics.getMetric(FrameMetrics.TOTAL_DURATION)
                val v = current ?: return@OnFrameMetricsAvailableListener
                v.frames++
                if (total > FROZEN_NS) v.frozenFrames++ else if (total > slowNs) v.slowFrames++
            }
            window.addOnFrameMetricsAvailableListener(listener, Handler(frameThread.looper))
            frameListeners[window] = listener
        } catch (_: Throwable) {
        }
    }

    private fun refreshRateOf(activity: Activity): Float = try {
        @Suppress("DEPRECATION")
        val r = activity.windowManager.defaultDisplay.refreshRate
        if (r in 30f..240f) r else 60f
    } catch (_: Throwable) {
        60f
    }

    companion object {
        const val FROZEN_NS = 700_000_000L
        const val TTFD_CAP_MS = 30_000L
    }
}
