#!/usr/bin/env python3
"""Read-only comparison of the hub's PromQL corpus: VictoriaMetrics (vmselect)
against artemis-metrics, through kubectl port-forwards.

Only GET queries are sent. Each range query is capped at --window-min, and
queries whose own lookback reaches past Artemis' data are reported apart
(--since, the time Artemis began receiving), so a young store is not graded
on history it never saw.
"""
import argparse
import json
import os
import re
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import metrics_compare as mc  # noqa: E402
from live_compare import forward  # noqa: E402

GOOD = ("match", "close", "empty_both")
UNITS = {"s": 1, "m": 60, "h": 3600, "d": 86400, "w": 604800}


def lookback_s(query):
    """The longest range selector or offset in a query, in seconds."""
    longest = 0
    for match in re.finditer(r"\[(\d+)([smhdw])|offset\s+(\d+)([smhdw])", query):
        number = match.group(1) or match.group(3)
        unit = match.group(2) or match.group(4)
        longest = max(longest, int(number) * UNITS[unit])
    return longest


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--window-min", type=int, default=30)
    ap.add_argument("--lag-min", type=int, default=2)
    ap.add_argument("--since", type=int, required=True, help="unix time Artemis began receiving")
    ap.add_argument("--out", default=os.path.join(HERE, "results"))
    ap.add_argument("--ref", choices=["vmselect", "artemis"], default="vmselect",
                    help="reference: VictoriaMetrics, or the single-pod artemis-metrics")
    ap.add_argument("--end", type=int, help="unix end of the window (default: now - lag)")
    ap.add_argument("--candidate", default="svc/artemis-metrics",
                    help="artemis service compared, e.g. svc/artemis-metrics-querier")
    args = ap.parse_args()
    art_headers = {"Authorization": "Bearer " + os.environ["ARTEMIS_READ_TOKEN"]}
    with open(os.path.join(HERE, "..", "hub-corpus", "promql.json")) as f:
        corpus = json.load(f)
    procs = []
    try:
        if args.ref == "vmselect":
            p, vm = forward("artemis-hub", "svc/artemis-vmselect", 8481)
            vm += "/select/0/prometheus"
            ref_headers = {}
        else:
            p, vm = forward("artemis", "svc/artemis-metrics", 9009)
            ref_headers = art_headers
        procs.append(p)
        p, art = forward("artemis", args.candidate, 9009)
        procs.append(p)
        end_s = args.end or (int(time.time()) // 60 - args.lag_min) * 60
        window_s = args.window_min * 60
        results = []
        for entry in corpus:
            rng = min(max(entry.get("range_seconds") or [3600]), window_s) if entry.get("kind") == "range" else 0
            young = end_s - rng - lookback_s(entry["query"]) < args.since
            t0 = time.time()
            rs, rd = mc.evaluate(vm, ref_headers, entry, end_s, window_s)
            t1 = time.time()
            as_, ad = mc.evaluate(art, art_headers, entry, end_s, window_s)
            t2 = time.time()
            if rs != 200 or rd.get("status") != "success":
                verdict = "ref_error"
            elif as_ != 200 or ad.get("status") != "success":
                verdict = "artemis_error"
            else:
                verdict = mc.compare(mc.canonical(rd), mc.canonical(ad))
            results.append({"query": entry["query"], "served": entry.get("served", 0), "verdict": verdict,
                            "young": young, "ref_s": round(t1 - t0, 3), "artemis_s": round(t2 - t1, 3),
                            "artemis_error": None if verdict != "artemis_error" else str(ad)[:300]})
    finally:
        for p in procs:
            p.kill()

    def grade(rows):
        verdicts = {}
        for r in rows:
            verdicts[r["verdict"]] = verdicts.get(r["verdict"], 0) + 1
        answered = [r for r in rows if r["verdict"] not in ("ref_error", "empty_both")]
        good = [r for r in answered if r["verdict"] in GOOD]
        return {"verdicts": verdicts, "good_of_answered": f"{len(good)}/{len(answered)}"}

    summary = {"at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), "end": end_s,
               "all": grade(results), "within_history": grade([r for r in results if not r["young"]]),
               "results": results}
    os.makedirs(args.out, exist_ok=True)
    path = os.path.join(args.out, f"live-metrics-{args.ref}-{time.strftime('%Y%m%dT%H%M', time.gmtime())}.json")
    with open(path, "w") as f:
        json.dump(summary, f, indent=1)
    print("all", summary["all"])
    print("within_history", summary["within_history"])
    print(path)


if __name__ == "__main__":
    main()
