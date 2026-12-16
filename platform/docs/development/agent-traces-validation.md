# Agent trace pipeline validation

The Linux arm64 release ran an OpenTelemetry Python SDK 1.45.2 client over
both agent listeners using gzip. The agent forwarded sampled spans through a
gateway that verified its client credential, and the traces backend persisted
them under a separate writer credential.

| Gate | Observed behavior |
| --- | --- |
| Shared admission | An incomplete HTTP upload reserved the only request permit. gRPC returned UNAVAILABLE before decoding and HTTP returned 408 on timeout. Oversized gzip was rejected on both transports. |
| Resource processing | The exported resources included the configured deployment environment and omitted the removed key. The service allowlist and span-name filter each excluded a record. |
| Sampling | A trace split across HTTP and gRPC was selected on a child error and retained its parent link and event. The duration rule kept a separate trace. Head and tail filters excluded other traces. Cached keep and drop decisions applied to late spans. |
| Capacity and shutdown | A mixed request over the queue limit was rejected in full. The final pending error trace was exported during graceful shutdown and read back from storage. A deterministic Rust test covered cache expiry and continued buffer accounting while an export was in flight. |
| Retry and partial response | A temporary 503 led to one byte-identical retry. The partial-success response accounted for one rejected span and ended retries. |

Reproduce with `make agent-traces-test`. The run uses a disposable private
loopback network, three release binaries, random fixture credentials and a
short-lived CA. The SDK and reload drills enable the spool. The partial-response
drill exercises the in-memory path. See the
[operator-facing configuration](../../configs/agent.traces.toml).

## Persistent trace spool

The agent follows Alloy's OTLP receiver and queued exporter workflow. It also
recovers the spans waiting for tail decisions and the cached decisions for late
fragments. See the [Alloy exporter](https://grafana.com/docs/alloy/latest/reference/components/otelcol/otelcol.exporter.otlphttp/)
and [tail sampler](https://grafana.com/docs/alloy/latest/reference/components/otelcol/otelcol.processor.tail_sampling/).

The process drill kills the agent before and after tail sampling, appends a torn
WAL tail, then verifies replay of the original frame bytes. It checks both cached
decisions, retry timing, FIFO recovery after SIGTERM, queue saturation, and
partial and permanent rejection. The Linux release drill also fills the spool
filesystem, verifies retryable admission failure, and recovers the previously
acknowledged batch after space is freed and the agent is restarted. A Rust test
forces WAL compaction and reopens the checkpoint with pending and ready frames.

Run the process drill via `make test` on Unix or `make docker-test` in Docker.
See the [operational contract](../../OPERATIONS.md#trace-spool) for configuration,
capacity, and delivery semantics.

Both macOS ARM64 and Colima Linux ARM64 passed 141 Rust tests, format and
Clippy checks, and the workspace integration suites. The Linux release also
passed the SDK HTTP/gRPC and TLS gateway drill and the disk-full process drill
as UID 65532 in a read-only container with writable spool mounts.

## Trace forwarding comparison

The initial comparison ran five cases per configuration with 1,000 sequential
OTLP/HTTP requests and 16 spans each after 50 warmup requests. The sink verified
IDs, timestamps, names, resource and span attributes, and the absence of
missing or duplicate spans. Each configuration delivered 84,000 verified spans
including warmup.

| Engine and queue | Verified spans/s | Admission p95 (ms) | CPU (s) | Peak RSS (MiB) |
| --- | ---: | ---: | ---: | ---: |
| Artemis 0.1.0, synced WAL | 14,246 | 2.549 | 0.168 | 38.9 |
| Alloy 1.21.3, file storage with fsync | 24,624 | 0.765 | 0.451 | 211.1 |
| Artemis 0.1.0, memory | 117,951 | 0.216 | 0.073 | 38.1 |

Table values are medians. The driver includes drain time in throughput and
admission retries in latency. The Artemis spool returned 29 retryable
backpressure responses across the five measured runs. CPU and peak RSS cover
the process lifetime, including startup, warmup and shutdown.

Both durable configurations use one exporter worker and a 64-request budget.
Artemis counts the frame in flight toward that budget. Alloy uses the exporter
queue's request limit. Tail sampling and exporter batching are disabled for
this comparison. The driver, sink and service shared a Linux ARM64 container
with two CPUs, 512 MiB of RAM, loopback networking, and a writable OverlayFS
layer on Colima's VM disk. The workload measures healthy forwarding with a
sequential producer. See [Alloy queue settings](https://grafana.com/docs/alloy/latest/reference/components/otelcol/otelcol.exporter.otlphttp/)
and [file storage](https://grafana.com/docs/alloy/latest/reference/components/otelcol/otelcol.storage.file/).

The [benchmark driver](../../benchmarks/trace_agent_comparison.py) accepts paths
to the release agent and Alloy binaries and emits JSON Lines. Use the Python
dependencies in `tests/compatibility/requirements-traces.txt`. The measured
Alloy image is
`grafana/alloy:v1.21.3@sha256:8ab871206bd2d8f89277f53abffee5f452a293980788d52f85fa183a87a505a4`.
Raw latencies, binary hashes and test logs are under
`artifacts/agent-trace-spool`.

## Grouped WAL sync comparison

The trace agent now syncs export completions together, including with a new
admission or sampling decision. OTLP success still waits for the admission to
reach disk. The existing on-disk format is unchanged. Tests cover replay of
completed frames whose local acknowledgement was still pending, recovery after
disk exhaustion, a stalled export while an earlier acknowledgement is synced,
and replay in both directions between the two agent builds.

Both macOS ARM64 and Colima Linux ARM64 passed 143 Rust tests and the
workspace integration suites. The Colima release passed the SDK HTTP/gRPC
drill through the TLS gateway.

The comparison reran the original workload with both Artemis release binaries
and Alloy 1.21.3. Each process used a fresh directory on the same Docker
volume backed by ext4. The container used two CPUs and 512 MiB of RAM on
Colima ARM64, Linux 6.8.0-117-generic, and an Apple M5 host with 24 GiB of RAM
and internal SSD storage. Both Artemis builds used Rust 1.99.1 and the same
dependency lockfile.

| Engine and queue | Verified spans/s | Admission p95 (ms) | CPU (s) | Peak RSS (MiB) |
| --- | ---: | ---: | ---: | ---: |
| Artemis, grouped WAL sync | 43,959 | 0.438 | 0.144 | 44.7 |
| Artemis, individual WAL sync | 27,480 | 0.665 | 0.175 | 42.8 |
| Alloy 1.21.3, file storage with fsync | 22,781 | 0.860 | 0.443 | 211.3 |
| Artemis, memory | 122,061 | 0.218 | 0.072 | 40.6 |

Five runs per configuration delivered 84,000 verified spans including warmup.
Grouped Artemis recorded 1,051 WAL syncs per run. The earlier path did one
sync for each of the 1,050 admissions and one for each export completion.
Neither count includes checkpoint I/O. The earlier Artemis build returned
three retryable responses across five measured runs. The other configurations
returned none. This workload uses one sequential producer and no tail sampler.

Pass `--baseline` with the earlier release binary and `--scratch` with a
writable directory on the benchmark volume when invoking the
[benchmark driver](../../benchmarks/trace_agent_comparison.py). Binary hashes,
raw observations, and environment and test logs are under
`artifacts/agent-trace-wal`.
