# Phase 2 validation

Date: 2026-11-04 (Asia/Jakarta). Scope: authenticated OTLP HTTP gateway.

| Check | Executed evidence |
| --- | --- |
| Workspace tests | 43 passed: original 32 agent/config/model/property tests plus 11 gateway tests |
| Native full-process tests | Agent smoke passed; gateway CLI/hash/config/probe/auth/admin separation/body timeout/audit redaction/clean SIGTERM/forced deadline passed |
| Clippy with warnings denied | Passed |
| `make docker-test` | Passed on Linux arm64: format, Clippy, all 43 Rust tests, both compiled-process smoke suites |
| `make gateway-test` | Passed: official Python SDK 1.45.2 with credentials -> gateway -> two independently configured Collector 0.164.0 destinations |
| Gateway isolation checks | Wrong/missing credentials, spoofed tenant headers and unauthorized signal/admin paths denied; tenant B rate limit leaves tenant A available; separate captures preserve correct credential-derived route and values |
| Retry/delivery checks | Real HTTP tests preserve partial-success payloads, avoid permanent/oversized/budget-exceeding retries, bound bytes through slow upstream, release cancellation charges and drain on shutdown |
| Dependency advisory audit | Current lockfile checked, zero vulnerabilities and zero warnings; raw report linked below |

Evidence: [upstream result](phase-2-upstream-result.json),
[advisory audit](../security/dependency-audit-phase2-2026-11-04.json), and
[ADR 0005](../adr/0005-authenticated-tenant-gateway.md).
Full local logs are ignored under `artifacts/phase2-*`.

The upstream SDK deliberately encounters HTTP 429 when the B fixture exceeds its
one-request/s budget, then honors Retry-After on its later shutdown export. This is
expected test behavior; independent captures verify data routing rather than
treating an SDK return value alone as delivery proof.

Native host: macOS arm64. Container execution: Linux arm64 through Colima. No
hosted CI/amd64 execution or image vulnerability scan is inferred. TLS server,
credential rotation/provider integration, connection/header flood defense, durable
gateway buffering, query routing, remote write and non-metrics backend compatibility
remain separately tracked. All project phases are not yet complete.

Next implementation: Phase 3 durable metrics engine, followed by the remaining
phases in the [full completion audit](completion-audit.md).
