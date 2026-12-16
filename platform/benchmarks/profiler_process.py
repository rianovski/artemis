#!/usr/bin/env python3
"""Measure fork/exec/wait with and without the lifecycle ring collector."""

import argparse
import json
import os
import platform
from statistics import median
import subprocess
import sys

from profiler_offcpu import digest


WORKER = """
import json, os, resource, sys, time
sys.stdin.buffer.read(1)
wall = time.perf_counter_ns()
cpu = time.process_time_ns()
durations = []
children = []
for _ in range(160):
    started = time.perf_counter_ns()
    pid = os.fork()
    if pid == 0:
        os.execv("/usr/bin/true", ["true"])
    children.append(pid)
    assert os.waitpid(pid, 0) == (pid, 0)
    durations.append(time.perf_counter_ns() - started)
usage = resource.getrusage(resource.RUSAGE_CHILDREN)
print(json.dumps({"wall_ns": time.perf_counter_ns() - wall,
                  "parent_cpu_ns": time.process_time_ns() - cpu,
                  "child_cpu_ns": round((usage.ru_utime + usage.ru_stime) * 1e9),
                  "durations_ns": durations, "children": children}))
"""


def measure(profiler, probe, enabled, cpu):
    with subprocess.Popen([sys.executable, "-c", WORKER], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as worker:
        os.sched_setaffinity(worker.pid, {cpu})
        collector = None
        try:
            if enabled:
                collector = subprocess.Popen(
                    [profiler, "--process-events", "--process-cgroup", "--pid", str(worker.pid),
                     "--object", probe, "--duration", "5", "--notify-ready"],
                    stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                )
                ready = json.loads(collector.stderr.readline())
                assert ready["event"] == "capture_ready" and ready["cap_eff"] == 0, ready
            output, error = worker.communicate(input=b"1", timeout=10)
            assert worker.returncode == 0, error
            result = json.loads(output)
            ordered = sorted(result["durations_ns"])
            assert len(ordered) == 160
            result["cycle_p95_ns"] = ordered[(len(ordered) * 95 + 99) // 100 - 1]
            children = result.pop("children")
            if collector:
                output, error = collector.communicate(timeout=8)
                assert collector.returncode == 0, error
                capture = json.loads(output)
                assert capture["target_exited"] and not capture["incomplete"], capture["counters"]
                events = capture["events"]
                forks = {event["related_host_tid"] for event in events
                         if event["namespace_tgid"] == worker.pid and event["event"] == "fork"}
                by_pid = {}
                for event in events:
                    by_pid.setdefault(event["namespace_tgid"], []).append(event)
                assert len(forks) == len(children) == 160
                for child in children:
                    rows = by_pid[child]
                    assert [row["event"] for row in rows] == ["exec", "exit"], rows
                    assert rows[0]["host_tid"] in forks and rows[1]["exit_status_raw"] == 0
                assert by_pid[worker.pid][-1]["event"] == "exit"
                result["collector"] = {key: capture[key] for key in (
                    "kernel", "elapsed_ns", "process_cpu_ns_before_output",
                    "process_peak_rss_bytes_before_output", "counters",
                )}
                result["collector"]["setup_wall_ns"] = ready["setup_wall_ns"]
                result["verified_children"] = len(children)
            return result
        finally:
            if collector and collector.poll() is None:
                collector.wait(timeout=8)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profiler", default="/workspace/target/release/artemis-profiler")
    parser.add_argument("--object", default="/process.bpf.o")
    parser.add_argument("--runs", type=int, default=7)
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
    for key in ("wall_ns", "parent_cpu_ns", "child_cpu_ns", "cycle_p95_ns"):
        baseline = [pair["baseline"][key] for pair in pairs]
        capture = [pair["capture"][key] for pair in pairs]
        summary[key] = {"baseline_median": median(baseline), "capture_median": median(capture),
                        "paired_median_delta": median(right - left for left, right in zip(baseline, capture))}
    print(json.dumps({"architecture": platform.machine(), "kernel": platform.release(), "worker_cpu": cpu,
                      "iterations": 160, "profiler_sha256": digest(args.profiler),
                      "probe_sha256": digest(args.object), "measurement": summary, "pairs": pairs}))


if __name__ == "__main__":
    main()
