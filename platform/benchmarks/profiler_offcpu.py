#!/usr/bin/env python3
"""Compare one fixed sleep workload with and without the scheduler probe."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
from statistics import median
import subprocess
import sys
import time


WORKER = """
import json, sys, time
sys.stdin.buffer.read(1)
wakes = []
started = time.perf_counter_ns()
cpu_started = time.process_time_ns()
for _ in range(256):
    before = time.perf_counter_ns()
    time.sleep(0.005)
    wakes.append(time.perf_counter_ns() - before)
print(json.dumps({"wall_ns": time.perf_counter_ns() - started,
                  "cpu_ns": time.process_time_ns() - cpu_started, "wakes_ns": wakes}))
"""


def measure(profiler, object_file, enabled, cpu):
    with subprocess.Popen([sys.executable, "-c", WORKER], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as worker:
        os.sched_setaffinity(worker.pid, {cpu})
        collector = None
        try:
            if enabled:
                collector = subprocess.Popen(
                    [profiler, "--off-cpu", "--pid", str(worker.pid), "--object", object_file,
                     "--kernel-stacks", "--duration", "1", "--notify-ready"],
                    stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                )
                ready = json.loads(collector.stderr.readline())
                assert ready["event"] == "capture_ready" and ready["cap_eff"] == 0, ready
            output, error = worker.communicate(input=b"1", timeout=10)
            assert worker.returncode == 0, error
            result = json.loads(output)
            ordered = sorted(result["wakes_ns"])
            assert len(ordered) == 256 and ordered[0] >= 5_000_000
            result["wake_p95_ns"] = ordered[(len(ordered) * 95 + 99) // 100 - 1]
            if collector:
                output, error = collector.communicate(timeout=6)
                assert collector.returncode == 0, error
                capture = json.loads(output)
                assert capture["off_cpu_ns"] > 500_000_000 and capture["sampled_intervals"] > 100
                assert capture["counters"]["aggregation_drops"] == 0 and capture["counters"]["start_drops"] == 0
                result["collector"] = {key: capture[key] for key in (
                    "kernel", "elapsed_ns", "process_cpu_ns_before_output",
                    "process_peak_rss_bytes_before_output", "off_cpu_ns", "sampled_intervals",
                    "pending_at_stop", "incomplete", "counters",
                )}
                result["collector"]["setup_wall_ns"] = ready["setup_wall_ns"]
            return result
        finally:
            if collector and collector.poll() is None:
                # The collector has already dropped UID and capabilities.
                collector.wait(timeout=8)


def digest(path):
    with Path(path).open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profiler", default="/workspace/target/release/artemis-profiler")
    parser.add_argument("--object", default="/offcpu.bpf.o")
    parser.add_argument("--runs", type=int, default=5)
    args = parser.parse_args()
    if not 1 <= args.runs <= 30:
        parser.error("runs must be between 1 and 30")
    cpu = min(os.sched_getaffinity(0))
    pairs = []
    for index in range(args.runs):
        order = (False, True) if index % 2 == 0 else (True, False)
        pair = {}
        for enabled in order:
            pair["capture" if enabled else "baseline"] = measure(args.profiler, args.object, enabled, cpu)
        pairs.append(pair)
    summary = {}
    for key in ("wall_ns", "cpu_ns", "wake_p95_ns"):
        baseline = [pair["baseline"][key] for pair in pairs]
        capture = [pair["capture"][key] for pair in pairs]
        summary[key] = {
            "baseline_median": median(baseline), "capture_median": median(capture),
            "paired_median_delta": median(right - left for left, right in zip(baseline, capture)),
        }
    print(json.dumps({
        "architecture": platform.machine(), "kernel": platform.release(), "worker_cpu": cpu,
        "workload": {"iterations": 256, "requested_sleep_ns": 5_000_000, "kernel_stacks": True},
        "profiler_sha256": digest(args.profiler), "probe_sha256": digest(args.object),
        "measurement": summary, "pairs": pairs,
    }))


if __name__ == "__main__":
    main()
