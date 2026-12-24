# Changelog

## Unreleased

- Metrics: queries take turns, as many at once as there are CPUs (3 to 32;
  `max_running_queries`), and a burst of long ones leaves room for short ones.
  With 32 clients on two CPUs the highest memory fell from 1.3 GB to 0.27 GB and
  p99 from 0.9 to 0.3 s. `artemis_metrics_queries_waiting` shows the queue. A
  cluster's querier has no queue.
- Metrics: writes take a fifth less CPU per sample, and one connection writes
  about a fifth more samples a second.
- Metrics: a querier refuses a malformed duration like any other invalid query.

## 0.2.214

- Metrics: range queries over many series answer 6 to 16 times faster. Each
  series is read once for all steps, on up to four cores, and answers are
  written without an intermediate tree.
- Metrics: with the TSDB store and the VictoriaMetrics dialect, `irate` and
  `resets` over windows of a series with staleness markers or NaN could answer
  wrongly, because a needed sample was cut. They now answer as uncut data does.

## 0.2.213

**Before upgrading a traces store, take a backup (OPERATIONS.md). This version
rewrites the `.rlp` files beside its blocks in a format that 0.2.212 and
earlier do not read; those count their spans again.**

- Traces: searches, facets, service pages and trace lookups read far fewer
  spans. Each block gets a `.tcl` file with the columns searches ask for, in
  the order of time, and rollups that answer calls, requests, errors and
  duration quantiles. Existing blocks get theirs in the background, which
  takes disk beside the blocks: check its use before upgrading.
- Traces: `thin` in the runtime settings keeps, past an age, only failed and
  unusually slow traces, examples of every endpoint and a sample. Off unless
  set. Once it is saved, 0.2.212 and earlier do not start: save the settings
  without it before going back.
- Traces: a lookup by trace ID with `start` and `end` reads only the blocks
  within an hour of them.
- Logs: counts run on every core, and what a query counted in merged blocks is
  kept beside them (`.tly`), so counts over days answer after the first time.
- Logs: a distributor whose spool disk takes no writes is not ready after 20 s
  and ends after two minutes, instead of refusing every write while Ready.
- Logs: an ingester that catches up on old events among live ones seals its
  head once per `seal_grace_secs`, not at every push. It wrote several tiny
  blocks a second and its backlog did not shrink.
- Metrics and logs: `[[cluster.holes]]` names the time an ingester misses, and
  queriers read around it (docs/development/replication-plan.md).
- Deploy: `deploy/artemis-hub/longhorn-trim.yaml`, a weekly job that gives freed
  blocks of Longhorn volumes back to the disks. Applied by hand.

With encryption at rest on, all these files are encrypted like the blocks.

## 0.2.212

**Before upgrading a traces store, take a backup (OPERATIONS.md). Once this
version has written a trace larger than 8 MiB, 0.2.211 and earlier no longer
start on that data; going back then needs the backup.** Metrics, logs and
profiles keep their format.

- Traces: a trace past 8 MiB is split over several frames, so one very large
  trace no longer stops an hour's blocks from merging.
- Traces: a failed merge no longer blocks the other hours, the newest settled
  hour merges first, and a pass goes on for up to 45 s.
- Traces: each block gets a `.sum` file with its traces' times, root and spans
  per service, so a search no longer decodes whole frames for them. With
  encryption at rest on, it is encrypted like the block.
- Stores may take 30 minutes to start before Kubernetes restarts them.

## 0.2.211

- Add optional encryption at rest (AES-256-GCM) for metrics, traces, logs,
  profiles and the agent's spools, with key replacement. Existing data stays
  readable. See OPERATIONS.md.
- Offer the hybrid post-quantum key exchange X25519MLKEM768 first on TLS
  connections, and X25519 to peers without it, so agents and gateways can be
  upgraded in any order. The build now needs a C compiler for the target
  (`cargo zigbuild` has one).
- Update serde_json and url to versions with security fixes.

## 0.2.0 (2026-11-26)

- Metrics blocks are written in format 2: chunks packed into zstd frames of
  about 64 KiB. On the Artemis hub's data, 1.93 -> 0.25 bytes per sample.
  Format 1 blocks are still read and are converted on their next compaction.
- Logs accept lines up to 256 KiB (Loki's default) and pushes up to 4 MiB.

## 0.2.214

- Add classic histogram/summary scraping and typed OTLP explicit-bound histogram
  processing, durable replay and backend projection. SDK latency distributions
  pass Prometheus reference queries and two-tenant Grafana frame checks.
- Add opt-in metrics spooling with synced HTTP admission, restart replay and
  bounded queued and in-flight items.
- Add optional metric rename, scaling and label aggregation before
  cardinality accounting and export.
- Add opt-in scrape relabeling and Prometheus remote-write 1.0 output. The
  paired Alloy run verified 16.3 million OTLP/HTTP points across 30 cases.
- Add bounded text, JSON, CRI and journald collection with OTLP/HTTP export.
  Flatcar exercised cursor resume after a reader exit and CRI replay through TLS.
- Add agent-side OTLP trace reception over HTTP and gRPC, resource filters,
  head sampling and bounded local tail decisions.
- Add blocked off-CPU stack aggregation and bounded fork, exec and exit capture.
  Both modes were exercised on Colima and Flatcar ARM64.
- Add PID- or cgroup-scoped outbound TCP attempt timing with IPv4 and IPv6
  destination metadata, sampling and bounded pending state.
- Add PID- or cgroup-scoped IPv4 and IPv6 TCP/UDP socket byte and call totals.
- Add IPv4 and IPv6 UDP DNS latency and response flags with bounded correlation
  by socket, endpoints and transaction ID.
- Add durable trace, log and profile services with verified Grafana data source
  subsets and paired Tempo, Loki and Pyroscope benchmarks.
- Add gateway TLS, restricted Kubernetes deployment, private workload policies,
  and offline backup and restore for metrics, traces, logs and profiles.
- Add Linux arm64 and amd64 bundles, native and Docker systemd profiles,
  and Flatcar installation, upgrade and rollback.

- Add an initial real eBPF CPU probe with Aya userspace, PID namespace filtering,
  pidfd lifetime checks, bounded kernel aggregation and verified post-attach
  privilege drop. Kernel execution/namespace checks and 102 workspace tests pass;
  broader eBPF/profile support remains pending.
- Add finite checksum-verified CPU workloads, 30 five-repeat control/sampling
  cases, process and charged-cgroup memory observations, thread/kernel-frame tests,
  explicit map-pressure losses and TERM/INT cancellation including namespace PID 1.

- Avoid copying irrelevant instant-vector lookback history; preserve seed staleness
  and in-window transitions with selection properties and query boundary tests.
- Add exclusive offline metrics compaction, optional System allocation counters and
  concurrent tenant write/query/retention/restart validation; 100 Rust tests pass.
- Preserve 60 measured service/profiling cases, a pinned VictoriaMetrics durable-
  epoch baseline, all repetitions/source snapshots and explicit comparison limits.

- Add durable OTLP gauge/cumulative-sum mapping, separate gateway backend secrets,
  remote-write v1 forwarding and actual SDK/Prometheus/Grafana tenant checks.
- Add generation-aware bounded query caching and Zstandard checkpoint v2 with raw
  v1 migration, decoded-size/window limits, corruption and checkpoint-ENOSPC tests.
- Preserve five-process raw/LZ4/Zstandard measurements and measured-source archive.

- Add the in-progress Phase 3 metrics service: durable atomic remote-write batches,
  per-tenant series/inverted indexes, precise typed values, hourly checkpoints,
  retention and a bounded Prometheus-style query API with an explicit evaluator subset.
- Add shared credential roles, 21 metrics engine/query/API tests, real SIGKILL/
  torn-tail/ENOSPC recovery checks and a non-root Docker volume lifecycle test.
- Record the parser dependency's unmaintained-package advisory exception explicitly;
  actual Prometheus/Grafana integration validates the advertised query subset.

- Add Phase 2 authenticated gateway with SHA-256 token verifiers, derived tenant
  routes, separate admin listener, per-tenant quotas/queues/byte budgets, transparent
  downstream responses, bounded retries/cancellation, audit logs, and hard drain.
- Add shared HTTP/protobuf helpers used by both agent and gateway, 11 gateway
  tests, process-level redaction/deadline tests, and independent upstream routing
  validation with two real OpenTelemetry Collector instances.

- Add the Phase 1 opt-in metrics pipeline: legacy Prometheus gauge/counter scraping,
  binary OTLP HTTP gauge/sum receive/export, exact filters, bounded bytes/items/
  cardinality, time/size batching, finite retries, self metrics, and shutdown drain.
- Add parser/serialization properties, real downstream failure/recovery tests, and
  upstream Python SDK 1.45.2 / Collector 0.164.0 interoperability tests in Docker.
- Add a reproducible release-agent ingestion/resource baseline harness and explicit
  volatile-acknowledgement, compatibility, and security limits in ADR 0004.

- Establish the `artemis` Rust workspace with strict bounded TOML configuration.
- Add the Phase 0 `artemis-agent` health/readiness service, JSON lifecycle logging,
  config check, built-in readiness probe, and signal-driven bounded shutdown.
- Add config/API tests and compiled-process HTTP/CLI/signal smoke tests.
- Add Docker development/test/benchmark/runtime targets and local Compose profiles.
- Document architecture, decisions, milestone gates, security, benchmark methodology,
  compatibility status, deployment, development, and operational limitations.
- Prepare Linux container CI and dependency auditing; hosted CI remains pending.
- Document the macOS Docker CLI/Compose/Buildx + Colima setup and validate the
  development, test, benchmark-metadata, and runtime images locally on Linux arm64,
  including health, runtime restrictions, and clean container shutdown.
