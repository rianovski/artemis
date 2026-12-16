#!/usr/bin/env python3
"""Generate pprof requests and validate graph results for the paired benchmark."""

import argparse
from collections import Counter
import gzip
import hashlib
import http.client
import io
import json
import os
from pathlib import Path
import random
import time

from metrics_service_driver import Phase, message, storage_snapshot, varint

BATCH = 16
WARMUP = 32
SAMPLES = 8
STEP_NS = 10_000_000
MILLI = 1_000_000
SEED = 25717
KINDS = ("process_cpu:cpu:nanoseconds:cpu:nanoseconds", "memory:inuse_space:bytes:space:bytes")
PUSH = "/push.v1.PusherService/Push"
MERGE = "/querier.v1.QuerierService/SelectMergeStacktraces"
FLUSH = "/ingester.v1.IngesterService/Flush"


def number(tag, value):
    return varint(tag << 3) + varint(value)


def profile(index, timestamp):
    cpu = index % 2 == 0
    names = ["", "cpu" if cpu else "inuse_space", "nanoseconds" if cpu else "bytes",
             "cpu" if cpu else "space", "benchRoot", f"unique{index:05}"]
    names.extend(f"handler{leaf:02}" for leaf in range(1, SAMPLES))
    names.extend(["benchmark.go", "request_id", f"{index:016x}"])
    output = bytearray(message(1, number(1, 1) + number(2, 2)))
    values = {}
    for leaf in range(SAMPLES):
        value = (index + 1) * (leaf + 1) * (1000 if cpu else 128)
        name_index = 5 + leaf
        values[names[name_index]] = value
        sample = (message(1, varint(leaf + 2) + varint(1)) + message(2, varint(value))
                  + message(3, number(1, len(names) - 2) + number(2, len(names) - 1)))
        output.extend(message(2, sample))
    for function in range(SAMPLES + 1):
        identity = function + 1
        source = message(4, number(1, identity) + number(2, 11 + function))
        output.extend(message(4, number(1, identity) + source))
        output.extend(message(5, number(1, identity) + number(2, 4 + function)
                              + number(4, len(names) - 3)))
    for name in names:
        output.extend(message(6, name.encode()))
    output.extend(number(9, timestamp) + number(10, STEP_NS))
    output.extend(message(11, number(1, 3) + number(2, 2)))
    return bytes(output), values


def build_batch(first, count, base_ns):
    request = bytearray()
    raw_bytes = 0
    for kind_index in (0, 1):
        name = KINDS[kind_index].split(":", 1)[0]
        labels = {"__name__": name, "service_name": "benchmark"}
        series = bytearray(b"".join(message(1, message(1, key.encode()) + message(2, value.encode()))
                                     for key, value in sorted(labels.items())))
        for index in range(first + kind_index, first + count, 2):
            raw, _ = profile(index, base_ns + index * STEP_NS)
            raw_bytes += len(raw)
            series.extend(message(2, message(1, raw)))
        request.extend(message(1, bytes(series)))
    return gzip.compress(request, compresslevel=3, mtime=0), raw_bytes


class Client:
    def __init__(self, engine):
        artemis = engine == "artemis"
        self.http = http.client.HTTPConnection("127.0.0.1", 9015 if artemis else 4040, timeout=30)
        self.admin = http.client.HTTPConnection("127.0.0.1", 9016 if artemis else 4040, timeout=4)
        self.ready_path = "/readyz" if artemis else "/ready"
        self.headers = {"Connect-Protocol-Version": "1"}
        if artemis:
            self.headers["Authorization"] = "Bearer " + os.environ["ARTEMIS_BENCHMARK_TOKEN"]

    def wait_ready(self):
        start = time.perf_counter_ns()
        cutoff = time.monotonic() + 40
        while time.monotonic() < cutoff:
            try:
                self.admin.request("GET", self.ready_path)
                response = self.admin.getresponse()
                response.read()
                if response.status == 200:
                    return time.perf_counter_ns() - start
            except OSError:
                self.admin.close()
            time.sleep(0.05)
        raise RuntimeError("profiles readiness timed out")

    def request(self, route, body, content_type, encoding=None):
        headers = self.headers | {"Content-Type": content_type}
        if encoding:
            headers["Content-Encoding"] = encoding
        start = time.perf_counter_ns()
        self.http.request("POST", route, body, headers)
        response = self.http.getresponse()
        raw = response.read(16_777_217)
        elapsed = time.perf_counter_ns() - start
        assert response.status == 200 and len(raw) <= 16_777_216, (route, response.status, raw[:500])
        encoding = response.getheader("Content-Encoding")
        assert encoding in (None, "identity", "gzip"), encoding
        if encoding == "gzip":
            with gzip.GzipFile(fileobj=io.BytesIO(raw)) as decoded:
                raw = decoded.read(16_777_217)
            assert len(raw) <= 16_777_216
        return raw, elapsed

    def push(self, body):
        raw, elapsed = self.request(PUSH, body, "application/proto", "gzip")
        assert raw == b"", raw
        return elapsed

    def query(self, base_ns, first, count, kind):
        payload = json.dumps({
            "profileTypeID": KINDS[kind], "labelSelector": '{service_name="benchmark"}',
            "start": str((base_ns + first * STEP_NS) // MILLI),
            "end": str((base_ns + (first + count - 1) * STEP_NS) // MILLI),
            "maxNodes": "2048",
        }, separators=(",", ":")).encode()
        raw, elapsed = self.request(MERGE, payload, "application/json")
        return json.loads(raw)["flamegraph"], elapsed, len(raw)


def self_values(graph):
    names = graph["names"]
    assert len(graph["levels"]) == 3, graph
    total = int(graph["total"])
    first, second, leaves = [list(map(int, level["values"])) for level in graph["levels"]]
    assert first[:3] == second[:3] == [0, total, 0]
    assert len(first) == len(second) == 4 and names[first[3]] == "total" and names[second[3]] == "benchRoot"
    values = {}
    assert len(leaves) % 4 == 0
    for offset in range(0, len(leaves), 4):
        shift, width, own, name = leaves[offset:offset + 4]
        assert shift == 0 and width == own and names[name] not in values, (name, leaves)
        values[names[name]] = own
    assert sum(values.values()) == total
    return values


def validate(graph, base, first, count, kind):
    actual = self_values(graph)
    expected = Counter()
    for index in range(first + kind, first + count, 2):
        _, values = profile(index, base + index * STEP_NS)
        expected.update(values)
    assert actual == expected, (first, count, KINDS[kind], actual, expected)
    return hashlib.sha256(json.dumps(actual, sort_keys=True).encode()).hexdigest()


def recovery(client, args):
    digest = hashlib.sha256()
    for first in range(0, args.profiles + WARMUP, BATCH):
        for kind in (0, 1):
            graph, _, _ = client.query(args.start_ns, first, BATCH, kind)
            digest.update(bytes.fromhex(validate(graph, args.start_ns, first, BATCH, kind)))
    return {"verified_profiles": args.profiles + WARMUP, "verification_sha256": digest.hexdigest(),
            "storage": storage_snapshot("/volume")}


def marker(client, expected):
    raw, flush_ns = client.request(FLUSH, b"", "application/proto")
    assert raw == b"", raw
    cutoff = time.monotonic() + 20
    while time.monotonic() < cutoff:
        blocks = []
        for path in sorted(Path("/volume/db").glob("*/local/*/meta.json")):
            metadata = json.loads(path.read_text())
            files = metadata["files"]
            if all((path.parent / file["relPath"]).is_file() for file in files):
                blocks.append({"path": str(path.relative_to("/volume")),
                               "profiles": metadata["stats"]["numProfiles"],
                               "files": len(files)})
        count = sum(block["profiles"] for block in blocks)
        if count == expected:
            return {"flush_ns": flush_ns, "profiles": count, "blocks": blocks}
        time.sleep(0.05)
    raise AssertionError(("profile blocks did not publish", blocks, expected))


def ingest(client, args):
    batches = [build_batch(start, BATCH, args.start_ns) for start in range(0, args.profiles + WARMUP, BATCH)]
    warmup, measured = batches[:WARMUP // BATCH], batches[WARMUP // BATCH:]
    digest = hashlib.sha256()
    for body, _ in warmup + measured:
        digest.update(len(body).to_bytes(8, "big"))
        digest.update(body)
    for body, _ in warmup:
        client.push(body)
    with Phase() as idle:
        time.sleep(0.25)
    before = storage_snapshot("/volume")
    with Phase() as complete:
        with Phase() as native:
            acks = [client.push(body) for body, _ in measured]
        if args.engine == "pyroscope":
            ack_storage = storage_snapshot("/volume")
            boundary = marker(client, args.profiles + WARMUP)
    if args.engine == "artemis":
        ack_storage = storage_snapshot("/volume")
        boundary = None
    return {
        "idle": idle.result(), "native": native.result(), "through_marker": complete.result(), "ack_ns": acks,
        "wire_sha256": digest.hexdigest(), "measured_profiles": args.profiles,
        "raw_pprof_bytes": sum(size for _, size in measured),
        "wire_bytes": sum(len(body) for body, _ in measured),
        "storage_before": before, "storage_after_ack": ack_storage,
        "storage_at_marker": storage_snapshot("/volume"), "marker": boundary,
    }


def queries(client, args):
    rng = random.Random(SEED)
    schedule = [(WARMUP + rng.randrange(args.profiles // BATCH) * BATCH, i % 2)
                for i in range(args.queries + 32)]
    for first, kind in schedule[:32]:
        validate(client.query(args.start_ns, first, BATCH, kind)[0], args.start_ns, first, BATCH, kind)
    with Phase() as phase:
        responses = [client.query(args.start_ns, first, BATCH, kind) for first, kind in schedule[32:]]
    samples = []
    for (first, kind), (graph, elapsed, length) in zip(schedule[32:], responses, strict=True):
        samples.append({"first": first, "type": KINDS[kind], "latency_ns": elapsed, "bytes": length,
                        "sha256": validate(graph, args.start_ns, first, BATCH, kind)})
    return {"phase": phase.result(), "samples": samples}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("phase", choices=["ingest", "recovery", "query"])
    parser.add_argument("--engine", choices=["artemis", "pyroscope"], required=True)
    parser.add_argument("--profiles", type=int, required=True)
    parser.add_argument("--queries", type=int, required=True)
    parser.add_argument("--start-ns", type=int, required=True)
    args = parser.parse_args()
    client = Client(args.engine)
    ready = client.wait_ready()
    result = {"ingest": ingest, "recovery": recovery, "query": queries}[args.phase](client, args)
    print(json.dumps({"readiness_poll_ns": ready, **result}))


if __name__ == "__main__":
    main()
