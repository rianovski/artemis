#!/usr/bin/env python3
"""Summarize every completed repetition; keep normal and instrumented runs separate."""
import argparse
import json
import math
from pathlib import Path
import statistics


def distribution(values):
    values = sorted(values)
    assert values
    return {"n": len(values), "min": values[0], "median": statistics.median(values), "max": values[-1]}


def percentile(values, fraction):
    values = sorted(values)
    return values[max(0, math.ceil(fraction * len(values)) - 1)]


def summarize(root):
    manifest = json.loads((root / "manifest.json").read_text())
    groups = []
    for series in map(int, manifest["series"].split(",")):
        dataset = set()
        for engine in manifest["engines"].split(","):
            runs = []
            for repetition in range(manifest["runs"]):
                case = root / f"{engine}-{series}-{repetition}"
                assert not (case / "failure.log").exists(), case
                read = lambda name: json.loads((case / f"{name}.json").read_text())
                ingest, query, recovery = read("ingest"), read("query"), read("recovery")
                points = series * (manifest["epochs"] + manifest["warmup"]) * 4
                assert ingest["verified_points"] == recovery["verification"]["verified_points"] == read("verify")["verified_points"] == points
                assert len(query["queries"]) == manifest["queries"]
                assert len(ingest["epochs"]) == manifest["epochs"]
                dataset.add(ingest["measured_snappy_sha256"])
                measured = ingest["measured"]
                plain_bytes = ingest["measured_plain_protobuf_bytes"]
                epochs = [row["durable_epoch_ns"] / 1e6 for row in ingest["epochs"]]
                http = [value / 1e6 for row in ingest["epochs"] for value in row["write_http_ns"]]
                queries = [row["latency_ns"] / 1e6 for row in query["queries"]]
                run = {
                    "repetition": repetition, "verified_points": points,
                    "ingest_phase_samples_per_second": ingest["measured_samples"] / (measured["wall_ns"] / 1e9),
                    "ingest_cpu_seconds_per_million_measured_samples": measured["process_cpu_seconds"] * 1e6 / ingest["measured_samples"],
                    "ingest_settling_cpu_seconds": ingest["settling"]["process_cpu_seconds"],
                    "ingest_peak_sampled_rss_bytes": measured["peak_sampled_rss_bytes"],
                    "ingest_process_write_bytes_per_plain_protobuf_byte": measured["process_io_delta"]["write_bytes"] / plain_bytes,
                    "ingest_process_wchar_per_plain_protobuf_byte": measured["process_io_delta"]["wchar"] / plain_bytes,
                    "durable_epoch_p50_ms": percentile(epochs, 0.5),
                    "durable_epoch_p95_ms": percentile(epochs, 0.95),
                    "native_http_ack_p50_ms": percentile(http, 0.5),
                    "native_http_ack_p95_ms": percentile(http, 0.95),
                    "query_mix_p50_ms": percentile(queries, 0.5),
                    "query_mix_p95_ms": percentile(queries, 0.95),
                    "query_mix_p99_ms": percentile(queries, 0.99),
                    "query_cpu_seconds": query["measured"]["process_cpu_seconds"],
                    "query_peak_sampled_rss_bytes": query["measured"]["peak_sampled_rss_bytes"],
                    "recovery_controller_seconds": recovery["controller_kill_start_ready_ns"] / 1e9,
                    "recovery_process_start_to_ready_observed_seconds": recovery["ready"]["process_start_to_ready_observed_seconds"],
                    "pre_maintenance_logical_bytes_per_stored_point": ingest["storage"]["logical_file_bytes"] / points,
                    "idle_cpu_seconds": read("idle")["process_cpu_seconds"],
                }
                if engine == "artemis":
                    compact = read("compact")
                    assert compact["cli"]["points"] == points
                    run.update({
                        "offline_replay_seconds": compact["cli"]["replay_wall_ns"] / 1e9,
                        "offline_checkpoint_seconds": compact["cli"]["checkpoint_wall_ns"] / 1e9,
                        "offline_compact_child_cpu_seconds": compact["child_user_seconds"] + compact["child_system_seconds"],
                        "offline_compact_process_peak_rss_bytes": compact["cli"]["process_peak_rss_bytes"],
                        "post_maintenance_logical_bytes_per_stored_point": compact["storage"]["logical_file_bytes"] / points,
                    })
                else:
                    merge = read("merge")
                    run.update({
                        "online_forced_merge_logged_seconds": merge["logged_merge_seconds"],
                        "online_forced_merge_observation_cpu_seconds": merge["observed_window"]["process_cpu_seconds"],
                        "post_maintenance_logical_bytes_per_stored_point": merge["storage"]["logical_file_bytes"] / points,
                    })
                for phase_name, phase in [("ingest", ingest), ("query", query)]:
                    delta = phase.get("allocation_delta_includes_warmup", phase.get("allocation_delta"))
                    if delta is not None:
                        interval = (phase["allocation_after"]["observed_ns"] - phase["allocation_before"]["observed_ns"]) / 1e9
                        assert interval > 0
                        for key, value in delta.items():
                            run[f"{phase_name}_{key}_per_observed_second"] = value / interval
                runs.append(run)
            keys = set(runs[0]) - {"repetition"}
            assert all(set(run) - {"repetition"} == keys for run in runs)
            groups.append({"engine": engine, "series": series, "runs": runs,
                           "across_repetitions": {key: distribution([run[key] for run in runs]) for key in sorted(keys)}})
        assert len(dataset) == 1, "receivers did not get byte-identical measured datasets"
    return {"schema_version": 1, "allocation_profile": manifest["allocation_profile"],
            "quantiles": "nearest-rank within each repetition; then min/median/max across all repetitions; no pooling",
            "durability": manifest["durable_completion"], "groups": groups}


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    print(json.dumps(summarize(args.directory), indent=2))
