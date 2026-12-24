# Metrics query latency against VictoriaMetrics

Linux x86_64 run of 2026-12-24 with `benchmarks/metrics_query_native.py`:
Artemis before and after the query rewrite, and VictoriaMetrics v1.155.0 (the
official single-node release binary). Five runs, engine order reversed every
other run. `report.json` keeps every run, the queries, the answers' checksums
and the binaries' SHA-256.

## Why a new experiment

The [November run](../phase3-services-linux-arm64-20261105/README.md) measured
Artemis with its default journal storage and Prometheus dialect. The hub is
deployed with `storage = "tsdb"` and `dialect = "victoriametrics"`, which it did
not cover, and its longest range query had 16 steps. A dashboard asks for an
hour or more. This run measures the deployed mode with both kinds of query.

## Setup

- 4 vCPU Intel Xeon 2.10 GHz virtual machine, Linux 6.18. One server at a time,
  pinned to two CPUs; the driver has a third. No containers, no memory limit.
- `small`: 1,024 series, 528 samples each, one a second. `dashboard`: 8,000
  series, 280 samples each, one per 15 s (70 minutes).
- One connection, one query at a time, 20 warm-up requests, then one second or
  at least 20 requests. The slowest cases therefore have few requests, and
  their p99 is close to their slowest request.
- Sums and the selector are checked against their closed form. The answers of
  both Artemis builds had equal checksums in every case.

## Results

Median over five runs of each run's p50, in milliseconds.

| Data | Query | Artemis before | Artemis after | VictoriaMetrics |
| --- | --- | ---: | ---: | ---: |
| dashboard | one series, instant | 0.26 | 0.23 | **0.18** |
| dashboard | `sum` of 1,000 series, instant | 4.76 | **1.90** | 2.96 |
| dashboard | `sum` of 1,000 series, 1 h | 38.8 | 5.88 | **4.54** |
| dashboard | `sum by (rate[5m])` of 4,000 series, 1 h | 189 | 22.3 | **17.0** |
| dashboard | `rate[5m]` of 500 series, 1 h | 109 | **11.9** | 20.7 |
| dashboard | `max by (max_over_time[5m])` of 4,000 series, 1 h | 365 | 22.5 | **19.0** |
| small | one series, instant | 0.38 | 0.43 | **0.17** |
| small | `sum` of 128 series, instant | 1.34 | 0.82 | 0.82 |
| small | `sum` of 128 series, 16 steps | 1.58 | 0.89 | **0.85** |

One-hour queries became 6.6 to 16 times faster. VictoriaMetrics is still 1.2 to
1.3 times faster on three of the four, and Artemis 1.7 times faster on the
fourth. The one-series times vary between about 0.17 and 0.5 ms from run to run
for the same binary, so their differences between the two builds mean nothing.

Resident memory after the queries, dashboard data: Artemis 98 MiB, before the
change 100 MiB, VictoriaMetrics 69 MiB.

## What made the difference

VictoriaMetrics keeps a series' samples in flat arrays, walks them once with a
cursor for all steps of a range, adds to the aggregate as it goes, and spreads
series over all CPUs. Artemis evaluated the whole expression again at every
step, copied labels and windows each time, held samples in maps, decoded chunks
bit by bit and used one thread. It now works the way described first.

## Limits

One small cloud virtual machine, made-up regular data already in
memory, one client. This run does not measure writes, disk reads, many clients
or clusters.
