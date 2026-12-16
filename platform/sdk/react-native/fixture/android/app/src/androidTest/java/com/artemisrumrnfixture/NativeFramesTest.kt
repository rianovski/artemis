package com.artemisrumrnfixture

import android.content.Intent
import android.view.View
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import io.artemis.rum.reactnative.ArtemisReactNative
import io.artemis.rum.reactnative.NativeFrameSampler
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import java.util.concurrent.TimeUnit

@RunWith(AndroidJUnit4::class)
class NativeFramesTest {
    @Test fun actualDisplayCallbacksCaptureOnceAndOldAccountSamplesAreFenced() {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val app = instrumentation.targetContext.applicationContext as MainApplication
        app.rum.setConsentAsync(false).get(5, TimeUnit.SECONDS)
        val activity = instrumentation.startActivitySync(Intent(app, FrameTestActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        try {
            val view = activity.findViewById<View>(android.R.id.content)
            val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(10)
            while (!view.hasWindowFocus() && System.nanoTime() < deadline) Thread.sleep(20)
            assertTrue(view.hasWindowFocus())
            instrumentation.runOnMainSync { assertNull(ArtemisReactNative.sampleNativeFrames(view, "timing", 2)) }
            app.rum.setConsentAsync(true).get(5, TimeUnit.SECONDS)
            instrumentation.runOnMainSync {
                assertNull(ArtemisReactNative.sampleNativeFrames(view, "PRIVATE_SENTINEL", 2))
                assertNotNull(ArtemisReactNative.sampleNativeFrames(view, "timing", 2))
            }
            val capturedBy = System.nanoTime() + TimeUnit.SECONDS.toNanos(10)
            while (app.rum.stats().queuedEvents == 0 && System.nanoTime() < capturedBy) Thread.sleep(20)
            assertEquals(1, app.rum.stats().queuedEvents)
            instrumentation.runOnMainSync {
                val unfocused = ArtemisReactNative.sampleNativeFrames(view, "timing", 2)!!
                unfocused.onWindowFocusChanged(false)
                unfocused.doFrame(1); unfocused.doFrame(20_000_001); unfocused.doFrame(40_000_001)
            }
            assertEquals(1, app.rum.stats().queuedEvents)
            var old: NativeFrameSampler? = null
            instrumentation.runOnMainSync { old = ArtemisReactNative.sampleNativeFrames(view, "timing", 600) }
            assertNotNull(old)
            app.rum.resetSessionAsync().get(5, TimeUnit.SECONDS)
            instrumentation.runOnMainSync { old!!.doFrame(1); old!!.doFrame(2_000_000_000) }
            assertEquals(0, app.rum.stats().queuedEvents)
            app.rum.setConsentAsync(false).get(5, TimeUnit.SECONDS)
        } finally { instrumentation.runOnMainSync { activity.finish() } }
    }
}
