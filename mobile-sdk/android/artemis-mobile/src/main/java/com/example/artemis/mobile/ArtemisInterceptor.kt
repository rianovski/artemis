package com.example.artemis.mobile

import io.opentelemetry.api.common.AttributeKey
import io.opentelemetry.api.trace.SpanKind
import io.opentelemetry.api.trace.StatusCode
import okhttp3.Interceptor
import okhttp3.Response
import org.json.JSONObject
import java.io.IOException
import java.util.concurrent.TimeUnit

/**
 * Add to every OkHttp client the app uses (after auth, so the request is the
 * one sent). Each request becomes an `http.request` event and a client span;
 * first-party hosts get a W3C `traceparent`, so the request joins its backend
 * trace. GraphQL is read for what HTTP hides: the operation, and the errors a
 * server returns with status 200.
 */
class ArtemisInterceptor internal constructor() : Interceptor {

    override fun intercept(chain: Interceptor.Chain): Response {
        val core = ArtemisMobile.core ?: return chain.proceed(chain.request())
        if (!core.active()) return chain.proceed(chain.request())
        val request = chain.request()
        val method = request.method
        val route = Redact.route(request.url.encodedPath)
        val gql = graphQlOf(request, core.config.graphQlOperationHeader, route)
        val name = buildString {
            append(method).append(' ').append(route)
            if (gql.operation.isNotEmpty()) append(' ').append(gql.operation)
        }
        val span = core.telemetry.tracer.spanBuilder(name)
            .setSpanKind(SpanKind.CLIENT)
            .setAttribute("http.request.method", method)
            .setAttribute("url.path", route)
            .setAttribute("session.id", core.session.id)
            .startSpan()
        if (gql.operation.isNotEmpty()) {
            span.setAttribute("graphql.operation.name", gql.operation)
            span.setAttribute("graphql.operation.type", gql.type)
        }
        val ctx = span.spanContext
        val firstParty = core.isFirstParty(request.url.host)
        val sent = if (firstParty && ctx.isValid) {
            request.newBuilder().header("traceparent", "00-${ctx.traceId}-${ctx.spanId}-01").build()
        } else {
            request
        }
        core.screens.requestStarted()
        core.actions.requestStarted()
        val started = System.nanoTime()
        val startWall = System.currentTimeMillis()
        val attrs = linkedMapOf<String, Any?>(
            "http.request.method" to method,
            "http.route" to route,
            "graphql.operation" to gql.operation,
            "graphql.type" to gql.type,
            "screen.name" to core.screens.currentName(),
            "http.first_party" to firstParty,
        )
        try {
            val response = chain.proceed(sent)
            val ms = TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - started)
            val status = response.code
            var failed = status >= 400
            attrs["http.response.status_code"] = status
            attrs["duration_ms"] = ms
            response.body?.contentLength()?.takeIf { it >= 0 }?.let { attrs["http.response.size"] = it }
            if (gql.operation.isNotEmpty() || route.endsWith("graphql")) {
                graphQlErrors(response)?.let { e ->
                    attrs["graphql.outcome"] = if (e.count > 0) "error" else "ok"
                    if (e.count > 0) {
                        failed = true
                        attrs["graphql.error_count"] = e.count
                        attrs["graphql.error_code"] = e.code
                        attrs["exception.message"] = e.message
                        attrs["graphql.partial"] = e.partial
                        span.setAttribute(AttributeKey.longKey("graphql.error_count"), e.count.toLong())
                        span.setAttribute("graphql.error_code", e.code)
                    }
                }
            }
            span.setAttribute(AttributeKey.longKey("http.response.status_code"), status.toLong())
            if (failed) span.setStatus(StatusCode.ERROR, attrs["graphql.error_code"]?.toString() ?: "HTTP $status")
            span.end()
            done(core, attrs, failed, startWall, ctx.traceId)
            return response
        } catch (e: IOException) {
            val ms = TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - started)
            attrs["duration_ms"] = ms
            attrs["error.type"] = e.javaClass.simpleName
            attrs["exception.message"] = Redact.text(e.message, 256)
            attrs["network.type"] = core.device.networkType()
            span.setStatus(StatusCode.ERROR, e.javaClass.simpleName)
            span.recordException(e)
            span.end()
            done(core, attrs, true, startWall, ctx.traceId)
            throw e
        }
    }

    private fun done(core: Core, attrs: Map<String, Any?>, failed: Boolean, startWall: Long, traceId: String) {
        core.screens.requestEnded(failed)
        if (failed) core.actions.errorSeen()
        core.telemetry.event("http.request", attrs, timeMs = startWall, traceId = traceId)
    }

    internal class GraphQl(val operation: String, val type: String)
    internal class GqlErrors(val count: Int, val code: String, val message: String, val partial: Boolean)

    companion object {
        private val opInQuery = Regex("^\\s*(query|mutation|subscription)\\s+([A-Za-z_][A-Za-z0-9_]*)")
        private val typeInQuery = Regex("^\\s*(query|mutation|subscription)\\b")

        internal fun graphQlOf(request: okhttp3.Request, header: String, route: String): GraphQl {
            var op = request.header(header).orEmpty()
            var type = ""
            val body = request.body
            if (body != null && (route.endsWith("graphql") || op.isNotEmpty())) {
                try {
                    val len = body.contentLength()
                    if (len in 1..262_144 && !body.isOneShot() && !body.isDuplex()) {
                        val buf = okio.Buffer()
                        body.writeTo(buf)
                        val parsed = parseGraphQlBody(buf.readUtf8())
                        if (op.isEmpty()) op = parsed.operation
                        type = parsed.type
                    }
                } catch (_: Throwable) {
                }
            }
            return GraphQl(Redact.cut(op, 128), type)
        }

        /** The operation's name and type from a GraphQL request body. */
        internal fun parseGraphQlBody(text: String): GraphQl {
            return try {
                val j = JSONObject(text)
                val query = j.optString("query", "")
                var op = j.optString("operationName", "").takeIf { it != "null" } ?: ""
                val m = opInQuery.find(query)
                if (op.isEmpty() && m != null) op = m.groupValues[2]
                val type = typeInQuery.find(query)?.groupValues?.get(1)
                    ?: if (query.isEmpty() && op.isNotEmpty()) "" else "query"
                GraphQl(op, type)
            } catch (_: Throwable) {
                GraphQl("", "")
            }
        }

        private fun graphQlErrors(response: Response): GqlErrors? {
            val type = response.body?.contentType()?.subtype ?: return null
            if (!type.contains("json")) return null
            return try {
                parseGraphQlErrors(response.peekBody(512L * 1024).string())
            } catch (_: Throwable) {
                null
            }
        }

        /** Errors in a GraphQL response body; `partial` when data came with them. */
        internal fun parseGraphQlErrors(text: String): GqlErrors? {
            return try {
                val j = JSONObject(text)
                val errors = j.optJSONArray("errors") ?: return GqlErrors(0, "", "", false)
                if (errors.length() == 0) return GqlErrors(0, "", "", false)
                val first = errors.optJSONObject(0)
                val ext = first?.optJSONObject("extensions")
                val code = ext?.optString("code", "")?.ifEmpty { null }
                    ?: ext?.optString("classification", "")?.ifEmpty { null }
                    ?: "GRAPHQL_ERROR"
                val data = j.opt("data")
                val partial = data != null && data != JSONObject.NULL
                GqlErrors(errors.length(), Redact.cut(code, 64), Redact.text(first?.optString("message"), 256), partial)
            } catch (_: Throwable) {
                null
            }
        }
    }
}
