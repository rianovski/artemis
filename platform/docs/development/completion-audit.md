# Full-project completion audit

Final review: 2026-11-17. The [phase index](phase-deliverables.md) accounts for
all 63 applicable deliverables, and the [cross-phase review](cross-phase-review.md)
connects the remaining requirements to implementation, executed checks or
explicitly requested architectural evaluations. The reviewed phase scope is
complete. The [final report](final-report.md) records the delivered state,
measurements and remaining product/deployment boundaries.

Objective: finish every phase in the user-supplied Artemis specification, then issue
the final report. Incremental milestones are implementation order, not a reduction
of the requested end state. Completion requires direct evidence for each applicable
requirement; a directory, green unrelated test, or deployment manifest alone is not
proof. No phase is declared production ready by this tracker.

The owner removed Hyper-V validation from the completion criteria on 2026-11-11
and prioritized Grafana-stack workflows, efficiency and measurable improvements.

The November 15–16 [release refresh](phase-9-progress.md#refreshed-release-validation-november-1516)
passed current ARM64 and AMD64 Flatcar upgrade/rollback, typed histogram spool
replay, TLS, resource limits, backend restart and guest reboot. All six current
AMD64 probe modes also executed. The [threat model](../security/threat-model.md)
now reviews the implemented boundaries rather than the obsolete Phase 1 state.

The specification explicitly permits incremental protocol/query and profiler
coverage. Unsupported PromQL/LogQL/OTLP variants, external debug symbols and
additional kernel versions remain visible limitations; they must not silently
turn into a requirement to reproduce every upstream feature. Container-aware
process attribution already has PID-namespace/cgroup evidence. Kubernetes API
metadata enrichment is a further capability, not the only proof of that
requirement. The cross-phase review traces each required deliverable and
benchmark category to its actual evidence; no phase count alone closes it.

The [CI coverage audit](ci-validation.md) fixed the obsolete distroless shell
probe and added the missing backend/operations jobs. Current local runtime,
TLS/file-log/restore and Tempo/Loki/Pyroscope checks passed. Hosted workflow
execution is still unverified because no remote is configured. This evidence
does not replace the environment-specific deployment and kernel gates.

| Phase | Required deliverables | Current authoritative evidence / remaining work |
| --- | --- | --- |
| 0 | Architecture, repository, ADRs, development/Docker setup, standards, test/benchmark strategy | Local foundation and Linux arm64 checks in validation.md; hosted CI/amd64 are not inferred |
| 1 | Agent binary, Prometheus scraper, OTLP metrics receive/export, config/filter, bounded batches, health, Docker | [Local validation](phase-1-validation.md) covers the documented gauge/sum/histogram subset. The [gRPC SDK drill](phase-1-validation.md#metrics-otlp-grpc-validation) verifies shared ingress and durable replay through the TLS gateway. A paired Alloy run verified 16,300,000 forwarded points. The optional [metrics spool](agent-metrics-spool-validation.md) passed crash, ENOSPC, Prometheus replay and Flatcar reboot tests. The optional [log spool](agent-log-spool-result.json) passed crash and disk-full recovery, file rotation, CRI fragment recovery and journald replay across a Flatcar reboot. Broader agent requirements remain tracked below. |
| 2 | Routing, authentication, rate limiting, backpressure, buffers, retries, integration tests | Local Linux arm64 gate passed: phase-2-validation.md; actual SDK -> two independent Collectors, 11 gateway tests plus process deadline/redaction checks |
| 3 | Remote write, WAL, memtable, persistent storage/index, basic query API, Grafana datasource, crash recovery | [Local milestone verified for documented subset](phase-3-services-validation.md). Prometheus/Grafana/SDK, SIGKILL/ENOSPC/volume recovery, concurrent tenants/maintenance/restart, 60 service benchmark/profiling cases, and a paired [PromQL counter query](phase-3-services-validation.md#counter-queries) comparison. Broader PromQL and capacity remain tracked. |
| 4 | Real eBPF program/userspace collector, CPU profiling, process attribution, benchmarks/kernel compatibility | [Six probes](../ebpf-kernel-compatibility.md) exercised on Colima ARM64 and Flatcar ARM64 and AMD64, with paired Colima measurements. The agent schedules CPU and off-CPU pprof and [four event probes](phase-4-progress.md#scheduled-event-telemetry) through restricted Unix sockets. Additional kernel coverage, orchestration metadata and sustained workload characterization remain open. |
| 5 | OTLP HTTP/gRPC traces, durable spans, retrieval, Grafana compatibility, benchmarks | [Local service and benchmark gates verified](phase-5-progress.md) for the documented subset. SDK, gateway, Grafana, retention, sampling, search, graph, crash/ENOSPC recovery and 30 paired Tempo cases with 427,520 recovered span observations. The [agent trace spool](agent-traces-validation.md#persistent-trace-spool) passed tail sampling, replay and disk-full recovery. [Grouped WAL syncs](agent-traces-validation.md#grouped-wal-sync-comparison) increased verified forwarding throughput by 60% in a paired durable workload. |
| 6 | Log ingestion/structured storage/filtering/query, Grafana compatibility | [Local service and benchmark gates verified](phase-6-progress.md) for the documented subset. Loki JSON/Snappy and SDK HTTP/gRPC, 31 Loki reference queries including `json`, `logfmt`, `regexp` and log-derived metrics, six Grafana frame checks, SIGKILL/ENOSPC/volume recovery and 30 paired Loki cases with 217,600 recovered event observations. Broader LogQL operators and stages remain open. |
| 7 | pprof CPU/memory ingestion, storage/retrieval, symbolization, Grafana compatibility | [Local service and benchmark gates verified](phase-7-progress.md) for CPU, allocation and live-heap pprof, raw retrieval, ranges, comparisons and embedded symbols. Pyroscope query/diff, six Grafana frames, Linux SIGKILL/ENOSPC and 30 paired benchmark cases passed. Real eBPF CPU and off-CPU profiles pass raw retrieval, WAL replay and stack queries. Broader profiler coverage remains tracked below. |
| 8 | Security review, load/failure tests, backup/restore, Kubernetes, operational docs | [Local gates verified](phase-8-progress.md) for TLS and connection admission, restricted Kubernetes and policy enforcement, all four backend restores and disk faults, 2,560 verified writes in the original load run, and the Linux arm64 image and RustSec reviews. Three [four-backend outage runs](phase-8-progress.md#mixed-signal-backend-outage-drill) verified 12,288 writes. The last two tested separate gateway queues per tenant and signal, with lower healthy-route p95 in seven of eight comparisons against the baseline and one trace latency spike. Target production topology, load and trust configuration remain deployment gates. |
| 9 | Native Linux binaries, container profiles, system services/resource controls, install/upgrade docs | [Local gates verified](phase-9-progress.md) on ARM64 and AMD64 Flatcar QEMU with native units, TLS and reboot, plus ARM64 Docker units and four-backend upgrade/rollback. All six probes executed in the AMD64 guest kernel. |

## Cross-phase requirements preserved from the specification

- Agent metrics: scrape/exposition including [classic histogram and summary
  components](phase-1-validation.md#classic-histogram-and-summary-scraping), bounded metric relabeling, scrape-only
  remote-write 1.0, OTLP HTTP/gRPC receive including [explicit-bound histograms](phase-1-validation.md#otlp-histograms), OTLP/HTTP export, filtering, cardinality and optional
  durable metrics admission with restart replay. [Metric rules](../agent-metric-processing.md)
  rename and scale points and aggregate selected labels within one request or
  scrape. [Hashmod, labelmap and equality relabeling](phase-1-validation.md#additional-scrape-relabel-actions)
  passed direct Prometheus comparison and spool recovery, along with simple Unicode
  case conversion and dynamic replacement target names. Temporary reserved labels,
  UTF-8 label names, exponential histograms, OTLP summaries and cross-request aggregation remain open. File logs
  support text and structured JSON, filters, bounded batches and OTLP/HTTP
  export through the TLS gateway. Explicit Kubernetes CRI paths support
  timestamped stdout/stderr and bounded partial records. The optional
  [log spool](agent-log-spool-result.json) saves file positions, CRI fragments,
  journald cursors and one pending OTLP batch per source. The Linux
  [node log DaemonSet](phase-1-validation.md#kubernetes-node-log-validation)
  discovers CRI files, enriches records with kubelet path metadata, and passed
  Kind namespace filtering, container restart and gateway outage replay.
  The [trace agent](agent-traces-validation.md) has SDK HTTP and
  gRPC intake, OTLP/HTTP export, filtering, resource processing, and head/tail
  sampling with bounded local decisions. The optional trace spool preserves
  pending spans, cached decisions and the export queue across restarts. Unix
  [agent reload](../../OPERATIONS.md#reload-agent-processing-rules)
  applies metrics, log and trace processing rules on `SIGHUP` while keeping
  spool entries, log cursors and pending spans. Common requirements include
  configurable profiles and pipelines, limits, backpressure, retries, persistent
  buffering, graceful lifecycle, health and self-observability.
- Gateway/security: authentication/authorization, credential-derived tenant isolation,
  TLS/verified exports, request/rate/resource budgets, buffering/compression/routing,
  secure configuration/secret integration, auditing, hardened least-privilege
  containers, dependency and image review. Public deployment is gated on those
  controls and their tests.
- Metrics: standard remote-write/query/labels/series interfaces, an explicitly tested
  query-language subset with no full-PromQL claim before conformance, WAL recovery,
  memtable/segments/time partitions, series/label indexes, compression, compaction,
  retention, snapshots and query cache. [Classic histogram quantiles and `group`](phase-3-services-validation.md#classic-histogram-quantiles)
  have Prometheus comparisons and Grafana frame evidence, as do [vector joins,
  comparisons, and set operators](phase-3-services-validation.md#promql-vector-matching).
  Selector offset and @ modifiers have [27 reference comparisons](phase-3-services-validation.md#selector-time-modifiers).
  [Ranking aggregations](phase-3-services-validation.md#ranking-aggregations) passed 19 reference expressions and Grafana frames.
  [Cumulative OTLP histograms](phase-1-validation.md#otlp-histograms) pass SDK,
  TLS gateway, agent/backend recovery and Grafana checks, with twelve Prometheus
  reference queries. Native histograms, subqueries and broader functions remain open.
  MetricsQL remains an optional extension.
- Traces: OTLP HTTP/gRPC, trace IDs/spans, retrieval, filtering/sampling/retention,
  service graphs, configurable indexing, and [typed TraceQL and tag discovery](phase-5-progress.md#traceql-search-and-tag-discovery)
  through Grafana, plus [eight TraceQL metric functions](phase-5-progress.md#traceql-metrics)
  with typed grouping and trace exemplars. [Grafana Service Map](phase-5-progress.md#grafana-service-map)
  uses tenant-scoped request and error counters and latency histograms. Broader TraceQL
  remains open. [ADR 0010](../adr/0010-trace-journal-and-selective-indexing.md)
  evaluates all seven storage choices named in the trace specification. It records
  the local WAL, selective trace indexes, compressed hourly checkpoints and the
  tradeoffs for columnar storage, object storage and Bloom filters.
- Logs: push/OTLP/JSON, labels/filters, tested LogQL/Loki subset, retention,
  compression and multi-tenancy. [ADR 0011](../adr/0011-log-streams-and-indexes.md)
  evaluates the seven storage choices in the log specification. It records the
  append-only WAL, compressed hourly checkpoints, selective label indexes and
  bounded query merge, plus the tradeoffs for Bloom filters and object storage.
- Profiles: pprof, CPU/memory-first storage/retrieval/ranges/comparison/symbolization,
  retention and Grafana datasource evidence. eBPF CPU and off-CPU carry thread
  identity in pprof samples. [Shared ELF symbolization](phase-7-progress.md#shared-library-symbols)
  passed CPU and off-CPU checks with Grafana, Pyroscope and pprof. [Go goroutine
  and thread creation profiles](phase-7-progress.md#go-goroutine-and-thread-creation-snapshots)
  passed compatibility and recovery checks. External debug symbols, kernel
  symbols and live OS-thread stack snapshots remain open.
- eBPF: [CPU, blocked off-CPU, process lifecycle, outbound TCP, socket I/O and UDP DNS capture](../ebpf-kernel-compatibility.md)
  have kernel and benchmark evidence. Lifecycle and TCP tests exercise bounded
  loss accounting and PID or cgroup scoping. Network byte totals cover socket
  calls. UDP DNS tests cover correlation, ambiguity and pressure. All six probes
  support scheduled agent collection and independent collector privileges. The
  four event modes use the durable log spool and the OTLP/TLS path. Further
  kernel checks and orchestration metadata remain open.
- Testing: core unit/API/property tests, official clients and actual Grafana data
  sources for advertised compatibility; crash, corruption, disk full, network,
  backpressure, retries, recovery, compaction and retention failure cases.
- Performance: deterministic workloads and raw CPU/RSS/allocation/throughput/storage/
  amplification/recovery/tail-latency data, hardware/kernel/compiler/dependency/image
  manifests, and equivalent pinned upstream comparisons. Phase 1 includes a pinned
  Alloy comparison for one OTLP/HTTP gauge forwarding workload. The [range query
  comparison](phase-3-services-validation.md#range-response-assembly) records a 23%
  median reduction from response assembly changes, with Prometheus still faster
  on the measured vector join.
- Deployment/operations: Docker development/test/benchmark containers, real health
  and resource controls, persistent volumes when storage exists, backup/recovery,
  Kubernetes and Flatcar service profiles, Linux binaries,
  installation/upgrades/rollback and troubleshooting. Grafana remains external;
  no custom visualization frontend or premature clustering.

The final audit must connect each of these requirements to implemented code,
executed tests/benchmarks or a justified evaluated alternative, preserve all known
limitations, and leave completion unproven while required evidence is missing.

The [phase deliverable index](phase-deliverables.md) now maps all 64 original
items, including the explicitly excluded Hyper-V item, to implementation and
observed evidence. The [buffer memory baseline](../../benchmarks/results/phase1-buffer-memory-linux-arm64-20261116/README.md)
closes the previously missing direct memory-per-buffered-event measurement for
one metrics workload. The final review and report distinguish supported contracts,
evaluated alternatives, optional extensions and deployment-specific acceptance.
Neither a mapped row nor a test count alone was used as a completion verdict.
