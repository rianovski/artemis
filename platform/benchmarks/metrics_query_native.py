#!/usr/bin/env python3
"""Query latency of Artemis and VictoriaMetrics on one Linux host, without Docker.

Each engine runs alone, pinned to its own two CPUs, on a fresh directory; the
driver has a CPU to itself. Every answer is decoded, and those with a closed
form are checked against it. All answers are also reduced to a checksum, so two
Artemis builds can be compared for equal results. See metrics-service.md.
"""
import argparse
import base64
import hashlib
import http.client
import json
import math
import os
from pathlib import Path
import platform
import secrets
import shutil
import statistics
import struct
import subprocess
import tempfile
import time
from urllib.parse import urlencode

from metrics_service_driver import message, metric_name, sample_value, varint

TOKEN = secrets.token_urlsafe(32)
TICKS = os.sysconf("SC_CLK_TCK")


class Shape:
    """A data set and the queries asked of it."""

    def __init__(self, name, series, points, interval, now):
        self.name, self.series, self.points, self.interval = name, series, points, interval
        self.base = (now - points * interval) // 60 * 60
        self.end = self.base + (points - 1) * interval

    def expected_sum(self, index):
        return sum(sample_value(series, index) for series in range(0, self.series, 8))

    def queries(self):
        end = self.end
        group = '{job="benchmark",group="0"}'
        cases = [
            ("selector, instant", '{job="benchmark",sid="0000"}', None),
            ("sum, instant", f"sum({group})", None),
            ("sum, 16 steps", f"sum({group})", (end - 15, 1)),
        ]
        if self.interval > 1:
            hour = (end - 3600, 60)
            cases = cases[:2] + [
                ("sum, 1 h", f"sum({group})", hour),
                ("rate by group, 1 h", 'sum by (group) (rate(bench_counter_total[5m]))', hour),
                ("rate per series, 1 h", 'rate(bench_counter_total{group="0"}[5m])', hour),
                ("max by group, 1 h", 'max by (group) (max_over_time(bench_gauge[5m]))', hour),
            ]
        return cases

    def check(self, name, data):
        """Holds the answers with a closed form to it."""
        if name == "selector, instant":
            assert float(data["result"][0]["value"][1]) == sample_value(0, self.points - 1), data
        elif name == "sum, instant":
            assert float(data["result"][0]["value"][1]) == self.expected_sum(self.points - 1), data
        elif name in ("sum, 16 steps", "sum, 1 h"):
            for at, value in data["result"][0]["values"]:
                index = (round(at) - self.base) // self.interval
                assert float(value) == self.expected_sum(index), (at, value)
        else:
            assert data["result"], (name, data)

    def writes(self, chunk_series=500, chunk_points=60):
        labels = []
        for series in range(self.series):
            pairs = {"__name__": metric_name(series), "group": str(series % 8), "instance": f"host-{series // 4}", "job": "benchmark", "sid": f"{series:04}"}
            labels.append(b"".join(message(1, message(1, key.encode()) + message(2, value.encode())) for key, value in sorted(pairs.items())))
        times = [b"\x10" + varint((self.base + index * self.interval) * 1000) for index in range(self.points)]
        for first in range(0, self.points, chunk_points):
            indexes = range(first, min(first + chunk_points, self.points))
            for low in range(0, self.series, chunk_series):
                body = bytearray()
                for series in range(low, min(low + chunk_series, self.series)):
                    samples = b"".join(message(2, b"\x09" + struct.pack("<d", sample_value(series, index)) + times[index]) for index in indexes)
                    body += message(1, labels[series] + samples)
                length = len(body) - 1
                width = (length.bit_length() + 7) // 8
                yield varint(len(body)) + bytes([(59 + width) << 2]) + length.to_bytes(width, "little") + body


class Server:
    def __init__(self, engine, binary, directory, cpus, dialect):
        self.engine = engine
        victoria = engine == "victoria"
        self.port = 8428 if victoria else 9009
        self.authorization = "Basic " + base64.b64encode(f"benchmark:{TOKEN}".encode()).decode() if victoria else "Bearer " + TOKEN
        if victoria:
            command = [binary, f"-storageDataPath={directory}/data", "-httpListenAddr=127.0.0.1:8428", "-httpAuth.username=benchmark", f"-httpAuth.password={TOKEN}", "-retentionPeriod=1d", "-search.disableCache", "-search.latencyOffset=0s", "-sortLabels", "-search.maxConcurrentRequests=2", "-dedup.minScrapeInterval=0s"]
        else:
            storage = engine.removeprefix("artemis-")
            # The journal store holds at most a million points.
            points = 1_000_000 if storage == "journal" else 5_000_000
            config = Path(directory) / "metrics.toml"
            config.write_text(f'''bind = "127.0.0.1:9009"
admin_bind = "127.0.0.1:9010"
data_dir = "{directory}/data"
retention_secs = 86400
maintenance_interval_secs = 3600
max_inflight_requests = 256
max_tenant_requests = 256
dialect = "{dialect}"
[cache]
enabled = false
[query]
max_input_points = 10000000
max_input_bytes = 4294967296
max_work = 1000000000
[limits]
storage = "{storage}"
max_batch_bytes = 16777216
max_wal_bytes = 268435456
max_batch_points = 100000
max_tenant_points = {points}
max_total_points = {points}
max_tenant_series = 20000
max_total_series = 20000
max_tenant_state_bytes = 134217728
max_total_state_bytes = 268435456
[[credentials]]
tenant = "benchmark"
token_sha256 = "{hashlib.sha256(TOKEN.encode()).hexdigest()}"
access = "read_write"
''')
            command = [binary, "--config", str(config)]
        self.log = open(Path(directory) / "server.log", "w")
        # GOMAXPROCS follows the affinity mask, as Tokio's worker count does.
        self.process = subprocess.Popen(["taskset", "-c", cpus, *command], stdout=self.log, stderr=self.log)
        self.connection = http.client.HTTPConnection("127.0.0.1", self.port, timeout=60)
        error = "the process exited"
        for _ in range(100):
            if self.process.poll() is not None:
                break
            try:
                self.request("/api/v1/query?query=1")
                return
            except (OSError, http.client.HTTPException, AssertionError) as problem:
                error = problem
                self.connection.close()
                time.sleep(0.1)
        self.stop()
        raise RuntimeError(f"not ready: {error}\n" + Path(directory, "server.log").read_text()[-2000:])

    def request(self, path, body=None):
        headers = {"Authorization": self.authorization}
        if body is not None:
            headers.update({"Content-Type": "application/x-protobuf", "Content-Encoding": "snappy", "X-Prometheus-Remote-Write-Version": "0.1.0"})
        started = time.perf_counter_ns()
        self.connection.request("POST" if body is not None else "GET", path, body, headers)
        response = self.connection.getresponse()
        data = response.read()
        elapsed = time.perf_counter_ns() - started
        assert 200 <= response.status < 300, (path, response.status, data[:300])
        return data, elapsed

    def cpu(self):
        fields = Path(f"/proc/{self.process.pid}/stat").read_text().rsplit(") ", 1)[1].split()
        return (int(fields[11]) + int(fields[12])) / TICKS

    def rss(self):
        for line in Path(f"/proc/{self.process.pid}/status").read_text().splitlines():
            if line.startswith("VmRSS"):
                return int(line.split()[1]) * 1024

    def stop(self):
        self.connection.close()
        self.process.terminate()
        try:
            self.process.wait(20)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
        self.log.close()


def quantile(values, fraction):
    values = sorted(values)
    return values[max(0, math.ceil(len(values) * fraction) - 1)]


def canonical(data):
    """The answer without the order of series, for a checksum."""
    rows = [(sorted(row["metric"].items()), row.get("value") or row.get("values")) for row in data["result"]]
    return json.dumps(sorted(rows, key=lambda row: row[0]))


def run(engine, binary, shape, args):
    directory = tempfile.mkdtemp(prefix="metrics-native-", dir=args.scratch)
    server = None
    try:
        server = Server(engine, binary, directory, args.server_cpus, args.dialect)
        for body in shape.writes():
            server.request("/api/v1/write", body)
        if engine == "victoria":
            server.request("/internal/force_flush")
        time.sleep(2)
        results = {}
        for name, expression, span in shape.queries():
            if span:
                start, step = span
                path = "/api/v1/query_range?" + urlencode({"query": expression, "start": start, "end": shape.end, "step": step})
            else:
                path = "/api/v1/query?" + urlencode({"query": expression, "time": shape.end})
            for _ in range(args.warmup):
                body, _ = server.request(path)
            data = json.loads(body)["data"]
            shape.check(name, data)
            checksum = hashlib.sha256(body).hexdigest()
            before, latencies, deadline = server.cpu(), [], time.monotonic() + args.seconds
            while time.monotonic() < deadline or len(latencies) < 20:
                again, elapsed = server.request(path)
                # Victoria reports its own execution time in each body.
                assert engine == "victoria" or hashlib.sha256(again).hexdigest() == checksum, name
                latencies.append(elapsed / 1e6)
            results[name] = {
                "query": expression,
                "requests": len(latencies),
                "p50_ms": round(quantile(latencies, 0.5), 4),
                "p99_ms": round(quantile(latencies, 0.99), 4),
                "cpu_ms_per_query": round((server.cpu() - before) * 1000 / len(latencies), 4),
                "response_bytes": len(body),
                "answer_sha256": hashlib.sha256(canonical(data).encode()).hexdigest(),
            }
        return {"queries": results, "rss_bytes_after": server.rss()}
    finally:
        if server:
            server.stop()
        shutil.rmtree(directory, ignore_errors=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--artemis", action="append", default=[], metavar="NAME=BINARY", help="an artemis-metrics build to measure; repeat to compare builds")
    parser.add_argument("--victoria", metavar="BINARY")
    parser.add_argument("--storage", default="tsdb,journal", help="Artemis storage kinds")
    parser.add_argument("--dialect", default="victoriametrics", help="Artemis query semantics; the default answers as VictoriaMetrics does")
    parser.add_argument("--shapes", default="small,dashboard")
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--warmup", type=int, default=20)
    parser.add_argument("--seconds", type=float, default=1.0, help="measured time per query and run")
    parser.add_argument("--server-cpus", default="0,1")
    parser.add_argument("--driver-cpu", type=int, default=2)
    parser.add_argument("--scratch")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    os.sched_setaffinity(0, {args.driver_cpu})
    now = int(time.time()) - 60
    shapes = {"small": Shape("small", 1024, 528, 1, now), "dashboard": Shape("dashboard", 8000, 280, 15, now)}
    engines = [(f"{name}/{storage}", "artemis-" + storage, binary) for name, binary in (item.split("=", 1) for item in args.artemis) for storage in args.storage.split(",")]
    if args.victoria:
        engines.append(("victoria", "victoria", args.victoria))
    cpu = next((line.split(":")[1].strip() for line in Path("/proc/cpuinfo").read_text().splitlines() if line.startswith("model name")), None)
    report = {
        "host": {"cpu": cpu, "cpus": os.cpu_count(), "machine": platform.machine(), "kernel": platform.release()},
        "settings": {"dialect": args.dialect, "runs": args.runs, "seconds": args.seconds, "warmup": args.warmup, "server_cpus": args.server_cpus},
        "binaries": {label: hashlib.sha256(Path(binary).read_bytes()).hexdigest() for label, _, binary in engines},
        "raw": [],
        "median": {},
    }
    for repetition in range(args.runs):
        for shape in args.shapes.split(","):
            # Alternate the order so drift of the host favours nobody.
            for label, engine, binary in engines if repetition % 2 == 0 else reversed(engines):
                if shape == "dashboard" and engine == "artemis-journal":
                    continue
                result = run(engine, binary, shapes[shape], args)
                report["raw"].append({"run": repetition, "shape": shape, "engine": label, **result})
                print(repetition, shape, label, {name: case["p50_ms"] for name, case in result["queries"].items()}, flush=True)
    for shape in args.shapes.split(","):
        for label, _, _ in engines:
            rows = [row["queries"] for row in report["raw"] if (row["shape"], row["engine"]) == (shape, label)]
            if not rows:
                continue
            report["median"][f"{shape} {label}"] = {name: {key: statistics.median(row[name][key] for row in rows) for key in ("p50_ms", "p99_ms", "cpu_ms_per_query")} for name in rows[0]}
    args.output.write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main()
