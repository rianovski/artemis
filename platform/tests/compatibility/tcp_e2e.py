#!/usr/bin/env python3
"""Exercise outbound TCP attribution and pending-map bounds in a loopback namespace."""

from contextlib import ExitStack
import json
import os
import socket
import subprocess
import sys


PROFILER = "/workspace/target/release/artemis-profiler"
OBJECT = "/tcp.bpf.o"
WORKER = """
import errno, json, os, socket, sys, threading
os.read(0, 1)
mode, v4, v6, refused = sys.argv[1:]
def connect(address, port):
    with socket.create_connection((address, int(port)), timeout=2):
        pass
if mode == 'group':
    child = os.fork()
    if child == 0:
        connect('127.0.0.1', v4)
        os._exit(0)
    assert os.waitpid(child, 0) == (child, 0)
    print(json.dumps(child), flush=True)
elif mode == 'pending':
    sockets = [socket.socket() for _ in range(3)]
    for connection in sockets:
        connection.setblocking(False)
        assert connection.connect_ex(('127.0.0.1', int(v4))) == errno.EINPROGRESS
    print('true', flush=True)
    os.read(0, 1)
elif mode == 'sample':
    for _ in range(12):
        connect('127.0.0.1', v4)
    print('true', flush=True)
else:
    connect('127.0.0.1', v4)
    child = threading.Thread(target=connect, args=('::1', v6))
    child.start()
    child.join()
    try:
        connect('127.0.0.1', refused)
    except OSError as exc:
        assert exc.errno == errno.ECONNREFUSED
    else:
        raise AssertionError('refusal fixture unexpectedly connected')
    print(json.dumps(child.native_id), flush=True)
"""


def command(pid, *options):
    return [PROFILER, "--tcp-connect", "--pid", str(pid), "--object", OBJECT, *options]


def bind(family, address, stack):
    listener = stack.enter_context(socket.socket(family))
    listener.bind((address, 0))
    return listener, listener.getsockname()[1]


def capture(mode, ports, *options):
    hold = mode == "pending"
    with subprocess.Popen([sys.executable, "-c", WORKER, mode, *map(str, ports)],
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          text=True) as target:
        try:
            with subprocess.Popen(command(target.pid, "--duration", "1" if hold else "5",
                                          "--notify-ready", *options),
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as collector:
                line = collector.stderr.readline()
                assert line.startswith("{"), line + collector.stderr.read()
                ready = json.loads(line)
                assert ready["event"] == "capture_ready" and ready["uid"] == 65532 and ready["cap_eff"] == 0, ready
                if mode == "exact":
                    with socket.create_connection(("127.0.0.1", ports[0]), timeout=2):
                        pass
                target.stdin.write("1")
                target.stdin.flush()
                result = json.loads(target.stdout.readline())
                if not hold:
                    assert target.wait(timeout=8) == 0, target.stderr.read()
                stdout, stderr = collector.communicate(timeout=8)
                assert collector.returncode == 0, stderr
                capture = json.loads(stdout)
        finally:
            target.stdin.close()
        assert target.wait(timeout=5) == 0, target.stderr.read()
    assert capture["target_exited"] == (not hold)
    assert capture["collector_uid"] == capture["collector_gid"] == 65532
    assert capture["collector_cap_eff"] == 0
    return capture, target.pid, result


def main():
    if sys.argv[1:] == ["--without-capabilities"]:
        denied = subprocess.run(command(os.getpid()), text=True, capture_output=True, timeout=5)
        assert denied.returncode != 0 and "CAP_BPF and CAP_PERFMON" in denied.stderr and not denied.stdout
        print(json.dumps({"without_capabilities_rejected": True}))
        return

    with ExitStack() as stack:
        v4, port4 = bind(socket.AF_INET, "127.0.0.1", stack)
        v6, port6 = bind(socket.AF_INET6, "::1", stack)
        _, refused = bind(socket.AF_INET, "127.0.0.1", stack)
        v4.listen(32)
        v6.listen(8)
        ports = (port4, port6, refused)
        exact, pid, tid = capture("exact", ports)
        assert not exact["incomplete"] and exact["scope_cgroup_id"] is None, exact
        assert exact["counters"]["starts"] == 3, exact
        assert [(row["destination_ip"], row["destination_port"], row["outcome"]) for row in exact["events"]] == [
            ("127.0.0.1", port4, "established"),
            ("::1", port6, "established"),
            ("127.0.0.1", refused, "closed_before_established"),
        ], exact
        assert [row["namespace_tid"] for row in exact["events"]] == [pid, tid, pid]
        assert all(row["namespace_tgid"] == pid and row["duration_ns"] > 0 for row in exact["events"])

        grouped, _, child = capture("group", ports, "--tcp-cgroup")
        assert not grouped["incomplete"] and grouped["scope_cgroup_id"]
        assert len(grouped["events"]) == 1 and grouped["events"][0]["namespace_tgid"] == child, grouped
        assert grouped["events"][0]["cgroup_id"] == grouped["scope_cgroup_id"]

        sampled, _, _ = capture("sample", ports, "--tcp-sample-ppm", "1")
        assert sampled["counters"]["starts"] == 12 and sampled["counters"]["sampled_out"] > 0, sampled
        assert not sampled["incomplete"]

        capped, _, _ = capture("exact", ports, "--max-events", "1")
        assert capped["userspace_drops"] == 2 and capped["incomplete"], capped

        stalled, stalled_port = bind(socket.AF_INET, "127.0.0.1", stack)
        stalled.listen(0)
        stack.enter_context(socket.create_connection(("127.0.0.1", stalled_port), timeout=2))
        pressure, _, _ = capture("pending", (stalled_port, port6, refused), "--max-pending-connections", "1")
        assert pressure["counters"]["starts"] == 3 and pressure["counters"]["pending_drops"] == 2, pressure
        assert pressure["pending_at_stop"] == 1 and pressure["incomplete"], pressure
    print(json.dumps({
        "kernel": exact["kernel"], "ipv4_ipv6_established": exact["counters"]["established"],
        "closed_before_established": exact["counters"]["closed_before_established"],
        "thread_and_decoy_scope_verified": True, "cgroup_child_verified": True,
        "sampled_out": sampled["counters"]["sampled_out"], "userspace_budget_drops": capped["userspace_drops"],
        "pending_map_drops": pressure["counters"]["pending_drops"], "pending_at_stop": pressure["pending_at_stop"],
        "post_attach_capabilities": 0,
    }))


if __name__ == "__main__":
    main()
