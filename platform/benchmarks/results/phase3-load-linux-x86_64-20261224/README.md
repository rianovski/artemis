# Metrics writes and many clients against VictoriaMetrics

Linux x86_64 run of 2026-12-24 with `benchmarks/metrics_load_native.py`:
Artemis before and after the query queue (`max_running_queries`), and
VictoriaMetrics v1.155.0. Medians of three runs, engine order reversed every
other run; `report.json` has every run.

4 vCPU virtual machine, each server alone on two CPUs, the clients on the other
two. 8,000 series, 280 samples each, 15 s apart, written one point per series at
a time on one connection. Then 1 to 100 clients repeat six dashboard queries
(two instant ones and four over an hour) for four seconds each.

## Writes

| | Artemis | VictoriaMetrics |
| --- | ---: | ---: |
| Samples a second | 319,000 | **816,000** |
| CPU per sample | 2.1 µs | **1.4 µs** |
| Highest resident memory | **48 MB** | 159 MB |

Artemis answers a write once its log is synced to disk, which is part of the
difference in speed.

## Queries

| Clients | | Before | After | VictoriaMetrics |
| ---: | --- | ---: | ---: | ---: |
| 1 | queries a second | 111 | 118 | 102 |
| 8 | queries a second | 122 | 138 | **146** |
| 32 | queries a second | 117 | 146 | **173** |
| 100 | queries a second | 145 | 150 | **191** |
| 8 | p99, ms | 182 | 122 | **109** |
| 32 | p99, ms | 911 | 319 | **253** |
| 100 | p99, ms | 1,335 | 876 | **704** |
| 32 | highest memory, MB | 1,277 | 266 | **76** |

Before, every admitted query ran at once: each held its samples while it shared
the CPUs with all others. Now as many run as there are CPUs (at least three) and
the rest wait in order.

## Limits

One small cloud virtual machine, made-up data in memory, writes and queries one
after the other, no cluster. The two Artemis builds were measured with
`max_inflight_requests = 256`, as the hub is deployed; with the built-in default
(2 per tenant) further queries are refused with 429 instead. "After" was built
just before a last change to how a malformed query is refused.
