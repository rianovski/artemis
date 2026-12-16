#!/usr/bin/env python3
"""Run the paired Artemis/Tempo trace service benchmark with crash verification."""

import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import plistlib
import secrets
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import tomllib

from environment import command, cpu_model, memory_bytes
from metrics_service import inspect, public_inspection

ROOT = Path(__file__).resolve().parents[1]
TEMPO = "grafana/tempo:3.1.1@sha256:64e2fbd56d9c2b3412a4b430a58ea59e91a670b1e75f920a0c702213ad145044"
BENCH_SOURCES = [
    "benchmarks/traces_service.py",
    "benchmarks/traces_service_driver.py",
    "benchmarks/summarize_traces_service.py",
    "benchmarks/metrics_service.py",
    "benchmarks/metrics_service_driver.py",
    "benchmarks/environment.py",
    "benchmarks/fixtures/tempo-local.yaml",
]
BUILD_METADATA = [
    "Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "deploy/docker/Dockerfile",
    "tests/compatibility/requirements.txt", "tests/compatibility/requirements-traces.txt",
]
ISOLATION = ["--read-only", "--cap-drop=ALL", "--security-opt=no-new-privileges:true"]


def docker(*args, token=None, input_data=None, check=True):
    environment = os.environ.copy()
    if token:
        environment["ARTEMIS_BENCHMARK_TOKEN"] = token
    result = subprocess.run(
        ["docker", *args], env=environment, input=input_data,
        capture_output=True, text=True, timeout=240,
    )
    if check and result.returncode:
        raise RuntimeError(result.stderr + result.stdout)
    return result


def save(path, data):
    path.write_text(json.dumps(data, indent=2) + "\n")


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def image_file_sha256(image, source):
    container = docker("create", "--network=none", image).stdout.strip()
    try:
        with tempfile.TemporaryDirectory(prefix="artemis-image-hash-") as directory:
            destination = Path(directory) / "binary"
            docker("cp", f"{container}:{source}", str(destination))
            return sha(destination)
    finally:
        docker("rm", container)


def mount(source, destination):
    return ["--mount", f"type=bind,src={source},dst={destination},readonly"]


def build_sources():
    paths = set(BUILD_METADATA)
    workspace = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]
    for member in workspace["members"]:
        paths.update(
            str(path.relative_to(ROOT))
            for folder in ROOT.glob(member)
            for path in folder.rglob("*")
            if path.is_file() and path.suffix in {".toml", ".rs"}
        )
    return sorted(paths)


def freeze(output, driver_image, artemis_image):
    build_files = build_sources()
    build_hashes = {name: sha(ROOT / name) for name in build_files}
    file_list = "".join(f"{digest}  {name}\n" for name, digest in build_hashes.items())
    docker("run", "--rm", "-i", "--network=none", *ISOLATION,
           "--entrypoint", "sha256sum", driver_image, "--check", "-", input_data=file_list)

    binary_path = "/usr/local/bin/artemis-traces"
    binary_hashes = [
        image_file_sha256(image, binary_path)
        for image in [driver_image, artemis_image]
    ]
    assert binary_hashes[0] == binary_hashes[1], "release binary differs from source-bearing fixture"

    hashes = build_hashes | {name: sha(ROOT / name) for name in BENCH_SOURCES}
    with tarfile.open(output / "source.tar.gz", "w:gz") as archive:
        for name in sorted(hashes):
            archive.add(ROOT / name, arcname=name)
    save(output / "source-manifest.json", {
        "files": hashes,
        "archive_sha256": sha(output / "source.tar.gz"),
        "matched_fixture_runtime_binary_sha256": binary_hashes[0],
    })
    return hashes


def artemis_config(verifier):
    return f'''bind = "127.0.0.1:9011"
admin_bind = "127.0.0.1:9012"
grpc_bind = "127.0.0.1:4317"
data_dir = "/var/lib/artemis/traces"
retention_secs = 86400
maintenance_interval_secs = 3600
sampling_ppm = 1000000

[logging]
level = "warn"

[limits]
max_tenant_bytes = 134217728
max_total_bytes = 268435456

[[credentials]]
tenant = "single-tenant"
token_sha256 = "{verifier}"
access = "read_write"
'''


def host_volume_info():
    path = Path.home() / ".colima"
    if not path.is_dir():
        return None
    volumes = command("df", "-P", str(path))
    if not volumes:
        return None
    device = volumes.splitlines()[-1].split()[0]
    info = command("diskutil", "info", "-plist", device)
    if not info:
        return None
    values = plistlib.loads(info.encode())
    return {key: values[key] for key in ("FilesystemName", "SolidState", "Internal", "BusProtocol") if key in values}


def run_case(args, traces, repetition, engine):
    assert not docker("ps", "-q").stdout.strip(), "unrelated container running"
    name = "artemis-trace-bench-" + secrets.token_hex(6)
    volume = name + "-data"
    token = secrets.token_urlsafe(32)
    case = args.output / f"{engine}-{traces}-{repetition}"
    case.mkdir()
    image = args.images[engine]["Id"]
    driver_image = args.images["driver"]["Id"]
    uid = "65532:65532" if engine == "artemis" else "10001:10001"
    storage = "/var/lib/artemis" if engine == "artemis" else "/var/tempo"
    config = case / ("artemis.toml" if engine == "artemis" else "tempo.yaml")
    if engine == "artemis":
        config.write_text(artemis_config(hashlib.sha256(token.encode()).hexdigest()))
    else:
        shutil.copyfile(ROOT / "benchmarks/fixtures/tempo-local.yaml", config)
    config.chmod(0o644)
    docker("volume", "create", volume)
    try:
        if engine == "tempo":
            docker("run", "--rm", "--network=none", "--user=0:0", *ISOLATION,
                   "--cap-add=CHOWN", "--mount", f"type=volume,src={volume},dst=/data",
                   "--entrypoint", "chown", driver_image, uid, "/data")
        target_config = "/etc/artemis/traces.toml" if engine == "artemis" else "/etc/tempo.yaml"
        startup = ["run", "-d", "--name", name, "--network=none", *ISOLATION,
                   "--cpus=2", "--memory=1g", "--pids-limit=128",
                   "--mount", f"type=volume,src={volume},dst={storage}"]
        if engine == "tempo":
            startup += ["--tmpfs", "/tmp:mode=1777,size=16m"]
        startup += mount(config, target_config) + [image]
        if engine == "tempo":
            startup += ["-target=all", "-config.file=/etc/tempo.yaml"]
        docker(*startup)
        first = inspect(name)
        assert first["Image"] == image and first["Config"]["User"] == uid
        save(case / "container.json", public_inspection(first))

        def driver(phase, evidence_name=None):
            invocation = [
                "run", "--rm", f"--network=container:{name}", f"--pid=container:{name}",
                f"--user={uid}", *ISOLATION, "--cpus=1", "--memory=256m", "--pids-limit=64",
                "--env", "ARTEMIS_BENCHMARK_TOKEN", "--mount",
                f"type=volume,src={volume},dst=/data,readonly",
            ]
            for filename in ["traces_service_driver.py", "metrics_service_driver.py"]:
                invocation += mount(ROOT / "benchmarks" / filename, "/bench/" + filename)
            invocation += [
                "--entrypoint", "/opt/test-venv/bin/python", driver_image,
                "/bench/traces_service_driver.py", phase, "--engine", engine,
                "--traces", str(traces), "--queries", str(args.queries),
                "--searches", str(args.searches), "--start-ns", str(args.start_ns),
            ]
            raw = docker(*invocation, token=token)
            assert token not in raw.stdout and token not in raw.stderr
            result = json.loads(raw.stdout)
            save(case / f"{evidence_name or phase}.json", result)
            return result

        driver("metadata")
        driver("idle")
        ingest = driver("ingest")
        before_kill = time.perf_counter_ns()
        docker("kill", "--signal=KILL", name)
        killed = inspect(name)
        assert killed["State"]["ExitCode"] == 137 and not killed["State"]["OOMKilled"]
        save(case / "killed-container.json", public_inspection(killed))
        before_start = time.perf_counter_ns()
        docker("start", name)
        # Get an external ready observation without including full trace verification time.
        restarted = driver("metadata", "restart-ready")
        restart_ready_ns = time.perf_counter_ns() - before_start
        recovery = driver("recovery")
        assert ingest["verification_before_sigkill"] == recovery["verification"]
        save(case / "restart.json", {
            "kill_controller_ns": before_start - before_kill,
            "docker_start_through_driver_ready_exit_ns": restart_ready_ns,
            "driver_readiness_poll_ns": restarted["readiness_poll_ns"],
        })
        driver("query")
        if args.searches:
            driver("search")
        if engine == "artemis":
            docker("stop", "--time=20", name)
        else:
            # Tempo shutdown is outside the measurement and can wait on its scheduler.
            docker("kill", "--signal=KILL", name)
        final = inspect(name)
        assert final["State"]["ExitCode"] == (0 if engine == "artemis" else 137)
        assert not final["State"]["OOMKilled"]
        save(case / "final-container.json", public_inspection(final))
        logs = docker("logs", name)
        content = logs.stdout + logs.stderr
        assert token not in content
        (case / "server.log").write_text(content)
        print(json.dumps({"engine": engine, "traces": traces, "repetition": repetition,
                          "verified_after_sigkill": recovery["verification"]}), flush=True)
        return ingest["corpus_sha256"], recovery["verification"]["sha256"]
    except BaseException:
        logs = docker("logs", name, check=False)
        (case / "failure.log").write_text((logs.stdout + logs.stderr).replace(token, "[REDACTED]"))
        raise
    finally:
        docker("rm", "-f", name, check=False)
        docker("volume", "rm", volume)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--traces", default="128,1024,4096")
    parser.add_argument("--queries", type=int, default=512)
    parser.add_argument("--searches", type=int, default=128)
    parser.add_argument("--artemis-image", default="artemis-traces:phase5")
    parser.add_argument("--driver-image", default="artemis-traces-fixture:dev")
    args = parser.parse_args()
    sizes = [int(value) for value in args.traces.split(",")]
    assert sizes and len(set(sizes)) == len(sizes)
    assert all(16 <= size <= 4096 and size % 16 == 0 for size in sizes)
    assert 1 <= args.runs <= 20 and 1 <= args.queries <= 4096
    assert 0 <= args.searches <= 512
    assert not docker("ps", "-q").stdout.strip(), "run without unrelated active containers"
    args.output = args.output.resolve()
    args.output.mkdir(parents=True, exist_ok=False)
    args.images = {}
    for label, ref in [("artemis", args.artemis_image), ("tempo", TEMPO), ("driver", args.driver_image)]:
        row = json.loads(docker("image", "inspect", ref).stdout)[0]
        args.images[label] = {key: row.get(key) for key in ["Id", "RepoDigests", "Architecture", "Os", "Created"]}
        args.images[label]["reference"] = ref

    # Exercise a corpus older than Tempo's stock two-minute WAL timestamp slack.
    args.start_ns = (int(time.time()) - 180) * 1_000_000_000
    frozen = freeze(args.output, args.images["driver"]["Id"], args.images["artemis"]["Id"])
    info = json.loads(docker("info", "--format", "{{json .}}").stdout)
    save(args.output / "environment.json", {
        "captured_utc": datetime.now(timezone.utc).isoformat(),
        "host_cpu": cpu_model(), "host_memory_bytes": memory_bytes(),
        "host_os": command("uname", "-srm"), "controller_python": sys.version,
        "colima": command("colima", "version"),
        "docker": {key: info.get(key) for key in ["ServerVersion", "KernelVersion", "OperatingSystem",
                                                 "Architecture", "NCPU", "MemTotal", "Driver", "CgroupVersion"]},
        "vm_volume_filesystem": command("colima", "ssh", "--", "findmnt", "-T", "/var/lib/docker", "-no", "FSTYPE"),
        "colima_host_volume": host_volume_info(),
        "cache": "Filesystem cache left intact. ID queries run after restart, exhaustive verification, and 64 warmup queries.",
        "cpu_affinity": "Cgroup quotas, no pinned cores",
        "host_background_activity": "No other running containers. Host activity uncontrolled.",
        "rustc": docker("run", "--rm", "--network=none", *ISOLATION,
                        "--entrypoint", "rustc", args.images["driver"]["Id"], "-Vv").stdout.strip(),
        "tempo_build": docker("run", "--rm", "--network=none", *ISOLATION,
                             args.images["tempo"]["Id"], "-version").stdout.strip(),
        "python_packages": docker("run", "--rm", "--network=none", *ISOLATION,
                                  "--entrypoint", "/opt/test-venv/bin/pip",
                                  args.images["driver"]["Id"], "freeze").stdout.splitlines(),
        "images": args.images,
    })
    save(args.output / "manifest.json", {
        "command": sys.argv, "repetitions": args.runs, "trace_counts": sizes,
        "spans_per_trace": 8, "traces_per_request": 16, "warmup_traces": 32,
        "queries_per_case": args.queries, "warmup_queries": 64, "seed": 56291,
        "searches_per_case": args.searches, "warmup_searches": 16,
        "start_ns": args.start_ns, "wire": "OTLP protobuf, gzip level 3, HTTP loopback",
        "engine_limits": {"cpu": 2, "memory_bytes": 1_073_741_824, "pids": 128},
        "driver_limits": {"cpu": 1, "memory_bytes": 268_435_456, "pids": 64},
        "storage_boundary": {
            "artemis": "Per-request fsync before ACK",
            "tempo": "First observed complete object count in published local block metadata",
            "verification": "All acknowledged spans and their resource/scope metadata checked before and after SIGKILL",
        },
        "authentication": "Artemis bearer verifier, Tempo private loopback without bearer authentication",
        "teardown": "After timed phases, SIGTERM Artemis and SIGKILL Tempo",
    })
    expected = {}
    for repetition in range(args.runs):
        for size in (sizes if repetition % 2 == 0 else reversed(sizes)):
            engines = ["artemis", "tempo"] if repetition % 2 == 0 else ["tempo", "artemis"]
            for engine in engines:
                identity = run_case(args, size, repetition, engine)
                assert expected.setdefault(size, identity) == identity, "corpus or result changed between cases"
    assert all(sha(ROOT / path) == digest for path, digest in frozen.items()), "source changed during run"


if __name__ == "__main__":
    main()
