#!/usr/bin/env python3
"""Validate the five Kind load cases and summarize their measured bounds."""

import argparse
from collections import Counter
import json
from pathlib import Path
import statistics


def load(path):
    return json.loads(path.read_text())


def runtime_stats(path):
    return {
        row["attributes"]["metadata"]["name"]: (
            row["attributes"]["id"],
            int(row["cpu"]["usageCoreNanoSeconds"]["value"]),
            int(row["memory"]["workingSetBytes"]["value"]),
        )
        for row in load(path)["stats"]
        if row["attributes"]["labels"].get("io.kubernetes.pod.namespace") == "artemis"
        and row["attributes"]["metadata"]["name"] != "probe"
    }


def distribution(values):
    return {"min": min(values), "median": statistics.median(values), "max": max(values)}


def summarize(root):
    total_records = Counter()
    attempts = Counter()
    cases = []
    for index in range(1, 6):
        run = load(root / f"{index}-load.json")
        assert run["workers"] == 24 and run["writes"] == len(run["attempts"]) == 512
        assert run["verified"] == {"metrics_points": 1280, "traces": 64, "logs": 64, "profiles": 64}
        assert run["throttled_attempts"] > 0
        statuses = Counter()
        for entry in run["attempts"]:
            expected = 204 if entry["kind"] == "metrics" else 200
            responses = [attempt["status"] for attempt in entry["attempts"]]
            assert responses[-1] == expected and all(value == 429 for value in responses[:-1])
            statuses.update(responses)
        assert statuses[429] == run["throttled_attempts"]
        total_records.update(run["verified"])
        attempts.update(statuses)
        before = runtime_stats(root / f"{index}-runtime-before.json")
        after = runtime_stats(root / f"{index}-runtime-after.json")
        assert before.keys() == after.keys() == {"agent", "gateway", "metrics", "traces", "logs", "profiles"}
        resources = {}
        for name, (identity, cpu, memory) in before.items():
            after_id, after_cpu, after_memory = after[name]
            assert identity == after_id and cpu <= after_cpu
            resources[name] = {"cpu_delta_ms": (after_cpu - cpu) / 1e6,
                               "working_set_before_bytes": memory, "working_set_after_bytes": after_memory}
        cases.append({"case": index, "writes": run["writes"], "throttled_attempts": statuses[429],
                      "write_seconds": run["write_window_ns"] / 1e9,
                      "verification_seconds": run["verification_window_ns"] / 1e9,
                      "ack_p95_ms": {kind: row["ack_ms"]["p95"] for kind, row in run["summary"].items()},
                      "resource_snapshots": resources})
    return {
        "cases": cases, "workers": 24, "total_writes": sum(case["writes"] for case in cases),
        "verified_records": total_records, "status_counts": attempts,
        "write_seconds": distribution([case["write_seconds"] for case in cases]),
        "ack_p95_ms": {kind: distribution([case["ack_p95_ms"][kind] for case in cases])
                       for kind in ("metrics", "traces", "logs", "profiles")},
        "resource_observation": "CRI snapshots bracket workload and verification, plus controller overhead",
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    print(json.dumps(summarize(parser.parse_args().directory), indent=2))
