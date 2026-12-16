#!/usr/bin/env python3
"""Deterministic OTLP workload and process measurements from a separate cgroup."""

import argparse
from datetime import datetime
import gzip
import hashlib
import http.client
import json
import os
from pathlib import Path
import random
import sys
import time
from urllib.parse import urlencode

from opentelemetry.proto.collector.trace.v1.trace_service_pb2 import (
    ExportTraceServiceRequest,
    ExportTraceServiceResponse,
)

from metrics_service_driver import Phase, process_snapshot, storage_snapshot

SEED = 56291
SPANS = 8
BATCH = 16
WARMUP = 32


def encoded(message):
    return message.SerializeToString(deterministic=True)


def trace_id(index):
    return hashlib.blake2b(f"{SEED}/{index}".encode(), digest_size=16).digest()


def trace_spans(index, start_ns):
    identity = trace_id(index)
    for offset in range(SPANS):
        service = f"trace-bench-{(index + (offset > 0)) % 16:02}"
        span_id = (offset + 1).to_bytes(8, "big")
        start = start_ns + index * 100_000 + offset * 13
        yield service, {
            "trace_id": identity,
            "span_id": span_id,
            "parent_span_id": b"" if not offset else (1).to_bytes(8, "big"),
            "name": f"operation-{offset}",
            "kind": 3 if not offset else 2,
            "start_time_unix_nano": start,
            "end_time_unix_nano": start + 10_000_007 + offset,
        }


def build_batch(indices, start_ns):
    request = ExportTraceServiceRequest()
    scopes = {}
    for index in indices:
        for service, fields in trace_spans(index, start_ns):
            if service not in scopes:
                resource = request.resource_spans.add()
                attribute = resource.resource.attributes.add(key="service.name")
                attribute.value.string_value = service
                scopes[service] = resource.scope_spans.add()
                scopes[service].scope.name = "artemis.trace-benchmark"
                scopes[service].scope.version = "1"
            span = scopes[service].spans.add(**fields)
            span.status.code = 0
            attribute = span.attributes.add(key="http.route")
            attribute.value.string_value = f"/orders/{index % 16:02}"
            attribute = span.attributes.add(key="payload")
            attribute.value.string_value = hashlib.shake_128(
                f"{SEED}/{index}/{fields['name']}".encode()
            ).hexdigest(48)
    return request


def fingerprint(request):
    # OTLP attribute order and resource grouping are not part of span identity.
    for resource in request.resource_spans:
        resource.resource.attributes.sort(key=lambda attr: attr.key)
        for scope in resource.scope_spans:
            scope.scope.attributes.sort(key=lambda attr: attr.key)
            for span in scope.spans:
                span.attributes.sort(key=lambda attr: attr.key)
    return sorted(
        (encoded(resource.resource), resource.schema_url, encoded(scope.scope), scope.schema_url, encoded(span))
        for resource in request.resource_spans
        for scope in resource.scope_spans
        for span in scope.spans
    )


class Client:
    def __init__(self, engine):
        self.engine = engine
        self.headers = {}
        if engine == "artemis":
            self.headers["Authorization"] = "Bearer " + os.environ["ARTEMIS_BENCHMARK_TOKEN"]
        self.write = http.client.HTTPConnection("127.0.0.1", 9011 if engine == "artemis" else 4318, timeout=8)
        self.query = http.client.HTTPConnection("127.0.0.1", 9011 if engine == "artemis" else 3200, timeout=8)
        self.admin = http.client.HTTPConnection("127.0.0.1", 9012 if engine == "artemis" else 3200, timeout=2)

    def request(self, connection, path, payload=None, headers=None):
        request_headers = self.headers | (headers or {})
        start = time.perf_counter_ns()
        connection.request("GET" if payload is None else "POST", path, payload, request_headers)
        response = connection.getresponse()
        data = response.read(4_194_305)
        elapsed = time.perf_counter_ns() - start
        assert len(data) <= 4_194_304
        return response.status, data, elapsed

    def ready(self):
        start = time.perf_counter_ns()
        path = "/readyz" if self.engine == "artemis" else "/ready"
        for _ in range(250):
            try:
                status, _, _ = self.request(self.admin, path)
                if status == 200:
                    return time.perf_counter_ns() - start
            except (OSError, http.client.HTTPException):
                self.admin.close()
            time.sleep(0.04)
        raise AssertionError("readiness deadline exceeded")

    def export(self, payload):
        status, body, latency = self.request(
            self.write, "/v1/traces", payload,
            {"Content-Type": "application/x-protobuf", "Content-Encoding": "gzip"},
        )
        assert status == 200, (status, body[:200])
        response = ExportTraceServiceResponse.FromString(body)
        assert not response.partial_success.rejected_spans
        assert not response.partial_success.error_message
        return latency

    def trace(self, index):
        status, body, latency = self.request(
            self.query, "/api/traces/" + trace_id(index).hex(),
            headers={"Accept": "application/protobuf"},
        )
        assert status == 200, (index, status, body[:200])
        return ExportTraceServiceRequest.FromString(body), latency, len(body)


def tempo_blocks(expected, start_ns):
    deadline = time.monotonic() + 25
    while time.monotonic() < deadline:
        try:
            blocks = [json.loads(p.read_bytes()) for p in Path("/data/blocks").rglob("meta.json")]
            objects = sum(block["totalObjects"] for block in blocks)
            assert objects <= expected, (objects, expected)
            if objects == expected:
                ranges = [[block["startTime"], block["endTime"]] for block in blocks]
                start = start_ns // 1_000_000_000
                for lower, upper in ranges:
                    assert datetime.fromisoformat(lower).timestamp() <= start + 2, (start, lower)
                    assert datetime.fromisoformat(upper).timestamp() >= start - 1, (start, upper)
                return {
                    "objects": objects,
                    "blocks": len(blocks),
                    "formats": sorted({block["format"] for block in blocks}),
                    "time_ranges": ranges,
                }
        except (FileNotFoundError, json.JSONDecodeError):
            pass  # A concurrently published metadata file may still be incomplete.
        time.sleep(0.01)
    raise AssertionError(f"Tempo did not publish {expected} trace objects")


def verify(client, indices, start_ns):
    checksum = hashlib.sha256()
    for index in indices:
        expected = fingerprint(build_batch([index], start_ns))
        received, _, _ = client.trace(index)
        actual = fingerprint(received)
        assert actual == expected, (index, len(actual), len(expected), actual[:1], expected[:1])
        for row in actual:
            for field in row:
                field = field.encode() if isinstance(field, str) else field
                checksum.update(len(field).to_bytes(4, "big"))
                checksum.update(field)
    return {"traces": len(indices), "spans": len(indices) * SPANS, "sha256": checksum.hexdigest()}


def ingest(client, args):
    payloads = []
    for start in range(0, args.traces + WARMUP, BATCH):
        protobuf = encoded(build_batch(range(start, start + BATCH), args.start_ns))
        payloads.append((gzip.compress(protobuf, compresslevel=3, mtime=0), len(protobuf)))
    for payload, _ in payloads[:WARMUP // BATCH]:
        client.export(payload)
    measured = payloads[WARMUP // BATCH:]
    checksum = hashlib.sha256()
    for payload, _ in payloads:
        checksum.update(len(payload).to_bytes(4, "big"))
        checksum.update(payload)

    with Phase() as complete:
        with Phase() as native_ack:
            driver_start = time.process_time_ns()
            latencies = [client.export(payload) for payload, _ in measured]
            driver_cpu_ns = time.process_time_ns() - driver_start
        marker = tempo_blocks(args.traces + WARMUP, args.start_ns) if client.engine == "tempo" else {
            "acknowledged_spans": (args.traces + WARMUP) * SPANS,
        }
    storage = storage_snapshot("/data")
    verification = verify(client, range(args.traces + WARMUP), args.start_ns)
    return {
        "corpus_sha256": checksum.hexdigest(),
        "warmup_spans": WARMUP * SPANS,
        "acknowledged_measured_spans": args.traces * SPANS,
        "measured_raw_protobuf_bytes": sum(size for _, size in measured),
        "measured_wire_gzip_bytes": sum(len(payload) for payload, _ in measured),
        "native_ack_latencies_ns": latencies,
        "native_ack": native_ack.result(),
        "driver_cpu_ns": driver_cpu_ns,
        "through_storage_marker": complete.result(),
        "storage_marker": marker,
        "storage_at_marker": storage,
        "verification_before_sigkill": verification,
    }


def query(client, args):
    choices = random.Random(SEED).choices(range(WARMUP, WARMUP + args.traces), k=args.queries + 64)
    expected = {index: fingerprint(build_batch([index], args.start_ns)) for index in set(choices)}
    for index in choices[:64]:
        received, _, _ = client.trace(index)
        assert fingerprint(received) == expected[index]
    samples = []
    with Phase() as phase:
        driver_start = time.process_time_ns()
        for index in choices[64:]:
            received, latency, size = client.trace(index)
            assert fingerprint(received) == expected[index]
            samples.append({"index": index, "latency_ns": latency, "bytes": size})
        driver_cpu_ns = time.process_time_ns() - driver_start
    return {"phase": phase.result(), "driver_cpu_ns": driver_cpu_ns, "samples": samples}


def search(client, args):
    choices = random.Random(SEED + 1).choices(range(16), k=args.searches + 16)
    total = args.traces + WARMUP
    expected = {
        service: {
            trace_id(index).hex()
            for index in range(total)
            if service in {index % 16, (index + 1) % 16}
        }
        for service in range(16)
    }

    def execute(service, allow_index_warmup=False):
        start = args.start_ns // 1_000_000_000
        query = urlencode({
            "q": f'{{ resource.service.name = "trace-bench-{service:02}" }}',
            "start": start - 1, "end": start + 2, "limit": 1000,
        })
        status, body, latency = client.request(client.query, "/api/search?" + query)
        assert status == 200, (status, body[:200])
        rows = json.loads(body)["traces"]
        identities = {row["traceID"].lower().zfill(32) for row in rows}
        if allow_index_warmup and identities < expected[service] and len(rows) == len(identities):
            return None
        assert identities == expected[service] and len(rows) == len(identities), (
            service, len(rows), len(expected[service]), sorted(expected[service] - identities)[:5],
        )
        matched_ids = b"".join(bytes.fromhex(identity) for identity in sorted(identities))
        return {
            "service": service, "latency_ns": latency, "bytes": len(body), "matches": len(rows),
            "matched_ids_sha256": hashlib.sha256(matched_ids).hexdigest(),
        }

    started = time.perf_counter_ns()
    while execute(choices[0], allow_index_warmup=True) is None:
        assert time.perf_counter_ns() - started < 15_000_000_000, "search index did not become ready"
        time.sleep(0.04)
    ready_ns = time.perf_counter_ns() - started
    for service in choices[:16]:
        execute(service)
    with Phase() as phase:
        driver_start = time.process_time_ns()
        samples = [execute(service) for service in choices[16:]]
        driver_cpu_ns = time.process_time_ns() - driver_start
    return {"phase": phase.result(), "driver_cpu_ns": driver_cpu_ns, "index_ready_ns": ready_ns, "samples": samples}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("phase", choices=["metadata", "idle", "ingest", "recovery", "query", "search"])
    parser.add_argument("--engine", choices=["artemis", "tempo"], required=True)
    parser.add_argument("--traces", type=int, required=True)
    parser.add_argument("--queries", type=int, required=True)
    parser.add_argument("--searches", type=int, required=True)
    parser.add_argument("--start-ns", type=int, required=True)
    args = parser.parse_args()
    assert args.traces > 0 and args.traces % BATCH == 0
    client = Client(args.engine)
    ready_ns = client.ready()
    if args.phase == "metadata":
        result = {"readiness_poll_ns": ready_ns, "python": sys.version, "process": process_snapshot()}
        assert result["process"]["io"] is not None, "PID 1 I/O is unavailable"
    elif args.phase == "idle":
        with Phase() as idle:
            time.sleep(1)
        result = idle.result()
    elif args.phase == "ingest":
        result = ingest(client, args)
    elif args.phase == "recovery":
        result = {
            "readiness_poll_ns": ready_ns,
            "process_at_ready": process_snapshot(),
            "storage_after_recovery": storage_snapshot("/data"),
            "verification": verify(client, range(args.traces + WARMUP), args.start_ns),
        }
    elif args.phase == "query":
        result = query(client, args)
    else:
        result = search(client, args)
    print(json.dumps(result))


if __name__ == "__main__":
    main()
