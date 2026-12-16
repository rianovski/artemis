package com.example.artemis.reactnative

import com.facebook.react.bridge.Promise
import com.facebook.react.bridge.ReactApplicationContext
import com.facebook.react.bridge.ReactContextBaseJavaModule
import com.facebook.react.bridge.ReactMethod
import com.facebook.react.bridge.ReadableMap
import com.example.artemis.mobile.ArtemisMobile

/**
 * The JavaScript calls (src/index.ts). React Native has one Activity, so the SDK sees one
 * screen: the app's navigator names each screen through [startView]. JavaScript errors
 * come with their own stack. The SDK starts itself, so nothing here starts it.
 */
class ArtemisMobileReactNativeModule(context: ReactApplicationContext) : ReactContextBaseJavaModule(context) {
    override fun getName() = NAME

    /** Screen calls go to the main thread, where the SDK's screen tracking runs. */
    @ReactMethod
    fun startView(name: String) = onMain { ArtemisMobile.startView(name) }

    @ReactMethod
    fun stopView() = onMain { ArtemisMobile.stopView() }

    @ReactMethod
    fun reportFullyDrawn() = onMain { ArtemisMobile.reportFullyDrawn() }

    @ReactMethod
    fun setUser(id: String?, name: String?, email: String?, attributes: ReadableMap?) =
        ArtemisMobile.setUser(id, name, email, strings(attributes))

    @ReactMethod
    fun clearUser() = ArtemisMobile.clearUser()

    @ReactMethod
    fun setAttribute(key: String, value: String?) = ArtemisMobile.setAttribute(key, value)

    @ReactMethod
    fun setFeatureFlag(name: String, value: String?) = ArtemisMobile.setFeatureFlag(name, value)

    @ReactMethod
    fun clearFeatureFlags() = ArtemisMobile.clearFeatureFlags()

    @ReactMethod
    fun setTrackingConsent(granted: Boolean) = ArtemisMobile.setTrackingConsent(granted)

    @ReactMethod
    fun addError(type: String, message: String, stack: String, attributes: ReadableMap?) =
        ArtemisMobile.addError(type, message, stack, values(attributes))

    /**
     * Synchronous on the JavaScript thread: the error is handed to the exporter before
     * React Native's own handler ends the app.
     */
    @ReactMethod(isBlockingSynchronousMethod = true)
    fun addFatalError(type: String, message: String, stack: String, attributes: ReadableMap?): String? {
        ArtemisMobile.addError(type, message, stack, values(attributes))
        ArtemisMobile.flush()
        return null
    }

    @ReactMethod
    fun event(name: String, attributes: ReadableMap?) = ArtemisMobile.event(name, values(attributes))

    @ReactMethod
    fun flush() = ArtemisMobile.flush()

    @ReactMethod
    fun sessionId(promise: Promise) = promise.resolve(ArtemisMobile.sessionId())

    private fun onMain(block: () -> Unit) {
        reactApplicationContext.runOnUiQueueThread(block)
    }

    /** JSON values from JavaScript; nulls are dropped, whole numbers stay whole. */
    private fun values(map: ReadableMap?): Map<String, Any?> =
        map?.toHashMap().orEmpty().filterValues { it != null }.mapValues { (_, v) ->
            if (v is Double && v % 1.0 == 0.0 && kotlin.math.abs(v) < Long.MAX_VALUE) v.toLong() else v
        }

    private fun strings(map: ReadableMap?): Map<String, String?> =
        map?.toHashMap().orEmpty().mapValues { (_, v) -> v as? String }

    companion object {
        const val NAME = "ArtemisMobileReactNative"
    }
}
