# Agent memory with a stalled metrics export

Fifteen Linux ARM64 cases measured the current release agent with an intentionally
blocked OTLP receiver. Five fresh processes ran at each of three queue depths,
alternating depth order between repetitions. Every accepted timestamp and value
was checked at the receiver after release: 898,560 points including warmup,
with no missing, duplicate or unexpected points. Each full queue rejected the
next request with HTTP 503.

| Queue requests | Retained points, including one in-flight request | RSS delta bytes/point, median (min–max) |
| ---: | ---: | ---: |
| 16 | 8,704 | 25.41 (24.00–26.35) |
| 64 | 33,280 | 21.66 (21.17–22.40) |
| 256 | 131,584 | 20.76 (20.54–20.79) |

Each request contains 512 gauge points from one metric series, distinct fixed
nanosecond timestamps and exact numeric index values. Four requests warm up each
process and drain before the baseline observation. The sink then holds the first
export response while the configured volatile queue fills. Five `smaps_rollup`
RSS observations at each boundary produce the median difference divided by the
verified retained point count. The output also preserves `/proc/status`, PSS,
private dirty bytes, post-drain memory and the agent's accounted encoded bytes.

These ratios include retained serialized payloads, allocator retention and HTTP
processing; they are not isolated heap allocations or a universal per-event cost.
The single-series workload avoids increasing series cardinality during the fill.
Labels, resources, many series, histograms, logs, traces and durable spool mode
can have different costs. This is a memory baseline, not an optimization or a
comparison with Alloy. Small cases are more sensitive to allocator/page effects.

The Apple M5 host has 24 GiB RAM and internal solid-state APFS storage. Colima
runs Ubuntu 24.04.4, Linux 6.8.0-117-generic ARM64 and four virtual CPUs. The
container has two CPUs, 512 MiB and 64 PIDs, no external network, a read-only root,
no capabilities and no-new-privileges. The agent, driver and sink share that
cgroup, but only the agent process is included in RSS observations. The existing
Kind control plane was left running. QEMU guests were shut down and no builds
ran concurrently. See [manifest](manifest.json), [environment](linux-environment.txt),
[summary](summary.json) and the individual case JSON, configs and process logs.

The fixture's two failed calibration attempts are retained: the first incorrectly
counted the volatile in-flight request as a channel slot; the second omitted the
required OTLP response content type. The corrected calibration passed before the
15 final cases. No final measured failure was excluded.

To reproduce, build the Linux ARM64 release bundle from the frozen source, use
its `bin/artemis-agent`, and install the pinned Python dependencies from
`tests/compatibility/requirements-traces.txt` in a Linux test environment. Apply
the recorded container limits and execute:

```sh
python3 benchmarks/agent_buffer_memory.py /bench/artemis-agent /output/new-run --runs 5
```

The output directory must not exist. Python 3.11.2, Rust 1.99.1, the measured
binary hash, Docker image ID and source hashes are recorded. The source archive
contains the driver, shared test helpers and Rust/kernel sources. Check its
members against `manifest.json`; `SHA256SUMS` covers the published artifacts.
