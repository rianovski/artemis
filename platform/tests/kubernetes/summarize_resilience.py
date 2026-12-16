#!/usr/bin/env python3
"""Check the outage evidence and summarize recovery and healthy writes."""

import argparse
from collections import Counter
import json
import math
from pathlib import Path

WRITES = {"metrics": 320, "traces": 64, "logs": 64, "profiles": 64}


def ack_p95(attempts, kinds):
    by_kind = {kind: [] for kind in kinds}
    for job in attempts:
        if job["kind"] in by_kind:
            by_kind[job["kind"]].append(job["attempts"][-1]["elapsed_ns"])
    return {kind: round(sorted(values)[math.ceil(0.95 * len(values)) - 1] / 1e6, 3)
            for kind, values in by_kind.items()}


def summarize(root):
    def read(name):
        return json.loads((root / f"{name}.json").read_text())

    initial_volumes = read("volumes-before")
    recovery = dict(line.split() for line in (root / "recovery-ns.tsv").read_text().splitlines())
    replacements = {kind: (before, after) for kind, before, after in
                    map(str.split, (root / "pod-replacements.tsv").read_text().splitlines())}
    assert set(recovery) == set(replacements) == set(WRITES)
    cases = {}
    for backend in WRITES:
        healthy = {kind: count for kind, count in WRITES.items() if kind != backend}
        assert replacements[backend][0] != replacements[backend][1]
        assert read(f"{backend}-volumes-after") == initial_volumes
        assert read(f"{backend}-verify")["before_outage_records_verified"]
        phases = {phase: read(f"{backend}-{phase}") for phase in ("before", "during", "after")}
        assert phases["during"]["base_ns"] == phases["after"]["base_ns"]
        for phase, writes in (("before", WRITES), ("during", healthy), ("after", {backend: WRITES[backend]})):
            row = phases[phase]
            assert row["phase"] == phase and row["backend"] == backend
            assert row["writes"] == dict(Counter(job["kind"] for job in row["attempts"])) == writes
            assert Counter((job["kind"], job["tenant"]) for job in row["attempts"]) == {
                (kind, tenant): count // 2 for kind, count in writes.items() for tenant in ("alpha", "beta")
            }
            assert set(row["verified"]) == (set(healthy) if phase == "during" else set(WRITES))
            for job in row["attempts"]:
                statuses = [entry["status"] for entry in job["attempts"]]
                assert statuses[-1] == (204 if job["kind"] == "metrics" else 200)
                assert all(status in (429, 503) for status in statuses[:-1])
        during = phases["during"]
        unavailable = during["unavailable_attempts"]
        assert len(unavailable) == 2 and {row["tenant"] for row in unavailable} == {"alpha", "beta"}
        expected = {"gaierror", "ConnectionRefusedError"} if backend == "profiles" else {502}
        assert all(row["failure"] in expected for row in unavailable)
        cases[backend] = {
            "healthy_writes_during_outage": sum(healthy.values()),
            "recovered_backend_writes": WRITES[backend],
            "admission_retries_during_outage": dict(Counter(
                attempt["status"] for job in during["attempts"] for attempt in job["attempts"][:-1]
            )),
            "successful_ack_p95_ms_before_outage": ack_p95(phases["before"]["attempts"], healthy),
            "successful_ack_p95_ms_during_outage": ack_p95(during["attempts"], healthy),
            "service_recovery_ms": round(int(recovery[backend]) / 1e6, 3),
        }
    return {"cases": cases, "verified_writes": 2 * len(WRITES) * sum(WRITES.values())}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    print(json.dumps(summarize(parser.parse_args().directory), indent=2))
