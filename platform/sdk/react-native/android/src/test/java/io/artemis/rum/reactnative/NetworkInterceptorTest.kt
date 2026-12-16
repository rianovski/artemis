package io.artemis.rum.reactnative

import io.artemis.rum.*
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate
import org.junit.Assert.*
import org.junit.Test
import java.net.URI
import java.util.concurrent.TimeUnit

class NetworkInterceptorTest {
    private fun sdk() = ArtemisRum(RumConfig(URI("https://collector.invalid"), "p".repeat(32), "fixture", "1", "1", setOf("/safe/{id}"), traceHosts = setOf("localhost"), flushIntervalMs = 60_000), RumTransport { error("not flushed") })
    @Test fun oldRuntimeLeaseCannotCaptureARequestInTheNextAccount() {
        MockWebServer().use { server ->
            server.start(); server.enqueue(MockResponse().setBody("ok"))
            sdk().use { rum ->
                rum.setConsent(true)
                val old = requireNotNull(rum.captureLease())
                val client = OkHttpClient.Builder().addNetworkInterceptor(ReactNativeNetworkInterceptor(rum, setOf("/safe/{id}")) { old }).build()
                rum.resetSessionAsync().get(5, TimeUnit.SECONDS)
                assertNotNull(rum.captureLease())
                client.newCall(Request.Builder().url(server.url("/old-account")).header("X-Artemis-RUM-Route", "/safe/{id}").header("X-Artemis-RUM-Lease", "old-runtime").build()).execute().close()
                val request = server.takeRequest(2, TimeUnit.SECONDS)!!
                assertNull(request.getHeader("X-Artemis-RUM-Route")); assertNull(request.getHeader("X-Artemis-RUM-Lease")); assertEquals(0, rum.stats().queuedEvents)
            }
        }
    }
    @Test fun routeMarkerNeverReachesServerAndUnknownRoutesDoNotCapture() {
        MockWebServer().use { server ->
            server.start()
            sdk().use { rum ->
                rum.setConsent(true)
                val client = OkHttpClient.Builder().addNetworkInterceptor(ReactNativeNetworkInterceptor(rum, setOf("/safe/{id}")) { token -> if (token == "fixture-lease") rum.captureLease() else null }).build()
                for (label in listOf("/safe/{id}", "PRIVATE_SENTINEL")) {
                    server.enqueue(MockResponse().setBody("response sentinel"))
                    client.newCall(Request.Builder().url(server.url("/user?private=sentinel")).header("X-Artemis-RUM-Route", label).header("X-Artemis-RUM-Lease", "fixture-lease").build()).execute().use { assertEquals("response sentinel", it.body!!.string()) }
                    assertNull(server.takeRequest(2, TimeUnit.SECONDS)!!.getHeader("X-Artemis-RUM-Route"))
                }
                assertEquals(1, rum.stats().queuedEvents)
            }
        }
    }
    @Test fun tracedFetchRedirectStripsContextAtUnapprovedHostAndRevoke() {
        val cert = HeldCertificate.Builder().addSubjectAlternativeName("localhost").addSubjectAlternativeName("127.0.0.1").build()
        val certificates = HandshakeCertificates.Builder().heldCertificate(cert).addTrustedCertificate(cert.certificate).build()
        MockWebServer().use { first -> MockWebServer().use { second ->
            first.useHttps(certificates.sslSocketFactory(), false); second.useHttps(certificates.sslSocketFactory(), false)
            first.start(); second.start()
            first.enqueue(MockResponse().setResponseCode(302).addHeader("Location", second.url("/safe").newBuilder().host("127.0.0.1").build()))
            second.enqueue(MockResponse().setBody("ok"))
            sdk().use { rum ->
                rum.setConsent(true)
                val client = OkHttpClient.Builder().sslSocketFactory(certificates.sslSocketFactory(), certificates.trustManager).addNetworkInterceptor(ReactNativeNetworkInterceptor(rum, setOf("/safe/{id}")) { token -> if (token == "fixture-lease") rum.captureLease() else null }).build()
                val request = Request.Builder().url(first.url("/safe")).header("X-Artemis-RUM-Route", "/safe/{id}").header("X-Artemis-RUM-Lease", "fixture-lease").build()
                client.newCall(request).execute().close()
                val initial = first.takeRequest(2, TimeUnit.SECONDS)!!
                val redirected = second.takeRequest(2, TimeUnit.SECONDS)!!
                assertNotNull(initial.getHeader("traceparent")); assertNull(redirected.getHeader("traceparent"))
                assertNull(initial.getHeader("X-Artemis-RUM-Route")); assertNull(redirected.getHeader("X-Artemis-RUM-Route"))
                assertEquals(2, rum.stats().queuedEvents)
                rum.setConsent(false); first.enqueue(MockResponse().setBody("ok"))
                client.newCall(request).execute().close()
                val revoked = first.takeRequest(2, TimeUnit.SECONDS)!!
                assertNull(revoked.getHeader("traceparent")); assertNull(revoked.getHeader("X-Artemis-RUM-Route")); assertEquals(0, rum.stats().queuedEvents)
            }
        } }
    }
}
