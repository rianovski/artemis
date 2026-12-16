#!/usr/bin/env python3
"""Check discovery capacity and durable slot reuse with real CRI file readers."""

from contextlib import contextmanager
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import threading

from agent_log_spool import Sink, append, kill, metrics, wait
from logs_smoke import call
from metrics_smoke import port


STAMP = "2026-11-11T01:23:45.123456789Z"


def write(root, pod, message):
    path = root / f"applications_{pod}_uid" / "emitter" / "0.log"
    path.parent.mkdir(parents=True)
    path.write_text(f"{STAMP} stdout F {message}\n")
    return path


@contextmanager
def agent(binary, root, sink):
    number = port()
    config = root / "agent.toml"
    config.write_text(f'''[server]
bind = "127.0.0.1:{number}"
shutdown_timeout_secs = 3
[logs]
exporter_url = "http://127.0.0.1:{sink.server_port}/v1/logs"
spool_dir = {json.dumps(str(root / "spool"))}
[logs.limits]
max_line_bytes = 32768
batch_records = 1
poll_interval_ms = 100
[logs.kubernetes]
root = {json.dumps(str(root / "pods"))}
namespaces = ["applications"]
node_name_env = "KUBERNETES_NODE_NAME"
max_files = 1
discovery_interval_ms = 250
''')
    with tempfile.TemporaryFile() as output:
        process = subprocess.Popen(
            [binary, "--config", config],
            stdout=output, stderr=output,
            env=os.environ | {"KUBERNETES_NODE_NAME": "fixture-node"},
        )
        try:
            def healthy():
                assert process.poll() is None
                try:
                    return call(number, "/healthz")[0] == 200
                except OSError:
                    return False
            wait(healthy, "Kubernetes log agent startup")
            yield process, number
        except Exception:
            output.seek(0)
            print(output.read().decode(), file=sys.stderr)
            raise
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=5)


def run(binary, root, sink):
    pods = root / "pods"
    outside = write(root / "outside", "alias", "outside-the-pod-root")
    first = write(pods, "first", "durable-before-removal")
    (pods / "applications_alias_uid").symlink_to(outside.parent.parent, target_is_directory=True)
    hidden = pods / "other_decoy_uid" / "emitter" / "0.log"
    hidden.parent.mkdir(parents=True)
    hidden.write_text(f"{STAMP} stdout F filtered-namespace\n")

    with agent(binary, root, sink) as (process, number):
        wait(lambda: metrics(number)["spool_pending_records"] == 1, "commit from first discovered pod")
        wait(lambda: sink.attempts, "attempt export before shutdown")
        expected = sink.attempts[0]
        assert b"durable-before-removal" in expected
        assert b"k8s.pod.uid" in expected and b"fixture-node" in expected
        shutil.rmtree(first.parent.parent)
        second = write(pods, "second", "queued-after-removal")
        wait(lambda: metrics(number)["kubernetes_deferred_files"] == 1, "capacity while pending")
        assert call(number, "/readyz")[0] == 503
        kill(process)

    sink.available = True
    with agent(binary, root, sink) as (process, number):
        assert metrics(number)["spool_recovered_records_total"] == 1
        wait(lambda: metrics(number)["exported_records_total"] == 2, "replay and slot reuse")
        wait(lambda: call(number, "/readyz")[0] == 200, "readiness after slot reuse")
        assert sink.delivered[0] == expected
        assert b"queued-after-removal" in sink.delivered[1]
        kill(process)

    rotated = second.with_suffix(".log.20261111-012345")
    second.rename(rotated)
    append(rotated, f"{STAMP} stdout F retained-rotation\n")
    second.write_text(f"{STAMP} stderr F new-active-file\n")
    with agent(binary, root, sink) as (_, number):
        assert metrics(number)["spool_recovered_records_total"] == 0
        wait(lambda: metrics(number)["exported_records_total"] == 2, "resume rotated and active files")
        assert len(sink.delivered) == 4
        assert b"retained-rotation" in sink.delivered[2]
        assert b"new-active-file" in sink.delivered[3] and b"stderr" in sink.delivered[3]
        assert metrics(number)["recovery_gaps_total"] == 0


def main():
    binary = str(Path(sys.argv[1]).resolve())
    with tempfile.TemporaryDirectory(prefix="artemis-kube-logs-") as directory, Sink() as sink:
        worker = threading.Thread(target=sink.serve_forever, daemon=True)
        worker.start()
        try:
            run(binary, Path(directory), sink)
            print(json.dumps({"scope": "synthetic kubelet directories", "namespace_filter": True,
                              "symlinks_skipped": True, "deferred_at_capacity": True,
                              "pending_replayed_after_source_removal": True, "durable_slot_reuse": True,
                              "retained_rotation": True}))
        finally:
            sink.shutdown()
            worker.join(timeout=5)


if __name__ == "__main__":
    main()
