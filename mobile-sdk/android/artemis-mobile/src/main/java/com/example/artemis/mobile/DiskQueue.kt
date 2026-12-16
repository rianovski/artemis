package com.example.artemis.mobile

import java.io.ByteArrayOutputStream
import java.io.File
import java.net.HttpURLConnection
import java.net.URL
import java.util.concurrent.atomic.AtomicLong
import java.util.zip.GZIPOutputStream

/**
 * Everything is written to disk first and sent from there, so a device
 * that loses its network keeps its data and sends it when it is back
 * (up to [maxAgeMs]; the intake refuses older data). Oldest files go first
 * when a channel passes its size cap.
 */
internal class DiskQueue(
    root: File,
    /** Intake addresses in the order to try them (remote config first, the built one last). */
    private val endpoints: () -> List<String>,
    private val appKey: String,
    private val maxAgeMs: Long = 18 * 3600 * 1000L,
) {
    class Channel(val name: String, val path: String, val contentType: String, val maxBytes: Long)

    private val channels = listOf(
        Channel("logs", "/v1/logs", "application/x-protobuf", 8L shl 20),
        Channel("traces", "/v1/traces", "application/x-protobuf", 8L shl 20),
        Channel("replay", "/v1/replay", "application/json", 24L shl 20),
    ).associateBy { it.name }
    private val dirs = channels.keys.associateWith { File(root, it).apply { mkdirs() } }
    private val seq = AtomicLong(0)
    private val lock = Object()
    @Volatile private var thread: Thread? = null
    @Volatile var enabled: Boolean = true

    /** When above zero, data waits this long and goes in one batch instead of at once. */
    @Volatile var intervalMs: Long = 0

    /** Stores one request body (compressed here) for [channel]. */
    fun put(channel: String, body: ByteArray) {
        if (!enabled || body.isEmpty()) return
        val dir = dirs[channel] ?: return
        try {
            val name = "%013d-%06d.gz".format(System.currentTimeMillis(), seq.incrementAndGet() % 1_000_000)
            val tmp = File(dir, "$name.tmp")
            tmp.writeBytes(gzip(body))
            tmp.renameTo(File(dir, name))
            trim(channels.getValue(channel), dir)
            if (intervalMs <= 0) kick()
        } catch (_: Throwable) {
            // Monitoring never breaks the app: a full disk only loses telemetry.
        }
    }

    fun kick() {
        synchronized(lock) { lock.notifyAll() }
    }

    fun start() {
        if (thread != null) return
        thread = Thread({ loop() }, "artemis-upload").apply {
            isDaemon = true
            priority = Thread.MIN_PRIORITY
            start()
        }
    }

    fun clear() {
        dirs.values.forEach { d -> d.listFiles()?.forEach { it.delete() } }
    }

    private fun trim(channel: Channel, dir: File) {
        val files = dir.listFiles { f -> f.name.endsWith(".gz") }?.sortedBy { it.name } ?: return
        var total = files.sumOf { it.length() }
        for (f in files) {
            if (total <= channel.maxBytes) break
            total -= f.length()
            f.delete()
        }
    }

    private fun loop() {
        var backoff = 0L
        while (true) {
            try {
                val sent = sendOne()
                backoff = when (sent) {
                    Result.SENT, Result.DROPPED -> 0L
                    Result.EMPTY -> -1L
                    Result.RETRY -> if (backoff <= 0) 5_000L else minOf(backoff * 2, 300_000L)
                }
                val wait = when {
                    backoff > 0 -> backoff
                    backoff < 0 -> if (intervalMs > 0) intervalMs else 10_000L
                    else -> 0L
                }
                if (wait > 0) synchronized(lock) { lock.wait(wait) }
                if (backoff < 0) backoff = 0
            } catch (_: InterruptedException) {
                return
            } catch (_: Throwable) {
                Thread.sleep(10_000L)
            }
        }
    }

    private enum class Result { SENT, DROPPED, RETRY, EMPTY }

    private fun sendOne(): Result {
        val now = System.currentTimeMillis()
        for ((name, dir) in dirs) {
            val files = dir.listFiles { f -> f.name.endsWith(".gz") }?.sortedBy { it.name } ?: continue
            for (f in files) {
                val written = f.name.substringBefore('-').toLongOrNull() ?: 0L
                if (now - written > maxAgeMs) {
                    f.delete()
                    continue
                }
                val code = post(channels.getValue(name), f.readBytes())
                return when {
                    code in 200..299 -> { f.delete(); Result.SENT }
                    // Refused for good (bad key, bad body, too large): retrying cannot help.
                    code in 400..499 && code != 408 && code != 429 -> { f.delete(); Result.DROPPED }
                    else -> Result.RETRY
                }
            }
        }
        return Result.EMPTY
    }

    /** The first address that answers decides; one that cannot be reached passes to the next. */
    private fun post(channel: Channel, gz: ByteArray): Int {
        if (!enabled) return 0
        for (base in endpoints()) {
            val code = postTo(base, channel, gz)
            if (code != 0) return code
        }
        return 0
    }

    private fun postTo(base: String, channel: Channel, gz: ByteArray): Int {
        var conn: HttpURLConnection? = null
        return try {
            conn = (URL(base.trimEnd('/') + channel.path).openConnection() as HttpURLConnection).apply {
                requestMethod = "POST"
                connectTimeout = 15_000
                readTimeout = 30_000
                doOutput = true
                setFixedLengthStreamingMode(gz.size)
                setRequestProperty("Content-Type", channel.contentType)
                setRequestProperty("Content-Encoding", "gzip")
                setRequestProperty("X-Artemis-App-Key", appKey)
                setRequestProperty("User-Agent", "artemis-mobile/${BuildConfig.SDK_VERSION}")
            }
            conn.outputStream.use { it.write(gz) }
            val code = conn.responseCode
            (if (code >= 400) conn.errorStream else conn.inputStream)?.use { it.readBytes() }
            code
        } catch (_: Throwable) {
            0
        } finally {
            conn?.disconnect()
        }
    }

    companion object {
        fun gzip(b: ByteArray): ByteArray {
            val out = ByteArrayOutputStream(b.size / 4 + 64)
            GZIPOutputStream(out).use { it.write(b) }
            return out.toByteArray()
        }
    }
}
