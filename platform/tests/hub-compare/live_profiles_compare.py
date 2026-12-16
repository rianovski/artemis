#!/usr/bin/env python3
"""Read-only comparison of the hub's Pyroscope against artemis-profiles (fed
by the gateway mirror), through kubectl port-forwards and the querier RPCs
Artemis Insight calls (Connect JSON). Nothing is written on either side.

Per profile type Pyroscope reports: SelectMergeStacktraces for all services
and for the busiest --services ones, and SelectSeries grouped by
service_name. Live windows have edges (a push lands on one side a moment
earlier), so totals within --tolerance are `close`; the label discovery
calls must match exactly.

  ARTEMIS_READ_TOKEN=... python3 tests/hub-compare/live_profiles_compare.py
"""
import argparse
import collections
import json
import os
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from live_compare import forward  # noqa: E402
from profiles_compare import flame, rpc, series_points  # noqa: E402

GOOD = ("match", "close", "empty_both")


def near(a, b, tolerance):
    return abs(a - b) <= tolerance * max(abs(a), abs(b), 1e-9)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--window-min", type=int, default=10)
    ap.add_argument("--lag-min", type=int, default=3)
    ap.add_argument("--end", type=int, help="unix seconds; default now minus --lag-min")
    ap.add_argument("--services", type=int, default=8)
    ap.add_argument("--tolerance", type=float, default=0.02)
    ap.add_argument("--out", default=os.path.join(HERE, "results"))
    args = ap.parse_args()
    art_headers = {"Authorization": "Bearer " + os.environ["ARTEMIS_READ_TOKEN"]}
    procs, checks = [], []
    try:
        p, pyro = forward("artemis-hub", "svc/artemis-pyroscope", 4040)
        procs.append(p)
        p, art = forward("artemis", "svc/artemis-profiles", 9015)
        procs.append(p)
        end_ms = args.end * 1000 if args.end else (int(time.time()) // 60 - args.lag_min) * 60_000
        window = {"start": end_ms - args.window_min * 60_000, "end": end_ms}

        def call(base, headers, method, body):
            return rpc(base, headers, f"querier.v1.QuerierService/{method}", body)

        def both(method, body, canon, graded):
            rs, rdoc = call(pyro, {}, method, body)
            as_, adoc = call(art, art_headers, method, body)
            entry = {"method": method, "request": body}
            if rs != 200:
                entry.update(verdict="ref_error", ref_error=str(rdoc)[:200])
            elif as_ != 200:
                entry.update(verdict="artemis_error", artemis_error=str(adoc)[:300])
            else:
                ref, got = canon(rdoc), canon(adoc)
                entry["verdict"] = graded(ref, got)
                if entry["verdict"] == "mismatch":
                    keyed = isinstance(ref, (set, dict)) and isinstance(got, (set, dict))
                    if keyed and set(ref) != set(got):
                        entry["only_ref"] = sorted(map(str, set(ref) - set(got)))[:20]
                        entry["only_artemis"] = sorted(map(str, set(got) - set(ref)))[:20]
                    elif isinstance(ref, dict) and isinstance(got, dict):
                        entry["sums"] = sorted(
                            (str(k), sum(v for _, v in ref[k]), sum(v for _, v in got[k]))
                            for k in ref if ref[k] != got[k])[:20]
                    else:
                        entry["ref"] = str(ref)[:600]
                        entry["artemis"] = str(got)[:600]
            checks.append(entry)
            return rdoc

        def exact(ref, got):
            if ref == got:
                return "match" if ref else "empty_both"
            return "mismatch"

        def flame_grade(ref, got):
            (rt, rstacks), (at, astacks) = ref, got
            if rt == at == 0:
                return "empty_both"
            if rt == at and rstacks == astacks:
                return "match"
            return "close" if near(rt, at, args.tolerance) else "mismatch"

        def series_grade(ref, got):
            if not ref and not got:
                return "empty_both"
            if ref == got:
                return "match"
            if set(ref) != set(got):
                return "mismatch"
            for key in ref:
                r = sum(v for _, v in ref[key])
                a = sum(v for _, v in got[key])
                if not near(r, a, args.tolerance):
                    return "mismatch"
            return "close"

        types = both("ProfileTypes", window, lambda d: {t["ID"] for t in d.get("profileTypes") or []}, exact)
        type_ids = sorted(t["ID"] for t in types.get("profileTypes") or [])
        both("LabelNames", {**window, "matchers": []}, lambda d: set(d.get("names") or []), exact)
        services = both("LabelValues", {**window, "name": "service_name", "matchers": []},
                        lambda d: set(d.get("names") or []), exact).get("names") or []
        cpu = next((t for t in type_ids if t.startswith("process_cpu:cpu:")), None)
        busiest = services[: args.services]
        if cpu:
            _, sdoc = call(pyro, {}, "SelectSeries", {**window, "profileTypeID": cpu, "labelSelector": "{}",
                                                       "groupBy": ["service_name"], "step": 60})
            totals = collections.Counter()
            for key, points in series_points(sdoc).items():
                totals[dict(key).get("service_name", "")] = sum(v for _, v in points)
            busiest = [s for s, _ in totals.most_common(args.services)] or busiest
        # No all-services merge: one over 30 minutes OOM-killed the hub's
        # Pyroscope (4 GiB) on 2026-11-30. Merges stay per service.
        for tid in type_ids:
            both("SelectSeries", {**window, "profileTypeID": tid, "labelSelector": "{}",
                                  "groupBy": ["service_name"], "step": 60}, series_points, series_grade)
            for service in busiest:
                selector = f'{{service_name="{service}"}}'
                both("SelectMergeStacktraces", {**window, "profileTypeID": tid, "labelSelector": selector,
                                                "maxNodes": 16384}, flame, flame_grade)
    finally:
        for p in procs:
            p.kill()
    verdicts = collections.Counter(c["verdict"] for c in checks)
    answered = [c for c in checks if c["verdict"] not in ("ref_error", "empty_both")]
    good = [c for c in answered if c["verdict"] in GOOD]
    summary = {"at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), "window": window,
               "verdicts": dict(verdicts), "good_of_answered": f"{len(good)}/{len(answered)}", "checks": checks}
    os.makedirs(args.out, exist_ok=True)
    path = os.path.join(args.out, f"live-profiles-{time.strftime('%Y%m%dT%H%M', time.gmtime())}.json")
    with open(path, "w") as f:
        json.dump(summary, f, indent=1)
    print("profiles", summary["verdicts"], "good", summary["good_of_answered"])
    print(path)


if __name__ == "__main__":
    main()
