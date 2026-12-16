#!/usr/bin/env python3
"""Check socket I/O accounting against known IPv4 and IPv6 payload sizes."""

from contextlib import ExitStack
import json
import os
import socket
import subprocess
import sys


PROFILER = "/workspace/target/release/artemis-profiler"
OBJECT = "/network-io.bpf.o"
WORKER = """
import os, socket, sys
assert os.read(0, 1) == b'1'
if sys.argv[1] == 'cgroup':
    pid = os.fork()
    if pid:
        assert os.waitpid(pid, 0) == (pid, 0)
        sys.exit(0)
for index, value in enumerate(sys.argv[2:]):
    with socket.socket(fileno=int(value)) as sock:
        sock.settimeout(2)
        if index % 2 == 0:
            assert sock.recv(2, socket.MSG_PEEK) == b'rr'
            assert sock.recv(8+index, socket.MSG_WAITALL) == b'r'*(8+index)
            assert sock.send(b's'*(4+index)) == 4+index
        else:
            data, _, flags, _ = sock.recvmsg(3, 0, socket.MSG_TRUNC)
            assert data == b'rrr' and flags & socket.MSG_TRUNC
            assert sock.send(b's'*(4+index)) == 4+index
            assert sock.send(b'') == 0
            sock.setblocking(False)
            try:
                sock.recv(1)
            except BlockingIOError:
                pass
            else:
                raise AssertionError('expected an empty receive queue')
"""


def command(pid, *options):
    return [PROFILER, "--network-io", "--pid", str(pid), "--object", OBJECT, *options]


def sockets(family, address, stack, index):
    listener = stack.enter_context(socket.socket(family))
    listener.bind((address, 0))
    listener.listen()
    stream = stack.enter_context(socket.socket(family))
    stream.connect(listener.getsockname())
    peer = stack.enter_context(listener.accept()[0])
    peer.sendall(b"r" * (8 + index))

    datagram_peer = stack.enter_context(socket.socket(family, socket.SOCK_DGRAM))
    datagram_peer.bind((address, 0))
    datagram = stack.enter_context(socket.socket(family, socket.SOCK_DGRAM))
    datagram.connect(datagram_peer.getsockname())
    datagram_peer.sendto(b"r" * 16, datagram.getsockname())
    return stream, datagram, peer


def capture(group):
    with ExitStack() as stack:
        stream4, datagram4, peer4 = sockets(socket.AF_INET, "127.0.0.1", stack, 0)
        stream6, datagram6, _ = sockets(socket.AF_INET6, "::1", stack, 2)
        fds = tuple(sock.fileno() for sock in (stream4, datagram4, stream6, datagram6))
        target = stack.enter_context(subprocess.Popen(
            [sys.executable, "-c", WORKER, "cgroup" if group else "pid", *map(str, fds)],
            pass_fds=fds, stdin=subprocess.PIPE, stderr=subprocess.PIPE,
        ))
        options = ["--network-cgroup"] if group else []
        collector = stack.enter_context(subprocess.Popen(
            command(target.pid, "--duration", "5", "--notify-ready", *options),
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        ))
        line = collector.stderr.readline()
        assert line.startswith("{"), line + collector.stderr.read()
        ready = json.loads(line)
        assert ready["event"] == "capture_ready" and ready["uid"] == 65532 and ready["cap_eff"] == 0, ready
        if not group:
            peer4.sendall(b"decoy")
        _, error = target.communicate(input=b"1", timeout=8)
        assert target.returncode == 0, error
        stdout, stderr = collector.communicate(timeout=8)
        assert collector.returncode == 0, stderr
        result = json.loads(stdout)
    assert result["target_exited"] and result["kernel"]["load_attach_tested"]
    assert result["collector_cap_eff"] == 0 and bool(result["scope_cgroup_id"]) == group
    rows = {(r["socket_family"], r["protocol"], r["direction"]):
            (r["bytes"], r["successful_calls"], r["failed_calls"]) for r in result["rows"]}
    assert rows == {
        ("ipv4", "tcp", "send"): (4, 1, 0),
        ("ipv4", "tcp", "receive"): (8, 1, 0),
        ("ipv4", "udp", "send"): (5, 2, 0),
        ("ipv4", "udp", "receive"): (3, 1, 1),
        ("ipv6", "tcp", "send"): (6, 1, 0),
        ("ipv6", "tcp", "receive"): (10, 1, 0),
        ("ipv6", "udp", "send"): (7, 2, 0),
        ("ipv6", "udp", "receive"): (3, 1, 1),
    }, result
    return result


def main():
    if sys.argv[1:] == ["--without-capabilities"]:
        denied = subprocess.run(command(os.getpid()), text=True, capture_output=True, timeout=5)
        assert denied.returncode != 0 and "CAP_BPF and CAP_PERFMON" in denied.stderr and not denied.stdout
        print(json.dumps({"without_capabilities_rejected": True}))
        return
    exact = capture(False)
    group = capture(True)
    print(json.dumps({"kernel": exact["kernel"], "rows": exact["rows"], "cgroup_child_verified": True,
                      "cgroup_id": group["scope_cgroup_id"], "decoy_and_peek_excluded": True,
                      "truncated_udp_capped": True, "post_attach_capabilities": 0}))


if __name__ == "__main__":
    main()
