package io.artemis.rum.reactnative

import io.artemis.rum.ArtemisRum
import io.artemis.rum.CaptureLease
import java.util.UUID
import org.json.JSONArray
import org.json.JSONObject

/** A host installs exactly one already configured native SDK; bridge reload never creates an uploader. */
object ArtemisReactNative {
    data class Policy(val labels: Set<String>, val metricKeys: Set<String>, val traceHosts: Set<String> = emptySet(), val nativeNetwork: Boolean = false) {
        init {
            require(labels.size <= 256 && labels.all { it.matches(Regex("[A-Za-z0-9_./:{} -]{1,128}")) })
            require(metricKeys.size <= 32 && metricKeys.all { it.matches(Regex("[A-Za-z0-9_.-]{1,64}")) && !Regex("password|passwd|secret|token|cookie|authorization|clipboard|request\\.body|response\\.body", RegexOption.IGNORE_CASE).containsMatchIn(it) })
            require(traceHosts.size <= 64 && traceHosts.all { it.matches(Regex("[a-z0-9.-]{1,253}")) })
        }
    }
    private data class Host(val client: ArtemisRum, val policy: Policy, val networkTokens: java.util.concurrent.ConcurrentHashMap<String, CaptureLease> = java.util.concurrent.ConcurrentHashMap())
    @Volatile private var host: Host? = null
    @Synchronized fun install(client: ArtemisRum, policy: Policy) {
        require(host == null || host?.client === client) { "One authoritative native RUM client per app" }
        host = Host(client, policy.copy(labels = policy.labels.toSet(), metricKeys = policy.metricKeys.toSet(), traceHosts = policy.traceHosts.toSet()))
    }
    class Connection internal constructor() {
        private var token = ""
        private var lease: CaptureLease? = null
        private var invalid = false
        @Synchronized fun invalidate() { invalid = true; host?.networkTokens?.remove(token); token = ""; lease = null }
        @Synchronized fun state(): String {
            val owner = requireNotNull(host) { "Native RUM host not installed" }
            val current = lease
            if (invalid) throw IllegalStateException("Bridge invalidated")
            if (current == null || !owner.client.isLeaseActive(current)) {
                owner.networkTokens.remove(token)
                lease = owner.client.captureLease(); token = if (lease == null) "" else UUID.randomUUID().toString()
            }
            if (owner.policy.nativeNetwork && lease != null) {
                check(owner.networkTokens.size < 128 || owner.networkTokens.containsKey(token)) { "Native network runtime bound" }
                owner.networkTokens[token] = requireNotNull(lease)
            }
            return JSONObject().put("enabled", lease != null).put("lease", token)
                .put("labels", JSONArray(owner.policy.labels.sorted())).put("metricKeys", JSONArray(owner.policy.metricKeys.sorted()))
                .put("traceHosts", JSONArray(owner.policy.traceHosts.sorted())).put("nativeNetwork", owner.policy.nativeNetwork).toString()
        }
        @Synchronized fun consent(enabled: Boolean): java.util.concurrent.CompletableFuture<String> {
            check(!invalid)
            val owner = requireNotNull(host)
            owner.networkTokens.remove(token); token = ""; lease = null
            return owner.client.setConsentAsync(enabled).thenApply { state() }
        }
        @Synchronized fun reset(): java.util.concurrent.CompletableFuture<String> {
            check(!invalid)
            host?.networkTokens?.remove(token); token = ""; lease = null
            return requireNotNull(host).client.resetSessionAsync().thenApply { state() }
        }
        @Synchronized fun capture(received: String, kind: String, label: String, keys: List<String>, values: List<Double>): Boolean {
            val owner = host ?: return false
            val active = lease ?: return false
            if (invalid || token.isEmpty() || received != token || !owner.client.isLeaseActive(active) || label !in owner.policy.labels || keys.size != values.size || keys.size > 32 || keys.distinct().size != keys.size) return false
            if (keys.any { it !in owner.policy.metricKeys } || values.any { !it.isFinite() }) return false
            val attributes = keys.zip(values).toMap()
            return when (kind) {
                "view" -> keys.isEmpty() && owner.client.screen(active, label)
                "action" -> keys.isEmpty() && owner.client.action(active, label)
                "error" -> keys.isEmpty() && owner.client.error(active, label)
                "lifecycle" -> keys.isEmpty() && owner.client.lifecycle(active, label)
                "vital" -> keys.size == 1 && owner.client.metric(active, label, keys[0], values[0])
                "custom" -> owner.client.custom(active, label, attributes)
                "network" -> !owner.policy.nativeNetwork && attributes.keys.all { it in setOf("network.duration_ms", "network.status") } && attributes["network.duration_ms"]?.let { duration ->
                    val code = attributes["network.status"]
                    duration >= 0 && (code == null || code % 1 == 0.0 && code in 100.0..599.0) && owner.client.network(active, label, duration.toLong(), code?.toInt())
                } == true
                else -> false
            }
        }
        fun flush() = requireNotNull(host).client.flush()
        fun stats(): String {
            val stats = requireNotNull(host).client.stats()
            return JSONObject().put("queued", stats.queuedEvents).put("bytes", stats.queuedBytes).put("dropped", stats.droppedEvents).put("sent", stats.sentEvents).put("retries", stats.retryAttempts).put("failures", stats.failedAttempts + stats.spoolFailures).toString()
        }
    }
    fun connect() = Connection()
    /** Call on the UI thread with a visible host view. A sample ends on focus loss or account change. */
    fun sampleNativeFrames(view: android.view.View, label: String, samples: Int = 120): NativeFrameSampler? {
        check(android.os.Looper.myLooper() == android.os.Looper.getMainLooper()) { "Call on the UI thread" }
        require(samples in 2..600)
        val owner = host ?: return null
        if (label !in owner.policy.labels || "ui.frame_interval_max_ms" !in owner.policy.metricKeys ||
            !view.isAttachedToWindow || !view.hasWindowFocus()) return null
        val lease = owner.client.captureLease() ?: return null
        return NativeFrameSampler(view, owner.client, lease, label, samples).also { it.start() }
    }
    internal fun networkLease(token: String): CaptureLease? {
        val owner = host ?: return null
        return owner.networkTokens[token]?.takeIf(owner.client::isLeaseActive)
    }
}
