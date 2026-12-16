#!/usr/bin/env python3
"""Exercise overlapping tenant writes/queries through scheduled retention and restart."""
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
from pathlib import Path
import secrets
import signal
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import urlencode

from metrics_smoke import port, ready, request


def run(binary, root):
    data_port, admin_port = port(), port()
    while admin_port == data_port:
        admin_port = port()
    tokens = [secrets.token_urlsafe(32) for _ in range(2)]
    config = root / "metrics.toml"
    config.write_text(f'''bind = "127.0.0.1:{data_port}"
admin_bind = "127.0.0.1:{admin_port}"
data_dir = {json.dumps(str(root / 'data'))}
retention_secs = 60
maintenance_interval_secs = 1
shutdown_timeout_secs = 5
''' + "".join(f'''[[credentials]]
tenant = "{tenant}"
token_sha256 = "{hashlib.sha256(token.encode()).hexdigest()}"
access = "read_write"
''' for tenant, token in zip(["alpha", "beta"], tokens)))
    base = int(time.time() * 1000) - 3000
    path = "/api/v1/query?" + urlencode({"query": "crash_probe[1m]", "time": (base + 2000) / 1000})
    stop = threading.Event()
    started = threading.Barrier(6)
    lock = threading.Lock()
    observations = {"backpressure_responses": 0, "successful_queries": 0}
    process = None
    log = root / "process.log"

    def launch():
        with log.open("ab") as output:
            child = subprocess.Popen([binary, "--config", str(config)], stdout=output, stderr=output)
        try:
            ready(child, admin_port)
        except BaseException as error:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=5)
            detail = log.read_text()
            for token in tokens:
                detail = detail.replace(token, "[REDACTED]")
            raise RuntimeError(detail) from error
        return child

    def retry(path, token, samples=None):
        deadline = time.monotonic() + 10
        while True:
            status, body = request(data_port, path, token, samples)
            if status != 429:
                return status, body
            with lock:
                observations["backpressure_responses"] += 1
            assert time.monotonic() < deadline, "sustained admission starvation"
            time.sleep(0.002)

    def rows(tenant):
        status, body = retry(path, tokens[tenant])
        assert status == 200, (status, body)
        data = json.loads(body)["data"]["result"]
        result = {round(timestamp * 1000): float(value) for row in data for timestamp, value in row["values"]}
        assert all((value > 0) == (tenant == 0) for value in result.values()), "cross-tenant value leaked"
        with lock:
            observations["successful_queries"] += 1
        return result

    def writer(tenant, worker):
        started.wait(timeout=10)
        expected = {}
        for batch in range(100):
            points = [(base + worker * 1000 + batch * 4 + offset, (1 if tenant == 0 else -1) * (1 + worker * 1000 + batch * 4 + offset)) for offset in range(4)]
            status, body = retry("/api/v1/write", tokens[tenant], points)
            assert status == 204, (status, body)
            expected.update(points)
            time.sleep(0.02)
        return tenant, expected

    def reader(tenant):
        started.wait(timeout=10)
        count = 0
        while not stop.is_set():
            rows(tenant)
            count += 1
            time.sleep(0.002)
        assert count > 0

    try:
        process = launch()
        old_time = int(time.time() * 1000) - 59_000
        for tenant in range(2):
            assert request(data_port, "/api/v1/write", tokens[tenant], [(old_time, 1 if tenant == 0 else -1)])[0] == 204
        deadline = time.monotonic() + 5
        while retry("/api/v1/write", tokens[0], [(old_time, 1)])[0] != 400:
            assert time.monotonic() < deadline, "retention floor never advanced"
            time.sleep(0.02)
        assert all(old_time not in rows(tenant) for tenant in range(2))
        checkpoint_before = json.loads((root / "data/manifest.json").read_text())["through_sequence"]
        expected = [{}, {}]
        with ThreadPoolExecutor(max_workers=6) as pool:
            readers = [pool.submit(reader, tenant) for tenant in range(2)]
            writers = [pool.submit(writer, tenant, worker) for tenant in range(2) for worker in range(2)]
            try:
                for future in writers:
                    tenant, points = future.result(timeout=20)
                    expected[tenant].update(points)
            finally:
                stop.set()
            for future in readers:
                future.result(timeout=10)
        assert json.loads((root / "data/manifest.json").read_text())["through_sequence"] > checkpoint_before, "no checkpoint covered concurrent writes"
        assert all(rows(tenant) == expected[tenant] for tenant in range(2))
        process.send_signal(signal.SIGTERM)
        assert process.wait(timeout=10) == 0
        process = launch()
        assert all(rows(tenant) == expected[tenant] for tenant in range(2))
        assert retry("/api/v1/write", tokens[1], [(old_time, -1)])[0] == 400
        process.send_signal(signal.SIGTERM)
        assert process.wait(timeout=10) == 0
        process = None
        assert all(token not in log.read_text() for token in tokens)
        print(json.dumps({"retained_acknowledged_points": sum(map(len, expected)), "tenants": 2, "concurrent_writers": 4, "concurrent_readers": 2, "retention_and_restart_verified": True, **observations}))
    finally:
        stop.set()
        if process is not None and process.poll() is None:
            process.kill()
            process.wait(timeout=5)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="artemis-mixed-") as directory:
        run(str(Path(sys.argv[1]).resolve()), Path(directory))
