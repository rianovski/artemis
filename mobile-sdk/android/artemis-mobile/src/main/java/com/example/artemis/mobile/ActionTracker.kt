package com.example.artemis.mobile

import android.app.Activity
import android.app.Application
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import android.view.ViewConfiguration
import android.view.ViewGroup
import android.view.Window
import android.widget.AbsListView
import android.widget.Button
import android.widget.CompoundButton
import android.widget.HorizontalScrollView
import android.widget.ScrollView
import kotlin.math.abs
import kotlin.math.hypot

/**
 * Taps, scrolls, swipes and back presses, named after their target, with the
 * frustration signals Datadog shows:
 * - **rage tap**: 3+ taps within 1 s and 50 px;
 * - **error tap**: an error or a failed request within 1 s of the tap.
 *
 * An action is sent 1 s after it happens, with the requests and errors it
 * caused. Text becomes a name only for buttons and tabs, never for list rows,
 * which hold customers' data.
 */
internal class ActionTracker(
    private val telemetry: Telemetry,
    private val screens: ScreenTracker,
    private val onTouch: (MotionEvent) -> Unit,
) : Application.ActivityLifecycleCallbacks {

    class Target(val name: String, val type: String, val clickable: Boolean)

    private class Pending(
        val type: String,
        val target: Target,
        val screen: String,
        val wall: Long,
        val at: Long,
        val x: Float,
        val y: Float,
    ) {
        var requests = 0
        var errors = 0
        var frustration = ""
    }

    private val main = Handler(Looper.getMainLooper())
    @Volatile private var pending: Pending? = null
    private val recentTaps = ArrayDeque<Triple<Long, Float, Float>>()
    private var downX = 0f
    private var downY = 0f
    private var downAt = 0L
    private var slop = 16

    override fun onActivityCreated(activity: Activity, savedInstanceState: Bundle?) {
        slop = ViewConfiguration.get(activity).scaledTouchSlop
        val window = activity.window ?: return
        val original = window.callback ?: return
        if (original is Wrapper) return
        window.callback = Wrapper(original, window)
    }

    override fun onActivityStarted(activity: Activity) {}
    override fun onActivityResumed(activity: Activity) {}
    override fun onActivityPaused(activity: Activity) {}
    override fun onActivityStopped(activity: Activity) {}
    override fun onActivitySaveInstanceState(activity: Activity, outState: Bundle) {}
    override fun onActivityDestroyed(activity: Activity) {}

    private inner class Wrapper(private val d: Window.Callback, private val window: Window) : Window.Callback by d {
        override fun dispatchTouchEvent(event: MotionEvent?): Boolean {
            if (event != null) {
                try {
                    onTouch(event)
                    touch(event, window)
                } catch (_: Throwable) {
                }
            }
            return d.dispatchTouchEvent(event)
        }

        override fun dispatchKeyEvent(event: KeyEvent?): Boolean {
            if (event?.keyCode == KeyEvent.KEYCODE_BACK && event.action == KeyEvent.ACTION_UP) {
                record("back", Target("back", "system", true), 0f, 0f)
            }
            return d.dispatchKeyEvent(event)
        }
    }

    private fun touch(e: MotionEvent, window: Window) {
        when (e.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                downX = e.x
                downY = e.y
                downAt = SystemClock.uptimeMillis()
            }
            MotionEvent.ACTION_UP -> {
                val moved = hypot(e.x - downX, e.y - downY)
                val root = window.peekDecorView() ?: return
                if (moved < slop * 2 && SystemClock.uptimeMillis() - downAt < 800) {
                    val target = TargetFinder.find(root, e.x, e.y) ?: Target("", "none", false)
                    tap(target, e.x, e.y)
                } else if (moved >= slop * 2) {
                    val target = TargetFinder.scrollable(root, downX, downY)
                    val horizontal = abs(e.x - downX) > abs(e.y - downY)
                    val type = if (target != null) "scroll" else "swipe"
                    record(
                        type,
                        target ?: Target(if (horizontal) "horizontal" else "vertical", "gesture", false),
                        e.x, e.y,
                    )
                }
            }
        }
    }

    private fun tap(target: Target, x: Float, y: Float) {
        val now = SystemClock.uptimeMillis()
        recentTaps.addLast(Triple(now, x, y))
        while (recentTaps.isNotEmpty() && now - recentTaps.first().first > 1_000) recentTaps.removeFirst()
        val close = recentTaps.count { hypot(it.second - x, it.third - y) < 50 * densityOf() }
        if (close >= 3) {
            pending?.let { if (now - it.at < 1_000) it.frustration = "rage_tap" }
            recentTaps.clear()
            if (pending?.frustration == "rage_tap") return
            record("tap", target, x, y, "rage_tap")
            return
        }
        // A tap on nothing clickable is not an action on its own.
        if (!target.clickable) return
        record("tap", target, x, y)
    }

    private fun record(type: String, target: Target, x: Float, y: Float, frustration: String = "") {
        flush()
        val p = Pending(type, target, screens.currentName(), System.currentTimeMillis(), SystemClock.uptimeMillis(), x, y)
        p.frustration = frustration
        pending = p
        screens.actionSeen()
        main.postDelayed({ if (pending === p) flush() }, 1_000)
    }

    /** A request started or failed: credited to an action from the last second. */
    fun requestStarted() {
        pending?.let { if (SystemClock.uptimeMillis() - it.at < 1_000) it.requests++ }
    }

    fun errorSeen() {
        pending?.let {
            if (SystemClock.uptimeMillis() - it.at < 1_000) {
                it.errors++
                if (it.frustration.isEmpty()) it.frustration = "error_tap"
            }
        }
    }

    fun lastActionName(): String = pending?.target?.name ?: ""

    private fun flush() {
        val p = pending ?: return
        pending = null
        telemetry.event(
            "action",
            mapOf(
                "action.type" to p.type,
                "action.target" to p.target.name,
                "action.target_type" to p.target.type,
                "action.frustration" to p.frustration,
                "action.requests" to p.requests,
                "action.errors" to p.errors,
                "screen.name" to p.screen,
            ),
            timeMs = p.wall,
        )
    }

    private var density = 0f
    private fun densityOf(): Float {
        if (density == 0f) density = android.content.res.Resources.getSystem().displayMetrics.density
        return density
    }
}

/** Finds what a touch landed on, in Views and in Compose. */
internal object TargetFinder {
    private val buttonRoles = setOf("Button", "Tab", "Checkbox", "Switch", "RadioButton", "DropdownList")

    fun find(root: View, x: Float, y: Float): ActionTracker.Target? {
        val hit = deepest(root, x, y) ?: return null
        ComposeSemantics.targetAt(hit.second, x, y)?.let { return it }
        var v: View? = hit.second
        while (v != null && !(v.isClickable || v.isLongClickable)) v = v.parent as? View
        val target = v ?: return ActionTracker.Target(nameOf(hit.second), hit.second.javaClass.simpleName, false)
        return ActionTracker.Target(nameOf(target), target.javaClass.simpleName, true)
    }

    fun scrollable(root: View, x: Float, y: Float): ActionTracker.Target? {
        var v: View? = deepest(root, x, y)?.second
        while (v != null) {
            if (v is ScrollView || v is HorizontalScrollView || v is AbsListView ||
                v.javaClass.name.endsWith("RecyclerView") || v.javaClass.name.endsWith("ViewPager2") ||
                v.canScrollVertically(1) || v.canScrollVertically(-1)
            ) {
                return ActionTracker.Target(nameOf(v), v.javaClass.simpleName, true)
            }
            v = v.parent as? View
        }
        return null
    }

    /** The deepest visible view under (x, y), in window coordinates. */
    private fun deepest(v: View, x: Float, y: Float): Pair<Int, View>? {
        if (v.visibility != View.VISIBLE) return null
        val loc = IntArray(2)
        v.getLocationInWindow(loc)
        if (x < loc[0] || y < loc[1] || x > loc[0] + v.width || y > loc[1] + v.height) return null
        if (v is ViewGroup) {
            for (i in v.childCount - 1 downTo 0) {
                deepest(v.getChildAt(i), x, y)?.let { return it }
            }
        }
        return 0 to v
    }

    fun nameOf(v: View): String {
        com.example.artemis.mobile.replay.ReactNativeViews.testId(v)?.let { return Redact.cut(it, 128) }
        try {
            if (v.id != View.NO_ID && v.resources != null) {
                return v.resources.getResourceEntryName(v.id)
            }
        } catch (_: Throwable) {
        }
        v.contentDescription?.takeIf { it.isNotBlank() }?.let { return Redact.text(it.toString(), 64) }
        if (v is Button && v !is CompoundButton) {
            v.text?.takeIf { it.isNotBlank() }?.let { return Redact.text(it.toString(), 64) }
        }
        return v.javaClass.simpleName
    }

    fun roleIsButton(role: String) = role in buttonRoles
}
