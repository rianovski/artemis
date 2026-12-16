#!/usr/bin/env python3
"""Compare loopback TCP workloads with and without the selected probe."""

import argparse
import json
import os
import platform
import socket
from statistics import median
import subprocess
import sys

from profiler_offcpu import digest


WORKER = """
import json, os, socket, sys, time
os.read(0, 1)
port = int(sys.argv[1])
send = sys.argv[2] == 'io'
started = time.perf_counter_ns()
cpu = time.process_time_ns()
durations = []
for _ in range(256):
    before = time.perf_counter_ns()
    with socket.socket() as sock:
        sock.connect(('127.0.0.1', port))
        if send:
            assert sock.send(b'x' * 16) == 16
        durations.append(time.perf_counter_ns() - before)
print(json.dumps({'wall_ns': time.perf_counter_ns()-started,
                  'cpu_ns': time.process_time_ns()-cpu, 'durations_ns': durations}))
"""


def measure(profiler, probe, enabled, cpu, mode, latency_key):
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen(512)
        port = listener.getsockname()[1]
        with subprocess.Popen([sys.executable, "-c", WORKER, str(port), mode], stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE) as worker:
            os.sched_setaffinity(worker.pid, {cpu})
            collector = None
            try:
                if enabled:
                    collector = subprocess.Popen(
                        [profiler, "--network-io" if mode == "io" else "--tcp-connect",
                         "--pid", str(worker.pid), "--object", probe,
                         "--duration", "5", "--notify-ready"],
                        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                    )
                    line = collector.stderr.readline()
                    assert line.startswith("{"), line + collector.stderr.read()
                    ready = json.loads(line)
                    assert ready["event"] == "capture_ready" and ready["cap_eff"] == 0, ready
                output, error = worker.communicate(input=b"1", timeout=10)
                assert worker.returncode == 0, error
                result = json.loads(output)
                ordered = sorted(result["durations_ns"])
                assert len(ordered) == 256
                result[latency_key] = ordered[(len(ordered) * 95 + 99) // 100 - 1]
                if collector:
                    output, error = collector.communicate(timeout=8)
                    assert collector.returncode == 0, error
                    capture = json.loads(output)
                    assert capture["target_exited"]
                    if mode == "io":
                        [send] = [row for row in capture["rows"] if row["successful_calls"]]
                        assert send == {"socket_family": "ipv4", "protocol": "tcp", "direction": "send",
                                        "bytes": 4096, "successful_calls": 256, "failed_calls": 0}, capture
                    else:
                        assert not capture["incomplete"] and capture["pending_at_stop"] == 0, capture["counters"]
                        assert len(capture["events"]) == 256, capture["counters"]
                        for event in capture["events"]:
                            assert event["namespace_tgid"] == worker.pid and event["outcome"] == "established"
                            assert event["destination_ip"] == "127.0.0.1" and event["destination_port"] == port
                    result["collector"] = {key: capture[key] for key in (
                        "kernel", "elapsed_ns", "process_cpu_ns_before_output",
                        "process_peak_rss_bytes_before_output", "rows" if mode == "io" else "counters",
                    )}
                    result["collector"]["setup_wall_ns"] = ready["setup_wall_ns"]
                return result
            finally:
                if collector and collector.poll() is None:
                    collector.wait(timeout=8)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profiler", default="/workspace/target/release/artemis-profiler")
    parser.add_argument("--object")
    parser.add_argument("--mode", choices=("connect", "io"), default="connect")
    parser.add_argument("--runs", type=int, default=7)
    args = parser.parse_args()
    if not 1 <= args.runs <= 30:
        parser.error("runs must be between 1 and 30")
    cpu = min(os.sched_getaffinity(0))
    probe = args.object or ("/network-io.bpf.o" if args.mode == "io" else "/tcp.bpf.o")
    latency_key = "connect_send_p95_ns" if args.mode == "io" else "connect_p95_ns"
    pairs = []
    for index in range(args.runs):
        order = (False, True) if index % 2 == 0 else (True, False)
        pair = {}
        for enabled in order:
            pair["capture" if enabled else "baseline"] = measure(args.profiler, probe, enabled, cpu,
                                                                 args.mode, latency_key)
        pairs.append(pair)
    summary = {}
    for key in ("wall_ns", "cpu_ns", latency_key):
        baseline = [pair["baseline"][key] for pair in pairs]
        capture = [pair["capture"][key] for pair in pairs]
        summary[key] = {"baseline_median": median(baseline), "capture_median": median(capture),
                        "paired_median_delta": median(right - left for left, right in zip(baseline, capture))}
    print(json.dumps({"architecture": platform.machine(), "kernel": platform.release(), "worker_cpu": cpu,
                      "iterations": 256, "mode": args.mode, "profiler_sha256": digest(args.profiler),
                      "probe_sha256": digest(probe), "measurement": summary, "pairs": pairs}))


if __name__ == "__main__":
    main()
