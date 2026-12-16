package com.example.artemis.mobile

import android.app.ActivityManager
import android.app.ApplicationExitInfo
import android.content.Context
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import org.json.JSONObject
import java.io.File

/**
 * Crashes, ANRs and how the process last ended.
 *
 * A crash cannot be sent while the app is crashing: it is written to disk in
 * the handler and reported on the next launch, with the session that crashed.
 * ANRs are seen live by a watchdog and, when the system killed the app for
 * one, again from ApplicationExitInfo (Android 11+), which also tells native
 * crashes and low-memory kills that no Java handler sees.
 */
internal class CrashReporter(
    private val context: Context,
    private val telemetry: Telemetry,
    private val session: Session,
    private val screen: () -> String,
    private val beforeCrash: () -> Unit,
) {
    private val dir = File(context.filesDir, "artemis/crash").apply { mkdirs() }
    private val prefs = context.getSharedPreferences("artemis_mobile", Context.MODE_PRIVATE)

    fun install() {
        reportPending()
        reportExitReasons()
        val previous = Thread.getDefaultUncaughtExceptionHandler()
        Thread.setDefaultUncaughtExceptionHandler { thread, error ->
            try {
                write(thread, error)
                beforeCrash()
            } catch (_: Throwable) {
            }
            previous?.uncaughtException(thread, error)
        }
        AnrWatchdog().start()
    }

    /** Remembered on every new session, for exits reported later without one. */
    fun rememberSession(id: String) {
        prefs.edit().putString("last_session", id).putString("last_context", contextJson(telemetry.globals).toString()).apply()
    }

    /**
     * The run's user, place, attributes and flags, kept for what is reported on
     * the next launch (an ANR or a native crash from the exit reasons), when the
     * globals are the new run's. Called when the app changes them.
     */
    fun rememberContext() {
        prefs.edit().putString("last_context", contextJson(telemetry.globals).toString()).apply()
    }

    private fun write(thread: Thread, error: Throwable) {
        val json = JSONObject()
            .put("session", session.id)
            .put("time", System.currentTimeMillis())
            .put("type", error.javaClass.name)
            .put("message", Redact.text(error.message))
            .put("stack", stackOf(error))
            .put("thread", thread.name)
            .put("screen", screen())
            .put("context", contextJson(telemetry.globals))
        File(dir, "pending.json").writeText(json.toString())
    }

    private fun reportPending() {
        val f = File(dir, "pending.json")
        if (!f.exists()) return
        try {
            val j = JSONObject(f.readText())
            telemetry.event(
                "app.crash",
                mapOf(
                    "exception.type" to j.optString("type"),
                    "exception.message" to j.optString("message"),
                    "exception.stacktrace" to j.optString("stack"),
                    "thread.name" to j.optString("thread"),
                    "screen.name" to j.optString("screen"),
                    "crash.kind" to "jvm",
                ),
                timeMs = j.optLong("time", System.currentTimeMillis()),
                sessionId = j.optString("session").ifEmpty { null },
                context = j.optJSONObject("context")?.let(::contextOf),
            )
        } catch (_: Throwable) {
        }
        f.delete()
    }

    private fun reportExitReasons() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return
        try {
            val am = context.getSystemService(Context.ACTIVITY_SERVICE) as ActivityManager
            val seen = prefs.getLong("exit_seen", 0L)
            val lastSession = prefs.getString("last_session", null)
            val lastContext = prefs.getString("last_context", null)?.let { runCatching { contextOf(JSONObject(it)) }.getOrNull() }
            var newest = seen
            for (info in am.getHistoricalProcessExitReasons(context.packageName, 0, 5)) {
                if (info.timestamp <= seen) continue
                newest = maxOf(newest, info.timestamp)
                // The first run with the SDK reports nothing from before it.
                if (seen == 0L) continue
                val base = mapOf(
                    "exit.reason" to reasonName(info.reason),
                    "exit.description" to Redact.text(info.description, 256),
                    "exit.importance" to info.importance,
                    "memory.pss_mb" to info.pss / 1024,
                )
                when (info.reason) {
                    ApplicationExitInfo.REASON_ANR -> telemetry.event(
                        "app.anr",
                        base + mapOf(
                            "exception.stacktrace" to mainThreadOf(info),
                            "anr.source" to "exit_info",
                        ),
                        timeMs = info.timestamp, sessionId = lastSession, context = lastContext,
                    )
                    ApplicationExitInfo.REASON_CRASH_NATIVE -> telemetry.event(
                        "app.crash",
                        base + mapOf(
                            "exception.type" to "NativeCrash",
                            "exception.message" to Redact.text(info.description),
                            "crash.kind" to "native",
                        ),
                        timeMs = info.timestamp, sessionId = lastSession, context = lastContext,
                    )
                    ApplicationExitInfo.REASON_LOW_MEMORY,
                    ApplicationExitInfo.REASON_EXCESSIVE_RESOURCE_USAGE,
                    ApplicationExitInfo.REASON_INITIALIZATION_FAILURE,
                    ApplicationExitInfo.REASON_DEPENDENCY_DIED,
                    -> telemetry.event("app.exit", base, timeMs = info.timestamp, sessionId = lastSession, context = lastContext)
                    else -> {}
                }
            }
            if (newest > seen || seen == 0L) {
                prefs.edit().putLong("exit_seen", maxOf(newest, 1L)).apply()
            }
        } catch (_: Throwable) {
        }
    }

    private fun mainThreadOf(info: ApplicationExitInfo): String {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return ""
        return try {
            val text = info.traceInputStream?.bufferedReader()?.use { it.readText() } ?: return ""
            // The "main" thread's block of the ANR trace.
            val start = text.indexOf("\"main\"")
            if (start < 0) return Redact.text(text, 16_384)
            val end = text.indexOf("\n\n", start).let { if (it < 0) text.length else it }
            Redact.text(text.substring(start, end), 16_384)
        } catch (_: Throwable) {
            ""
        }
    }

    private fun reasonName(reason: Int): String = when (reason) {
        ApplicationExitInfo.REASON_ANR -> "anr"
        ApplicationExitInfo.REASON_CRASH -> "crash"
        ApplicationExitInfo.REASON_CRASH_NATIVE -> "crash_native"
        ApplicationExitInfo.REASON_LOW_MEMORY -> "low_memory"
        ApplicationExitInfo.REASON_EXCESSIVE_RESOURCE_USAGE -> "excessive_resource_usage"
        ApplicationExitInfo.REASON_INITIALIZATION_FAILURE -> "initialization_failure"
        ApplicationExitInfo.REASON_DEPENDENCY_DIED -> "dependency_died"
        else -> "other"
    }

    /** The main thread not answering for 5 s; one report per freeze. */
    private inner class AnrWatchdog : Thread("artemis-anr") {
        init {
            isDaemon = true
        }

        override fun run() {
            val main = Handler(Looper.getMainLooper())
            while (true) {
                try {
                    val answered = java.util.concurrent.atomic.AtomicBoolean(false)
                    val posted = SystemClock.uptimeMillis()
                    main.post { answered.set(true) }
                    sleep(ANR_MS)
                    if (answered.get()) continue
                    val stack = Looper.getMainLooper().thread.stackTrace
                    telemetry.event(
                        "app.anr",
                        mapOf(
                            "exception.type" to "ApplicationNotResponding",
                            "exception.message" to "Main thread blocked for at least ${ANR_MS / 1000} s",
                            "exception.stacktrace" to Redact.text(
                                stack.joinToString("\n") { "\tat $it" }, 16_384,
                            ),
                            "screen.name" to screen(),
                            "anr.source" to "watchdog",
                        ),
                    )
                    while (!answered.get()) sleep(500)
                    telemetry.event(
                        "app.freeze",
                        mapOf(
                            "duration_ms" to (SystemClock.uptimeMillis() - posted),
                            "screen.name" to screen(),
                        ),
                    )
                } catch (_: InterruptedException) {
                    return
                } catch (_: Throwable) {
                }
            }
        }
    }

    companion object {
        const val ANR_MS = 5_000L

        fun contextJson(globals: Map<String, String>): JSONObject = JSONObject().apply { for ((k, v) in globals) if (v.isNotEmpty()) put(k, v) }

        fun contextOf(j: JSONObject): Map<String, String> = buildMap {
            for (k in j.keys()) j.optString(k).takeIf { it.isNotEmpty() }?.let { put(k, it) }
        }

        fun stackOf(error: Throwable): String {
            val sb = StringBuilder()
            var t: Throwable? = error
            var depth = 0
            while (t != null && depth < 8) {
                if (depth > 0) sb.append("Caused by: ")
                sb.append(t.javaClass.name)
                t.message?.let { sb.append(": ").append(it) }
                sb.append('\n')
                for (e in t.stackTrace.take(80)) sb.append("\tat ").append(e).append('\n')
                t = t.cause.takeIf { it !== t }
                depth++
            }
            return Redact.text(sb.toString(), 16_384)
        }
    }
}
