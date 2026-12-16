#!/usr/bin/env python3
"""Official SDK -> authenticated gateway -> two independently routed Collectors."""

import json
import time
import urllib.error
import urllib.request

from opentelemetry.exporter.otlp.proto.http.metric_exporter import OTLPMetricExporter
from opentelemetry.sdk.metrics import MeterProvider
from opentelemetry.sdk.metrics.export import PeriodicExportingMetricReader
from opentelemetry.sdk.resources import Resource

TOKENS = {"a": "a" * 43, "b": "b" * 43}


def post(token=None, path="/v1/metrics", headers=None):
    values = {"Content-Type": "application/x-protobuf"}
    if token:
        values["Authorization"] = "Bearer " + token
    values.update(headers or {})
    request = urllib.request.Request("http://gateway:4318" + path, data=b"", headers=values)
    try:
        with urllib.request.urlopen(request, timeout=5) as response:
            return response.status
    except urllib.error.HTTPError as error:
        return error.code


def get(url):
    with urllib.request.urlopen(url, timeout=5) as response:
        return response.read()


def main():
    assert json.loads(get("http://gateway:8081/healthz"))["service"] == "artemis-gateway"
    assert post() == 401
    assert post("invalid") == 401
    assert post(TOKENS["a"], headers={"X-Scope-OrgID": "b"}) == 403
    assert post(TOKENS["a"], "/v1/traces") == 403
    assert post(TOKENS["a"], "/metrics") == 403
    providers = []
    for tenant, value in [("a", 11), ("b", 22)]:
        exporter = OTLPMetricExporter(endpoint="http://gateway:4318/v1/metrics", headers={"authorization": "Bearer " + TOKENS[tenant]}, timeout=5)
        reader = PeriodicExportingMetricReader(exporter, export_interval_millis=60_000)
        provider = MeterProvider(metric_readers=[reader], resource=Resource.create({"service.name": "gateway-sdk-" + tenant}))
        counter = provider.get_meter("artemis.gateway.compatibility").create_counter("tenant_requests")
        counter.add(value, {"request_tenant": "untrusted-payload-label"})
        assert provider.force_flush(timeout_millis=5000)
        providers.append(provider)
    assert post(TOKENS["b"]) == 429
    assert post(TOKENS["a"]) == 200
    deadline = time.monotonic() + 15
    records = []
    while time.monotonic() < deadline:
        records = json.loads(get("http://fixture:9090/state"))
        if len(records) >= 2:
            break
        time.sleep(0.05)
    for tenant, value in [("a", 11), ("b", 22)]:
        matched = [record for record in records if record["resource"].get("service.name") == "gateway-sdk-" + tenant]
        assert matched and all(record["route_tenant"] == tenant and record["value"] == value for record in matched), records
    diagnostics = get("http://gateway:8081/metrics").decode()
    assert 'artemis_gateway_admitted_requests_total{tenant="a"}' in diagnostics
    assert 'artemis_gateway_rate_limited_requests_total{tenant="b"} 1' in diagnostics
    for provider in providers:
        provider.shutdown(timeout_millis=5000)
    print(json.dumps({"status": "passed", "sdk_version": "1.45.2", "collector_version": "0.164.0", "checks": ["official SDK exports with bearer credentials", "separate credential-derived upstream routes", "wrong/missing credentials", "tenant-header spoof rejected", "unauthorized signal/admin routes rejected", "per-tenant rate limit with another tenant unaffected", "independently captured upstream payloads"]}, indent=2))


if __name__ == "__main__":
    main()
