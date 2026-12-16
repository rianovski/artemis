#!/usr/bin/env python3
"""Validate the paired profile cases and retain per-case and aggregate metrics."""

import argparse
import json
from pathlib import Path
import statistics

from summarize_logs_service import phase_stats
from summarize_traces_service import check_source, distribution, latencies, load


def read_case(root, manifest, environment, profiles, repetition, engine):
    path = root / f"{engine}-{profiles}-{repetition}"
    ingest, recovery, query, restart = [load(path / f"{name}.json") for name in
                                       ("ingest", "recovery", "query", "restart")]
    original, killed, final = [load(path / name) for name in
                               ("container.json", "killed-container.json", "final-container.json")]
    for record in original, killed, final:
        limits = record["host_config"]
        assert record["image_id"] == environment["images"][engine]["Id"] and not record["state"]["OOMKilled"]
        assert limits["NetworkMode"] == "none" and limits["ReadonlyRootfs"]
        assert limits["NanoCpus"] == manifest["engine_limits"]["cpu"] * 10**9
        assert limits["Memory"] == manifest["engine_limits"]["memory_bytes"]
    assert killed["state"]["ExitCode"] == 137
    assert final["state"]["ExitCode"] == (0 if engine == "artemis" else 137)
    assert killed["state"]["StartedAt"] != final["state"]["StartedAt"]
    retained = profiles + manifest["warmup_profiles"]
    assert recovery["verified_profiles"] == retained and ingest["measured_profiles"] == profiles
    assert len(ingest["ack_ns"]) == profiles // manifest["profiles_per_push"]
    assert len(query["samples"]) == manifest["queries_per_case"]
    result = {
        "engine": engine, "profiles": profiles, "repetition": repetition,
        "recovered_profiles_including_warmup": retained,
        "native_ack_profiles_per_second": profiles * 1e9 / ingest["native"]["wall_ns"],
        "through_marker_profiles_per_second": profiles * 1e9 / ingest["through_marker"]["wall_ns"],
        "restart_through_verification_ms": restart["start_through_verification_ns"] / 1e6,
        "idle_rss_bytes": ingest["idle"]["before"]["rss_bytes"],
        **{f"ack_{key}": value for key, value in latencies(ingest["ack_ns"]).items()},
    }
    for name, phase in (("native", ingest["native"]), ("marker", ingest["through_marker"]), ("query", query["phase"])):
        result.update({f"{name}_{key}": value for key, value in phase_stats(phase).items()})
    for kind in manifest["profile_types"]:
        samples = [sample for sample in query["samples"] if sample["type"] == kind]
        prefix = "query_" + kind.split(":")[0]
        result.update({f"{prefix}_{key}": value for key, value in latencies([row["latency_ns"] for row in samples]).items()})
        result[f"{prefix}_response_bytes_mean"] = statistics.mean(row["bytes"] for row in samples)
    for name, storage in (("after_ack", ingest["storage_after_ack"]), ("marker", ingest["storage_at_marker"]),
                          ("after_recovery", recovery["storage"])):
        for field in ("logical_file_bytes", "allocated_file_bytes"):
            result[f"{name}_{field}_per_retained_profile"] = storage[field] / retained
    if engine == "pyroscope":
        marker = ingest["marker"]
        assert marker["profiles"] == retained == sum(block["profiles"] for block in marker["blocks"])
        result["flush_rpc_ms"] = marker["flush_ns"] / 1e6
        result["published_blocks"] = len(marker["blocks"])
    else:
        assert ingest["marker"] is None
    schedule = [(row["first"], row["type"], row["sha256"]) for row in query["samples"]]
    identity = (ingest["wire_sha256"], recovery["verification_sha256"], schedule,
                ingest["raw_pprof_bytes"], ingest["wire_bytes"])
    return result, identity


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("result", type=Path)
    root = parser.parse_args().result
    check_source(root)
    manifest = load(root / "manifest.json")
    environment = load(root / "environment.json")
    runs, summaries = [], []
    for size in manifest["profile_counts"]:
        identities = []
        for engine in ("artemis", "pyroscope"):
            cases = []
            for repetition in range(manifest["repetitions"]):
                case, identity = read_case(root, manifest, environment, size, repetition, engine)
                cases.append(case)
                identities.append(identity)
            runs.extend(cases)
            summaries.append({
                "engine": engine, "profiles": size, "runs": len(cases),
                **{key: distribution([case[key] for case in cases]) for key in cases[0]
                   if key not in {"engine", "profiles", "repetition"}},
            })
        assert all(identity == identities[0] for identity in identities), size
    print(json.dumps({
        "cases": len(runs),
        "recovered_profile_observations_including_warmup": sum(run["recovered_profiles_including_warmup"] for run in runs),
        "summaries": summaries, "per_case": runs,
        "percentiles": "Nearest rank within case, then min, median and max across repetitions",
    }, indent=2))


if __name__ == "__main__":
    main()
