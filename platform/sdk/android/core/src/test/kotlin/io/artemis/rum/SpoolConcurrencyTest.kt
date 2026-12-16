package io.artemis.rum

import kotlinx.serialization.json.*
import java.net.URI
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import kotlin.test.*

class SpoolConcurrencyTest {
    private fun config(interval: Long = 60_000) = RumConfig(URI("https://collector.example"), "p".repeat(32), "fixture", "1", "1", setOf("Home", "tap"), flushIntervalMs = interval)
    private val offline = RumTransport { object : RumCall { override fun execute(): WireResponse = throw java.io.IOException(); override fun cancel() = Unit } }
    private class SlowSpool : RumSpool {
        val writing = CountDownLatch(1)
        val release = CountDownLatch(1)
        val writes = AtomicInteger()
        val clears = AtomicInteger()
        @Volatile var saved: ByteArray? = null
        override fun load(maxBytes: Int) = saved?.copyOf()
        override fun write(bytes: ByteArray) {
            if (writes.incrementAndGet() == 1) { writing.countDown(); check(release.await(10, TimeUnit.SECONDS)) }
            saved = bytes.copyOf()
        }
        override fun clear() { clears.incrementAndGet(); saved = null }
    }
    @Test fun slowWriteDoesNotBlockCaptureRevokeOrRegrantAndPurgesStaleGeneration() {
        val spool = SlowSpool()
        val sdk = ArtemisRum(config(), offline, spool = spool)
        val caller = Executors.newSingleThreadExecutor()
        try {
            sdk.setConsent(true); assertTrue(sdk.screen("Home")); assertTrue(spool.writing.await(3, TimeUnit.SECONDS))
            // The storage worker stays blocked through all application-thread operations below.
            assertTrue(caller.submit<Boolean> { sdk.action("tap") }.get(1, TimeUnit.SECONDS))
            val purge = caller.submit<java.util.concurrent.CompletableFuture<Unit>> { sdk.setConsentAsync(false) }.get(1, TimeUnit.SECONDS)
            assertFalse(purge.isDone); assertEquals(0, sdk.stats().queuedEvents)
            repeat(1000) { assertSame(purge, sdk.setConsentAsync(false)) }
            sdk.setConsent(true); assertTrue(sdk.action("tap"))
            assertEquals(1, sdk.stats().queuedEvents)
            spool.release.countDown(); purge.get(3, TimeUnit.SECONDS)
            sdk.flush().get(3, TimeUnit.SECONDS) // worker barrier and frozen bootstrap persistence
            val queue = Json.parseToJsonElement(assertNotNull(spool.saved).toString(Charsets.UTF_8)).jsonObject.getValue("queue").jsonArray
            assertEquals(listOf("tap"), queue.map { it.jsonObject.getValue("event").jsonObject.getValue("name").jsonPrimitive.content })
            assertEquals(1, spool.clears.get())
        } finally { spool.release.countDown(); sdk.closeAsync().get(3, TimeUnit.SECONDS); caller.shutdownNow() }
    }
    @Test fun closeDrainsQueuedPurgeAfterBlockedWrite() {
        val spool = SlowSpool(); val sdk = ArtemisRum(config(), offline, spool = spool)
        try {
            sdk.setConsent(true); sdk.screen("Home"); assertTrue(spool.writing.await(3, TimeUnit.SECONDS))
            val closed = sdk.closeAsync(); assertFalse(closed.isDone); assertSame(closed, sdk.closeAsync())
            assertFalse(sdk.action("tap")); spool.release.countDown(); closed.get(3, TimeUnit.SECONDS)
            assertNull(spool.saved); assertEquals(1, spool.clears.get())
        } finally { spool.release.countDown(); sdk.closeAsync().get(3, TimeUnit.SECONDS) }
    }
    @Test fun captureBurstCoalescesPersistenceWhileKeepingLatestSnapshot() {
        val spool = SlowSpool(); val sdk = ArtemisRum(config(), offline, spool = spool)
        try {
            sdk.setConsent(true); sdk.screen("Home"); assertTrue(spool.writing.await(3, TimeUnit.SECONDS))
            repeat(2000) { sdk.action("tap") }
            assertEquals(512, sdk.stats().queuedEvents); assertEquals(1, spool.writes.get())
            spool.release.countDown(); sdk.flush().get(3, TimeUnit.SECONDS)
            assertTrue(spool.writes.get() <= 3) // initial, one coalesced update, frozen request write
            assertEquals(512, Json.parseToJsonElement(assertNotNull(spool.saved).toString(Charsets.UTF_8)).jsonObject.getValue("queue").jsonArray.size)
        } finally { spool.release.countDown(); sdk.closeAsync().get(3, TimeUnit.SECONDS) }
    }
    @Test fun slowRestoreCoalescesAndCannotResurrectAfterAccountBoundary() {
        val seedSpool = SlowSpool().apply { release.countDown() }
        val seed = ArtemisRum(config(), offline, spool = seedSpool)
        seed.setConsent(true); seed.screen("Home"); seed.flush().get(3, TimeUnit.SECONDS)
        val saved = assertNotNull(seedSpool.saved).copyOf(); seed.closeAsync().get(3, TimeUnit.SECONDS)
        val loading = CountDownLatch(1); val release = CountDownLatch(1)
        val spool = object : RumSpool {
            var bytes: ByteArray? = saved
            override fun load(maxBytes: Int): ByteArray? { val old = bytes?.copyOf(); loading.countDown(); check(release.await(10, TimeUnit.SECONDS)); return old }
            override fun write(bytes: ByteArray) { this.bytes = bytes.copyOf() }
            override fun clear() { bytes = null }
        }
        val sdk = ArtemisRum(config(100), offline, spool = spool)
        try {
            sdk.setConsent(true); val restoring = sdk.restore(); assertTrue(loading.await(3, TimeUnit.SECONDS))
            repeat(1000) { assertSame(restoring, sdk.restore()) }
            val purge = sdk.setConsentAsync(false); sdk.setConsent(true); assertTrue(sdk.action("tap"))
            release.countDown(); assertFalse(restoring.get(3, TimeUnit.SECONDS)); purge.get(3, TimeUnit.SECONDS)
            sdk.flush().get(3, TimeUnit.SECONDS)
            assertEquals(1, sdk.stats().queuedEvents)
            val restoredNames = Json.parseToJsonElement(assertNotNull(spool.bytes).toString(Charsets.UTF_8)).jsonObject.getValue("queue").jsonArray.map { it.jsonObject.getValue("event").jsonObject.getValue("name").jsonPrimitive.content }
            assertEquals(listOf("tap"), restoredNames)
        } finally { release.countDown(); sdk.closeAsync().get(3, TimeUnit.SECONDS) }
    }
}
