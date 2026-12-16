package com.example.artemis.mobile

import io.opentelemetry.api.common.AttributeKey
import io.opentelemetry.api.common.Attributes
import io.opentelemetry.api.common.AttributesBuilder
import io.opentelemetry.api.trace.Tracer
import io.opentelemetry.exporter.internal.otlp.logs.LogsRequestMarshaler
import io.opentelemetry.exporter.internal.otlp.traces.TraceRequestMarshaler
import io.opentelemetry.sdk.OpenTelemetrySdk
import io.opentelemetry.sdk.common.CompletableResultCode
import io.opentelemetry.sdk.logs.SdkLoggerProvider
import io.opentelemetry.sdk.logs.data.LogRecordData
import io.opentelemetry.sdk.logs.export.BatchLogRecordProcessor
import io.opentelemetry.sdk.logs.export.LogRecordExporter
import io.opentelemetry.sdk.resources.Resource
import io.opentelemetry.sdk.trace.SdkTracerProvider
import io.opentelemetry.sdk.trace.data.SpanData
import io.opentelemetry.sdk.trace.export.BatchSpanProcessor
import io.opentelemetry.sdk.trace.export.SpanExporter
import java.io.ByteArrayOutputStream
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.TimeUnit

/** OTLP protobuf of finished log records, onto the disk queue. */
internal class DiskLogExporter(private val queue: DiskQueue) : LogRecordExporter {
    override fun export(logs: Collection<LogRecordData>): CompletableResultCode {
        return try {
            val out = ByteArrayOutputStream()
            LogsRequestMarshaler.create(logs).writeBinaryTo(out)
            queue.put("logs", out.toByteArray())
            CompletableResultCode.ofSuccess()
        } catch (_: Throwable) {
            CompletableResultCode.ofFailure()
        }
    }

    override fun flush(): CompletableResultCode = CompletableResultCode.ofSuccess()
    override fun shutdown(): CompletableResultCode = CompletableResultCode.ofSuccess()
}

internal class DiskSpanExporter(private val queue: DiskQueue) : SpanExporter {
    override fun export(spans: Collection<SpanData>): CompletableResultCode {
        return try {
            val out = ByteArrayOutputStream()
            TraceRequestMarshaler.create(spans).writeBinaryTo(out)
            queue.put("traces", out.toByteArray())
            CompletableResultCode.ofSuccess()
        } catch (_: Throwable) {
            CompletableResultCode.ofFailure()
        }
    }

    override fun flush(): CompletableResultCode = CompletableResultCode.ofSuccess()
    override fun shutdown(): CompletableResultCode = CompletableResultCode.ofSuccess()
}

/**
 * The OpenTelemetry SDK the app reports through. Every event is an OTLP log
 * record with `event.name` (the names the intake knows), carrying the session
 * and the global attributes; requests are also client spans.
 */
internal class Telemetry(
    resource: Map<String, String>,
    queue: DiskQueue,
    private val session: Session,
) {
    val sdk: OpenTelemetrySdk
    private val logger: io.opentelemetry.api.logs.Logger
    val tracer: Tracer
    private val loggerProvider: SdkLoggerProvider
    private val tracerProvider: SdkTracerProvider

    /** Attributes on every event: user, the app's own attributes, network, current screen. */
    val globals = ConcurrentHashMap<String, String>()

    init {
        val rb = Attributes.builder()
        resource.forEach { (k, v) -> if (v.isNotEmpty()) rb.put(k, v) }
        val res = Resource.create(rb.build())
        loggerProvider = SdkLoggerProvider.builder()
            .setResource(res)
            .addLogRecordProcessor(
                BatchLogRecordProcessor.builder(DiskLogExporter(queue))
                    .setScheduleDelay(5, TimeUnit.SECONDS)
                    .setMaxQueueSize(4096)
                    .build(),
            )
            .build()
        tracerProvider = SdkTracerProvider.builder()
            .setResource(res)
            .addSpanProcessor(
                BatchSpanProcessor.builder(DiskSpanExporter(queue))
                    .setScheduleDelay(5, TimeUnit.SECONDS)
                    .setMaxQueueSize(4096)
                    .build(),
            )
            .build()
        sdk = OpenTelemetrySdk.builder()
            .setLoggerProvider(loggerProvider)
            .setTracerProvider(tracerProvider)
            .build()
        logger = loggerProvider.get("com.example.artemis.mobile")
        tracer = tracerProvider.get("com.example.artemis.mobile", BuildConfig.SDK_VERSION)
    }

    /**
     * One event. [attrs] values may be String, Number or Boolean; nulls and
     * empty strings are left out. [sessionId] overrides the current session
     * (a crash reported on the next launch belongs to the session that crashed),
     * and [context] the globals (that run's user, place, attributes and flags).
     */
    fun event(
        name: String,
        attrs: Map<String, Any?> = emptyMap(),
        timeMs: Long = System.currentTimeMillis(),
        sessionId: String? = null,
        traceId: String? = null,
        context: Map<String, String>? = null,
    ) {
        try {
            val sid = sessionId ?: session.touch()
            if (sessionId == null && !session.sampled) return
            val b = Attributes.builder()
            b.put("event.name", name)
            b.put("session.id", sid)
            (context ?: globals).forEach { (k, v) -> if (v.isNotEmpty() && !attrs.containsKey(k)) b.put(k, v) }
            for ((k, v) in attrs) put(b, k, v)
            if (!traceId.isNullOrEmpty()) b.put("trace_id", traceId)
            logger.logRecordBuilder()
                .setTimestamp(timeMs, TimeUnit.MILLISECONDS)
                .setAllAttributes(b.build())
                .emit()
        } catch (_: Throwable) {
        }
    }

    fun flush() {
        try {
            loggerProvider.forceFlush().join(3, TimeUnit.SECONDS)
            tracerProvider.forceFlush().join(3, TimeUnit.SECONDS)
        } catch (_: Throwable) {
        }
    }

    companion object {
        fun put(b: AttributesBuilder, k: String, v: Any?) {
            when (v) {
                null -> {}
                is String -> if (v.isNotEmpty()) b.put(k, v)
                is Boolean -> b.put(k, v)
                is Int -> b.put(AttributeKey.longKey(k), v.toLong())
                is Long -> b.put(AttributeKey.longKey(k), v)
                is Float -> if (v.isFinite()) b.put(AttributeKey.doubleKey(k), v.toDouble())
                is Double -> if (v.isFinite()) b.put(AttributeKey.doubleKey(k), v)
                else -> b.put(k, v.toString())
            }
        }
    }
}
