#!/usr/bin/env python3
"""Run paired Artemis and Pyroscope profile storage cases on fresh volumes."""

import argparse
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import secrets
import shutil
import sys
import time

from environment import command, cpu_model, memory_bytes
from logs_service import BENCH_SOURCES as LOG_HELPERS, freeze
from metrics_service import inspect, public_inspection
from profiles_service_driver import BATCH, KINDS, SAMPLES, SEED, STEP_NS, WARMUP
from traces_service import ISOLATION, ROOT, docker, host_volume_info, mount, save, sha

PYROSCOPE = "grafana/pyroscope:2.4.3@sha256:bf667534cd403320573063894e3faba20a5a5d1bfb92eddaecfabeb2446c502b"
SOURCES = LOG_HELPERS + [
    "benchmarks/profiles_service.py", "benchmarks/profiles_service_driver.py",
    "benchmarks/summarize_profiles_service.py", "benchmarks/fixtures/pyroscope-local.yaml",
]


def artemis_config(token):
    return f'''bind = "127.0.0.1:9015"
admin_bind = "127.0.0.1:9016"
data_dir = "/var/lib/artemis/profiles"
retention_secs = 86400
maintenance_interval_secs = 3600

[logging]
level = "warn"

[[credentials]]
tenant = "benchmark"
token_sha256 = "{hashlib.sha256(token.encode()).hexdigest()}"
access = "read_write"
'''


def run_case(args, profiles, repetition, engine):
    assert not docker("ps", "-q").stdout.strip(), "unrelated container running"
    name = "artemis-profile-bench-" + secrets.token_hex(6)
    volume = name + "-data"
    token = secrets.token_urlsafe(32)
    case = args.output / f"{engine}-{profiles}-{repetition}"
    case.mkdir()
    image = args.images[engine]["Id"]
    driver_image = args.images["driver"]["Id"]
    artemis = engine == "artemis"
    uid = "65532:65532" if artemis else "10001:10001"
    storage = "/var/lib/artemis" if artemis else "/data"
    config = case / ("artemis.toml" if artemis else "pyroscope.yaml")
    target_config = "/etc/artemis/profiles.toml" if artemis else "/etc/pyroscope/benchmark.yaml"
    if artemis:
        config.write_text(artemis_config(token))
    else:
        shutil.copyfile(ROOT / "benchmarks/fixtures/pyroscope-local.yaml", config)
    config.chmod(0o644)
    docker("volume", "create", volume)
    try:
        if not artemis:
            docker("run", "--rm", "--network=none", "--user=0:0", *ISOLATION,
                   "--cap-add=CHOWN", "--mount", f"type=volume,src={volume},dst=/data",
                   "--entrypoint", "chown", driver_image, uid, "/data")
        startup = ["run", "-d", "--name", name, "--network=none", f"--user={uid}", *ISOLATION,
                   "--no-healthcheck", "--cpus=2", "--memory=1g", "--pids-limit=128",
                   "--mount", f"type=volume,src={volume},dst={storage}", *mount(config, target_config)]
        if not artemis:
            startup += ["--workdir=/data", "--tmpfs", "/tmp:uid=10001,gid=10001,mode=0700,size=64m"]
        startup.append(image)
        if not artemis:
            startup += ["-config.file=" + target_config, "-write-path=ingester", "-ingester.min-ready-duration=0"]
        docker(*startup)
        started = inspect(name)
        assert started["Image"] == image and started["Config"]["User"] == uid
        save(case / "container.json", public_inspection(started))

        def driver(phase):
            invocation = [
                "run", "--rm", f"--network=container:{name}", f"--pid=container:{name}",
                f"--user={uid}", *ISOLATION, "--cpus=1", "--memory=256m", "--pids-limit=64",
                "--env", "ARTEMIS_BENCHMARK_TOKEN", "--mount",
                f"type=volume,src={volume},dst=/volume,readonly",
            ]
            for filename in ("profiles_service_driver.py", "metrics_service_driver.py"):
                invocation += mount(ROOT / "benchmarks" / filename, "/bench/" + filename)
            invocation += [
                "--entrypoint", "/usr/bin/python3", driver_image, "/bench/profiles_service_driver.py",
                phase, "--engine", engine, "--profiles", str(profiles), "--queries", str(args.queries),
                "--start-ns", str(args.start_ns),
            ]
            result = docker(*invocation, token=token)
            assert token not in result.stdout + result.stderr
            parsed = json.loads(result.stdout)
            save(case / f"{phase}.json", parsed)
            return parsed

        ingest = driver("ingest")
        docker("kill", "--signal=KILL", name)
        killed = inspect(name)
        assert killed["State"]["ExitCode"] == 137 and not killed["State"]["OOMKilled"]
        save(case / "killed-container.json", public_inspection(killed))
        restart_start = time.perf_counter_ns()
        docker("start", name)
        recovery = driver("recovery")
        save(case / "restart.json", {
            "start_through_verification_ns": time.perf_counter_ns() - restart_start,
            "driver_ready_poll_ns": recovery["readiness_poll_ns"],
        })
        query = driver("query")
        if artemis:
            docker("stop", "--time=20", name)
        else:
            docker("kill", "--signal=KILL", name)
        stopped = inspect(name)
        assert stopped["State"]["ExitCode"] == (0 if artemis else 137) and not stopped["State"]["OOMKilled"]
        save(case / "final-container.json", public_inspection(stopped))
        print(f"{engine} profiles={profiles} repetition={repetition} verified", flush=True)
        return ingest["wire_sha256"], recovery["verification_sha256"], [
            (sample["first"], sample["type"], sample["sha256"]) for sample in query["samples"]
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
    parser.add_argument("--profiles", default="128,512,2048")
    parser.add_argument("--queries", type=int, default=160)
    parser.add_argument("--artemis-image", default="artemis-profiles:phase7-benchmark")
    parser.add_argument("--source-image", default="artemis-profiles-source:phase7")
    parser.add_argument("--driver-image", default="artemis-profiles-fixture:dev")
    args = parser.parse_args()
    sizes = [int(value) for value in args.profiles.split(",")]
    assert len(set(sizes)) == len(sizes) and all(BATCH <= size <= 3072 and size % BATCH == 0 for size in sizes)
    assert 1 <= args.runs <= 20 and 2 <= args.queries <= 1000
    assert not docker("ps", "-q").stdout.strip(), "run without unrelated active containers"
    args.output = args.output.resolve()
    args.output.mkdir(parents=True, exist_ok=False)
    args.images = {}
    for role, reference in [("artemis", args.artemis_image), ("source", args.source_image),
                            ("pyroscope", PYROSCOPE), ("driver", args.driver_image)]:
        row = json.loads(docker("image", "inspect", reference).stdout)[0]
        args.images[role] = {key: row.get(key) for key in ("Id", "RepoDigests", "Architecture", "Os", "Created")}
        args.images[role]["reference"] = reference
    args.start_ns = (int(time.time()) - 180) * 1_000_000_000
    frozen = freeze(args.output, args.images["source"]["Id"], args.images["artemis"]["Id"], "profiles", SOURCES)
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
        "pyroscope_build": docker("run", "--rm", "--network=none", *ISOLATION,
                                  args.images["pyroscope"]["Id"], "-version").stdout.strip(),
        "driver_python": docker("run", "--rm", "--network=none", *ISOLATION, "--entrypoint",
                                "/usr/bin/python3", args.images["driver"]["Id"], "--version").stdout.strip(),
        "images": args.images,
    })
    save(args.output / "manifest.json", {
        "command": sys.argv, "repetitions": args.runs, "profile_counts": sizes,
        "samples_per_profile": SAMPLES, "profiles_per_push": BATCH, "warmup_profiles": WARMUP,
        "queries_per_case": args.queries, "warmup_queries": 32, "profile_types": KINDS,
        "seed": SEED, "start_ns": args.start_ns, "timestamp_spacing_ns": STEP_NS,
        "wire": "Unary Connect gzip protobuf push, JSON flame graph queries, persistent HTTP loopback",
        "engine_limits": {"cpu": 2, "memory_bytes": 1_073_741_824, "pids": 128},
        "driver_limits": {"cpu": 1, "memory_bytes": 268_435_456, "pids": 64},
        "isolation": "Fresh named volume and loopback per case. No unrelated containers or CPU pinning.",
        "cache": "OS caches left intact. Query timing follows exhaustive recovery checks and warmup.",
        "ack": {"artemis": "Per-request WAL sync", "pyroscope": "Native ingester admission, v1 storage"},
        "marker": {"artemis": "ACK with synced WAL", "pyroscope": "Explicit flush plus complete local block metadata"},
        "recovery": "SIGKILL after marker. Check all retained profiles by unique leaf and exact aggregated values.",
        "authentication": "Artemis bearer credential. Pyroscope single-tenant on private loopback.",
    })
    expected = {}
    for repetition in range(args.runs):
        for profiles in (sizes if repetition % 2 == 0 else reversed(sizes)):
            engines = ("artemis", "pyroscope") if repetition % 2 == 0 else ("pyroscope", "artemis")
            for engine in engines:
                result = run_case(args, profiles, repetition, engine)
                assert expected.setdefault(profiles, result) == result, "corpus or graph results differ"
    assert all(sha(ROOT / path) == digest for path, digest in frozen.items()), "source changed during run"


if __name__ == "__main__":
    main()
