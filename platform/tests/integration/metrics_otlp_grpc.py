#!/usr/bin/env python3
"""Exercise shared OTLP listeners and durable metrics through the real SDK."""

from contextlib import contextmanager
import hashlib
import json
from pathlib import Path
import secrets
import socket
import sys
import tempfile
import time
from urllib.parse import urlencode

import grpc
from opentelemetry.exporter.otlp.proto.grpc.metric_exporter import OTLPMetricExporter
from opentelemetry.proto.collector.metrics.v1.metrics_service_pb2 import ExportMetricsServiceRequest
from opentelemetry.proto.collector.metrics.v1.metrics_service_pb2_grpc import MetricsServiceStub
from opentelemetry.proto.collector.trace.v1.trace_service_pb2 import ExportTraceServiceRequest
from opentelemetry.proto.collector.trace.v1.trace_service_pb2_grpc import TraceServiceStub
from opentelemetry.sdk.metrics import MeterProvider
from opentelemetry.sdk.metrics.export import InMemoryMetricReader, MetricExportResult
from opentelemetry.sdk.metrics.view import ExplicitBucketHistogramAggregation, View
from opentelemetry.sdk.resources import Resource

from agent_log_spool import kill
from agent_metrics_spool import metric
from agent_traces import certs, service, wait
from metrics_smoke import port, request


def verifier(token):
    return hashlib.sha256(token.encode()).hexdigest()


def auth(token):
    return (("authorization", "Bearer " + token),)


def gauge(name, value=42):
    batch = ExportMetricsServiceRequest()
    gauge = batch.resource_metrics.add().scope_metrics.add().metrics.add(name=name)
    gauge.gauge.data_points.add(time_unix_nano=time.time_ns(), as_int=value)
    return batch


def expect_status(stub, code, batch, metadata=(), compression=None):
    try:
        stub.Export(batch, metadata=metadata, compression=compression, timeout=2)
    except grpc.RpcError as error:
        assert error.code() == code, (error.code(), error.details())
        return
    raise AssertionError(f"expected {code}")


@contextmanager
def stalled_http(number, token=None):
    authorization = f"Authorization: Bearer {token}\r\n" if token else ""
    with socket.create_connection(("127.0.0.1", number), timeout=3) as conn:
        conn.sendall(
            ("POST /v1/metrics HTTP/1.1\r\nHost: localhost\r\n"
             "Content-Type: application/x-protobuf\r\nContent-Length: 2\r\n"
             f"{authorization}Expect: 100-continue\r\nConnection: close\r\n\r\n").encode()
        )
        assert b" 100 " in conn.recv(4096)
        conn.sendall(b"\x0a")
        yield conn


def sdk_export(number):
    reader = InMemoryMetricReader()
    provider = MeterProvider(metric_readers=[reader], views=[View(
        instrument_name="sdk_grpc_latency_ms", aggregation=ExplicitBucketHistogramAggregation([0, 10, 50]),
    )], resource=Resource({
        "service.name": "grpc-sdk",
    }))
    exporter = OTLPMetricExporter(endpoint=f"127.0.0.1:{number}", insecure=True,
                                  compression=grpc.Compression.Gzip, timeout=2)
    try:
        meter = provider.get_meter("artemis.grpc.validation")
        meter.create_gauge("sdk_grpc_temperature").set(21, {"room": "lab"})
        meter.create_counter("sdk_grpc_calls", unit="1").add(7, {"route": "/fixture"})
        histogram = meter.create_histogram("sdk_grpc_latency_ms", unit="ms")
        for value in (3, 9, 20):
            histogram.record(value, {"route": "/fixture"})
        assert exporter.export(reader.get_metrics_data()) == MetricExportResult.SUCCESS
    finally:
        exporter.shutdown()
        provider.shutdown()


def direct_backend(number, grpc_port, alpha_writer, alpha_reader, beta_key, oversized, histogram):
    with grpc.insecure_channel(f"127.0.0.1:{grpc_port}") as channel:
        grpc.channel_ready_future(channel).result(timeout=3)
        stub = MetricsServiceStub(channel)
        alpha = gauge("direct_grpc", 17)
        expect_status(stub, grpc.StatusCode.UNAUTHENTICATED, alpha)
        expect_status(stub, grpc.StatusCode.UNAUTHENTICATED, oversized,
                      compression=grpc.Compression.Gzip)
        expect_status(stub, grpc.StatusCode.UNAUTHENTICATED, alpha, auth("x" * 32))
        expect_status(stub, grpc.StatusCode.UNAUTHENTICATED, alpha, auth(alpha_writer) * 2)
        expect_status(stub, grpc.StatusCode.PERMISSION_DENIED, alpha, auth(alpha_reader))
        for header in ("x-artemis-tenant", "x-scope-orgid"):
            expect_status(stub, grpc.StatusCode.PERMISSION_DENIED, alpha,
                          auth(alpha_writer) + ((header, "beta"),))
        expect_status(stub, grpc.StatusCode.RESOURCE_EXHAUSTED, oversized,
                      auth(alpha_writer), grpc.Compression.Gzip)
        expect_status(stub, grpc.StatusCode.INVALID_ARGUMENT, histogram, auth(alpha_writer))
        with stalled_http(number, alpha_writer) as stalled:
            expect_status(stub, grpc.StatusCode.RESOURCE_EXHAUSTED,
                          ExportMetricsServiceRequest(), auth(alpha_writer))
            response = stub.Export(gauge("direct_grpc", 29), metadata=auth(beta_key), timeout=2)
            assert not response.HasField("partial_success")
            assert b" 408 " in stalled.recv(4096)
        metadata = auth(alpha_writer) + (("x-scope-orgid", "alpha"),)
        for compression in (grpc.Compression.Gzip, grpc.Compression.NoCompression):
            response = stub.Export(alpha, metadata=metadata, compression=compression, timeout=2)
            assert not response.HasField("partial_success")


def run(binaries, root):
    ports = set()
    while len(ports) < 7:
        ports.add(port())
    agent, agent_grpc, gateway, gateway_admin, data, admin, metrics_grpc = sorted(ports)
    client, alpha_writer, alpha_reader, beta_key = (secrets.token_urlsafe(32) for _ in range(4))
    certs(root, "localhost")
    backend_config = f'''bind = "127.0.0.1:{data}"
grpc_bind = "127.0.0.1:{metrics_grpc}"
admin_bind = "127.0.0.1:{admin}"
data_dir = {json.dumps(str(root / "metrics"))}
max_inflight_requests = 2
max_tenant_requests = 1
body_timeout_ms = 700
[limits]
max_batch_bytes = 32768
[[credentials]]
tenant = "alpha"
token_sha256 = "{verifier(alpha_writer)}"
access = "write"
[[credentials]]
tenant = "alpha"
token_sha256 = "{verifier(alpha_reader)}"
access = "read"
[[credentials]]
tenant = "beta"
token_sha256 = "{verifier(beta_key)}"
access = "read_write"
'''
    gateway_config = f'''bind = "127.0.0.1:{gateway}"
admin_bind = "127.0.0.1:{gateway_admin}"
[tls]
cert_file = {json.dumps(str(root / "tls.crt"))}
key_file = {json.dumps(str(root / "tls.key"))}
[[tenants]]
id = "alpha"
token_sha256 = "{verifier(client)}"
upstream_token_env = "ARTEMIS_GRPC_FIXTURE_WRITER"
[tenants.routes]
"/v1/metrics" = "http://127.0.0.1:{data}/v1/metrics"
'''
    agent_config = f'''[server]
bind = "127.0.0.1:{agent}"
[metrics]
grpc_bind = "127.0.0.1:{agent_grpc}"
exporter_url = "https://localhost:{gateway}/v1/metrics"
exporter_token_env = "ARTEMIS_GRPC_FIXTURE_CLIENT"
exporter_ca_file = {json.dumps(str(root / "ca.crt"))}
spool_dir = {json.dumps(str(root / "spool"))}
[metrics.limits]
max_request_bytes = 4096
max_inflight_requests = 1
request_timeout_ms = 700
export_attempts = 1
[[metrics.process]]
name = "sdk_grpc_temperature"
rename_to = "processed_temperature"
scale = 2.0
[[metrics.process]]
name = "sdk_grpc_latency_ms"
rename_to = "sdk_grpc_latency_seconds"
unit = "s"
scale = 0.001
[traces]
grpc_bind = "127.0.0.1:{agent_grpc}"
exporter_url = "http://127.0.0.1:{gateway}/v1/traces"
[traces.limits]
request_timeout_ms = 1500
'''
    oversized = gauge("large")
    oversized.resource_metrics[0].scope_metrics[0].metrics[0].description = "x" * 65536
    histogram = gauge("invalid_batch_gauge", 1)
    bad = histogram.resource_metrics[0].scope_metrics[0].metrics.add(name="histogram")
    bad.histogram.aggregation_temporality = 2
    bad.histogram.data_points.add(count=1, time_unix_nano=time.time_ns(),
                                  bucket_counts=[1, 1], explicit_bounds=[10])
    agent_env = {"ARTEMIS_GRPC_FIXTURE_CLIENT": client}

    def query(name, token):
        status, body = request(data, "/api/v1/query?" + urlencode({"query": name}), token)
        assert status == 200, body
        return json.loads(body)["data"]["result"]

    def verify_queries():
        assert not query("invalid_batch_gauge", alpha_reader)
        assert [float(row["value"][1]) for row in query("direct_grpc", alpha_reader)] == [17]
        assert [float(row["value"][1]) for row in query("direct_grpc", beta_key)] == [29]
        assert not query("processed_temperature", beta_key)
        assert not query("sdk_grpc_temperature", alpha_reader)
        point, = query("processed_temperature", alpha_reader)
        assert float(point["value"][1]) == 42
        assert point["metric"]["room"] == "lab"
        assert point["metric"]["resource_service_name"] == "grpc-sdk"
        counter, = query("sdk_grpc_calls", alpha_reader)
        assert float(counter["value"][1]) == 7
        assert counter["metric"]["otel_kind"] == "cumulative_counter"
        assert counter["metric"]["route"] == "/fixture"
        for suffix, expected in [("count", 3), ("sum", 0.032), ("min", 0.003), ("max", 0.02)]:
            result, = query("sdk_grpc_latency_seconds_" + suffix, alpha_reader)
            assert abs(float(result["value"][1]) - expected) < 1e-12, result
        buckets = query("sdk_grpc_latency_seconds_bucket", alpha_reader)
        assert {row["metric"]["le"]: float(row["value"][1]) for row in buckets} == {
            "0": 0, "0.01": 2, "0.05": 3, "+Inf": 3,
        }
        expression = "histogram_quantile(0.5, sdk_grpc_latency_seconds_bucket)"
        quantile, = query(expression, alpha_reader)
        assert abs(float(quantile["value"][1]) - 0.0075) < 1e-12, quantile
        assert not query(expression, beta_key)

    with service(binaries, root, "metrics", backend_config, admin) as backend:
        direct_backend(data, metrics_grpc, alpha_writer, alpha_reader, beta_key, oversized, histogram)
        with service(binaries, root, "agent", agent_config, agent, agent_env) as process, \
             grpc.insecure_channel(f"127.0.0.1:{agent_grpc}") as channel:
            grpc.channel_ready_future(channel).result(timeout=3)
            TraceServiceStub(channel).Export(ExportTraceServiceRequest(), timeout=2)
            stub = MetricsServiceStub(channel)
            with stalled_http(agent) as stalled:
                expect_status(stub, grpc.StatusCode.UNAVAILABLE, ExportMetricsServiceRequest())
                TraceServiceStub(channel).Export(ExportTraceServiceRequest(), timeout=2)
                assert b" 408 " in stalled.recv(4096)
            expect_status(stub, grpc.StatusCode.RESOURCE_EXHAUSTED, oversized,
                          compression=grpc.Compression.Gzip)
            expect_status(stub, grpc.StatusCode.INVALID_ARGUMENT, histogram)
            sdk_export(agent_grpc)
            assert metric(agent, "buffered_samples") == 3
            kill(process)
        assert not query("processed_temperature", alpha_reader)

        with service(binaries, root, "gateway", gateway_config, gateway_admin,
                     {"ARTEMIS_GRPC_FIXTURE_WRITER": alpha_writer}), \
             service(binaries, root, "agent", agent_config, agent, agent_env):
            assert metric(agent, "recovered_samples_total") == 3
            wait(lambda: query("processed_temperature", alpha_reader), "SDK metric was not replayed")
            verify_queries()
            wait(lambda: metric(agent, "buffered_samples") == 0, "replayed metric was not acknowledged")
        kill(backend)

    with service(binaries, root, "metrics", backend_config, admin):
        verify_queries()

    separate_metrics = port()
    while separate_metrics in ports:
        separate_metrics = port()
    separate_config = agent_config.replace(
        f'grpc_bind = "127.0.0.1:{agent_grpc}"',
        f'grpc_bind = "127.0.0.1:{separate_metrics}"',
        1,
    )
    with service(binaries, root, "agent", separate_config, agent, agent_env), \
         grpc.insecure_channel(f"127.0.0.1:{agent_grpc}") as trace_channel, \
         grpc.insecure_channel(f"127.0.0.1:{separate_metrics}") as metrics_channel:
        TraceServiceStub(trace_channel).Export(ExportTraceServiceRequest(), timeout=2)
        expect_status(MetricsServiceStub(trace_channel), grpc.StatusCode.UNIMPLEMENTED,
                      ExportMetricsServiceRequest())
        MetricsServiceStub(metrics_channel).Export(ExportMetricsServiceRequest(), timeout=2)


def main():
    with tempfile.TemporaryDirectory(prefix="artemis-metrics-grpc-") as directory:
        run(Path(sys.argv[1]).resolve(), Path(directory))
    print(json.dumps({
        "official_sdk_gzip_gauge_and_cumulative_sum": True, "shared_and_separate_grpc_listeners": True,
        "cross_transport_admission": True, "decoded_size_limits": True,
        "backend_auth_and_tenant_isolation": True, "agent_spool_replay": True,
        "tls_gateway_and_prometheus_query": True, "backend_sigkill_recovery": True,
        "sdk_histogram_scaling_buckets_quantile_and_recovery": True,
    }))


if __name__ == "__main__":
    main()
