#!/usr/bin/env python3
"""Turn raw hub query logs into the checked-in hub query corpus.

Input is the directory written by scripts/collect-hub-corpus.sh. Output is one
JSON file per signal under the target directory. Each entry keeps the query
text, how often the hub served it in the collection window, and its kind.

Identifiers that could point at a person or a single request are replaced
before anything is written: e-mail addresses, UUIDs, long hex IDs and the
values compared with session/user labels. Cluster, project, service and
metric names stay, because the load generator reproduces them.
"""
import collections
import glob
import json
import os
import re
import sys
import urllib.parse

EMAIL = re.compile(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}")
UUID = re.compile(r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b")
HEXID = re.compile(r"\b[0-9a-fA-F]{16,64}\b")
PERSONAL = re.compile(
    r'\b(session_id|user_id|user_email|user_name|trace_id|traceid|span_id|queryid|digest)'
    r'(\s*(?:=~|!~|!=|=)\s*)"((?:[^"\\]|\\.)*)"'
)


def scrub(q: str) -> str:
    def personal(m):
        value = m.group(3)
        if value in ("", ".+", ".*"):
            return m.group(0)
        return f'{m.group(1)}{m.group(2)}"<{m.group(1)}>"'

    q = PERSONAL.sub(personal, q)
    q = EMAIL.sub("<email>", q)
    q = UUID.sub("<uuid>", q)
    q = HEXID.sub("<hexid>", q)
    return q


def promql(raw):
    seen = {}
    for path in sorted(glob.glob(os.path.join(raw, "vm-top-*.json"))):
        with open(path) as f:
            data = json.load(f)
        for key in ("topByCount", "topByAvgDuration", "topBySumDuration"):
            for e in data.get(key, []):
                q = scrub(e["query"])
                item = seen.setdefault(q, {"query": q, "served": 0, "range_seconds": set(),
                                           "avg_duration_seconds": 0.0})
                if key == "topByCount":
                    item["served"] += int(e.get("count", 0))
                if e.get("timeRangeSeconds") is not None:
                    item["range_seconds"].add(int(e["timeRangeSeconds"]))
                if key == "topByAvgDuration":
                    item["avg_duration_seconds"] = max(item["avg_duration_seconds"],
                                                       float(e.get("avgDurationSeconds", 0)))
    out = []
    for item in seen.values():
        item["range_seconds"] = sorted(item["range_seconds"])
        item["kind"] = "range" if any(r > 0 for r in item["range_seconds"]) else "instant"
        out.append(item)
    return sorted(out, key=lambda i: (-i["served"], i["query"]))


LOKI_FIELD = re.compile(r'(\w+)=("(?:[^"\\]|\\.)*"|\S+)')


def logql(raw):
    seen = {}
    path = os.path.join(raw, "loki.log")
    if not os.path.exists(path):
        return []
    for line in open(path, errors="replace"):
        fields = {k: v for k, v in LOKI_FIELD.findall(line)}
        q = fields.get("query")
        if not q:
            continue
        # Loki's frontend splits metric queries by time and the queriers log
        # each piece with an offset the caller never sent; index stats come
        # from the same splitting. Log (non-metric) queries are only logged by
        # the queriers, with the caller's text unchanged, so those stay.
        if fields.get("query_type") == "stats":
            continue
        if fields.get("component") == "querier" and re.search(r"\boffset\s+\d", q):
            continue
        q = json.loads(q) if q.startswith('"') else q
        q = scrub(q)
        kind = fields.get("query_type", "?")
        item = seen.setdefault(q, {"query": q, "served": 0, "kind": kind, "range_types": set(),
                                   "max_length": ""})
        item["served"] += 1
        rt = fields.get("range_type")
        if rt:
            item["range_types"].add(rt)
        length = fields.get("length", "")
        if len(length) > len(item["max_length"]):
            item["max_length"] = length
    out = []
    for item in seen.values():
        item["range_types"] = sorted(item["range_types"])
        out.append(item)
    return sorted(out, key=lambda i: (-i["served"], i["query"]))


def traceql(raw):
    """Every request the Tempo query-frontend answered.

    The frontend logs each caller request once as msg="query stats" with its
    url. The queriers' own GET lines are the frontend's sharded jobs
    (blockID, pagesToSearch, ...) and are left out, as are Loki's split jobs.
    """
    seen = {}
    path = os.path.join(raw, "tempo.log")
    if not os.path.exists(path):
        return []
    for line in open(path, errors="replace"):
        if 'msg="query stats"' not in line:
            continue
        m = re.search(r'\burl="((?:[^"\\]|\\.)*)"', line) or re.search(r"\burl=(\S+)", line)
        if not m:
            continue
        url = urllib.parse.urlsplit(m.group(1).replace('\\"', '"'))
        if url.path.startswith("/querier"):
            continue
        endpoint = HEXID.sub("<traceid>", url.path)
        params = urllib.parse.parse_qs(url.query)
        q = (params.get("q") or params.get("query") or [""])[0]
        q = scrub(q)
        key = (endpoint, q)
        item = seen.setdefault(key, {"endpoint": endpoint, "query": q, "served": 0,
                                     "params": sorted(k for k in params if k not in ("q", "query", "start", "end"))})
        item["served"] += 1
    return sorted(seen.values(), key=lambda i: (-i["served"], i["endpoint"], i["query"]))


CODE_KINDS = {
    "promql_instant": ("promql", lambda q: {"kind": "instant", "range_seconds": []}),
    "promql_range": ("promql", lambda q: {"kind": "range", "range_seconds": [3600]}),
    "logql_matrix": ("logql", lambda q: {"kind": "metric"}),
    "logql_vector": ("logql", lambda q: {"kind": "metric", "instant": True}),
    "logql_streams": ("logql", lambda q: {"kind": "limited"}),
    "traceql_metrics": ("traceql", lambda q: {"endpoint": "/api/metrics/query_range", "params": ["step", "exemplars"]}),
    "traceql_search": ("traceql", lambda q: {"endpoint": "/api/search", "params": ["limit", "spss"]}),
    "traceql_spans": ("traceql", lambda q: {"endpoint": "/api/search", "params": ["limit", "spss"]}),
}


def code_queries(paths):
    """Queries recorded from the Artemis Insight package (collect-console-corpus.sh).

    They are what the code *can* send, not what the hub saw, so they carry
    served = 0 and source = "console-code"; the hub-weighted percentage is
    unchanged by them.
    """
    out = collections.defaultdict(dict)
    for path in paths:
        with open(path) as f:
            for e in json.load(f)["queries"]:
                if e["kind"] not in CODE_KINDS:
                    continue
                signal, extra = CODE_KINDS[e["kind"]]
                q = scrub(e["query"])
                out[signal].setdefault((q, e["kind"]), {"query": q, "served": 0, "source": "console-code",
                                                        **extra(q)})
    return {k: sorted(v.values(), key=lambda i: i["query"]) for k, v in out.items()}


def main():
    args = sys.argv[1:]
    code = []
    if "--code" in args:
        i = args.index("--code")
        code, args = args[i + 1:], args[:i]
    raw, target = args[0], args[1]
    os.makedirs(target, exist_ok=True)
    extra = code_queries(code)
    counts = {}
    for name, fn in (("promql", promql), ("logql", logql), ("traceql", traceql)):
        entries = fn(raw)
        for e in entries:
            e.setdefault("source", "hub")
        seen = {e["query"] for e in entries}
        entries += [e for e in extra.get(name, []) if e["query"] not in seen]
        counts[name] = len(entries)
        with open(os.path.join(target, f"{name}.json"), "w") as f:
            json.dump(entries, f, indent=1, ensure_ascii=False)
            f.write("\n")
    print(json.dumps(counts))


if __name__ == "__main__":
    main()
