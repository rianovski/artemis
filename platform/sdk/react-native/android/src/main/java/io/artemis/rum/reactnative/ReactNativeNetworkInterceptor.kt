package io.artemis.rum.reactnative

import io.artemis.rum.ArtemisRum
import io.artemis.rum.CaptureLease
import okhttp3.Interceptor
import okhttp3.Response
import java.util.concurrent.TimeUnit

/** Install with addNetworkInterceptor on the host-owned RN client, before RN starts. */
class ReactNativeNetworkInterceptor internal constructor(private val client: ArtemisRum, labels: Set<String>, private val leaseForToken: (String) -> CaptureLease?) : Interceptor {
    constructor(client: ArtemisRum, labels: Set<String>) : this(client, labels, ArtemisReactNative::networkLease)
    private val labels = labels.toSet()
    private class Injected(val label: String, val token: String, val value: String?)
    override fun intercept(chain: Interceptor.Chain): Response {
        val original = chain.request()
        val previous = original.tag(Injected::class.java)
        val label = original.header("X-Artemis-RUM-Route") ?: previous?.label
        val token = original.header("X-Artemis-RUM-Lease") ?: previous?.token ?: ""
        val clean = original.newBuilder().removeHeader("X-Artemis-RUM-Route").removeHeader("X-Artemis-RUM-Lease").apply {
            if (previous?.value != null && original.header("traceparent") == previous.value) removeHeader("traceparent")
        }.tag(Injected::class.java, null).build()
        val lease = leaseForToken(token)
        if (label == null || label !in labels || lease == null) return chain.proceed(clean)
        val trace = if (clean.header("traceparent") == null) client.traceContext(lease, clean.url.scheme, clean.url.host) else null
        val request = clean.newBuilder().tag(Injected::class.java, Injected(label, token, trace?.traceparent())).apply {
            if (trace != null) header("traceparent", trace.traceparent())
        }.build()
        val start = System.nanoTime(); var status: Int? = null
        try { return chain.proceed(request).also { status = it.code } }
        finally { client.network(lease, label, TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - start), status, trace) }
    }
}
