#!/usr/bin/env python3
import base64
import importlib.metadata
import json
import math
import time
from urllib.parse import urlencode
from urllib.request import Request, urlopen

import grpc
from opentelemetry.exporter.otlp.proto.grpc.trace_exporter import OTLPSpanExporter as GrpcExporter
from opentelemetry.exporter.otlp.proto.http import Compression
from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter as HttpExporter
from opentelemetry.proto.collector.trace.v1.trace_service_pb2 import ExportTraceServiceRequest
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import SimpleSpanProcessor, SpanExportResult
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter
from opentelemetry.trace import SpanKind
from opentelemetry.trace.status import Status, StatusCode

from tsdb_e2e import grafana, http, wait


def emit(tenant, exporter, reference=None):
    provider = TracerProvider(resource=Resource({"service.name": f"sdk-{tenant}"}))
    collected = InMemorySpanExporter()
    provider.add_span_processor(SimpleSpanProcessor(collected))
    tracer = provider.get_tracer("artemis.integration", "1.0")
    with tracer.start_as_current_span(f"root-{tenant}", kind=SpanKind.SERVER) as root:
        with tracer.start_as_current_span(f"child-{tenant}", attributes={
            "http.route": "/checkout", "http.status_code": 503, "attempt.latency": 1.25,
            "retryable": True,
        }) as child:
            child.set_status(Status(StatusCode.ERROR))
            child.add_event("checkout-ready", {"attempt": 3})
        trace_id = f"{root.get_span_context().trace_id:032x}"
        root_id = f"{root.get_span_context().span_id:016x}"
        child_id = f"{child.get_span_context().span_id:016x}"
    spans = collected.get_finished_spans()
    try:
        assert exporter.export(spans) == SpanExportResult.SUCCESS
        assert exporter.export(spans) == SpanExportResult.SUCCESS
        if reference:
            assert reference.export(spans) == SpanExportResult.SUCCESS
    finally:
        exporter.shutdown()
        if reference:
            reference.shutdown()
        provider.shutdown()
    return trace_id, root_id, child_id


def frames(uid, trace_id):
    now = int(time.time() * 1000)
    return grafana("/api/ds/query", {
        "from": str(now - 60_000), "to": str(now),
        "queries": [{"refId": "A", "datasource": {"type": "tempo", "uid": uid},
                     "queryType": "traceId", "query": trace_id}],
    })


def search_frames(uid, tenant, expression=None):
    now = int(time.time() * 1000)
    status, body = grafana("/api/ds/query", {
        "from": str(now - 60_000), "to": str(now + 1000),
        "queries": [{"refId": "A", "datasource": {"type": "tempo", "uid": uid},
                     "queryType": "traceqlSearch", "query": expression or f'{{ resource.service.name = "sdk-{tenant}" }}', "limit": 10}],
    })
    assert status == 200, (status, body)
    result = body["results"]["A"]
    assert not result.get("error"), result
    return [value for frame in result["frames"] for column in frame["data"]["values"] for value in column]


def discovery(tenant, trace_id):
    base = "http://traces:9011"
    token = ("e" if tenant == "alpha" else "f") * 43
    uid = "artemis-traces-" + tenant
    status, datasource = grafana("/api/datasources/uid/" + uid)
    assert status == 200, datasource
    proxy = "/api/datasources/proxy/uid/" + uid
    start, end = int(time.time()) - 60, int(time.time()) + 2
    scope = f'{{ resource.service.name = "sdk-{tenant}" }}'
    tested = [
        ("/api/v2/search/tag/resource.service.name/values", {}, "tagValues", [{"type": "string", "value": f"sdk-{tenant}"}]),
        ("/api/v2/search/tag/span.http.status_code/values", {"q": scope}, "tagValues", [{"type": "int", "value": "503"}]),
        ("/api/v2/search/tag/span.attempt.latency/values", {}, "tagValues", [{"type": "float", "value": "1.25"}]),
        ("/api/v2/search/tag/span.retryable/values", {}, "tagValues", [{"type": "bool", "value": "true"}]),
        ("/api/v2/search/tag/span%3Aname/values", {"q": '{status = error}'}, "tagValues", [{"type": "string", "value": f"child-{tenant}"}]),
        ("/api/search/tag/service.name/values", {}, "tagValues", [f"sdk-{tenant}"]),
    ]
    for route, params, field, expected in tested:
        path = route + "?" + urlencode(params | {"start": start, "end": end})
        status, body = http(base + path, token)
        assert status == 200 and body[field] == expected, (path, status, body)
        status, proxied = grafana(proxy + path)
        assert status == 200 and proxied[field] == expected, (path, status, proxied)
    path = "/api/v2/search/tags?" + urlencode({"scope": "span", "q": scope, "start": start, "end": end})
    status, body = grafana(proxy + path)
    assert status == 200, body
    assert body["scopes"] == [{"name": "span", "tags": ["attempt.latency", "http.route", "http.status_code", "retryable"]}], body
    assert http(base + "/api/search/tags?scope=span&limit=1", token)[1]["tagNames"] == ["attempt.latency"]
    assert http(base + "/api/v2/search/tag/resource.service.name/values?start=1&end=2", token)[1]["tagValues"] == []
    assert http(base + "/api/v2/search/tags?limit=1001", token)[0] == 400
    assert http(base + "/api/v2/search/tags?scope=resource", "c" * 43)[0] == 403
    expression = '{ span.http.status_code >= 500 && span.retryable = true && status = error && duration > 0ns }'
    assert trace_id in search_frames(uid, tenant, expression)
    expression = '{ span.http.status_code = 503 && kind = server }'
    status, body = http(base + "/api/search?" + urlencode({"q": expression}), token)
    assert status == 200 and not body["traces"], body
    if tenant == "alpha":
        reference = "http://tempo:3200"
        for route, params, field, expected in (tested[0], tested[1], tested[2], tested[3]):
            path = route + "?" + urlencode(params | {"start": start, "end": end})
            def match_reference():
                status, body = http(reference + path)
                assert status == 200 and body.get(field) == expected, (path, status, body, expected)
                return True
            wait(match_reference, "Tempo " + path, seconds=20)
        expression = '{ span.http.status_code >= 500 && span.retryable = true && status = error && duration > 0ns }'
        path = "/api/search?" + urlencode({"q": expression, "start": start, "end": end})
        def same_trace():
            status, body = http(reference + path)
            assert status == 200 and [row["traceID"] for row in body.get("traces", [])] == [trace_id], body
            return True
        wait(same_trace, "Tempo typed TraceQL search", seconds=20)


def trace_metrics():
    now = int(time.time())
    anchor = (now - 20) // 2 * 2
    request = ExportTraceServiceRequest()
    resource = request.resource_spans.add()
    resource.resource.attributes.add(key="service.name").value.string_value = "trace-metrics"
    scope = resource.scope_spans.add()
    for i, (offset_ms, duration_ms, code) in enumerate([
        (-500, 25, 200), (0, 35, 503), (100, 40, 200), (2000, 60, 503),
        (2001, 80, 200), (3900, 120, 503), (8000, 180, 503), (8500, 220, 200),
    ], start=1):
        timestamp = (anchor * 1000 + offset_ms) * 1_000_000
        span = scope.spans.add(trace_id=(1 << 120 | i).to_bytes(16, "big"),
                               span_id=i.to_bytes(8, "big"), name="metric-span",
                               start_time_unix_nano=timestamp, end_time_unix_nano=timestamp + duration_ms * 1_000_000)
        span.attributes.add(key="http.status_code").value.int_value = code
        span.attributes.add(key="response.bytes").value.int_value = 10 * i
        if code == 503:
            span.status.code = 2
    payload = request.SerializeToString()
    for host, token in (("http://traces:9011", "c" * 43), ("http://tempo:4318", None)):
        headers = {"Content-Type": "application/x-protobuf"}
        if token:
            headers["Authorization"] = "Bearer " + token
        with urlopen(Request(host + "/v1/traces", data=payload, headers=headers), timeout=5) as result:
            assert result.status == 200
            result.read()

    selector = '{resource.service.name = "trace-metrics"}'
    queries = [
        f"{selector} | count_over_time()",
        f"{selector} | rate() by (span.http.status_code)",
        f"{selector} | min_over_time(span:duration)",
        f"{selector} | max_over_time(span:duration)",
        f"{selector} | sum_over_time(span.response.bytes)",
        f"{selector} | avg_over_time(span:duration)",
        f"{selector} | histogram_over_time(span:duration) by (span.http.status_code)",
        f"{selector} | histogram_over_time(span.response.bytes)",
        f"{selector} | quantile_over_time(span:duration, .5, .95, 1)",
        f"{selector} | quantile_over_time(span.response.bytes, 0, .5) by (span.http.status_code)",
    ]

    def normalize(body, instant):
        output = {}
        for series in body.get("series", []):
            labels = tuple(sorted((item["key"], tuple(item["value"].items())) for item in series["labels"]))
            assert labels not in output
            output[labels] = [(0, float(series.get("value", 0)))] if instant else [
                (int(item["timestampMs"]), float(item.get("value", 0))) for item in series["samples"]
            ]
        return output

    for instant in (False, True):
        route = "/api/metrics/" + ("query" if instant else "query_range")
        for expression in queries:
            params = {"q": expression, "start": anchor, "end": anchor + 8}
            if not instant:
                params.update({"step": "2s", "exemplars": 0})
            path = route + "?" + urlencode(params)
            status, body = http("http://traces:9011" + path, "e" * 43)
            assert status == 200, body
            actual = normalize(body, instant)
            assert actual, body
            if not instant and expression == queries[0]:
                assert list(actual.values()) == [[((anchor + offset) * 1000, count)
                                                  for offset, count in [(0, 2), (2, 2), (4, 2), (6, 0), (8, 1)]]], actual
            def compare():
                status, body = http("http://tempo:3200" + path)
                assert status == 200, body
                reference = normalize(body, instant)
                assert actual.keys() == reference.keys(), (expression, actual, reference)
                for labels, samples in actual.items():
                    assert len(samples) == len(reference[labels]), (expression, samples, reference)
                    for (time, value), (ref_time, ref_value) in zip(samples, reference[labels], strict=True):
                        assert time == ref_time and math.isclose(value, ref_value, abs_tol=1e-12), (expression, samples, reference)
                return True
            wait(compare, "Tempo metrics " + expression, seconds=20)

    params = {"q": queries[1], "start": anchor, "end": anchor + 8, "step": "2s", "exemplars": 2}
    path = "/api/metrics/query_range?" + urlencode(params)
    status, body = http("http://traces:9011" + path, "e" * 43)
    exemplars = [item for series in body["series"] for item in series.get("exemplars", [])]
    assert status == 200 and len(exemplars) == 2, body
    for exemplar in exemplars:
        trace_id = exemplar["labels"][0]["value"]["stringValue"]
        assert len(trace_id) == 32 and http("http://traces:9011/api/traces/" + trace_id, "e" * 43)[0] == 200
    assert http("http://traces:9011" + path, "f" * 43)[1]["series"] == []
    for invalid in ({"step": "0"}, {"step": "1ms", "end": anchor + 50}, {"maxSeries": 1}):
        status, body = http("http://traces:9011/api/metrics/query_range?" + urlencode(params | invalid), "e" * 43)
        assert status == (429 if "maxSeries" in invalid else 400), (status, body)
    for query in queries[6:]:
        status, body = http("http://traces:9011/api/metrics/query_range?" +
                            urlencode(params | {"q": query, "maxSeries": 1}), "e" * 43)
        assert status == 429, (status, body)
    for argument in ("span:duration", "span:duration, -0.1", "span:duration, NaN", "span:duration, 1.1"):
        invalid = {"q": f"{selector} | quantile_over_time({argument})"}
        assert http("http://traces:9011/api/metrics/query_range?" + urlencode(params | invalid), "e" * 43)[0] == 400

    params["q"] = queries[8]
    status, body = http("http://traces:9011/api/metrics/query_range?" + urlencode(params), "e" * 43)
    exemplars = [item for series in body["series"] for item in series.get("exemplars", [])]
    assert status == 200 and len(exemplars) == 2 and {item["value"] for item in exemplars} <= {0.025, 0.035, 0.04, 0.06, 0.08, 0.12, 0.18}, body

    uid = "artemis-traces-alpha"
    status, body = grafana("/api/ds/query", {
        "from": str(anchor * 1000), "to": str((anchor + 8) * 1000),
        "queries": [{"refId": ref, "datasource": {"type": "tempo", "uid": uid},
                     "queryType": "traceql", "query": queries[index], "step": "2s",
                     "intervalMs": 2000, "maxDataPoints": 100}
                    for ref, index in (("A", 1), ("B", 8), ("C", 6))],
    })
    assert status == 200, (status, body)
    for ref, expected in (("A", 0.5), ("B", 0.033554432), ("C", 1.0)):
        result = body["results"][ref]
        assert not result.get("error") and result.get("frames"), result
        values = [value for frame in result["frames"] for field, column in
                  zip(frame["schema"]["fields"], frame["data"]["values"], strict=True)
                  if field["type"] == "number" for value in column]
        assert expected in values, result
    return len(queries) * 2


def service_graph():
    traces = "http://traces:9011"
    endpoint = "/api/service-graph/prometheus"
    prometheus = "http://prometheus:9090"
    edge = '{client="checkout",server="payments",connection_type=""}'

    def export(trace, failed=False, token="c", kinds=(3, 2)):
        request = ExportTraceServiceRequest()
        now = time.time_ns() - 100_000_000
        for service, kind, span_id, duration in (("checkout", kinds[0], b"checkout", 40),
                                                ("payments", kinds[1], b"payments", 25)):
            resource = request.resource_spans.add()
            resource.resource.attributes.add(key="service.name").value.string_value = service
            resource.resource.attributes.add(key="service.namespace").value.string_value = "shop"
            span = resource.scope_spans.add().spans.add(
                trace_id=trace.to_bytes(16, "big"), span_id=span_id, name=service,
                kind=kind, start_time_unix_nano=now, end_time_unix_nano=now + duration * 1_000_000,
            )
            if kind == kinds[1]:
                span.parent_span_id = b"checkout"
                if failed:
                    span.status.code = 2
        for resource in reversed(request.resource_spans):
            fragment = ExportTraceServiceRequest(resource_spans=[resource]).SerializeToString()
            for _ in range(2):
                headers = {"Content-Type": "application/x-protobuf", "Authorization": "Bearer " + token * 43}
                with urlopen(Request(traces + "/v1/traces", data=fragment, headers=headers), timeout=5) as response:
                    assert response.status == 200

    def metric(name, predicate=None):
        status, body = http(prometheus + "/api/v1/query?" + urlencode({"query": name}))
        assert status == 200, body
        rows = body["data"]["result"]
        return rows and (predicate is None or predicate(float(rows[0]["value"][1])))

    wait(lambda: http(prometheus + "/-/ready")[0] == 200, "Prometheus readiness")
    export(0x67)
    wait(lambda: metric("traces_service_graph_request_total" + edge, lambda value: value == 1), "first graph scrape")
    export(0x68, failed=True)
    export(0x69, token="d")
    export(0x70, token="d", kinds=(4, 5))
    wait(lambda: metric("traces_service_graph_request_total" + edge, lambda value: value == 2), "graph counter increment")
    assert metric("traces_service_graph_request_failed_total" + edge, lambda value: value == 1)
    assert metric("traces_service_graph_request_server_seconds_sum" + edge, lambda value: value == 0.05)
    assert metric('traces_service_graph_request_server_seconds_bucket{client="checkout",server="payments",le="+Inf"}', lambda value: value == 2)
    assert metric("rate(traces_service_graph_request_total" + edge + "[15s])", lambda value: value > 0)
    assert http(traces + endpoint, "c" * 43)[0] == 403
    status, beta = http(traces + endpoint, "f" * 43)
    assert status == 200, beta
    for kind in ("", "messaging_system"):
        labels = (f'client="checkout",server="payments",connection_type="{kind}",'
                  'client_service_namespace="shop",server_service_namespace="shop"')
        assert f"traces_service_graph_request_total{{{labels}}} 1\n" in beta["text"], beta
    status, ds = grafana("/api/datasources/uid/artemis-traces-alpha")
    assert status == 200 and ds["jsonData"]["serviceMap"]["datasourceUid"] == "artemis-graph-prometheus"
    now = int(time.time() * 1000)
    query = 'sum by (client, server)(rate(traces_service_graph_request_total{}[15s]))'
    status, body = grafana("/api/ds/query", {
        "from": str(now - 15000), "to": str(now),
        "queries": [{"refId": "A", "datasource": {"type": "prometheus", "uid": "artemis-graph-prometheus"},
                     "expr": query, "instant": True, "range": False, "format": "table"}],
    })
    assert status == 200, body
    result = body["results"]["A"]
    assert not result.get("error") and any(
        field.get("labels") == {"client": "checkout", "server": "payments"} and values[0] > 0
        for frame in result.get("frames", [])
        for field, values in zip(frame["schema"]["fields"], frame["data"]["values"])
    ), result


def main():
    def health():
        status, body = grafana("/api/health")
        return body if status == 200 else None

    grafana_health = wait(health, "Grafana readiness")
    wait(lambda: http("http://tempo:3200/ready")[0] == 200, "Tempo readiness", seconds=60)
    traces = {
        "alpha": emit("alpha", HttpExporter(endpoint="http://gateway:4318/v1/traces", timeout=5,
                                            headers={"Authorization": "Bearer " + "a" * 43}, compression=Compression.Gzip),
                      HttpExporter(endpoint="http://tempo:4318/v1/traces", timeout=5)),
        "beta": emit("beta", GrpcExporter(endpoint="traces:4317", insecure=True, timeout=5,
                                          headers={"authorization": "Bearer " + "d" * 43}, compression=grpc.Compression.Gzip)),
    }
    for tenant, key, other in [("alpha", "e", "beta"), ("beta", "f", "alpha")]:
        trace_id, root_id, child_id = traces[tenant]
        url = "http://traces:9011/api/traces/" + trace_id
        status, response = http(url, key * 43)
        assert status == 200, (status, response)
        rows = {base64.b64decode(span["spanId"]).hex(): span for resource in response["batches"]
                for scope in resource["scopeSpans"] for span in scope["spans"]}
        assert set(rows) == {root_id, child_id}, rows
        assert base64.b64decode(rows[child_id]["parentSpanId"]).hex() == root_id
        assert rows[child_id]["events"][0]["name"] == "checkout-ready"
        status, envelope = http("http://traces:9011/api/v2/traces/" + trace_id, key * 43)
        assert status == 200 and envelope["trace"]["resourceSpans"] == response["batches"], (status, envelope)
        query = urlencode({"q": f'{{resource.service.name = "sdk-{tenant}" && span.http.route = "/checkout"}}'})
        status, search = http("http://traces:9011/api/search?" + query, key * 43)
        assert status == 200 and [row["traceID"] for row in search["traces"]] == [trace_id], (status, search)
        assert search["traces"][0]["rootTraceName"] == f"root-{tenant}"
        assert http("http://traces:9011/api/traces/" + traces[other][0], key * 43)[0] == 404
        assert http(url, key * 43, headers={"X-Scope-OrgID": other})[0] == 403
        uid = "artemis-traces-" + tenant
        status, source = grafana("/api/datasources/uid/" + uid)
        assert status == 200 and source["type"] == "tempo", (status, source)
        assert source["secureJsonFields"]["httpHeaderValue1"] is True
        status, health = grafana("/api/datasources/uid/" + uid + "/health")
        assert status == 200 and health["status"] == "OK", (status, health)
        status, body = frames(uid, trace_id)
        assert status == 200, (status, body)
        result = body["results"]["A"]
        assert not result.get("error"), result
        assert result["frames"], result
        values = [value for frame in result["frames"] for column in frame["data"]["values"] for value in column]
        for expected in [f"sdk-{tenant}", f"root-{tenant}", f"child-{tenant}", root_id, child_id]:
            assert expected in values, (expected, result)
        results = search_frames(uid, tenant)
        assert trace_id in results and traces[other][0] not in results, results
        status, body = frames(uid, traces[other][0])
        assert status >= 400 or body["results"]["A"].get("error"), (status, body)
        discovery(tenant, trace_id)
    status, plugin = grafana("/api/plugins/tempo/settings")
    assert status == 200, (status, plugin)
    metric_checks = trace_metrics()
    service_graph()
    print(json.dumps({"grafana": grafana_health["version"], "tempo_datasource": plugin["info"]["version"],
                      "otel_sdk": importlib.metadata.version("opentelemetry-sdk"), "grpcio": grpc.__version__,
                      "http_gzip_via_gateway": True, "grpc_gzip_direct": True,
                      "traces": 2, "distinct_spans": 4, "duplicate_sdk_exports": 2,
                      "datasource_health": 2, "backend_trace_frames": 2, "backend_search_frames": 4,
                      "filtered_trace_queries": 4, "grafana_discovery": True,
                      "tempo_reference": "3.1.1", "typed_reference_checks": 5, "tenant_isolation": True,
                      "traceql_metric_reference_checks": metric_checks, "grafana_metric_frames": True,
                      "exemplar_trace_lookup": True, "prometheus_service_graph": True}))


if __name__ == "__main__":
    main()
