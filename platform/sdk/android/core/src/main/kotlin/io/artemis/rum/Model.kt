package io.artemis.rum

import java.net.URI
import java.security.SecureRandom
import java.util.concurrent.TimeUnit

/** Labels must be static application-defined names or route templates, never user values. */
data class RumConfig @JvmOverloads constructor(
    val endpoint: URI,
    val publicProjectKey: String,
    val application: String,
    val release: String,
    val buildId: String,
    val labels: Set<String>,
    val metricKeys: Set<String> = emptySet(),
    val traceHosts: Set<String> = emptySet(),
    val maxQueueBytes: Int = 512 * 1024,
    val maxQueueEvents: Int = 512,
    val maxBatchBytes: Int = 64 * 1024,
    val queueTtlMs: Long = 300_000,
    val flushIntervalMs: Long = 5_000,
    val platform: String = "android",
    val maxRetries: Int = 5,
    val maxRetryDelayMs: Long = 60_000,
) {
    init {
        require(endpoint.scheme == "https" && endpoint.host != null && endpoint.rawUserInfo == null && endpoint.rawQuery == null && endpoint.rawFragment == null)
        require(endpoint.path.isNullOrEmpty() || endpoint.path == "/")
        require(publicProjectKey.length in 32..256 && publicProjectKey.all { it.code in 33..126 })
        require(listOf(application, release, buildId).all { it.matches(Regex("[A-Za-z0-9_.-]{1,128}")) })
        require(labels.all { it.matches(Regex("[A-Za-z0-9_./:{} -]{1,128}")) })
        require(metricKeys.all { it.matches(Regex("[A-Za-z0-9_.-]{1,64}")) && !sensitive(it) })
        require(traceHosts.all { it.matches(Regex("[a-z0-9.-]+")) })
        require(maxBatchBytes in 1024..200_000 && maxQueueBytes in maxBatchBytes..20_971_520)
        require(maxQueueEvents in 1..10_000 && queueTtlMs in 1_000..604_800_000 && flushIntervalMs in 100..60_000)
        require(maxRetries in 0..20 && maxRetryDelayMs in 1000..300_000)
        require(platform in setOf("android", "react_native", "flutter"))
    }
}

internal fun sensitive(key: String): Boolean = listOf("password", "passwd", "secret", "token", "cookie", "authorization", "clipboard", "request.body", "response.body").any { key.lowercase().contains(it) }
internal object Ids {
    private val random = SecureRandom()
    fun id(): String = hex(16)
    fun capability(): String = hex(32)
    private fun hex(size: Int): String = ByteArray(size).also(random::nextBytes).joinToString("") { "%02x".format(it.toInt() and 255) }
}

interface RumClock {
    fun wallTimeMs(): Long
    fun monotonicMs(): Long
}
internal object SystemRumClock : RumClock {
    override fun wallTimeMs() = System.currentTimeMillis()
    override fun monotonicMs() = TimeUnit.NANOSECONDS.toMillis(System.nanoTime())
}

/** A callback lease expires on revocation, logout/reset, and every consent transition. */
class CaptureLease internal constructor(internal val generation: Long)
data class TraceContext(val traceId: String, val spanId: String) {
    init {
        require(traceId.matches(Regex("[0-9a-f]{32}")) && traceId.any { it != '0' })
        require(spanId.matches(Regex("[0-9a-f]{16}")) && spanId.any { it != '0' })
    }
    fun traceparent(): String = "00-$traceId-$spanId-01"
}
data class RumStats(val queuedEvents: Int, val queuedBytes: Int, val droppedEvents: Long, val consent: Boolean, val sentEvents: Long, val retryAttempts: Long, val failedAttempts: Long, val retryPaused: Boolean, val spoolFailures: Long)

enum class DiagnosticSource(internal val wireName: String, internal val previousProcess: Boolean = false) {
    APPLICATION_REPORTED("application_reported"), OS_CONFIRMED_ANR("os_confirmed_anr", true),
    OS_JVM_CRASH("os_jvm_crash", true), OS_NATIVE_CRASH("os_native_crash", true), SUSPECTED_MAIN_THREAD_HANG("suspected_main_thread_hang")
}
