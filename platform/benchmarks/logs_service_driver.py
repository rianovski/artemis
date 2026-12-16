#!/usr/bin/env python3
"""Generate a deterministic Loki corpus and check the recovered wire records."""

import argparse
import gzip
import hashlib
import http.client
import json
import os
from pathlib import Path
import random
import re
import time
from urllib.parse import urlencode

from metrics_service_driver import Phase, storage_snapshot

EVENTS_PER_STREAM = 64
STREAMS_PER_PUSH = 4
WARMUP_STREAMS = 4
WARMUP_QUERIES = 32
SEED = 47143
KINDS = ("stream", "line", "label_regex", "metadata", "miss")


def encoded(value):
    return json.dumps(value, separators=(",", ":"), sort_keys=True).encode()


def stream_labels(stream):
    return {"app": "checkout", "service_name": "checkout", "worker": f"w{stream:04}",
            "shard": str(stream % 8)}


def event(base, stream, index):
    request_id = f"{stream:04x}{index:04x}"
    fingerprint = hashlib.sha256(request_id.encode()).hexdigest()
    level = "error" if index % 8 == 0 else "info"
    line = (f"{level} request={request_id} route=/v1/checkout duration_ms={index + 5} "
            f"component=payment tenant=benchmark trace={fingerprint}")
    timestamp = base + 1_000_000 * (stream * EVENTS_PER_STREAM + index)
    return [str(timestamp), line, {"request_id": request_id, "status": "failed" if level == "error" else "ok"}]


def corpus(args):
    return [
        {"stream": stream_labels(stream), "values": [
            event(args.start_ns, stream, index) for index in range(EVENTS_PER_STREAM)
        ]}
        for stream in range(args.streams + WARMUP_STREAMS)
    ]


def payloads(rows):
    for start in range(0, len(rows), STREAMS_PER_PUSH):
        raw = encoded({"streams": rows[start:start + STREAMS_PER_PUSH]})
        yield raw, gzip.compress(raw, compresslevel=3, mtime=0)


class Client:
    def __init__(self, args):
        self.start_ns = args.start_ns
        self.end_ns = args.start_ns + (args.streams + WARMUP_STREAMS) * EVENTS_PER_STREAM * 1_000_000
        self.headers = {}
        if args.engine == "artemis":
            self.headers["Authorization"] = "Bearer " + os.environ["ARTEMIS_BENCHMARK_TOKEN"]
        self.http = http.client.HTTPConnection("127.0.0.1", 9013 if args.engine == "artemis" else 3100, timeout=20)
        self.admin = http.client.HTTPConnection("127.0.0.1", 9014 if args.engine == "artemis" else 3100, timeout=3)
        self.ready_path = "/readyz" if args.engine == "artemis" else "/ready"

    def ready(self):
        started = time.perf_counter_ns()
        while time.perf_counter_ns() - started < 60_000_000_000:
            try:
                self.admin.request("GET", self.ready_path)
                response = self.admin.getresponse()
                response.read()
                if response.status == 200:
                    return time.perf_counter_ns() - started
            except OSError:
                self.admin.close()
            time.sleep(0.05)
        raise RuntimeError("service readiness timed out")

    def request(self, path, payload=None, extra=None, expected=200):
        headers = self.headers | (extra or {})
        start = time.perf_counter_ns()
        self.http.request("GET" if payload is None else "POST", path, payload, headers)
        response = self.http.getresponse()
        body = response.read(8_388_609)
        latency = time.perf_counter_ns() - start
        assert len(body) <= 8_388_608, path
        assert response.status == expected, (path, response.status, body[:512])
        return body, latency

    def push(self, payload):
        return self.request("/loki/api/v1/push", payload, {
            "Content-Type": "application/json", "Content-Encoding": "gzip",
        }, expected=204)[1]

    def query(self, expression):
        params = urlencode({"query": expression, "start": self.start_ns, "end": self.end_ns,
                            "direction": "forward", "limit": 1024})
        body, latency = self.request("/loki/api/v1/query_range?" + params, extra={
            "X-Loki-Response-Encoding-Flags": "categorize-labels",
        })
        response = json.loads(body)
        assert response["status"] == "success", response
        data = response["data"]
        assert data["resultType"] == "streams"
        assert "categorize-labels" in data["encodingFlags"]
        return data["result"], latency, len(body)


def canonical(result):
    rows = []
    for stream in result:
        labels = stream["stream"]
        for timestamp, line, categorized in stream["values"]:
            metadata = categorized["structuredMetadata"]
            rows.append([labels, timestamp, line, {name: metadata[name] for name in ("request_id", "status")}])
    return sorted(rows, key=lambda row: int(row[1]))


def expected(rows, predicate=None):
    return [
        [row["stream"], *value]
        for row in rows
        for value in row["values"]
        if predicate is None or predicate(value)
    ]


def verify(client, rows):
    digest = hashlib.sha256()
    for row in rows:
        expression = '{app="checkout",worker="' + row["stream"]["worker"] + '"}'
        result = canonical(client.query(expression)[0])
        assert result == expected([row]), (expression, len(result), result[:1])
        digest.update(encoded(result))
    return {"streams": len(rows), "events": len(rows) * EVENTS_PER_STREAM, "sha256": digest.hexdigest()}


def ingest(client, rows, streams):
    warmup = list(payloads(rows[streams:]))
    measured = list(payloads(rows[:streams]))
    wire = hashlib.sha256()
    for _, body in warmup + measured:
        wire.update(len(body).to_bytes(8, "big"))
        wire.update(body)
    for _, body in warmup:
        client.push(body)
    with Phase() as idle:
        time.sleep(0.25)
    before = storage_snapshot("/data")
    with Phase() as phase:
        latencies = [client.push(body) for _, body in measured]
    return {
        "idle": idle.result(), "ingest": phase.result(), "ack_ns": latencies,
        "wire_sha256": wire.hexdigest(), "measured_raw_bytes": sum(len(raw) for raw, _ in measured),
        "measured_wire_bytes": sum(len(body) for _, body in measured),
        "acknowledged_events": streams * EVENTS_PER_STREAM,
        "warmup_events": WARMUP_STREAMS * EVENTS_PER_STREAM,
        "storage_before_measured": before, "storage_after_ack": storage_snapshot("/data"),
    }


def query_workload(client, rows, count):
    rng = random.Random(SEED)
    schedule = []
    for index in range(WARMUP_QUERIES + count):
        stream = rng.randrange(len(rows) - WARMUP_STREAMS)
        selector = '{app="checkout",worker="' + rows[stream]["stream"]["worker"] + '"}'
        kind = KINDS[index % len(KINDS)]
        subset = [rows[stream]]
        predicate = None
        if kind == "line":
            selector += ' |= "error request="'
            predicate = lambda row: row[1].startswith("error request=")
        elif kind == "label_regex":
            low = stream // 4 * 4
            subset = rows[low:low + 4]
            pattern = "|".join(row["stream"]["worker"] for row in subset)
            selector = '{app="checkout",worker=~"' + pattern + '"}'
        elif kind == "metadata":
            selector += ' | status="failed"'
            predicate = lambda row: row[2]["status"] == "failed"
        elif kind == "miss":
            selector += ' |= "absent_marker"'
            subset = []
        schedule.append((kind, selector, expected(subset, predicate)))

    def query(item):
        kind, expression, wanted = item
        result, latency, length = client.query(expression)
        return kind, expression, wanted, result, latency, length

    for item in schedule[:WARMUP_QUERIES]:
        _, expression, wanted, result, _, _ = query(item)
        assert canonical(result) == wanted, expression
    with Phase() as phase:
        measured = [query(item) for item in schedule[WARMUP_QUERIES:]]
    samples = []
    for kind, expression, wanted, result, latency, length in measured:
        actual = canonical(result)
        assert actual == wanted, (expression, len(actual), actual[:1])
        samples.append({"kind": kind, "query": expression, "events": len(actual),
                        "sha256": hashlib.sha256(encoded(actual)).hexdigest(),
                        "latency_ns": latency, "bytes": length})
    return {"phase": phase.result(), "samples": samples}


def flush_loki(client, streams):
    with Phase() as phase:
        _, ack = client.request("/flush", b"", expected=204)
        cutoff = time.monotonic() + 40
        while True:
            raw, _ = client.request("/metrics")
            stored = sum(float(value) for value in re.findall(
                rb'^loki_ingester_chunks_flushed_total(?:\{[^\n]*\})? ([^\n ]+)', raw, re.M,
            ))
            if stored >= streams:
                break
            assert time.monotonic() < cutoff, ("flush timed out", stored, streams)
            time.sleep(0.025)
    chunks = Path("/data/chunks/fake")
    assert chunks.is_dir() and storage_snapshot(chunks)["unique_files"] >= streams
    return {"phase": phase.result(), "flush_ack_ns": ack, "chunks_flushed": int(stored),
            "chunks": storage_snapshot(chunks), "storage": storage_snapshot("/data")}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("phase", choices=["ingest", "recovery", "query", "flush"])
    parser.add_argument("--engine", choices=["artemis", "loki"], required=True)
    parser.add_argument("--streams", type=int, required=True)
    parser.add_argument("--queries", type=int, required=True)
    parser.add_argument("--start-ns", type=int, required=True)
    args = parser.parse_args()
    client = Client(args)
    ready = client.ready()
    rows = corpus(args)
    if args.phase == "ingest":
        result = ingest(client, rows, args.streams)
    elif args.phase == "recovery":
        result = {"verification": verify(client, rows), "storage": storage_snapshot("/data")}
    elif args.phase == "query":
        result = query_workload(client, rows, args.queries)
    else:
        result = flush_loki(client, len(rows))
    print(json.dumps({"readiness_poll_ns": ready, **result}))


if __name__ == "__main__":
    main()
