#!/usr/bin/env python3
"""Send four real Linux eBPF captures through the agent, gateway and logs backend."""

from contextlib import ExitStack
import hashlib
import json
import os
from pathlib import Path
import secrets
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import urlencode

from agent_profiles import BIN, OBJECTS, UID, certs, signal_agent, start_ticks, wait
from logs_smoke import call
from metrics_smoke import port, ready

WORKER = r"""
import os, socket, struct, subprocess, sys, time
tcp, udp = map(int, sys.argv[1:])
for index in range(1000):
    subprocess.run(['/bin/true'], check=True)
    with socket.create_connection(('127.0.0.1', tcp), timeout=1) as peer:
        peer.sendall(b'artemis')
        assert peer.recv(2) == b'ok'
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as resolver:
        resolver.settimeout(1)
        request = struct.pack('!6H', index, 0x0100, 1, 0, 0, 0) + b'\x04test\x00\x00\x01\x00\x01'
        resolver.sendto(request, ('127.0.0.1', udp))
        assert struct.unpack('!2H', resolver.recv(512)[:4]) == (index, 0x8180)
    time.sleep(.08)
"""

MODES = {
    "process": ("process", ["--process-events", "--process-cgroup", "--max-events", "2"]),
    "tcp_connect": ("tcp", ["--tcp-connect"]),
    "network_io": ("network-io", ["--network-io"]),
    "dns": ("dns", ["--dns"]),
}


class Collector:
    def __init__(self, root, kind, pid, udp):
        self.path = root / (kind + ".sock")
        self.ready = 0
        self.disconnected = 0
        self.failure = None
        self.stop = threading.Event()
        self.listener = socket.socket(socket.AF_UNIX)
        self.listener.bind(str(self.path))
        self.path.chmod(0o666)
        self.listener.listen(1)
        self.listener.settimeout(0.1)
        obj, mode = MODES[kind]
        self.command = [
            BIN / "artemis-profiler", "--pid", str(pid), "--expect-start-ticks", str(start_ticks(pid)),
            "--object", OBJECTS / (obj + ".bpf.o"), "--duration", "2", "--socket-activated",
            "--notify-ready", *mode,
        ]
        if kind == "dns":
            self.command += ["--dns-port", str(udp)]
        self.thread = threading.Thread(target=self.run, daemon=True)

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *_):
        self.stop.set()
        self.thread.join(timeout=7)
        self.listener.close()
        assert not self.thread.is_alive()
        if self.failure:
            raise self.failure

    def run(self):
        try:
            attempts = 0
            while not self.stop.is_set():
                try:
                    peer, _ = self.listener.accept()
                except TimeoutError:
                    continue
                with peer:
                    attempts += 1
                    if attempts == 1:
                        peer.sendall(b'{"schema_version":2}')
                        continue
                    child = subprocess.Popen(self.command, stdin=peer, stdout=peer, stderr=subprocess.PIPE)
                    peer.close()
                    try:
                        first = child.stderr.readline()
                        if not first.startswith(b"{"):
                            raise AssertionError(first + child.stderr.read())
                        event = json.loads(first)
                        assert event["event"] == "capture_ready" and event["cap_eff"] == 0 and event["uid"] == 65532
                        self.ready += 1
                        _, tail = child.communicate(timeout=6)
                        if child.returncode:
                            assert b"capture client disconnected" in tail, tail
                            self.disconnected += 1
                    finally:
                        if child.poll() is None:
                            child.kill()
                            child.wait(timeout=5)
        except BaseException as error:
            self.failure = error


def serve_tcp(listener, stop):
    listener.settimeout(.1)
    while not stop.is_set():
        try:
            peer, _ = listener.accept()
        except TimeoutError:
            continue
        with peer:
            peer.settimeout(2)
            assert peer.recv(128) == b"artemis"
            peer.sendall(b"ok")


def serve_dns(resolver, stop):
    resolver.settimeout(.1)
    while not stop.is_set():
        try:
            query, peer = resolver.recvfrom(512)
        except TimeoutError:
            continue
        resolver.sendto(query[:2] + b"\x81\x80" + query[4:], peer)


def service(stack, name, config, root, admin=None, env=None, user=None, generation=0):
    path = root / (name + ".toml")
    path.write_text(config)
    log = stack.enter_context((root / f"{name}-{generation}.log").open("w+"))
    child = subprocess.Popen([BIN / ("artemis-" + name), "--config", path], stdout=log, stderr=log,
                             env=os.environ | (env or {}), **(user or {}))

    def finish():
        if child.poll() is None:
            if user is None:
                child.terminate()
            else:
                signal_agent(child, signal.SIGTERM)
            child.wait(timeout=12)
        if child.returncode:
            log.seek(0)
            print(log.read(), file=sys.stderr)

    stack.callback(finish)
    if admin is not None:
        ready(child, admin)
    return child


def run(root):
    root.chmod(0o755)
    certs(root, "localhost")
    ports = set()
    while len(ports) < 6:
        ports.add(port())
    backend, grpc, admin, gateway, gateway_admin, agent_port = sorted(ports)
    client, writer, reader, other = (secrets.token_urlsafe(32) for _ in range(4))

    def verifier(token):
        return hashlib.sha256(token.encode()).hexdigest()

    started = time.time_ns()
    with ExitStack() as stack:
        tcp = stack.enter_context(socket.socket())
        tcp.bind(("127.0.0.1", 0))
        tcp.listen(8)
        udp = stack.enter_context(socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
        udp.bind(("127.0.0.1", 0))
        stop = threading.Event()
        for server, sock in ((serve_tcp, tcp), (serve_dns, udp)):
            thread = threading.Thread(target=server, args=(sock, stop), daemon=True)
            thread.start()
            stack.callback(lambda t=thread: (stop.set(), t.join(timeout=3)))
        target = subprocess.Popen([sys.executable, "-c", WORKER, str(tcp.getsockname()[1]),
                                   str(udp.getsockname()[1])])
        stack.callback(lambda: (target.terminate(), target.wait(timeout=5)))
        collectors = {kind: stack.enter_context(Collector(root, kind, target.pid, udp.getsockname()[1]))
                      for kind in MODES}
        service(stack, "logs", f'''bind = "127.0.0.1:{backend}"
grpc_bind = "127.0.0.1:{grpc}"
admin_bind = "127.0.0.1:{admin}"
data_dir = {json.dumps(str(root / "data"))}
''' + "".join(f'''
[[credentials]]
tenant = "{tenant}"
token_sha256 = "{verifier(token)}"
access = "{access}"
''' for tenant, token, access in (("fixture", writer, "write"), ("fixture", reader, "read"),
                                  ("other", other, "read"))), root, admin)
        gateway_config = f'''bind = "127.0.0.1:{gateway}"
admin_bind = "127.0.0.1:{gateway_admin}"
[tls]
cert_file = {json.dumps(str(root / "tls.crt"))}
key_file = {json.dumps(str(root / "tls.key"))}
[[tenants]]
id = "fixture"
token_sha256 = "{verifier(client)}"
upstream_token_env = "ARTEMIS_TEST_EBPF_WRITER"
[tenants.routes]
"/v1/logs" = "http://127.0.0.1:{backend}/v1/logs"
'''
        spool = Path(subprocess.check_output(
            [sys.executable, "-c", "import tempfile; print(tempfile.mkdtemp(prefix='artemis-spool-'))"],
            text=True, **UID,
        ).strip())
        stack.callback(subprocess.run, [sys.executable, "-c",
                                        "import shutil,sys; shutil.rmtree(sys.argv[1])", str(spool)],
                       check=True, **UID)
        config = f'''[server]
bind = "127.0.0.1:{agent_port}"
[logs]
exporter_url = "https://localhost:{gateway}/v1/logs"
exporter_token_env = "ARTEMIS_TEST_EBPF_CLIENT"
exporter_ca_file = {json.dumps(str(root / "ca.crt"))}
spool_dir = {json.dumps(str(spool))}
[logs.limits]
batch_records = 1
poll_interval_ms = 100
''' + "".join(f'''
[[logs.ebpf]]
kind = "{kind}"
socket = {json.dumps(str(collector.path))}
service_name = "ebpf-fixture"
interval_secs = 8
capture_timeout_secs = 7
''' for kind, collector in collectors.items())

        def start_agent(generation):
            return service(stack, "agent", config, root, env={"ARTEMIS_TEST_EBPF_CLIENT": client},
                           user=UID, generation=generation)

        def counters():
            try:
                status, body = call(agent_port, "/logs/metrics")
            except OSError:
                return {}
            assert status == 200, (status, body)
            return {key: int(value) for key, value in (line.split() for line in body.decode().splitlines())}

        def query(expression, token=reader, metric=False):
            params = {"query": expression, "time": time.time_ns()} if metric else {
                "query": expression, "start": started, "end": time.time_ns(), "limit": 1000,
            }
            route = "query" if metric else "query_range"
            status, body = call(backend, "/loki/api/v1/" + route + "?" + urlencode(params), token)
            assert status == 200, (status, body)
            return json.loads(body)["data"]["result"]

        agent = start_agent(0)
        wait(lambda: counters().get("artemis_log_ebpf_capture_failures_total", 0) == 4,
             "invalid frames were not rejected")
        wait(lambda: counters().get("artemis_log_spool_pending_records", 0) >= 8,
             "gateway outage did not leave a durable batch", timeout=18)
        signal_agent(agent, signal.SIGKILL)
        assert agent.wait(timeout=5) == -signal.SIGKILL
        service(stack, "gateway", gateway_config, root, gateway_admin,
                env={"ARTEMIS_TEST_EBPF_WRITER": writer})
        agent = start_agent(1)
        wait(lambda: counters().get("artemis_log_spool_recovered_records_total", 0) >= 8,
             "agent did not recover eBPF spool")
        selector = '{service_name="ebpf-fixture"}'
        labels = {
            "process.exec": f'{selector} | event_name="process.exec"',
            "network.tcp.connect": f'{selector} | event_name="network.tcp.connect"',
            "network.socket_io": f'{selector} | event_name="network.socket_io"',
            "dns.response": f'{selector} | event_name="dns.response"',
        }
        wait(lambda: all(query(expression) for expression in labels.values()),
             "four modes did not arrive at logs backend", timeout=25)
        rows = {event: [(int(ts), json.loads(line)) for stream in query(expression)
                        for ts, line in stream["values"]] for event, expression in labels.items()}
        assert all(started <= ts <= time.time_ns() for values in rows.values() for ts, _ in values)
        assert any(row["cgroup_id"] > 0 and row["comm"] == "true" for _, row in rows["process.exec"])
        assert any(row["destination_port"] == tcp.getsockname()[1] and row["outcome"] == "established"
                   for _, row in rows["network.tcp.connect"])
        assert any(row["protocol"] == "tcp" and row["direction"] == "send" and row["bytes"] >= 7
                   for _, row in rows["network.socket_io"])
        assert any(row["resolver_port"] == udp.getsockname()[1] and row["rcode"] == 0
                   and "query_name" not in row for _, row in rows["dns.response"])
        assert not query(selector, other)
        assert query(f'sum(count_over_time({labels["dns.response"]} [1m]))', metric=True)
        wait(lambda: counters().get("artemis_log_ebpf_incomplete_captures_total", 0) > 0,
             "capture budget overflow was not reported")
        wait(lambda: all(collector.ready >= 2 for collector in collectors.values()),
             "agent did not schedule another capture")
        signal_agent(agent, signal.SIGTERM)
        assert agent.wait(timeout=12) == 0
        assert target.poll() is None
        collector = collectors["network_io"]
        last_ready, last_disconnect = collector.ready, collector.disconnected
        with socket.socket(socket.AF_UNIX) as peer:
            peer.connect(str(collector.path))
            wait(lambda: collector.ready > last_ready, "disconnect test did not attach")
        wait(lambda: collector.disconnected > last_disconnect, "collector kept running after peer disconnected")
        print(json.dumps({
            "four_probes": {event: len(values) for event, values in rows.items()},
            "invalid_frames_rejected": 4, "privileges_dropped": True,
            "spool_sigkill_recovered": True, "tls_gateway": True, "tenant_isolation": True,
            "logql_metric_query": True, "capture_overflow_reported": True, "shutdown": True,
            "collector_disconnect_cancelled": True,
        }))


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="artemis-ebpf-") as directory:
        run(Path(directory))
