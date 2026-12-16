package com.example.artemis.mobile

import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.net.HttpURLConnection
import java.net.URL

/**
 * What an administrator set for this app in Artemis Insight (Manage
 * Observability › Keys & settings), read from the intake's `/v1/config`.
 * Every field is optional: an absent one keeps what the app was built with.
 */
internal data class Remote(
    /** Kill switch: send nothing, record nothing, until it is lifted. */
    val disabled: Boolean = false,
    /** 0–1, for sessions that start from now on. */
    val sessionSampleRate: Float? = null,
    val replaySampleRate: Float? = null,
    /** Mask every replay text. Only ever makes the replay stricter. */
    val maskAllText: Boolean = false,
    val batchIntervalSeconds: Int? = null,
    val firstPartyHosts: List<String>? = null,
    /** Intake addresses tried before the built-in one. */
    val endpoints: List<String> = emptyList(),
) {
    companion object {
        private val HOST = Regex("^(\\*\\.)?[a-z0-9]([a-z0-9.-]{0,251}[a-z0-9])?$")
        private val ENDPOINT = Regex("^https://[a-z0-9]([a-z0-9.-]{0,251}[a-z0-9])?(:[0-9]{1,5})?(/[A-Za-z0-9._~/-]{0,200})?$")

        /** Reads the intake's answer; anything malformed counts as absent, never as an error. */
        fun parse(text: String): Remote {
            val o = try {
                JSONObject(text)
            } catch (_: Throwable) {
                return Remote()
            }
            fun rate(key: String): Float? =
                if (o.has(key)) o.optDouble(key, Double.NaN).takeIf { it in 0.0..1.0 }?.toFloat() else null
            fun list(key: String, pattern: Regex, max: Int): List<String>? {
                val a: JSONArray = o.optJSONArray(key) ?: return null
                return (0 until minOf(a.length(), max)).mapNotNull { i -> a.optString(i).trim().takeIf { pattern.matches(it) } }
            }
            return Remote(
                disabled = o.optBoolean("disabled", false),
                sessionSampleRate = rate("session_sample_rate"),
                replaySampleRate = rate("replay_sample_rate"),
                maskAllText = o.optBoolean("mask_all_text", false),
                batchIntervalSeconds = if (o.has("batch_interval_seconds")) o.optInt("batch_interval_seconds", 0).takeIf { it in 5..300 } else null,
                firstPartyHosts = list("first_party_hosts", HOST, 20)?.takeIf { it.isNotEmpty() },
                endpoints = list("endpoints", ENDPOINT, 4).orEmpty().map { it.trimEnd('/') },
            )
        }
    }
}

/**
 * Keeps [Remote] fresh: applies the copy on disk at start (so a kill switch
 * holds before the network is up), then asks the intake every [periodMs]
 * with the last ETag. A failed read keeps what it has.
 */
internal class RemoteConfig(
    private val dir: File,
    private val endpoints: () -> List<String>,
    private val appKey: String,
    private val apply: (Remote) -> Unit,
    private val periodMs: Long = 15 * 60 * 1000L,
) {
    private val body = File(dir, "config.json")
    private val tag = File(dir, "config.etag")
    @Volatile private var thread: Thread? = null

    fun start() {
        dir.mkdirs()
        try {
            if (body.exists()) apply(Remote.parse(body.readText()))
        } catch (_: Throwable) {
            // A broken copy is the same as none.
        }
        if (thread != null) return
        thread = Thread({ loop() }, "artemis-config").apply {
            isDaemon = true
            priority = Thread.MIN_PRIORITY
            start()
        }
    }

    private fun loop() {
        while (true) {
            try {
                fetch()
                Thread.sleep(periodMs)
            } catch (_: InterruptedException) {
                return
            } catch (_: Throwable) {
                try {
                    Thread.sleep(periodMs)
                } catch (_: InterruptedException) {
                    return
                }
            }
        }
    }

    private fun fetch() {
        for (base in endpoints()) {
            var conn: HttpURLConnection? = null
            try {
                conn = (URL("$base/v1/config").openConnection() as HttpURLConnection).apply {
                    requestMethod = "GET"
                    connectTimeout = 15_000
                    readTimeout = 15_000
                    setRequestProperty("X-Artemis-App-Key", appKey)
                    setRequestProperty("User-Agent", "artemis-mobile/${BuildConfig.SDK_VERSION}")
                    if (tag.exists() && body.exists()) setRequestProperty("If-None-Match", tag.readText().trim())
                }
                when (conn.responseCode) {
                    304 -> return
                    200 -> {
                        val text = conn.inputStream.use { it.readBytes() }.toString(Charsets.UTF_8)
                        File(dir, "config.json.tmp").apply { writeText(text) }.renameTo(body)
                        conn.getHeaderField("ETag")?.let { tag.writeText(it) } ?: tag.delete()
                        apply(Remote.parse(text))
                        return
                    }
                    // The intake answered: another address would answer the same.
                    else -> return
                }
            } catch (_: Throwable) {
                // Unreachable: try the next address.
            } finally {
                conn?.disconnect()
            }
        }
    }
}
