#!/usr/bin/env python3
"""Check the log benchmark matrix and summarize the independent repetitions."""

import argparse
import json
from pathlib import Path
import statistics

from summarize_traces_service import check_source, distribution, latencies, load


def phase_stats(data):
    assert data["before"]["start_ticks"] == data["after"]["start_ticks"]
    assert data["process_io_delta"] is not None
    return {
        "wall_ms": data["wall_ns"] / 1e6,
        "cpu_ms": data["process_cpu_seconds"] * 1e3,
        "peak_sampled_rss_bytes": data["peak_sampled_rss_bytes"],
        "process_write_bytes": data["process_io_delta"]["write_bytes"],
    }


def read_case(root, manifest, env, streams, repetition, engine):
    path = root / f"{engine}-{streams}-{repetition}"
    ingest, recovery, query, restart = [load(path / f"{name}.json") for name in
                                       ("ingest", "recovery", "query", "restart")]
    original = load(path / "container.json")
    killed = load(path / "killed-container.json")
    final = load(path / "final-container.json")
    for container in (original, killed, final):
        assert container["image_id"] == env["images"][engine]["Id"]
        assert not container["state"]["OOMKilled"]
        limits = container["host_config"]
        assert limits["NetworkMode"] == "none" and limits["ReadonlyRootfs"]
        assert limits["NanoCpus"] == manifest["engine_limits"]["cpu"] * 10**9
        assert limits["Memory"] == manifest["engine_limits"]["memory_bytes"]
    assert killed["state"]["ExitCode"] == 137 and final["state"]["ExitCode"] == 0
    assert killed["state"]["StartedAt"] != final["state"]["StartedAt"]
    count = streams * manifest["events_per_stream"]
    assert ingest["acknowledged_events"] == count
    assert len(ingest["ack_ns"]) == streams // manifest["streams_per_request"]
    retained_streams = streams + manifest["warmup_streams"]
    retained = retained_streams * manifest["events_per_stream"]
    assert recovery["verification"]["events"] == retained
    assert recovery["verification"]["streams"] == retained_streams
    assert ingest["warmup_events"] == retained - count
    assert len(query["samples"]) == manifest["queries_per_case"]
    result = {
        "engine": engine, "streams": streams, "repetition": repetition,
        "recovered_events_including_warmup": retained,
        "wire_sha256": ingest["wire_sha256"], "recovery_sha256": recovery["verification"]["sha256"],
        "native_ack_events_per_second": count * 1e9 / ingest["ingest"]["wall_ns"],
        "measured_raw_bytes": ingest["measured_raw_bytes"], "measured_wire_bytes": ingest["measured_wire_bytes"],
        "restart_through_verification_ms": restart["start_through_full_verification_controller_ns"] / 1e6,
        "idle_rss_bytes": ingest["idle"]["before"]["rss_bytes"],
        **{f"ack_{key}": value for key, value in latencies(ingest["ack_ns"]).items()},
        **{f"ingest_{key}": value for key, value in phase_stats(ingest["ingest"]).items()},
        **{f"query_{key}": value for key, value in phase_stats(query["phase"]).items()},
    }
    for kind in manifest["query_kinds"]:
        samples = [row for row in query["samples"] if row["kind"] == kind]
        result.update({
            **{f"query_{kind}_{key}": value for key, value in latencies([row["latency_ns"] for row in samples]).items()},
            f"query_{kind}_response_bytes_mean": statistics.mean(row["bytes"] for row in samples),
        })
    for label, storage in [("after_ack", ingest["storage_after_ack"]), ("after_recovery", recovery["storage"])]:
        assert storage["files_removed_during_sample"] == 0
        for field in ("logical_file_bytes", "allocated_file_bytes"):
            result[f"{label}_{field}_per_retained_event"] = storage[field] / retained
    if engine == "loki":
        flush = load(path / "flush.json")
        assert flush["chunks_flushed"] == flush["chunks"]["unique_files"] == retained_streams
        result.update({
            "flush_ack_ms": flush["flush_ack_ns"] / 1e6,
            "flush_through_poll_ms": flush["phase"]["wall_ns"] / 1e6,
            "chunk_logical_bytes_per_retained_event": flush["chunks"]["logical_file_bytes"] / retained,
        })
    identities = [(sample["kind"], sample["query"], sample["sha256"], sample["events"]) for sample in query["samples"]]
    return result, identities


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("result", type=Path)
    root = parser.parse_args().result
    check_source(root)
    manifest = load(root / "manifest.json")
    env = load(root / "environment.json")
    runs, summaries = [], []
    for streams in manifest["stream_counts"]:
        same = []
        for engine in ("artemis", "loki"):
            cases = []
            for repetition in range(manifest["repetitions"]):
                case, schedule = read_case(root, manifest, env, streams, repetition, engine)
                cases.append(case)
                same.append((case["wire_sha256"], case["recovery_sha256"], schedule,
                             case["measured_raw_bytes"], case["measured_wire_bytes"]))
            runs.extend(cases)
            excluded = {"engine", "streams", "repetition", "wire_sha256", "recovery_sha256"}
            summaries.append({
                "engine": engine, "streams": streams, "runs": len(cases),
                **{key: distribution([run[key] for run in cases]) for key in cases[0] if key not in excluded},
            })
        assert all(case == same[0] for case in same), streams
    print(json.dumps({
        "cases": len(runs),
        "recovered_event_observations_including_warmup": sum(run["recovered_events_including_warmup"] for run in runs),
        "summaries": summaries, "per_case": runs,
        "percentiles": "Nearest rank per case, then min, median and max across repetitions",
    }, indent=2))


if __name__ == "__main__":
    main()
