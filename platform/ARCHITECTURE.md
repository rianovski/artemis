# Architecture

The agent, gateway and metrics, traces, logs and profile backends have locally
verified protocol and storage subsets. Six eBPF modes have kernel, lifecycle,
resource and scheduled-agent evidence. The [completion audit](docs/development/completion-audit.md)
records their limits and the remaining production gates.

## Data flow

```text
Applications / hosts / Kubernetes / databases / network sources
                           |
                           v
                artemis-agent (opt-in pipelines)
             scrape / receive -> validate -> filter
                   -> bounded batch -> export
                           |
                           v
              artemis-gateway (OTLP and remote write)
       authenticate -> authorize tenant -> limit -> route
                           |
          +----------------+----------------+       pprof clients
          v                v                v                v
    artemis-metrics   artemis-traces    artemis-logs   artemis-profiles
     WAL + TSDB        span storage      log chunks     profile storage
          |                |                |                |
          +----------------+----------------+----------------+
                           |
                  Existing Grafana instance
```

The metrics, traces and logs backends receive the configured gateway routes.
The profiles backend accepts pprof directly. Each backend has an independently
tested datasource API for an external Grafana instance. See the
[compatibility ledger](COMPATIBILITY.md).

## Implemented boundary

`artemis-config` owns configuration types, a 64 KiB input limit, strict field
validation, literal bind addresses, and shutdown deadline bounds. Unknown fields
fail startup. Parsing failures do not echo configuration values.

`artemis-agent` owns process lifecycle, structured JSON logs, a two-worker Tokio
runtime, HTTP routing, and a bounded-duration readiness probe. `/healthz` returns
process liveness. `/readyz` returns 503 until initialization completes and whenever
the shared state enters draining; the listener stops accepting as graceful shutdown
begins. A signal handler is installed before readiness is enabled. SIGTERM and
SIGINT trigger draining, and the configured deadline bounds the wait for connections.

An opt-in metrics pipeline validates/filters gauges, sums and explicit-bound
histograms, reserves channel
slots and encoded-byte permits, enforces active-series count/key-byte limits, batches
by size/time, and exports OTLP/HTTP. Scrape and HTTP receive share inflight budgets.
Readiness reflects admission, worker, queue, and last-export state. Metrics use a
memory queue with an optional durable spool. On Unix, `SIGHUP` validates and
publishes one configuration snapshot for the three telemetry pipelines. Metrics
and traces read it at admission, and log readers take it at the start of a poll.
The agent retains its queues and cursors. The separate metrics backend has durable storage and
authenticated read/write APIs with explicit gateway backend credentials. See
[ADR 0004](docs/adr/0004-metrics-agent-pipeline.md) for acknowledgement and loss semantics.

`artemis-metrics` validates a complete batch, fsyncs its journal, publishes the
tenant-scoped catalog/inverted index and only then acknowledges remote write.
Checkpoints partition records by hour and atomically replace covered WAL;
retention persists its floor and rebuilds/removes index entries. Bounded query
plans prefetch series and evaluate a documented PromQL subset. Private directory
ownership, single-writer locking and checksum failures fail closed. See the
[metrics API](docs/metrics-api.md) and [Phase 3 evidence](docs/development/phase-3-progress.md).

## Component boundaries

- Agent: Prometheus scraping/relabeling and scrape-only remote write; OTLP
  HTTP/gRPC metrics and traces; file/JSON/CRI/journald logs; filtering,
  transformations, request-local metric aggregation and head/tail trace sampling.
  Each pipeline is opt-in, bounded and has its documented durable spool option.
  Profile and event pipelines schedule the separate eBPF collector.
- Gateway: TLS ingress, credential-derived routing and authorization, tenant rate
  and byte limits, per-signal queues, bounded retries and audit events. Its
  buffers are volatile. Backend credentials are separate from client credentials.
- Traces: synced span journal, trace-ID/selective attribute indexes, compressed
  hourly checkpoints, retention/sampling, typed TraceQL subset and service graphs.
- Logs: synced structured records, selective label indexes, compressed hourly
  checkpoints, retention and the tested Loki/LogQL query subset.
- Profiles: pprof CPU/memory/goroutine/thread/off-CPU storage, ranges/comparisons,
  embedded symbols and the tested Pyroscope API. The collector resolves selected
  executable/shared-library ELF symbols before publishing pprof.
- eBPF: isolated Aya userspace with small C kernel programs for CPU, off-CPU,
  process lifecycle, outbound TCP, socket I/O and UDP DNS. Attachment requires
  explicit capabilities; the collector drops them before capture. Namespace,
  cgroup and lifetime checks preserve process attribution. See [ADR 0009](docs/adr/0009-ebpf-cpu-collector.md).

Services run independently. Shared crates contain configuration, authentication,
standard protocol codecs/validation and the checksummed storage journal.
Prost uses upstream generated telemetry messages; Tonic provides the implemented
OTLP gRPC paths. No global service runtime or distributed consensus layer is
required. [COMPATIBILITY.md](COMPATIBILITY.md) lists supported interfaces and
deviations, including unsupported metric kinds and query expressions.

## Correctness and reliability contracts

Before adding ingestion, specify what a successful response guarantees: buffered,
queued persistently, or committed to a recoverable WAL. Never silently translate
queue admission into a durability guarantee. Retries need finite budgets, jitter,
status-specific policies, and documented duplicate behavior.

All pipeline queues require both item and byte budgets. Cardinality limits must
bound indexed label sets, not merely individual request sizes. Overload behavior
must be visible through errors and self-observability; silent loss is unacceptable.
Storage needs checksums, versioned records, recovery tests, corruption detection,
retention boundary tests, and disk-full handling before being described as durable.

## Architectural risks

| Risk | Initial control and required evidence |
| --- | --- |
| Protocol/query semantics differ subtly | Golden fixtures and upstream-client compatibility tests per advertised subset; unsupported syntax returns errors |
| Rust rewrite fails to reduce resource use | Release-mode benchmarks against versioned Go baselines on the same hardware and workload |
| Series or label explosion exhausts memory | Per-tenant cardinality and byte budgets; adversarial workload tests |
| Backpressure becomes silent loss or deadlock | Bounded queues, explicit overload response, stalled downstream and retry tests |
| Crash or partial write loses acknowledged samples | WAL ordering and fsync contract, abrupt-kill/replay and torn-record tests |
| Compaction competes with reads/ingestion | Bounded maintenance concurrency; mixed-load CPU, memory, and tail latency measurements |
| Tenant identity is spoofed or leaked | Derive identity from credentials; isolate keys, storage paths, caches, and queries |
| Profile/kernel privileges expand attack surface | Optional collectors, minimal capabilities, compatibility probes, opt-in execution |
| Components become tightly coupled | Independent binaries/configs, explicit wire APIs, no early global runtime abstraction |
| CI passes on macOS but fails in Linux containers | Docker test/runtime smoke checks on both amd64 and arm64 before release |

## Deployment evolution

Docker Compose remains the development workflow. The restricted Kubernetes
profile deploys the six services with separate persistent backend volumes and
network policies. Native Flatcar bundles support ARM64 and AMD64 with systemd,
resource limits and stopped-service upgrade/rollback; Docker units are also
available. Multi-node placement does not add distributed storage replication.
Clustering and object-store tiers remain later architectural work.

See [ADR 0001](docs/adr/0001-incremental-workspace.md),
[ADR 0002](docs/adr/0002-rust-runtime-and-dependencies.md), and
[ADR 0003](docs/adr/0003-docker-and-security-boundary.md).
