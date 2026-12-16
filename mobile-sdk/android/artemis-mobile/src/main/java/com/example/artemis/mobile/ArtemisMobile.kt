package com.example.artemis.mobile

import android.app.Application
import android.os.Build
import android.os.SystemClock
import android.view.View
import com.example.artemis.mobile.replay.Privacy
import com.example.artemis.mobile.replay.ReplayRecorder
import io.opentelemetry.api.OpenTelemetry
import java.io.File
import java.util.Collections
import java.util.WeakHashMap

/**
 * Artemis Mobile: RUM and session replay for Artemis Insight.
 *
 * ```
 * ArtemisMobile.init(this, ArtemisConfig(endpoint, appKey, "my-app", BuildConfig.VERSION_NAME))
 * okHttpBuilder.addInterceptor(ArtemisMobile.interceptor())
 * ```
 * Nothing in here may break the app: every hook catches its own failures.
 */
object ArtemisMobile {
    const val HIDDEN_TAG_PREFIX = "artemis-hidden"

    @Volatile internal var core: Core? = null
        private set
    private val hiddenViews: MutableSet<View> = Collections.newSetFromMap(WeakHashMap())

    @JvmStatic
    @Synchronized
    fun init(app: Application, config: ArtemisConfig) {
        if (core != null) return
        try {
            core = Core(app, config).also { it.start() }
        } catch (_: Throwable) {
            core = null
        }
    }

    /** The OkHttp interceptor; add it to every client the app uses. */
    @JvmStatic
    fun interceptor(): ArtemisInterceptor = ArtemisInterceptor()

    /** Stops (false) or resumes (true) all collection; stopping also deletes what is not yet sent. */
    @JvmStatic
    fun setTrackingConsent(granted: Boolean) {
        core?.setConsent(granted)
    }

    /**
     * Who is using the app: id, name and email as the app knows them, shown on
     * the Mobile page so an issue can be traced to the people it hit. An
     * administrator can have the hub keep only a hash of them (the app's
     * settings in Artemis Insight). [attributes] are the app's own values, as
     * [setAttribute].
     */
    @JvmStatic
    @JvmOverloads
    fun setUser(id: String?, name: String? = null, email: String? = null, attributes: Map<String, String?> = emptyMap()) {
        val c = core ?: return
        for ((key, value) in listOf("user.id" to id, "user.name" to name, "user.email" to email)) {
            if (value.isNullOrBlank()) c.telemetry.globals.remove(key) else c.telemetry.globals[key] = Redact.cut(value.trim(), 128)
        }
        for ((k, v) in attributes) setAttribute(k, v)
        c.crash?.rememberContext()
    }

    /** [setUser] with attributes only (the 0.1.0 call). */
    @JvmStatic
    fun setUser(id: String?, attributes: Map<String, String?>) = setUser(id, null, null, attributes)

    @JvmStatic
    fun clearUser() {
        val c = core ?: return
        c.telemetry.globals.keys.filter { it == "user.id" || it.startsWith("user.") || it in c.userKeys }
            .forEach { c.telemetry.globals.remove(it) }
        c.userKeys.clear()
        c.crash?.rememberContext()
    }

    /**
     * A value of the app's own on every following event (`region`, `plan`): it
     * becomes a breakdown and a filter on the Mobile page. Up to 20 keys; use
     * codes and categories, not personal data.
     */
    @JvmStatic
    fun setAttribute(key: String, value: String?) {
        val c = core ?: return
        val name = Names.attribute(key) ?: return
        if (value.isNullOrBlank()) {
            c.telemetry.globals.remove(name)
            c.userKeys -= name
        } else {
            c.telemetry.globals[name] = Redact.cut(value, 128)
            c.userKeys += name
        }
        c.crash?.rememberContext()
    }

    /**
     * A feature flag the app evaluated (`new_checkout` = `on`, `variant_b`):
     * every following event carries it as `flag.<name>`, a facet and a filter on
     * the Mobile page, so a crash or a slow screen can be tied to a rollout. Up
     * to 20 flags; null removes one.
     */
    @JvmStatic
    fun setFeatureFlag(name: String, value: String?) {
        val c = core ?: return
        val key = Names.flag(name) ?: return
        if (value.isNullOrBlank()) {
            c.telemetry.globals.remove(key)
        } else {
            if (!c.telemetry.globals.containsKey(key) && c.telemetry.globals.keys.count { it.startsWith("flag.") } >= 20) return
            c.telemetry.globals[key] = Redact.cut(value.trim(), 64)
        }
        c.crash?.rememberContext()
    }

    @JvmStatic
    fun clearFeatureFlags() {
        val c = core ?: return
        c.telemetry.globals.keys.filter { it.startsWith("flag.") }.forEach { c.telemetry.globals.remove(it) }
        c.crash?.rememberContext()
    }

    /** A screen the SDK cannot see on its own (a Compose route); the newest view wins. */
    @JvmStatic
    fun startView(name: String) {
        core?.screens?.startView(Redact.cut(name, 128), "route")
    }

    @JvmStatic
    fun stopView() {
        core?.screens?.stopView()
    }

    /** The current screen now shows its data: its TTFD. */
    @JvmStatic
    fun reportFullyDrawn() {
        core?.screens?.reportFullyDrawn()
    }

    /** A handled error worth seeing. */
    @JvmStatic
    fun addError(error: Throwable, attributes: Map<String, Any?> = emptyMap()) {
        val c = core ?: return
        c.screens.errorSeen()
        c.actions.errorSeen()
        c.telemetry.event(
            "app.error",
            attributes + mapOf(
                "exception.type" to error.javaClass.name,
                "exception.message" to Redact.text(error.message),
                "exception.stacktrace" to CrashReporter.stackOf(error),
                "screen.name" to c.screens.currentName(),
            ),
        )
    }

    /**
     * An error from another runtime (React Native's JavaScript, Flutter's Dart) with that
     * runtime's own stack: [type] is its class (`TypeError`), [stack] as the runtime prints it.
     */
    @JvmStatic
    @JvmOverloads
    fun addError(type: String, message: String?, stack: String, attributes: Map<String, Any?> = emptyMap()) {
        val c = core ?: return
        c.screens.errorSeen()
        c.actions.errorSeen()
        c.telemetry.event(
            "app.error",
            attributes + mapOf(
                "exception.type" to Redact.cut(type, 128),
                "exception.message" to Redact.text(message),
                "exception.stacktrace" to Redact.text(stack, 16_384),
                "screen.name" to c.screens.currentName(),
            ),
        )
    }

    /**
     * An event of the app's own (`checkout.submit`), sent as `custom.<name>`.
     * Give it `outcome` (`success`, `failure`, `cancelled`), `error.type` and
     * `duration_ms`: the Mobile page counts runs and failures, and shows what
     * the failures' other attributes have in common.
     */
    @JvmStatic
    @JvmOverloads
    fun event(name: String, attributes: Map<String, Any?> = emptyMap()) {
        val c = core ?: return
        val event = Names.event(name) ?: return
        if (attributes["outcome"] in Names.FAILED) {
            c.screens.errorSeen()
            c.actions.errorSeen()
        }
        c.telemetry.event(event, Names.eventAttributes(attributes) + mapOf("screen.name" to c.screens.currentName()))
    }

    /** Keeps a view out of the replay (a placeholder is recorded instead). */
    @JvmStatic
    fun hide(view: View) {
        synchronized(hiddenViews) { hiddenViews += view }
    }

    /** Hidden with [hide], or a React Native view whose `testID` starts with `artemis-hidden`. */
    internal fun isHidden(view: View): Boolean =
        synchronized(hiddenViews) { view in hiddenViews } ||
            com.example.artemis.mobile.replay.ReactNativeViews.testId(view)?.startsWith(HIDDEN_TAG_PREFIX) == true

    /** The OpenTelemetry instance, for spans and logs of the app's own. */
    @JvmStatic
    fun openTelemetry(): OpenTelemetry = core?.telemetry?.sdk ?: OpenTelemetry.noop()

    /** The current session id (for linking a support ticket to its replay). */
    @JvmStatic
    fun sessionId(): String = core?.session?.id ?: ""

    /**
     * Hands what is waiting to the exporter now (before an exit the SDK cannot see, such as
     * a fatal JavaScript error). Blocks up to a few seconds: not on the main thread.
     */
    @JvmStatic
    fun flush() {
        core?.telemetry?.flush()
    }
}

internal class Core(private val app: Application, val config: ArtemisConfig) {
    private val initUptime = SystemClock.uptimeMillis()
    val userKeys: MutableSet<String> = Collections.synchronizedSet(HashSet())
    private val endpoint = Names.endpoint(config.endpoint, manifestEndpoint())
    @Volatile private var remote = Remote()
    private val queue = DiskQueue(File(app.filesDir, "artemis/queue"), { endpoints() }, config.appKey)
    private val remoteConfig = RemoteConfig(File(app.filesDir, "artemis/config"), { endpoints() }, config.appKey, { applyRemote(it) })
    private var privacy: Privacy? = null
    @Volatile private var consent = config.trackingConsent
    var crash: CrashReporter? = null
    private var replay: ReplayRecorder? = null

    val session = Session(config.sessionSampleRate, config.replaySampleRate, onNew = { s -> newSession(s) })
    val telemetry = Telemetry(resource(), queue, session)
    val screens = ScreenTracker(telemetry, initUptime) { replay?.viewChanged() }
    val actions = ActionTracker(telemetry, screens) { e -> replay?.touch(e) }
    private val surroundings = Surroundings(app, telemetry, config.collectLocation)
    val device = DeviceState(app, telemetry) { surroundings.refresh() }
    @Volatile private var firstParty = config.firstPartyHosts.map { it.lowercase() }

    fun active(): Boolean = consent && !remote.disabled && session.sampled

    fun isFirstParty(host: String): Boolean {
        val h = host.lowercase()
        return firstParty.any { h == it || h.endsWith(".${it.removePrefix("*.")}") }
    }

    /** Remote addresses first, the built one last; the same list for sending and for the config. */
    private fun endpoints(): List<String> = (remote.endpoints + endpoint).filter { it.isNotEmpty() }.distinct()

    /** The intake address in the manifest (`<meta-data android:name="com.example.artemis.endpoint">`), set from a build property. */
    private fun manifestEndpoint(): String = try {
        val info = app.packageManager.getApplicationInfo(app.packageName, android.content.pm.PackageManager.GET_META_DATA)
        info.metaData?.getString("com.example.artemis.endpoint").orEmpty()
    } catch (_: Throwable) {
        ""
    }

    private fun applyRemote(r: Remote) {
        remote = r
        queue.enabled = consent && !r.disabled
        if (r.disabled) queue.clear()
        session.sampleRate = r.sessionSampleRate?.times(100f) ?: config.sessionSampleRate
        session.replayRate = r.replaySampleRate?.times(100f) ?: config.replaySampleRate
        queue.intervalMs = (r.batchIntervalSeconds ?: 0) * 1000L
        firstParty = (r.firstPartyHosts ?: config.firstPartyHosts.toList()).map { it.lowercase() }
        // Masking can only get stricter than the app was built with.
        privacy?.text = if (r.maskAllText) TextPrivacy.MASK_ALL else config.textPrivacy
    }

    fun start() {
        queue.enabled = consent
        remoteConfig.start()
        queue.start()
        session.touch()
        crash = CrashReporter(app, telemetry, session, { screens.currentName() }) {
            replay?.flush()
            telemetry.flush()
        }.also { it.install(); it.rememberSession(session.id) }
        app.registerActivityLifecycleCallbacks(screens)
        app.registerActivityLifecycleCallbacks(actions)
        if (config.replayEnabled) {
            val density = app.resources.displayMetrics.density
            val p = Privacy(if (remote.maskAllText) TextPrivacy.MASK_ALL else config.textPrivacy, config.imagePrivacy, density)
            privacy = p
            replay = ReplayRecorder(
                p,
                config.touchPrivacy,
                sessionId = { session.id },
                enabled = { consent && !remote.disabled && session.replaySampled },
                viewInfo = { (screens.current?.id ?: "") to screens.currentName() },
                sink = { queue.put("replay", it) },
            ).also { app.registerActivityLifecycleCallbacks(it) }
        }
        device.start()
    }

    private fun newSession(s: Session) {
        crash?.rememberSession(s.id)
        if (!s.sampled) return
        surroundings.refresh()
        telemetry.event(
            "session.start",
            mapOf("session.replay" to s.replaySampled),
            timeMs = s.startedAt,
            sessionId = s.id,
        )
    }

    fun setConsent(granted: Boolean) {
        consent = granted
        queue.enabled = granted && !remote.disabled
        if (!granted) queue.clear()
    }

    private fun resource(): Map<String, String> = mapOf(
        "service.name" to config.serviceName,
        "service.version" to config.version,
        "app.build" to config.build,
        "deployment.environment.name" to config.environment,
        "os.name" to "Android",
        "os.version" to Build.VERSION.RELEASE.orEmpty(),
        "os.api_level" to Build.VERSION.SDK_INT.toString(),
        "device.model.identifier" to Build.MODEL.orEmpty(),
        "device.manufacturer" to Build.MANUFACTURER.orEmpty(),
        "telemetry.sdk.name" to "artemis-mobile",
        "telemetry.sdk.language" to "kotlin",
        "telemetry.sdk.version" to BuildConfig.SDK_VERSION,
    ) + DeviceInfo.resource(app)
}
