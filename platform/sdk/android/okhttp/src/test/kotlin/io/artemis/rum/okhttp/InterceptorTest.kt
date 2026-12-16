package io.artemis.rum.okhttp

import io.artemis.rum.*
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate
import java.net.URI
import java.util.concurrent.TimeUnit
import kotlin.test.*

class InterceptorTest {
    private fun sdk() = ArtemisRum(RumConfig(URI("https://collector.invalid"), "p".repeat(32), "fixture", "1", "1", setOf("/safe/{id}"), traceHosts = setOf("localhost"), flushIntervalMs = 60_000), RumTransport { error("not flushed") })
    @Test fun preservesBodyAndExceptionsAndCollectsOnlyStaticRoute() {
        MockWebServer().use { server ->
            server.start(); server.enqueue(MockResponse().setBody("sentinel response"))
            sdk().use { rum ->
                rum.setConsent(true)
                val client = OkHttpClient.Builder().addNetworkInterceptor(RumInterceptor(rum) { "/safe/{id}" }).build()
                client.newCall(Request.Builder().url(server.url("/raw-user?secret=sentinel")).build()).execute().use { response ->
                    assertEquals("sentinel response", response.body!!.string())
                }
                assertEquals(1, rum.stats().queuedEvents)
                assertNull(server.takeRequest().getHeader("traceparent")) // HTTP never gets trace headers.
                val broken = OkHttpClient.Builder().addNetworkInterceptor(RumInterceptor(rum) { throw IllegalStateException() }).build()
                server.enqueue(MockResponse().setResponseCode(418))
                broken.newCall(Request.Builder().url(server.url("/")).build()).execute().use { assertEquals(418, it.code) }
                assertEquals(1, rum.stats().queuedEvents)
            }
        }
    }
    @Test fun redirectHostAndRevocationCannotLeakGeneratedTraceHeaders() {
        val cert = HeldCertificate.Builder().addSubjectAlternativeName("localhost").addSubjectAlternativeName("127.0.0.1").build()
        val certificates = HandshakeCertificates.Builder().heldCertificate(cert).addTrustedCertificate(cert.certificate).build()
        MockWebServer().use { first -> MockWebServer().use { second ->
            first.useHttps(certificates.sslSocketFactory(), false); second.useHttps(certificates.sslSocketFactory(), false)
            first.start(); second.start()
            first.enqueue(MockResponse().setResponseCode(302).addHeader("Location", second.url("/safe").newBuilder().host("127.0.0.1").build()))
            second.enqueue(MockResponse().setBody("ok"))
            sdk().use { rum ->
                rum.setConsent(true)
                val client = OkHttpClient.Builder().sslSocketFactory(certificates.sslSocketFactory(), certificates.trustManager).addNetworkInterceptor(RumInterceptor(rum) { "/safe/{id}" }).build()
                client.newCall(Request.Builder().url(first.url("/safe")).build()).execute().close()
                assertNotNull(first.takeRequest(2, TimeUnit.SECONDS)!!.getHeader("traceparent"))
                assertNull(second.takeRequest(2, TimeUnit.SECONDS)!!.getHeader("traceparent"))
                assertEquals(2, rum.stats().queuedEvents)
                rum.setConsent(false); first.enqueue(MockResponse().setBody("ok"))
                client.newCall(Request.Builder().url(first.url("/safe")).build()).execute().close()
                assertNull(first.takeRequest()!!.getHeader("traceparent")); assertEquals(0, rum.stats().queuedEvents)
            }
        } }
    }
}
