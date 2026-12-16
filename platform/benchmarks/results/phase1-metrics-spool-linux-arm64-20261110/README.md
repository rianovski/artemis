# Agent metrics spool measurements

Seven paired runs sent 128 sequential OTLP/HTTP requests per case with eight
gauge points per request. Each case started a fresh agent and used the same
local responder. The driver alternated case order, retained all 1,792 HTTP
acknowledgement durations and verified that all 14,336 points were exported.
The spool used the container's writable filesystem.

| Measurement | Memory queue median | Spool median | Median paired change |
| --- | ---: | ---: | ---: |
| Admission wall time | 14.24 ms | 122.43 ms | +108.11 ms |
| HTTP acknowledgement p95 | 0.132 ms | 1.896 ms | +1.789 ms |
| Wall time through observed export | 41.26 ms | 148.28 ms | +109.82 ms |
| Agent process CPU | 9.43 ms | 27.19 ms | +17.95 ms |
| Agent peak RSS | 7.03 MiB | 7.11 MiB | +0.08 MiB |

The spool syncs at admission and again after delivery. It exports each admitted
batch separately, while the memory queue can combine requests. Process CPU
includes startup and shutdown. Peak RSS was sampled after export. The observed
export time includes polling. These measurements describe the recorded local
filesystem and sequential client.

The [raw cases](cases.json) contain the individual latencies and executable
digest. The [compatibility results](compatibility.json) record separate recovery,
backpressure, disk exhaustion and Prometheus checks. The
[environment](environment.txt) and [source archive](source.tar.gz) describe
the build inputs.

Run `make agent-metrics-spool-test` for the Colima gate. For the paired run,
mount `benchmarks/agent_metrics_spool.py` in the same test image and run it
against `/opt/artemis/artemis-agent` with a writable container filesystem.
