package com.example.artemis.mobile

import android.app.Activity
import android.os.Bundle
import android.view.View

/** Fragment views, when the app uses AndroidX fragments (checked at runtime). */
internal object FragmentViews {
    private val available: Boolean by lazy {
        try {
            Class.forName("androidx.fragment.app.FragmentActivity")
            true
        } catch (_: Throwable) {
            false
        }
    }

    fun register(activity: Activity, tracker: ScreenTracker) {
        if (!available) return
        try {
            Registrar.register(activity, tracker)
        } catch (_: Throwable) {
        }
    }

    /** Only loaded when the fragment classes exist. */
    private object Registrar {
        fun register(activity: Activity, tracker: ScreenTracker) {
            val fa = activity as? androidx.fragment.app.FragmentActivity ?: return
            fa.supportFragmentManager.registerFragmentLifecycleCallbacks(
                object : androidx.fragment.app.FragmentManager.FragmentLifecycleCallbacks() {
                    override fun onFragmentViewCreated(
                        fm: androidx.fragment.app.FragmentManager,
                        f: androidx.fragment.app.Fragment,
                        v: View,
                        savedInstanceState: Bundle?,
                    ) {
                        if (tracked(f)) tracker.fragmentViewCreated(nameOf(f), v)
                    }

                    override fun onFragmentResumed(
                        fm: androidx.fragment.app.FragmentManager,
                        f: androidx.fragment.app.Fragment,
                    ) {
                        if (tracked(f)) tracker.fragmentResumed(nameOf(f))
                    }

                    override fun onFragmentPaused(
                        fm: androidx.fragment.app.FragmentManager,
                        f: androidx.fragment.app.Fragment,
                    ) {
                        if (tracked(f)) tracker.fragmentPaused(nameOf(f))
                    }
                },
                true,
            )
        }

        /** Dialogs, NavHosts and the like are containers, not screens. */
        private fun tracked(f: androidx.fragment.app.Fragment): Boolean {
            val n = f.javaClass.name
            return !n.startsWith("androidx.") && !n.contains("NavHostFragment") &&
                !n.contains("SupportRequestManagerFragment") &&
                f !is androidx.fragment.app.DialogFragment
        }

        private fun nameOf(f: androidx.fragment.app.Fragment): String = f.javaClass.simpleName.ifEmpty { "Fragment" }
    }
}
