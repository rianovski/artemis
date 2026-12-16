#!/usr/bin/env python3
"""Compare log query results and exercise the real Grafana Loki datasource."""

import importlib.metadata
import json
import math
import time
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import Request, urlopen

import grpc
from opentelemetry._logs import SeverityNumber
from opentelemetry.exporter.otlp.proto.grpc._log_exporter import OTLPLogExporter as GrpcExporter
from opentelemetry.exporter.otlp.proto.http import Compression
from opentelemetry.exporter.otlp.proto.http._log_exporter import OTLPLogExporter as HttpExporter
from opentelemetry.sdk._logs import LoggerProvider
from opentelemetry.sdk._logs.export import SimpleLogRecordProcessor
from opentelemetry.sdk.resources import Resource

from tsdb_e2e import grafana, wait

ARTEMIS = "http://logs:9013"
LOKI = "http://loki:3100"


def request(base, path, token=None, payload=None, headers=None):
    options = dict(headers or {})
    if token:
        options["Authorization"] = "Bearer " + token
    if payload is not None:
        options["Content-Type"] = "application/json"
        payload = json.dumps(payload).encode()
    try:
        with urlopen(Request(base + path, data=payload, headers=options), timeout=8) as response:
            return response.status, response.read()
    except HTTPError as error:
        return error.code, error.read()


def push(base, token, now, lines):
    push_stream(base, token, now, {"app": "checkout", "environment": "integration"}, lines)


def push_stream(base, token, now, labels, lines):
    status, body = request(base, "/loki/api/v1/push", token, {"streams": [{
        "stream": labels,
        "values": [[str(now + index), line, {"source": "fixture"}] for index, line in enumerate(lines)],
    }]})
    assert status == 204, (status, body)


def query(base, token, now, expression):
    streams = query_streams(base, token, now, expression)
    return sorted((int(value[0]), value[1]) for stream in streams for value in stream["values"])


def query_streams(base, token, now, expression, categorized=False):
    params = urlencode({"query": expression, "start": now - 1, "end": now + 1000, "direction": "forward"})
    headers = {"X-Loki-Response-Encoding-Flags": "categorize-labels"} if categorized else None
    status, body = request(base, "/loki/api/v1/query_range?" + params, token, headers=headers)
    assert status == 200, (status, body)
    return json.loads(body)["data"]["result"]


def metric_query(base, token, expression, start, end=None, step=None):
    if end is None:
        path = "/loki/api/v1/query?"
        params = {"query": expression, "time": start}
    else:
        path = "/loki/api/v1/query_range?"
        params = {"query": expression, "start": start, "end": end}
        if step is not None:
            params["step"] = step
    return request(base, path + urlencode(params), token)


def metric_samples(base, token, expression, start, end=None, step=None):
    status, body = metric_query(base, token, expression, start, end, step)
    assert status == 200, (expression, status, body)
    data = json.loads(body)["data"]
    assert data["resultType"] == ("vector" if end is None else "matrix"), data
    return {
        tuple(sorted(series["metric"].items())): [
            (timestamp, float(value))
            for timestamp, value in (series["values"] if end is not None else [series["value"]])
        ]
        for series in data["result"]
    }


def verify_metrics(now):
    second = 10**9
    start = now // (2 * second) * (2 * second) - 6 * second
    end = start + 6 * second
    selector = '{app="log-metrics"}'
    alpha = "e" * 43
    for base, token in ((ARTEMIS, "c" * 43), (LOKI, None)):
        for offset, instance, line in [
            (-2, "one", "excluded lower bound"),
            (-1, "one", '{"level":"error","msg":"é"}'),
            (0, "two", '{"level":"error","msg":"start"}'),
            (1, "one", '{"level":"info","msg":"ready"}'),
            (2, "one", '{"level":"error","msg":"later"}'),
            (3, "two", "malformed"),
            (6, "one", '{"level":"error","msg":"end"}'),
        ]:
            labels = {"app": "log-metrics", "service_name": "log-metrics", "instance": instance}
            push_stream(base, token, start + offset * second, labels, [line])
    expression = f"sum(count_over_time({selector}[2s]))"
    wait(lambda: metric_samples(LOKI, None, expression, start, end, "1"), "Loki metric query")
    expected = {(): [(start // second + offset, value)
                     for offset, value in [(0, 2), (1, 2), (2, 2), (3, 2), (4, 1), (6, 1)]]}
    assert metric_samples(ARTEMIS, alpha, expression, start, end, "1") == expected
    cases = [
        (expression, "1"),
        (f'sum by (instance) (rate({selector} |= "error" [2s]))', "1s"),
        (f'sum by (app) (rate({selector}[1500ms] |= "error"))', "0.5"),
        (f'sum(bytes_over_time({selector} |= "é" [2s]))', "1s"),
        (f'sum without (detected_level, source) (count_over_time({selector}[1s]))', "2s"),
        (f'sum by (level) (count_over_time({selector} | json | __error__="" [3s]))', "1"),
        (f'sum(rate({selector} |= "missing" [2s]))', "1"),
        (expression, None),
    ]
    cases = [(query, step, start, end) for query, step in cases]
    cases.append((f'sum(bytes_rate({selector}[3s])) by (instance)', "2", start + second, end - second))
    for query, step, left, right in cases:
        actual = metric_samples(ARTEMIS, alpha, query, left, right, step)
        reference = metric_samples(LOKI, None, query, left, right, step)
        assert actual.keys() == reference.keys(), (query, actual, reference)
        for labels, samples in actual.items():
            assert len(samples) == len(reference[labels]), (query, actual, reference)
            for (time, value), (ref_time, ref_value) in zip(samples, reference[labels], strict=True):
                assert time == ref_time and math.isclose(value, ref_value), (query, actual, reference)
    assert metric_samples(ARTEMIS, alpha, expression, start) == metric_samples(LOKI, None, expression, start)
    assert metric_samples(ARTEMIS, alpha, expression, start, start, "1") == {(): [(start // second, 2)]}
    assert metric_samples(ARTEMIS, "f" * 43, expression, start, end, "1") == {}
    unfiltered = f"count_over_time({selector} | json [2s])"
    for base, token in ((ARTEMIS, alpha), (LOKI, None)):
        assert metric_query(base, token, unfiltered, start, end, "1")[0] == 400
    for bad_step in ("0", "0.0001", "-1", "NaN", "1e99", "5s1m"):
        assert metric_query(ARTEMIS, alpha, expression, start, end, bad_step)[0] == 400
    assert metric_query(ARTEMIS, alpha, expression, start, start + 12 * second, "1ms")[0] == 400
    values = frames("artemis-logs-alpha", expression, start + 3 * second)
    assert any(value == 2 for value in values), values
    return len(cases) + 1


def verify_parsers(now):
    logfmt = '{app="logfmt"}'
    regexp = '{app="access"}'
    parser = r' | regexp `(?P<method>[A-Z]+) (?P<path>\S+) (?P<status>\d+)(?: (?P<source>\S+))?`'
    lines = [
        r'level=error msg="quoted \"text\"" http.status=503 app=inner source=body level=ignored',
        r'level=info ready empty="" word="caf\u00e9"',
        'level=warn malformed=x=y http.status=418',
        'level=debug bad="unterminated',
        '{"kind":"checkout"}',
    ]
    access = ["GET /pay 503 ingress", "POST /cart 201", "no match"]
    alpha = "e" * 43
    for base, token in ((ARTEMIS, "c" * 43), (LOKI, None)):
        push_stream(base, token, now + 300, {"app": "logfmt"}, lines)
        push_stream(base, token, now + 400, {"app": "access"}, access)
    cases = [
        (logfmt + ' | logfmt | level="error"', [lines[0]]),
        (logfmt + ' | logfmt | http_status="418"', [lines[2]]),
        (logfmt + ' | logfmt --strict | __error__="LogfmtParserErr"', lines[2:]),
        (logfmt + ' | logfmt --keep-empty | word="café"', [lines[1]]),
        (logfmt + ' | logfmt msg, code="http_status" | code="503"', [lines[0]]),
        (logfmt + ' |= "kind" | json | logfmt | kind="checkout"', [lines[4]]),
        (regexp + parser + ' | status=~"5.."', [access[0]]),
        (regexp + parser + ' | source_extracted="ingress"', [access[0]]),
        (regexp + parser, access),
    ]
    for expression, expected in cases:
        reference = wait(lambda: query(LOKI, None, now, expression) or None, "Loki parser " + expression, seconds=15)
        actual = query(ARTEMIS, alpha, now, expression)
        assert [line for _, line in reference] == expected and actual == reference, (expression, actual, reference)

    def parsed_fields(base, token, expression):
        return {value[1]: value[2].get("parsed", {}) if len(value) > 2 else {}
                for stream in query_streams(base, token, now, expression, categorized=True)
                for value in stream["values"]}

    for expression in (cases[0][0], cases[2][0], cases[3][0], cases[4][0], cases[8][0]):
        reference = parsed_fields(LOKI, None, expression)
        actual = parsed_fields(ARTEMIS, alpha, expression)
        assert actual == reference, (expression, actual, reference)

    for expression in (logfmt + ' | logfmt --bad', logfmt + ' | logfmt a, a',
                       regexp + ' | regexp `(GET|POST)`', regexp + ' | regexp `(?P<status>.*`'):
        params = urlencode({"query": expression, "start": now - 1, "end": now + 1000})
        assert request(ARTEMIS, "/loki/api/v1/query_range?" + params, alpha)[0] == 400

    for expression in (f'sum by (level)(count_over_time({logfmt} | logfmt | level=~"error|info" [2s]))',
                       f'sum by (status)(count_over_time({regexp}{parser} | status!="" [2s]))'):
        expected = metric_samples(LOKI, None, expression, now + 800)
        assert expected and metric_samples(ARTEMIS, alpha, expression, now + 800) == expected
    strict_metric = f'count_over_time({logfmt} | logfmt --strict [2s])'
    for base, token in ((ARTEMIS, alpha), (LOKI, None)):
        assert metric_query(base, token, strict_metric, now + 800)[0] == 400
    for expression, text, key, value in ((cases[0][0], lines[0], "http_status", "503"),
                                         (cases[6][0], access[0], "method", "GET")):
        values = frames("artemis-logs-alpha", expression, now)
        assert text in values and any(isinstance(row, dict) and row.get(key) == value for row in values), values
        assert query(ARTEMIS, "f" * 43, now, expression) == []
    return len(cases), 2


def emit(service, exporter, now, line):
    provider = LoggerProvider(resource=Resource({"service.name": service}))
    provider.add_log_record_processor(SimpleLogRecordProcessor(exporter))
    try:
        logger = provider.get_logger("artemis.integration", "1.0")
        logger.emit(timestamp=now, observed_timestamp=now + 1, severity_number=SeverityNumber.INFO,
                    severity_text="INFO", body=line, attributes={"http.route": "/checkout"})
    finally:
        provider.shutdown()


def frames(uid, expression, now):
    status, response = grafana("/api/ds/query", {
        "from": str(now // 1_000_000 - 5000), "to": str(now // 1_000_000 + 5000),
        "queries": [{"refId": "A", "datasource": {"type": "loki", "uid": uid},
                     "expr": expression, "queryType": "range", "intervalMs": 1000, "maxLines": 100}],
    })
    assert status == 200, (status, response)
    result = response["results"]["A"]
    assert not result.get("error") and result["frames"], result
    return [value for frame in result["frames"] for column in frame["data"]["values"] for value in column]


def main():
    wait(lambda: request(LOKI, "/ready")[0] == 200, "Loki ready", seconds=60)
    wait(lambda: grafana("/api/health")[0] == 200, "Grafana ready")
    now = time.time_ns() - 2_000_000_000
    alpha, beta = ["alpha checkout success", "alpha checkout error"], ["beta checkout error"]
    push(ARTEMIS, "c" * 43, now, alpha)
    push(ARTEMIS, "d" * 43, now, beta)
    push(LOKI, None, now, alpha)
    emit("sdk-alpha", HttpExporter(endpoint="http://gateway:4318/v1/logs",
                                    headers={"Authorization": "Bearer " + "a" * 43}, compression=Compression.Gzip),
         now + 10, "sdk alpha HTTP")
    emit("sdk-alpha", HttpExporter(endpoint=LOKI + "/otlp/v1/logs", compression=Compression.Gzip),
         now + 10, "sdk alpha HTTP")
    emit("sdk-beta", GrpcExporter(endpoint="logs:4319", insecure=True,
                                  headers=(("authorization", "Bearer " + "d" * 43),), compression=grpc.Compression.Gzip),
         now + 20, "sdk beta gRPC")
    expressions = ['{app="checkout"}', '{app="checkout"} |= "error"',
                   '{app=~"check.*",environment!="other"} !~ "success"',
                   '{service_name="sdk-alpha"}']
    for expression in expressions:
        reference = wait(lambda: query(LOKI, None, now, expression) or None, "Loki query " + expression)
        assert query(ARTEMIS, "e" * 43, now, expression) == reference, expression
    json_lines = [
        '{"level":"error","http":{"status":503},"app":"from-body","source":"from-body","array":[1,2],"flag":true}',
        '{"level":"info","http":{"status":200}}',
        'not json',
        '{"level":"warn","level":"error"}',
    ]
    for base, token in ((ARTEMIS, "c" * 43), (LOKI, None)):
        push_stream(base, token, now + 100, {"app": "structured"}, json_lines)
    json_expressions = [
        '{app="structured"} | json | level="error" | http_status=~"5.."',
        '{app="structured"} | json | __error__="JSONParserErr"',
        '{app="structured"} | json | __error__="" | app_extracted="from-body" | source_extracted="from-body"',
        '{app="structured"} |= "warn" | json | level="warn"',
        '{app="structured"} | json | flag="true"',
        '{app="structured"} | json != "warn" | level=~"error|info"',
    ]
    for expression, count in zip(json_expressions, [1, 1, 1, 1, 1, 2], strict=True):
        reference = wait(lambda: query(LOKI, None, now, expression) or None, "Loki query " + expression)
        assert len(reference) == count and query(ARTEMIS, "e" * 43, now, expression) == reference, expression
    def categorized_fields(base, token):
        streams = query_streams(base, token, now, '{app="structured"} |= "503" | json', categorized=True)
        stream, = streams
        value, = stream["values"]
        assert stream["stream"]["app"] == "structured"
        return value[2]["parsed"], value[2]["structuredMetadata"]
    parsed, metadata = categorized_fields(ARTEMIS, "e" * 43)
    reference_parsed, reference_metadata = categorized_fields(LOKI, None)
    assert parsed == reference_parsed, (parsed, reference_parsed)
    assert reference_metadata.get("source") == metadata.get("source")
    assert parsed == {"app_extracted": "from-body", "flag": "true", "http_status": "503",
                      "level": "error", "source_extracted": "from-body"}
    assert metadata == {"source": "fixture"}
    values = frames("artemis-logs-alpha", json_expressions[0], now)
    assert json_lines[0] in values
    assert any(isinstance(value, dict) and value.get("http_status") == "503"
               for value in values), values
    assert query(ARTEMIS, "f" * 43, now, '{app="checkout"}') == [(now, beta[0])]
    assert query(ARTEMIS, "f" * 43, now, '{service_name="sdk-beta"} | http_route="/checkout"') == [(now + 20, "sdk beta gRPC")]
    assert query(ARTEMIS, "f" * 43, now, '{service_name="sdk-alpha"}') == []
    for tenant, lines, other in [("alpha", alpha, beta), ("beta", beta, alpha)]:
        uid = "artemis-logs-" + tenant
        status, health = grafana("/api/datasources/uid/" + uid + "/health")
        assert status == 200 and health["status"] == "OK", (status, health)
        values = frames(uid, '{app="checkout"}', now)
        assert all(line in values for line in lines)
        assert all(line not in values for line in other)
    status, plugin = grafana("/api/plugins/loki/settings")
    assert status == 200, (status, plugin)
    metric_references = verify_metrics(now)
    parser_references, parser_metrics = verify_parsers(now)
    print(json.dumps({
        "loki_reference": "3.7.9", "reference_queries": len(expressions) + len(json_expressions) + parser_references,
        "otel_sdk": importlib.metadata.version("opentelemetry-sdk"),
        "http_sdk_gateway": True, "grpc_sdk": True, "grafana_loki_plugin": plugin["info"]["version"],
        "datasource_health": 2, "backend_log_frames": 5, "tenant_isolation": True,
        "json_parser_and_categorized_fields": True,
        "metric_reference_queries": metric_references + parser_metrics, "grafana_metric_frame": True,
        "logfmt_and_regexp": True,
    }))


if __name__ == "__main__":
    main()
