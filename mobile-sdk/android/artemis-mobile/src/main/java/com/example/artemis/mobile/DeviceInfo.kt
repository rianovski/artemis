package com.example.artemis.mobile

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.location.Geocoder
import android.location.Location
import android.location.LocationManager
import android.os.Build
import android.os.SystemClock
import android.telephony.TelephonyManager
import android.util.DisplayMetrics
import android.view.WindowManager
import java.util.Locale
import java.util.TimeZone
import java.util.concurrent.atomic.AtomicBoolean

/**
 * What a device is, sent once per process on the resource: screen size and
 * density, phone or tablet, CPU architecture and where the app was installed
 * from. Nothing here can change while the app runs.
 */
internal object DeviceInfo {
    fun resource(context: Context): Map<String, String> {
        val out = linkedMapOf<String, String>()
        try {
            val (w, h) = screenPixels(context)
            if (w > 0 && h > 0) {
                // Portrait order, so one phone is one resolution whichever way it was held.
                out["screen.resolution"] = "${minOf(w, h)}x${maxOf(w, h)}"
            }
            val dm = context.resources.displayMetrics
            out["screen.density_dpi"] = dm.densityDpi.toString()
            out["screen.density_bucket"] = bucketOf(dm.densityDpi)
            val sw = context.resources.configuration.smallestScreenWidthDp
            out["device.type"] = if (sw >= 600) "tablet" else "phone"
        } catch (_: Throwable) {
        }
        Build.SUPPORTED_ABIS?.firstOrNull()?.let { out["device.cpu_abi"] = it }
        installer(context)?.let { out["app.install_source"] = it }
        return out
    }

    @Suppress("DEPRECATION")
    private fun screenPixels(context: Context): Pair<Int, Int> {
        val wm = context.getSystemService(Context.WINDOW_SERVICE) as WindowManager
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val b = wm.maximumWindowMetrics.bounds
            return b.width() to b.height()
        }
        val dm = DisplayMetrics()
        wm.defaultDisplay.getRealMetrics(dm)
        return dm.widthPixels to dm.heightPixels
    }

    private fun bucketOf(dpi: Int) = when {
        dpi <= 120 -> "ldpi"
        dpi <= 160 -> "mdpi"
        dpi <= 240 -> "hdpi"
        dpi <= 320 -> "xhdpi"
        dpi <= 480 -> "xxhdpi"
        else -> "xxxhdpi"
    }

    /** The store or tool that installed the app; a sideloaded APK has none. */
    @Suppress("DEPRECATION")
    private fun installer(context: Context): String? = try {
        val pm = context.packageManager
        val name = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            pm.getInstallSourceInfo(context.packageName).installingPackageName
        } else {
            pm.getInstallerPackageName(context.packageName)
        }
        name?.takeIf { it.isNotBlank() }?.let { Redact.cut(it, 64) } ?: "sideload"
    } catch (_: Throwable) {
        null
    }
}

/**
 * Where and how the device is used, on every event as globals: language,
 * time zone, orientation, country and, when the app already holds a location
 * permission, the city. The SDK never asks for a permission and never sends a
 * coordinate: a last known fix is turned into a city on the device and dropped.
 */
internal class Surroundings(
    private val context: Context,
    private val telemetry: Telemetry,
    private val collectLocation: Boolean,
) {
    private val locating = AtomicBoolean(false)
    @Volatile private var lastLocated = 0L

    fun refresh() {
        try {
            val g = telemetry.globals
            val locale = Locale.getDefault()
            g["device.locale"] = locale.toLanguageTag()
            val tz = TimeZone.getDefault()
            g["device.timezone"] = tz.id
            g["device.timezone_offset_min"] = (tz.getOffset(System.currentTimeMillis()) / 60_000).toString()
            g["screen.orientation"] =
                if (context.resources.configuration.orientation == Configuration.ORIENTATION_LANDSCAPE) "landscape" else "portrait"
            country(locale)?.let { (code, source) ->
                g["geo.country.iso_code"] = code
                g["geo.country.source"] = source
            }
        } catch (_: Throwable) {
        }
        if (collectLocation) locateCity()
    }

    /** The network's country first (where the phone is), then the SIM's, then the language's. */
    private fun country(locale: Locale): Pair<String, String>? {
        try {
            val tm = context.getSystemService(Context.TELEPHONY_SERVICE) as TelephonyManager
            tm.networkCountryIso?.takeIf { it.length == 2 }?.let { return it.uppercase(Locale.ROOT) to "network" }
            tm.simCountryIso?.takeIf { it.length == 2 }?.let { return it.uppercase(Locale.ROOT) to "sim" }
        } catch (_: Throwable) {
        }
        return locale.country.takeIf { it.length == 2 }?.let { it.uppercase(Locale.ROOT) to "locale" }
    }

    private fun granted(): Boolean =
        listOf(Manifest.permission.ACCESS_COARSE_LOCATION, Manifest.permission.ACCESS_FINE_LOCATION).any {
            context.checkSelfPermission(it) == PackageManager.PERMISSION_GRANTED
        }

    private fun locateCity() {
        val now = SystemClock.elapsedRealtime()
        if (lastLocated != 0L && now - lastLocated < LOCATE_EVERY_MS) return
        if (!granted() || !Geocoder.isPresent()) return
        if (!locating.compareAndSet(false, true)) return
        Thread({
            try {
                val fix = lastKnown() ?: return@Thread
                if (System.currentTimeMillis() - fix.time > MAX_FIX_AGE_MS) return@Thread
                @Suppress("DEPRECATION")
                val place = Geocoder(context, Locale.ENGLISH).getFromLocation(fix.latitude, fix.longitude, 1)?.firstOrNull()
                    ?: return@Thread
                val g = telemetry.globals
                place.locality?.takeIf { it.isNotBlank() }?.let { g["geo.locality.name"] = Redact.cut(it, 64) }
                    ?: place.subAdminArea?.takeIf { it.isNotBlank() }?.let { g["geo.locality.name"] = Redact.cut(it, 64) }
                place.adminArea?.takeIf { it.isNotBlank() }?.let { g["geo.region.name"] = Redact.cut(it, 64) }
                place.countryCode?.takeIf { it.length == 2 }?.let {
                    g["geo.country.iso_code"] = it.uppercase(Locale.ROOT)
                    g["geo.country.source"] = "location"
                }
                lastLocated = SystemClock.elapsedRealtime()
            } catch (_: Throwable) {
            } finally {
                locating.set(false)
            }
        }, "artemis-locate").apply { isDaemon = true; priority = Thread.MIN_PRIORITY }.start()
    }

    /** The newest fix any provider already holds; nothing is switched on to get one. */
    @Suppress("MissingPermission")
    private fun lastKnown(): Location? = try {
        val lm = context.getSystemService(Context.LOCATION_SERVICE) as LocationManager
        lm.getProviders(true).mapNotNull { p ->
            try {
                lm.getLastKnownLocation(p)
            } catch (_: SecurityException) {
                null
            }
        }.maxByOrNull { it.time }
    } catch (_: Throwable) {
        null
    }

    private companion object {
        const val LOCATE_EVERY_MS = 30 * 60 * 1000L
        const val MAX_FIX_AGE_MS = 24 * 60 * 60 * 1000L
    }
}
