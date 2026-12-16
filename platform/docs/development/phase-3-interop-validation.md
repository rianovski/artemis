# Phase 3 integration, cache and compression validation

Local validation date: 2026-11-04. This is progress toward the full specification;
Phase 3 service-level benchmarks and later phases remain open.

## Executed gates

- `make docker-test`: **97 Rust tests**, rustfmt, Clippy `-D warnings`, locked
  workspace build and real-process agent/gateway/metrics smoke all pass on Linux
  arm64 in Colima. Native macOS unit/API tests and Clippy also pass.
- `make metrics-test`: original agent scrape/SDK/gzip/filter/resource/scope flow
  still passes against SDK 1.45.2 and Collector 0.164.0 after shared validation
  extraction. `make gateway-test`: two independent Collector routing/isolation
  flow still passes after adding backend credentials and remote write.
- `make tsdb-test`: pinned Prometheus **3.15.1** scrapes the fixture, remote-writes
  v1 via authenticated gateway to the real metrics backend, and serves as the
  reference for **22 instant / 3 range expressions**. Values, labels and timestamps
  match for the actual expressions in `tests/compatibility/tsdb_e2e.py`.
- Official SDK **1.45.2** exports gauges and cumulative counters for two tenants
  through the gateway's separate backend credentials. Wrong credentials, read/
  write roles and forged tenant headers fail; tenant queries remain isolated.
- Actual Grafana **13.3.0**, bundled Prometheus plugin **13.2.4**, provisions two
  datasources, passes both health checks and `/api/ds/query` checks. Real backend
  frames contain the expected shared-reference sum 18 for alpha, no reference
  series for beta, and SDK gauge 42/84 for the respective tenants.
- The same real-client checks pass after query caching and after compressed
  checkpoint publication. Authentication precedes cache lookup; tests check
  generation invalidation, tenant keys, dynamic-time bypass, FIFO/byte/entry bounds,
  disabled caching and HTTP-visible hit counters.
- `make metrics-runtime-test`: release image runs as 65532:65532, with read-only
  root, no capabilities and no-new-privileges. A real named volume survives
  acknowledged write -> SIGKILL -> replacement container -> correct query, then
  clean stop. The harness removes only its own temporary validation volume.

Grafana needs a writable bounded `/tmp` for backend plugin sockets; the test
profile supplies tmpfs while keeping root read-only. Its optional buildinfo
heuristic gets an unsupported-endpoint response, logs a warning and falls back;
health and tested frames still succeed. Artemis does not fabricate a Prometheus
server version. These checks do not prove the entire Grafana UI, alerting,
recording rules, exemplars or full PromQL.

## Durability and format failure checks

The current Docker harness executes three separate cases:

1. Three SIGKILL/restart cycles preserve **300** acknowledged points; a deliberately
   incomplete WAL tail is repaired. Timed maintenance checkpoints acknowledged
   data and SIGTERM exits zero.
2. Actual **1 MiB tmpfs** exhaustion during append returns 503 and readiness 503.
   This run fit **460** acknowledged points before failure. Freeing space and
   restarting recovers every acknowledged point; an unacknowledged write may replay.
3. Exhaustion during checkpoint after **332** acknowledged points makes maintenance
   fail visibly/nonzero, leaves the prior manifest unchanged, and recovers all
   acknowledged state after freeing space/restart. The replacement manifest is
   never published before its segment files are durable.

Counts before ENOSPC depend on filesystem allocation and are correctness evidence,
not storage-capacity/throughput benchmarks. SIGKILL is not a proof of physical
power-loss safety on every controller/filesystem.

Compression tests cover raw v1 -> v2 application-record migration, raw fallback,
old-WAL/manifest rotation without duplicate replay, exact integer/float/staleness/
nanosecond values, checksum/header corruption, unknown codec/flags, truncation,
manifest size budgets, and decoded-size/window attacks with recomputed outer CRC.
See [ADR 0007](../adr/0007-compressed-checkpoints.md) for the on-disk contract.

## Compression measurement

[Five independent Linux codec runs](../../benchmarks/results/phase3-codecs-linux-arm64-20261104/README.md)
retain all raw trials, CPU ticks, payload hashes, quotas/compiler/image/environment
and a frozen measured source archive. Zstandard level 3 produced the smallest
payloads on all three measured synthetic corpora; LZ4 decoded faster. Checkpoints
now use Zstandard with size-aware raw fallback and an 8 MiB decoder-window cap;
WAL acknowledgement remains uncompressed/fsynced. No TSDB superiority, allocation
advantage or equivalent-durability VictoriaMetrics result is inferred.

## Evidence files and remaining boundaries

Scratch logs: `artifacts/phase3-compressed-docker-tests.log`,
`phase3-compressed-interop.log`, `phase3-compressed-runtime-test.log`,
`phase3-final-agent-interop.log`, `phase3-final-gateway-interop.log`.
The [machine-readable result](phase-3-interop-result.json) retains counts and image
IDs without ephemeral secrets. Upstream images are digest-pinned in the test
Compose file. No hosted CI or amd64 execution is claimed.

The 261-package lockfile has zero reported vulnerabilities and the single explicit
unmaintained-bincode notice from the parser chain. Preserve both the unfiltered
audit and policy audit and the [dated exception](../security/dependency-exceptions.md).
This is not an image scan or complete application security review.

Remaining Phase 3 work includes equivalent-durability VictoriaMetrics/service
benchmarks, measured recovery/CPU/RSS/allocation/write-amplification/query tails
and remaining language/API/retention/load cases. Agent export authentication and
broader agent transformation/buffering capabilities remain tracked in the full
project audit. Backup/restore/upgrade, full production security and deployment
validation remain Phase 8/9 gates; eBPF/traces/logs/profiles are still to be built.
