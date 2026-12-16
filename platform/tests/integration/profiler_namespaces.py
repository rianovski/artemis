#!/usr/bin/env python3
"""Profile one owned container PID 1 while excluding another container's PID 1."""
import argparse
import json
from pathlib import Path
import secrets
import subprocess


def docker(*args):
    result = subprocess.run(["docker", *args], capture_output=True, text=True, timeout=30)
    if result.returncode:
        raise RuntimeError(result.stdout + result.stderr)
    return result.stdout


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--profiler-image", default="artemis-profiler:phase4")
    parser.add_argument("--workload-image", default="artemis-profiler-test:phase4")
    parser.add_argument("--capture", type=Path)
    parser.add_argument("--hide-btf", action="store_true")
    parser.add_argument("--kernel-stacks", action="store_true")
    args = parser.parse_args()
    names = ["artemis-profiler-namespace-" + secrets.token_hex(5) for _ in range(2)]
    try:
        for name in names:
            docker("run", "-d", "--name", name, "--network=none", "--user=0:0", "--read-only", "--cap-drop=ALL", "--security-opt=no-new-privileges:true", "--cpus=0.5", "--memory=128m", "--pids-limit=16", "--entrypoint", "/usr/local/bin/artemis-cpu-fixture", args.workload_image)
        pids = [int(docker("inspect", "--format", "{{.State.Pid}}", name)) for name in names]
        command = ["run", "--rm", "--network=none", "--pid=host", "--user=0:0", "--read-only", "--cap-drop=ALL", "--cap-add=BPF", "--cap-add=PERFMON", "--cap-add=SETUID", "--cap-add=SETGID", "--security-opt=no-new-privileges:true", "--cpus=1", "--memory=256m", "--pids-limit=16"]
        if args.hide_btf:
            command += ["--tmpfs", "/sys/kernel/btf:ro,size=4k"]
        command += [args.profiler_image, "--pid", str(pids[0]), "--duration", "2"]
        if args.kernel_stacks:
            command += ["--kernel-stacks"]
        output = docker(*command)
        capture = json.loads(output)
        assert capture["namespace_tgid"] == 1 and capture["sampled_events"] > 5
        assert all(row["host_tgid"] == pids[0] and row["host_tgid"] != pids[1] and row["namespace_tgid"] == 1 for row in capture["rows"])
        assert any(row["user_frames"] for row in capture["rows"])
        assert capture["collector_uid"] == 65532 and capture["collector_cap_eff"] == 0
        kernel_frames = any(row["kernel_frames"] for row in capture["rows"])
        if args.kernel_stacks:
            assert kernel_frames or capture["counters"]["kernel_stack_failures"] > 0
        else:
            assert not kernel_frames and capture["counters"]["kernel_stack_failures"] == 0
        if args.hide_btf:
            assert not capture["kernel"]["btf_readable"]
        if args.capture:
            args.capture.write_text(output)
        print(json.dumps({"real_cross_namespace_capture":True,"same_namespace_pid_in_two_containers":1,"selected_host_pid":pids[0],"excluded_host_pid":pids[1],"samples":capture["sampled_events"],"collector_uid":capture["collector_uid"],"collector_cap_eff":capture["collector_cap_eff"],"kernel_btf_readable":capture["kernel"]["btf_readable"],"kernel_stacks_requested":args.kernel_stacks,"kernel_frames_observed":kernel_frames,"kernel_stack_failures":capture["counters"]["kernel_stack_failures"]}))
    finally:
        for name in names:
            subprocess.run(["docker", "rm", "-f", name], capture_output=True, timeout=15)


if __name__ == "__main__":
    main()
