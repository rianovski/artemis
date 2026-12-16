#!/usr/bin/env python3
"""Exercise real DNS query/response capture against loopback resolvers."""

from contextlib import ExitStack
import json
import os
import signal
import socket
import struct
import subprocess
import sys
import threading
import time


PROFILER = "/workspace/target/release/artemis-profiler"
OBJECT = "/dns.bpf.o"
WORKER = r"""
import json, os, socket, struct, sys

mode, port = sys.argv[1], int(sys.argv[2])
assert os.read(0, 1) == b'1'
question = b'\x07fixture\x07artemis\x04test\x00\x00\x01\x00\x01'

def send(sock, host, txid):
    data = struct.pack('!6H', txid, 0x0100, 1, 0, 0, 0) + question
    sock.sendto(data, (host, port))

def receive(sock, txid, flags):
    data, peer = sock.recvfrom(512)
    assert struct.unpack('!2H', data[:4]) == (txid, flags), data
    return peer[1]

def exchange(sock, host, txid, flags):
    send(sock, host, txid)
    assert receive(sock, txid, flags) == port

with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as v4, socket.socket(socket.AF_INET6, socket.SOCK_DGRAM) as v6:
    v4.settimeout(2)
    v6.settimeout(2)
    if mode == 'group':
        child = os.fork()
        if child == 0:
            exchange(v4, '127.0.0.1', 1, 0x8180)
            os._exit(0)
        assert os.waitpid(child, 0) == (child, 0)
        print(json.dumps(child))
    elif mode == 'duplicate':
        send(v4, '127.0.0.1', 4)
        send(v4, '127.0.0.1', 4)
        assert receive(v4, 4, 0x8180) == port
    elif mode == 'late':
        exchange(v4, '127.0.0.1', 5, 0x8180)
    elif mode == 'pressure':
        for txid in range(6, 9):
            send(v4, '127.0.0.1', txid)
    elif mode == 'spoof':
        send(v4, '127.0.0.1', 9)
        assert receive(v4, 9, 0x8183) != port
        assert receive(v4, 19, 0x8183) == port
        assert receive(v4, 9, 0x8180) == port
    elif mode == 'burst':
        for txid in range(256, 512):
            exchange(v4, '127.0.0.1', txid, 0x8180)
    else:
        v4.sendto(b'malformed', ('127.0.0.1', port))
        send(v4, '127.0.0.1', 1)
        send(v6, '::1', 1)
        assert receive(v4, 1, 0x8180) == port
        assert receive(v6, 1, 0x8183) == port
        exchange(v4, '127.0.0.1', 3, 0x8380)
"""


def serve(resolver, stopped, errors):
    seen_duplicates = set()
    try:
        while not stopped.is_set():
            try:
                query, peer = resolver.recvfrom(512)
            except TimeoutError:
                continue
            if len(query) < 12:
                continue
            txid = struct.unpack_from("!H", query)[0]
            if txid in (6, 7, 8):
                continue
            if txid == 4 and peer not in seen_duplicates:
                seen_duplicates.add(peer)
                continue
            if txid == 5:
                time.sleep(0.06)
            if txid == 9:
                with socket.socket(resolver.family, socket.SOCK_DGRAM) as other:
                    other.bind((resolver.getsockname()[0], 0))
                    other.sendto(struct.pack("!6H", 9, 0x8183, 1, 0, 0, 0) + query[12:], peer)
                resolver.sendto(struct.pack("!6H", 19, 0x8183, 1, 0, 0, 0) + query[12:], peer)
                time.sleep(0.01)
            flags = 0x8380 if txid == 3 else 0x8183 if resolver.family == socket.AF_INET6 else 0x8180
            resolver.sendto(struct.pack("!6H", txid, flags, 1, 0, 0, 0) + query[12:], peer)
    except Exception as error:
        errors.append(error)


def command(pid, *options):
    return [PROFILER, "--dns", "--pid", str(pid), "--object", OBJECT, *options]


def capture(mode, port, *options):
    with subprocess.Popen([sys.executable, "-c", WORKER, mode, str(port)],
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as target:
        with subprocess.Popen(command(target.pid, "--dns-port", str(port), "--duration", "5",
                                      "--notify-ready", *options),
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as collector:
            line = collector.stderr.readline()
            assert line.startswith("{"), line + collector.stderr.read()
            ready = json.loads(line)
            assert ready["event"] == "capture_ready" and ready["uid"] == 65532 and ready["cap_eff"] == 0, ready
            if mode == "exact":
                with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as decoy:
                    decoy.settimeout(2)
                    decoy.sendto(struct.pack("!6H", 42, 0x0100, 1, 0, 0, 0) + b"\0\0\1\0\1",
                                 ("127.0.0.1", port))
                    assert struct.unpack_from("!H", decoy.recv(512))[0] == 42
            paused = mode == "burst"
            if paused:
                as_collector(collector.pid, signal.SIGSTOP)
            try:
                output, error = target.communicate(input=b"1", timeout=8)
            finally:
                if paused:
                    as_collector(collector.pid, signal.SIGCONT)
            assert target.returncode == 0, error
            stdout, stderr = collector.communicate(timeout=8)
            assert collector.returncode == 0, stderr
    result = json.loads(stdout)
    assert result["target_exited"] and result["kernel"]["load_attach_tested"]
    assert result["collector_uid"] == result["collector_gid"] == 65532
    assert result["collector_cap_eff"] == 0
    return result, target.pid, output


def as_collector(pid, signum):
    subprocess.run(
        [sys.executable, "-c", "import os,sys; os.setuid(65532); os.kill(int(sys.argv[1]), int(sys.argv[2]))",
         str(pid), str(signum)], check=True, timeout=5,
    )


def main():
    if sys.argv[1:] == ["--without-capabilities"]:
        denied = subprocess.run(command(os.getpid()), text=True, capture_output=True, timeout=5)
        assert denied.returncode != 0 and "CAP_BPF and CAP_PERFMON" in denied.stderr and not denied.stdout
        print(json.dumps({"without_capabilities_rejected": True}))
        return
    with ExitStack() as stack:
        v4 = stack.enter_context(socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
        v6 = stack.enter_context(socket.socket(socket.AF_INET6, socket.SOCK_DGRAM))
        v4.bind(("127.0.0.1", 0))
        port = v4.getsockname()[1]
        v6.bind(("::1", port))
        stopped = threading.Event()
        errors = []
        threads = []
        for resolver in (v4, v6):
            resolver.settimeout(0.1)
            thread = threading.Thread(target=serve, args=(resolver, stopped, errors))
            thread.start()
            threads.append(thread)
        try:
            exact, pid, _ = capture("exact", port)
            rows = exact["events"]
            assert exact["counters"]["queries"] == len(rows) == 3 and not exact["incomplete"], exact
            assert {(r["resolver_ip"], r["rcode"], r["truncated"]) for r in rows} == {
                ("127.0.0.1", 0, False), ("::1", 3, False), ("127.0.0.1", 0, True),
            }, rows
            assert all(r["resolver_port"] == port and r["duration_ns"] > 0 and r["namespace_tgid"] == pid for r in rows)
            assert all("transaction_id" not in r and "query_name" not in r for r in rows)

            grouped, _, output = capture("group", port, "--dns-cgroup")
            assert grouped["scope_cgroup_id"] and len(grouped["events"]) == 1, grouped
            assert grouped["events"][0]["namespace_tgid"] == json.loads(output)
            assert grouped["events"][0]["cgroup_id"] == grouped["scope_cgroup_id"]

            duplicate, _, _ = capture("duplicate", port)
            assert duplicate["counters"]["duplicate_queries"] == duplicate["counters"]["ambiguous_responses"] == 1, duplicate
            assert duplicate["incomplete"] and not duplicate["events"]

            late, _, _ = capture("late", port, "--dns-max-age-ms", "10")
            assert late["counters"]["late_responses"] == 1 and not late["events"] and late["incomplete"], late

            pressure, _, _ = capture("pressure", port, "--max-pending-dns", "1")
            assert pressure["counters"]["pending_drops"] == 2 and pressure["pending_at_stop"] == 1, pressure
            assert pressure["incomplete"]

            capped, _, _ = capture("exact", port, "--max-events", "1")
            assert capped["userspace_drops"] == 2 and len(capped["events"]) == 1 and capped["incomplete"], capped

            spoof, _, _ = capture("spoof", port)
            assert not spoof["incomplete"] and len(spoof["events"]) == 1 and spoof["events"][0]["rcode"] == 0, spoof

            ring_pressure, _, _ = capture("burst", port, "--ring-bytes", "16384")
            assert ring_pressure["counters"]["queries"] == 256 and ring_pressure["counters"]["ring_drops"] > 0, ring_pressure
            assert ring_pressure["incomplete"] and not ring_pressure["pending_at_stop"]
        finally:
            stopped.set()
            for thread in threads:
                thread.join(timeout=1)
        assert not errors, errors
    print(json.dumps({
        "kernel": exact["kernel"], "ipv4_ipv6_rcode_and_tc": True, "pid_decoy_and_cgroup_child": True,
        "wrong_peer_and_transaction_rejected": True, "duplicate_queries": duplicate["counters"]["duplicate_queries"],
        "late_responses": late["counters"]["late_responses"], "pending_drops": pressure["counters"]["pending_drops"],
        "pending_at_stop": pressure["pending_at_stop"], "userspace_drops": capped["userspace_drops"],
        "kernel_ring_drops": ring_pressure["counters"]["ring_drops"],
        "post_attach_capabilities": 0,
    }))


if __name__ == "__main__":
    main()
