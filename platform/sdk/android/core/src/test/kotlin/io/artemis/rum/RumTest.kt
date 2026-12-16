package io.artemis.rum

import kotlinx.serialization.json.*
import java.net.URI
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlin.test.*

class RumTest {
    private class MemorySpool(initial: ByteArray? = null) : RumSpool {
        @Volatile var data: ByteArray? = initial?.copyOf()
        override fun load(maxBytes: Int) = data?.also { require(it.size <= maxBytes) }?.copyOf()
        override fun write(bytes: ByteArray) { data = bytes.copyOf() }
        override fun clear() { data = null }
    }
    private class Clock : RumClock {
        var now = 10_000L
        override fun wallTimeMs() = now
        override fun monotonicMs() = now
    }
    private fun config() = RumConfig(URI("https://collector.example"), "p".repeat(32), "fixture", "1.0", "build-1", setOf("Home", "/users/{id}", "handled", "tap"), setOf("startup.duration_ms"), setOf("api.example"), flushIntervalMs = 60_000)
    private class Fake : RumTransport {
        val requests = mutableListOf<WireRequest>()
        var handler: (WireRequest) -> WireResponse = ::validResponse
        override fun newCall(request: WireRequest): RumCall = object : RumCall {
            override fun execute(): WireResponse { requests += request; return handler(request) }
            override fun cancel() = Unit
        }
    }
    companion object {
        private fun body(request: WireRequest) = Json.parseToJsonElement(request.body().toString(Charsets.UTF_8)).jsonObject
        private fun validResponse(request: WireRequest): WireResponse {
            if (request.uri.path.endsWith("/events")) {
                val value = body(request)
                return WireResponse(200, buildJsonObject {
                    put("batch_id", value.getValue("batch_id")); put("first_sequence", value.getValue("first_sequence"))
                    put("last_sequence", value.getValue("first_sequence").jsonPrimitive.long + value.getValue("events").jsonArray.size - 1); put("duplicate", false)
                }.toString())
            }
            return WireResponse(201, buildJsonObject {
                put("session_id", request.headers.getValue("X-Artemis-Session-Id")); put("ingest_token", request.headers.getValue("Authorization").removePrefix("Bearer ")); put("expires_at_ms", 9999999999999)
            }.toString())
        }
    }
    private fun ArtemisRum.flushNow() = flush().get(5, TimeUnit.SECONDS)

    @Test fun consentPrivacyAndNumericBounds() {
        val wire = Fake()
        ArtemisRum(config(), wire).use { sdk ->
            assertFalse(sdk.screen("Home")); assertNull(sdk.captureLease()); assertFalse(sdk.flushNow()); assertTrue(wire.requests.isEmpty())
            sdk.setConsent(true)
            assertFalse(sdk.screen("sentinel-secret@example.com"))
            assertFalse(sdk.custom("Home", mapOf("password" to 123.0)))
            assertFalse(sdk.metric("Home", "startup.duration_ms", Double.NaN))
            assertTrue(sdk.screen("Home")); assertTrue(sdk.error("handled"))
            sdk.flushNow(); sdk.flushNow()
            val serialized = wire.requests.joinToString { it.body().toString(Charsets.UTF_8) }
            assertFalse(serialized.contains("sentinel")); assertFalse(serialized.contains("password"))
            assertEquals(0, sdk.stats().queuedEvents)
        }
    }
    @Test fun ambiguousBootstrapRetriesIdenticalIdentityAndMetadata() {
        val wire = Fake()
        wire.handler = { throw java.io.IOException("offline") }
        ArtemisRum(config(), wire).use { sdk ->
            sdk.setConsent(true); sdk.screen("Home"); assertFalse(sdk.flushNow())
            wire.handler = ::validResponse
            assertTrue(sdk.flushNow())
            assertEquals(wire.requests[0].headers, wire.requests[1].headers)
            assertContentEquals(wire.requests[0].body(), wire.requests[1].body())
            assertEquals(32, wire.requests[0].headers.getValue("X-Artemis-Session-Id").length)
            assertEquals(71, wire.requests[0].headers.getValue("Authorization").length)
        }
    }
    @Test fun exactBatchRetryAndReceiptMismatchNeverAdvance() {
        val wire = Fake()
        ArtemisRum(config(), wire).use { sdk ->
            sdk.setConsent(true); sdk.screen("Home"); sdk.flushNow()
            wire.handler = { WireResponse(200, "{}") }
            assertFalse(sdk.flushNow()); sdk.action("tap"); assertFalse(sdk.flushNow())
            val batches = wire.requests.filter { it.uri.path.endsWith("/events") }
            assertTrue(batches.size >= 2)
            assertContentEquals(batches.first().body(), batches.last().body())
            assertEquals(2, sdk.stats().queuedEvents)
            wire.handler = ::validResponse
            sdk.flushNow(); sdk.flushNow()
            assertEquals(0, sdk.stats().queuedEvents)
        }
    }
    @Test fun queueCapsTtlAndGenerationLeases() {
        val clock = Clock()
        ArtemisRum(config().copy(maxQueueEvents = 2, queueTtlMs = 1000), Fake(), clock).use { sdk ->
            sdk.setConsent(true); val old = sdk.captureLease()!!
            assertTrue(sdk.screen("Home")); assertTrue(sdk.screen("Home")); assertFalse(sdk.screen("Home"))
            clock.now += 1001
            assertTrue(sdk.screen("Home")); assertEquals(1, sdk.stats().queuedEvents)
            assertFalse(sdk.network(old, "/users/{id}", 1, 200))
            val next = sdk.captureLease()!!
            sdk.setConsent(false); sdk.setConsent(true)
            assertFalse(sdk.network(next, "/users/{id}", 1, 200)); assertEquals(0, sdk.stats().queuedEvents)
        }
    }
    @Test fun revokeCancelsInflightAndRejectsLateAck() {
        val started = CountDownLatch(1); val release = CountDownLatch(1); val cancelled = CountDownLatch(1)
        val transport = RumTransport { request -> object : RumCall {
            override fun execute(): WireResponse { started.countDown(); release.await(3, TimeUnit.SECONDS); return validResponse(request) }
            override fun cancel() { cancelled.countDown() }
        } }
        ArtemisRum(config(), transport).use { sdk ->
            sdk.setConsent(true); sdk.screen("Home"); val pending = sdk.flush()
            assertTrue(started.await(3, TimeUnit.SECONDS))
            assertSame(pending, sdk.flush())
            sdk.setConsent(false); assertTrue(cancelled.await(1, TimeUnit.SECONDS)); release.countDown()
            assertFalse(pending.get(3, TimeUnit.SECONDS)); assertEquals(0, sdk.stats().queuedEvents)
            sdk.setConsent(true); assertEquals(0, sdk.stats().queuedEvents)
        }
    }
    @Test fun traceRequiresConsentLeaseAndExactHttpsHost() {
        ArtemisRum(config(), Fake()).use { sdk ->
            sdk.setConsent(true); val lease = sdk.captureLease()!!
            assertNull(sdk.traceContext(lease, "http", "api.example")); assertNull(sdk.traceContext(lease, "https", "api.example.evil"))
            assertNotNull(sdk.traceContext(lease, "https", "api.example"))
            sdk.resetSession(); assertNull(sdk.traceContext(lease, "https", "api.example"))
        }
    }
    @Test fun terminalResponseDropsIdentityRatherThanRetryingForbiddenSession() {
        val wire = Fake()
        ArtemisRum(config(), wire).use { sdk ->
            sdk.setConsent(true); sdk.screen("Home"); sdk.flushNow()
            wire.handler = { WireResponse(410, "{}") }; sdk.flushNow(); assertEquals(0, sdk.stats().queuedEvents)
            wire.handler = ::validResponse; sdk.screen("Home"); sdk.flushNow()
            val starts = wire.requests.filter { it.headers.containsKey("X-Artemis-Session-Id") }
            assertEquals(2, starts.size); assertNotEquals(starts[0].headers, starts[1].headers)
        }
    }
    @Test fun configCopiesPolicyAndWireBodies() {
        val labels = mutableSetOf("Home")
        val wire = Fake()
        ArtemisRum(config().copy(labels = labels), wire).use { sdk ->
            labels += "sentinel"; sdk.setConsent(true); assertFalse(sdk.screen("sentinel")); sdk.screen("Home"); sdk.flushNow()
            val request = wire.requests.first(); val before = request.body(); request.body().fill(0); assertContentEquals(before, request.body())
        }
    }
    @Test fun rejectsInsecureCollectorAndSensitiveMetricNames() {
        assertFailsWith<IllegalArgumentException> { config().copy(endpoint = URI("http://collector.example")) }
        assertFailsWith<IllegalArgumentException> { config().copy(metricKeys = setOf("auth.token")) }
    }

    @Test fun retryBudgetPausesAndExplicitFlushCanResume() {
        val wire = Fake().apply { handler = { WireResponse(429, "{}", "120") } }
        ArtemisRum(config().copy(maxRetries = 0, flushIntervalMs = 100), wire).use { sdk ->
            sdk.setConsent(true); sdk.screen("Home")
            assertFalse(sdk.flushNow()); assertTrue(sdk.stats().retryPaused)
            Thread.sleep(250)
            assertEquals(1, wire.requests.size)
            assertEquals(1, sdk.stats().failedAttempts)
            assertEquals(0, sdk.stats().retryAttempts)
            wire.handler = ::validResponse
            assertTrue(sdk.flushNow()); assertFalse(sdk.stats().retryPaused)
            sdk.flushNow(); assertEquals(1, sdk.stats().sentEvents)
        }
    }

    @Test fun pausedRetryStillExpiresWithoutAnotherCaptureOrFlush() {
        val wire = Fake().apply { handler = { WireResponse(429, "{}") } }
        ArtemisRum(config().copy(maxRetries = 0, queueTtlMs = 1000, flushIntervalMs = 100), wire).use { sdk ->
            sdk.setConsent(true); sdk.screen("Home"); sdk.flushNow(); assertTrue(sdk.stats().retryPaused)
            Thread.sleep(1250)
            assertEquals(0, sdk.stats().queuedEvents)
            assertEquals(1, wire.requests.size)
        }
    }

    @Test fun lostBatchReceiptSurvivesSpoolRecoveryWithIdenticalPayload() {
        val spool = MemorySpool(); val clock = Clock(); val wire = Fake()
        val sdk = ArtemisRum(config(), wire, clock, spool)
        sdk.setConsent(true); sdk.screen("Home"); sdk.flushNow()
        wire.handler = { throw java.io.IOException("ambiguous commit") }
        assertFalse(sdk.flushNow())
        val before = wire.requests.last().body()
        val saved = assertNotNull(spool.data).copyOf()
        sdk.close()
        val recoveredSpool = MemorySpool(saved)
        val recoveredWire = Fake()
        ArtemisRum(config(), recoveredWire, clock, recoveredSpool).use { recovered ->
            recovered.setConsent(true)
            assertTrue(recovered.restore().get(3, TimeUnit.SECONDS))
            assertTrue(recovered.flushNow())
            assertContentEquals(before, recoveredWire.requests.single().body())
            assertEquals(0, recovered.stats().queuedEvents)
        }
    }

    @Test fun explicitInitialDenialPurgesPreviousLaunchAndTamperedSpoolIsDiscarded() {
        val spool = MemorySpool(); val clock = Clock()
        val sdk = ArtemisRum(config(), Fake(), clock, spool)
        sdk.setConsent(true); sdk.screen("Home"); sdk.flushNow()
        val saved = assertNotNull(spool.data).copyOf()
        sdk.close()
        val denied = MemorySpool(saved)
        ArtemisRum(config(), Fake(), clock, denied).use { client ->
            client.setConsentAsync(false).get(3, TimeUnit.SECONDS)
            assertNull(denied.data)
            client.setConsent(true)
            assertFalse(client.restore().get(3, TimeUnit.SECONDS))
        }
        val mutations: List<(JsonObject) -> JsonObject> = listOf(
            { state -> JsonObject(state + ("elapsed" to JsonPrimitive(Long.MAX_VALUE))) },
            { state -> JsonObject(state + ("sequence" to JsonPrimitive(-1))) },
            { state ->
                val first = state.getValue("queue").jsonArray[0].jsonObject
                val event = first.getValue("event").jsonObject
                val corrupt = JsonObject(event + ("attributes" to buildJsonObject { put("password", "SECRET_CANARY") }))
                JsonObject(state + ("queue" to JsonArray(listOf(JsonObject(first + ("event" to corrupt))))))
            },
            { state ->
                val first = state.getValue("queue").jsonArray[0].jsonObject
                val event = first.getValue("event").jsonObject
                val corrupt = JsonObject(event + ("id" to JsonPrimitive("invalid")))
                val entry = JsonObject(first + ("event" to corrupt))
                JsonObject(state + ("queue" to JsonArray(listOf(entry))))
            },
        )
        for (mutate in mutations) {
            val damaged = MemorySpool(mutate(Json.parseToJsonElement(saved.toString(Charsets.UTF_8)).jsonObject).toString().toByteArray())
            ArtemisRum(config(), Fake(), clock, damaged).use { client ->
                client.setConsent(true)
                assertFalse(client.restore().get(3, TimeUnit.SECONDS))
                assertEquals(0, client.stats().queuedEvents)
                assertNull(damaged.data)
            }
        }
    }
}
