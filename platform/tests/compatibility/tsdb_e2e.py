#!/usr/bin/env python3
import base64
import json
import math
from pathlib import Path
import struct
import sys
import time
from urllib.error import HTTPError, URLError
from urllib.parse import urlencode
from urllib.request import Request, urlopen

from opentelemetry.exporter.otlp.proto.http.metric_exporter import OTLPMetricExporter
from opentelemetry.sdk.metrics import MeterProvider
from opentelemetry.sdk.metrics.export import InMemoryMetricReader, MetricExportResult
from opentelemetry.sdk.metrics.view import ExplicitBucketHistogramAggregation, View
from opentelemetry.sdk.resources import Resource

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "integration"))
from metrics_smoke import field, varint


def http(url, token=None, data=None, headers=None):
    request_headers = dict(headers or {})
    if token:
        request_headers["Authorization"] = "Bearer " + token
    if data is not None:
        request_headers["Content-Type"] = "application/json"
        data = json.dumps(data).encode()
    request = Request(url, data=data, headers=request_headers)
    try:
        with urlopen(request, timeout=5) as response:
            body = response.read()
            try:
                return response.status, json.loads(body)
            except ValueError:
                return response.status, {"text": body.decode(errors="replace")}
    except HTTPError as error:
        body = error.read()
        try:
            return error.code, json.loads(body)
        except ValueError:
            return error.code, {"raw_bytes": len(body)}


def wait(check, description, seconds=45):
    deadline = time.monotonic() + seconds
    last = None
    while time.monotonic() < deadline:
        try:
            value = check()
            if value:
                return value
        except (URLError, OSError, ValueError, AssertionError) as error:
            last = str(error)
        time.sleep(0.1)
    raise AssertionError(f"{description} timed out: {last}")


def query(base, expression, token=None, at=None, range_query=False, start=None, end=None):
    params = {"query": expression}
    if range_query:
        params.update({"start": str(start), "end": str(end), "step": "1"})
    else:
        params["time"] = str(at if at is not None else time.time())
    status, data = http(base + ("/api/v1/query_range?" if range_query else "/api/v1/query?") + urlencode(params), token)
    assert status == 200, (status, data, expression)
    return data["data"]


def canonical(data):
    kind = data["resultType"]
    if kind == "scalar":
        return kind, round(data["result"][0] * 1000), data["result"][1]
    result = []
    for row in data["result"]:
        values = [row["value"]] if kind == "vector" else row["values"]
        result.append((tuple(sorted(row["metric"].items())), tuple((round(timestamp * 1000), value) for timestamp, value in values)))
    return kind, sorted(result)


def write_series(base, anchor, labels, points, token=None):
    series = b"".join(field(1, field(1, name.encode()) + field(2, value.encode()))
                      for name, value in labels.items())
    for seconds, bits in points:
        series += field(2, b"\x09" + struct.pack("<Q", bits)
                        + b"\x10" + varint(anchor * 1000 + seconds * 1000))
    raw = field(1, series)
    width = (len(raw) - 1).bit_length()
    if len(raw) <= 60:
        literal = bytes([(len(raw) - 1) << 2])
    else:
        width = (width + 7) // 8
        literal = bytes([(59 + width) << 2]) + (len(raw) - 1).to_bytes(width, "little")
    headers = {
        "Content-Type": "application/x-protobuf",
        "Content-Encoding": "snappy",
        "X-Prometheus-Remote-Write-Version": "0.1.0",
    }
    if token:
        headers["Authorization"] = "Bearer " + token
    request = Request(base, data=varint(len(raw)) + literal + raw, headers=headers)
    with urlopen(request, timeout=5) as response:
        assert response.status == 204, (response.status, response.read())


def check_counter_queries(anchor):
    metrics, prometheus = "http://metrics:9009", "http://prometheus:9090"
    selector = "irregular_requests_total"
    for base, token in ((metrics + "/api/v1/write", "c" * 43), (prometheus + "/api/v1/write", None)):
        for job, values in (
            ("reset", [(-40, 10), (-35, 0), (-29, 2), (-20, 14), (-15, None), (-11, 1), (-8, 3), (0, 19)]),
            ("sparse", [(-40, 40), (-30, 42), (-21, 46), (-10, 62), (-4, 66)]),
            ("one", [(-8, 4)]),
        ):
            points = [(time, 0x7ff0000000000002 if value is None else
                       struct.unpack("<Q", struct.pack("<d", value))[0]) for time, value in values]
            write_series(base, anchor, {"__name__": selector, "job": job}, points, token)
    instant = [
        f"rate({selector}[40s])", f"increase({selector}[40s])",
        f"irate({selector}[20s])", f"resets({selector}[40s])",
        f"sum(rate({selector}[40s]))", f"sum by (job)(increase({selector}[30s]))",
        f'rate({selector}{{job="sparse"}}[1s])',
    ]
    ranges = [f"{name}({selector}[{window}])" for name, window in
              (("rate", "23s"), ("increase", "35s"), ("irate", "11s"), ("resets", "17s"))]
    for is_range, expressions in ((False, instant), (True, ranges)):
        for expression in expressions:
            options = {"range_query": is_range, "start": anchor - 19, "end": anchor, "at": anchor}
            ref_type, reference = canonical(query(prometheus, expression, **options))
            actual_type, actual = canonical(query(metrics, expression, "e" * 43, **options))
            assert actual_type == ref_type and len(actual) == len(reference), (expression, actual, reference)
            for (labels, points), (ref_labels, ref_points) in zip(actual, reference, strict=True):
                assert labels == ref_labels and len(points) == len(ref_points), (expression, actual, reference)
                for (ts, value), (ref_ts, ref_value) in zip(points, ref_points, strict=True):
                    assert ts == ref_ts and math.isclose(float(value), float(ref_value), rel_tol=1e-12,
                                                         abs_tol=1e-12), (expression, value, ref_value)
    return len(instant), len(ranges)


def check_histogram_queries(anchor):
    metrics, prometheus = "http://metrics:9009", "http://prometheus:9090"
    metric = "request_duration_seconds_bucket"
    distributions = {
        "shop": [("0.1", 3), ("0.5", 7), ("1", 9), ("+Inf", 10)],
        "signed": [("-1", 3), ("0", 7), ("1", 9), ("+Inf", 10)],
        "repaired": [("0.1", 6), ("0.5", 4), ("1", 9), ("+Inf", 10)],
        "rounding": [("0.1", 6), ("0.5", 6 - 1e-13), ("1", 9), ("+Inf", 10)],
        "invalid": [("not-a-number", 10), ("0.5", 9), ("+Inf", 10)],
        "duplicates": [("0.50", 3), ("0.5", 5), ("+Inf", 10)],
        "incomplete": [("0.1", 3), ("0.5", 6)],
        "single": [("+Inf", 10)],
        "empty": [("0.1", 0), ("0.5", 0), ("+Inf", 0)],
    }
    for base, token in ((metrics, "c" * 43), (prometheus, None)):
        for job, buckets in distributions.items():
            for bound, count in buckets:
                points = [(seconds, struct.unpack("<Q", struct.pack("<d", count * (seconds + 7)))[0])
                          for seconds in (-6, -4, -2, 0)]
                write_series(base + "/api/v1/write", anchor,
                             {"__name__": metric, "job": job, "le": bound}, points, token)

    shop = f'{metric}{{job="shop"}}'
    instant = [f"histogram_quantile({q}, {metric})" for q in (0, .3, .5, .95, 1, -1, 2, "0/0")]
    instant.extend((f"group by (job) ({metric})", f"group without (le) ({metric})",
                    f"histogram_quantile(.5, sum by(job, le)(rate({shop}[6s])))"))
    ranges = [f"histogram_quantile(.5, sum by(job, le)(rate({shop}[6s])))",
              f"histogram_quantile(.95, {metric})", f"group by(job) ({metric})"]
    for is_range, expressions in ((False, instant), (True, ranges)):
        for expression in expressions:
            options = {"range_query": is_range, "start": anchor - 5, "end": anchor, "at": anchor}
            ref_type, reference = canonical(query(prometheus, expression, **options))
            actual_type, actual = canonical(query(metrics, expression, "e" * 43, **options))
            assert actual_type == ref_type and len(actual) == len(reference), (expression, actual, reference)
            for (labels, points), (ref_labels, ref_points) in zip(actual, reference, strict=True):
                assert labels == ref_labels and len(points) == len(ref_points), (expression, actual, reference)
                for (ts, value), (ref_ts, ref_value) in zip(points, ref_points, strict=True):
                    assert ts == ref_ts and (value == ref_value or math.isclose(float(value), float(ref_value),
                        rel_tol=1e-12, abs_tol=1e-12)), (expression, labels, value, ref_value)
    for expression, annotation in ((f'histogram_quantile(.5, {metric}{{job="invalid"}})', "warnings"),
                                   (f'histogram_quantile(.5, {metric}{{job="repaired"}})', "infos"),
                                   (f'histogram_quantile(-1, {shop})', "warnings")):
        params = urlencode({"query": expression, "time": anchor})
        for base, token in ((metrics, "e" * 43), (prometheus, None)):
            status, data = http(base + "/api/v1/query?" + params, token)
            assert status == 200 and len(data[annotation]) == 1, data
    grafana_query = f"histogram_quantile(.95, sum by (le, job)(rate({shop}[30s])))"
    for tenant, expected in (("alpha", [1]), ("beta", [])):
        assert frames("artemis-" + tenant, grafana_query, instant=True) == expected
    return len(instant), len(ranges)


def check_ranking(anchor):
    for base, token in (("http://metrics:9009", "c" * 43), ("http://prometheus:9090", None)):
        for instance, old, new in [
            ("a", 3.0, 9.0), ("b", 8.0, 1.0), ("c", float("nan"), float("nan")),
            ("d", float("inf"), float("inf")), ("e", -float("inf"), -float("inf")),
        ]:
            points = [(offset, struct.unpack("<Q", struct.pack("<d", value))[0])
                      for offset, value in ((-5, old), (-2, new), (0, new))]
            write_series(base + "/api/v1/write", anchor,
                         {"__name__": "rank_gauge", "instance": instance}, points, token)
    instant = [
        "topk(2, join_used)", "bottomk(2, join_used)",
        "topk by(job)(1, join_used)", "bottomk without(instance, zone)(1, join_used)",
        "topk(0, join_used)", "bottomk(-2, join_used)",
        "topk(2.9, join_used)", "bottomk(1000000, join_used)",
        "topk(scalar(vector(2)), join_used)",
        "topk(2, join_missing)", "bottomk(-1/0, join_used)",
        "topk(3, rank_gauge)", "bottomk(3, rank_gauge)",
        "topk(5, rank_gauge)", "bottomk(5, rank_gauge)",
        "sum(topk by(job)(1, join_used))",
    ]
    ranges = ["topk(2, rank_gauge)", "bottomk(2, rank_gauge)", "topk by(job)(1, join_used)"]
    for is_range, expressions in ((False, instant), (True, ranges)):
        for expression in expressions:
            options = {"range_query": is_range, "start": anchor - 5, "end": anchor, "at": anchor}
            actual = query("http://metrics:9009", expression, "e" * 43, **options)
            reference = query("http://prometheus:9090", expression, **options)
            assert canonical(actual) == canonical(reference), (expression, actual, reference)
            if not is_range and expression in ("topk(2, join_used)", "bottomk(2, join_used)",
                                               "topk(5, rank_gauge)", "bottomk(5, rank_gauge)"):
                assert actual == reference, (expression, actual, reference)
    for expression in ("topk(0/0, join_used)", "bottomk(1/0, join_used)", "topk(1e30, join_used)"):
        for base, token in (("http://metrics:9009", "e" * 43), ("http://prometheus:9090", None)):
            code, body = http(base + "/api/v1/query?" + urlencode({"query": expression, "time": anchor}), token)
            assert code == 422 and body["status"] == "error", (expression, code, body)
    assert sorted(frames("artemis-alpha", "topk(2, join_used)", instant=True)) == [42, 60]
    assert frames("artemis-beta", "topk(2, join_used)", instant=True) == []
    return len(instant), len(ranges)


def check_time_modifiers(anchor):
    selector = "irregular_requests_total"
    instant = [
        f"{selector} offset 10s",
        f"{selector} offset -10s",
        f"{selector} offset -10",
        f"{selector} @ {anchor - 20}",
        f"{selector} @ {anchor - 20}.5",
        f"{selector} @ start()",
        f"{selector} @ end()",
        f"{selector} @ {anchor} offset 10s",
        f"{selector} offset 10s @ {anchor}",
        f"{selector}[20s] offset 10s",
        f"{selector}[20s] @ {anchor - 10}",
        f"resets({selector}[40s] offset 10s)",
        f"rate({selector}[40s] @ {anchor - 10})",
        f"last_over_time({selector}[20s] @ {anchor - 10} offset -5s)",
        f"{selector} / ({selector} offset 10s)",
        f"{selector} @ -1",
    ]
    ranges = [
        f"{selector} offset 10s", f"{selector} offset -5s",
        f"{selector} @ {anchor - 10}",
        f"{selector} @ start()", f"{selector} @ end()",
        f"{selector} @ end() offset 10s",
        f"{selector} offset -5s @ start()",
        f"resets({selector}[30s] offset 10s)",
        f"rate({selector}[30s] @ start())",
        f"last_over_time({selector}[20s] @ end() offset 10s)",
        f"{selector} / ({selector} @ start())",
    ]
    for is_range, expressions in ((False, instant), (True, ranges)):
        for expression in expressions:
            options = {"range_query": is_range, "start": anchor - 19, "end": anchor, "at": anchor}
            actual_type, actual = canonical(query("http://metrics:9009", expression, "e" * 43, **options))
            ref_type, reference = canonical(query("http://prometheus:9090", expression, **options))
            assert actual_type == ref_type and len(actual) == len(reference), (expression, actual, reference)
            for (labels, points), (ref_labels, ref_points) in zip(actual, reference, strict=True):
                assert labels == ref_labels and len(points) == len(ref_points), (expression, actual, reference)
                for (ts, value), (ref_ts, ref_value) in zip(points, ref_points, strict=True):
                    assert ts == ref_ts and (value == ref_value or
                        math.isclose(float(value), float(ref_value), rel_tol=1e-12, abs_tol=1e-12)
                    ), (expression, value, ref_value)
    assert frames("artemis-alpha", "reference_gauge / (reference_gauge @ end())", instant=True) == [1, 1]
    assert frames("artemis-beta", "reference_gauge @ start()", instant=True) == []
    return len(instant), len(ranges)


def check_binary_queries(anchor):
    metrics, prometheus = "http://metrics:9009", "http://prometheus:9090"
    rows = [
        ("join_used", {"job": "api", "instance": "one", "zone": "old"}, 12, 24),
        ("join_used", {"job": "api", "instance": "two"}, 30, 60),
        ("join_used", {"job": "worker", "instance": "three", "zone": "old"}, 21, 42),
        ("join_used", {"job": "orphan", "instance": "four"}, 4, 8),
        ("join_capacity", {"job": "api", "zone": "east"}, 60, 60),
        ("join_capacity", {"job": "worker"}, 84, 84),
        ("join_capacity", {"job": "db", "zone": "west"}, 100, 100),
        ("join_instance", {"job": "api", "instance": "one", "zone": "old"}, 4, 8),
        ("join_instance", {"job": "api", "instance": "two"}, 6, 12),
        ("join_duplicate", {"job": "api", "instance": "one", "zone": "new"}, 1, 1),
    ]
    for base, token in ((metrics, "c" * 43), (prometheus, None)):
        for name, labels, old, new in rows:
            points = [(offset, struct.unpack("<Q", struct.pack("<d", value))[0])
                      for offset, value in ((-5, old), (-2, new), (0, new))]
            write_series(base + "/api/v1/write", anchor, {"__name__": name, **labels}, points, token)
    ratio = "join_used / on(job) group_left(zone) join_capacity"
    reverse = "join_capacity / on(job) group_right(zone) join_used"
    instant = [
        "join_used / join_instance",
        "join_used / ignoring(zone) join_instance",
        "join_used / on(instance) join_instance",
        "join_used / on(__name__, instance) join_instance",
        ratio,
        reverse,
        "join_capacity > on(job) group_right(zone) join_used",
        "join_used == bool on(job) group_left(zone) join_capacity",
        "join_used != join_instance",
        "join_used > on(instance) join_instance",
        "join_used <= ignoring(zone) join_instance",
        "join_used > 40",
        "40 < join_used",
        "join_used >= bool 40",
        "2 == bool 1",
        "2 != bool 1",
        "join_used and on(job) join_capacity",
        "join_used unless on(job) join_capacity",
        "join_used or on(job) join_capacity",
        "join_used or join_instance",
        "join_used or on() vector(0)",
        "join_missing or on() vector(0)",
        "join_used atan2 (join_instance * 0)",
        "join_used{instance='four'} / on(job) join_capacity",
    ]
    ranges = [ratio, reverse, "join_used > bool 40", "join_used or on(job) join_capacity"]
    for is_range, expressions in ((False, instant), (True, ranges)):
        for expression in expressions:
            options = {"range_query": is_range, "start": anchor - 5, "end": anchor, "at": anchor}
            actual = canonical(query(metrics, expression, "e" * 43, **options))
            reference = canonical(query(prometheus, expression, **options))
            assert actual == reference, (expression, actual, reference)
    errors = [
        "join_used / on(job) join_capacity",
        "join_capacity / on(job) join_used",
        "join_used / on(job) group_left(zone) (join_capacity or join_duplicate)",
        "(join_used or join_duplicate) / on(job) group_left(zone) join_capacity",
        "((join_used or join_duplicate) * 1) < on(job) group_left(zone) (join_capacity * 0)",
    ]
    for expression in errors:
        params = urlencode({"query": expression, "time": anchor})
        for base, token in ((metrics, "e" * 43), (prometheus, None)):
            code, body = http(base + "/api/v1/query?" + params, token)
            assert code == 422 and body["status"] == "error", (base, expression, code, body)
    assert sorted(frames("artemis-alpha", ratio, instant=True)) == [0.4, 0.5, 1.0]
    assert frames("artemis-beta", ratio, instant=True) == []
    return len(instant), len(ranges), len(errors)


def sdk_export(tenant, client_token, value):
    reader = InMemoryMetricReader()
    provider = MeterProvider(metric_readers=[reader], views=[View(
        instrument_name="sdk_latency_ms", aggregation=ExplicitBucketHistogramAggregation([0, 10, 50]),
    )], resource=Resource({"service.name": "sdk-" + tenant, "service.instance.id": tenant + "-1"}))
    meter = provider.get_meter("artemis.integration", "0.1")
    meter.create_gauge("sdk_gauge", unit="1", description="SDK gauge").set(value, {"region": "ap"})
    meter.create_counter("sdk_requests", unit="1").add(7, {"region": "ap"})
    histogram = meter.create_histogram("sdk_latency_ms", unit="ms")
    for measurement in ((3, 9, 20) if tenant == "alpha" else (20, 30, 40)):
        histogram.record(measurement, {"region": "ap"})
    exporter = OTLPMetricExporter(endpoint="http://gateway:4318/v1/metrics", headers={"Authorization": "Bearer " + client_token}, timeout=5)
    assert exporter.export(reader.get_metrics_data()) == MetricExportResult.SUCCESS
    exporter.shutdown()
    provider.shutdown()


def check_sdk_histograms():
    anchor = int(time.time()) + 1
    comparisons = 0
    for tenant, key, buckets, total, minimum, maximum in [
        ("alpha", "e", [0, 2, 3, 3], 32, 3, 20),
        ("beta", "f", [0, 0, 3, 3], 90, 20, 40),
    ]:
        samples = [("bucket", value, boundary) for boundary, value in zip(["0", "10", "50", "+Inf"], buckets)]
        samples.extend([(suffix, value, None) for suffix, value in [
            ("count", 3), ("sum", total), ("min", minimum), ("max", maximum),
        ]])
        for suffix, value, boundary in samples:
            labels = {"__name__": "sdk_latency_ms_" + suffix, "resource_service_name": "sdk-" + tenant}
            if boundary is not None:
                labels["le"] = boundary
            bits, = struct.unpack("<Q", struct.pack("<d", value))
            write_series("http://prometheus:9090/api/v1/write", anchor, labels, [(0, bits)])
        selector = '{resource_service_name="sdk-' + tenant + '"}'
        expressions = ["sum(sdk_latency_ms_" + suffix + selector + ")" for suffix in ("count", "sum", "min", "max")]
        expressions.extend([
            "sum by(le)(sdk_latency_ms_bucket" + selector + ")",
            "histogram_quantile(0.5, sum by(le)(sdk_latency_ms_bucket" + selector + "))",
        ])
        for expression in expressions:
            expected = canonical(query("http://prometheus:9090", expression, at=anchor))
            actual = canonical(query("http://metrics:9009", expression, key * 43, at=anchor))
            assert actual == expected, (expression, actual, expected)
            comparisons += 1
    return comparisons


def grafana(path, data=None):
    authorization = "Basic " + base64.b64encode(b"validation:local-ephemeral-test-only").decode()
    return http("http://grafana:3000" + path, data=data, headers={"Authorization": authorization})


def frames(uid, expression, instant=False):
    now = int(time.time() * 1000)
    status, response = grafana("/api/ds/query", {"from": str(now - 5000), "to": str(now), "queries": [{"refId": "A", "datasource": {"type": "prometheus", "uid": uid}, "expr": expression, "range": not instant, "instant": instant, "format": "time_series", "intervalMs": 1000, "maxDataPoints": 100}]})
    assert status == 200, (status, response)
    result = response["results"]["A"]
    assert not result.get("error"), result
    numbers = []
    for frame in result.get("frames", []):
        for field, values in zip(frame["schema"]["fields"], frame["data"]["values"]):
            if field["type"] == "number":
                numbers.extend(value for value in values if value is not None)
    return numbers


def main():
    wait(lambda: http("http://prometheus:9090/-/ready")[0] == 200, "Prometheus readiness")
    wait(lambda: grafana("/api/health")[0] == 200, "Grafana readiness")
    sdk_export("alpha", "a" * 43, 42)
    sdk_export("beta", "b" * 43, 84)
    for tenant, read_key, value in [("alpha", "e", "42"), ("beta", "f", "84")]:
        data = query("http://metrics:9009", "sdk_gauge", read_key * 43)
        assert len(data["result"]) == 1, data
        row = data["result"][0]
        assert row["value"][1] == value, row
        assert row["metric"]["resource_service_name"] == "sdk-" + tenant
        assert row["metric"]["otel_scope_name"] == "artemis.integration"
    assert http("http://metrics:9009/api/v1/query?query=1", "a" * 43)[0] == 401
    assert http("http://metrics:9009/api/v1/query?query=1", "c" * 43)[0] == 403
    assert http("http://metrics:9009/api/v1/query?query=1", "e" * 43, headers={"X-Scope-OrgID": "beta"})[0] == 403
    wait(lambda: len(query("http://metrics:9009", "reference_gauge", "e" * 43)["result"]) == 2, "Prometheus remote write")
    wait(lambda: len(query("http://prometheus:9090", "reference_gauge[10s]")["result"][0]["values"]) >= 6, "reference sample window")
    anchor = int(time.time()) - 2
    assert len(query("http://prometheus:9090", "reference_gauge", at=anchor)["result"]) == 2
    expressions = ["1+1", "2+3*4", "reference_gauge", 'reference_gauge{region="ap"}', 'reference_gauge{region!="ap"}', 'reference_gauge{region=~"ap|eu"}', 'reference_gauge{region=~"p"}', 'reference_gauge{missing=""}', "sum(reference_gauge)", "avg(reference_gauge)", "count(reference_gauge)", "min(reference_gauge)", "max(reference_gauge)", "sum by(region)(reference_gauge)", "sum without(region)(reference_gauge)", "reference_gauge / 2", "reference_gauge[5s]", "last_over_time(reference_gauge[5s])", "count_over_time(reference_gauge[5s])", "sum_over_time(reference_gauge[5s])", "avg_over_time(reference_gauge[5s])", "scalar(sum(reference_gauge))"]
    for expression in expressions:
        reference = canonical(query("http://prometheus:9090", expression, at=anchor))
        wait(lambda: canonical(query("http://metrics:9009", expression, "e" * 43, at=anchor)) == reference, "reference query " + expression, seconds=15)
    for expression in ["reference_gauge", "sum(reference_gauge)", "sum_over_time(reference_gauge[5s])"]:
        reference = canonical(query("http://prometheus:9090", expression, range_query=True, start=anchor - 3, end=anchor))
        wait(lambda: canonical(query("http://metrics:9009", expression, "e" * 43, range_query=True, start=anchor - 3, end=anchor)) == reference, "range query " + expression, seconds=15)
    assert query("http://metrics:9009", "reference_gauge", "f" * 43)["result"] == []
    for uid in ["artemis-alpha", "artemis-beta"]:
        status, source = grafana("/api/datasources/uid/" + uid)
        assert status == 200 and source["type"] == "prometheus", source
        assert source["secureJsonFields"]["httpHeaderValue1"] is True
        status, health = grafana("/api/datasources/uid/" + uid + "/health")
        assert status == 200 and health["status"] == "OK", (status, health)
    numbers = frames("artemis-alpha", "sum(reference_gauge)")
    assert numbers and all(value == 18 for value in numbers), numbers
    assert frames("artemis-beta", "sum(reference_gauge)") == []
    assert frames("artemis-alpha", "sdk_gauge", instant=True) == [42]
    assert frames("artemis-beta", "sdk_gauge", instant=True) == [84]
    latency = "histogram_quantile(0.5, sdk_latency_ms_bucket)"
    assert frames("artemis-alpha", latency, instant=True) == [7.5]
    assert frames("artemis-beta", latency, instant=True) == [30]
    assert frames("artemis-alpha", "sdk_latency_ms_count", instant=True) == [3]
    assert frames("artemis-beta", "sdk_latency_ms_sum", instant=True) == [90]
    assert frames("artemis-alpha", "sum(rate(reference_counter_total[$__rate_interval]))")
    assert not frames("artemis-beta", "sum(rate(reference_counter_total[$__rate_interval]))")
    counter_instant, counter_range = check_counter_queries(anchor)
    histogram_instant, histogram_range = check_histogram_queries(anchor)
    binary_instant, binary_range, binary_errors = check_binary_queries(anchor)
    time_instant, time_range = check_time_modifiers(anchor)
    rank_instant, rank_range = check_ranking(anchor)
    sdk_histogram_comparisons = check_sdk_histograms()
    print(json.dumps({"sdk_histogram_reference_queries": sdk_histogram_comparisons,
                      "sdk_histogram_grafana_frames": 4, "sdk_histogram_tenants": 2}))
    print(json.dumps({"prometheus": "3.15.1", "grafana": "13.3.0", "otel_sdk": "1.45.2", "instant_reference_expressions": len(expressions) + counter_instant + histogram_instant + binary_instant + time_instant + rank_instant, "range_reference_expressions": 3 + counter_range + histogram_range + binary_range + time_range + rank_range, "counter_reference_expressions": counter_instant + counter_range, "histogram_and_group_reference_expressions": histogram_instant + histogram_range, "binary_reference_expressions": binary_instant + binary_range, "binary_reference_errors": binary_errors, "grafana_binary_frames": True, "time_modifier_expressions": time_instant + time_range, "grafana_time_modifier_frames": True, "ranking_expressions": rank_instant + rank_range, "ranking_error_cases": 3, "grafana_ranking_frames": True, "actual_remote_write": True, "sdk_gateway_backend_tenants": 2, "grafana_datasource_health": 2, "grafana_backend_frames": True, "grafana_counter_frames": True, "grafana_histogram_frames": True, "tenant_isolation": True}))


if __name__ == "__main__":
    main()
