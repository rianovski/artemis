#!/usr/bin/env python3
"""Measure loopback UDP DNS round trips with and without the DNS probe."""

import argparse
import json
import os
from pathlib import Path
import platform
import socket
from statistics import median
import subprocess
import sys
import threading

from profiler_offcpu import digest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tests" / "compatibility"))
from dns_e2e import serve


WORKER = r"""
import json, os, socket, struct, sys, time
assert os.read(0, 1) == b'1'
peer = ('127.0.0.1', int(sys.argv[1]))
durations = []
with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
    sock.settimeout(2)
    sock.connect(peer)
    wall = time.perf_counter_ns()
    cpu = time.process_time_ns()
    for txid in range(256, 512):
        started = time.perf_counter_ns()
        question = struct.pack('!6H', txid, 0x0100, 1, 0, 0, 0) + b'\0\0\1\0\1'
        sock.send(question)
        data = sock.recv(512)
        assert struct.unpack_from('!2H', data) == (txid, 0x8180), data
        durations.append(time.perf_counter_ns() - started)
    print(json.dumps({"wall_ns": time.perf_counter_ns() - wall,
                      "cpu_ns": time.process_time_ns() - cpu, "durations_ns": durations}))
"""


def measure(profiler, probe, enabled, cpu, port):
    with subprocess.Popen([sys.executable, "-c", WORKER, str(port)], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as worker:
        os.sched_setaffinity(worker.pid, {cpu})
        collector = None
        try:
            if enabled:
                collector = subprocess.Popen(
                    [profiler, "--dns", "--pid", str(worker.pid), "--dns-port", str(port),
                     "--object", probe, "--duration", "5", "--notify-ready"],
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
            result["round_trip_p95_ns"] = ordered[(len(ordered) * 95 + 99) // 100 - 1]
            if collector:
                output, error = collector.communicate(timeout=8)
                assert collector.returncode == 0, error
                capture = json.loads(output)
                assert capture["target_exited"] and not capture["incomplete"], capture
                assert len(capture["events"]) == 256 and capture["pending_at_stop"] == 0, capture["counters"]
                for event in capture["events"]:
                    assert event["namespace_tgid"] == worker.pid and event["duration_ns"] > 0
                    assert (event["resolver_ip"], event["resolver_port"], event["rcode"]) == ("127.0.0.1", port, 0)
                result["collector"] = {key: capture[key] for key in (
                    "kernel", "elapsed_ns", "process_cpu_ns_before_output",
                    "process_peak_rss_bytes_before_output", "counters",
                )}
                result["collector"]["setup_wall_ns"] = ready["setup_wall_ns"]
            return result
        finally:
            if collector and collector.poll() is None:
                collector.wait(timeout=8)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profiler", default="/workspace/target/release/artemis-profiler")
    parser.add_argument("--object", default="/dns.bpf.o")
    parser.add_argument("--runs", type=int, default=7)
    args = parser.parse_args()
    if not 1 <= args.runs <= 30:
        parser.error("runs must be between 1 and 30")
    cpu = min(os.sched_getaffinity(0))
    pairs = []
    stopped = threading.Event()
    errors = []
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as resolver:
        resolver.bind(("127.0.0.1", 0))
        resolver.settimeout(0.1)
        port = resolver.getsockname()[1]
        server = threading.Thread(target=serve, args=(resolver, stopped, errors))
        server.start()
        try:
            for index in range(args.runs):
                order = (False, True) if index % 2 == 0 else (True, False)
                pair = {}
                for enabled in order:
                    pair["capture" if enabled else "baseline"] = measure(args.profiler, args.object, enabled, cpu, port)
                pairs.append(pair)
        finally:
            stopped.set()
            server.join(timeout=2)
    assert not errors, errors
    summary = {}
    for key in ("wall_ns", "cpu_ns", "round_trip_p95_ns"):
        baseline = [pair["baseline"][key] for pair in pairs]
        capture = [pair["capture"][key] for pair in pairs]
        summary[key] = {"baseline_median": median(baseline), "capture_median": median(capture),
                        "paired_median_delta": median(right - left for left, right in zip(baseline, capture))}
    print(json.dumps({"architecture": platform.machine(), "kernel": platform.release(), "worker_cpu": cpu,
                      "iterations": 256, "profiler_sha256": digest(args.profiler),
                      "probe_sha256": digest(args.object), "measurement": summary, "pairs": pairs}))


if __name__ == "__main__":
    main()
