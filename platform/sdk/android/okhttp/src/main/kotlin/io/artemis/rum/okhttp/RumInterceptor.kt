package io.artemis.rum.okhttp

import io.artemis.rum.ArtemisRum
import okhttp3.HttpUrl
import okhttp3.Interceptor
import okhttp3.Response
import java.util.concurrent.TimeUnit

/** Register with addNetworkInterceptor, so every redirect destination is independently checked.
 * The resolver returns a predefined allowlisted route template; raw URLs are never queued.
 */
class RumInterceptor(private val rum: ArtemisRum, private val route: (HttpUrl) -> String?) : Interceptor {
    private class Injected(val value: String)
    override fun intercept(chain: Interceptor.Chain): Response {
        val original = chain.request()
        // A redirected request can inherit a header previously inserted by this interceptor.
        val previous = original.tag(Injected::class.java)
        val clean = if (previous != null && original.header("traceparent") == previous.value)
            original.newBuilder().removeHeader("traceparent").tag(Injected::class.java, null).build() else original
        val lease = rum.captureLease() ?: return chain.proceed(clean)
        val label = try { route(clean.url) } catch (_: Exception) { null }
        if (label == null) return chain.proceed(clean)
        val trace = if (clean.header("traceparent") == null) rum.traceContext(lease, clean.url.scheme, clean.url.host) else null
        val request = trace?.let { clean.newBuilder().header("traceparent", it.traceparent()).tag(Injected::class.java, Injected(it.traceparent())).build() } ?: clean
        val start = System.nanoTime()
        var status: Int? = null
        try { return chain.proceed(request).also { status = it.code } }
        finally { rum.network(lease, label, TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - start), status, trace) }
    }
}
