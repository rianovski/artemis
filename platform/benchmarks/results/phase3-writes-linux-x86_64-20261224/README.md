# Metrics writes, with less work per sample

Linux x86_64 run of 2026-12-24 with `benchmarks/metrics_load_native.py`:
Artemis before and after a change to the write path, and VictoriaMetrics
v1.155.0. Medians of three runs, engine order reversed every other run;
`report.json` has every run.

4 vCPU virtual machine, each server alone on two CPUs. 8,000 series, 280 samples
each, written one point per series at a time, 500 series a request, on one
connection.

| | Before | After | VictoriaMetrics |
| --- | ---: | ---: | ---: |
| Samples a second | 289,000 | 345,000 | **777,000** |
| CPU per sample | 2.32 µs | 1.81 µs | **1.43 µs** |
| Write p50, ms | 1.67 | 1.40 | **0.60** |
| Write p99, ms | 3.2 | 2.8 | **1.1** |
| Highest resident memory | **48 MB** | 50 MB | 161 MB |

Artemis answers a write once its log is synced to disk; in this run each request
waited for a sync of its own. Its log and blocks took 9.3 MB on disk before and
9.6 MB after: new series are now numbered as they arrive, not by name.

What changed: series of a request are hashed instead of sorted, and the hash
serves the lookup too; samples of a series are a list, not a tree; the log's
compressor is kept between writes.

One small cloud virtual machine and made-up data; no cluster, no real hub.
