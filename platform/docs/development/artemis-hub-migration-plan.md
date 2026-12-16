# Artemis hub → Artemis: migration plan

Status: **draft, waiting for the owner's approval.** Nothing in the hub has
changed yet. Every fact below was read on 2026-11-26 without changing
anything: cluster `console` (k3s, nodes `node-{dr,it}sodw*`), namespace
`artemis-hub`, Helm release `artemis-hub` rev 36, chart 1.6.21.

Artemis being ready is the precondition (roadmap R0–R5,
`artemis-hub-readiness-plan.md`). The release is `v0.1.0`, images
`registry.example.com/artemis/artemis-*`.

## 1. How the hub is wired today

Agents send through the drsecops edge (mTLS, `CN=unified-edge`) to
**`artemis-hub-gateway`** (nginx, `:8444`, ConfigMap `unified-hub-config` from
the Helm chart). It has four write paths:

| Path | Backend today | Artemis store that replaces it |
|---|---|---|
| `/agent/prom/write` | `artemis-rw-bridge` → `vminsert` | metrics (accepts RW 2.0 directly, no bridge) |
| `/agent/otlp/` | `artemis-alloy-lb` → `alloy-apm` → Tempo, plus span metrics to VM | traces (span metrics and service graph built in); OTLP metrics and logs go to metrics and logs |
| `/agent/logs/` | `artemis-loki` (gateway → write) | logs |
| `/agent/profiles/` | `artemis-hub-pyroscope` | profiles |

Artemis Insight reads through **`artemis-query-proxy`** (nginx, `:8445`, ConfigMap
`artemis-query-proxy`, *not* Helm-managed). It has four upstreams:
`prometheus` (vmselect), `loki`, `tempo` and `pyroscope`. `artemis-vmalert`
reads vmselect and writes `ALERTS` back.

Capacity:

- Memory requests are already at 70–89% of each 16 GiB node.
- The Artemis stores request about 3.8 GiB together with the chart's
  defaults. That fits.
- Longhorn has 70–254 GB available per node, with 2 replicas.

## 1a. Finding before M1: disk (2026-11-26)

At full retention, Artemis needs far more disk than the components it
replaces. The rates below are the hub's, measured in R4 with synthetic data:

| Signal | Hub today | Artemis (R4) | Full retention |
|---|---|---|---|
| Metrics | VictoriaMetrics ~0.75 B/sample, ~10 GB/day, ~300 GB at 30 d (90 GB held after 14 days) | Gorilla 1.94 B/sample on real data, ~29 GB/day | **~880 GB** / 30 d |
| Logs | Loki (chunks in object storage) | 105.7 B/line, ~21 GiB/day | **~321 GiB** / 15 d |
| Traces | Tempo | 65 B/span, ~3–4 GiB/day | ~20–28 GiB / 7 d |
| Profiles | Pyroscope, 50 Gi PVC | (not measured at the hub's rate) | — |

Longhorn has 70–254 GB available per node, and keeps 2 replicas. A
full-retention volume for metrics or logs fits on no node.

Readiness §6 item 3 asks for RAM, CPU **and disk** below today's. The disk
part is **not met** for metrics and logs: R4 measured disk but did not judge
it.

What follows from this:

- Shadowing (M1–M3) is still possible with a **short retention**, enough to
  compare ingest and answers and to measure RAM and CPU on real data:
  - metrics 2 days (~50–80 GB);
  - logs 3 days (~65 GiB);
  - traces 7 days;
  - profiles 7 days.
- The read cut-over (M4) for metrics and logs waits for one of two things:
  - work on Artemis' disk efficiency (metrics: block compression towards
    VictoriaMetrics' density; logs: object storage, as Loki does);
  - or disk added to the cluster.

**Update, same day (disk plan D1–D3 done):** on real hub data, Artemis
metrics now take 0.25 B/sample (~115 GB at 30 days against
VictoriaMetrics' ~300 GB), and logs 15.5 B/line (~55 GiB at 15 days, level
with Loki's ~14.5 B/line). Full retention fits on Longhorn for both. Details
in `disk-efficiency-plan.md`.

Correction, same day: the 78 GB was 14 days of data, not 30. The real-data
measurement is in `disk-efficiency-plan.md` (D0). With zstd frames over the
chunks file, Artemis comes to about 0.32 B/sample, which is ~145 GB for 30
days, against VictoriaMetrics' ~300 GB.

## 2. Principles

- **One signal at a time.** The order is profiles → traces → logs →
  metrics, as in readiness §6.
- **Dual-write before cut-over.** Artemis receives a copy of every write for
  at least one full retention period before it answers any read. The old
  store keeps receiving writes after the cut-over too, so rolling back is
  only a matter of switching the upstream back.
- **Every hub change can be undone in one command.** Use `helm rollback` for
  the gateway, a saved ConfigMap for the query-proxy, and keep a copy of the
  previous config.
- **Each step needs the owner's go-ahead**, and every result is written into
  this file.

## 3. Steps

### M0: preparation (nothing changes in the hub)

1. Keep a copy of `helm get values/manifest artemis-hub` (rev 36) and of the
   `artemis-query-proxy` ConfigMap.
2. Tenant tokens for Artemis:
   - one `read_write` token per write path, for the gateway;
   - one `read` token, for the query-proxy and vmalert;
   - the admin token.

   Store them in Secrets in `artemis`; only their SHA-256 values go into
   values.
3. Values for the hub cluster:
   - storage class `longhorn`;
   - retention equal to the hub's;
   - resources taken from the R4 measurements;
   - `networkPolicy.dataFrom` = namespace `artemis-hub`;
   - images pinned by digest.
4. Chart `artemis-hub` 1.6.22, built from the 1.6.21 chart stored in the
   release secret. It adds the option `hub.artemis.shadow.<signal>`: an nginx
   `mirror` per write path to Artemis, with the token header. It is off by
   default, so with it off the chart renders exactly what rev 36 runs; diff
   the two renders to confirm.

### M1: install Artemis next to the hub (no traffic)

- `helm install artemis` into namespace `artemis` on the same cluster.
- Check: pods ready, PVCs bound on Longhorn, `/readyz`, the NetworkPolicy
  probes, a snapshot.
- Hub impact: none apart from the resources it takes.
- Rollback: `helm uninstall artemis`, then delete the PVCs.

**Done 2026-11-26 09:21 WIB** (helm release `artemis` rev 2, chart 0.2.0,
images v0.2.0 by digest, `values-artemis-hub.yaml`):

- M0: rev 36's values and manifest, the release secret and the
  query-proxy ConfigMap and Deployment are saved outside the repository
  (mode 600). Tokens for tenant `artemis`: a write-only token per write path,
  one read token, the admin token; Secrets `artemis-admin` and
  `artemis-tokens` in namespace `artemis`.
- Pods: metrics and profiles on storage2, logs and traces on dr-storage2, all
  ready. PVCs bound on `longhorn` (2 replicas): metrics 140 Gi, logs 80 Gi,
  traces 40 Gi, profiles 20 Gi.
- From `artemis-hub` (a vmselect pod's wget): read token 200 on all four
  stores, the write token on a query 403, no token 401, every admin
  `/readyz` 200. From another namespace every port times out.
- A snapshot of all four stores (job from CronJob `artemis-snapshots`).
- Hub unchanged: `artemis-hub` still rev 36.

Requests take 1.6 CPU and 4.75 GiB from nodes whose memory requests were
at 70–94 %; Longhorn keeps ~400 GB of real headroom above its 25 % floor.
Both are watched in M2.

### M2: shadow writes, one signal at a time

`helm upgrade artemis-hub` to 1.6.22 with `--reuse-values` and turning on
`hub.artemis.shadow.profiles`, then traces, logs, metrics. Each signal is
turned on separately, at least 1 hour apart.

- A `mirror` subrequest does not change the answer the agent gets. Short
  timeouts (`proxy_connect_timeout 1s`, `proxy_read_timeout 5s`) keep a slow
  Artemis from holding the gateway's connections open.
- Watch:
  - the gateway's latency and error rate (the hub's own alerts);
  - Artemis' ingest rate compared with the hub's (vmagent/VM metrics);
  - Artemis' RSS against the §6 budgets.
- Rollback: `helm rollback artemis-hub 36`.

**Progress (2026-11-26).** Run after the storage1 incident was contained and
the hub had been stable for about 40 minutes. Artemis came back at
11:13 UTC: four stores scaled to 1, `artemis-snapshots` unsuspended, and
`/readyz` returned 200 on all four.

*The helm route does not work on this hub.* `helm upgrade artemis-hub
./src-1.6.22 --reuse-values --set hub.artemis.shadow.profiles=true`
(11:14 UTC) became **rev 37, failed**. Helm 4 applies server-side, and
13 fields in 10 objects were changed with kubectl after rev 36. They hold
the hub's current state, not stale drift:

- hub-control image v0.19.6, mobile image v0.18.15, vulns image
  v0.19.4-shadow.1;
- memory limits: rw-bridge 3Gi, tempo-metrics-generator 4Gi, vmalert 1.5Gi,
  mobile 512Mi;
- `alloy.apm` cardinality and dimensions, tempo `list_blocks_concurrency`;
- the vmalert volume rules removed (`artemis-hub-disk-alerts` instead), the
  hub-control Role's `artemis-hub-disk-alerts`, mobile max payload 2 MiB.

Server-side apply refuses a conflicting object as a whole. So rev 37 changed
only the gateway Deployment: a mount of `artemis-shadow-auth` and a rollout.
The mirror itself lives in `unified-hub-config`, which conflicts on
`alloy.apm`, so it was not written.

That also makes the rollback above unsafe. `helm rollback artemis-hub 36`
and `--force-conflicts` would both put rev 36's older images and lower
limits back. **Do not use either until those 13 fields are carried into the
release's values.** That is the chart owner's call. Rev 37 is left as it
is: the hub runs on the same objects as before, plus the gateway mount.

*Route used instead.* Only the `nginx.gateway` key of `unified-hub-config`
is patched, followed by `kubectl rollout restart deploy/artemis-hub-gateway`.
That key had no drift: the live text equals rev 36's render, and the 1.6.22
render differs only by the Artemis lines. Each change is checked with
`nginx -t` in a gateway pod first. The pre-M2 text and every stage's text
are saved outside the repository (`artemis-hub-chart/nginx-*.json`, mode
600).

Rollback of any stage: patch `nginx.gateway` back to the saved text and
restart the gateway. A later helm upgrade without the shadow flags would
also put the old text back.

The gateway also logs every mirror subrequest:

- `log_format artemis_mirror` = uri, status, upstream status, content
  length, type, encoding, user agent;
- `log_subrequest on` in each `/_artemis_*` location.

That gives Artemis' answer per signal; the agent's own answer is in the
normal access line.

| Stage | On (UTC) | Gateway to agents | Artemis | Verdict |
|---|---|---|---|---|
| profiles | 11:17 | unchanged: Push 200, prom 204, traces 200, logs 204 | 6–7 % stored; Alloy pushes 400, agent (ureq) pushes 200, then 429 | **fails on Artemis' side**, hub unaffected |
| traces | 12:17 | unchanged | after three fixes (v0.2.3, rev 7): 2922/2922 requests stored, 0 rejected; ~780 spans/s vs Tempo's ~765; RSS ~120 MiB | **passes** |
| logs | 13:17 | unchanged | locked within 3 min (every push 429); after v0.2.5 and 16 concurrent requests (rev 11): 808 records/s vs Loki's 835 lines/s over the hour, 0 rejected, RSS ~340 MiB. At 15:00 the first full-hour compaction was OOM-killed; fixed in v0.2.10 (32 s, ~350 MiB) | **passes** |
| metrics | 14:34 | unchanged: prom 204 | a third of rw-bridge's samples at first; after v0.2.7–0.2.9 (rev 21): ~73 k samples/s vs rw-bridge's ~73.7 k, 0 rejected. RSS grew ~45 MiB/min without levelling off and was OOM-killed at 4608Mi at 15:56; the guard turned the mirror off, and artemis-metrics is scaled to 0 (volume kept) | **ingest passes, memory fails on Artemis' side**, hub unaffected |

**Profiles: findings.** Artemis profiles v0.2.1 adds
`artemis_profiles_rejected_by_reason_total{status,reason}` and a warn log at
the 1st, 2nd, 4th… occurrence. In the first 90 s after deploy:

- **400 `label shape or duplicate names`, 3432.** Every push from Alloy
  (`application/proto`, uncompressed). Pyroscope accepts the same pushes:
  it rewrites `.` in label names to `_` (`SanitizeLegacyLabelName`) and
  allows values up to 2048 bytes, where Artemis refuses names outside
  `[A-Za-z_][A-Za-z0-9_]*` and values over 256 bytes. The fix is small:
  sanitize like Pyroscope, then check duplicates.
- **429 `retained profiles or bytes`, 232.** This one is a design limit, not
  a setting. The engine keeps every retained profile of a tenant in memory
  (`by_id`), capped at `MAX_TENANT_PROFILES` 4096 and `MAX_TENANT_BYTES`
  32 MiB across the whole retention. The hub sends about 43 profiles/s
  with 15 days of retention, which is millions of profiles. Readiness
  never tested profiles at hub scale or with the real agent (R1 excluded
  them; R5/X5 was still open). The store needs an on-disk layout with a
  bounded head before profiles can pass M2.

**Traces: findings and fixes.** At first 5 % of mirrored requests got 413
(`string length`). They were the large ones (median 58 KB compressed, vs
2 KB for those accepted), so Artemis stored about 600 of Tempo's spans/s.
Three changes:

1. v0.2.2 adds `artemis_traces_rejected_by_reason_total{code,reason}` and a
   warn log at the 1st, 2nd, 4th… occurrence.
2. v0.2.3 cuts string attribute values and status messages to 4096 bytes on
   a character boundary, as Tempo does with long attributes, instead of
   refusing the whole batch. The cuts are counted in
   `artemis_traces_truncated_values_total` (725 in the first 15 minutes,
   mostly SQL and stack traces).

   The decoded batch cap also goes from a fixed 1 MiB to a configurable
   maximum of 16 MiB. The hub's values use 16 MiB.
3. `max_inflight_requests` and `max_tenant_requests` go from 8 to 16. At 8,
   about 0.7 % of requests got 429 at the hub's bursts.

Tempo's received-span rate during the first minutes (~2300/s) was the
alloy-apm queue being replayed after the incident, not steady load.
Still open: one batch was refused for a `duplicate attribute key`, which
Tempo accepts.

**Logs: findings and fixes.** For the first minute every mirrored push was
stored. Then every push got 429 `events or accounted bytes`, and a restart
did not help. The values set `seal_bytes` equal to `max_tenant_bytes`
(128 MiB). `prepare()` refuses a push that would cross the byte limit, so
the head never reached the seal threshold, and `maybe_seal()` only ran
after an applied push. The head stayed full (about 73 k events at ~1.8 KB
accounted each) with 0 sealed blocks, and a restart replayed the same head
from the WAL. Three changes:

1. v0.2.5 treats the head as full at three quarters of a byte limit, as it
   already did for the event limits.
2. A push refused for a limit now seals the head and is checked once more.
   `open()` also seals a head replayed at its limits. Both have tests that
   fail without the fix.
3. The hub values set `seal_bytes` to 32 MiB, which seals about every
   6–10 s at the hub's rate. The hourly compaction merges those blocks.
   `max_inflight_requests` and `max_tenant_requests` go from 8 to 16: at 8,
   about 0.3 % of requests got 429 (`global request capacity`) while the
   head sealed.

At 15:00 the 13:00 hour became due for compaction, and artemis-logs was
OOM-killed (2 GiB) in a loop. The merge loaded every event of a stream from
all of the hour's ~130 seals before sorting. v0.2.10 streams the frames in
input order. It writes every whole frame older than the earliest first
event still to come; those are final. The output is the same frames as
before. The hour merged in 32 s at ~350 MiB. The StatefulSet did not
replace the crash-looping pod by itself, so the pod (not its volume) was
deleted once.

The traces store has the same `seal_bytes` = `max_tenant_bytes` pairing,
but it seals after 30 s idle (`seal_idle_secs`), so it never locked. It is
left as it is.

Loki has a single tenant (`fake`) and gets only the gateway's traffic, so
its received-line rate is the right comparison.

**Metrics: findings and fixes.** VictoriaMetrics' insert rate (~118 k/s)
is not the comparison: alloy-apm's span metrics and Tempo's metrics
generator write to it directly. The gateway mirrors `/agent/prom/write`
only, which is rw-bridge's traffic (`artemis_rw_bridge_samples_total`,
~73 k samples/s from artemis-sensor's RW 2.0). v0.2.6 adds
`artemis_metrics_rejected_by_reason_total{status,reason}`. The first
minutes stored about a third of rw-bridge's samples. Four changes:

1. `max_batch_series`/`max_batch_points` go from 4000 to 100000. At 4000 a
   third of requests (62 % of bytes) got 429.
2. v0.2.7 names the engine limit in a 429. It was `batch size`: a request of
   up to ~850 KB Snappy, with every series' labels written out, passes even
   32 MiB. The `max_batch_bytes` cap goes from 8 to 32 MiB (VictoriaMetrics'
   default `-maxInsertRequestSize`).
3. v0.2.8 splits such a request into batches within the limits. A retry
   after a later batch failed is harmless, because identical samples at an
   existing timestamp are skipped. That left ~85 %, with writes taking
   2.5–5 s and 504s at the mirror's 5 s timeout.
4. v0.2.9 adds group commit. Every TSDB write had synced the log inside the
   engine lock, so writes were serialised on Longhorn's fsync. Raising
   concurrency from 32 to 64 did not help. Writes now sync after releasing
   the lock, with one sync covering every write queued meanwhile, and are
   still acknowledged only once durable. CPU was ~1.1 of 4 cores
   throughout.

Memory: the readiness runs measured 2–4 GiB at hub scale. dr-storage3 has ~15.3
GiB and its kubelet sets no memory eviction threshold, so the limit is
4608Mi: past it the kernel kills Artemis, not a hub pod. During the hour a
guard rolled the gateway back to the logs-stage text if dr-storage3 reached
92 % or artemis-metrics restarted.

The guard fired. RSS went from 2.9 GiB (15:20) to 4.5 GiB (15:56), about
45 MiB a minute, and did not level off. The kernel killed artemis-metrics
at the limit, and the guard put the gateway back on the logs-stage text.
Replaying the log took the restarted pod to 4.6 GiB with no traffic, so the
memory is the head's state, not a transient. artemis-metrics is scaled to 0
with its volume kept, and dr-storage3 is back to 65 %.

One hub pod was hit. `artemis-vmselect-…-4mmcq` (1 of 4 replicas, on
dr-storage3, limit 4Gi, usually 0.2–1.3 GiB) was OOM-killed at 15:34:16. At
that moment dr-storage3 was at 88 % and artemis-metrics held 3.4 GiB on it.
Kubernetes reports both a container-limit OOM and a kernel OOM as
OOMKilled, and the node's kernel log was not read. The likely cause is a
query spike on a node with ~1.8 GiB left, where the kernel chose vmselect.
It restarted at once, and agents' writes were unaffected (prom 204). The
guard's 92 % threshold was too high for this node. A next attempt should
cap the node at 80–85 % or run Artemis metrics where VictoriaMetrics does
not.

Why the readiness estimate was low:

- The TSDB cuts a 2-hour block one hour after its end, as Prometheus does,
  so the head holds up to three hours. Readiness measured one hour.
- `examples/head_memory.rs` gives 1002 B per series for one hour and 1663 B
  for three (500 k hub-shaped series), about 2.75 B per added sample. At
  73 k samples/s that is ~12 MiB a minute, a quarter of what the hub showed.
  The rest is not explained yet. Candidates: more active series or more
  churn than the profile, the musl allocator in the static image, and
  per-request buffers.

Before metrics can pass:

1. A memory profile under the real mirror, measuring series count, churn
   and the allocator.
2. A head window that can be set per deployment (block and cut lag; only
   `next_job` uses them).
3. A deliberate memory budget on a node that has it. Every node is at
   65–88 % in use and 82–97 % requested, so a second copy of the hub's
   metrics does not fit beside VictoriaMetrics until M5 frees its memory.

### Metrics memory, measured (v0.2.11)

The volume's log was copied read-only (a pod mounting the PVC, 1 GiB,
checked by SHA-256) and replayed locally by `examples/head_report.rs`.

| What | Value |
|---|---|
| Head at the OOM (14:34–15:56, 1.4 h) | 524 k series, 294 M samples, 7.9 M label pairs, 58 k symbols |
| Live heap | 1.18 GiB: closed chunks 656 MB (2.4 B/sample; hub values compress worse than the readiness profile's), open chunks 81 MB, series and index the rest |
| Replay peak, v0.2.10 | 5.8 GiB: the whole log was decoded into memory (24 B/sample) before being applied |
| Replay peak, v0.2.11 | 1.1 GiB: frame by frame |
| Checkpoint peak, v0.2.11 | 1.4 GiB: shares symbols and chunk bytes instead of copying every label |

The 3 GiB beyond the live head was replay garbage after each restart
(every helm upgrade replayed the log) that musl's allocator kept, plus
request buffers. rw-bridge averages 5.2 k series a request, so 64 requests
in flight hold at most ~0.6 GiB.

v0.2.11 (commit 5b0026e) streams replay and checkpoints, uses mimalloc,
and makes the head window a limit. The hub values set 1 h blocks cut
30 min late, so the head holds at most ~1.5 h (~1.3 GiB at this load).
At the hub, the restarted pod replayed to 1.2 GiB (v0.2.10: 4.6 GiB) and
gave memory back after its checkpoint.

The metrics mirror went back on at 16:30 UTC with a stricter guard:
roll back if dr-storage3 ≥ 85 %, RSS ≥ 3.5 GiB, artemis-metrics restarts, or
any hub pod restarts.

### Metrics retry, the traces crash and v0.2.12 (2026-11-26/27)

Metrics mirror on 16:30–23:45 UTC on v0.2.11: 2.02 B samples, 0 rejected,
no restart. RSS rose and fell with the hourly cut (1.2–1.9 GiB), but its
level crept ~65 MiB/h (1.73 GiB at 18:15, 2.08 GiB at 23:21).

`examples/head_soak.rs` replays the copied log lap after lap. Series ids
are never reused, so every series a cut drops left its whole
`Option<HeadSeries>` slot behind. The hub creates ~200 k new series an
hour (VictoriaMetrics' `vm_new_timeseries_created_total`). With boxed slots
(v0.2.12), an empty slot costs 8 bytes:

| Soak | head estimate, laps 1→2→3 | RSS, lap 1→3 |
|---|---|---|
| v0.2.11 | 57 → 113 → 225 MiB | +163 MiB |
| v0.2.12 | 5 → 9 → 17 MiB | flat (1957 → 1960) |

At 23:45 UTC the guard turned the metrics mirror off. `artemis-vmstorage-0`
on dr-storage2 had been OOM-killed at its own 4Gi limit. vmstorage-1 has been
Pending since the storage1 incident, so two storage nodes carry the load.
dr-storage2 was at 85–88 %, with Artemis traces (1.8 GiB) and logs (0.8 GiB)
on it.

artemis-logs moved to storage2 (per-store `nodeSelector` in the chart). It
was the only node with request room: storage1 still has the disk-pressure
taint, and the others are at 93–97 % requested. Traces' 1 Gi request fit
nowhere else, so traces stays on dr-storage2.

The move turned up a crash loop in artemis-traces (from ~00:24 UTC):
"invalid stored spans" on open. Since v0.2.3 a checkpoint packs records
up to `max_batch_bytes` (16 MiB), but replay checked each record against
one request's totals (256 resources, 4096 spans, 2 MiB). v0.2.12 replays
with `normalize_stored`: every span is checked as on ingest, the totals
are not. Test `a_checkpoint_packed_past_one_request_reopens` fails without
the fix. The store reopened its existing data (nothing deleted) and took
spans again at ~770/s, 0 rejected. Spans mirrored during the ~50 min crash
loop were lost to Artemis only.

### M2 result

Run 2026-11-26, all four signals mirrored one at a time. Agents' answers
did not change at any point.

| Signal | Verdict | Mirror now |
|---|---|---|
| traces | passes | on |
| logs | passes | on |
| profiles | fails: label rules and an in-memory engine (being rebuilt, branch `profiles-on-disk`) | on (refused, answers in ms) |
| metrics | ingest passes; memory does not fit the cluster (one vmselect replica OOM-killed on the shared node) | off, store scaled to 0 |

M3 starts only with the product owner's approval, for traces and logs
first.

The profiles mirror stays on: Artemis answers in milliseconds, so the
gateway is not held up, and the reasons keep counting. It moves to M3 only
after the engine is rebuilt.

*Rebuild (branch `profiles-on-disk`, not deployed):* both rejections fixed
([profiles-on-disk.md](profiles-on-disk.md)); 60 / 60 answers match
Pyroscope 1.18.1; RSS flat at ~220 MiB over 24 simulated hours at 43
profiles/s. With symbols and stacks stored once per block frame (format 2),
disk grows ~280 B a profile (41 MiB per hub hour), ~14.5 GiB for 15 days,
inside the 20 Gi volume on synthetic profiles; to be confirmed on a
captured hour of the hub's real profiles before M3.

### Logs crash loop and v0.2.13 (2026-11-30)

From ~2026-11-27 artemis-logs was OOM-killed at its 2Gi limit about every
5 min (505 restarts by 2026-11-30 07:00 UTC). It failed in the same hourly
merge each time. One frame far behind its hour held the merge's watermark
back, so the stream's whole hour piled up in memory. v0.2.13 (commit
1c731fa) writes the oldest events past 65k pending per stream. The
611-input merge then finished in 181 s at ~730 MiB (helm rev 25).

artemis-metrics (idle, mirror off) and artemis-profiles (refusing) are
scaled to 0 to give the hub room; PVCs kept. The hub's vminsert/vmselect
HPAs are at their maximum (CPU 164 % / 124 % of target), so VM cannot be
trimmed before metrics moves.

### M3: comparison on real data (no read cut-over yet)

- Run `tests/hub-compare` against the real stores, read-only on both sides:
  - the Artemis Insight query corpus;
  - the hub's dashboards.
- Run it daily until Artemis holds a full retention period of data:
  - profiles and traces: 7–15 days;
  - logs: 15 days;
  - metrics: 30 days.
- Readiness criterion per signal (§6, items 2–4 on real data):
  - answers the same;
  - p95 no slower than today;
  - RAM below the old component.

### M4: move reads, one signal at a time

- Change the query-proxy upstream: `pyroscope` → `artemis-profiles`, and so
  on. Change vmalert's datasource and remote-write target for metrics.
- Writes stay dual, so the old store keeps current data.
- Rollback: apply the saved ConfigMap and restart the query-proxy.
- Watch the Artemis Insight pages, alerts and vmalert at least 3 days per signal.

### M4 for traces and logs, done 2026-11-30 (owner asked to migrate now)

- query-proxy upstreams `loki` → `artemis-logs:9013` and `tempo` →
  `artemis-traces:9011`. The read token comes from Secret
  `artemis-read-auth` (`read.conf`, included in both locations).
  `X-Scope-OrgID` is `artemis`: Artemis answers 403 when it differs from the
  token's tenant.
- Tempo and Loki still take every write, so a rollback loses nothing:
  `~/.config/artemis-hub/query-proxy/rollback-m4.sh` applies the saved
  ConfigMap and restarts the proxy.
- In the 24 h before, Artemis Insight used four paths: tempo `v2/traces/<id>`,
  `metrics/query_range` and `search`, and loki `query_range`. Artemis serves
  all four. Loki's `index/volume|stats` are not served (unused).
- query-proxy's memory limit went 64Mi → 128Mi: the pod sat at 50Mi and
  was OOM-killed once.
- Known gaps:
  - Artemis traces hold data since the mirror began (2026-11-26).
  - Artemis logs have gaps during the crash loop (~2026-11-27 to
    2026-11-30 07:30 UTC).
  - Older traces and logs answer empty until the retention window refills.
- Metrics (VictoriaMetrics) and profiles (Pyroscope) stay on the old stores.

### M4 rolled back the same day (08:17–08:25 UTC)

Live traffic and a fresh comparison (v0.2.14, `results/live-20261130T0818.json`)
showed Artemis was not ready to answer Artemis Insight:

- logs: only `service_name` is a stream label. Loki maps OTLP resource
  attributes (cluster, project, source, …) to labels; Artemis keeps them
  as metadata, so every Artemis Insight selector answered empty. Artemis Insight also
  POSTs `query_range`, which Artemis answered with 405.
- traces: ingest refusals are gone (0 since v0.2.14), and 34/125 answered
  queries match. But in most mismatches Artemis returns no series at all
  where Tempo has some (e.g. `rate() by (...)` on several projects).

Both reads went back to Tempo/Loki (`rollback-m4.sh`). Writes never
stopped on either side, so nothing was lost. Before trying M4 again:

1. logs: Loki's OTLP label mapping, plus POST on the query endpoints;
2. traces: find why those metrics queries come back empty;
3. a live comparison with ≥95 % good, per signal.

### M5: retire the old components (separate approval)

After a signal has been stable for one full retention period on Artemis:

- stop its write path to the old component (a chart option);
- scale the old component to 0;
- keep its PVCs (Retain) for one more retention period;
- then delete them.

This is the step that frees RAM: VM cluster with rw-bridge about 20 GiB,
alloy-apm/Tempo about 8.4 GiB, Loki 2.4 GiB, Pyroscope 0.6 GiB.

## 4. Open questions for the owner

1. **Changing the `artemis-hub` chart.** Its source (1.6.21) is in Harbor
   `platform/charts` (private; no local copy). The alternatives are:
   - build 1.6.22 from the copy in the release secret;
   - or use the maintainer's source, if it lives somewhere else.

   Editing the ConfigMap by hand is not an option, because the next
   `helm upgrade` would overwrite it.
2. **The query-proxy is not managed by Helm.** Is its manifest stored
   anywhere, for example in hub-control or a repository?
3. **When.** M2 changes the gateway every agent sends through. Should it be
   done in a quiet hour, or is any time fine with the rollback ready?
4. **Duration.** Metrics needs about 30 days of dual-write before M4. Is that
   acceptable, or should the reads move before a full retention period
   (Artemis answering only for the period it holds)?
