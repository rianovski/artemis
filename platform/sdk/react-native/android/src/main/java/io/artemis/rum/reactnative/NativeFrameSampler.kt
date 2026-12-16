package io.artemis.rum.reactnative

import android.os.Looper
import android.view.Choreographer
import android.view.View
import io.artemis.rum.ArtemisRum
import io.artemis.rum.CaptureLease
import java.lang.ref.WeakReference

/** Bounded native display callbacks, independent of JS scheduling; not GPU render durations. */
class NativeFrameSampler internal constructor(
    view: View, private val client: ArtemisRum, private val lease: CaptureLease,
    private val label: String, private val samples: Int
) : Choreographer.FrameCallback, View.OnAttachStateChangeListener, android.view.ViewTreeObserver.OnWindowFocusChangeListener {
    private val view = WeakReference(view)
    private val choreographer = Choreographer.getInstance()
    private var previous: Long? = null
    private var maximum = 0.0
    private var count = 0
    private var stopped = false

    internal fun start() {
        view.get()?.let { it.addOnAttachStateChangeListener(this); it.viewTreeObserver.addOnWindowFocusChangeListener(this) }
        choreographer.postFrameCallback(this)
    }
    fun stop() {
        check(Looper.myLooper() == Looper.getMainLooper()) { "Call on the UI thread" }
        stopped = true
        choreographer.removeFrameCallback(this)
        view.get()?.let {
            it.removeOnAttachStateChangeListener(this)
            if (it.viewTreeObserver.isAlive) it.viewTreeObserver.removeOnWindowFocusChangeListener(this)
        }
    }
    override fun onViewAttachedToWindow(view: View) = Unit
    override fun onViewDetachedFromWindow(view: View) = stop()
    override fun onWindowFocusChanged(hasFocus: Boolean) { if (!hasFocus) stop() }
    override fun doFrame(frameTimeNanos: Long) {
        if (stopped) return
        val target = view.get()
        if (!client.isLeaseActive(lease) || target == null || !target.isAttachedToWindow || !target.hasWindowFocus()) {
            stop(); return
        }
        val last = previous
        previous = frameTimeNanos
        if (last != null && frameTimeNanos >= last) {
            maximum = maxOf(maximum, (frameTimeNanos - last) / 1_000_000.0)
            count++
        }
        if (count == samples) {
            stop()
            client.metric(lease, label, "ui.frame_interval_max_ms", maximum)
        } else choreographer.postFrameCallback(this)
    }
}
