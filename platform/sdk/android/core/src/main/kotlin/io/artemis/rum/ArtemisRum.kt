package io.artemis.rum

import kotlinx.serialization.json.*
import java.io.Closeable
import java.util.ArrayDeque
import java.util.concurrent.CompletableFuture
import java.util.concurrent.ScheduledThreadPoolExecutor
import java.util.concurrent.ScheduledFuture
import java.util.concurrent.TimeUnit

/** Consent is off until setConsent(true). All retained events have already passed the local allowlists. */
class ArtemisRum @JvmOverloads constructor(
    config: RumConfig,
    private val transport: RumTransport = CollectorHttpTransport(),
    private val clock: RumClock = SystemRumClock,
    private val spool: RumSpool? = null,
) : Closeable {
    // Copy collections so callers cannot loosen policy or mutate frozen metadata after construction.
    private val config = config.copy(labels = config.labels.toSet(), metricKeys = config.metricKeys.toSet(), traceHosts = config.traceHosts.toSet())
    private val lock = Any()
    private val worker = ScheduledThreadPoolExecutor(1) { task -> Thread(task, "artemis-rum").apply { isDaemon = true } }.apply {
        removeOnCancelPolicy = true
        setContinueExistingPeriodicTasksAfterShutdownPolicy(false)
    }
    private var expiryTask: ScheduledFuture<*>? = null
    private var spoolFailures = 0L
    private var scheduled: ScheduledFuture<*>? = null
    private val resources = mutableSetOf<Closeable>()
    @Volatile private var generation = 0L
    private var persistenceScheduled = false
    private var closeFuture: CompletableFuture<Unit>? = null
    private var purgeFuture: CompletableFuture<Unit>? = null
    private var enabled = false
    private var closed = false
    private var identity: Identity? = null
    private var activeCall: RumCall? = null
    private var pending: Pending? = null
    private var restoreFuture: CompletableFuture<Boolean>? = null
    private var flushFuture: CompletableFuture<Boolean>? = null
    private var retry = 0
    private var retryPaused = false
    private var sent = 0L
    private var retried = 0L
    private var failed = 0L
    private var bytes = 0
    private var dropped = 0L
    private val queue = ArrayDeque<Queued>()
    private data class Queued(val event: JsonObject, val bytes: Int, val at: Long, val wall: Long)
    private data class Identity(val session: String, val capability: String, val stream: String, val start: Long, var expiry: Long? = null, var sequence: Long = 0)
    private data class Pending(val request: WireRequest, val id: String, val first: Long, val count: Int)

    /** Changes memory/producer consent immediately. Disk/key purge finishes asynchronously. */
    fun setConsent(rum: Boolean) { setConsentAsync(rum) }
    fun setConsentAsync(rum: Boolean): CompletableFuture<Unit> = synchronized(lock) {
        if (closed) return@synchronized CompletableFuture.completedFuture(Unit)
        if (!rum) { enabled = false; return@synchronized clearLocked() }
        if (!enabled) { generation++; enabled = true; scheduleLocked(config.flushIntervalMs) }
        CompletableFuture.completedFuture(Unit)
    }
    /** Use on account change/logout; await the async result before releasing ownership of the spool. */
    fun resetSession() { resetSessionAsync() }
    fun resetSessionAsync(): CompletableFuture<Unit> = synchronized(lock) {
        if (closed) return@synchronized CompletableFuture.completedFuture(Unit)
        val purge = clearLocked(); if (enabled) scheduleLocked(config.flushIntervalMs); purge
    }
    fun isLeaseActive(lease: CaptureLease): Boolean = synchronized(lock) { validLease(lease) }
    fun captureLease(): CaptureLease? = synchronized(lock) { if (enabled && !closed) CaptureLease(generation) else null }
    /** Attach an optional producer after consent. Revocation/reset closes it; re-enable requires reattachment. */
    fun attachResource(resource: Closeable): Boolean = synchronized(lock) {
        if (!enabled || closed || resources.size >= 32) { resource.close(); false }
        else { resources += resource; true }
    }
    fun detachResource(resource: Closeable) = synchronized(lock) { resources.remove(resource); Unit }
    fun stats(): RumStats = synchronized(lock) { RumStats(queue.size, bytes, dropped, enabled, sent, retried, failed, retryPaused, spoolFailures) }
    fun screen(label: String): Boolean = record("view", label)
    fun screen(lease: CaptureLease, label: String): Boolean = record("view", label, lease = lease)
    fun action(label: String): Boolean = record("action", label)
    fun action(lease: CaptureLease, label: String): Boolean = record("action", label, lease = lease)
    /** Send a predefined error code. Throwable messages and stack/local paths are deliberately never read. */
    fun error(label: String): Boolean = record("error", label, provenance = DiagnosticSource.APPLICATION_REPORTED)
    fun error(lease: CaptureLease, label: String): Boolean = record("error", label, lease = lease, provenance = DiagnosticSource.APPLICATION_REPORTED)
    fun diagnostic(lease: CaptureLease, label: String, source: DiagnosticSource): Boolean = record("error", label, lease = lease, provenance = source)
    fun lifecycle(label: String): Boolean = record("lifecycle", label)
    fun lifecycle(lease: CaptureLease, label: String): Boolean = record("lifecycle", label, lease = lease)
    fun metric(label: String, key: String, value: Double): Boolean = record("vital", label, mapOf(key to value))
    fun metric(lease: CaptureLease, label: String, key: String, value: Double): Boolean = record("vital", label, mapOf(key to value), lease)
    @JvmOverloads fun custom(label: String, metrics: Map<String, Double> = emptyMap()): Boolean = record("custom", label, metrics)

    fun custom(lease: CaptureLease, label: String, metrics: Map<String, Double>): Boolean = record("custom", label, metrics, lease)

    /** Only allowlisted static route names and numeric metadata enter the queue. */
    @JvmOverloads fun network(lease: CaptureLease, route: String, durationMs: Long, status: Int?, trace: TraceContext? = null): Boolean {
        if (durationMs < 0 || status != null && status !in 100..599) return false
        return record("network", route, mapOf("network.duration_ms" to durationMs.toDouble()) + (status?.let { mapOf("network.status" to it.toDouble()) } ?: emptyMap()), lease, trace, true)
    }
    fun traceContext(lease: CaptureLease, scheme: String, host: String): TraceContext? = synchronized(lock) {
        if (!validLease(lease) || scheme != "https" || host !in config.traceHosts) null else TraceContext(Ids.id(), Ids.id().take(16))
    }

    private fun validLease(lease: CaptureLease?) = enabled && !closed && (lease == null || lease.generation == generation)
    private fun record(kind: String, label: String, metrics: Map<String, Double> = emptyMap(), lease: CaptureLease? = null, trace: TraceContext? = null, network: Boolean = false, provenance: DiagnosticSource? = null): Boolean = synchronized(lock) {
        if (!validLease(lease) || label !in config.labels || metrics.size > 32) return false
        if (metrics.any { (key, value) -> !value.isFinite() || (!network && key !in config.metricKeys) }) return false
        expireLocked()
        if (!validLease(lease)) return false
        val session = identity ?: Identity(Ids.id(), Ids.capability(), Ids.id(), clock.monotonicMs()).also { identity = it }
        val event = buildJsonObject {
            put("id", Ids.id()); put("kind", kind); put("name", label)
            put("wall_time_ms", clock.wallTimeMs().coerceIn(0, 253402300799000))
            put("monotonic_ms", (clock.monotonicMs() - session.start).coerceIn(0, 604800000))
            put("attributes", buildJsonObject {
                metrics.forEach { (key, value) -> put(key, value) }
                provenance?.let { put("error.provenance", it.wireName); put("error.previous_process", it.previousProcess) }
            })
            trace?.let { put("trace_id", it.traceId); put("span_id", it.spanId) }
        }
        val size = event.toString().toByteArray().size
        if (size + 512 > config.maxBatchBytes || queue.size >= config.maxQueueEvents || bytes + size > config.maxQueueBytes) { dropped++; return false }
        queue.addLast(Queued(event, size, clock.monotonicMs(), clock.wallTimeMs())); bytes += size
        persistLocked()
        scheduleExpiryLocked()
        scheduleLocked(config.flushIntervalMs)
        true
    }

    /** Completes after one bootstrap/batch attempt; retries run in the dedicated bounded worker. */
    fun flush(): CompletableFuture<Boolean> = synchronized(lock) {
        if (closed) return@synchronized CompletableFuture.completedFuture(false)
        flushFuture?.let { return@synchronized it }
        retry = 0; retryPaused = false
        scheduled?.cancel(false); scheduled = null
        val future = CompletableFuture<Boolean>()
        flushFuture = future
        worker.execute {
            val result = try { attempt() } catch (_: Exception) { false }
            synchronized(lock) { if (flushFuture === future) flushFuture = null }
            future.complete(result)
        }
        future
    }
    private fun scheduleLocked(delay: Long) {
        if (!enabled || closed || retryPaused || scheduled?.isDone == false) return
        scheduled = worker.schedule({ synchronized(lock) { scheduled = null }; try { attempt() } catch (_: Exception) { synchronized(lock) { scheduleLocked(config.flushIntervalMs) } } }, delay, TimeUnit.MILLISECONDS)
    }
    private fun scheduleExpiryLocked() {
        expiryTask?.cancel(false); expiryTask = null
        val first = queue.peekFirst() ?: return
        val session = identity ?: return
        val queueDelay = config.queueTtlMs - (clock.monotonicMs() - first.at)
        val sessionDelay = session.expiry?.let { it - clock.wallTimeMs() } ?: Long.MAX_VALUE
        val delay = minOf(queueDelay, sessionDelay, 604800001 - (clock.monotonicMs() - session.start)).coerceAtLeast(1)
        expiryTask = worker.schedule({ synchronized(lock) { expiryTask = null; expireLocked(); if (queue.isNotEmpty()) scheduleExpiryLocked() } }, delay, TimeUnit.MILLISECONDS)
    }
    private fun expireLocked() {
        if (identity?.expiry?.let { clock.wallTimeMs() >= it } == true || queue.peekFirst()?.let { clock.monotonicMs() - it.at >= config.queueTtlMs } == true || identity?.let { clock.monotonicMs() - it.start > 604800000 } == true) clearLocked()
    }
    private fun clearLocked(): CompletableFuture<Unit> {
        generation++; flushFuture = null; restoreFuture = null
        try { activeCall?.cancel() } catch (_: Exception) { }; activeCall = null
        val attached = resources.toList(); resources.clear()
        attached.forEach { try { it.close() } catch (_: Exception) { } }
        scheduled?.cancel(false); scheduled = null
        expiryTask?.cancel(false); expiryTask = null
        dropped += queue.size; queue.clear(); bytes = 0; pending = null; identity = null; retry = 0; retryPaused = false
        return clearSpoolLocked()
    }
    private fun clearSpoolLocked(): CompletableFuture<Unit> {
        purgeFuture?.takeIf { !it.isDone }?.let { return it }
        val result = CompletableFuture<Unit>()
        if (spool == null) { result.complete(Unit); return result }
        purgeFuture = result
        worker.execute {
            try { spool.clear(); result.complete(Unit) } catch (error: Exception) { synchronized(lock) { spoolFailures++ }; result.completeExceptionally(error) }
        }
        return result
    }
    private fun headers(session: Identity) = mapOf("X-Artemis-Project-Key" to config.publicProjectKey, "Authorization" to "Bearer ${session.capability}")
    private fun bootstrap(session: Identity): WireRequest {
        val body = buildJsonObject {
            put("schema_version", 1); put("platform", config.platform); put("application", config.application); put("release", config.release); put("build_id", config.buildId)
            put("consent", buildJsonObject { put("rum", true); put("replay", false) })
        }
        return WireRequest(config.endpoint.resolve("/v1/rum/sessions"), headers(session) + ("X-Artemis-Session-Id" to session.session), body.toString().toByteArray())
    }
    private fun batch(session: Identity): Pending {
        val selected = mutableListOf<JsonObject>()
        var total = 512
        for (entry in queue) {
            if (selected.size == 256 || total + entry.bytes + 1 > config.maxBatchBytes) break
            selected += entry.event; total += entry.bytes + 1
        }
        val id = Ids.id()
        val body = buildJsonObject {
            put("schema_version", 1); put("stream_id", session.stream); put("epoch", 0); put("batch_id", id); put("first_sequence", session.sequence); put("events", JsonArray(selected))
        }.toString().toByteArray()
        check(body.size <= config.maxBatchBytes && selected.isNotEmpty())
        return Pending(WireRequest(config.endpoint.resolve("/v1/rum/sessions/${session.session}/events"), headers(session), body), id, session.sequence, selected.size)
    }
    private fun attempt(): Boolean {
        val call: RumCall
        val version: Long
        val session: Identity
        val frozen: Pending?
        synchronized(lock) {
            expireLocked()
            if (!enabled || closed || queue.isEmpty()) return false
            session = identity ?: return false
            version = generation
            frozen = if (session.expiry == null) null else pending ?: batch(session).also { pending = it }
            persistLocked()
            call = transport.newCall(frozen?.request ?: bootstrap(session)); activeCall = call
        }
        persistNow(version)
        if (version != generation) return false
        val response = try { call.execute() } catch (_: Exception) { null }
        synchronized(lock) {
            if (version != generation || !enabled || closed) return false
            activeCall = null
            expireLocked()
            if (version != generation) return false
            if (response != null && response.status == (if (frozen == null) 201 else 200)) {
                val json = try { require(response.body.toByteArray().size <= 8192); Json.parseToJsonElement(response.body).jsonObject } catch (_: Exception) { null }
                val accepted = try {
                    if (frozen == null) {
                        val expiry = json?.get("expires_at_ms")?.jsonPrimitive?.long ?: 0
                        if (json?.get("session_id")?.jsonPrimitive?.content != session.session || json["ingest_token"]?.jsonPrimitive?.content != session.capability || expiry <= clock.wallTimeMs()) false
                        else { session.expiry = expiry; true }
                    } else {
                        if (json?.get("batch_id")?.jsonPrimitive?.content != frozen.id || json["first_sequence"]?.jsonPrimitive?.long != frozen.first || json["last_sequence"]?.jsonPrimitive?.long != frozen.first + frozen.count - 1 || json["duplicate"]?.jsonPrimitive?.booleanOrNull == null) false
                        else { repeat(frozen.count) { bytes -= queue.removeFirst().bytes }; session.sequence += frozen.count; sent += frozen.count; pending = null; true }
                    }
                } catch (_: Exception) { false }
                if (accepted) { persistLocked(); scheduleExpiryLocked(); retry = 0; if (queue.isNotEmpty()) scheduleLocked(config.flushIntervalMs); return true }
            }
            if (response?.status in setOf(400, 401, 403, 404, 409, 410, 413, 422)) { clearLocked(); return false }
            failed++
            retry++
            if (retry > config.maxRetries) { retryPaused = true; scheduled?.cancel(false); scheduled = null; return false }
            retried++
            val base = (1_000L shl retry.coerceAtMost(18)).coerceAtMost(config.maxRetryDelayMs)
            val jitter = java.util.concurrent.ThreadLocalRandom.current().nextLong((base / 2).coerceAtLeast(1), base + 1)
            val retryAfter = response?.retryAfter?.let { value ->
                val seconds = value.toLongOrNull()?.takeIf { it >= 0 }?.coerceAtMost(config.maxRetryDelayMs / 1000)?.times(1000)
                seconds ?: try { (java.time.ZonedDateTime.parse(value, java.time.format.DateTimeFormatter.RFC_1123_DATE_TIME).toInstant().toEpochMilli() - clock.wallTimeMs()).coerceAtLeast(0) } catch (_: Exception) { 0L }
            } ?: 0L
            scheduleLocked(maxOf(jitter, retryAfter).coerceAtMost(config.maxRetryDelayMs))
            return false
        }
    }
    private fun policyFingerprint(): String {
        val policy = listOf(config.endpoint.toString(), config.publicProjectKey, config.application, config.release, config.buildId, config.platform,
            config.labels.sorted().joinToString("|"), config.metricKeys.sorted().joinToString("|"), config.traceHosts.sorted().joinToString("|"), config.maxQueueBytes.toString(), config.maxBatchBytes.toString(), config.queueTtlMs.toString()).joinToString("\n")
        return java.security.MessageDigest.getInstance("SHA-256").digest(policy.toByteArray()).joinToString("") { "%02x".format(it.toInt() and 255) }
    }
    private data class Snapshot(val session: Identity?, val entries: List<Queued>, val frozen: Pending?, val savedWall: Long, val elapsed: Long)
    private fun snapshotLocked() = Snapshot(identity?.copy(), queue.toList(), pending, clock.wallTimeMs(), identity?.let { clock.monotonicMs() - it.start } ?: 0)
    private fun encodeSnapshot(snapshot: Snapshot): ByteArray = with(snapshot) {
        if (entries.isEmpty()) return byteArrayOf()
        buildJsonObject {
            put("version", 1); put("policy", policyFingerprint()); put("saved_wall", savedWall)
            session?.let {
                put("session", it.session); put("capability", it.capability); put("stream", it.stream)
                put("elapsed", elapsed); put("sequence", it.sequence)
                it.expiry?.let { expiry -> put("expiry", expiry) }
            }
            put("queue", JsonArray(entries.map { entry -> buildJsonObject { put("event", entry.event); put("wall", entry.wall) } }))
            frozen?.let { put("pending", buildJsonObject { put("id", it.id); put("first", it.first); put("count", it.count); put("body", it.request.body().toString(Charsets.UTF_8)) }) }
        }.toString().toByteArray()
    }
    private fun persistNow(version: Long) {
        if (spool == null) return
        val snapshot = synchronized(lock) { if (version != generation || !enabled || closed) return; snapshotLocked() }
        val data = encodeSnapshot(snapshot)
        // Worker FIFO means any revoke/reset purge queued while write is in flight follows this write.
        try {
            if (version != generation) return
            require(data.size <= config.maxQueueBytes + config.maxBatchBytes + 65536)
            if (data.isEmpty()) spool.clear() else spool.write(data)
        } catch (_: Exception) { synchronized(lock) { spoolFailures++ } } finally { data.fill(0) }
    }
    private fun persistLocked() {
        if (spool == null || persistenceScheduled || closed) return
        persistenceScheduled = true
        val version = generation
        worker.execute {
            synchronized(lock) { persistenceScheduled = false }
            persistNow(version)
            synchronized(lock) { if (version != generation && enabled && !closed && queue.isNotEmpty()) persistLocked() }
        }
    }
    private fun validId(value: String, length: Int = 32): Boolean = value.length == length && value.all { it in '0'..'9' || it in 'a'..'f' } && value.any { it != '0' }
    private fun validateRestoredEvent(event: JsonObject) {
        require(event.keys.all { it in setOf("id", "kind", "name", "wall_time_ms", "monotonic_ms", "attributes", "trace_id", "span_id") })
        require(validId(event.getValue("id").jsonPrimitive.content))
        val kind = event.getValue("kind").jsonPrimitive.content
        require(kind in setOf("view", "action", "error", "network", "vital", "lifecycle", "custom"))
        require(event.getValue("name").jsonPrimitive.content in config.labels)
        require(event.getValue("wall_time_ms").jsonPrimitive.long in 0..253402300799000)
        require(event.getValue("monotonic_ms").jsonPrimitive.long in 0..604800000)
        val attributes = event.getValue("attributes").jsonObject
        require(attributes.size <= 32)
        for ((key, value) in attributes) {
            require(!sensitive(key) && key.matches(Regex("[A-Za-z0-9_.-]{1,64}")))
            when (key) {
                "error.provenance" -> require(kind == "error" && value.jsonPrimitive.content in DiagnosticSource.entries.map { it.wireName })
                "error.previous_process" -> require(kind == "error" && value.jsonPrimitive.booleanOrNull != null)
                else -> {
                    require(key in config.metricKeys || kind == "network" && key in setOf("network.duration_ms", "network.status"))
                    require(!value.jsonPrimitive.isString && value.jsonPrimitive.doubleOrNull?.isFinite() == true)
                }
            }
        }
        if (event.containsKey("trace_id")) require(validId(event.getValue("trace_id").jsonPrimitive.content))
        if (event.containsKey("span_id")) require(event.containsKey("trace_id") && validId(event.getValue("span_id").jsonPrimitive.content, 16))
        require(event.toString().toByteArray().size + 512 <= config.maxBatchBytes)
    }
    private data class Restored(val session: Identity, val entries: List<Queued>, val pending: Pending?)
    private fun decodeSnapshot(data: ByteArray): Restored {
        val state = Json.parseToJsonElement(data.toString(Charsets.UTF_8)).jsonObject
        require(state["version"]?.jsonPrimitive?.int == 1 && state["policy"]?.jsonPrimitive?.content == policyFingerprint())
        val saved = state.getValue("saved_wall").jsonPrimitive.long
        val age = clock.wallTimeMs() - saved
        require(age in 0..config.queueTtlMs)
        val entries = state.getValue("queue").jsonArray
        require(entries.size <= config.maxQueueEvents && entries.isNotEmpty())
        fun id(key: String): String = state.getValue(key).jsonPrimitive.content.also { require(it.matches(Regex("[0-9a-f]{32}")) && it.any { ch -> ch != '0' }) }
        val capability = state.getValue("capability").jsonPrimitive.content.also { require(it.matches(Regex("[0-9a-f]{64}"))) }
        val elapsed = Math.addExact(state.getValue("elapsed").jsonPrimitive.long, age)
        require(elapsed in 0..604800000)
        val sequence = state.getValue("sequence").jsonPrimitive.long.also { require(it in 0..Long.MAX_VALUE - 256) }
        val session = Identity(id("session"), capability, id("stream"), clock.monotonicMs() - elapsed, state["expiry"]?.jsonPrimitive?.long, sequence)
        require(session.expiry == null || session.expiry!! > clock.wallTimeMs() && session.expiry!! <= 253402300799000)
        val restored = entries.map { item ->
            val value = item.jsonObject; val event = value.getValue("event").jsonObject
            val wall = value.getValue("wall").jsonPrimitive.long
            val eventAge = clock.wallTimeMs() - wall
            require(eventAge in 0 until config.queueTtlMs)
            validateRestoredEvent(event)
            Queued(event, event.toString().toByteArray().size, clock.monotonicMs() - eventAge, wall)
        }
        require(restored.sumOf { it.bytes } <= config.maxQueueBytes)
        var restoredPending: Pending? = null
        state["pending"]?.jsonObject?.let { value ->
            val payload = value.getValue("body").jsonPrimitive.content.toByteArray()
            require(payload.size <= config.maxBatchBytes)
            val id = value.getValue("id").jsonPrimitive.content
            require(validId(id))
            val first = value.getValue("first").jsonPrimitive.long
            val count = value.getValue("count").jsonPrimitive.int
            require(first == sequence && count in 1..minOf(256, restored.size))
            val frozenBody = Json.parseToJsonElement(payload.toString(Charsets.UTF_8)).jsonObject
            require(frozenBody.keys == setOf("schema_version", "stream_id", "epoch", "batch_id", "first_sequence", "events"))
            require(frozenBody["schema_version"]?.jsonPrimitive?.int == 1 && frozenBody["epoch"]?.jsonPrimitive?.long == 0L)
            require(frozenBody["batch_id"]?.jsonPrimitive?.content == id && frozenBody["stream_id"]?.jsonPrimitive?.content == session.stream && frozenBody["first_sequence"]?.jsonPrimitive?.long == sequence)
            require(frozenBody["events"] == JsonArray(restored.take(count).map { it.event }))
            restoredPending = Pending(WireRequest(config.endpoint.resolve("/v1/rum/sessions/${session.session}/events"), headers(session), payload), id, first, count)
        }

        return Restored(session, restored, restoredPending)
    }
    /** Call asynchronously after consent and before producers. A policy/account boundary must clear the spool. */
    fun restore(): CompletableFuture<Boolean> = synchronized(lock) {
        restoreFuture?.let { return@synchronized it }
        if (!enabled || closed || spool == null || queue.isNotEmpty() || identity != null) return@synchronized CompletableFuture.completedFuture(false)
        val result = CompletableFuture<Boolean>()
        restoreFuture = result
        result.whenComplete { _, _ -> synchronized(lock) { if (restoreFuture === result) restoreFuture = null } }
        val version = generation
        worker.execute {
            val data = try { spool.load(config.maxQueueBytes + config.maxBatchBytes + 65536) } catch (_: Exception) { null }
            // Parsing/validation can be expensive for a full spool; never hold the capture lock.
            val decoded = try { data?.let { require(it.size <= config.maxQueueBytes + config.maxBatchBytes + 65536); decodeSnapshot(it) } } catch (_: Exception) { null } finally { data?.fill(0) }
            synchronized(lock) {
                if (version != generation || !enabled || closed || queue.isNotEmpty() || identity != null) { result.complete(false); return@execute }
                if (decoded == null) {
                    if (data == null) result.complete(false)
                    else clearLocked().whenComplete { _, error -> if (error == null) result.complete(false) else result.completeExceptionally(error) }
                    return@execute
                }
                queue.addAll(decoded.entries); bytes = decoded.entries.sumOf { it.bytes }; identity = decoded.session; pending = decoded.pending
                scheduleExpiryLocked()
                scheduleLocked(config.flushIntervalMs)
                result.complete(true)
            }
        }
        result
    }
    fun closeAsync(): CompletableFuture<Unit> = synchronized(lock) {
        if (closed) return@synchronized closeFuture ?: CompletableFuture.completedFuture(Unit)
        enabled = false
        val purge = clearLocked()
        closed = true
        closeFuture = purge
        // Drain already queued cleanup; shutdownNow could strand a purge or its completion future.
        worker.shutdown()
        purge
    }
    override fun close() { closeAsync() }
}
