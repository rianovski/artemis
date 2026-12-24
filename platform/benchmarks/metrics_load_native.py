#!/usr/bin/env python3
"""Writes and many clients: Artemis and VictoriaMetrics on one Linux host, without Docker.

Two questions the latency benchmark (metrics_query_native.py) leaves open: what
a stream of small scrape-shaped writes costs in CPU and memory, and what
happens to query latency when many dashboards ask at once. Each engine runs
alone on its own two CPUs; the clients share the others.
"""
import argparse
import hashlib
import json
import multiprocessing
import os
from pathlib import Path
import shutil
import statistics
import tempfile
import threading
import time
from urllib.parse import urlencode

from metrics_query_native import Server, Shape, quantile


def disk(directory):
    return sum(path.stat().st_blocks * 512 for path in Path(directory).rglob("*") if path.is_file())


def write_load(server, shape, directory):
    """Every series gets its next point in each round, as scrapes arrive."""
    bodies = list(shape.writes(chunk_points=1))
    peak, done = [0], threading.Event()

    def watch():
        while not done.wait(0.05):
            peak[0] = max(peak[0], server.rss() or 0)

    watcher = threading.Thread(target=watch, daemon=True)
    watcher.start()
    before, latencies, started = server.cpu(), [], time.monotonic()
    for body in bodies:
        latencies.append(server.request("/api/v1/write", body)[1] / 1e6)
    wall = time.monotonic() - started
    time.sleep(2)
    done.set()
    watcher.join()
    samples = shape.series * shape.points
    return {
        "samples": samples,
        "samples_per_second": round(samples / wall),
        "cpu_us_per_sample": round((server.cpu() - before) * 1e6 / samples, 3),
        "write_p50_ms": round(quantile(latencies, 0.5), 3),
        "write_p99_ms": round(quantile(latencies, 0.99), 3),
        "rss_peak_bytes": peak[0],
        "rss_after_bytes": server.rss(),
        "disk_bytes": disk(directory),
    }


def client(port, authorization, paths, offset, seconds, cpus, barrier, out):
    os.sched_setaffinity(0, cpus)
    server = Server.__new__(Server)
    server.port, server.authorization = port, authorization
    import http.client
    server.connection = http.client.HTTPConnection("127.0.0.1", port, timeout=60)
    barrier.wait()
    latencies, failed, turn, deadline = [], 0, offset, time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            latencies.append(server.request(paths[turn % len(paths)])[1] / 1e6)
        except AssertionError:
            failed += 1
            server.connection.close()
        turn += 1
    out.put((latencies, failed))


def query_load(server, shape, clients, seconds, cpus):
    """Each client repeats the dashboard's queries, every one from another start."""
    paths = []
    for name, expression, span in shape.queries():
        if span:
            paths.append("/api/v1/query_range?" + urlencode({"query": expression, "start": span[0], "end": shape.end, "step": span[1]}))
        else:
            paths.append("/api/v1/query?" + urlencode({"query": expression, "time": shape.end}))
    for path in paths * 5:
        server.request(path)
    out, barrier = multiprocessing.Queue(), multiprocessing.Barrier(clients)
    workers = [multiprocessing.Process(target=client, args=(server.port, server.authorization, paths, index, seconds, cpus, barrier, out)) for index in range(clients)]
    before = server.cpu()
    for worker in workers:
        worker.start()
    rows, peak = [], 0
    while len(rows) < clients:
        try:
            rows.append(out.get(timeout=0.1))
        except multiprocessing.queues.Empty:
            pass
        peak = max(peak, server.rss() or 0)
    for worker in workers:
        worker.join()
    latencies = [value for row in rows for value in row[0]]
    return {
        "queries_per_second": round(len(latencies) / seconds, 1),
        "p50_ms": round(quantile(latencies, 0.5), 2),
        "p99_ms": round(quantile(latencies, 0.99), 2),
        "failed": sum(row[1] for row in rows),
        "cpu_ms_per_query": round((server.cpu() - before) * 1000 / len(latencies), 3),
        "rss_peak_bytes": peak,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--artemis", action="append", default=[], metavar="NAME=BINARY")
    parser.add_argument("--victoria", metavar="BINARY")
    parser.add_argument("--series", type=int, default=8000)
    parser.add_argument("--points", type=int, default=280)
    parser.add_argument("--clients", default="1,8,32")
    parser.add_argument("--seconds", type=float, default=5)
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--server-cpus", default="0,1")
    parser.add_argument("--client-cpus", default="2,3")
    parser.add_argument("--dialect", default="victoriametrics")
    parser.add_argument("--scratch")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    cpus = {int(cpu) for cpu in args.client_cpus.split(",")}
    os.sched_setaffinity(0, cpus)
    engines = [(name, "artemis-tsdb", binary) for name, binary in (item.split("=", 1) for item in args.artemis)]
    if args.victoria:
        engines.append(("victoria", "victoria", args.victoria))
    shape = Shape("dashboard", args.series, args.points, 15, int(time.time()) - 60)
    report = {
        "settings": {key: str(value) for key, value in vars(args).items() if key not in ("output", "artemis", "victoria", "scratch")},
        "binaries": {name: hashlib.sha256(Path(binary).read_bytes()).hexdigest() for name, _, binary in engines},
        "raw": [],
        "median": {},
    }
    for run in range(args.runs):
        for name, engine, binary in engines if run % 2 == 0 else reversed(engines):
            directory, server = tempfile.mkdtemp(prefix="metrics-load-", dir=args.scratch), None
            try:
                server = Server(engine, binary, directory, args.server_cpus, args.dialect)
                row = {"write": write_load(server, shape, directory)}
                if engine == "victoria":
                    server.request("/internal/force_flush")
                for clients in map(int, args.clients.split(",")):
                    row[f"{clients} clients"] = query_load(server, shape, clients, args.seconds, cpus)
            finally:
                if server:
                    server.stop()
                shutil.rmtree(directory, ignore_errors=True)
            report["raw"].append({"run": run, "engine": name, **row})
            print(run, name, json.dumps(row), flush=True)
    for name, _, _ in engines:
        rows = [row for row in report["raw"] if row["engine"] == name]
        report["median"][name] = {part: {key: statistics.median(row[part][key] for row in rows) for key in rows[0][part]} for part in rows[0] if part not in ("run", "engine")}
    args.output.write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main()
