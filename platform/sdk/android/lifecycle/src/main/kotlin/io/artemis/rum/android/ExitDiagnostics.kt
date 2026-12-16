package io.artemis.rum.android

import android.app.ActivityManager
import android.app.Application
import android.app.ApplicationExitInfo
import android.os.Build
import io.artemis.rum.ArtemisRum
import io.artemis.rum.DiagnosticSource

/** Explicit, bounded historical OS diagnostics. No description, trace stream, process name, or PID is read.
 * Reports relate to a previous process, not proof that the current RUM session crashed. Persist the
 * returned timestamp in application-owned non-PII preferences to avoid reporting a record twice.
 */
object ExitDiagnostics {
    data class Result(val supported: Boolean, val newestTimestampMs: Long, val reported: Int)
    @JvmStatic fun collect(app: Application, rum: ArtemisRum, sinceTimestampMs: Long, labels: Map<DiagnosticSource, String>): Result {
        val lease = rum.captureLease() ?: return Result(Build.VERSION.SDK_INT >= 30, sinceTimestampMs, 0)
        if (Build.VERSION.SDK_INT < 30) return Result(false, sinceTimestampMs, 0)
        val records = try { app.getSystemService(ActivityManager::class.java).getHistoricalProcessExitReasons(app.packageName, 0, 16) } catch (_: RuntimeException) { return Result(true, sinceTimestampMs, 0) }
        var newest = sinceTimestampMs
        var reported = 0
        for (exit in records) {
            if (exit.timestamp <= sinceTimestampMs) continue
            newest = maxOf(newest, exit.timestamp)
            val source = when (exit.reason) {
                ApplicationExitInfo.REASON_ANR -> DiagnosticSource.OS_CONFIRMED_ANR
                ApplicationExitInfo.REASON_CRASH -> DiagnosticSource.OS_JVM_CRASH
                ApplicationExitInfo.REASON_CRASH_NATIVE -> DiagnosticSource.OS_NATIVE_CRASH
                else -> continue
            }
            val label = labels[source] ?: continue
            if (rum.diagnostic(lease, label, source)) reported++
        }
        return Result(true, newest, reported)
    }
}
