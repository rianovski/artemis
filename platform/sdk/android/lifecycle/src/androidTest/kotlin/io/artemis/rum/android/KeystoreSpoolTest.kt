package io.artemis.rum.android

import android.app.Application
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import io.artemis.rum.*
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import java.io.File
import java.net.URI
import java.security.KeyStore
import java.util.concurrent.TimeUnit

@RunWith(AndroidJUnit4::class)
class KeystoreSpoolTest {
    private val app get() = InstrumentationRegistry.getInstrumentation().targetContext.applicationContext as Application
    @Test fun encryptedAtomicRoundTripTamperAndKeyDeletion() {
        val name = "instrumented-roundtrip"
        val spool = EncryptedFileSpool(app, name, 4096)
        val file = File(app.noBackupFilesDir, "artemis-rum-$name.bin")
        val alias = "${app.packageName}.artemis.rum.$name.v1"
        val data = "PRE_SANITIZED_PRIVATE_CAPABILITY_CANARY".toByteArray()
        spool.clear()
        try {
            spool.write(data)
            assertArrayEquals(data, spool.load(4096))
            assertEquals(0b110000000, android.system.Os.stat(file.path).st_mode and 0b111111111)
            val encrypted = file.readBytes()
            assertFalse(encrypted.toString(Charsets.ISO_8859_1).contains("PRIVATE_CAPABILITY_CANARY"))
            val keys = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
            assertTrue(keys.containsAlias(alias))
            encrypted[encrypted.lastIndex] = (encrypted.last().toInt() xor 1).toByte()
            file.writeBytes(encrypted)
            assertNull(spool.load(4096)); assertFalse(file.exists()); assertFalse(keys.containsAlias(alias))
            spool.write(data); assertArrayEquals(data, spool.load(4096))
            assertNull(spool.load(1)); assertFalse(file.exists()); assertFalse(keys.containsAlias(alias))
        } finally { spool.clear() }
    }
    @Test fun staleLifecycleCallbacksCannotEnterRegrantedSession() {
        val config = RumConfig(URI("https://collector.invalid"), "p".repeat(32), "fixture", "1", "1", setOf("screen", "foreground", "background"), flushIntervalMs = 60000)
        val offline = RumTransport { object : RumCall { override fun execute(): WireResponse = throw java.io.IOException(); override fun cancel() = Unit } }
        val sdk = ArtemisRum(config, offline)
        try {
            InstrumentationRegistry.getInstrumentation().runOnMainSync {
                sdk.setConsent(true)
                val activity = android.app.Activity()
                val adapter = ActivityRum.install(app, sdk, mapOf(android.app.Activity::class.java to "screen"), "foreground", "background")
                adapter.onActivityStarted(activity); adapter.onActivityResumed(activity)
                assertEquals(2, sdk.stats().queuedEvents)
                sdk.setConsent(false); sdk.setConsent(true)
                adapter.onActivityStarted(activity); adapter.onActivityResumed(activity); adapter.onActivityStopped(activity)
                assertEquals(0, sdk.stats().queuedEvents)
            }
        } finally { sdk.closeAsync().get(5, TimeUnit.SECONDS) }
    }
    @Test fun sdkRevocationPurgesCiphertextAndKeystoreKey() {
        val name = "instrumented-revoke"
        val spool = EncryptedFileSpool(app, name)
        val file = File(app.noBackupFilesDir, "artemis-rum-$name.bin")
        val config = RumConfig(URI("https://collector.invalid"), "p".repeat(32), "fixture", "1", "1", setOf("Home"), flushIntervalMs = 60000)
        val offline = RumTransport { object : RumCall { override fun execute(): WireResponse = throw java.io.IOException(); override fun cancel() = Unit } }
        val sdk = ArtemisRum(config, offline, spool = spool)
        try {
            sdk.setConsent(true); assertTrue(sdk.screen("Home")); sdk.flush().get(5, TimeUnit.SECONDS)
            assertTrue(file.exists())
            sdk.setConsentAsync(false).get(5, TimeUnit.SECONDS)
            assertFalse(file.exists()); assertNull(spool.load(1024 * 1024)); assertEquals(0, sdk.stats().queuedEvents)
        } finally { sdk.closeAsync().get(5, TimeUnit.SECONDS) }
    }
}
