#!/usr/bin/env python3
"""Run concurrent mixed-signal writes and independently read every acknowledged record."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import gzip
import hashlib
import json
import math
import random
import time
from urllib.parse import urlencode

from logs_smoke import otlp as log_otlp
from metrics_smoke import field, remote_write
from profiles_smoke import cpu_profile
from traces_smoke import make_trace

from probe import PROFILE_CONTENT, PROTO, REMOTE_WRITE, log_values, ok, profiles, request, token, trace_lookup

TENANTS = ("alpha", "beta")
COUNTS = {"metrics": 160, "traces": 32, "logs": 32, "profiles": 32}
METRICS_PER_PUSH = 4
PRE_ADMISSION_ERRORS = {
    b"tenant inflight budget exhausted", b"global inflight budget exhausted",
    b"tenant queue full or closed", b"tenant buffered-byte budget exhausted",
}


def workloads(base):
    jobs, expected = [], {}
    base_ms = base // 1_000_000
    for tenant_index, tenant in enumerate(TENANTS):
        client = token(tenant, "client")
        wanted = expected[tenant] = {"metrics": {}, "traces": {}, "logs": [], "profiles": {}}
        for index in range(COUNTS["metrics"]):
            start = base_ms + index * METRICS_PER_PUSH
            values = [(start + offset, float((tenant_index * 2 - 1) * (1 + index * 4 + offset)))
                      for offset in range(METRICS_PER_PUSH)]
            wanted["metrics"].update(values)
            jobs.append(("metrics", tenant, "gateway", "/api/v1/write",
                         remote_write(values), client, REMOTE_WRITE, 204))
        for index in range(COUNTS["traces"]):
            identity = base + tenant_index * 1000 + index
            trace_id, body = make_trace(identity, base + index * 1_000_000)
            wanted["traces"][trace_id] = identity
            jobs.append(("traces", tenant, "gateway", "/v1/traces", gzip.compress(body),
                         client, PROTO | {"Content-Encoding": "gzip"}, 200))
        for index in range(COUNTS["logs"]):
            timestamp = base + tenant_index * 100_000_000 + index * 1_000_000
            wanted["logs"].append(str(timestamp))
            jobs.append(("logs", tenant, "gateway", "/v1/logs", log_otlp(timestamp), client, PROTO, 200))
        for index in range(COUNTS["profiles"]):
            timestamp = base + tenant_index * 100_000_000 + index * 1_000_000
            raw = cpu_profile(timestamp, 1_000_000 + (tenant_index + 1) * 1000 + index)
            wanted["profiles"][str(timestamp)] = hashlib.sha256(raw).hexdigest()
            jobs.append(("profiles", tenant, "profiles", "/api/v1/profiles?name=process_cpu&service_name=kube-load",
                         gzip.compress(raw), token(tenant, "profile"), PROFILE_CONTENT, 200))
    random.Random(19071).shuffle(jobs)
    return jobs, expected


def submit(job, *, allow_admission_retries=False):
    kind, tenant, target, path, body, bearer, headers, expected = job
    observations = []
    for attempt in range(12):
        started = time.perf_counter_ns()
        status, response = request(target, path, body, bearer, headers)
        elapsed = time.perf_counter_ns() - started
        observations.append({"status": status, "elapsed_ns": elapsed})
        if status == expected:
            return {"kind": kind, "tenant": tenant, "attempts": observations}
        # Match the gateway's protobuf status messages for rejection before enqueue.
        # An upstream or transport failure can leave delivery ambiguous.
        rejected_before_enqueue = (allow_admission_retries and target == "gateway" and status == 503
                                  and any(response == field(2, message) for message in PRE_ADMISSION_ERRORS))
        assert status == 429 or rejected_before_enqueue, (kind, tenant, status, response[:400])
        time.sleep(min(0.25, 0.02 * (attempt + 1)))
    raise AssertionError((kind, tenant, "throttling persisted through retry budget"))


def verify(expected, base, kinds=COUNTS):
    for tenant, wanted in expected.items():
        if "metrics" in kinds:
            start = base // 1_000_000
            end = start + COUNTS["metrics"] * METRICS_PER_PUSH
            at = f"{end // 1000}.{end % 1000:03}"
            path = "/api/v1/query?" + urlencode({"query": "crash_probe[2s]", "time": at})
            payload = json.loads(ok(request("metrics", path, bearer=token(tenant, "reader"))))
            actual = {round(timestamp * 1000): float(value) for row in payload["data"]["result"]
                      for timestamp, value in row["values"] if start <= round(timestamp * 1000) < end}
            assert actual == wanted["metrics"], (tenant, len(actual))
        if "traces" in kinds:
            for trace_id, identity in wanted["traces"].items():
                trace = json.loads(ok(trace_lookup(tenant, trace_id)))
                names = sorted(span["name"] for batch in trace["batches"] for scope in batch["scopeSpans"]
                               for span in scope["spans"])
                assert names == [f"durable-{identity}-{span}" for span in range(1, 5)]
                other = next(name for name in TENANTS if name != tenant)
                assert trace_lookup(other, trace_id)[0] == 404
        if "logs" in kinds:
            events = log_values(tenant, base, base + 200_000_000)
            assert [row[0] for row in events] == wanted["logs"]
            assert all(row[1] == "checkout from OTLP" for row in events)
        if "profiles" in kinds:
            rows = profiles(tenant, base, base + 200_000_000)
            observed = {}
            for row in rows:
                body = ok(request("profiles", "/api/v1/profiles/" + row["id"], bearer=token(tenant, "reader")))
                observed[row["time_nanos"]] = hashlib.sha256(gzip.decompress(body)).hexdigest()
            assert observed == wanted["profiles"], (tenant, len(observed))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--workers", type=int, default=24, choices=(8, 16, 24, 32))
    parser.add_argument("--require-throttling", action="store_true")
    args = parser.parse_args()
    base = time.time_ns() // 1_000_000 * 1_000_000 - 2_000_000_000
    jobs, expected = workloads(base)
    started = time.perf_counter_ns()
    with ThreadPoolExecutor(max_workers=args.workers) as executor:
        raw = list(executor.map(submit, jobs))
    write_ns = time.perf_counter_ns() - started
    verify_start = time.perf_counter_ns()
    verify(expected, base)
    verify_ns = time.perf_counter_ns() - verify_start
    summary = {}
    for kind in COUNTS:
        records = [entry["attempts"] for entry in raw if entry["kind"] == kind]
        latencies = sorted(record[-1]["elapsed_ns"] for record in records)
        summary[kind] = {
            "writes": len(records),
            "statuses": dict(Counter(attempt["status"] for record in records for attempt in record)),
            "ack_ms": {f"p{percentile}": latencies[math.ceil(len(latencies) * percentile / 100) - 1] / 1e6
                       for percentile in (50, 95, 99)},
        }
    throttled = sum(row["statuses"].get(429, 0) for row in summary.values())
    if args.require_throttling:
        assert throttled > 0, "load did not reach a throttling boundary"
    print(json.dumps({
        "workers": args.workers, "base_ns": base, "writes": len(raw), "write_window_ns": write_ns,
        "verification_window_ns": verify_ns, "throttled_attempts": throttled,
        "verified": {"metrics_points": 2 * COUNTS["metrics"] * METRICS_PER_PUSH,
                     **{kind: 2 * COUNTS[kind] for kind in ("traces", "logs", "profiles")}},
        "summary": summary, "attempts": raw,
    }))


if __name__ == "__main__":
    main()
