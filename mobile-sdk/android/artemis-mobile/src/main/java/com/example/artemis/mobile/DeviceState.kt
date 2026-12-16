package com.example.artemis.mobile

import android.app.ActivityManager
import android.content.ComponentCallbacks2
import android.content.Context
import android.content.res.Configuration
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.os.BatteryManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.os.StatFs
import android.os.SystemClock
import android.telephony.TelephonyManager

/**
 * The device the app runs on, as its user sees it: the network (and how
 * long it was offline), battery, heat, storage and memory. Every event carries
 * `network.type`; `device.vitals` comes every 5 minutes while the app is in use.
 */
internal class DeviceState(
    private val context: Context,
    private val telemetry: Telemetry,
    /** Language or orientation changed: the surroundings are read again. */
    private val onConfig: () -> Unit = {},
) : ComponentCallbacks2 {
    private val main = Handler(Looper.getMainLooper())
    @Volatile private var type = "unknown"
    @Volatile private var offlineSince = -1L
    @Volatile var foreground = true

    fun networkType(): String = type

    fun start() {
        type = currentType()
        telemetry.globals["network.type"] = type
        carrier()?.let { telemetry.globals["network.carrier"] = it }
        try {
            val cm = context.getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                cm.registerDefaultNetworkCallback(object : ConnectivityManager.NetworkCallback() {
                    override fun onAvailable(network: Network) = changed()
                    override fun onLost(network: Network) = changed()
                    override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) = changed()
                })
            }
        } catch (_: Throwable) {
        }
        context.registerComponentCallbacks(this)
        main.postDelayed(object : Runnable {
            override fun run() {
                if (foreground) vitals()
                main.postDelayed(this, VITALS_MS)
            }
        }, 30_000)
    }

    private fun changed() {
        val now = currentType()
        if (now == type) return
        val before = type
        type = now
        telemetry.globals["network.type"] = now
        val online = now != "none"
        var offlineMs: Long? = null
        if (!online && offlineSince < 0) offlineSince = SystemClock.elapsedRealtime()
        if (online && offlineSince >= 0) {
            offlineMs = SystemClock.elapsedRealtime() - offlineSince
            offlineSince = -1
        }
        telemetry.event(
            "network.change",
            mapOf(
                "network.type" to now,
                "network.previous" to before,
                "network.online" to online,
                "offline_ms" to offlineMs,
            ),
        )
    }

    @Suppress("DEPRECATION")
    private fun currentType(): String = try {
        val cm = context.getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
            val caps = cm.activeNetwork?.let { cm.getNetworkCapabilities(it) }
            when {
                caps == null -> "none"
                caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) -> "wifi"
                caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) -> "cellular"
                caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) -> "ethernet"
                caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN) -> "vpn"
                else -> "other"
            }
        } else {
            val info = cm.activeNetworkInfo
            if (info == null || !info.isConnected) "none" else info.typeName.lowercase()
        }
    } catch (_: Throwable) {
        "unknown"
    }

    private fun carrier(): String? = try {
        val tm = context.getSystemService(Context.TELEPHONY_SERVICE) as TelephonyManager
        tm.networkOperatorName?.takeIf { it.isNotBlank() }?.let { Redact.cut(it, 32) }
    } catch (_: Throwable) {
        null
    }

    fun vitals() {
        try {
            val attrs = linkedMapOf<String, Any?>()
            val bm = context.getSystemService(Context.BATTERY_SERVICE) as BatteryManager
            attrs["battery.level"] = bm.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) attrs["battery.charging"] = bm.isCharging
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                val pm = context.getSystemService(Context.POWER_SERVICE) as PowerManager
                attrs["thermal.status"] = thermalName(pm.currentThermalStatus)
                attrs["power.save"] = pm.isPowerSaveMode
            }
            val fs = StatFs(context.filesDir.absolutePath)
            attrs["storage.free_mb"] = fs.availableBytes / (1024 * 1024)
            attrs["storage.total_mb"] = fs.totalBytes / (1024 * 1024)
            val am = context.getSystemService(Context.ACTIVITY_SERVICE) as ActivityManager
            val mi = ActivityManager.MemoryInfo()
            am.getMemoryInfo(mi)
            attrs["memory.available_mb"] = mi.availMem / (1024 * 1024)
            attrs["memory.total_mb"] = mi.totalMem / (1024 * 1024)
            attrs["memory.low"] = mi.lowMemory
            val rt = Runtime.getRuntime()
            attrs["memory.app_mb"] = (rt.totalMemory() - rt.freeMemory()) / (1024 * 1024)
            attrs["memory.app_max_mb"] = rt.maxMemory() / (1024 * 1024)
            telemetry.event("device.vitals", attrs)
        } catch (_: Throwable) {
        }
    }

    private fun thermalName(s: Int) = when (s) {
        0 -> "none"
        1 -> "light"
        2 -> "moderate"
        3 -> "severe"
        4 -> "critical"
        5 -> "emergency"
        6 -> "shutdown"
        else -> "unknown"
    }

    override fun onTrimMemory(level: Int) {
        @Suppress("DEPRECATION")
        val name = when (level) {
            ComponentCallbacks2.TRIM_MEMORY_RUNNING_MODERATE -> "running_moderate"
            ComponentCallbacks2.TRIM_MEMORY_RUNNING_LOW -> "running_low"
            ComponentCallbacks2.TRIM_MEMORY_RUNNING_CRITICAL -> "running_critical"
            else -> return
        }
        telemetry.event("app.memory_warning", mapOf("memory.trim_level" to name))
    }

    override fun onConfigurationChanged(newConfig: Configuration) = onConfig()

    @Deprecated("Deprecated in Java")
    override fun onLowMemory() {
        telemetry.event("app.memory_warning", mapOf("memory.trim_level" to "low_memory"))
    }

    companion object {
        const val VITALS_MS = 5 * 60 * 1000L
    }
}
