#!/usr/bin/env python3
"""Run independent paired Artemis and Loki log service cases."""

import argparse
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import secrets
import shutil
import sys
import tarfile
import time

from environment import command, cpu_model, memory_bytes
from logs_service_driver import EVENTS_PER_STREAM, KINDS, SEED, STREAMS_PER_PUSH, WARMUP_QUERIES, WARMUP_STREAMS
from metrics_service import inspect, public_inspection
from traces_service import (
    ISOLATION, ROOT, build_sources, docker, host_volume_info, image_file_sha256, mount, save, sha,
)

LOKI = "grafana/loki:3.7.9@sha256:0db216b630ae1f348a1584c67f3cead8b4c1fc839169a39501db664744158e28"
BENCH_SOURCES = [
    "benchmarks/logs_service.py", "benchmarks/logs_service_driver.py",
    "benchmarks/summarize_logs_service.py", "benchmarks/fixtures/loki-local.yaml",
    "benchmarks/traces_service.py", "benchmarks/summarize_traces_service.py",
    "benchmarks/metrics_service.py", "benchmarks/metrics_service_driver.py",
    "benchmarks/environment.py",
]


def freeze(output, source_image, runtime_image, component="logs", bench_sources=BENCH_SOURCES):
    build_hashes = {name: sha(ROOT / name) for name in build_sources()}
    checks = "".join(f"{digest}  {name}\n" for name, digest in build_hashes.items())
    docker("run", "--rm", "-i", "--network=none", *ISOLATION,
           "--entrypoint", "sha256sum", source_image, "--check", "-", input_data=checks)
    binary = []
    for image, path in [(source_image, f"/workspace/target/release/artemis-{component}"),
                        (runtime_image, f"/usr/local/bin/artemis-{component}")]:
        binary.append(image_file_sha256(image, path))
    assert binary[0] == binary[1], "runtime and source-image release binaries differ"
    hashes = build_hashes | {name: sha(ROOT / name) for name in bench_sources}
    with tarfile.open(output / "source.tar.gz", "w:gz") as archive:
        for name in sorted(hashes):
            archive.add(ROOT / name, arcname=name)
    save(output / "source-manifest.json", {
        "files": hashes, "archive_sha256": sha(output / "source.tar.gz"),
        "matched_source_runtime_binary_sha256": binary[0],
    })
    return hashes


def artemis_config(token):
    return f'''bind = "127.0.0.1:9013"
admin_bind = "127.0.0.1:9014"
grpc_bind = "127.0.0.1:4319"
data_dir = "/var/lib/artemis/logs"
retention_secs = 86400
maintenance_interval_secs = 3600

[logging]
level = "warn"

[[credentials]]
tenant = "benchmark"
token_sha256 = "{hashlib.sha256(token.encode()).hexdigest()}"
access = "read_write"
'''


def run_case(args, streams, repetition, engine):
    assert not docker("ps", "-q").stdout.strip(), "unrelated container running"
    name = "artemis-log-bench-" + secrets.token_hex(6)
    volume = name + "-data"
    token = secrets.token_urlsafe(32)
    case = args.output / f"{engine}-{streams}-{repetition}"
    case.mkdir()
    image = args.images[engine]["Id"]
    driver_image = args.images["driver"]["Id"]
    artemis = engine == "artemis"
    uid = "65532:65532" if artemis else "10001:10001"
    storage = "/var/lib/artemis" if artemis else "/var/loki"
    config = case / ("artemis.toml" if artemis else "loki.yaml")
    config_destination = "/etc/artemis/logs.toml" if artemis else "/etc/loki-local.yaml"
    if artemis:
        config.write_text(artemis_config(token))
    else:
        shutil.copyfile(ROOT / "benchmarks/fixtures/loki-local.yaml", config)
    config.chmod(0o644)
    docker("volume", "create", volume)
    try:
        if not artemis:
            docker("run", "--rm", "--network=none", "--user=0:0", *ISOLATION,
                   "--cap-add=CHOWN", "--mount", f"type=volume,src={volume},dst=/data",
                   "--entrypoint", "chown", driver_image, uid, "/data")
        startup = [
            "run", "-d", "--name", name, "--network=none", f"--user={uid}", *ISOLATION, "--no-healthcheck",
            "--cpus=2", "--memory=1g", "--pids-limit=128",
            "--mount", f"type=volume,src={volume},dst={storage}",
            *mount(config, config_destination), image,
        ]
        if not artemis:
            startup += ["-target=all", "-config.file=/etc/loki-local.yaml"]
        docker(*startup)
        first = inspect(name)
        assert first["Image"] == image and first["Config"]["User"] == uid
        save(case / "container.json", public_inspection(first))

        def driver(phase):
            invocation = [
                "run", "--rm", f"--network=container:{name}", f"--pid=container:{name}",
                f"--user={uid}", *ISOLATION, "--cpus=1", "--memory=256m", "--pids-limit=64",
                "--env", "ARTEMIS_BENCHMARK_TOKEN", "--mount",
                f"type=volume,src={volume},dst=/data,readonly",
            ]
            for filename in ["logs_service_driver.py", "metrics_service_driver.py"]:
                invocation += mount(ROOT / "benchmarks" / filename, "/bench/" + filename)
            invocation += [
                "--entrypoint", "/usr/bin/python3", driver_image, "/bench/logs_service_driver.py",
                phase, "--engine", engine, "--streams", str(streams), "--queries", str(args.queries),
                "--start-ns", str(args.start_ns),
            ]
            raw = docker(*invocation, token=token)
            assert token not in raw.stdout and token not in raw.stderr
            result = json.loads(raw.stdout)
            save(case / f"{phase}.json", result)
            return result

        ingest = driver("ingest")
        kill_start = time.perf_counter_ns()
        docker("kill", "--signal=KILL", name)
        killed = inspect(name)
        assert killed["State"]["ExitCode"] == 137 and not killed["State"]["OOMKilled"]
        save(case / "killed-container.json", public_inspection(killed))
        restart_start = time.perf_counter_ns()
        docker("start", name)
        recovery = driver("recovery")
        save(case / "restart.json", {
            "kill_and_inspect_controller_ns": restart_start - kill_start,
            "start_through_full_verification_controller_ns": time.perf_counter_ns() - restart_start,
            "readiness_poll_ns": recovery["readiness_poll_ns"],
        })
        query = driver("query")
        if not artemis:
            driver("flush")
        docker("stop", "--time=30", name)
        stopped = inspect(name)
        assert stopped["State"]["ExitCode"] == 0 and not stopped["State"]["OOMKilled"], stopped["State"]
        save(case / "final-container.json", public_inspection(stopped))
        print(f"{engine} streams={streams} repetition={repetition} verified", flush=True)
        return ingest["wire_sha256"], recovery["verification"], [
            (sample["query"], sample["sha256"]) for sample in query["samples"]
        ]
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
    parser.add_argument("--streams", default="8,64,256")
    parser.add_argument("--queries", type=int, default=250)
    parser.add_argument("--artemis-image", default="artemis-logs:phase6-benchmark")
    parser.add_argument("--source-image", default="artemis-logs-source:phase6")
    parser.add_argument("--driver-image", default="artemis-logs-fixture:dev")
    args = parser.parse_args()
    sizes = [int(value) for value in args.streams.split(",")]
    assert len(set(sizes)) == len(sizes)
    assert all(4 <= size <= 512 and size % STREAMS_PER_PUSH == 0 for size in sizes)
    assert 1 <= args.runs <= 20 and len(KINDS) <= args.queries <= 1000
    assert not docker("ps", "-q").stdout.strip(), "run without unrelated active containers"
    args.output = args.output.resolve()
    args.output.mkdir(parents=True, exist_ok=False)
    args.images = {}
    for role, reference in [("artemis", args.artemis_image), ("source", args.source_image),
                            ("loki", LOKI), ("driver", args.driver_image)]:
        row = json.loads(docker("image", "inspect", reference).stdout)[0]
        args.images[role] = {key: row.get(key) for key in ("Id", "RepoDigests", "Architecture", "Os", "Created")}
        args.images[role]["reference"] = reference

    args.start_ns = (int(time.time()) - 180) * 1_000_000_000
    frozen = freeze(args.output, args.images["source"]["Id"], args.images["artemis"]["Id"])
    info = json.loads(docker("info", "--format", "{{json .}}").stdout)
    save(args.output / "environment.json", {
        "captured_utc": datetime.now(timezone.utc).isoformat(),
        "host_cpu": cpu_model(), "host_memory_bytes": memory_bytes(), "host_os": command("uname", "-srm"),
        "controller_python": sys.version, "colima": command("colima", "version"),
        "docker": {key: info.get(key) for key in ("ServerVersion", "KernelVersion", "OperatingSystem",
                                                  "Architecture", "NCPU", "MemTotal", "Driver", "CgroupVersion")},
        "vm_volume_filesystem": command("colima", "ssh", "--", "findmnt", "-T", "/var/lib/docker", "-no", "FSTYPE"),
        "colima_host_volume": host_volume_info(),
        "rustc": docker("run", "--rm", "--network=none", *ISOLATION, "--entrypoint", "rustc",
                        args.images["source"]["Id"], "-Vv").stdout.strip(),
        "loki_build": docker("run", "--rm", "--network=none", *ISOLATION,
                             args.images["loki"]["Id"], "-version").stdout.strip(),
        "driver_python": docker("run", "--rm", "--network=none", *ISOLATION, "--entrypoint",
                                "/usr/bin/python3", args.images["driver"]["Id"], "--version").stdout.strip(),
        "images": args.images,
    })
    save(args.output / "manifest.json", {
        "command": sys.argv, "repetitions": args.runs, "stream_counts": sizes,
        "events_per_stream": EVENTS_PER_STREAM, "streams_per_request": STREAMS_PER_PUSH,
        "warmup_streams": WARMUP_STREAMS, "queries_per_case": args.queries,
        "query_kinds": KINDS, "warmup_queries": WARMUP_QUERIES, "seed": SEED, "start_ns": args.start_ns,
        "wire": "Loki JSON push, gzip level 3, persistent HTTP loopback",
        "engine_limits": {"cpu": 2, "memory_bytes": 1_073_741_824, "pids": 128},
        "driver_limits": {"cpu": 1, "memory_bytes": 268_435_456, "pids": 64},
        "isolation": "Private loopback and fresh named volume per case. No unrelated containers. No CPU pinning.",
        "cache": "OS caches left intact. Queries run after recovery verification and warmup.",
        "ack": {"artemis": "Per-request fsync", "loki": "Native push ACK with WAL enabled"},
        "recovery": "SIGKILL after ACK window, driver exit and storage sample. Compare every event to input after restart.",
        "authentication": "Artemis bearer verifier. Loki single-tenant mode on isolated loopback.",
        "flush": "Loki asynchronous flush invoked only after recovery and queries. Poll chunk counter, confirm chunk files.",
    })
    expected = {}
    for repetition in range(args.runs):
        for streams in (sizes if repetition % 2 == 0 else reversed(sizes)):
            engines = ("artemis", "loki") if repetition % 2 == 0 else ("loki", "artemis")
            for engine in engines:
                result = run_case(args, streams, repetition, engine)
                assert expected.setdefault(streams, result) == result, "corpus or query results differ across runs"
    assert all(sha(ROOT / path) == digest for path, digest in frozen.items()), "source changed during run"


if __name__ == "__main__":
    main()
