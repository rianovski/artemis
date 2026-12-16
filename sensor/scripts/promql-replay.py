# Replays recorded Prometheus API calls at one fixed time against Prometheus and
# a candidate PromQL store, and reports where answers differ.
# usage: replay.py queries.jsonl T(unix) since(unix, first data in candidate) out.json
import re, json, sys, urllib.parse, urllib.request, math, collections, time
PROM = "http://127.0.0.1:19190"
log, T, SINCE, OUT, CAND = sys.argv[1], float(sys.argv[2]), float(sys.argv[3]), sys.argv[4], sys.argv[5]
# Prometheus adds its external label to remote_write; agents writing directly would not.
MIRROR_LABEL = "artemis_hub"

def call(base, path, form):
    data = urllib.parse.urlencode(form)
    # /api/v1/label/<name>/values answers GET only.
    req = urllib.request.Request(base + path + "?" + data) if "/label/" in path else urllib.request.Request(base + path, data=data.encode())
    t0 = time.time()
    try:
        r = urllib.request.urlopen(req, timeout=120)
        body = json.loads(r.read()); code = r.status
    except urllib.error.HTTPError as e:
        code = e.code
        try: body = json.loads(e.read())
        except Exception: body = {}
    except Exception as e:
        code, body = 0, {"error": str(e)}
    return code, body, time.time() - t0

def key(m, drop_name):
    return tuple(sorted((k, v) for k, v in m.items() if k != MIRROR_LABEL and not (drop_name and k == "__name__")))

def close(a, b):
    a, b = float(a), float(b)
    if math.isnan(a) and math.isnan(b): return True
    if a == b: return True
    return abs(a - b) <= 0.02 * max(abs(a), abs(b)) + 1e-9

def compare(path, p, c):
    """Returns a list of difference tags (empty = same)."""
    if p[0] != c[0] or p[1].get("status") != c[1].get("status"):
        return [f"status prom={p[0]}/{p[1].get('status')} cand={c[0]}/{c[1].get('status')} err={str(c[1].get('error'))[:160]}"]
    pd, cd = p[1].get("data"), c[1].get("data")
    if pd is None or cd is None: return [f"no data prom={pd is None} cand={cd is None}"]
    if "/label" in path or path.endswith("/labels"):
        ps, cs = set(pd or []), set(cd or []) - {MIRROR_LABEL}
        out = []
        if ps - cs: out.append(f"labels missing {sorted(ps - cs)[:8]} ({len(ps - cs)})")
        if cs - ps: out.append(f"labels extra {sorted(cs - ps)[:8]} ({len(cs - ps)})")
        return out
    if pd["resultType"] != cd["resultType"]:
        return [f"resultType {pd['resultType']} vs {cd['resultType']}"]
    if pd["resultType"] == "scalar":
        return [] if close(pd["result"][1], cd["result"][1]) else [f"scalar {pd['result'][1]} vs {cd['result'][1]}"]
    out = []
    names_p = any("__name__" in s["metric"] for s in pd["result"])
    names_c = any("__name__" in s["metric"] for s in cd["result"])
    if names_c and not names_p: out.append("extra __name__")
    pm = {key(s["metric"], True): s for s in pd["result"]}
    cm = {key(s["metric"], True): s for s in cd["result"]}
    if len(pm) != len(pd["result"]) or len(cm) != len(cd["result"]): out.append("dup series after dropping __name__")
    miss, extra = set(pm) - set(cm), set(cm) - set(pm)
    if miss: out.append(f"series missing {len(miss)}/{len(pm)} e.g. {dict(next(iter(miss)))}")
    if extra: out.append(f"series extra {len(extra)}/{len(cm)} e.g. {dict(next(iter(extra)))}")
    bad = 0; ex = None
    for k in set(pm) & set(cm):
        if pd["resultType"] == "vector":
            if not close(pm[k]["value"][1], cm[k]["value"][1]):
                bad += 1; ex = ex or (dict(k), pm[k]["value"][1], cm[k]["value"][1])
        else:
            pv = {round(float(t)): v for t, v in pm[k]["values"]}
            cv = {round(float(t)): v for t, v in cm[k]["values"]}
            diff = [t for t in set(pv) | set(cv) if t not in pv or t not in cv or not close(pv[t], cv[t])]
            if diff:
                bad += 1; t = sorted(diff)[0]; ex = ex or (dict(k), t, pv.get(t), cv.get(t), f"{len(diff)}/{len(set(pv)|set(cv))} points")
    if bad: out.append(f"values differ {bad}/{len(set(pm)&set(cm))} e.g. {ex}")
    return out

UNIT = {"s": 1, "m": 60, "h": 3600, "d": 86400}
def lookback(q):
    """Longest range selector or offset in a query, in seconds."""
    return max([int(n) * UNIT[u] for n, u in re.findall(r"\[(\d+)([smhd])", q or "")] + [0])

results, seen = [], set()
for line in open(log):
    rec = json.loads(line)
    path = rec["path"].split("?")[0]
    form = dict(urllib.parse.parse_qsl(rec["body"])) or dict(urllib.parse.parse_qsl(urllib.parse.urlparse(rec["path"]).query))
    if "query_range" in path:
        dur = float(form["end"]) - float(form["start"])
        form["end"] = str(T); form["start"] = str(max(T - dur, SINCE))
    elif path.endswith("/query"):
        form["time"] = str(T)
    else:
        if "start" in form: form["start"] = str(max(float(form["start"]) - float(form.get("end", T)) + T, SINCE))
        if "end" in form: form["end"] = str(T)
    ident = (path, tuple(sorted((k, v) for k, v in form.items())))
    if ident in seen: continue
    seen.add(ident)
    p = call(PROM, path, form); c = call(CAND, path, form)
    first = float(form.get("start", form.get("time", T))) - lookback(form.get("query"))
    results.append({"path": path, "form": form, "diff": compare(path, p, c), "history": first < SINCE, "prom_s": round(p[2], 3), "cand_s": round(c[2], 3),
                    "prom_n": len((p[1].get("data") or {}).get("result", []) if isinstance(p[1].get("data"), dict) else p[1].get("data") or [])})
json.dump(results, open(OUT, "w"), indent=1)
tags = collections.Counter(d.split(" ")[0] + " " + d.split(" ")[1] if " " in d else d for r in results for d in r["diff"])
for h in (False, True):
    sub = [r for r in results if r["history"] == h]
    print(("needs history before mirror" if h else "fully covered") + f": {len(sub)} calls, identical {sum(1 for r in sub if not r['diff'])}",
          dict(collections.Counter(d.split(" ")[0] + " " + d.split(" ")[1] if " " in d else d for r in sub for d in r["diff"])))
same = sum(1 for r in results if not r["diff"]); only_name = sum(1 for r in results if r["diff"] == ["extra __name__"])
print(f"calls {len(results)}: identical {same}, only extra __name__ {only_name}, other {len(results)-same-only_name}")
print(dict(tags))
print("latency sum prom %.1fs cand %.1fs" % (sum(r["prom_s"] for r in results), sum(r["cand_s"] for r in results)))
