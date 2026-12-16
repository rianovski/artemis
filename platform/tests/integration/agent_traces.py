#!/usr/bin/env python3
"""Exercise the agent's OTLP transports, sampling and downstream delivery."""

import base64
from contextlib import contextmanager
import gzip
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import secrets
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time

import grpc
from opentelemetry.exporter.otlp.proto.grpc.trace_exporter import OTLPSpanExporter as GrpcExporter
from opentelemetry.exporter.otlp.proto.http import Compression
from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter as HttpExporter
from opentelemetry.proto.collector.trace.v1.trace_service_pb2 import (
    ExportTracePartialSuccess,
    ExportTraceServiceRequest,
    ExportTraceServiceResponse,
)
from opentelemetry.proto.collector.trace.v1.trace_service_pb2_grpc import TraceServiceStub
from opentelemetry.proto.collector.logs.v1.logs_service_pb2 import ExportLogsServiceRequest
from opentelemetry.proto.common.v1.common_pb2 import AnyValue, KeyValue
from opentelemetry.proto.resource.v1.resource_pb2 import Resource as ProtoResource
from opentelemetry.proto.trace.v1.trace_pb2 import ResourceSpans, ScopeSpans, Span
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import SimpleSpanProcessor, SpanExportResult
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter
from opentelemetry.sdk.trace.id_generator import IdGenerator
from opentelemetry.trace import Status, StatusCode

from agent_metrics_spool import admit, metric, payload
from metrics_smoke import port, ready
from traces_smoke import request

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "kubernetes"))
from fixtures import certs


class FixedIds(IdGenerator):
    def __init__(self, trace_id):
        self.trace_id = trace_id
        self.span_id = 0

    def generate_trace_id(self):
        return self.trace_id

    def generate_span_id(self):
        self.span_id += 1
        return self.span_id


def sdk_spans(trace_id, root, children=(), duration_ms=5):
    provider = TracerProvider(id_generator=FixedIds(trace_id), resource=Resource({
        "service.name": "sdk-traces", "resource.secret": "omit-from-export",
    }))
    captured = InMemorySpanExporter()
    provider.add_span_processor(SimpleSpanProcessor(captured))
    tracer = provider.get_tracer("artemis.agent.validation", "1.0")
    start = time.time_ns() - 500_000_000
    with tracer.start_as_current_span(root, start_time=start, end_on_exit=False) as parent:
        for name, is_error in children:
            child = tracer.start_span(name, start_time=start + 10)
            child.add_event("fixture-event", {"attempt": 3})
            if is_error:
                child.set_status(Status(StatusCode.ERROR))
            child.end(end_time=start + 100)
        parent.end(end_time=start + duration_ms * 1_000_000)
    result = {span.name: span for span in captured.get_finished_spans()}
    provider.shutdown()
    return result


def raw(spans, service="sdk-traces"):
    now = time.time_ns()
    return ExportTraceServiceRequest(resource_spans=[ResourceSpans(
        resource=ProtoResource(attributes=[KeyValue(key="service.name", value=AnyValue(string_value=service))]),
        scope_spans=[ScopeSpans(spans=[
            Span(trace_id=trace_id.to_bytes(16, "big"), span_id=span_id.to_bytes(8, "big"),
                 name=name, start_time_unix_nano=now, end_time_unix_nano=now + 1)
            for trace_id, span_id, name in spans
        ])],
    )])


def wait(predicate, message, seconds=10):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        value = predicate()
        if value:
            return value
        time.sleep(0.025)
    raise AssertionError(message)


def counters(port_number):
    status, body = request(port_number, "/traces/metrics")
    assert status == 200
    return {key: int(value) for key, value in (line.split() for line in body.decode().splitlines())}


@contextmanager
def service(binaries, root, binary, configuration, admin, env=None):
    config = root / f"{binary}-{admin}.toml"
    log = config.with_suffix(".log")
    config.write_text(configuration)
    config.chmod(0o600)
    with log.open("wb") as output:
        process = subprocess.Popen(
            [binaries / f"artemis-{binary}", "--config", config],
            stdout=output, stderr=output, env=os.environ | (env or {}),
        )
    try:
        ready(process, admin)
        yield process
    except Exception:
        print(log.read_text(), file=sys.stderr)
        raise
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=12)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)


def stop(process):
    process.terminate()
    assert process.wait(timeout=10) == 0


def verify_predecode(http, stub):
    with socket.create_connection(("127.0.0.1", http), timeout=2) as stalled:
        stalled.sendall(
            b"POST /v1/traces HTTP/1.1\r\nHost: localhost\r\n"
            b"Content-Type: application/x-protobuf\r\nContent-Length: 10\r\n"
            b"Expect: 100-continue\r\nConnection: close\r\n\r\n"
        )
        assert b" 100 " in stalled.recv(2048)
        stalled.sendall(b"x")

        def busy():
            try:
                stub.Export(ExportTraceServiceRequest(), timeout=1)
            except grpc.RpcError as error:
                assert error.code() == grpc.StatusCode.UNAVAILABLE, error
                return True
            return False

        wait(busy, "HTTP body did not reserve a shared permit", 0.6)
        assert b" 408 " in stalled.recv(2048)
    oversized = raw([(1, 1, "x" * 8000)])
    try:
        stub.Export(oversized, timeout=2, compression=grpc.Compression.Gzip)
    except grpc.RpcError as error:
        assert error.code() == grpc.StatusCode.RESOURCE_EXHAUSTED, error
    else:
        raise AssertionError("gRPC decoded body limit was bypassed")
    assert request(http, "/v1/traces", payload=oversized.SerializeToString())[0] == 413
    assert request(http, "/v1/traces", payload=raw([(0, 1, "invalid-id")]).SerializeToString())[0] == 400


def live(binaries, root):
    ports = set()
    while len(ports) < 7:
        ports.add(port())
    agent, agent_grpc, gateway, gateway_admin, backend, backend_grpc, backend_admin = sorted(ports)
    client, writer, reader = (secrets.token_urlsafe(32) for _ in range(3))

    def verifier(value):
        return hashlib.sha256(value.encode()).hexdigest()

    certs(root, "localhost")
    backend_config = f'''bind = "127.0.0.1:{backend}"
grpc_bind = "127.0.0.1:{backend_grpc}"
admin_bind = "127.0.0.1:{backend_admin}"
data_dir = {json.dumps(str(root / "trace-data"))}
[[credentials]]
tenant = "validation"
token_sha256 = "{verifier(writer)}"
access = "write"
[[credentials]]
tenant = "validation"
token_sha256 = "{verifier(reader)}"
access = "read"
'''
    gateway_config = f'''bind = "127.0.0.1:{gateway}"
admin_bind = "127.0.0.1:{gateway_admin}"
[tls]
cert_file = {json.dumps(str(root / "tls.crt"))}
key_file = {json.dumps(str(root / "tls.key"))}
[[tenants]]
id = "validation"
token_sha256 = "{verifier(client)}"
upstream_token_env = "ARTEMIS_TEST_TRACE_WRITER"
[tenants.routes]
"/v1/traces" = "http://127.0.0.1:{backend}/v1/traces"
'''
    agent_config = f'''[server]
bind = "127.0.0.1:{agent}"
[traces]
grpc_bind = "127.0.0.1:{agent_grpc}"
exporter_url = "https://localhost:{gateway}/v1/traces"
exporter_token_env = "ARTEMIS_TEST_TRACE_CLIENT"
exporter_ca_file = {json.dumps(str(root / "ca.crt"))}
spool_dir = {json.dumps(str(root / "trace-spool"))}
head_sample_ppm = 500000
[traces.limits]
max_request_bytes = 4096
max_inflight_requests = 1
request_timeout_ms = 700
queue_items = 4
[traces.tail]
decision_wait_ms = 1500
decision_ttl_ms = 8000
max_traces = 4
min_duration_ms = 75
[traces.filter]
include_services = ["sdk-traces"]
drop_span_names = ["drop-me"]
[traces.resource]
remove = ["resource.secret"]
[traces.resource.set]
"deployment.environment.name" = "agent-validation"
'''

    def lookup(trace_id):
        return request(backend, f"/api/traces/{trace_id:032x}", reader)

    def names(trace_id, expected):
        def find():
            status, payload = lookup(trace_id)
            if status == 404:
                return None
            assert status == 200, (status, payload)
            groups = json.loads(payload)["batches"]
            found = {span["name"]: span for group in groups
                     for scope in group["scopeSpans"] for span in scope["spans"]}
            assert found.keys() <= expected, found
            if found.keys() != expected:
                return None
            for group in groups:
                attrs = {attr["key"]: attr["value"]["stringValue"]
                         for attr in group["resource"]["attributes"]}
                assert attrs == {"deployment.environment.name": "agent-validation", "service.name": "sdk-traces"}
            return found

        return wait(find, f"trace {trace_id} did not contain {expected}")

    with service(binaries, root, "traces", backend_config, backend_admin), \
         service(binaries, root, "gateway", gateway_config, gateway_admin, {"ARTEMIS_TEST_TRACE_WRITER": writer}), \
         service(binaries, root, "agent", agent_config, agent, {"ARTEMIS_TEST_TRACE_CLIENT": client}) as process:
        with grpc.insecure_channel(f"127.0.0.1:{agent_grpc}") as channel:
            grpc.channel_ready_future(channel).result(timeout=3)
            verify_predecode(agent, TraceServiceStub(channel))
        http = HttpExporter(endpoint=f"http://127.0.0.1:{agent}/v1/traces",
                            timeout=2, compression=Compression.Gzip)
        rpc = GrpcExporter(endpoint=f"127.0.0.1:{agent_grpc}", insecure=True,
                           timeout=2, compression=grpc.Compression.Gzip)
        try:
            error = sdk_spans(11, "root", [("error-child", True), ("drop-me", True)])
            assert http.export([error["root"]]) == SpanExportResult.SUCCESS
            assert lookup(11)[0] == 404
            assert rpc.export([error["error-child"], error["drop-me"]]) == SpanExportResult.SUCCESS
            assert http.export(list(sdk_spans(12, "healthy").values())) == SpanExportResult.SUCCESS
            assert rpc.export(list(sdk_spans(13, "slow", duration_ms=110).values())) == SpanExportResult.SUCCESS
            assert http.export(list(sdk_spans((1 << 64) - 1, "head-drop", duration_ms=110).values())) == SpanExportResult.SUCCESS
            assert request(agent, "/v1/traces", payload=raw([(14, 1, "wrong-service")], "discard").SerializeToString())[0] == 200
            assert request(agent, "/v1/traces", payload=raw([(11, 4, "overflow"), (15, 1, "overflow-new")]).SerializeToString())[0] == 503
            found = names(11, {"root", "error-child"})
            assert base64.b64decode(found["error-child"]["parentSpanId"]) == base64.b64decode(found["root"]["spanId"])
            assert found["error-child"]["events"][0]["name"] == "fixture-event"
            names(13, {"slow"})
            assert request(agent, "/v1/traces", payload=raw([(11, 5, "late-kept")]).SerializeToString())[0] == 200
            late = sdk_spans(12, "late-root", [("late-error", True)])
            assert rpc.export([late["late-error"]]) == SpanExportResult.SUCCESS
            names(11, {"root", "error-child", "late-kept"})
            assert all(lookup(trace)[0] == 404 for trace in (12, 14, 15, (1 << 64) - 1))
            stats = counters(agent)
            assert stats["artemis_trace_filtered_spans_total"] == 2, stats
            assert stats["artemis_trace_sampled_out_spans_total"] == 3, stats
            final = sdk_spans(16, "shutdown-root", [("shutdown-error", True)])
            assert http.export([final["shutdown-error"]]) == SpanExportResult.SUCCESS
            assert counters(agent)["artemis_trace_pending_traces"] == 1
            stop(process)
            names(16, {"shutdown-error"})
        finally:
            http.shutdown()
            rpc.shutdown()


def partial_export(binaries, root):
    observed = []

    class Downstream(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def do_POST(self):
            observed.append(self.rfile.read(int(self.headers["Content-Length"])))
            response = ExportTraceServiceResponse(
                partial_success=ExportTracePartialSuccess(rejected_spans=1, error_message="fixture rejection")
            ).SerializeToString() if len(observed) > 1 else b""
            self.send_response(503 if len(observed) == 1 else 200)
            self.send_header("Content-Type", "application/x-protobuf")
            self.send_header("Content-Length", str(len(response)))
            self.end_headers()
            self.wfile.write(response)

    with ThreadingHTTPServer(("127.0.0.1", 0), Downstream) as server:
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            agent = port()
            config = f'''[server]
bind = "127.0.0.1:{agent}"
[traces]
exporter_url = "http://127.0.0.1:{server.server_port}/v1/traces"
[traces.limits]
retry_backoff_ms = 10
'''
            with service(binaries, root, "agent", config, agent) as process:
                assert request(agent, "/v1/traces", payload=raw([(2, 1, "one"), (2, 2, "two")]).SerializeToString())[0] == 200
                wait(lambda: counters(agent)["artemis_trace_export_dropped_spans_total"] == 1,
                     "partial success was not recorded")
                stats = counters(agent)
                assert stats["artemis_trace_exported_spans_total"] == 1, stats
                assert stats["artemis_trace_export_retries_total"] == 1, stats
                assert request(agent, "/readyz")[0] == 503
                stop(process)
            assert len(observed) == 2 and observed[0] == observed[1]
        finally:
            server.shutdown()
            worker.join(timeout=5)


def reload_pipelines(binaries, root):
    delivered = {path: [] for path in ("/v1/metrics", "/v1/logs", "/v1/traces")}
    metrics_available = threading.Event()

    class Downstream(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def do_POST(self):
            body = self.rfile.read(int(self.headers["Content-Length"]))
            available = self.path != "/v1/metrics" or metrics_available.is_set()
            if available:
                delivered[self.path].append(body)
            self.send_response(200 if available else 503)
            self.send_header("Content-Type", "application/x-protobuf")
            self.send_header("Content-Length", "0")
            self.end_headers()

    agent, agent_grpc = port(), port()
    while agent_grpc == agent:
        agent_grpc = port()
    log_source = root / "reload.jsonl"
    log_source.write_text('{"message":"old-before new-before","phase":1}\n')
    with ThreadingHTTPServer(("127.0.0.1", 0), Downstream) as server:
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        endpoint = f"http://127.0.0.1:{server.server_port}"
        before = f'''[server]
bind = "127.0.0.1:{agent}"
[metrics]
exporter_url = "{endpoint}/v1/metrics"
spool_dir = {json.dumps(str(root / "reload-spool"))}
[metrics.filter]
include_names = ["old_metric"]
[metrics.limits]
export_attempts = 1
retry_backoff_ms = 20
retry_max_delay_ms = 100
[logs]
exporter_url = "{endpoint}/v1/logs"
[[logs.file]]
path = {json.dumps(str(log_source))}
name = "reload-test"
format = "json"
from_beginning = true
include = "old-"
[traces]
grpc_bind = "127.0.0.1:{agent_grpc}"
exporter_url = "{endpoint}/v1/traces"
spool_dir = {json.dumps(str(root / "reload-trace-spool"))}
head_sample_ppm = 500000
[traces.tail]
decision_wait_ms = 60000
fallback_sample_ppm = 1000000
[traces.filter]
drop_span_names = ["old-drop"]
[traces.resource.set]
revision = "old"
'''
        after = (before.replace('["old_metric"]', '["new_metric"]')
                 .replace('[metrics.limits]', '[[metrics.process]]\nname = "new_metric"\n'
                          'rename_to = "reloaded_metric"\n[metrics.limits]')
                 .replace('include = "old-"', 'include = "new-"\njson_attributes = ["phase"]')
                 .replace("500000", "1000000")
                 .replace('["old-drop"]', '["new-drop"]')
                 .replace('revision = "old"', 'revision = "new"'))
        config_path = root / f"agent-{agent}.toml"
        process_log = config_path.with_suffix(".log")
        try:
            with service(binaries, root, "agent", before, agent) as process, \
                 grpc.insecure_channel(f"127.0.0.1:{agent_grpc}") as channel:
                grpc.channel_ready_future(channel).result(timeout=3)
                stub = TraceServiceStub(channel)

                def reload(config, message, count=1):
                    replacement = config_path.with_suffix(".new")
                    if config is None:
                        os.mkfifo(replacement, 0o600)
                    else:
                        replacement.write_text(config)
                    replacement.replace(config_path)
                    process.send_signal(signal.SIGHUP)
                    wait(lambda: process_log.read_text().count(message) == count, message)
                    assert process.poll() is None
                    assert request(agent, "/healthz")[0] == 200

                assert admit(agent, payload("old_metric")) == 200
                assert metric(agent, "buffered_samples") == 1
                stub.Export(raw([(11, 1, "before"), (11, 2, "old-drop")]), timeout=2)
                assert counters(agent)["artemis_trace_pending_traces"] == 1
                assert len(delivered["/v1/logs"]) == 1

                reload(after + "invalid = true\n", "configuration reload rejected")
                reload(after.replace(f'grpc_bind = "127.0.0.1:{agent_grpc}"', ""),
                       "configuration reload rejected", count=2)
                reload(None, "configuration reload rejected", count=3)
                assert "reload requires a regular file" in process_log.read_text()
                assert admit(agent, payload("new_metric")) == 200
                assert metric(agent, "buffered_samples") == 1

                reload(after, "agent configuration reloaded")
                assert metric(agent, "buffered_samples") == 1
                assert admit(agent, payload("old_metric")) == 200
                assert admit(agent, payload("new_metric")) == 200
                assert metric(agent, "buffered_samples") == 2
                metrics_available.set()
                wait(lambda: metric(agent, "buffered_samples") == 0, "spool did not drain")
                old_metric, new_metric = delivered["/v1/metrics"]
                assert b"old_metric" in old_metric and b"reloaded_metric" in new_metric

                with log_source.open("a") as output:
                    output.write('{"message":"old-only","phase":2}\n'
                                 '{"message":"new-only","phase":3}\n')
                wait(lambda: len(delivered["/v1/logs"]) >= 2, "reloaded log filter did not export")
                _, records = delivered["/v1/logs"]
                logs = ExportLogsServiceRequest.FromString(records)
                record, = logs.resource_logs[0].scope_logs[0].log_records
                assert 'new-only' in record.body.string_value
                assert [(attr.key, attr.value.int_value) for attr in record.attributes] == [("json.phase", 3)]

                high = (1 << 64) - 1
                stub.Export(raw([(high, 1, "grpc-after"), (high, 2, "new-drop")]), timeout=2)
                assert request(agent, "/v1/traces", payload=raw([(high - 1, 1, "http-after")])
                               .SerializeToString())[0] == 200
                stats = counters(agent)
                assert stats["artemis_trace_pending_traces"] == 3, stats
                assert stats["artemis_trace_filtered_spans_total"] == 2, stats
                stop(process)

            traces = {}
            for body in delivered["/v1/traces"]:
                for group in ExportTraceServiceRequest.FromString(body).resource_spans:
                    revision, = [attr.value.string_value for attr in group.resource.attributes
                                 if attr.key == "revision"]
                    for scope in group.scope_spans:
                        for span in scope.spans:
                            assert span.name not in traces
                            traces[span.name] = revision
            assert traces == {"before": "old", "grpc-after": "new", "http-after": "new"}, traces
            assert len(delivered["/v1/logs"]) == 2
        finally:
            server.shutdown()
            worker.join(timeout=5)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="artemis-agent-traces-") as directory:
        binaries, root = Path(sys.argv[1]).resolve(), Path(directory)
        live(binaries, root)
        partial_export(binaries, root)
        reload_pipelines(binaries, root)
        print(json.dumps({"sdk_http_and_grpc_gzip": True, "shared_predecode_admission": True,
                          "body_and_decode_limits": True, "tls_gateway_durable_trace": True,
                          "head_and_tail_sampling": True, "late_decisions": True,
                          "filters_and_resource_attributes": True, "atomic_backpressure": True,
                          "shutdown_flush": True, "identical_retry_and_partial_success": True,
                          "sighup_rejects_invalid_and_restart_only_changes": True,
                          "sighup_preserves_metrics_spool_log_cursor_and_pending_traces": True}))
