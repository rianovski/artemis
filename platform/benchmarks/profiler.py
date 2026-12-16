#!/usr/bin/env python3
"""Finite, checksum-verified target work with separately budgeted eBPF collection."""
import argparse
import datetime
import hashlib
import json
from pathlib import Path
import platform
import secrets
import selectors
import subprocess
import sys
import tarfile
import time

from environment import cpu_model, memory_bytes

ROOT = Path(__file__).resolve().parent.parent
MASK = (1 << 64) - 1


def advance(seed, iterations):
    multiplier, addition = 1, 0
    step_multiplier, step_addition = 1664525, 1013904223
    while iterations:
        if iterations & 1:
            multiplier = step_multiplier * multiplier & MASK
            addition = (step_multiplier * addition + step_addition) & MASK
        step_addition = (step_multiplier * step_addition + step_addition) & MASK
        step_multiplier = step_multiplier * step_multiplier & MASK
        iterations >>= 1
    return (multiplier * seed + addition) & MASK


def docker(*args, check=True):
    result = subprocess.run(["docker", *args], capture_output=True, text=True, timeout=60)
    if check and result.returncode:
        raise RuntimeError(result.stdout + result.stderr)
    return result


def line(stream, timeout):
    with selectors.DefaultSelector() as selector:
        selector.register(stream, selectors.EVENT_READ)
        assert selector.select(timeout), "workload/collector readiness deadline exceeded"
        data = stream.readline(1_048_577)
    assert data and len(data) <= 1_048_576, "missing or oversized control record"
    return json.loads(data)


def inspect(name):
    row = json.loads(docker("inspect", name).stdout)[0]
    return {"image":row["Image"], "user":row["Config"]["User"],
            "limits":{key:row["HostConfig"].get(key) for key in ["NanoCpus","Memory","PidsLimit","ReadonlyRootfs","CapDrop","CapAdd","SecurityOpt","PidMode","NetworkMode"]},
            "exit_code":row["State"]["ExitCode"], "oom_killed":row["State"]["OOMKilled"]}


def trial(args, output, iterations, threads, frequency):
    output.mkdir()
    target_name = "artemis-profiler-bench-target-" + secrets.token_hex(5)
    collector_name = "artemis-profiler-bench-collector-" + secrets.token_hex(5)
    target = collector = None
    try:
        command = ["docker","run","-i","--name",target_name,"--network=none","--user=0:0","--read-only","--cap-drop=ALL","--security-opt=no-new-privileges:true",f"--cpus={threads}","--memory=128m","--pids-limit=32","--entrypoint","/usr/local/bin/artemis-profiler-bench-fixture",args.workload_image,str(iterations),str(threads)]
        target = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        ready = line(target.stdout, 15)
        assert ready["event"] == "workload_ready"
        assert ready["warmup_state"] == advance(17, ready["warmup_iterations"])
        (output / "warmup.json").write_text(json.dumps(ready, indent=2) + "\n")
        if frequency:
            command = ["docker","run","--name",collector_name,"--network=none","--pid=container:"+target_name,"--user=0:0","--read-only","--cap-drop=ALL","--cap-add=BPF","--cap-add=PERFMON","--cap-add=SETUID","--cap-add=SETGID","--security-opt=no-new-privileges:true","--cpus=1","--memory=256m","--pids-limit=16",args.profiler_image,"--pid","1","--duration",str(args.capture_seconds),"--frequency",str(frequency),"--notify-ready"]
            before = time.perf_counter_ns()
            collector = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            readiness = line(collector.stderr, 15)
            assert readiness["event"] == "capture_ready" and readiness["uid"] == 65532 and readiness["cap_eff"] == 0
            readiness["host_docker_start_to_observed_ready_ns"] = time.perf_counter_ns() - before
            (output / "collector-ready.json").write_text(json.dumps(readiness, indent=2) + "\n")
        target.stdin.write("GO\n"); target.stdin.flush()
        work = line(target.stdout, args.capture_seconds + 10)
        assert work["iterations_per_thread"] == iterations and work["threads"] == threads
        assert work["states"] == [advance(seed, iterations) for seed in range(1, threads + 1)]
        assert work["wall_ns"] > 0 and work["cpu_ns"] > 0 and work["process_peak_rss_bytes"] > 0
        (output / "work.json").write_text(json.dumps(work, indent=2) + "\n")
        if collector:
            stdout, stderr = collector.communicate(timeout=args.capture_seconds + 10)
            assert collector.returncode == 0, stderr
            capture = json.loads(stdout)
            assert work["wall_ns"] < capture["elapsed_ns"] / 2, "target work did not fit comfortably inside capture"
            assert capture["sampled_events"] > 5 and capture["counters"]["aggregation_drops"] == 0
            assert capture["collector_uid"] == 65532 and capture["collector_cap_eff"] == 0
            assert all(row["namespace_tgid"] == 1 for row in capture["rows"])
            assert len({row["namespace_tid"] for row in capture["rows"]}) >= threads
            assert any(row["user_frames"] for row in capture["rows"])
            assert capture["process_cpu_ns_before_output"] >= 0 and capture["process_peak_rss_bytes_before_output"] > 0
            (output / "capture.json").write_text(json.dumps(capture, indent=2) + "\n")
            (output / "collector-final-stderr.log").write_text(stderr)
            collector_facts = inspect(collector_name)
            assert collector_facts["image"] == args.profiler_image_id
            assert collector_facts["exit_code"] == 0 and not collector_facts["oom_killed"]
            (output / "collector-container.json").write_text(json.dumps(collector_facts, indent=2) + "\n")
        target.stdin.write("QUIT\n"); target.stdin.flush(); target.stdin.close()
        assert target.wait(timeout=10) == 0, target.stderr.read()
        facts = inspect(target_name)
        assert facts["exit_code"] == 0 and not facts["oom_killed"]
        assert facts["image"] == args.workload_image_id
        (output / "target-container.json").write_text(json.dumps(facts, indent=2) + "\n")
        return work
    except BaseException:
        for name, label in [(target_name,"target"),(collector_name,"collector")]:
            logs = docker("logs", name, check=False)
            (output / f"failure-{label}.log").write_text(logs.stdout + logs.stderr)
        raise
    finally:
        for name in [collector_name, target_name]:
            docker("rm", "-f", name, check=False)
        for process in [collector, target]:
            if process is not None and process.poll() is None:
                process.terminate()
                process.wait(timeout=10)


def freeze(output):
    files = []
    for folder in ["crates","services","deploy","configs","tests","benchmarks","eBPF"]:
        files += [p for p in (ROOT/folder).rglob("*") if p.is_file() and not any(part in p.parts for part in ["results","__pycache__"]) and p.name != "metrics.toml"]
    files += [ROOT/name for name in ["Cargo.toml","Cargo.lock","rust-toolchain.toml","Makefile",".dockerignore","LICENSE"]]
    hashes = {str(path.relative_to(ROOT)):hashlib.sha256(path.read_bytes()).hexdigest() for path in sorted(files)}
    with tarfile.open(output / "source.tar.gz", "w:gz") as archive:
        for path in sorted(files): archive.add(path, arcname=str(path.relative_to(ROOT)))
    (output / "source-manifest.json").write_text(json.dumps({"files":hashes,"archive_sha256":hashlib.sha256((output/"source.tar.gz").read_bytes()).hexdigest()},indent=2)+"\n")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--iterations", type=int)
    parser.add_argument("--target-seconds", type=float, default=2.0)
    parser.add_argument("--capture-seconds", type=int, default=8)
    parser.add_argument("--threads", default="1,2")
    parser.add_argument("--frequencies", default="0,49,99")
    parser.add_argument("--profiler-image", default="artemis-profiler:phase4")
    parser.add_argument("--workload-image", default="artemis-profiler-test:phase4")
    args = parser.parse_args()
    assert 1 <= args.runs <= 20 and 1 <= args.target_seconds <= 5 and 4 <= args.capture_seconds <= 30
    threads = [int(value) for value in args.threads.split(",")]
    frequencies = [int(value) for value in args.frequencies.split(",")]
    assert threads and all(1 <= value <= 4 for value in threads)
    assert len(set(threads)) == len(threads) and len(set(frequencies)) == len(frequencies)
    assert frequencies and frequencies.count(0) == 1 and all(0 <= value <= 1000 for value in frequencies)
    assert not docker("ps","-q").stdout.strip(), "measure without unrelated active containers"
    args.output = args.output.resolve(); args.output.mkdir(parents=True, exist_ok=False)
    images = {}
    for name in [args.profiler_image, args.workload_image]:
        row = json.loads(docker("image","inspect",name).stdout)[0]
        images[name] = {key:row.get(key) for key in ["Id","RepoDigests","Architecture","Os","Created"]}
    args.profiler_image_id = images[args.profiler_image]["Id"]
    args.workload_image_id = images[args.workload_image]["Id"]
    info = json.loads(docker("info","--format","{{json .}}").stdout)
    environment = {"captured_at_utc":datetime.datetime.now(datetime.timezone.utc).isoformat(),"host_system":platform.system(),"host_kernel":platform.release(),"host_architecture":platform.machine(),"host_cpu":cpu_model(),"host_memory_bytes":memory_bytes(),"driver_python":sys.version,"docker":{key:info.get(key) for key in ["ServerVersion","KernelVersion","OperatingSystem","Architecture","NCPU","MemTotal","Driver","CgroupVersion"]},"images":images,"physical_storage_device_type":None,"cpu_affinity":"quotas, not pinned cores","filesystem_cache":"warm; not dropped","host_background_activity":"uncontrolled"}
    environment["clang"] = docker("run","--rm","--network=none","--read-only","--cap-drop=ALL","--entrypoint","clang",args.workload_image,"--version").stdout
    environment["rustc"] = docker("run","--rm","--network=none","--read-only","--cap-drop=ALL","--entrypoint","rustc",args.workload_image,"-Vv").stdout
    environment["build_packages"] = docker("run","--rm","--network=none","--read-only","--cap-drop=ALL","--entrypoint","dpkg-query",args.workload_image,"-W","clang","libbpf-dev","linux-libc-dev").stdout
    (args.output / "environment.json").write_text(json.dumps(environment,indent=2)+"\n")
    freeze(args.output)
    iterations = args.iterations
    if iterations is None:
        calibration = trial(args, args.output/"calibration-excluded", 100_000_000, 1, 0)
        iterations = max(100_000_000, min(10_000_000_000, round(100_000_000 * args.target_seconds * 1e9 / calibration["wall_ns"] / 10_000_000) * 10_000_000))
    assert 1 <= iterations <= 100_000_000_000
    manifest = {key:value for key,value in vars(args).items() if key != "output"}
    manifest.update({"iterations_per_thread":iterations,"output":str(args.output),"workload":"uint64 affine recurrence modulo 2^64; verified exact final state per thread; fixed 10M warmup before ready","sampling":"global per-CPU software CPU-clock events; target namespace/TGID filter; capture begins before target GO and target remains alive until collector exit","resource_scopes":"target gets thread-count CPU quota and 128MiB; collector separate 1CPU/256MiB cgroup; host driver outside VM","measurement":"target process CPU/wall only during fixed work; collector CPU and peak RSS before final diagnostic serialization/output; kernel probe cost is not all charged to collector process"})
    (args.output/"manifest.json").write_text(json.dumps(manifest,indent=2)+"\n")
    for repetition in range(args.runs):
        for count in threads if repetition % 2 == 0 else reversed(threads):
            order = frequencies[repetition % len(frequencies):] + frequencies[:repetition % len(frequencies)]
            for frequency in order:
                case = args.output/f"threads-{count}-hz-{frequency}-run-{repetition}"
                result = trial(args,case,iterations,count,frequency)
                print(json.dumps({"threads":count,"frequency_hz":frequency,"repetition":repetition,"operations":iterations*count,"wall_ns":result["wall_ns"],"cpu_ns":result["cpu_ns"],"checksum_verified":True}),flush=True)
    frozen = json.loads((args.output/"source-manifest.json").read_text())["files"]
    for name,digest in frozen.items():
        assert hashlib.sha256((ROOT/name).read_bytes()).hexdigest() == digest, "source changed during measurement"


if __name__ == "__main__":
    main()
