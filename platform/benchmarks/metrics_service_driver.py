#!/usr/bin/env python3
"""Separate-process, epoch-fenced metrics workload and PID resource sampler."""
import argparse
import base64
import hashlib
import http.client
import json
import os
from pathlib import Path
import resource
import stat
import struct
import subprocess
import sys
import threading
import time
from urllib.parse import urlencode


def varint(value):
    encoded = bytearray()
    while value > 127:
        encoded.append((value & 127) | 128)
        value >>= 7
    encoded.append(value)
    return bytes(encoded)


def message(tag, payload):
    return varint(tag * 8 + 2) + varint(len(payload)) + payload


def metric_name(series):
    return "bench_counter_total" if series % 2 == 0 else "bench_gauge"


def sample_value(series, index):
    return float(index * 1000 + series) if series % 2 == 0 else ((index + series) % 1024) / 4.0


def remote_write(series_count, base_ms, index):
    protobuf = bytearray()
    for series in range(series_count):
        labels = {"__name__": metric_name(series), "group": str(series % 8), "instance": f"host-{series // 4}", "job": "benchmark", "sid": f"{series:04}"}
        encoded = b"".join(message(1, message(1, key.encode()) + message(2, value.encode())) for key, value in sorted(labels.items()))
        sample = b"\x09" + struct.pack("<d", sample_value(series, index)) + b"\x10" + varint(base_ms + index * 1000)
        protobuf.extend(message(1, encoded + message(2, sample)))
    # A legal raw-Snappy literal block, identical for both receivers.
    length = len(protobuf) - 1
    width = (length.bit_length() + 7) // 8
    literal = bytes([length << 2]) if length < 60 else bytes([(59 + width) << 2]) + length.to_bytes(width, "little")
    return varint(len(protobuf)) + literal + protobuf, len(protobuf)


def process_snapshot():
    fields = Path("/proc/1/stat").read_text().rsplit(") ", 1)[1].split()
    status = {}
    for line in Path("/proc/1/status").read_text().splitlines():
        key, _, value = line.partition(":")
        if key in {"VmRSS", "VmHWM", "Threads"}:
            status[key] = int(value.split()[0]) * (1024 if key.startswith("Vm") else 1)
    io = None
    try:
        io = {line.split(":")[0]: int(line.split(":")[1]) for line in Path("/proc/1/io").read_text().splitlines()}
    except PermissionError:
        pass
    return {"cpu_ticks": int(fields[11]) + int(fields[12]), "start_ticks": int(fields[19]), "rss_bytes": status.get("VmRSS"), "lifetime_hwm_bytes": status.get("VmHWM"), "threads": status.get("Threads"), "io": io}


def storage_snapshot(root):
    logical, allocated, files = 0, 0, 0
    seen = set()
    missing = 0
    for directory, _, names in os.walk(root, followlinks=False):
        for name in names:
            try:
                info = os.lstat(Path(directory) / name)
            except FileNotFoundError:
                missing += 1
                continue
            if not stat.S_ISREG(info.st_mode) or (info.st_dev, info.st_ino) in seen:
                continue
            seen.add((info.st_dev, info.st_ino))
            logical += info.st_size
            allocated += info.st_blocks * 512
            files += 1
    return {"logical_file_bytes": logical, "allocated_file_bytes": allocated, "unique_files": files, "files_removed_during_sample": missing}


class Phase:
    def __init__(self):
        self.stop = threading.Event()
        self.samples = []

    def __enter__(self):
        self.before = process_snapshot()
        self.started = time.perf_counter_ns()
        def sample():
            while not self.stop.wait(0.01):
                self.samples.append(process_snapshot())
        self.thread = threading.Thread(target=sample)
        self.thread.start()
        return self

    def __exit__(self, *unused):
        self.wall_ns = time.perf_counter_ns() - self.started
        self.stop.set()
        self.thread.join()
        self.after = process_snapshot()

    def result(self):
        io = None if self.before["io"] is None or self.after["io"] is None else {key: self.after["io"][key] - self.before["io"][key] for key in self.before["io"]}
        return {"wall_ns": self.wall_ns, "process_cpu_seconds": (self.after["cpu_ticks"] - self.before["cpu_ticks"]) / os.sysconf("SC_CLK_TCK"), "peak_sampled_rss_bytes": max(sample["rss_bytes"] for sample in [self.before, self.after, *self.samples]), "samples": len(self.samples), "before": self.before, "after": self.after, "process_io_delta": io}


class Client:
    def __init__(self, args):
        self.args = args
        token = os.environ["ARTEMIS_BENCHMARK_TOKEN"]
        self.authorization = "Bearer " + token if args.engine == "artemis" else "Basic " + base64.b64encode(("benchmark:" + token).encode()).decode()
        self.connection = http.client.HTTPConnection("127.0.0.1", args.port, timeout=30)
        self.admin = http.client.HTTPConnection("127.0.0.1", args.admin_port, timeout=30)

    def request(self, path, body=None, admin=False):
        connection = self.admin if admin else self.connection
        headers = {"Authorization": self.authorization}
        if body is not None:
            headers.update({"Content-Type": "application/x-protobuf", "Content-Encoding": "snappy", "X-Prometheus-Remote-Write-Version": "0.1.0", "User-Agent": "artemis-durable-epoch-benchmark/1"})
        start = time.perf_counter_ns()
        connection.request("POST" if body is not None else "GET", path, body, headers)
        response = connection.getresponse()
        data = response.read(16_777_217)
        latency = time.perf_counter_ns() - start
        assert len(data) <= 16_777_216, "benchmark response exceeds limit"
        assert 200 <= response.status < 300, (path, response.status, data[:256])
        return data, latency

    def query(self, expression, at, range_query=False, start=None):
        params = {"query": expression}
        if range_query:
            params.update({"start": str(start), "end": str(at), "step": "1"})
        else:
            params["time"] = str(at)
        body, latency = self.request(("/api/v1/query_range?" if range_query else "/api/v1/query?") + urlencode(params))
        data = json.loads(body)
        assert data["status"] == "success", data
        return data["data"], latency

    def barrier(self):
        if self.args.engine == "artemis":
            return None, 0
        body, elapsed = self.request("/snapshot/create")
        data = json.loads(body)
        assert data["status"] == "ok", data
        return data["snapshot"], elapsed

    def delete_snapshot(self, name):
        if name:
            self.request("/snapshot/delete?" + urlencode({"snapshot": name}))

    def allocations(self):
        body, _ = self.request("/metrics", admin=self.args.engine == "artemis")
        values = {}
        for line in body.decode().splitlines():
            if line.startswith(("artemis_allocator_", "go_memstats_mallocs_total ", "go_memstats_alloc_bytes_total ")):
                name, value = line.rsplit(" ", 1)
                if "{" not in name:
                    values[name] = float(value)
        return values or None

    def allocation_snapshot(self):
        if self.allocations() is None:
            return None
        # VM's runtime metric cache refreshes asynchronously. Apply the same idle
        # settling interval to both allocation-profiled implementations.
        time.sleep(1.1)
        return {"values": self.allocations(), "observed_ns": time.perf_counter_ns()}


def expected_sum(series_count, index):
    return sum(sample_value(series, index) for series in range(0, series_count, 8))


def verify(client, args):
    expected_points = args.series * (args.warmup + args.epochs) * 4
    count = 0
    for group in range(8):
        data, _ = client.query('{job="benchmark",group="' + str(group) + '"}[1d]', args.end_ms / 1000)
        actual_series = set()
        for row in data["result"]:
            series = int(row["metric"]["sid"])
            assert row["metric"]["__name__"] == metric_name(series)
            assert series not in actual_series and series % 8 == group
            actual_series.add(series)
            assert len(row["values"]) == (args.warmup + args.epochs) * 4, (series, len(row["values"]))
            for index, (timestamp, value) in enumerate(row["values"]):
                assert round(timestamp * 1000) == args.base_ms + index * 1000
                assert float(value) == sample_value(series, index), (series, index, value)
                count += 1
        assert len(actual_series) == len(range(group, args.series, 8)), (group, len(actual_series))
    assert count == expected_points, (count, expected_points)
    return {"verified_points": count, "verified_series": args.series}


def ingest(client, args):
    records = []
    checksum = hashlib.sha256()
    total_bytes = 0
    allocation_before = client.allocation_snapshot()
    with Phase() as warmup:
        for epoch in range(args.warmup):
            for slot in range(4):
                payload, _ = remote_write(args.series, args.base_ms, epoch * 4 + slot)
                client.request("/api/v1/write", payload)
            snapshot, _ = client.barrier()
            client.delete_snapshot(snapshot)
    with Phase() as measured:
        for epoch in range(args.warmup, args.warmup + args.epochs):
            # Encoding is excluded from per-epoch timers but remains in the driver budget.
            payloads = [remote_write(args.series, args.base_ms, epoch * 4 + slot) for slot in range(4)]
            start = time.perf_counter_ns()
            writes = []
            for payload, plain_bytes in payloads:
                checksum.update(payload)
                total_bytes += plain_bytes
                _, latency = client.request("/api/v1/write", payload)
                writes.append(latency)
            snapshot, fence_ns = client.barrier()
            durable_ns = time.perf_counter_ns() - start
            cleanup_start = time.perf_counter_ns()
            client.delete_snapshot(snapshot)
            records.append({"epoch": epoch, "write_http_ns": writes, "durable_epoch_ns": durable_ns, "barrier_http_ns": fence_ns, "snapshot_cleanup_ns": time.perf_counter_ns() - cleanup_start})
    with Phase() as settling:
        time.sleep(2)
    allocation_after = client.allocation_snapshot()
    allocation_delta = None if allocation_before is None or allocation_after is None else {key: allocation_after["values"][key] - value for key, value in allocation_before["values"].items() if key in allocation_after["values"]}
    return {"warmup": warmup.result(), "measured": measured.result(), "settling": settling.result(), "epochs": records, "measured_samples": args.series * args.epochs * 4, "warmup_samples": args.series * args.warmup * 4, "measured_plain_protobuf_bytes": total_bytes, "measured_snappy_sha256": checksum.hexdigest(), "allocation_delta_includes_warmup": allocation_delta, "allocation_before": allocation_before, "allocation_after": allocation_after, "storage": storage_snapshot(args.storage_root), **verify(client, args)}


def queries(client, args):
    # Cache-disabled, memory-resident fixed query mix, identical across receivers.
    rows = []
    end = args.end_ms / 1000
    final_index = (args.warmup + args.epochs) * 4 - 1
    alloc_before = client.allocation_snapshot()
    with Phase() as measured:
        for index in range(args.queries):
            family = index % 3
            if family == 0:
                data, latency = client.query('{job="benchmark",sid="0000"}', end)
                assert len(data["result"]) == 1 and float(data["result"][0]["value"][1]) == sample_value(0, final_index), data
            elif family == 1:
                data, latency = client.query('sum({job="benchmark",group="0"})', end)
                assert float(data["result"][0]["value"][1]) == expected_sum(args.series, final_index), data
            else:
                data, latency = client.query('sum({job="benchmark",group="0"})', end, range_query=True, start=end - 15)
                values = data["result"][0]["values"]
                assert len(values) == 16, len(values)
                for timestamp, value in values:
                    sample_index = min(final_index, (round(timestamp * 1000) - args.base_ms) // 1000)
                    assert float(value) == expected_sum(args.series, sample_index), (timestamp, value, sample_index)
            rows.append({"family": family, "latency_ns": latency})
    alloc_after = client.allocation_snapshot()
    allocation_delta = None if alloc_before is None or alloc_after is None else {key: alloc_after["values"][key] - value for key, value in alloc_before["values"].items() if key in alloc_after["values"]}
    return {"measured": measured.result(), "queries": rows, "allocation_delta": allocation_delta, "allocation_before": alloc_before, "allocation_after": alloc_after, "query_cache": "disabled", "filesystem_cache": "not dropped; memory-resident after correctness verification"}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("phase", choices=["ingest", "query", "verify", "idle", "metadata", "ready", "compact", "merge"])
    parser.add_argument("--binary")
    parser.add_argument("--config")
    parser.add_argument("--engine", choices=["artemis", "victoria"], required=True)
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--admin-port", type=int, required=True)
    parser.add_argument("--series", type=int, default=64)
    parser.add_argument("--epochs", type=int, default=128)
    parser.add_argument("--warmup", type=int, default=4)
    parser.add_argument("--queries", type=int, default=1000)
    parser.add_argument("--base-ms", type=int, required=True)
    parser.add_argument("--storage-root", required=True)
    args = parser.parse_args()
    assert 8 <= args.series <= 1024 and (args.warmup + args.epochs) * args.series * 4 <= 1_000_000
    args.end_ms = args.base_ms + (args.warmup + args.epochs) * 4 * 1000
    if args.phase == "compact":
        before = resource.getrusage(resource.RUSAGE_CHILDREN)
        started = time.perf_counter_ns()
        process = subprocess.run([args.binary, "--config", args.config, "--compact"], capture_output=True, text=True, check=True)
        elapsed = time.perf_counter_ns() - started
        after = resource.getrusage(resource.RUSAGE_CHILDREN)
        print(json.dumps({"phase":"compact", "cli":json.loads(process.stdout), "wall_ns":elapsed, "child_user_seconds":after.ru_utime-before.ru_utime, "child_system_seconds":after.ru_stime-before.ru_stime, "child_fork_inclusive_hwm_bytes":after.ru_maxrss*1024, "clock_ticks_per_second":os.sysconf("SC_CLK_TCK"), "storage":storage_snapshot(args.storage_root)}))
        return
    client = Client(args)
    if args.phase == "merge":
        assert args.engine == "victoria"
        with Phase() as measured:
            client.request("/internal/force_merge", body=b"")
            deadline = time.monotonic() + 2
            while time.monotonic() < deadline:
                time.sleep(0.05)
            body, _ = client.request("/metrics")
            assert "vm_active_force_merges 0\n" in body.decode(), "forced merge still active"
        result = {"observed_window": measured.result(), "storage": storage_snapshot(args.storage_root), "completion": "coordinator additionally checks the new successful merge log"}
    elif args.phase == "ready":
        deadline = time.monotonic() + 30
        while True:
            try:
                client.request("/readyz" if args.engine == "artemis" else "/health", admin=args.engine == "artemis")
                break
            except (OSError, http.client.HTTPException, AssertionError):
                client.connection.close(); client.admin.close()
                if time.monotonic() >= deadline:
                    raise
                time.sleep(0.01)
        snapshot = process_snapshot()
        uptime = float(Path("/proc/uptime").read_text().split()[0])
        result = {"process": snapshot, "process_start_to_ready_observed_seconds": uptime - snapshot["start_ticks"] / os.sysconf("SC_CLK_TCK")}
    elif args.phase == "ingest":
        result = ingest(client, args)
    elif args.phase == "query":
        result = queries(client, args)
    elif args.phase == "verify":
        result = verify(client, args)
    elif args.phase == "idle":
        with Phase() as measured:
            time.sleep(1)
        result = measured.result()
    else:
        result = {"kernel": os.uname().release, "architecture": os.uname().machine, "python_version": sys.version, "clock_ticks_per_second": os.sysconf("SC_CLK_TCK"), "process": process_snapshot(), "storage": storage_snapshot(args.storage_root)}
    print(json.dumps({"engine": args.engine, "phase": args.phase, **result}))


if __name__ == "__main__":
    main()
