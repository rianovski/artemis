#!/usr/bin/env python3
"""Exercise real process lifecycle hooks and ring pressure."""

import json
import os
import signal
import subprocess
import sys


PROFILER = "/workspace/target/release/artemis-profiler"
OBJECT = "/process.bpf.o"
WORKER = """
import json, os, sys
os.read(0, 1)
children = []
for _ in range(int(sys.argv[1])):
    pid = os.fork()
    if pid == 0:
        os.execv("/usr/bin/true", ["true"])
    children.append(pid)
    assert os.waitpid(pid, 0) == (pid, 0)
print(json.dumps(children), flush=True)
if sys.argv[2] == "hold":
    os.read(0, 1)
os.execv("/usr/bin/false", ["false"])
"""


def command(pid, *options):
    return [PROFILER, "--process-events", "--pid", str(pid), "--object", OBJECT, *options]


def as_collector(pid, signum):
    subprocess.run(
        [sys.executable, "-c", "import os,sys; os.setuid(65532); os.kill(int(sys.argv[1]),int(sys.argv[2]))",
         str(pid), str(signum)], check=True, timeout=5,
    )


def capture(count, *options, pause=False):
    with subprocess.Popen([sys.executable, "-c", WORKER, str(count), "hold" if pause else "run"],
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          text=True) as target:
        with subprocess.Popen(command(target.pid, "--duration", "5", "--notify-ready", *options),
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as collector:
            line = collector.stderr.readline()
            assert line.startswith("{"), line + collector.stderr.read()
            ready = json.loads(line)
            assert ready["event"] == "capture_ready" and ready["uid"] == 65532 and ready["cap_eff"] == 0
            if pause:
                as_collector(collector.pid, signal.SIGSTOP)
            try:
                target.stdin.write("1")
                target.stdin.flush()
                children = json.loads(target.stdout.readline())
            finally:
                if pause:
                    as_collector(collector.pid, signal.SIGCONT)
                    target.stdin.write("1")
                    target.stdin.flush()
            target.stdin.close()
            assert target.wait(timeout=8) == 1, target.stderr.read()
            stdout, stderr = collector.communicate(timeout=8)
            assert collector.returncode == 0, stderr
            result = json.loads(stdout)
    assert result["target_exited"] and result["collector_cap_eff"] == 0
    assert result["collector_uid"] == result["collector_gid"] == 65532
    assert result["kernel"]["load_attach_tested"]
    stats = result["counters"]
    assert sum(stats[event] for event in ("fork", "exec", "exit")) == stats["emitted"] + stats["ring_drops"] + stats["read_failures"]
    assert stats["emitted"] == len(result["events"]) + result["userspace_drops"]
    assert stats["read_failures"] == 0
    return result, target.pid, children


def main():
    if sys.argv[1:] == ["--without-capabilities"]:
        denied = subprocess.run(command(os.getpid()), text=True, capture_output=True, timeout=5)
        assert denied.returncode != 0 and "CAP_BPF and CAP_PERFMON" in denied.stderr and not denied.stdout
        print(json.dumps({"without_capabilities_rejected": True}))
        return
    exact, pid, _ = capture(1)
    events = exact["events"]
    assert exact["scope_cgroup_id"] is None
    assert [row["event"] for row in events] == ["fork", "exec", "exit"], events
    assert all(row["namespace_tgid"] == pid for row in events)
    assert events[0]["related_host_tid"] != events[0]["host_tid"]
    assert events[1]["comm"] == "false" and events[2]["exit_status_raw"] == 256
    assert not exact["incomplete"]

    grouped, pid, children = capture(8, "--process-cgroup")
    events = grouped["events"]
    scope = grouped["scope_cgroup_id"]
    assert scope and all(event["cgroup_id"] == scope for event in events)
    forks = {row["related_host_tid"] for row in events if row["event"] == "fork" and row["namespace_tgid"] == pid}
    for child in children:
        selected = [row for row in events if row["namespace_tgid"] == child]
        assert [row["event"] for row in selected] == ["exec", "exit"], selected
        assert selected[0]["host_tid"] in forks and selected[1]["exit_status_raw"] == 0
    assert not grouped["incomplete"]

    capped, _, _ = capture(24, "--process-cgroup", "--max-events", "2")
    assert len(capped["events"]) == 2 and capped["userspace_drops"] > 0 and capped["incomplete"]
    pressured, _, _ = capture(256, "--process-cgroup", "--ring-bytes", "16384", pause=True)
    assert pressured["counters"]["ring_drops"] > 0 and pressured["incomplete"], pressured["counters"]
    print(json.dumps({
        "kernel": exact["kernel"], "pid_scope_events": len(exact["events"]), "cgroup_scope_children": len(children),
        "kernel_cgroup_id": scope, "userspace_budget_drops": capped["userspace_drops"],
        "kernel_ring_drops": pressured["counters"]["ring_drops"], "raw_exit_status_verified": True,
        "target_exit_preserved": True, "post_attach_capabilities": 0,
    }))


if __name__ == "__main__":
    main()
