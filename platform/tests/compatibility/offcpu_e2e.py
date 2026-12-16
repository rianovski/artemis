#!/usr/bin/env python3
"""Exercise typed scheduler attachment, accounting and cleanup on a real kernel."""

import json
import os
from pathlib import Path
import subprocess
import sys
import time


PROFILER = "/workspace/target/release/artemis-profiler"
OBJECT = "/offcpu.bpf.o"
WORKLOAD = "/usr/local/bin/artemis-cpu-fixture"


def command(pid, *options):
    return [PROFILER, "--off-cpu", "--pid", str(pid), "--object", OBJECT, *options]


def capture(pid, *options):
    result = subprocess.run(command(pid, "--duration", "1", *options), text=True,
                            capture_output=True, timeout=12)
    assert result.returncode == 0, result.stderr
    result = json.loads(result.stdout)
    counts = result["counters"]
    assert result["kind"] == "ebpf_offcpu_diagnostic"
    assert counts["scheduler_switches"] >= counts["eligible"] > 0
    assert counts["eligible"] == counts["sampled_out"] + counts["recorded"] + counts["start_drops"]
    assert counts["recorded"] == counts["completed"] + counts["correlation_drops"] + result["pending_at_stop"]
    assert counts["completed"] == result["sampled_intervals"] + counts["aggregation_drops"]
    assert result["sampled_intervals"] == sum(row["intervals"] for row in result["rows"])
    assert result["off_cpu_ns"] == sum(row["off_cpu_ns"] for row in result["rows"])
    assert result["collector_uid"] == result["collector_gid"] == 65532
    assert result["collector_cap_eff"] == 0
    assert result["kernel"]["attachment"] == "tp_btf/sched_switch"
    return result


def main():
    if sys.argv[1:] == ["--without-capabilities"]:
        denied = subprocess.run(command(os.getpid()), text=True, capture_output=True, timeout=5)
        assert denied.returncode != 0 and "CAP_BPF and CAP_PERFMON" in denied.stderr and not denied.stdout
        print(json.dumps({"without_capabilities_rejected": True}))
        return
    target = subprocess.Popen([WORKLOAD, "--sleep", "--threads"])
    decoy = subprocess.Popen([WORKLOAD, "--sleep", "--threads"])
    try:
        time.sleep(0.1)
        threads = sorted(int(thread.name) for thread in Path(f"/proc/{target.pid}/task").iterdir())
        cpus = sorted(os.sched_getaffinity(target.pid))
        assert len(threads) == 2 and len(cpus) >= 2, (threads, cpus)
        for tid, cpu in zip(threads, cpus[-2:]):
            os.sched_setaffinity(tid, {cpu})
        full = capture(target.pid, "--kernel-stacks")
        assert {row["namespace_tid"] for row in full["rows"]} == set(threads)
        assert all(row["namespace_tgid"] == target.pid and row["state"] == "interruptible"
                   for row in full["rows"])
        assert 1_000_000_000 <= full["off_cpu_ns"] <= 2 * full["elapsed_ns"], full
        symbols = [(int(fields[0], 16), fields[2])
                   for line in subprocess.check_output(["nm", "-n", WORKLOAD], text=True).splitlines()
                   if len(fields := line.split()) == 3 and fields[1] in {"T", "t"}]
        lower = next(address for address, name in symbols if name == "artemis_offcpu_wait")
        upper = min(address for address, _ in symbols if address > lower)
        assert any(lower <= frame < upper for row in full["rows"] for frame in row["user_frames"]), full
        assert all(row["kernel_frames"] for row in full["rows"]), full
        sampled = capture(target.pid, "--off-cpu-sample-ppm", "100000")
        assert sampled["counters"]["sampled_out"] > 0 and 0 < sampled["sampled_intervals"] < full["sampled_intervals"], sampled
        assert all(not row["kernel_frames"] for row in sampled["rows"])
        row_pressure = capture(target.pid, "--max-rows", "1", "--stack-entries", "64")
        assert len(row_pressure["rows"]) == 1 and row_pressure["counters"]["aggregation_drops"] > 0
        pending_pressure = capture(target.pid, "--max-pending-threads", "1")
        assert pending_pressure["pending_at_stop"] <= 1 and pending_pressure["counters"]["start_drops"] > 0
        assert row_pressure["incomplete"] and pending_pressure["incomplete"]
        with subprocess.Popen(command(target.pid, "--duration", "5", "--notify-ready"),
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as collector:
            ready = json.loads(collector.stderr.readline())
            assert ready["event"] == "capture_ready" and ready["cap_eff"] == 0
            subprocess.run([sys.executable, "-c",
                            "import os,signal,sys; os.setuid(65532); os.kill(int(sys.argv[1]),signal.SIGTERM)",
                            str(collector.pid)], check=True, timeout=5)
            stdout, stderr = collector.communicate(timeout=5)
            assert collector.returncode != 0 and not stdout and "cancelled" in stderr
        with subprocess.Popen(["sleep", "1"]) as ending:
            invalid = subprocess.run(command(ending.pid, "--duration", "2"), text=True,
                                     capture_output=True, timeout=6)
            assert invalid.returncode != 0 and not invalid.stdout and "exited" in invalid.stderr
        assert not Path("/sys/fs/bpf/artemis").exists()
        print(json.dumps({
            "kernel": full["kernel"], "target_namespace_pid": target.pid,
            "decoy_namespace_pid": decoy.pid, "separate_cpus": cpus[-2:],
            "thread_count": len(threads), "intervals": full["sampled_intervals"],
            "off_cpu_ns": full["off_cpu_ns"], "user_wait_frame": True, "kernel_wait_frames": True,
            "sampled_out": sampled["counters"]["sampled_out"],
            "aggregation_drops": row_pressure["counters"]["aggregation_drops"],
            "pending_drops": pending_pressure["counters"]["start_drops"],
            "post_attach_capabilities": 0, "cancellation_discarded": True, "exit_discarded": True,
        }))
    finally:
        for child in (target, decoy):
            child.terminate()
            child.wait(timeout=5)


if __name__ == "__main__":
    main()
