package io.artemis.rum.reactnative

import com.facebook.react.bridge.Promise
import com.facebook.react.bridge.ReactApplicationContext
import com.facebook.react.bridge.ReadableArray
import com.facebook.react.module.annotations.ReactModule

@ReactModule(name = ArtemisRUMModule.NAME)
class ArtemisRUMModule(context: ReactApplicationContext) : NativeArtemisRUMSpec(context) {
    private val connection = ArtemisReactNative.connect()
    override fun getName() = NAME
    private fun fail(promise: Promise) = promise.reject("E_ARTEMIS", "Native RUM operation rejected")
    override fun state(promise: Promise) { try { promise.resolve(connection.state()) } catch (_: Exception) { fail(promise) } }
    override fun consent(enabled: Boolean, promise: Promise) { try { connection.consent(enabled).whenComplete { value, error -> if (error == null) promise.resolve(value) else fail(promise) } } catch (_: Exception) { fail(promise) } }
    override fun resetAccount(promise: Promise) { try { connection.reset().whenComplete { value, error -> if (error == null) promise.resolve(value) else fail(promise) } } catch (_: Exception) { fail(promise) } }
    override fun capture(lease: String, kind: String, label: String, keys: ReadableArray, values: ReadableArray, promise: Promise) {
        try {
            if (keys.size() > 32 || values.size() != keys.size()) { promise.resolve(false); return }
            promise.resolve(connection.capture(lease, kind, label, (0 until keys.size()).map { requireNotNull(keys.getString(it)) }, (0 until values.size()).map { values.getDouble(it) }))
        } catch (_: Exception) { promise.resolve(false) }
    }
    override fun flush(promise: Promise) { try { connection.flush().whenComplete { value, error -> if (error == null) promise.resolve(value) else fail(promise) } } catch (_: Exception) { fail(promise) } }
    override fun stats(promise: Promise) { try { promise.resolve(connection.stats()) } catch (_: Exception) { fail(promise) } }
    override fun invalidate() { connection.invalidate(); super.invalidate() }
    companion object { const val NAME = "NativeArtemisRUM" }
}
