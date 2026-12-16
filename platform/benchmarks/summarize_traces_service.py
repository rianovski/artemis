#!/usr/bin/env python3
"""Validate the trace benchmark matrix and summarize every measured repetition."""

import argparse
import hashlib
import json
import math
from pathlib import Path
import statistics
import tarfile


def load(path):
    return json.loads(path.read_text())


def distribution(values):
    return {"min": min(values), "median": statistics.median(values), "max": max(values)}


def latencies(values):
    ordered = sorted(values)
    return {
        f"p{percentile}_ms": ordered[math.ceil(len(values) * percentile / 100) - 1] / 1e6
        for percentile in (50, 95, 99)
    }


def check_source(root):
    manifest = load(root / "source-manifest.json")
    archive = root / "source.tar.gz"
    assert hashlib.sha256(archive.read_bytes()).hexdigest() == manifest["archive_sha256"]
    with tarfile.open(archive, "r:gz") as contents:
        assert sorted(contents.getnames()) == sorted(manifest["files"])
        for name, digest in manifest["files"].items():
            assert hashlib.sha256(contents.extractfile(name).read()).hexdigest() == digest


def case(root, manifest, environment, size, repetition, engine):
    run = root / f"{engine}-{size}-{repetition}"
    ingest = load(run / "ingest.json")
    recovery = load(run / "recovery.json")
    query = load(run / "query.json")
    idle = load(run / "idle.json")
    restart = load(run / "restart.json")
    final = load(run / "final-container.json")
    assert load(run / "killed-container.json")["state"]["ExitCode"] == 137
    assert final["image_id"] == environment["images"][engine]["Id"]
    assert final["state"]["ExitCode"] == (0 if engine == "artemis" else 137)
    assert not final["state"]["OOMKilled"]
    measured = size * manifest["spans_per_trace"]
    traces = size + manifest["warmup_traces"]
    retained = traces * manifest["spans_per_trace"]
    assert ingest["acknowledged_measured_spans"] == measured
    assert ingest["warmup_spans"] == retained - measured
    assert len(ingest["native_ack_latencies_ns"]) == size // manifest["traces_per_request"]
    assert recovery["verification"] == ingest["verification_before_sigkill"]
    assert recovery["verification"]["spans"] == retained and recovery["verification"]["traces"] == traces
    if engine == "tempo":
        assert ingest["storage_marker"]["objects"] == traces
    assert len(query["samples"]) == manifest["queries_per_case"]

    native = ingest["native_ack"]
    complete = ingest["through_storage_marker"]
    query_phase = query["phase"]
    for phase in [native, complete, query_phase, idle]:
        assert phase["process_io_delta"] is not None
        assert phase["before"]["start_ticks"] == phase["after"]["start_ticks"]
    result = {
        "engine": engine,
        "measured_traces": size,
        "repetition": repetition,
        "recovered_spans_including_warmup": retained,
        "corpus_sha256": ingest["corpus_sha256"],
        "verification_sha256": recovery["verification"]["sha256"],
        "query_schedule": [sample["index"] for sample in query["samples"]],
        "native_ack_spans_per_second": measured * 1e9 / native["wall_ns"],
        "storage_marker_spans_per_second": measured * 1e9 / complete["wall_ns"],
        "native_ack_window_ms": native["wall_ns"] / 1e6,
        "storage_marker_window_ms": complete["wall_ns"] / 1e6,
        **{f"ack_{name}": value for name, value in latencies(ingest["native_ack_latencies_ns"]).items()},
        **{f"query_{name}": value for name, value in latencies([sample["latency_ns"] for sample in query["samples"]]).items()},
        "idle_cpu_seconds": idle["process_cpu_seconds"],
        "idle_rss_bytes": idle["before"]["rss_bytes"],
        "native_ingest_cpu_seconds": native["process_cpu_seconds"],
        "through_marker_cpu_seconds": complete["process_cpu_seconds"],
        "through_marker_peak_sampled_rss_bytes": complete["peak_sampled_rss_bytes"],
        "query_cpu_seconds": query_phase["process_cpu_seconds"],
        "query_peak_sampled_rss_bytes": query_phase["peak_sampled_rss_bytes"],
        "query_response_bytes_mean": statistics.mean(sample["bytes"] for sample in query["samples"]),
        "storage_at_marker_logical_bytes_per_retained_span": ingest["storage_at_marker"]["logical_file_bytes"] / retained,
        "storage_after_recovery_logical_bytes_per_retained_span": recovery["storage_after_recovery"]["logical_file_bytes"] / retained,
        "storage_after_recovery_allocated_bytes_per_retained_span": recovery["storage_after_recovery"]["allocated_file_bytes"] / retained,
        "process_write_bytes_per_measured_raw_protobuf_byte": complete["process_io_delta"]["write_bytes"] / ingest["measured_raw_protobuf_bytes"],
        "restart_controller_ms": restart["docker_start_through_driver_ready_exit_ns"] / 1e6,
    }
    if searches := manifest.get("searches_per_case", 0):
        search = load(run / "search.json")
        samples = search["samples"]
        assert len(samples) == searches
        phase = search["phase"]
        assert phase["process_io_delta"] is not None
        assert phase["before"]["start_ticks"] == phase["after"]["start_ticks"]
        result.update({
            "search_checksums": [
                (sample["service"], sample["matches"], sample["matched_ids_sha256"]) for sample in samples
            ],
            **{f"search_{name}": value for name, value in latencies([sample["latency_ns"] for sample in samples]).items()},
            "search_cpu_seconds": phase["process_cpu_seconds"],
            "search_peak_sampled_rss_bytes": phase["peak_sampled_rss_bytes"],
            "search_response_bytes_mean": statistics.mean(sample["bytes"] for sample in samples),
        })
    return result


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("result", type=Path)
    args = parser.parse_args()
    root = args.result
    manifest = load(root / "manifest.json")
    environment = load(root / "environment.json")
    check_source(root)
    runs = []
    summaries = []
    for size in manifest["trace_counts"]:
        by_engine = {}
        for engine in ("artemis", "tempo"):
            cases = [case(root, manifest, environment, size, rep, engine) for rep in range(manifest["repetitions"])]
            by_engine[engine] = cases
            runs.extend(cases)
        checks = by_engine["artemis"] + by_engine["tempo"]
        for field in ("corpus_sha256", "verification_sha256", "query_schedule", "search_checksums"):
            assert all(run.get(field) == checks[0].get(field) for run in checks), (size, field)
        for engine, cases in by_engine.items():
            metrics = {key: distribution([run[key] for run in cases]) for key in cases[0] if key not in {
                "engine", "measured_traces", "repetition", "recovered_spans_including_warmup",
                "corpus_sha256", "verification_sha256", "query_schedule", "search_checksums",
            }}
            summaries.append({"engine": engine, "measured_traces": size, "runs": len(cases), **metrics})
    for run in runs:
        del run["query_schedule"]
        run.pop("search_checksums", None)
    print(json.dumps({
        "cases": len(runs),
        "recovered_span_observations_including_warmup": sum(run["recovered_spans_including_warmup"] for run in runs),
        "summaries": summaries,
        "per_case": runs,
        "percentiles": "Nearest rank within each case, then min/median/max across independent cases",
    }, indent=2))


if __name__ == "__main__":
    main()
