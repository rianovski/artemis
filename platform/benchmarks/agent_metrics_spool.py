#!/usr/bin/env python3
"""Measure local admission with and without a synced metrics spool."""

import argparse
import hashlib
import json
from pathlib import Path
import platform
import resource
from statistics import median
import sys
import tempfile
import threading
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tests" / "integration"))
from agent_metrics_spool import Collector, admit, agent, eventually, metric, payload


REQUESTS = 128
POINTS = 8


def measure(binary, root, durable, collector):
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    with agent(binary, root, root / "spool" if durable else None, collector, queue_items=512) as (process, port):
        durations = []
        started = time.perf_counter_ns()
        for _ in range(REQUESTS):
            body = payload("spool_benchmark", POINTS)
            request_start = time.perf_counter_ns()
            assert admit(port, body) == 200
            durations.append(time.perf_counter_ns() - request_start)
        admission_ns = time.perf_counter_ns() - started
        samples = REQUESTS * POINTS
        eventually(lambda: metric(port, "exported_samples_total") == samples and metric(port, "buffered_samples") == 0,
                   "expected all batches exported and released")
        delivered_ns = time.perf_counter_ns() - started
        status = Path(f"/proc/{process.pid}/status").read_text()
        peak_rss_kib = int(next(line.split()[1] for line in status.splitlines() if line.startswith("VmHWM:")))
        process.terminate()
        assert process.wait(timeout=4) == 0
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    ordered = sorted(durations)
    return {
        "accepted_and_exported_samples": samples,
        "admission_wall_ns": admission_ns,
        "export_observed_wall_ns": delivered_ns,
        "ack_p95_ns": ordered[(len(ordered) * 95 + 99) // 100 - 1],
        "agent_process_cpu_ns": round((after.ru_utime + after.ru_stime - before.ru_utime - before.ru_stime) * 1e9),
        "agent_peak_rss_bytes": peak_rss_kib * 1024,
        "ack_latencies_ns": durations,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("agent", type=Path)
    parser.add_argument("--runs", type=int, default=7)
    args = parser.parse_args()
    if not 1 <= args.runs <= 30:
        parser.error("runs must be between 1 and 30")
    binary = args.agent.resolve()
    pairs = []
    with Collector() as collector:
        collector.mode = "success"
        server = threading.Thread(target=collector.serve_forever, daemon=True)
        server.start()
        try:
            for index in range(args.runs):
                pair = {}
                order = (False, True) if index % 2 == 0 else (True, False)
                for durable in order:
                    with tempfile.TemporaryDirectory(prefix="artemis-spool-bench-") as directory:
                        key = "durable" if durable else "baseline"
                        pair[key] = measure(binary, Path(directory), durable, collector)
                        collector.received.clear()
                pairs.append(pair)
        finally:
            collector.shutdown()
            server.join(timeout=5)
    summary = {}
    for key in ("admission_wall_ns", "ack_p95_ns", "export_observed_wall_ns",
                "agent_process_cpu_ns", "agent_peak_rss_bytes"):
        baseline = [pair["baseline"][key] for pair in pairs]
        durable = [pair["durable"][key] for pair in pairs]
        summary[key] = {"baseline_median": median(baseline), "durable_median": median(durable),
                        "paired_median_delta": median(b - a for a, b in zip(baseline, durable))}
    with binary.open("rb") as file:
        digest = hashlib.file_digest(file, "sha256").hexdigest()
    print(json.dumps({"architecture": platform.machine(), "kernel": platform.release(),
                      "agent_sha256": digest, "requests_per_case": REQUESTS,
                      "samples_per_request": POINTS, "measurement": summary, "pairs": pairs}))


if __name__ == "__main__":
    main()
