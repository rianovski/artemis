package io.artemis.rum.android

import android.os.Handler
import android.os.HandlerThread
import android.view.FrameMetrics
import android.view.Window
import io.artemis.rum.ArtemisRum
import java.io.Closeable

/** Opt-in frame durations; no hierarchy/text capture. Close when the associated window is destroyed. */
class WindowFrames(window: Window, rum: ArtemisRum, label: String) : Closeable {
    private val lease = requireNotNull(rum.captureLease()) { "Frame adapter requires RUM consent" }
    private val thread = HandlerThread("artemis-frames").apply { start() }
    private val window = window
    private val rum = rum
    private var attached = true
    private val listener = Window.OnFrameMetricsAvailableListener { _, metrics, dropped ->
        // Numeric values are admitted only when the application allowlists these metric keys.
        val totalNs = metrics.getMetric(FrameMetrics.TOTAL_DURATION)
        if (totalNs >= 0) rum.metric(lease, label, "frame.duration_ms", totalNs / 1_000_000.0)
        if (dropped > 0) rum.metric(lease, label, "frame.dropped_reports", dropped.toDouble())
    }
    init { window.addOnFrameMetricsAvailableListener(listener, Handler(thread.looper)); rum.attachResource(this) }
    override fun close() { if (attached) { attached = false; window.removeOnFrameMetricsAvailableListener(listener); thread.quitSafely(); rum.detachResource(this) } }
}
