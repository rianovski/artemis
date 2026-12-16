# Threat model and control review

Reviewed against the local implementation on 2026-11-16. This replaces the
Phase 1 model, which predated authentication, durable storage and eBPF.
It is an implementation review backed by the tests cited below, not an
independent penetration test or production certification.

The [18–19 November follow-up](review-2026-11-19.md) records newly found parser and
file-log issues, their source fixes, and the now-failing dependency policy gate.
Use that follow-up alongside this earlier control inventory.

## Assets and trust boundaries

Protect telemetry confidentiality, tenant separation, acknowledged durable data,
credentials, and host availability. Clients and payloads are untrusted. A valid
token does not make its payload trustworthy. Grafana uses a backend credential
with the required read role; gateway clients and backend writers use separate
credentials.

Host administrators, deployment operators, configuration writers and the
container daemon are trusted. Storage directories must be private to their
service account. A hostile administrator or another process using that account
can change files; filesystem checks do not isolate that actor. Backups contain
sensitive telemetry and need the same access controls as live data.

The gateway is the TLS ingress boundary. Agent intake, backend plaintext
listeners, direct gRPC ingestion and administrative endpoints belong on loopback
or the restricted deployment network. Kubernetes network policies require an
enforcing CNI. No general public exposure of every service port is claimed.

## Data-plane review

| Threat | Implemented control and source | Evidence and boundary |
| --- | --- | --- |
| Forged tenant or excessive permission | [Shared keyring](../../crates/artemis-auth/src/lib.rs) hashes bounded bearer tokens, compares verifiers and returns tenant/read-write roles. [Gateway](../../services/artemis-gateway/src/lib.rs) rejects client tenant headers and unauthorized routes and supplies its upstream credential. | Gateway spoofing/authorization tests and two-tenant backend/Grafana checks in [CI validation](../development/ci-validation.md). Require random high-entropy credentials; SHA-256 is not password hardening. |
| Interception or invalid server identity | [Gateway TLS](../../services/artemis-gateway/src/tls.rs) uses Rustls safe protocol defaults. Export clients verify trust/hostname, including configured private CAs. | `tests/integration/gateway_tls.py` checks bad CA, hostname/key and authenticated forwarding. [Kubernetes](../development/phase-8-progress.md) checks plaintext rejection. Authentication uses bearer tokens, not client certificates. |
| Slow connections, headers or bodies | TLS connection semaphore, handshake/header deadlines, global/tenant inflight limits and body/upstream deadlines. | TLS exhaustion/release and gateway cancellation/deadline tests. TLS listener protections do not imply identical protection on private plaintext/admin listeners. |
| Compressed payload or cardinality explosion | Compressed/decoded caps, bounded protocol structures, series/label budgets, queue byte/item limits and tenant rate limits. | Gateway size tests, histogram budget/atomic rejection tests and backend malformed-input tests. Accounted queue bytes do not bound every allocator, TLS or kernel allocation. |
| Failed route delays other traffic | Tenant workers, per-signal reserved admission, shared tenant budgets, bounded retries and deadlines. | Stalled-tenant/signal tests and [outage runs](../development/phase-8-progress.md#mixed-signal-backend-outage-drill). One five-second healthy-route spike remains unexplained; no universal latency guarantee. |
| Expensive query or cross-tenant index/cache access | Bounded query subsets, time/result/series budgets and tenant-scoped engine/cache operations. Unsupported expressions fail explicitly. | Reference and tenant isolation tests in [compatibility validation](../../COMPATIBILITY.md). These are not full language conformance or exhaustive adversarial fuzzing. |
| Secret disclosure in diagnostics | Bounded typed config, generic parse errors, token verifiers, environment/systemd/Kubernetes secret integration. Gateway audit events record tenant, route and status rather than payload/credentials. | [Process/redaction tests](../development/phase-2-validation.md), TLS key tests and reviewed audit call sites. Operators must restrict logs; telemetry attributes may be sensitive. |
| Redirect or proxy discloses telemetry | Export clients disable redirects/ambient proxy discovery and reject credential-bearing URLs. | Configuration/exporter tests. Destinations remain operator-controlled; Artemis is not an outbound firewall. |

## Persistence and lifecycle review

| Threat | Implemented control | Evidence and boundary |
| --- | --- | --- |
| Crash loses durable acknowledgements | Backend WAL synchronization, ordered checkpoint publication, optional agent metrics/log/trace spools. | Current backend SIGKILL/torn-tail and [spool tests](../development/completion-audit.md). Memory-only agent mode remains lossy; gateway buffering alone is not durable storage. |
| Corruption accepted as data | Checksummed WAL/segments, bounded reads/decompression and schema/kind validation. | [Storage recovery/property tests](../../crates/artemis-storage/tests/recovery.rs) and backend fault drills. Checksums detect accidents, not malicious administrator changes. |
| Disk exhaustion damages existing data | Errors on failed append/checkpoint, atomic publication and recovery of prior valid state. | Append/checkpoint ENOSPC for four backends in [CI validation](../development/ci-validation.md). Disk headroom and failure monitoring remain necessary. |
| Unsafe restore overwrites a store | Offline locks, kind/checksum checks, collision and symlink rejection in the restore tool. | `tests/integration/storage_backup.py` verifies checkpoint/WAL restore and each rejection. Private ownership remains a prerequisite. |
| Release switch mixes live binaries | Installer lock, stopped-service/socket checks, archive/manifest hashes, architecture check and stable systemd path. | [Flatcar upgrade/rollback](../development/phase-9-progress.md). Supply the expected hash through a trusted channel; it is not publisher signing. |
| Compromised service modifies host | Nonroot container UID, read-only root, dropped capabilities, no-new-privileges, resource/PID limits and separate volumes. Native units use DynamicUser. | Current [runtime probes](../development/ci-validation.md), restricted Kubernetes pods and Flatcar checks. eBPF attachment has a separate privilege boundary. |

Retries may duplicate deliveries after an ambiguous response. Durability and
deduplication depend on the [signal/API contract](../../COMPATIBILITY.md).
Shutdown drains within deadlines; it cannot guarantee downstream availability.
Processing-rule reload preserves the documented state. Credentials and
certificates use the deployment restart procedure.

## eBPF privilege boundary

The [profiler](../../services/artemis-profiler/src/linux.rs) is separate from the
unprivileged agent. Attachment requires BPF/PERFMON and target proc/namespace
access. Root bootstrap additionally needs SETUID/SETGID to drop identity.
Collection clears effective/permitted/inheritable capabilities and sets
no-new-privileges. The agent receives bounded output over a restricted socket.

Kernel/BTF detection, target namespace/cgroup/start identity and pidfd lifetime
checks limit attribution errors. Maps, rings, retained events, sample frequency
and capture duration are bounded. Losses, failed stack walks and incomplete
captures remain visible. Programs are not pinned for later processes, and
unsupported attachment fails without changing host kernel policy.

[Executed kernel tests](../ebpf-kernel-compatibility.md) cover namespace decoys,
cancellation, exit, map/ring pressure, missing capabilities, BTF and six modes.
ELF symbolization reads selected executable/mappings; it is not a remote file
service. The tested deployment needs neither SYS_ADMIN nor SYS_PTRACE nor
privileged containers. New kernels and managed/JIT unwinding need validation;
a passing verifier does not prove absence of kernel vulnerabilities.

## Supply chain and deployment acceptance

The workspace forbids Rust unsafe code and locks dependencies/toolchain/base
images. Dependencies and kernel C have their own trust and memory-safety
boundaries. The [RustSec review](../development/ci-validation.md) records its
revision and dated bincode exception. The [image scan](../development/phase-8-result.json)
applies only to its recorded digests/database, includes Medium/Low findings,
and does not cover newer images by inheritance. Hosted CI is unverified because
there is no Git remote.

An actual production rollout needs checks of its network, trust/credentials,
capacity and recovery objectives. Those deployment checks are not evidence of
missing authentication or durability implementation; local tests do not certify
an unspecified production environment.
