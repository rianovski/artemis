#!/usr/bin/env python3
"""Run isolated Artemis/VM durable-epoch workloads, preserving raw evidence."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import time

ROOT = Path(__file__).resolve().parent.parent


def docker(*args, token=None, check=True):
    environment = os.environ.copy()
    if token:
        environment["ARTEMIS_BENCHMARK_TOKEN"] = token
    result = subprocess.run(["docker", *args], env=environment, capture_output=True, text=True)
    if check and result.returncode:
        raise RuntimeError(result.stderr)
    return result


def inspect(name):
    return json.loads(docker("inspect", name).stdout)[0]


def public_inspection(data):
    # Deliberately exclude environment variables and resolved auth flags.
    return {"image_id": data["Image"], "user": data["Config"]["User"], "host_config": {key: data["HostConfig"].get(key) for key in ["NanoCpus", "Memory", "PidsLimit", "ReadonlyRootfs", "CapDrop", "SecurityOpt", "NetworkMode", "PidMode"]}, "state": {key: data["State"].get(key) for key in ["StartedAt", "FinishedAt", "ExitCode", "OOMKilled"]}}


def run_case(args, series, repetition, engine):
    suffix = secrets.token_hex(5)
    name = "artemis-metrics-bench-" + suffix
    volume = name + "-data"
    token = secrets.token_urlsafe(32)
    case = args.output / f"{engine}-{series}-{repetition}"
    case.mkdir()
    config = case / "metrics.toml"
    config.write_text(f'''bind = "127.0.0.1:9009"
admin_bind = "127.0.0.1:9010"
data_dir = "/var/lib/artemis/metrics"
retention_secs = 86400
maintenance_interval_secs = 3600
[cache]
enabled = false
[limits]
max_tenant_points = 1000000
max_tenant_state_bytes = 134217728
[[credentials]]
tenant = "benchmark"
token_sha256 = "{hashlib.sha256(token.encode()).hexdigest()}"
access = "read_write"
''')
    config.chmod(0o644)
    image = args.artemis_image if engine == "artemis" else args.victoria_image
    port, admin_port = (9009, 9010) if engine == "artemis" else (8428, 8428)
    storage = "/data/metrics" if engine == "artemis" else "/data/victoria"
    docker("volume", "create", volume)
    try:
        command = ["run", "-d", "--name", name, "--network=none", "--read-only", "--cap-drop=ALL", "--security-opt=no-new-privileges:true", "--cpus=2", "--memory=1g", "--pids-limit=128", "--env", "ARTEMIS_BENCHMARK_TOKEN", "--mount", f"type=volume,src={volume},dst=/var/lib/artemis"]
        if engine == "artemis":
            command += ["--mount", f"type=bind,src={config},dst=/etc/artemis/metrics.toml,readonly", image]
        else:
            command += [image, "-storageDataPath=/var/lib/artemis/victoria", "-httpListenAddr=127.0.0.1:8428", "-httpAuth.username=benchmark", "-httpAuth.password=%{ARTEMIS_BENCHMARK_TOKEN}", "-retentionPeriod=1d", "-search.disableCache", "-search.latencyOffset=0s", "-sortLabels", "-maxConcurrentInserts=2", "-search.maxConcurrentRequests=2", "-inmemoryDataFlushInterval=1s", "-dedup.minScrapeInterval=0s"]
        docker(*command, token=token)

        def driver(phase):
            command = ["run", "--rm", "--network=container:" + name, "--pid=container:" + name, "--user=65532:65532", "--read-only", "--cap-drop=ALL", "--security-opt=no-new-privileges:true", "--cpus=1", "--memory=256m", "--pids-limit=64", "--env", "ARTEMIS_BENCHMARK_TOKEN", "--mount", f"type=bind,src={ROOT / 'benchmarks/metrics_service_driver.py'},dst=/benchmark.py,readonly", "--mount", f"type=volume,src={volume},dst=/data,readonly", "--entrypoint", "python3", args.driver_image, "/benchmark.py", phase, "--engine", engine, "--port", str(port), "--admin-port", str(admin_port), "--series", str(series), "--epochs", str(args.epochs), "--warmup", str(args.warmup), "--queries", str(args.queries), "--base-ms", str(args.base_ms), "--storage-root", storage]
            result = docker(*command, token=token)
            data = json.loads(result.stdout)
            (case / f"{phase}.json").write_text(json.dumps(data, indent=2) + "\n")
            return data

        driver("ready")
        metadata = driver("metadata")
        assert metadata["process"]["io"] is not None, "process IO unavailable; do not invent amplification data"
        (case / "container.json").write_text(json.dumps(public_inspection(inspect(name)), indent=2) + "\n")
        driver("idle")
        ingested = driver("ingest")
        assert ingested["verified_points"] == series * (args.epochs + args.warmup) * 4
        if args.allocation_profile:
            assert ingested["allocation_delta_includes_warmup"]["artemis_allocator_allocations_total"] > 0, "allocation instrumentation is not active"
        driver("query")
        if engine == "victoria":
            previous = docker("logs", name)
            previous = previous.stdout + previous.stderr
            merged = driver("merge")
            current = docker("logs", name)
            current = current.stdout + current.stderr
            added = current[len(previous):] if current.startswith(previous) else current
            matches = re.findall(r'forced merge .*successfully finished in ([0-9.]+) seconds', added)
            assert matches, "VM merge completion was not proven"
            merged["logged_merge_seconds"] = float(matches[-1])
            (case / "merge.json").write_text(json.dumps(merged, indent=2) + "\n")
        before_restart = time.perf_counter_ns()
        docker("kill", "--signal=KILL", name)
        assert inspect(name)["State"]["ExitCode"] == 137
        docker("start", name)
        ready = driver("ready")
        recovery = {"controller_kill_start_ready_ns": time.perf_counter_ns() - before_restart, "ready": ready, "verification": driver("verify")}
        (case / "recovery.json").write_text(json.dumps(recovery, indent=2) + "\n")
        docker("stop", "--time=20", name)
        final = inspect(name)
        assert final["State"]["ExitCode"] == 0 and not final["State"]["OOMKilled"]
        logs = docker("logs", name).stdout + docker("logs", name).stderr
        assert token not in logs, "raw credential leaked to server logs"
        (case / "server.log").write_text(logs)
        (case / "final-container.json").write_text(json.dumps(public_inspection(final), indent=2) + "\n")
        if engine == "artemis":
            binary = case / "artemis-metrics"
            docker("cp", name + ":/usr/local/bin/artemis-metrics", str(binary))
            binary.chmod(0o755)
            compacted = docker("run", "--rm", "--network=none", "--user=65532:65532", "--read-only", "--cap-drop=ALL", "--security-opt=no-new-privileges:true", "--cpus=2", "--memory=1g", "--pids-limit=128", "--mount", f"type=bind,src={ROOT / 'benchmarks/metrics_service_driver.py'},dst=/benchmark.py,readonly", "--mount", f"type=bind,src={binary},dst=/artemis-metrics,readonly", "--mount", f"type=bind,src={config},dst=/metrics.toml,readonly", "--mount", f"type=volume,src={volume},dst=/var/lib/artemis", "--entrypoint", "python3", args.driver_image, "/benchmark.py", "compact", "--engine", engine, "--port", str(port), "--admin-port", str(admin_port), "--base-ms", str(args.base_ms), "--storage-root", "/var/lib/artemis/metrics", "--binary", "/artemis-metrics", "--config", "/metrics.toml", token=token)
            compacted = json.loads(compacted.stdout)
            assert compacted["cli"]["points"] == ingested["verified_points"]
            (case / "compact.json").write_text(json.dumps(compacted, indent=2) + "\n")
            binary.unlink()
            docker("start", name)
            driver("ready")
            driver("verify")
            docker("stop", "--time=20", name)
            assert inspect(name)["State"]["ExitCode"] == 0
        print(json.dumps({"engine": engine, "series": series, "repetition": repetition, "verified_points": ingested["verified_points"], "sigkill_recovered": recovery["verification"]["verified_points"]}), flush=True)
    except BaseException:
        logs = docker("logs", name, check=False)
        text = (logs.stdout + logs.stderr).replace(token, "[REDACTED]")
        (case / "failure.log").write_text(text)
        raise
    finally:
        docker("rm", "-f", name, check=False)
        docker("volume", "rm", volume)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--series", default="64,256,1024")
    parser.add_argument("--epochs", type=int, default=128)
    parser.add_argument("--warmup", type=int, default=4)
    parser.add_argument("--queries", type=int, default=1000)
    parser.add_argument("--engines", default="artemis,victoria")
    parser.add_argument("--allocation-profile", action="store_true")
    parser.add_argument("--artemis-image", default="artemis-metrics:phase3")
    parser.add_argument("--victoria-image", default="artemis-victoria-benchmark:phase3")
    parser.add_argument("--driver-image", default="artemis-tsdb-fixture:dev")
    args = parser.parse_args()
    args.output = args.output.resolve()
    if args.allocation_profile:
        assert args.engines == "artemis", "keep instrumented Rust profiling separate from the normal timing comparison"
    args.output.mkdir(parents=True, exist_ok=False)
    assert not docker("ps", "-q").stdout.strip(), "run without unrelated active containers"
    args.base_ms = (int(time.time()) - (args.epochs + args.warmup) * 4 - 120) * 1000
    manifest = {key: value for key, value in vars(args).items() if key != "output"}
    manifest["output"] = str(args.output)
    manifest["durable_completion"] = "four remote-write requests; VM snapshot/create barrier before epoch commit; Artemis fsync before each HTTP 204; VM snapshot cleanup outside commit latency but inside phase resources"
    manifest["transport"] = "separate resource-budgeted driver sharing server loopback network/PID namespace; no published ports"
    manifest["source_sha256"] = {str(path.relative_to(ROOT)): hashlib.sha256(path.read_bytes()).hexdigest() for path in [ROOT / "benchmarks/metrics_service.py", ROOT / "benchmarks/metrics_service_driver.py", ROOT / "Cargo.lock"]}
    (args.output / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    for repetition in range(args.runs):
        for series in map(int, args.series.split(",")):
            engines = args.engines.split(",")
            assert engines and all(engine in {"artemis", "victoria"} for engine in engines)
            for engine in (engines if repetition % 2 == 0 else reversed(engines)):
                run_case(args, series, repetition, engine)


if __name__ == "__main__":
    main()
