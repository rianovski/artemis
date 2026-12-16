package com.artemisrumrnfixture

import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import io.artemis.rum.reactnative.ArtemisReactNative
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import java.util.concurrent.TimeUnit

@RunWith(AndroidJUnit4::class)
class NativeOwnershipTest {
    @Test fun bridgeAndNativeUseOneQueueAndOldRuntimeLeasesAreRejected() {
        val app = InstrumentationRegistry.getInstrumentation().targetContext.applicationContext as MainApplication
        app.rum.setConsentAsync(false).get(5, TimeUnit.SECONDS)
        val bridge = ArtemisReactNative.connect()
        val state = JSONObject(bridge.consent(true).get(5, TimeUnit.SECONDS))
        val token = state.getString("lease")
        assertTrue(app.rum.action("native_action"))
        assertTrue(bridge.capture(token, "action", "tap", emptyList(), emptyList()))
        assertEquals(2, app.rum.stats().queuedEvents)
        app.rum.resetSessionAsync().get(5, TimeUnit.SECONDS)
        assertFalse(bridge.capture(token, "action", "tap", emptyList(), emptyList()))
        assertEquals(0, app.rum.stats().queuedEvents)
        val fresh = JSONObject(bridge.state()).getString("lease")
        assertNotEquals(token, fresh)
        bridge.invalidate()
        assertFalse(bridge.capture(fresh, "action", "tap", emptyList(), emptyList()))
        val reloaded = ArtemisReactNative.connect()
        val reloadToken = JSONObject(reloaded.state()).getString("lease")
        assertTrue(reloaded.capture(reloadToken, "action", "tap", emptyList(), emptyList()))
        assertTrue(app.rum.action("native_action")); assertEquals(2, app.rum.stats().queuedEvents)
        reloaded.consent(false).get(5, TimeUnit.SECONDS)
        assertEquals(0, app.rum.stats().queuedEvents)
    }
}
