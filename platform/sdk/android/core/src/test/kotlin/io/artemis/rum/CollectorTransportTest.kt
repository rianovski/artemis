package io.artemis.rum

import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import java.net.CookieHandler
import java.net.CookieManager
import java.net.HttpCookie
import java.io.IOException
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import kotlin.test.*

class CollectorTransportTest {
    @Test fun boundsResponsesAndDoesNotFollowRedirectsOrUseGlobalCookies() {
        MockWebServer().use { server ->
            server.start()
            val old = CookieHandler.getDefault()
            val cookies = CookieManager().apply { cookieStore.add(server.url("/").toUri(), HttpCookie("secret", "sentinel")) }
            CookieHandler.setDefault(cookies)
            try {
                server.enqueue(MockResponse().setResponseCode(302).addHeader("Location", server.url("/private")))
                val response = CollectorHttpTransport().newCall(WireRequest(server.url("/ingest").toUri(), emptyMap(), "{}".toByteArray())).execute()
                assertEquals(302, response.status); assertEquals(1, server.requestCount)
                assertNull(server.takeRequest().getHeader("Cookie"))
                server.enqueue(MockResponse().setBody("x".repeat(300)))
                assertFailsWith<IOException> { CollectorHttpTransport(maxResponseBytes = 256).newCall(WireRequest(server.url("/").toUri(), emptyMap(), byteArrayOf())).execute() }
            } finally { CookieHandler.setDefault(old) }
        }
    }
    @Test fun callDeadlineAndCancellationBoundBlockedResponses() {
        MockWebServer().use { server ->
            server.start()
            server.enqueue(MockResponse().setBody("{}").setBodyDelay(3, TimeUnit.SECONDS))
            val call = CollectorHttpTransport(timeoutMs = 200).newCall(WireRequest(server.url("/").toUri(), emptyMap(), byteArrayOf()))
            val start = System.nanoTime()
            assertFailsWith<IOException> { call.execute() }
            assertTrue(TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - start) < 2000)
            server.enqueue(MockResponse().setBody("{}").setBodyDelay(3, TimeUnit.SECONDS))
            val blocked = CollectorHttpTransport().newCall(WireRequest(server.url("/").toUri(), emptyMap(), byteArrayOf()))
            val executor = Executors.newSingleThreadExecutor()
            try {
                val future = executor.submit<Boolean> { try { blocked.execute(); false } catch (_: IOException) { true } }
                server.takeRequest(2, TimeUnit.SECONDS); server.takeRequest(2, TimeUnit.SECONDS)
                blocked.cancel(); assertTrue(future.get(2, TimeUnit.SECONDS))
            } finally { executor.shutdownNow() }
        }
    }
}
