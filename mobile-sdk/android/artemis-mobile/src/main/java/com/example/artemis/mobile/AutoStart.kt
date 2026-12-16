package com.example.artemis.mobile

import android.app.Application
import android.content.ContentProvider
import android.content.ContentValues
import android.content.pm.PackageManager
import android.database.Cursor
import android.net.Uri
import okhttp3.OkHttpClient

/**
 * Starting without code, as Sentry and Datadog do. The library's manifest
 * declares this provider, which Android creates before `Application.onCreate`;
 * it starts the SDK from the app's configuration:
 *
 * | String resource or `<meta-data>` | Value |
 * |---|---|
 * | `artemis_app_key` / `com.example.artemis.app_key` | the app's key (required; without it nothing starts) |
 * | `artemis_endpoint` / `com.example.artemis.endpoint` | the intake address (default: the public intake) |
 * | `artemis_environment` | `prod`, `staging`, … |
 * | `artemis_build` | the CI build id (R8 mapping) |
 * | `artemis_service` | a name of the app's own (the key decides the app on the Mobile page) |
 * | `artemis_first_party_hosts` | hosts whose requests carry `traceparent`, comma-separated |
 * | `artemis_text_privacy` | `mask_all` (default), `mask_all_inputs`, `mask_sensitive_inputs` |
 * | `artemis_tracking_consent` | `false` for apps that ask first |
 * | `artemis_auto_start` | `false` to start in code with [ArtemisMobile.init] instead |
 *
 * The Gradle plugin `com.example.artemis` writes these from `build.gradle.kts`.
 * Removing the dependency (and the plugin) removes the SDK: no source line names it.
 */
class ArtemisInitProvider : ContentProvider() {
    override fun onCreate(): Boolean {
        try {
            val app = context?.applicationContext as? Application ?: return true
            AutoConfig.from(app)?.let { ArtemisMobile.init(app, it) }
        } catch (_: Throwable) {
            // Never stop an app from starting.
        }
        return true
    }

    override fun query(uri: Uri, projection: Array<out String>?, selection: String?, selectionArgs: Array<out String>?, sortOrder: String?): Cursor? = null
    override fun getType(uri: Uri): String? = null
    override fun insert(uri: Uri, values: ContentValues?): Uri? = null
    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int = 0
    override fun update(uri: Uri, values: ContentValues?, selection: String?, selectionArgs: Array<out String>?): Int = 0
}

internal object AutoConfig {
    /** The public intake; addresses set in Artemis Insight are tried before it. */
    const val DEFAULT_ENDPOINT = "https://intake.example.com/artemis/mobile"

    // Whole names, so resource shrinking sees they are used.
    private val resources = mapOf(
        "app_key" to "artemis_app_key", "endpoint" to "artemis_endpoint", "environment" to "artemis_environment",
        "build" to "artemis_build", "service" to "artemis_service", "first_party_hosts" to "artemis_first_party_hosts",
        "text_privacy" to "artemis_text_privacy", "tracking_consent" to "artemis_tracking_consent", "auto_start" to "artemis_auto_start",
    )

    fun from(app: Application): ArtemisConfig? {
        val meta = try {
            app.packageManager.getApplicationInfo(app.packageName, PackageManager.GET_META_DATA).metaData
        } catch (_: Throwable) {
            null
        }
        val version = try {
            app.packageManager.getPackageInfo(app.packageName, 0).versionName.orEmpty()
        } catch (_: Throwable) {
            ""
        }
        return of(app.packageName, version) { key ->
            val res = resources[key]?.let { app.resources.getIdentifier(it, "string", app.packageName) } ?: 0
            if (res != 0) app.getString(res) else meta?.get("com.example.artemis.$key")?.toString()
        }
    }

    /** The configuration from a lookup by key; null when nothing should start. */
    fun of(packageName: String, version: String, lookup: (String) -> String?): ArtemisConfig? {
        fun text(key: String) = lookup(key)?.trim()?.takeIf { it.isNotEmpty() && !it.startsWith("\${") }
        fun flag(key: String) = when (text(key)?.lowercase()) {
            "true", "yes", "1" -> true
            "false", "no", "0" -> false
            else -> null
        }
        if (flag("auto_start") == false) return null
        val key = text("app_key") ?: return null
        return ArtemisConfig(
            endpoint = text("endpoint") ?: DEFAULT_ENDPOINT,
            appKey = key,
            serviceName = text("service") ?: packageName,
            version = version,
            environment = text("environment").orEmpty(),
            build = text("build").orEmpty(),
            textPrivacy = when (text("text_privacy")?.lowercase()) {
                "mask_all_inputs" -> TextPrivacy.MASK_ALL_INPUTS
                "mask_sensitive_inputs" -> TextPrivacy.MASK_SENSITIVE_INPUTS
                else -> TextPrivacy.MASK_ALL
            },
            firstPartyHosts = text("first_party_hosts")?.split(',')?.map { it.trim() }?.filter { it.isNotEmpty() }?.toSet().orEmpty(),
            trackingConsent = flag("tracking_consent") ?: true,
        )
    }
}

/**
 * Called from `OkHttpClient`'s constructor, which the Gradle plugin rewrites, so
 * every client (the app's, Retrofit's, Apollo's) reports its requests without
 * the app adding the interceptor. A client that already has it keeps one.
 */
object ArtemisOkHttp {
    @JvmStatic
    fun instrument(builder: OkHttpClient.Builder) {
        try {
            if (builder.interceptors().none { it is ArtemisInterceptor }) builder.addInterceptor(ArtemisInterceptor())
        } catch (_: Throwable) {
        }
    }
}
