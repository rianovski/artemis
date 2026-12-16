#!/usr/bin/env python3
"""Verify SDK -> Artemis -> upstream Collector -> official-protobuf capture."""

import gzip
import http.client
import json
import time
import urllib.error
import urllib.request

from opentelemetry.exporter.otlp.proto.http.metric_exporter import OTLPMetricExporter
from opentelemetry.proto.collector.metrics.v1.metrics_service_pb2 import ExportMetricsServiceRequest
from opentelemetry.sdk.metrics import MeterProvider
from opentelemetry.sdk.metrics.export import PeriodicExportingMetricReader
from opentelemetry.sdk.resources import Resource
from opentelemetry.metrics import Observation


def get(url):
    with urllib.request.urlopen(url, timeout=5) as response:
        return response.read()


def post(body, content_type="application/x-protobuf", encoding=None):
    headers = {"Content-Type": content_type}
    if encoding:
        headers["Content-Encoding"] = encoding
    request = urllib.request.Request("http://agent:8080/v1/metrics", data=body, headers=headers)
    try:
        with urllib.request.urlopen(request, timeout=5) as response:
            return response.status, response.read()
    except urllib.error.HTTPError as error:
        return error.code, error.read()


def main():
    health = json.loads(get("http://agent:8080/healthz"))
    assert health["milestone"] == "phase-1" and health["telemetry_enabled"] is True
    exporter = OTLPMetricExporter(endpoint="http://agent:8080/v1/metrics", timeout=5)
    reader = PeriodicExportingMetricReader(exporter, export_interval_millis=60_000)
    provider = MeterProvider(metric_readers=[reader], resource=Resource.create({"service.name": "artemis-sdk-test"}))
    meter = provider.get_meter("artemis.compatibility")
    counter = meter.create_counter("sdk_requests", unit="1")
    counter.add(11, {"route": "/metrics-test"})
    meter.create_observable_gauge("sdk_temperature", callbacks=[lambda _options: [Observation(31.25, {"room": "lab"})]])
    assert provider.force_flush(timeout_millis=5000)

    assert post(b"", content_type="application/json")[0] == 415
    assert post(b"\xff")[0] == 400
    assert post(b"x" * 262_145)[0] == 413
    assert post(gzip.compress(b"x" * 262_145), encoding="gzip")[0] == 413
    assert post(gzip.compress(ExportMetricsServiceRequest().SerializeToString()), encoding="gzip")[0] == 200
    compressed_request = ExportMetricsServiceRequest()
    compressed_metric = compressed_request.resource_metrics.add().scope_metrics.add().metrics.add()
    compressed_metric.name = "gzip_gauge"
    compressed_point = compressed_metric.gauge.data_points.add()
    compressed_point.time_unix_nano = 1_700_000_000_000_000_000
    compressed_point.as_int = 9
    assert post(gzip.compress(compressed_request.SerializeToString()), encoding="gzip")[0] == 200
    slow = http.client.HTTPConnection("agent", 8080, timeout=5)
    try:
        slow.putrequest("POST", "/v1/metrics")
        slow.putheader("Content-Type", "application/x-protobuf")
        slow.putheader("Content-Length", "2")
        slow.endheaders()
        slow.send(b"\x0a")
        assert slow.getresponse().status == 408
    finally:
        slow.close()
    histogram = ExportMetricsServiceRequest()
    metric = histogram.resource_metrics.add().scope_metrics.add().metrics.add()
    metric.name = "unsupported_histogram"
    point = metric.histogram.data_points.add()
    point.time_unix_nano = 1_700_000_000_000_000_000
    point.count = 1
    assert post(histogram.SerializeToString())[0] == 400

    deadline = time.monotonic() + 20
    captured = []
    required = {"fixture_temperature", "fixture_requests_total", "sdk_requests", "sdk_temperature", "gzip_gauge"}
    while time.monotonic() < deadline:
        captured = json.loads(get("http://fixture:9090/state"))
        if required <= {record["name"] for record in captured}:
            break
        time.sleep(0.1)
    assert required <= {record["name"] for record in captured}, captured
    assert all(record["name"] != "discarded_metric" for record in captured)
    temperature = next(record for record in captured if record["name"] == "fixture_temperature")
    assert temperature["value"] == 23.5
    assert temperature["timestamp_ns"] == 1_700_000_000_000_000_000
    assert temperature["labels"]["job"] == "fixture" and temperature["labels"]["rack"] == "a"
    assert temperature["labels"]["scrape_rack"] == "rack-a"
    count = next(record for record in captured if record["name"] == "fixture_requests_total")
    assert count["kind"] == "sum" and count["temporality"] == 2 and count["monotonic"] is True and count["value"] == 7
    sdk_count = next(record for record in captured if record["name"] == "sdk_requests")
    assert sdk_count["value"] == 11 and sdk_count["resource"]["service.name"] == "artemis-sdk-test"
    assert sdk_count["scope"] == "artemis.compatibility" and sdk_count["labels"]["route"] == "/metrics-test"
    sdk_gauge = next(record for record in captured if record["name"] == "sdk_temperature")
    assert sdk_gauge["value"] == 31.25 and sdk_gauge["kind"] == "gauge"
    assert next(record for record in captured if record["name"] == "gzip_gauge")["value"] == 9
    own_metrics = get("http://agent:8080/metrics").decode()
    assert "artemis_filtered_samples_total " in own_metrics
    assert "artemis_exported_samples_total " in own_metrics
    provider.shutdown(timeout_millis=5000)
    print(json.dumps({"status": "passed", "collector_version": "0.164.0", "python_sdk_version": "1.45.2", "checked_metric_names": sorted(required), "checks": ["scrape gauge/counter/timestamp/labels", "SDK gauge/counter/resource/scope", "name filtering", "malformed/oversized/unsupported ingress", "gzip expansion bound", "self metrics"]}, indent=2))


if __name__ == "__main__":
    main()
