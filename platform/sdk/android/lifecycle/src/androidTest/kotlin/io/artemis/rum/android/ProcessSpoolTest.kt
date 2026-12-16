package io.artemis.rum.android

import android.app.Application
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import io.artemis.rum.*
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import org.junit.runner.RunWith
import java.io.File
import java.net.URI
import java.security.MessageDigest
import java.util.concurrent.TimeUnit

/** Run seed and recover in separate instrumentation invocations, with force-stop between them. */
@RunWith(AndroidJUnit4::class)
class ProcessSpoolTest {
    @Test fun processBoundaryRecovery() {
        val mode = InstrumentationRegistry.getArguments().getString("spool_mode")
        assumeTrue(mode == "seed" || mode == "recover")
        val app = InstrumentationRegistry.getInstrumentation().targetContext.applicationContext as Application
        val spool = EncryptedFileSpool(app, "process-recovery")
        val digestFile = File(app.noBackupFilesDir, "process-recovery.sha256")
        val config = RumConfig(URI("https://collector.invalid"), "p".repeat(32), "process-fixture", "1", "1", setOf("Home"), flushIntervalMs = 60000)
        fun hash(bytes: ByteArray) = MessageDigest.getInstance("SHA-256").digest(bytes)
        var lastBatch: ByteArray? = null
        val wire = RumTransport { request -> object : RumCall {
            override fun cancel() = Unit
            override fun execute(): WireResponse {
                if (request.uri.path.endsWith("/events")) {
                    lastBatch = request.body()
                    if (mode == "seed") throw java.io.IOException("ambiguous receipt fixture")
                    assertArrayEquals(digestFile.readBytes(), hash(request.body()))
                    // Keep this attempt ambiguous: equality proves resumption without changing the batch.
                    throw java.io.IOException("verified retry")
                }
                val id = request.headers.getValue("X-Artemis-Session-Id")
                val token = request.headers.getValue("Authorization").removePrefix("Bearer ")
                return WireResponse(201, "{\"session_id\":\"$id\",\"ingest_token\":\"$token\",\"expires_at_ms\":${System.currentTimeMillis() + 300000}}")
            }
        } }
        if (mode == "seed") {
            spool.clear(); digestFile.delete()
            val sdk = ArtemisRum(config, wire, spool = spool)
            sdk.setConsent(true); assertTrue(sdk.screen("Home")); assertTrue(sdk.flush().get(5, TimeUnit.SECONDS))
            assertFalse(sdk.flush().get(5, TimeUnit.SECONDS)); digestFile.writeBytes(hash(requireNotNull(lastBatch)))
            // Deliberately leave SDK open: the orchestrator force-stops this process to simulate death.
            assertTrue(File(app.noBackupFilesDir, "artemis-rum-process-recovery.bin").exists())
        } else {
            val sdk = ArtemisRum(config, wire, spool = spool)
            try {
                sdk.setConsent(true); assertTrue(sdk.restore().get(5, TimeUnit.SECONDS)); assertEquals(1, sdk.stats().queuedEvents)
                assertFalse(sdk.flush().get(5, TimeUnit.SECONDS)); assertNotNull(lastBatch)
                sdk.setConsentAsync(false).get(5, TimeUnit.SECONDS); assertNull(spool.load(1024 * 1024))
            } finally { sdk.closeAsync().get(5, TimeUnit.SECONDS); digestFile.delete() }
        }
    }
}
