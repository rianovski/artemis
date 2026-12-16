#!/usr/bin/env python3
"""Verify mixed-signal ingestion across a single backend outage and recovery."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from functools import partial
import json
from pathlib import Path
import socket
import time

from load import COUNTS, TENANTS, submit, verify, workloads
from probe import request


def rejected(job):
    kind, tenant, target, path, body, bearer, headers, _ = job
    started = time.perf_counter_ns()
    try:
        status, response = request(target, path, body, bearer, headers)
    except (socket.gaierror, ConnectionRefusedError) as error:
        if kind != "profiles":
            raise
        status = type(error).__name__
    else:
        assert kind != "profiles" and status == 502, (kind, tenant, status, response[:400])
    return {"tenant": tenant, "failure": status, "elapsed_ns": time.perf_counter_ns() - started}


def run(stage, unavailable, base):
    jobs, expected = workloads(base)
    healthy = [kind for kind in COUNTS if kind != unavailable]
    kinds = healthy if stage == "during" else [unavailable]
    if stage == "before":
        kinds = list(COUNTS)
    started = time.perf_counter_ns()
    with ThreadPoolExecutor(max_workers=24) as workers, ThreadPoolExecutor(max_workers=2) as probes:
        failures = []
        if stage == "during":
            for tenant in TENANTS:
                job = next(job for job in jobs if job[:2] == (unavailable, tenant))
                failures.append(probes.submit(rejected, job))
        send = partial(submit, allow_admission_retries=True)
        attempts = list(workers.map(send, (job for job in jobs if job[0] in kinds)))
        failed = [future.result() for future in failures]
    writes_ns = time.perf_counter_ns() - started
    verified = list(COUNTS) if stage == "after" else kinds
    verify(expected, base, verified)
    return {"phase": stage, "backend": unavailable, "base_ns": base, "writes_ns": writes_ns,
            "writes": dict(Counter(row["kind"] for row in attempts)), "verified": verified,
            "unavailable_attempts": failed, "attempts": attempts}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("stage", choices=("before", "during", "after", "verify"))
    parser.add_argument("backend", choices=COUNTS)
    args = parser.parse_args()
    state = Path(f"/state/resilience-{args.backend}-{args.stage}.json")
    if args.stage == "verify":
        baseline = json.loads(state.with_name(f"resilience-{args.backend}-before.json").read_text())
        _, expected = workloads(baseline["base_ns"])
        verify(expected, baseline["base_ns"])
        print(json.dumps({"backend": args.backend, "before_outage_records_verified": True}))
        return
    if args.stage == "after":
        base = json.loads(state.with_name(f"resilience-{args.backend}-during.json").read_text())["base_ns"]
    else:
        base = time.time_ns() // 1_000_000 * 1_000_000 - 2_000_000_000
    result = run(args.stage, args.backend, base)
    state.write_text(json.dumps({"base_ns": base}))
    print(json.dumps(result))


if __name__ == "__main__":
    main()
