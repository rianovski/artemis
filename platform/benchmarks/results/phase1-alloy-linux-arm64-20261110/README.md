# OTLP metrics forwarding on Linux arm64

Artemis 0.1.0 and Grafana Alloy 1.21.3 each ran five repetitions at three
workload sizes. The sink decoded and checked every forwarded metric, including
its timestamp, scope, value and series label. Each engine delivered 8,150,000
points including warmup, with zero rejected or retried ingress requests.

| Measured requests per case | Engine | Verified points/s | Acceptance p95 (ms) | Process CPU (s) | Peak RSS (MiB) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1,000 | Artemis | 440,475 | 0.997 | 0.095 | 24.9 |
| 1,000 | Alloy | 417,243 | 0.953 | 0.301 | 207.0 |
| 5,000 | Artemis | 534,333 | 0.943 | 0.338 | 26.3 |
| 5,000 | Alloy | 533,104 | 0.921 | 0.675 | 211.5 |
| 10,000 | Artemis | 558,987 | 0.934 | 0.631 | 28.8 |
| 10,000 | Alloy | 525,895 | 0.917 | 1.181 | 211.2 |

Each table value is a median across five repetitions. Each request carried 100
gauges with repeated series identities and values. The driver sent one request
at a time on a reused connection, warmed each process with 100 requests, and
waited for verified output before starting the timed window. Verified rate
includes the last sink drain. Process CPU and peak RSS come from Linux
`wait4` and cover the process lifetime, including startup, warmup and shutdown.

The test used Apple M5 with 24 GiB RAM and internal SSD, Colima Linux
6.8.0-117-generic, and a single isolated ARM64 Docker container capped at two
CPUs and 512 MiB. The driver, sink and tested process shared the cgroup and
used only loopback. Test order alternated. Both configured a 64-request
queue, a 1,000-point batch ceiling, a 10 ms flush target and one export worker.
Their validation, queue internals and flush behavior differ. The workload
covers binary OTLP/HTTP gauges on a healthy downstream. Scraping, concurrent
writers, downstream outages and production sizing require separate cases.

The Alloy executable was copied from
`grafana/alloy:v1.21.3@sha256:8ab871206bd2d8f89277f53abffee5f452a293980788d52f85fa183a87a505a4`.
The Artemis executable came from the Linux arm64 release bundle built with
Rust 1.99.1. The [environment manifest](environment.json) records both binary
hashes and the payload hash. The [host environment](host-environment.log),
[summary](summary.json), per-case JSON and [source archive](source.tar.gz)
provide inputs and observations. Validate them with `sha256sum -c SHA256SUMS`.

Use the [benchmark driver](../../agent_comparison.py) in a Linux ARM64
environment with the same CPU and memory limits, Python dependencies from
`tests/compatibility/requirements.txt`, and the pinned executables.

```sh
python3 benchmarks/agent_comparison.py --artemis /bench/artemis-agent \
  --alloy /bench/alloy --output /results/comparison --runs 5 --sizes 1000 5000 10000
```
