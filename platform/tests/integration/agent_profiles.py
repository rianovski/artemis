#!/usr/bin/env python3
"""Exercise the periodic agent, activated collectors, and durable profile export."""

from contextlib import ExitStack
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import secrets
import signal
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time

from logs_smoke import call
from metrics_smoke import port, ready
from profiles_smoke import PATH, list_profiles

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "kubernetes"))
from fixtures import certs


BIN = Path(os.environ.get("ARTEMIS_PROFILE_BIN_DIR", "/workspace/target/release"))
OBJECTS = Path(os.environ.get("ARTEMIS_PROFILE_OBJECT_DIR", "/"))
UID = {"user": 65532, "group": 65532, "extra_groups": []}


def wait(predicate, label, timeout=12):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if predicate():
            return
        time.sleep(0.02)
    raise AssertionError(label)


def signal_agent(process, action):
    subprocess.run(
        [sys.executable, "-c", "import os,sys; os.kill(int(sys.argv[1]), int(sys.argv[2]))",
         str(process.pid), str(int(action))],
        check=True, timeout=5, **UID,
    )


def start_ticks(pid):
    return int(Path(f"/proc/{pid}/stat").read_text().rsplit(") ", 1)[1].split()[19])


class Collector:
    def __init__(self, path, pid, offcpu=False):
        self.path = path
        self.pid = pid
        self.offcpu = offcpu
        self.ready = 0
        self.disconnected = 0
        self.failure = None
        self.stop = threading.Event()
        self.server = socket.socket(socket.AF_UNIX)
        self.server.bind(str(path))
        path.chmod(0o666)
        self.server.listen(1)
        self.server.settimeout(0.2)
        self.worker = threading.Thread(target=self.run, daemon=True)

    def command(self, ticks):
        mode = ["--off-cpu"] if self.offcpu else []
        name = "offcpu" if self.offcpu else "cpu"
        return [
            BIN / "artemis-profiler", "--pid", str(self.pid),
            "--expect-start-ticks", str(ticks), "--object", OBJECTS / (name + ".bpf.o"),
            "--pprof", "--socket-activated", "--notify-ready", "--duration", "1", *mode,
        ]

    def __enter__(self):
        self.worker.start()
        return self

    def __exit__(self, *_):
        self.stop.set()
        self.worker.join(timeout=8)
        self.server.close()
        assert not self.worker.is_alive()
        if self.failure:
            raise self.failure

    def run(self):
        calls = 0
        try:
            while not self.stop.is_set():
                try:
                    peer, _ = self.server.accept()
                except TimeoutError:
                    continue
                calls += 1
                with peer:
                    if not self.offcpu and calls == 1:
                        try:
                            peer.sendall(b"\x1f\x8b" + b"x" * (1 << 20))
                        except BrokenPipeError:
                            pass
                        continue
                    if not self.offcpu and calls == 2:
                        peer.settimeout(5)
                        assert peer.recv(1) == b"", "collector deadline did not close the socket"
                        continue
                    child = subprocess.Popen(self.command(start_ticks(self.pid)),
                                             stdin=peer, stdout=peer, stderr=subprocess.PIPE)
                    peer.close()
                    try:
                        first = child.stderr.readline()
                        if first.startswith(b"{"):
                            event = json.loads(first)
                            assert event["event"] == "capture_ready" and event["cap_eff"] == 0, event
                            self.ready += 1
                        _, tail = child.communicate(timeout=6)
                        if child.returncode:
                            assert b"client disconnected" in first + tail, first + tail
                            self.disconnected += 1
                        else:
                            assert json.loads(tail)["event"] == "pprof_written", tail
                    finally:
                        if child.poll() is None:
                            child.kill()
                            child.wait(timeout=5)
        except BaseException as error:
            self.failure = error


def verify_stale_identity(collector):
    client, server = socket.socketpair()
    with client, server:
        child = subprocess.Popen(collector.command(start_ticks(collector.pid) + 1),
                                 stdin=server, stdout=server, stderr=subprocess.PIPE)
        server.close()
        _, log = child.communicate(timeout=5)
        assert child.returncode != 0 and b"target start ticks differ" in log, log
        assert client.recv(1) == b""


def run(root):
    root.chmod(0o755)
    certs(root, "localhost")
    ports = set()
    while len(ports) < 3:
        ports.add(port())
    data, admin, agent_port = sorted(ports)
    token = secrets.token_urlsafe(32)
    config = root / "backend.toml"
    config.write_text(f'''bind = "127.0.0.1:{data}"
admin_bind = "127.0.0.1:{admin}"
data_dir = {json.dumps(str(root / "data"))}
[[credentials]]
tenant = "ebpf"
token_sha256 = "{hashlib.sha256(token.encode()).hexdigest()}"
access = "read_write"
''')
    backend = subprocess.Popen([BIN / "artemis-profiles", "--config", config])
    cpu = subprocess.Popen(["/usr/local/bin/artemis-pie-fixture", "--threads"])
    off = subprocess.Popen(["/usr/local/bin/artemis-cpu-fixture", "--sleep", "--threads"])
    uploaded_cpu = []
    lock = threading.Lock()
    agent = None

    class Proxy(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def do_POST(self):
            assert self.headers["Authorization"] == "Bearer " + token
            assert self.headers["Content-Type"] == "application/octet-stream"
            body = self.rfile.read(int(self.headers["Content-Length"]))
            status, reply = call(data, self.path, token, body,
                                 {"Content-Type": "application/octet-stream"})
            if "name=ebpf_cpu" in self.path:
                with lock:
                    uploaded_cpu.append((body, json.loads(reply)))
                    if len(uploaded_cpu) == 1:
                        status, reply = 503, b""
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(reply)))
            self.end_headers()
            self.wfile.write(reply)

    try:
        ready(backend, admin)
        with ExitStack() as stack:
            cpu_socket = stack.enter_context(Collector(root / "cpu.sock", cpu.pid))
            off_socket = stack.enter_context(Collector(root / "off.sock", off.pid, offcpu=True))
            verify_stale_identity(cpu_socket)
            proxy = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), Proxy))
            tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            tls.load_cert_chain(root / "tls.crt", root / "tls.key")
            proxy.socket = tls.wrap_socket(proxy.socket, server_side=True)
            thread = threading.Thread(target=proxy.serve_forever, daemon=True)
            thread.start()
            stack.callback(lambda: (proxy.shutdown(), thread.join(timeout=5)))
            agent_config = root / "agent.toml"
            agent_config.write_text(f'''[server]
bind = "127.0.0.1:{agent_port}"
[profiles]
exporter_url = "https://localhost:{proxy.server_port}/api/v1/profiles"
exporter_token_env = "ARTEMIS_TEST_PROFILE_TOKEN"
exporter_ca_file = {json.dumps(str(root / "ca.crt"))}
''' + "".join(f'''
[[profiles.target]]
socket = {json.dumps(str(collector.path))}
kind = "{kind}"
service_name = "profile-fixture"
interval_secs = 4
capture_timeout_secs = 3
''' for collector, kind in ((cpu_socket, "cpu"), (off_socket, "off_cpu"))))
            output = root / "agent.log"
            start = time.time_ns() - 1_000_000
            with output.open("wb") as log:
                agent = subprocess.Popen([BIN / "artemis-agent", "--config", agent_config],
                                         stdout=log, stderr=log,
                                         env=os.environ | {"ARTEMIS_TEST_PROFILE_TOKEN": token}, **UID)

            def counters():
                try:
                    status, text = call(agent_port, "/profiles/metrics")
                except OSError:
                    return {}
                assert status == 200, (status, text)
                return {key.removeprefix("artemis_profile_"): int(value)
                        for key, value in (line.split() for line in text.decode().splitlines())}

            wait(lambda: counters().get("capture_failures_total", 0) >= 2,
                 "agent did not account for oversized or stalled capture")
            assert call(agent_port, "/readyz")[0] == 503
            assert call(agent_port, "/healthz")[0] == 200
            wait(lambda: len(uploaded_cpu) >= 2 and call(agent_port, "/readyz")[0] == 200,
                 "profile retry or readiness recovery failed")
            assert uploaded_cpu[0][0] == uploaded_cpu[1][0]
            assert [item[1] for item in uploaded_cpu[:2]] == [{"inserted": 1}, {"inserted": 0}]
            assert counters()["export_retries_total"] == 1
            records = list_profiles(data, token, start, time.time_ns() + 1_000_000)
            assert {name["name"] for item in records for name in item["types"]} == {"ebpf_cpu", "ebpf_off_cpu"}
            assert sum(any(kind["name"] == "ebpf_cpu" for kind in item["types"])
                       for item in records) == 1
            status = Path(f"/proc/{agent.pid}/status").read_text()
            assert "CapEff:\t0000000000000000" in status and "Uid:\t65532\t65532" in status
            wait(lambda: cpu_socket.ready >= 2, "second CPU capture did not attach")
            signal_agent(agent, signal.SIGTERM)
            assert agent.wait(timeout=6) == 0, output.read_text()
            wait(lambda: cpu_socket.disconnected > 0, "collector survived agent disconnect", timeout=2)
            assert token not in output.read_text()
            print(json.dumps({"tls": True, "cpu_and_offcpu": True, "max_frame_and_timeout": True,
                              "retry_after_commit_deduplicated": True, "readiness_recovered": True,
                              "stale_identity_rejected": True, "capability_free_agent": True,
                              "agent_shutdown_cancelled_capture": True}))
    finally:
        if agent is not None and agent.poll() is None:
            signal_agent(agent, signal.SIGKILL)
            agent.wait(timeout=5)
        for child in (cpu, off, backend):
            child.terminate()
            child.wait(timeout=8)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="artemis-profile-agent-") as directory:
        run(Path(directory))
