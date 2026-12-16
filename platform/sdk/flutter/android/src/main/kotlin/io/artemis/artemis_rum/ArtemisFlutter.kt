package io.artemis.artemis_rum

import io.artemis.rum.ArtemisRum
import io.artemis.rum.CaptureLease
import java.util.UUID
import org.json.JSONArray
import org.json.JSONObject

/** A host installs exactly one already configured native SDK; bridge reload never creates an uploader. */
object ArtemisFlutter {
    data class Policy(val labels: Set<String>, val metricKeys: Set<String>, val traceHosts: Set<String> = emptySet(), val nativeNetwork: Boolean = false, val traceOrigins: Set<String> = emptySet()) {
        init {
            require(labels.size <= 256 && labels.all { it.matches(Regex("[A-Za-z0-9_./:{} -]{1,128}")) })
            require(metricKeys.size <= 32 && metricKeys.all { it.matches(Regex("[A-Za-z0-9_.-]{1,64}")) && !Regex("password|passwd|secret|token|cookie|authorization|clipboard|request\\.body|response\\.body", RegexOption.IGNORE_CASE).containsMatchIn(it) })
            require(traceOrigins.size <= 64 && traceOrigins.all { origin ->
                val uri = java.net.URI(origin)
                uri.scheme == "https" && uri.host != null && uri.rawUserInfo == null && uri.rawQuery == null && uri.rawFragment == null && uri.rawPath.isNullOrEmpty() && uri.port in -1..65535 && uri.port != 0 && origin == "https://" + uri.host.lowercase() + (if (uri.port == -1 || uri.port == 443) "" else ":" + uri.port)
            })
            require(traceHosts.size <= 64 && traceHosts.all { it.matches(Regex("[a-z0-9.-]{1,253}")) })
        }
    }
    private data class Host(val client: ArtemisRum, val policy: Policy)
    @Volatile private var host: Host? = null
    @Synchronized fun install(client: ArtemisRum, policy: Policy) {
        require(host == null || host?.client === client) { "One authoritative native RUM client per app" }
        host = Host(client, policy.copy(labels = policy.labels.toSet(), metricKeys = policy.metricKeys.toSet(), traceHosts = policy.traceHosts.toSet(), traceOrigins = policy.traceOrigins.toSet()))
    }
    class Connection internal constructor() {
        private var token = ""
        private var lease: CaptureLease? = null
        private var invalid = false
        private data class Network(val lease: CaptureLease, val route: String, val trace: io.artemis.rum.TraceContext, val started: Long)
        private val networks = mutableMapOf<String, Network>()
        @Synchronized fun invalidate() { invalid = true; networks.clear(); token = ""; lease = null }
        @Synchronized fun state(): String {
            val owner = requireNotNull(host) { "Native RUM host not installed" }
            val current = lease
            if (invalid) throw IllegalStateException("Bridge invalidated")
            if (current == null || !owner.client.isLeaseActive(current)) {
                lease = owner.client.captureLease(); token = if (lease == null) "" else UUID.randomUUID().toString()
            }
            return JSONObject().put("enabled", lease != null).put("lease", token)
                .put("labels", JSONArray(owner.policy.labels.sorted())).put("metricKeys", JSONArray(owner.policy.metricKeys.sorted()))
                .put("traceOrigins", JSONArray(owner.policy.traceOrigins.sorted())).put("traceHosts", JSONArray(owner.policy.traceHosts.sorted())).put("nativeNetwork", owner.policy.nativeNetwork).toString()
        }
        @Synchronized fun consent(enabled: Boolean): java.util.concurrent.CompletableFuture<String> {
            check(!invalid)
            val owner = requireNotNull(host)
            networks.clear(); token = ""; lease = null
            return owner.client.setConsentAsync(enabled).thenApply { state() }
        }
        @Synchronized fun reset(): java.util.concurrent.CompletableFuture<String> {
            check(!invalid)
            networks.clear(); token = ""; lease = null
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
        @Synchronized fun networkPrepare(received: String, origin: String, route: String): String? {
            val owner = host ?: return null
            val active = lease ?: return null
            val now = System.nanoTime()
            networks.entries.removeAll { now - it.value.started > 120_000_000_000L || !owner.client.isLeaseActive(it.value.lease) }
            if (invalid || received != token || token.isEmpty() || !owner.client.isLeaseActive(active) || owner.policy.nativeNetwork || route !in owner.policy.labels || origin !in owner.policy.traceOrigins || networks.size >= 64) return null
            val uri = java.net.URI(origin)
            val trace = owner.client.traceContext(active, uri.scheme, uri.host) ?: return null
            val handle = UUID.randomUUID().toString()
            networks[handle] = Network(active, route, trace, now)
            return JSONObject().put("handle", handle).put("traceparent", trace.traceparent()).toString()
        }
        @Synchronized fun networkComplete(received: String, handle: String, status: Int?): Boolean {
            val owner = host ?: return false
            val entry = networks.remove(handle) ?: return false
            if (invalid || token.isEmpty() || token != received || !owner.client.isLeaseActive(entry.lease) || (status != null && status !in 100..599)) return false
            val elapsed = System.nanoTime() - entry.started
            if (elapsed < 0 || elapsed > 120_000_000_000L) return false
            return owner.client.network(entry.lease, entry.route, elapsed / 1_000_000, status, entry.trace)
        }
        fun flush() = requireNotNull(host).client.flush()
        fun stats(): String {
            val stats = requireNotNull(host).client.stats()
            return JSONObject().put("queued", stats.queuedEvents).put("bytes", stats.queuedBytes).put("dropped", stats.droppedEvents).put("sent", stats.sentEvents).put("retries", stats.retryAttempts).put("failures", stats.failedAttempts + stats.spoolFailures).toString()
        }
    }
    fun connect() = Connection()
}
