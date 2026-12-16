#!/usr/bin/env python3
"""Require real perf-event execution, namespace filtering and known user frames."""
import json
import os
from pathlib import Path
import subprocess
import sys
import time

PROFILER = "/workspace/target/release/artemis-profiler"
OBJECT = "/cpu.bpf.o"
WORKLOAD = "/usr/local/bin/artemis-cpu-fixture"


def invoke(*args, check=True):
    result = subprocess.run([PROFILER, *args], capture_output=True, text=True, timeout=15)
    if check and result.returncode:
        raise RuntimeError(result.stderr)
    return result


def main():
    metadata = json.loads(invoke("--check-kernel").stdout)
    if sys.argv[1:] == ["--without-capabilities"]:
        assert not metadata["cap_bpf"] and not metadata["cap_perfmon"]
        rejected = invoke("--pid", str(os.getpid()), "--object", OBJECT, check=False)
        assert rejected.returncode != 0 and "CAP_BPF and CAP_PERFMON" in rejected.stderr
        print(json.dumps({"without_capabilities_rejected":True,"kernel":metadata}))
        return
    assert metadata["cap_bpf"] and metadata["cap_perfmon"], metadata
    target = subprocess.Popen([WORKLOAD])
    decoy = subprocess.Popen([WORKLOAD])
    try:
        time.sleep(0.1)
        profile = json.loads(invoke("--pid", str(target.pid), "--object", OBJECT, "--duration", "2").stdout)
        assert profile["sampled_events"] > 5, profile
        assert profile["collector_uid"] == profile["collector_gid"] == 65532
        assert profile["collector_cap_eff"] == 0
        assert profile["kernel"]["load_attach_tested"] and not profile["kernel"]["preflight_only"]
        assert len(profile["rows"]) > 0 and len(profile["rows"]) <= 4096
        assert all(row["namespace_tgid"] == target.pid and row["namespace_tgid"] != decoy.pid for row in profile["rows"])
        assert len({row["host_tgid"] for row in profile["rows"]}) == 1
        symbols = []
        for line in subprocess.check_output(["nm", "-n", WORKLOAD], text=True).splitlines():
            fields = line.split()
            if len(fields) == 3 and fields[1] in {"T", "t"}:
                symbols.append((int(fields[0],16),fields[2]))
        lower = next(address for address,name in symbols if name == "artemis_cpu_inner")
        upper = min(address for address,_ in symbols if address > lower)
        assert any(lower <= frame < upper for row in profile["rows"] for frame in row["user_frames"]), "no sampled instruction belongs to the known CPU loop"
        assert all(not row["kernel_frames"] for row in profile["rows"]), "kernel stacks enabled without request"
        threaded = subprocess.Popen([WORKLOAD, "--threads"])
        try:
            multi = json.loads(invoke("--pid", str(threaded.pid), "--object", OBJECT, "--duration", "2").stdout)
            assert len({row["namespace_tid"] for row in multi["rows"]}) >= 2, multi
            assert all(row["namespace_tgid"] == threaded.pid for row in multi["rows"])
            pressured = json.loads(invoke("--pid", str(threaded.pid), "--object", OBJECT, "--duration", "2", "--max-rows", "1", "--stack-entries", "64").stdout)
            assert len(pressured["rows"]) == 1 and pressured["counters"]["aggregation_drops"] > 0
            assert pressured["incomplete"]
            assert pressured["counters"]["matched"] == pressured["sampled_events"] + pressured["counters"]["aggregation_drops"]
        finally:
            threaded.terminate(); threaded.wait(timeout=5)
        syscalls = subprocess.Popen([WORKLOAD, "--syscalls"])
        try:
            kernel_profile = json.loads(invoke("--pid", str(syscalls.pid), "--object", OBJECT, "--duration", "2", "--kernel-stacks").stdout)
            assert any(row["kernel_frames"] for row in kernel_profile["rows"]), kernel_profile
        finally:
            syscalls.terminate(); syscalls.wait(timeout=5)
        exited = subprocess.Popen(["sleep", "1"])
        try:
            invalid = invoke("--pid", str(exited.pid), "--object", OBJECT, "--duration", "2", check=False)
            assert invalid.returncode != 0 and "exited" in invalid.stderr and not invalid.stdout, invalid
        finally:
            exited.wait(timeout=5)
        assert not Path("/sys/fs/bpf/artemis").exists(), "unexpected persistent BPF pin"
        print(json.dumps({"real_kernel_capture":True,"selected_namespace_pid":target.pid,"decoy_namespace_pid":decoy.pid,"samples":profile["sampled_events"],"rows":len(profile["rows"]),"known_cpu_loop_frame":True,"target_exit_discarded":True,"thread_attribution":True,"thread_count":len({row["namespace_tid"] for row in multi["rows"]}),"kernel_stack_frames_observed":True,"syscall_samples":kernel_profile["sampled_events"],"aggregation_pressure_drops":pressured["counters"]["aggregation_drops"],"pressure_incomplete_reported":True,"kernel_stacks_default_disabled":True,"collector_uid":profile["collector_uid"],"collector_cap_eff":profile["collector_cap_eff"],"kernel_preflight":metadata}))
    finally:
        for child in [target,decoy]:
            child.terminate()
            child.wait(timeout=5)


if __name__ == "__main__":
    main()
