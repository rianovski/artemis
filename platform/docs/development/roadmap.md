# Prioritized roadmap

Planned expansion, 2026-11-19: [RUM and session replay, phases 10–19](rum-session-replay-plan.md)
covers web, native Android/iOS, React Native and Flutter. Initial RUM service and
web SDK implementation is underway; [current evidence and remaining gates](rum-progress.md)
distinguish implemented work from planned mobile/replay features.
Owner-directed sequence: complete implementation and internal validation across
all platforms in phases 10–18, then run the final pilot in phase 19. Intermediate
web/mobile milestones do not trigger user pilots or per-SDK rollout.

No phase is complete solely because its directory exists. Each gate needs recorded
commands, results, environment, and known limitations.

Current position, 2026-11-17: the 63 applicable phase deliverables and cross-phase
contracts have completed their local evidence review. See the
[final report](final-report.md), [requirement index](phase-deliverables.md) and
[cross-phase review](cross-phase-review.md). Hyper-V was removed by the owner.
The records cover the agent, gateway, four stores, six eBPF modes, comparative
benchmarks, Kubernetes controls and current ARM64/AMD64 Flatcar lifecycle.
Hosted CI, broader protocol/query/kernel coverage and target production
acceptance retain their explicitly separate boundaries. The table and original
implementation scopes below preserve the order in which the work was delivered.

Use Alloy as the collector reference and validate the supported Prometheus,
Loki, Tempo, and Pyroscope workflows against Grafana data sources. Compare
resource use and latency with pinned upstream binaries on equivalent workloads.

| Phase | Scope | Exit evidence |
| --- | --- | --- |
| 0 | Repository, architecture/ADRs, config, health service, Docker development/test/runtime, CI, standards | Format, lint, config/API/CLI/signal tests; Compose validation; image builds and container smoke run; documented security/benchmark strategy |
| 1 | Agent metrics MVP | Real Prometheus scrape and OTLP metrics HTTP receive/export; filtering; bounded batches/bytes; cardinality limits; retry/shutdown behavior; fixtures and container integration |
| 2 | Gateway | Routing, authenticated tenant identity, authorization, request/rate limits, backpressure, bounded buffering/retries; cross-tenant and overload tests |
| 3 | Metrics single-node | Remote-write decode/validation, WAL, memtable, persistent segments/index, documented query subset; replay, abrupt kill, disk-full, retention tests; real Grafana data-source smoke test |
| 4 | eBPF agent | Aya/libbpf-rs evaluation, CPU profiler and process attribution, kernel/BTF detection, capability matrix, fallback and overhead measurements |
| 5 | Traces | OTLP HTTP/gRPC, span persistence, trace-ID retrieval, retention, sampling; advertised Tempo/Grafana subset tested and benchmarked |
| 6 | Logs | Push/OTLP ingestion, structured chunks, label filtering, retention, tenant isolation; advertised Loki/LogQL subset tested and benchmarked |
| 7 | Profiles | pprof CPU/memory ingestion, storage/retrieval, ranges, symbolization; advertised Pyroscope/Grafana subset tested |
| 8 | Production readiness | TLS/identity review, audits, sustained load/failure tests, backups/restores, SLOs, upgrade/rollback, Kubernetes packaging |
| 9 | Flatcar | Native/container profiles, service integration and limits, kernel compatibility, installation/upgrade/rollback validation |

## Phase 1 implementation scope

1. Define an internal metric batch model and protocol fixtures, with timestamp/unit
   semantics and supported metric kinds. Reject unsupported kinds explicitly.
2. Implement one configurable Prometheus scrape target with timeouts, response byte
   limits, interval bounds, and a supported exposition-format subset.
3. Add name/label filtering and per-pipeline active-series/cardinality limits.
4. Introduce bounded item/byte queues and batching by size/time. Document response
   acknowledgement, overload, drop, retry, duplicate, and shutdown-drain semantics.
5. Implement OTLP metrics HTTP receive/export against the official protobuf schema.
   Use real upstream OTLP receiver/client tests. TLS verification is mandatory for
   HTTPS exports; never log endpoint credentials or payload secrets.
6. Expose self metrics for accepted/rejected/dropped/retried events, queue bytes,
   batches, and exporter failures. Health readiness must reflect pipeline state.
7. Run Docker integration with a controlled scrape source and upstream collector;
   test slow/failed downstream, oversized input, invalid payloads, network recovery,
   and graceful shutdown. Record first release-build resource baselines.

Defer relabeling completeness, OTLP gRPC, persistent buffering, config reload, log/
trace pipelines, advanced aggregation, and remote-write output until their semantics
and tests are implemented. List each unsupported capability in COMPATIBILITY.md.

## Phase 2 gateway implementation scope

1. Define a metrics-routing contract and credential-to-tenant mapping. Do not trust
   unauthenticated tenant headers. Keep administrative health exposure separate.
2. Add authenticated routing and explicit authorization to the Phase 1 agent or a
   controlled OTLP receiver; use one implemented signal before adding other routes.
3. Enforce per-tenant request/body/rate/inflight budgets and fair bounded queues.
4. Define timeout, response, retry, duplicate, acknowledgement, and shutdown contracts
   end-to-end. Preserve downstream partial-success semantics.
5. Test wrong/missing credentials, tenant spoofing, cross-tenant leakage, overload,
   stalled receiver, network interruption, and clean drain in Docker.
6. Document TLS termination/verification and secret loading before a public profile.
   Do not advance to distributed storage while these local contracts are untested.
