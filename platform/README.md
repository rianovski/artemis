# artemis

Artemis is an incremental Rust observability platform. It collects, routes,
stores, and queries telemetry while existing Grafana installations provide dashboards,
Explore, and alerting.

The [phase 0–9 delivery report](docs/development/final-report.md) records the
63 applicable deliverables, local validation, measured improvements and remaining
compatibility/deployment boundaries. Hyper-V is not required.

**Current implementation includes the agent, gateway, metrics, trace, log and profile backends, and Linux eBPF diagnostics.**
`artemis-agent` can scrape a documented Prometheus text subset and receive/export
binary OTLP gauge, sum and explicit-bound histogram metrics. Metrics intake supports
HTTP and optional gRPC; export uses HTTP. It supports exact filters, bounded batching,
cardinality/byte budgets, finite retries, self metrics, readiness, and shutdown drain.
Scrape targets can relabel samples and forward them via Prometheus remote write.
Metrics rules can rename and scale values or aggregate across selected labels
within each request or scrape. See [metric processing](docs/agent-metric-processing.md).
The agent can also collect configured text, JSON and CRI files and follow a
selected journald service on Linux. It exports logs over OTLP/HTTP. The default
config collects nothing. Metrics ingress HTTP 200 acknowledges admission to the
memory queue by default. Set `metrics.spool_dir` to require a synced journal
commit before acknowledgement. See [metrics spool operation](OPERATIONS.md#metrics-spool).
The opt-in trace pipeline receives OTLP/HTTP and OTLP/gRPC and forwards sampled
spans over OTLP/HTTP. See the [trace configuration](configs/agent.traces.toml).

`artemis-gateway` adds TLS, bearer authentication, credential-derived tenant routing,
per-tenant rate/inflight/queue/byte limits, bounded retries, audit logs, and a separate
admin listener. It returns downstream responses rather than acknowledging volatile
queue admission. See [gateway design](docs/adr/0005-authenticated-tenant-gateway.md).

`artemis-metrics` adds authenticated remote-write v1 and OTLP gauge/cumulative-sum/cumulative-histogram ingestion, an fsynced WAL,
tenant indexes, time-partitioned checkpoints/retention, and basic Prometheus-style
query/label/series/metadata APIs. Its implemented PromQL subset and limits are in
[metrics API documentation](docs/metrics-api.md). Linux process tests cover SIGKILL,
torn tails and actual disk exhaustion. Real Prometheus reference queries and
Grafana datasource/backend frames pass for the documented subset. Query caching
and Zstandard checkpoints are implemented. Recorded validation includes
concurrent maintenance/restart checks and 60 service benchmark/profiling
cases. Results and remaining requirements are tracked in
[the progress record](docs/development/phase-3-progress.md).

`artemis-profiler` captures CPU stacks, blocked off-CPU stacks, process lifecycle
events, outbound TCP attempts, TCP/UDP socket I/O totals and UDP DNS latency. It supports PID
namespace attribution and drops privileges after attachment. Lifecycle, TCP and
socket I/O and DNS modes also support exact cgroup v2 scope. See the
[kernel compatibility matrix](docs/ebpf-kernel-compatibility.md).
The agent can schedule those four event captures and export structured
records through its OTLP logs pipeline. [eBPF event configuration](OPERATIONS.md#ebpf-event-logs).

`artemis-traces` adds OTLP/HTTP and OTLP/gRPC writes, durable span storage,
tenant-scoped trace lookup and attribute filters, retention, sampling, and
optional Prometheus metrics for Grafana Service Map. See the [traces API](docs/traces-api.md).

`artemis-logs` adds Loki push and OTLP ingest, durable tenant-scoped log streams,
retention, and a bounded LogQL query subset. See the [logs API](docs/logs-api.md).

`artemis-profiles` ingests CPU, allocation and heap pprof, stores it durably by
tenant and serves downloads, stack aggregation, comparisons and Pyroscope
Connect queries. See the [profiles API](docs/profiles-api.md).

The Kubernetes profile runs the gateway, agent and four durable backends. The
local validation covers network policy, recovery, throttling and image scans.
See [deployment instructions](deploy/kubernetes/README.md) and
[Phase 8 evidence](docs/development/phase-8-progress.md).

Linux ARM64 and AMD64 bundles include the services and eBPF profiler. The Flatcar
profile supports native and Docker units under systemd. See the
[Flatcar runbook](deploy/flatcar/README.md) and
[Phase 9 evidence](docs/development/phase-9-progress.md).

## Run with Docker

Requirements: Docker Engine with the Compose plugin and a working Linux container
runtime. On macOS, use Docker CLI with Colima; see the
[setup instructions](DEVELOPMENT.md#macos-with-colima). Run from the repository root:

```sh
make docker-test
make metrics-test
make gateway-test
make tsdb-test
make traces-test
make logs-test
make up
curl --fail http://127.0.0.1:8080/healthz
curl --fail http://127.0.0.1:8080/readyz
make down
```

Compose builds a runtime image, publishes port 8080 on host loopback, and waits for
the built-in readiness probe. The runtime uses UID/GID 65532, a read-only root
filesystem, no Linux capabilities, and CPU, memory, and process limits. It serves
plaintext health endpoints for local development; it is not a production deployment.

`make metrics-test` runs a separate isolated stack with a scrape source, Artemis,
OpenTelemetry Python SDK 1.45.2, and Collector 0.164.0. It verifies values, timestamps,
labels, resource/scope preservation, filtering, gzip limits, and rejected payloads,
then removes its containers/network.

For a native metrics pipeline, provide a local OTLP receiver on port 4318 and a
supported scrape target on port 9100, then run:

```sh
cargo run --locked -p artemis-agent -- --config configs/agent.metrics.toml
```

See [supported formats and deviations](COMPATIBILITY.md) and
[pipeline contracts and limits](docs/adr/0004-metrics-agent-pipeline.md).

## Native development fallback

Requirements: rustup, the pinned Rust 1.99.1 toolchain, Python 3.10+, and Make.

```sh
export PATH="$HOME/.cargo/bin:$PATH"
make check
make test
make run
```

The native configuration binds `127.0.0.1:8080`. Stop with Ctrl-C or SIGTERM.

```sh
cargo run --locked -p artemis-agent -- --check-config
cargo run --locked -p artemis-agent -- --healthcheck
```

## Repository

```text
crates/artemis-config/        bounded TOML loading and configuration validation
crates/artemis-auth/          shared bearer verification and backend access roles
services/artemis-agent/      metrics pipeline, HTTP service, CLI, lifecycle, tests
services/artemis-gateway/    authenticated tenant routing, quotas, retry, admin API
services/artemis-metrics/    durable metrics engine, tenant index and bounded query API
services/artemis-traces/     durable spans, selective indexes and Tempo-compatible queries
services/artemis-logs/       structured streams, parsers and Loki-compatible queries
services/artemis-profiles/   pprof storage, comparisons and Pyroscope-compatible queries
services/artemis-profiler/   Linux eBPF loaders and diagnostic capture
eBPF/                        kernel CPU, scheduler, process and network programs
crates/artemis-protocol/     shared bounded HTTP/protobuf/compression helpers
crates/artemis-storage/      shared WAL/checkpoint primitive for durable stores and spools
configs/                     native and container development configurations
deploy/docker/               development, test, benchmark, and runtime image targets
deploy/compose/              local runtime and opt-in tooling profiles
tests/integration/           binary, real HTTP, probe, and signal smoke tests
tests/compatibility/         pinned upstream SDK/Collector interoperability stack
benchmarks/                  environment capture and release ingestion baseline
docs/adr/                    architecture and dependency decisions
docs/development/            roadmap, testing strategy, validation evidence
.github/workflows/           container checks and dependency audit
```

Additional crates and services will be created when they have working behavior.
There is no custom visualization frontend and no empty telemetry backend scaffolding.

## Documentation

- [Architecture and risks](ARCHITECTURE.md)
- [Implementation roadmap](docs/development/roadmap.md)
- [Development](DEVELOPMENT.md) and [contribution rules](CONTRIBUTING.md)
- [Deployment](DEPLOYMENT.md) and [operations](OPERATIONS.md)
- [Compatibility](COMPATIBILITY.md)
- [Benchmark methodology](BENCHMARKS.md)
- [Security](SECURITY.md) and [threat model](docs/security/threat-model.md)
- [Troubleshooting](TROUBLESHOOTING.md)
- [Phase 1 validation](docs/development/phase-1-validation.md)
- [Phase 2 validation](docs/development/phase-2-validation.md)
- [Full-project completion audit](docs/development/completion-audit.md)
- [Phase 3 validation and remaining requirements](docs/development/phase-3-progress.md)
- [Phase 5 trace validation and remaining requirements](docs/development/phase-5-progress.md)
- [Trace service benchmark results](benchmarks/results/phase5-traces-linux-arm64-20261109/README.md)
- [Phase 6 log service validation](docs/development/phase-6-progress.md)
- [Log service benchmark results](benchmarks/results/phase6-logs-linux-arm64-20261109/README.md)
- [Phase 7 profiles service validation](docs/development/phase-7-progress.md)
- [Profile service benchmark results](benchmarks/results/phase7-profiles-linux-arm64-20261109/README.md)
- [Metrics service benchmark results](benchmarks/results/phase3-services-linux-arm64-20261105/README.md)
- [Phase 0 validation history](docs/development/validation.md)
- [Changelog](CHANGELOG.md)

The local phase and cross-phase evidence review is complete; the final report
keeps unsupported features and production rollout acceptance explicit.
Artemis is proprietary: see [LICENSE](LICENSE). Third-party code keeps its own license.
The C eBPF probes use [BSD-2-Clause](eBPF/cpu/LICENSE).
