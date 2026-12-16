# Disk efficiency: plan

Status: **D1–D3 done (2026-11-26), S7 re-measured.**
Approved by the owner on 2026-11-26 ("fix Artemis, not VM").

This comes from the
migration plan's finding (§1a in `artemis-hub-migration-plan.md`): at full
retention, Artemis needs more disk than the hub's components. The owner chose
to fix disk before any shadowing.

## D0: measurement on real hub data (done 2026-11-26, read-only)

**Method.** Nine metrics were exported from the hub's vmselect over 30–60
minutes each, about 40 M samples in total. Together they cover the main
kinds of series:

- state (`kube_pod_status_phase`);
- process gauges;
- counters and histogram buckets from span metrics;
- a recording rule;
- filesystem gauges;
- vulnerability gauges.

`services/artemis-metrics/examples/real_density.rs` writes each export as a
real TSDB block and measures the files.

**Results**, in bytes per sample on the chunks file:

| Metric | Gorilla today | zstd-3, 16 KiB frames | 64 KiB | 256 KiB |
|---|---|---|---|---|
| `node_filesystem_avail_bytes` | 2.348 | 0.411 | 0.240 | 0.176 |
| `kube_pod_status_phase` | 2.047 | 0.061 | 0.021 | 0.011 |
| `artemis_process_cpu_percent` | 8.379 | 7.880 | 7.784 | 7.663 |
| `artemis_process_memory_rss_bytes` | 3.026 | 2.426 | 2.296 | 2.223 |
| `traces_span_metrics_calls_total` | 1.641 | 0.164 | 0.124 | 0.109 |
| `traces_service_graph_…_bucket` | 2.063 | 0.554 | 0.386 | 0.255 |
| `traces_span_metrics_duration_…_bucket` (`le="0.25"`) | 1.637 | 0.155 | 0.116 | 0.102 |
| `artemis_image_vulnerability` | 6.667 | 0.014 | 0.004 | 0.001 |
| `artemis:span_duration_bucket:rate1m` (`le="0.25"`) | 1.235 | 0.372 | 0.347 | 0.317 |
| **Weighted by samples** | **1.940** | **0.374** | **0.303** | **0.263** |

**Why zstd gains so much.** Series sent by one agent share their timestamps,
and the block writes them next to each other in label order. Gorilla
compresses each series on its own and cannot use what neighbouring series
have in common; zstd over a frame can.

**Index.** About 130 B per series. In a 24-hour block, with one sample
every ~5.6 s, that is about 0.01 B/sample.

**The hub's VictoriaMetrics, from its own metrics:**

- 0.69 B/sample for data and 0.07 B/sample for the index;
- it grows about 10 GB a day.

**Projection at 30 days and 175 k samples/s:**

| | Disk |
|---|---|
| VictoriaMetrics | ~300 GB |
| Artemis today | ~880 GB |
| Artemis with 64 KiB zstd frames | **~145 GB** |

**Gauges with noisy decimals** (`cpu_percent`) do not compress with either
method. VictoriaMetrics turns values into decimals; that is a later option
(D5) if such series turn out to weigh much.

## Results (2026-11-26)

| Step | Result |
|---|---|
| D1, block format 2 | Built (9928cf6). On the nine D0 metrics with the real block code: 1.940 → **0.303 B/sample**. |
| D2, top 50 metric names | 50 names, 519 k series, 107 M samples (30-minute windows; the two largest histograms by one `le`, as in D0): Gorilla 1.932 → **0.248 B/sample**, index ~135 B/series. |
| S7 on v2 blocks | 1.6 M series, 4 h of data (twice the v1 run), 760 corpus queries: 192 match VictoriaMetrics, 568 empty on both, **0 differ**. Latency p50 0.004 s / p95 0.162 s / p99 0.464 s against VM's 0.008 / 0.097 / 0.339 s on the same laptop. VM itself was 1.6× slower than in the v1 run (other load on the laptop), so the p95 comparison is noisy; it is judged again on real data in M3. Peak RSS 1474 MiB (v1: 1987). |
| D3, logs | 509 k real lines from the hub's Loki over 2 minutes, 282 streams, 86 B lines with 370 B of structured metadata each: **18.6 B/line sealed, 15.5 B/line merged**. Loki stores ~14.5 B/line (36 KB/s of chunks for ~2,500 lines/s). |

Projection at 30 days and 175 k samples/s, metrics: **~115 GB** (data
0.25 + index ~0.03 B/sample) against VictoriaMetrics' ~300 GB.

Logs at 15 days and ~2,900 lines/s: **~55 GiB** against R4's ~321 GiB (R4
used 328-byte synthetic lines full of random IDs and counted the journal).
Level with Loki, not below it. The sample is pessimistic for the merge: in
production a merged frame holds up to an hour of one stream, here at most two
minutes.

What D3 found to fix: the hub sends RUM events of up to 205 KB, and
Artemis refused lines over 32 KiB and pushes over 1 MiB. Lines are now
limited like Loki (256 KiB), pushes to 4 MiB (435d8d2).

Not covered: about 350 k of the hub's 1.43 M series lie outside the 50
largest names; bursts above ~50 k lines/s in the Loki sample were cut by
the 5,000-entry query limit.

Tools: `services/artemis-metrics/examples/real_density.rs` (VM export on
stdin) and `services/artemis-logs/examples/logs_density.rs` (Loki
`query_range` answers fetched with
`X-Loki-Response-Encoding-Flags: categorize-labels`, on stdin).

D5 (decimal gauges) is not needed for the budget: `artemis_process_cpu_percent`
is 16 % of the metric bytes in D2 at 0.5 % of the samples.

## Steps

### D1: metrics, chunks in zstd frames (block format v2)

- The `chunks` file is written as zstd-3 frames of about 64 KiB, split on
  chunk boundaries.
- The index points to a frame and to an offset inside the decoded frame.
- `meta.json` gets `version: 2`.
- Blocks in v1 are still read. Compaction writes v2, so old blocks are
  converted on their next compaction.
- Reads decode the whole frame. A small cache of decoded frames, bounded by
  bytes, serves queries that read neighbouring series.
- Tests:
  - round-trip;
  - v1 and v2 blocks side by side;
  - a corrupt frame is reported, never a wrong answer;
  - the existing block, compaction and snapshot tests.
- Measure again:
  - `real_density` with the real block code;
  - S6 (ingest at full scale);
  - S7 (corpus query latency at full scale).

  p95 must stay level with VictoriaMetrics, as readiness §6 item 4 already
  requires.

### D2: a wider real sample

- Export 1–2 % of the series of the 50 largest metric names, read-only and
  in small windows.
- Confirm the weighted density for the whole store, not only nine metrics.

### D3: logs

- Sample real lines from the hub's Loki, read-only, and measure Artemis' logs
  block density on them. The R4 number (105.7 B/line) came from synthetic
  lines with random IDs.
- Compare with what Loki stores for the same lines.
- If the gap is still too large, plan zstd frames or dictionaries, or object
  storage (SeaweedFS is in the cluster) as a separate step.

### D4: readiness and migration plan

- Add disk to the readiness §6 results per signal.
- Update the migration plan's retention and PVC sizes.
- Then ask again to start M1.

### D5 (optional): decimal values for gauges

Only if D2 shows that gauges like `cpu_percent` weigh much.

## Not in this plan

Any change to the hub. The hub's VictoriaMetrics disk (see the note in the
report) is the owner's to handle in the hub.
