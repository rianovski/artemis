# Observability: Tempo scale-out (trace store that grows by itself)

Status: **T0–T3 done 2026-11-13 (hub chart 1.6.17 → 1.6.18, helm revisions
26–32); T4 measuring. Results and what differs from the plan are at the end.**

## Why

The Traces page waited 7-25 s on a 24-hour range. Measured on the Artemis Insight hub
(2026-11-13, `~/Research/artemis-sensor/deploy/hub-chart-1.6.16/README.md`):

- Tempo is one single-binary pod with `backend: local` (Longhorn PVC, 3.8 GB,
  271 blocks). One TraceQL metrics query over 24 h: 2.2 s. Eight at once (the
  facet panel): 17.1 s.
- While they run Tempo uses ~7.5 of its node's 8 cores. It is CPU-bound on one
  node, not queue-bound: raising querier concurrency bought 5 % and took memory
  from 1.5 to 4.4 Gi of its 6 Gi limit. Reverted.

No setting makes one node faster, and blocks on a local disk can only be read by
the pod that holds the disk. As trace volume grows, every page that scans
traces gets slower, and the only answer today is retuning. The goal: **the
trace store adds readers by itself under load, and tells us when the cluster
itself is full**, instead of anyone tuning knobs.

Artemis Insight already avoids Tempo where it can (core-api c09b2595: unfiltered
analytics and facets from span metrics; 42c30e5f/50099477: shared reads,
stale-while-revalidate, keep-warm). What remains on Tempo is what only Tempo can
answer: free-text and attribute searches, trace lookups, the three facets span
metrics lack, error tracking detail.

## Target

```
Alloy (OTLP) ─▶ distributor ×2-4 (HPA) ─▶ ingester ×3 (StatefulSet) ─┐
                                    └─▶ metrics-generator ×2 ─────────┤
                                                                      ▼
                                              SeaweedFS S3 bucket artemis-tempo
                                                                      ▲
query-proxy ─▶ query-frontend ×2 ─▶ querier ×2-8 (HPA on CPU) ────────┘
                       │                      │
                       └──── memcached (bloom filters, parquet footers, frontend results)
compactor ×1 (retention, compaction)
```

- Blocks live in object storage, so any querier on any node reads them; adding
  readers is adding pods.
- Queriers scale on CPU (HPA 2-8). A 24-hour facet panel that takes 17 s on one
  node is expected to take ~5 s with three queriers, and to stay there as data
  grows, because the HPA adds queriers rather than the queue growing.
- The Service names and ports stay (`artemis-tempo` 13200 query, 24317/24318
  OTLP), so Alloy, the query proxy, the edge and core-api change nothing.
- Same Tempo version (2.8.3) and the same settings that matter today:
  `flush_to_storage`, `blocklist_poll_tolerate_consecutive_errors` (also needed
  on S3), 168 h TraceQL metrics, 30-day retention.
- The disk guard for Tempo is no longer needed (no local block disk to fill).

## Capacity (Artemis Insight k3s, 6 nodes × 8 cores / 16 GB)

Requests today: CPU 41-68 %, memory 57-68 % per node; memory limits are already
overcommitted (149-168 %), so new pods get limits equal to requests.

| Part | Replicas | Requests each | Total |
|---|---|---|---|
| distributor | 2 (HPA to 4) | 0.25 CPU, 512 Mi | 0.5 CPU, 1 Gi |
| ingester | 3 | 0.5 CPU, 2 Gi | 1.5 CPU, 6 Gi |
| metrics-generator | 2 | 0.5 CPU, 1.5 Gi | 1 CPU, 3 Gi |
| query-frontend | 2 | 0.25 CPU, 512 Mi | 0.5 CPU, 1 Gi |
| querier | 2 (HPA to 8) | 1 CPU, 1.5 Gi | 2 CPU, 3 Gi (8 CPU, 12 Gi at max) |
| compactor | 1 | 0.5 CPU, 2 Gi | 0.5 CPU, 2 Gi |
| memcached | 1 | 0.25 CPU, 1.5 Gi | 0.25 CPU, 1.5 Gi |
| *minus today's Tempo* | | 2 CPU, 2 Gi | |

Net at rest: about +4 CPU and +15 Gi requests; at querier max +10 CPU, +24 Gi.
Free today: ~27 CPU and ~36 Gi of requests. It fits; when queriers sit at their
maximum for long, the alert below says the cluster needs a node, not a tune.

SeaweedFS (hub-only, 3 × 150 Gi local-path): traces grow ~2.5-5 GB/day, 30 days
= 75-150 GB. Fits; bucket size is alerted on.

## Phases

Each phase is reported before the next starts. Every image is mirrored to the
public Harbor project `artemis` first (the cluster pulls nothing from Docker Hub).

**T0 Prepare (no effect on anything running).** Bucket `artemis-tempo` and its
own S3 identity (that bucket only, key in Secret `artemis-hub/artemis-tempo-s3`,
never a chart value). Mirror `grafana/tempo:2.8.3` (already used) and
`memcached`. Record the baseline: one 24 h query 2.2 s, eight 17.1 s, page
timings from core-api logs.

**T1 Same pod, blocks on S3.** Single-binary Tempo switches `backend: local` →
`s3`. The 3.8 GB of existing blocks are copied into the bucket first (the local
layout is the S3 layout: `<tenant>/<block id>/…`; copy, never move, and check
with `rclone lsf`), so no history is lost. One restart (~1 min of ingest gap;
agents retry). Check: trace-by-id, search, TraceQL metrics over 24 h and 7 d,
the poll log ("failed to poll" must not appear). Rollback: `backend: local`
again; the PVC is kept until T3.

**T2 Split into parts.** Tempo's own distributed mode (the same image with
`-target=<part>`, memberlist ring) rendered by the hub chart, beside the single
pod and scaled to zero until cutover. Cutover moves the `artemis-tempo` Service
selector to the new parts in one apply. Check as in T1 plus: eight 24 h facet
queries in parallel, then the Traces page from core-api's logs. Rollback: the
Service selector back to the single pod (its config still on S3).

**T3 Caches and guardrails.** memcached for bloom filters, parquet footers and
frontend job results. vmalert rules in `artemis-hub-health` (shown on Manage
Observability › Hub): querier p95 query time, queriers at their HPA maximum for
30 minutes ("the cluster needs capacity"), ingester memory near limit,
compactor behind, bucket size. Remove the Tempo disk guard and, after a week
without rollback, the old PVC.

**T4 Artemis Insight.** The coverage probes and the three Tempo-only facets
benefit with no code change. Then re-measure and decide whether the 8-second
timeouts in core-api (`coverageProbeBudget`, stitch, peers) can stay as they are.

## Risks

- A restart or cutover leaves ~1 minute of traces unwritten (agents retry; the
  2026-11-11 lesson on query-proxy connections still holds and is already
  fixed).
- S3 latency is higher than a local disk for single trace lookups; memcached
  (T3) and the bloom filters offset it. Measured before and after T1.
- Tempo's local-backend poll/retention race (chart 1.6.8) has an S3 twin;
  `blocklist_poll_tolerate_consecutive_errors` stays on.
- More moving parts in the hub. In exchange, the hub stops having one pod
  whose disk and CPU decide every trace query.

## Not in scope

Pyroscope (still one pod, local disk) and VictoriaMetrics (already a cluster
with HPA) are not changed. Loki already runs simple-scalable on SeaweedFS.

## Results (2026-11-13)

Eight 24-hour TraceQL metrics queries at once (the facet panel), through the
query-frontend; one 24-hour query alone in brackets:

| Stage | 8 at once, 24 h | 8 at once, 7 d |
|---|---|---|
| Before (single pod, local disk) | 17.1 s (2.2 s) | — |
| T1 single pod on S3 | 37-48 s (4.1-4.4 s) | — |
| T2 parts, HPA at 4-8 queriers, no cache | 9.7-11.9 s (2.0-3.0 s) | 40.7 s |
| T3 with memcached, warm | 5.3-8.7 s | 30.1 s |

T1 alone was slower: a single pod reads S3 blocks one after another and sat
latency-bound at ~3.5 cores with SeaweedFS idle. Readers in parallel (T2) and
cached bloom filters and footers (T3) are what made S3 pay off. Trace-by-id
0.2-0.6 s (recent and 36 h old), search 0.7-1.1 s.

What happened on the way:

- **Ingestion stopped for ~2-3 minutes (02:51-02:53 UTC) at T1's first
  apply.** The per-tenant overrides file held only `block_retention`, which
  replaced the tenant defaults, so the ingestion limit became 0 and every span
  was refused (RATE_LIMITED). Rolled back at once; the retention sidecar now
  writes Tempo's effective defaults plus the retention (it reads them from
  `/status/runtime_config`), validated in a test pod before re-applying.
- At cutover the single pod was flushed (`POST /flush`) after the Service
  moved and before it was stopped, so nothing stayed in its WAL; its
  compactor and the parts' compactor never ran together.
- Rolling the three ingesters (a config change) refused ~820 spans with
  "Ingester is shutting down" (RF 1: a span's one ingester is briefly gone).
  The single pod lost about a minute of everything on each restart. RF 3
  would remove this at three times the ingester memory; not done.
- Alloy keeps one HTTP connection per APM replica, so one distributor can
  take all spans until connections are re-made. Harmless at today's volume.

Not done from the plan:

- **Bucket size alert**: SeaweedFS is not scraped into the hub's
  VictoriaMetrics, so there is nothing to alert on yet. Its volumes are
  local-path, outside the hub namespace's kubelet volume stats.
- The old PVC `unified-tempo-data` and the single pod's disk guard stay until
  2026-11-20 (a week without rollback), then the PVC can go.
- Images come from docker.io as the hub's Tempo already did; nothing was
  mirrored.

Rollback: `hub.traceStore.scale.retireSingle=false` then `serve=false` (the
single pod reads the same bucket); `hub.traceStore.s3` removed returns it to
the local PVC.
