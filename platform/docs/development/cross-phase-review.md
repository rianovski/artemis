# Cross-phase requirement review

Reviewed 2026-11-17 against the owner's master prompt, SHA-256
`cd108f02f44340badf3a3db173b296a34a08409afb96b3bd862bdb4b9634e9c2`.
The [phase index](phase-deliverables.md) separately maps its 64 phase deliverables;
63 apply after the owner removed Hyper-V. This review covers the requirements
outside those deliverable lists. Evidence means implemented behavior with a
relevant executed check, a reviewed document for a documentation requirement,
or a recorded evaluation where the specification asks for evaluation.

The specification explicitly calls for incremental API/query compatibility and
profiling support, forbids a full PromQL claim before conformance, and prioritizes
a reliable single node before clustering. Completion of the stated phases does
not mean feature parity with every upstream version or certification of an
unspecified production environment. The limitations below remain product facts.

## Sections 1–5: goals, architecture and technology

| Requirement | Reviewed implementation and evidence |
| --- | --- |
| Rust collection, TSDB, traces, logs, continuous profiles and lightweight eBPF | Seven independently executable binaries in the current ARM64/AMD64 [release](release-20261115-result.json); four durable stores and real kernel captures, not placeholder backends. |
| Prometheus/OpenTelemetry standards and existing Grafana dashboards/data sources | Actual SDK/Prometheus input and Grafana backend frames for all four stores in [current CI evidence](ci-validation.md) and [histogram validation](phase-1-validation.md#otlp-histograms). No custom frontend. |
| Reduce CPU/RAM/storage/operational cost through measured improvements | Pinned Alloy/VictoriaMetrics/Tempo/Loki/Pyroscope comparisons in [BENCHMARKS.md](../../BENCHMARKS.md), paired trace WAL and range-assembly changes. Improvements and regressions have separate scopes; no universal superiority claim. |
| Modular agent-only, metrics-only, combined/full and single-node deployment; allow separate placement | Separate entrypoints/configs, Compose profiles and Kubernetes resources in [architecture](../../ARCHITECTURE.md) and [deployment](../../DEPLOYMENT.md). Placement across services does not imply replicated storage. |
| Docker first, Kubernetes and future Flatcar integration | Dated Docker checks precede native guests; restricted Kind deployment and current native Flatcar lifecycle tests. Colima provides Docker without Docker Desktop. |
| Testing, benchmarking, security and operational documentation | The phase index, this review, threat model, testing strategy, benchmark records and ten required top-level documents provide the evidence trail. |
| Rust/Tokio/Axum/Tonic, Prost/Serde, standard protocols, custom storage, TOML, tracing | [Workspace](../../Cargo.toml), locked crate graphs and working service paths. Tonic is used for gRPC; the shared journal is implemented in Rust. |
| Zstandard/LZ4 evaluation and dependency admission | [ADR 0007](../adr/0007-compressed-checkpoints.md) and five-process codec measurements; ADRs 0002/0004/0008/0009/0014 document purpose, alternatives, overhead, licenses and compatibility. Current dependency audit retains its dated maintenance exception. |
| Aya and/or libbpf-rs; Rust or C kernel programs | [ADR 0009](../adr/0009-ebpf-cpu-collector.md) evaluates both loaders and selects Aya with small C programs. Kernel execution and capability checks are recorded separately from that architectural evaluation. |
| Cargo unit/integration/property tests, Criterion/custom load generators, Git CI, Markdown docs | Rust/property/process suites, custom codec timing and service load generators. [ADR 0007](../adr/0007-compressed-checkpoints.md#benchmark-harness-review-2026-11-17) records the evaluated harness choice instead of adding Criterion. The [workflow](../../.github/workflows/ci.yml) was linted and its commands exercised locally. Hosted execution is unverified because there is no remote; a hosted run was not a separate requested deliverable. |
| No empty crates, premature clustering, unnecessary abstraction, custom wire protocols, Microsoft dependency, frontend rewrite or fabricated performance | Eleven functional workspace members share config/auth/protocol/storage only. Standard OTLP, remote write, Loki and pprof/Connect wire paths; external Grafana; no distributed storage or required Hyper-V. Preserved raw results include less favorable cases. |

## Section 6.1: telemetry agent

| Explicit requirements | Implementation and executed proof |
| --- | --- |
| Prometheus scraping; exposition format; relabeling; remote-write output | `telemetry/scraper.rs`, `prometheus.rs` and config relabel rules. Actual Prometheus comparisons cover value/timestamp, label actions/casing, classic histogram/summary components, transformation, retries and spool replay. [Phase 1](phase-1-validation.md), [processing result](agent-metric-processing-result.json). Remote-write export is the documented scrape-only v1 path. |
| OpenTelemetry metrics; OTLP export; filtering; aggregation; transformation; cardinality limits | Agent validates typed points, filters and applies rename/scale/request-local reduction before bounded admission. SDK HTTP/gRPC, exact scalar values and explicit-bound histograms are verified through TLS and storage. [Processing](../agent-metric-processing.md), [histogram evidence](phase-1-validation.md#otlp-histograms). Exponential histograms and cross-request reduction are not advertised. |
| File collection; journald; Kubernetes container logs; structured JSON; filtering; parsing; batching; OTLP log export | `log_tail`, `log_journal`, `log_kubernetes`, `log_cri`, `log_pipeline` and `log_spool`. File rotation/truncation, CRI reassembly, actual Kind discovery/namespace filtering, native journal cursor recovery and TLS readback are covered by [collection evidence](agent-collection-evidence/result.json), [log spool](agent-log-spool-result.json) and Phase 1. |
| OTLP HTTP/gRPC trace intake; OTLP export; trace filtering; tail/head sampling; resource processing | `trace_pipeline` and shared gRPC transport. SDK split traces, child-error/duration rules, cached late decisions, resource edits, atomic rejection and byte-identical retry are checked in [trace validation](agent-traces-validation.md). |
| Configurable pipelines/profiles; no collection by default | Optional metrics/logs/traces/profiles sections and explicit sources/targets. Current runtime probe confirms collection disabled by default. Configuration tests reject unknown/invalid/unbounded settings. |
| Runtime configuration reload | `runtime_config.rs` and Unix SIGHUP. The executed reload drill rejects invalid/restart-only edits and preserves metrics spool, log cursor and pending traces while applying processing rules. Listener/storage/credential changes intentionally require restart. [Reload contract](../../OPERATIONS.md#reload-agent-processing-rules). |
| Resource limits; backpressure; bounded memory; retries | Item/byte/request/series budgets plus process limits. Stalled downstream, queue full, cardinality, timeout and retry tests; [15 buffer-memory cases](../../benchmarks/results/phase1-buffer-memory-linux-arm64-20261116/README.md) independently verify 503 at capacity and every delivered point. |
| Persistent buffering where required | Optional synced metrics/log/trace journals with documented ACK boundaries. SIGKILL, torn-tail, ENOSPC, replay, exact payload/cursor and Flatcar reboot checks; memory-only mode remains explicitly lossy on crash. |
| Graceful shutdown; health endpoints; agent self metrics | Real process SIGTERM/SIGINT and deadline/drain checks; liveness/readiness transitions and exported/retried/dropped/buffered/recovered counters. Current [runtime and operations evidence](ci-validation.md). |

## Section 6.2: metrics database

| Explicit requirements | Implementation and executed proof |
| --- | --- |
| Remote write, query API, labels/series semantics, Grafana Prometheus datasource, incremental PromQL | Shared remote-write codec, metrics server/query engine and actual Prometheus/Grafana fixtures. Current corpus: 96 instant and 28 range expressions, join/ranking error cases and 12 additional SDK histogram queries. Label absence, staleness, typed values, time modifiers and tenant isolation are exercised. [API deviations](../../COMPATIBILITY.md), [current result](phase-1-validation.md#otlp-histograms). MetricsQL is explicitly optional and not implemented. |
| WAL; in-memory write buffer; immutable segments; time partitioning | Complete-batch validation followed by synced journal and in-memory publication; hour-partitioned checksummed immutable checkpoints. [Journal ADR](../adr/0006-single-node-journal-and-checkpoints.md), recovery/property tests and process/volume replacement. |
| Series and label indexing | Tenant catalogs/inverted postings; selector and index rebuild tests, including missing labels and retention. `services/artemis-metrics/tests/engine.rs` and `query.rs`. |
| Compression; compaction; retention; crash recovery | Bounded Zstandard/raw fallback, ordered checkpoint publication and durable retention floor. Migration, malformed compressed data, SIGKILL, torn tail, append/checkpoint ENOSPC and concurrent maintenance tests. [Phase 3](phase-3-services-validation.md). |
| Snapshotting and query caching | Offline verified checkpoint/WAL backup/restore for all stores. Tenant/path/parameter cache keys, bounded entries/bytes and generation invalidation; `cached_query_is_tenant_scoped_and_invalidated_by_writes_and_retention_generation` is in the passing suite. |
| Samples/s, active series, CPU/M samples, RAM/M active series, bytes/sample, write amplification, query latency, recovery and compaction cost | All 30 original paired service cases retain ingest/query/idle/recovery/maintenance records; 15 follow-up and 15 allocation cases are separate. [Series-memory normalization](series-memory-review.json) derives the requested unit from verified series/RSS; it is not a million-series capacity claim. [Full measurements](../../benchmarks/results/phase3-services-linux-arm64-20261105/README.md). |

## Sections 6.3–6.5: trace, log and profile stores

| Explicit requirements | Implementation and executed proof |
| --- | --- |
| Traces: HTTP/gRPC OTLP, trace-ID indexing, span storage/retrieval | Server and tenant engine preserve IDs, links, events, flags, attributes and nanoseconds through journal/replay. Official SDK, trace lookup and restart checks in [Phase 5](phase-5-progress.md), refreshed in [CI](ci-validation.md). |
| Traces: service graph, filters, retention, sampling, Grafana API | Same-tenant client/server pairing, typed filters/index policies, persisted retention and trace-consistent sampling. Grafana trace/search/metric frames, service map and 20 TraceQL metric reference cases. Sampling does not resample retained data on replay. |
| Traces: evaluate WAL, columnar/object storage, trace index, Bloom filters, compression, partitioning; selective configurable indexes | [ADR 0010](../adr/0010-trace-journal-and-selective-indexing.md) evaluates all seven choices. Local WAL, compressed hourly checkpoints and selective exact indexes are implemented; columnar/object/Bloom alternatives are evaluated, not falsely claimed as shipped. |
| Logs: push/OTLP/structured ingestion, label filters, LogQL API, Grafana Loki, retention, compression, tenancy | Loki JSON/Snappy and SDK HTTP/gRPC, structured fields and bounded parser/query pipeline. Current 19 log/12 metric reference queries, Grafana frames and isolation; retention/index replay, exact ties and disk/crash faults. [Phase 6](phase-6-progress.md), [CI](ci-validation.md). |
| Logs: evaluate append-only/time partitions/label indexes/Bloom/compression/object storage/query acceleration; avoid default high-cardinality indexing | [ADR 0011](../adr/0011-log-streams-and-indexes.md) evaluates each choice. Selective postings and bounded ordered merge are implemented; metadata/text remain outside default label indexes. |
| Profiles: pprof intake, storage, retrieval, ranges, comparisons, symbols, retention, Grafana | Real Go pprof, native/Connect upload and raw download, signed comparisons and embedded/ELF symbols. Current six reference cases/ten Grafana frames; exact retry, malformed input, retention, SIGKILL and ENOSPC. [Phase 7](phase-7-progress.md), [CI](ci-validation.md). |
| Profiles: CPU, allocation, heap, applicable goroutine/thread, off-CPU and eBPF incrementally | Go CPU/allocation/live-heap/goroutine/threadcreate fixtures plus real eBPF CPU/off-CPU pprof. Known main/shared-library functions and counts survive backend replay and agree with pprof/Pyroscope/Grafana. External debug symbols, kernel names and arbitrary managed/JIT unwinding remain outside the supported contract. |

## Section 6.6: eBPF

| Explicit requirements | Implementation and executed proof |
| --- | --- |
| CPU, off-CPU, process telemetry, network telemetry, TCP monitoring, DNS, container-aware attribution | Six C programs and Aya modes, all executed on current AMD64 Flatcar; Colima/Flatcar ARM64 evidence is separately dated. PID namespace/device/inode and exact cgroup selection exclude decoys. [Kernel matrix](../ebpf-kernel-compatibility.md), [current release](release-20261115-result.json). DNS is cleartext UDP; TCP covers outbound attempts; socket bytes cover the documented syscall paths. |
| Low overhead; efficient ring handling; aggregation; prefer kernel aggregation | CPU/off-CPU count maps and fixed per-CPU I/O counters avoid per-sample userspace traffic. Event rings and retained arrays are bounded with explicit loss counters. Thirty CPU cases and seven matched control/capture pairs for each later mode record workload/collector CPU, RSS and correctness. These observations do not establish zero overhead or a universal bound. |
| Kernel and BTF detection; graceful fallback | Unprivileged preflight, actual attachment errors, missing-BTF/capability tests and platform rejection. Unsupported capture fails explicitly without synthetic data or host-policy changes; optional collection leaves other agent pipelines available. |
| Minimum privileges; resource limits; configurable sampling | Separate helper, BPF/PERFMON attach, identity/capability drop, socket permissions and target lifetime checks. Frequency and off-CPU/TCP sampling controls; map/ring/event/time/concurrency ceilings. Cancellation, target exit, pressure and capability tests. |
| Evaluate Aya/libbpf-rs; no assumed Rust kernel advantage | ADR 0009 explains toolchain, native dependencies, safety/license/operational tradeoffs. Kernel work is not misreported as collector-process CPU; comparison scopes remain explicit. |

## Sections 7–10: interfaces, measurements, security and containers

All nine interface entries have an implemented and exercised route: Prometheus
exposition, remote write and query APIs; OTLP HTTP and gRPC metrics/logs/traces;
Loki push/query; Tempo; Pyroscope. Scope/resource data preserve OTel attributes;
Kubernetes records carry `k8s.*` metadata and logs retain trace correlation IDs.
[COMPATIBILITY.md](../../COMPATIBILITY.md) documents supported schemas, transports,
query subsets and deviations. Storage version/migration readers reject unknown
formats; the release rollback drill checks the supported generation pair. No
claim of arbitrary cross-version downgrade or full upstream conformance follows.

| Benchmark category | Direct record reviewed |
| --- | --- |
| Idle, ingest and query CPU | Phase 3 per-case `idle.json`, `ingest.json` and `query.json`, with observed CPU ticks and wall time; later trace/log/profile paired records. |
| Compaction CPU and memory | Phase 3 per-case `compact.json`: replay/checkpoint ticks/wall time and process peak RSS; upstream online merge has a different scope and is not used for an equivalence claim. |
| Profiling CPU | CPU and five later probe experiments: exact-work control/capture pairs, collector CPU and RSS; kernel work accounting limitations disclosed. |
| RSS and peak memory | Process samples, high-water marks and cgroup observations in the service/profiler experiments, plus current `smaps_rollup` queue measurements. |
| Heap allocation rate | Separate instrumented metrics experiment records allocation/deallocation/reallocation deltas and observation intervals. Native codec allocations are excluded and normal timings are kept separate. |
| Memory per active series / buffered event | [Normalized series observations](series-memory-review.json) and [current stalled-queue experiment](../../benchmarks/results/phase1-buffer-memory-linux-arm64-20261116/README.md). Fixed workload and denominator are retained; neither estimates universal event cost or maximum capacity. |
| Ingestion rate, compression ratio, amplification, disk use and recovery | Verified input counts/bytes, measured service phase times, codec raw/compressed bytes, process write counters, logical/allocated files and post-SIGKILL readback. Controller/replay and native-ACK/durable-marker scopes remain separate. |
| P50/P95/P99; P99.9 where appropriate | Raw request/epoch/query latencies and nearest-rank summaries. Short samples do not support a P99.9 claim; the specification makes that percentile conditional. |
| Crash/durability/backpressure/retries/disk-full/network recovery | Backend process/volume fault tests, three agent spools, blocked/retrying exporters and four-backend Kubernetes outage drills with explicit accepted-data readback. |

Benchmark manifests record datasets/seeds or payload hashes, hardware/core/RAM,
OS/kernel, compiler/lockfile/image identities, workload/configuration and raw
observations. Seven frozen source archives were rehashed against every listed
member during this audit. Original metadata gaps (including the oldest metrics
baseline's Python version/physical storage identification) remain disclosed;
they are not filled with guessed historical values. The storage layer for that
run is recorded as a Colima ext4 virtual disk. The current memory experiment also
records the physical SSD. Every claimed optimization refers to its measured
source generation, not all subsequent code or all production workloads.

Security requirements are individually reviewed in the [threat model](../security/threat-model.md):
TLS, authentication, authorization, tenant isolation, input/request/rate limits,
secure configuration, secret integration, dependency audit, hardened containers,
least privilege and audit logging. Its eBPF section covers minimal capabilities,
feature detection, privilege drop and safe failure. Invalid trust/hostname tests
confirm exports do not disable TLS verification. The current RustSec result has
zero vulnerability advisories and one explicit maintenance exception. Image scan
results apply to recorded digests/database only; they do not certify newer images.

Dockerfiles, Compose, development/test/benchmark containers, persistent volumes,
health and resource limits have build/runtime evidence. Current distroless probes
use the binary's health command and inspect the actual UID/configured limits;
no shell is assumed in the runtime. [CI validation](ci-validation.md) and
[Flatcar validation](phase-9-progress.md) distinguish local commands, native
execution and hosted CI. Kubernetes is optional for initial development.

## Sections 11–15: phases, engineering rules and documentation

The [63 applicable phase rows](phase-deliverables.md) cover the numbered
methodology. The workspace pins stable Rust, forbids application unsafe Rust,
uses structured logs/typed errors and bounded channels/permits, and has passing
format/Clippy/unit/API/property/process checks. Reviewed internal assertions are
behind validation or closed enum/index invariants; malformed requests and corrupt
storage have rejection tests. This is not a formal proof of panic freedom.
Core serialization/storage paths have property tests. Performance changes have
recorded before/after measurements, including adverse upstream comparisons.

The current architecture, source organization and fourteen ADRs implement the
requested modular foundation and explain dependency/storage/protocol choices.
The dated records show incremental implementation and Docker testing before
native deployment. There are no placeholder services or custom frontend.
`README.md`, `ARCHITECTURE.md`, `DEVELOPMENT.md`, `CONTRIBUTING.md`, `SECURITY.md`,
`DEPLOYMENT.md`, `BENCHMARKS.md`, `COMPATIBILITY.md`, `OPERATIONS.md` and
`TROUBLESHOOTING.md` are maintained. The initial architecture/risks/roadmap,
repository plan, Docker strategy and benchmark strategy are retained in those
documents and the Phase 0 record.

## Closure boundary

The review supports delivery of phases 0–9 and their applicable cross-phase
contracts. There is no identified required implementation or local validation
item left open in this reviewed scope. Broader query/type coverage, additional
kernels, remote object storage, replication, publisher signing and independent
penetration testing are not claimed. Hosted CI needs a remote, and an actual
production rollout needs its chosen CNI/trust/secrets/capacity/recovery acceptance;
these are clearly separated from the delivered local development work.
