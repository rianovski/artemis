# Phase 3 progress, not completion

Updated: 2026-11-05. The active goal remains every phase completed and verified,
then the final report. The local Phase 3 milestone is verified for the documented
API subset. Broader metrics, security and deployment requirements remain open;
Phase 4 is underway and phases 5 through 9 have not been built.

## Current implemented and verified boundary

- Durable bounded WAL/checkpoints, checksums, exclusive writer and private files.
- Metrics memtable/catalog/inverted label index scoped by authenticated tenant;
  whole-batch validation and fsync precede memory publication and acknowledgement.
- Typed integer/float-bit values, nanosecond timestamps, exact retry deduplication
  and explicit conflicting-value rejection.
- Remote-write v1, OTLP gauge/cumulative-sum mapping and separate gateway backend
  credentials. Unsupported v2/histograms/exemplars/delta sums fail explicitly.
- Hourly checkpoint blocks, persisted retention floors, index cleanup and bounded
  Zstandard v2 segments with raw fallback and raw v1 migration.
- Instant/range/labels/label-values/series/metadata APIs with an explicit evaluator
  subset, bounded planning/evaluation/results and tenant/generation-aware cache.
- Separate data/admin listeners, finite request/blocking work and shutdown budgets.
- Actual Prometheus 3.15.1 remote write and 22 instant / 3 range reference queries;
  official SDK 1.45.2 for two tenants; real Grafana 13.3.0 / bundled Prometheus
  plugin 13.2.4 health and backend frames.
- Five independent codec benchmark processes, raw trials/checksums/environment and
  frozen measured source; Zstandard chosen from observed payload/CPU tradeoffs.
- Pinned VictoriaMetrics durable-epoch comparison: 30 normal baseline cases,
  15 later Artemis cases and 15 separate instrumented cases, with raw CPU/RSS,
  allocation, I/O, storage, query/recovery/maintenance observations. All 60 cases
  preserve every acknowledged retained point after SIGKILL and verify every query.
- Instant-vector planning selects one initial seed plus transitions within the
  evaluation window, preserving staleness and time/resource/tenant boundaries.
- Offline `--compact` with exclusive lock, retention/checkpoint and Linux process
  observations; mixed concurrent tenant writes/queries through maintenance/restart.

The latest [integration/cache/compression validation](phase-3-interop-validation.md)
and [machine-readable result](phase-3-interop-result.json) are authoritative for
these additions. See [API/limits](../metrics-api.md) and
[compressed format ADR](../adr/0007-compressed-checkpoints.md).

## Latest executed local gates (2026-11-05)

- **100 Rust tests**, rustfmt, Clippy across all targets/features without warnings,
  all-features tests and locked default workspace build pass in Linux arm64 Docker.
  Native macOS checks also pass.
- Real process SIGKILL/torn-tail recovery: 300 acknowledged points preserved.
- Actual tmpfs exhaustion during append: 460 acknowledged points in this run,
  storage/readiness 503, then complete acknowledged recovery after space is freed.
- Exhaustion during checkpoint: 332 acknowledged points, visible nonzero failure,
  prior manifest unchanged, then full acknowledged recovery.
- Release non-root/read-only/capability-free image with a named volume survives
  write -> SIGKILL -> replacement container -> correct query and clean shutdown.
- Original agent SDK/scrape/Collector and two-Collector gateway regressions passed
  on 2026-11-04; current agent/gateway process regressions pass again.
- Real Prometheus/Grafana/SDK reference checks pass again after planner changes.
- Four concurrent writers/two readers, two tenants, scheduled retention and
  checkpoints: 1,600 retained acknowledged points survive clean restart; expired
  points stay absent and late writes stay rejected. Native and Linux cases pass.
- All 60 benchmark cases pass; [results and limits](../../benchmarks/results/phase3-services-linux-arm64-20261105/README.md)
  preserve 14,192,640 retained acknowledged points across fresh databases.

Counts before ENOSPC are filesystem-dependent correctness evidence, not capacity
or performance measurements. These checks do not prove physical power-loss safety,
full PromQL, all Grafana features, production readiness, amd64 or hosted CI.

The Phase 3 gate's graph had 262 packages, zero reported vulnerabilities and one explicit
informational unmaintained-bincode exception:
[unfiltered audit](../security/dependency-audit-phase3-services-unfiltered-2026-11-05.json),
[policy audit](../security/dependency-audit-phase3-services-policy-2026-11-05.json),
[dated rationale](../security/dependency-exceptions.md). This is not an image scan.

Earlier [80-test engine result](phase-3-engine-result.json), 58-test journal/codec
logs, Phase 1 baseline and Phase 2 results remain historical evidence. The frozen
codec archive preserves the measured pre-compression-write source; current sources
have advanced, so do not compare its hashes with the latest worktree.

## Remaining project work

The [latest validation record](phase-3-services-validation.md) and
[machine-readable result](phase-3-services-result.json) describe the local gate.
The benchmark is a bounded workload, with a disclosed durable fence and observation
limits. At 1,024 series it does not show a general Artemis resource/performance
advantage. Follow-up medians do not establish a controlled causal speedup.

1. Continue [Phase 4](phase-4-progress.md) real Linux eBPF CPU collection, process attribution, bounded
   userspace transport, kernel/BTF/capability checks and measured overhead. This
   metrics gate does not imply completion of the eBPF milestone.
2. Extend the explicit query subset where the full specification requires it;
   retain rejection of unsupported expressions and test against actual clients.
   Maximum capacity, cold-cache recovery, physical power loss and production load
   remain unproven. Keep broad failure/security/load hardening in Phase 8.
3. Carry agent export authentication and the specification's broader agent
   relabeling/transformation/persistent-buffering requirements forward; the agent
   still accepts records this backend explicitly rejects.
4. Complete consistent backup/restore/upgrade/rollback and dependency/image/
   application security review at Phase 8; complete actual deployment/Hyper-V
   execution at Phase 9. Traces/logs/profiles follow the eBPF milestone.

See [implementation contract](../architecture/metrics-engine.md),
[full specification](../specification.md), and
[complete-project audit](completion-audit.md). No later phase is inferred complete
from these metrics results.
