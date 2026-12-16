package io.artemis.rum.android

import android.app.Activity
import android.app.Application
import android.os.Bundle
import io.artemis.rum.ArtemisRum
import java.io.Closeable

/** Explicit registration. No activity names, Intent extras, view text, or application content is read. */
class ActivityRum private constructor(private val app: Application, private val rum: ArtemisRum, private val screens: Map<Class<out Activity>, String>, private val foregroundLabel: String, private val backgroundLabel: String) : Application.ActivityLifecycleCallbacks, Closeable {
    private val lease = requireNotNull(rum.captureLease()) { "Lifecycle adapter requires RUM consent" }
    private var started = 0
    @Volatile private var attached = true
    override fun onActivityStarted(activity: Activity) { if (attached && started++ == 0) rum.lifecycle(lease, foregroundLabel) }
    override fun onActivityStopped(activity: Activity) { if (attached && started > 0 && --started == 0) rum.lifecycle(lease, backgroundLabel) }
    override fun onActivityResumed(activity: Activity) { if (attached) screens[activity.javaClass]?.let { rum.screen(lease, it) } }
    override fun onActivityCreated(activity: Activity, state: Bundle?) = Unit
    override fun onActivityPaused(activity: Activity) = Unit
    override fun onActivitySaveInstanceState(activity: Activity, state: Bundle) = Unit
    override fun onActivityDestroyed(activity: Activity) = Unit
    override fun close() { if (attached) { attached = false; app.unregisterActivityLifecycleCallbacks(this); rum.detachResource(this) } }
    companion object {
        @JvmStatic fun install(app: Application, rum: ArtemisRum, screens: Map<Class<out Activity>, String>, foregroundLabel: String, backgroundLabel: String): ActivityRum =
            ActivityRum(app, rum, screens.toMap(), foregroundLabel, backgroundLabel).also {
                requireNotNull(rum.captureLease()) { "Lifecycle adapter requires RUM consent" }
                app.registerActivityLifecycleCallbacks(it)
                rum.attachResource(it)
            }
    }
}
