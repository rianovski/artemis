package io.artemis.rum

import java.io.IOException
import java.net.URI
import java.util.concurrent.TimeUnit
import okhttp3.CookieJar
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.MediaType.Companion.toMediaType

class WireRequest internal constructor(val uri: URI, val headers: Map<String, String>, body: ByteArray) {
    private val payload = body.copyOf()
    fun body(): ByteArray = payload.copyOf()
    override fun toString(): String = "WireRequest(redacted)"
}
data class WireResponse(val status: Int, val body: String, val retryAfter: String? = null)
interface RumCall {
    @Throws(IOException::class) fun execute(): WireResponse
    fun cancel()
}
fun interface RumTransport { fun newCall(request: WireRequest): RumCall }

/** Dedicated collector client: no cookies, redirects, caches, or application HTTP interceptors. */
class CollectorHttpTransport @JvmOverloads constructor(timeoutMs: Int = 5_000, private val maxResponseBytes: Int = 8_192) : RumTransport {
    init { require(timeoutMs in 100..30_000 && maxResponseBytes in 256..65_536) }
    private val client = OkHttpClient.Builder().cookieJar(CookieJar.NO_COOKIES)
        .followRedirects(false).followSslRedirects(false).retryOnConnectionFailure(false)
        .connectTimeout(timeoutMs.toLong(), TimeUnit.MILLISECONDS).readTimeout(timeoutMs.toLong(), TimeUnit.MILLISECONDS)
        .writeTimeout(timeoutMs.toLong(), TimeUnit.MILLISECONDS).callTimeout(timeoutMs.toLong(), TimeUnit.MILLISECONDS).build()
    override fun newCall(request: WireRequest): RumCall {
        val builder = Request.Builder().url(request.uri.toString())
            .post(request.body().toRequestBody("application/json".toMediaType()))
        request.headers.forEach { (key, value) -> builder.header(key, value) }
        val call = client.newCall(builder.build())
        return object : RumCall {
            override fun cancel() = call.cancel()
            override fun execute(): WireResponse = call.execute().use { response ->
                val source = response.body?.source()
                if (source != null && source.request(maxResponseBytes.toLong() + 1)) throw IOException("response bound")
                WireResponse(response.code, source?.readUtf8() ?: "", response.header("Retry-After"))
            }
        }
    }
}
