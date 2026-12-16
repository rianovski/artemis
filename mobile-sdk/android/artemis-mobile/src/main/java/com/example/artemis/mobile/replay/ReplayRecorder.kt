package com.example.artemis.mobile.replay

import android.app.Activity
import android.app.Application
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.MotionEvent
import android.view.View
import android.view.ViewTreeObserver
import com.example.artemis.mobile.TouchPrivacy
import org.json.JSONArray
import org.json.JSONObject
import java.lang.ref.WeakReference

/**
 * Session replay as wireframes, never pixels: a full snapshot when a segment
 * or screen starts, then only what changed, at most every [MIN_INTERVAL_MS]
 * after something was drawn; touches in between. A segment is cut every
 * [SEGMENT_MS] (or when it grows past [SEGMENT_BYTES]) and goes through the
 * same disk queue as everything else, so a replay survives a lost network.
 */
internal class ReplayRecorder(
    private val privacy: Privacy,
    private val touchPrivacy: TouchPrivacy,
    private val sessionId: () -> String,
    private val enabled: () -> Boolean,
    private val viewInfo: () -> Pair<String, String>,
    private val sink: (ByteArray) -> Unit,
) : Application.ActivityLifecycleCallbacks {

    private val main = Handler(Looper.getMainLooper())
    private val capturer = Capturer(privacy)
    private var root: WeakReference<View>? = null
    private var last: List<Wireframe> = emptyList()
    private val records = JSONArray()
    private var bytes = 0
    private var segmentStart = 0L
    private var segmentSession = ""
    private var seq = 0
    private var scheduled = false
    private var lastCapture = 0L
    private var lastMove = 0L
    private var viewport = Triple(0, 0, 1f)

    private val drawListener = ViewTreeObserver.OnDrawListener { schedule() }

    // --- Activities: the window being recorded ---

    override fun onActivityResumed(activity: Activity) {
        if (!enabled()) return
        val decor = activity.window?.peekDecorView() ?: return
        attach(decor)
    }

    override fun onActivityPaused(activity: Activity) {
        val r = root?.get()
        if (r != null && r === activity.window?.peekDecorView()) {
            captureNow()
            detach()
            flush()
        }
    }

    override fun onActivityCreated(activity: Activity, savedInstanceState: Bundle?) {}
    override fun onActivityStarted(activity: Activity) {}
    override fun onActivityStopped(activity: Activity) {}
    override fun onActivitySaveInstanceState(activity: Activity, outState: Bundle) {}
    override fun onActivityDestroyed(activity: Activity) {}

    private fun attach(decor: View) {
        detach()
        root = WeakReference(decor)
        try {
            decor.viewTreeObserver.addOnDrawListener(drawListener)
        } catch (_: Throwable) {
        }
        last = emptyList()
        main.post { captureNow() }
    }

    private fun detach() {
        val r = root?.get() ?: return
        try {
            r.viewTreeObserver.removeOnDrawListener(drawListener)
        } catch (_: Throwable) {
        }
        root = null
    }

    /** A new screen (view) starts a new segment, so each starts with a full snapshot. */
    fun viewChanged() {
        main.post {
            flush()
            last = emptyList()
            schedule()
        }
    }

    // --- Capture ---

    private fun schedule() {
        if (scheduled) return
        scheduled = true
        val wait = (MIN_INTERVAL_MS - (SystemClock.uptimeMillis() - lastCapture)).coerceAtLeast(16)
        main.postDelayed({
            scheduled = false
            captureNow()
        }, wait)
    }

    private fun captureNow() {
        if (!enabled()) return
        val r = root?.get() ?: return
        try {
            lastCapture = SystemClock.uptimeMillis()
            val sid = sessionId()
            if (sid != segmentSession && records.length() > 0) flush()
            val frames = capturer.capture(r)
            val now = System.currentTimeMillis()
            val vp = Triple(r.width, r.height, r.resources.displayMetrics.density)
            if (vp != viewport) {
                viewport = vp
                add(JSONObject().put("t", now).put("k", "viewport").put("w", vp.first).put("h", vp.second).put("d", vp.third.toDouble()))
                last = emptyList()
            }
            if (last.isEmpty() || records.length() == 0) {
                val arr = JSONArray()
                frames.forEach { arr.put(it.json()) }
                add(JSONObject().put("t", now).put("k", "full").put("wf", arr))
            } else {
                val d = Diff.of(last, frames)
                if (!d.empty) {
                    val o = JSONObject().put("t", now).put("k", "inc")
                    if (d.added.isNotEmpty()) o.put("add", JSONArray().apply { d.added.forEach { put(it.json()) } })
                    if (d.updated.isNotEmpty()) o.put("upd", JSONArray().apply { d.updated.forEach { put(it.json()) } })
                    if (d.removed.isNotEmpty()) o.put("rem", JSONArray(d.removed))
                    d.order?.let { o.put("ord", JSONArray(it)) }
                    add(o)
                }
            }
            last = frames
            if (now - segmentStart > SEGMENT_MS || bytes > SEGMENT_BYTES) flush()
        } catch (_: Throwable) {
        }
    }

    /** Touches in window pixels; moves at most every 50 ms. */
    fun touch(e: MotionEvent) {
        if (!enabled() || touchPrivacy == TouchPrivacy.HIDE || root?.get() == null) return
        val kind = when (e.actionMasked) {
            MotionEvent.ACTION_DOWN -> "down"
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> "up"
            MotionEvent.ACTION_MOVE -> {
                val now = SystemClock.uptimeMillis()
                if (now - lastMove < 50) return
                lastMove = now
                "move"
            }
            else -> return
        }
        add(JSONObject().put("t", System.currentTimeMillis()).put("k", "touch").put("a", kind).put("x", e.x.toInt()).put("y", e.y.toInt()))
    }

    private fun add(o: JSONObject) {
        if (records.length() == 0) {
            segmentStart = o.optLong("t", System.currentTimeMillis())
            segmentSession = sessionId()
            // Every segment opens with the viewport, so it plays on its own.
            if (o.optString("k") != "viewport" && viewport.first > 0) {
                records.put(JSONObject().put("t", segmentStart).put("k", "viewport").put("w", viewport.first).put("h", viewport.second).put("d", viewport.third.toDouble()))
            }
            if (o.optString("k") != "full") {
                // A segment needs a full snapshot to start from.
                last = emptyList()
            }
        }
        records.put(o)
        bytes += o.toString().length
    }

    /** Sends the open segment (called on view change, pause, size and time limits, and crashes). */
    fun flush() {
        if (records.length() == 0) return
        try {
            val (view, screen) = viewInfo()
            val seg = JSONObject()
                .put("session_id", segmentSession)
                .put("view_id", view)
                .put("screen", screen)
                .put("seq", seq++)
                .put("start", segmentStart)
                .put("end", System.currentTimeMillis())
                .put("records", JSONArray(records.toString()))
            val res = JSONObject()
            var resBytes = 0
            val sent = ArrayList<String>()
            for ((hash, data) in capturer.newResources) {
                if (resBytes + data.size > RESOURCE_BYTES) break
                res.put(hash, Capturer.base64(data))
                resBytes += data.size
                sent += hash
            }
            sent.forEach { capturer.newResources.remove(it) }
            capturer.resourcesSent(sent)
            if (res.length() > 0) seg.put("resources", res)
            sink(seg.toString().toByteArray())
        } catch (_: Throwable) {
        }
        while (records.length() > 0) records.remove(records.length() - 1)
        bytes = 0
        last = emptyList()
    }

    companion object {
        const val MIN_INTERVAL_MS = 200L
        const val SEGMENT_MS = 10_000L
        const val SEGMENT_BYTES = 150_000
        const val RESOURCE_BYTES = 64 * 1024
    }
}
