# Security

Artemis has a TLS tenant gateway, bounded agent pipelines and four backends with
credential-derived read/write roles and private durable storage. The
[implementation threat review](docs/security/threat-model.md) records controls,
test evidence and deployment boundaries. No independent application security
audit or production-readiness certification is claimed.

The [18–19 November security review](docs/security/review-2026-11-19.md) found and
patched parser availability and file-log symlink issues in source. The
[21 November datetime migration](docs/security/chrono-migration-2026-11-21.md)
removes `chrono` from the resolved graph and passes the dependency policy audit.
Existing release images/archives still predate these fixes. Consult both records
for validation scope before using older passing reports as release evidence.

## Reporting

Do not publish secrets, exploit details, or sensitive telemetry in public issues.
Use the repository host's private vulnerability reporting feature if the project
maintainer enables it. If no private channel has been established, ask a maintainer
for one without disclosing vulnerability details. No reporting email or response SLA
has been established for this new repository.

## Current controls

- Native bind defaults to loopback; Compose publishes only host loopback.
- Runtime UID/GID 65532, read-only filesystem, no capabilities, no-new-privileges,
  resource/PID limits, and bounded container logs.
- Config input is limited to 64 KiB and unknown fields/invalid bounds fail startup.
- Parse error messages do not echo configuration values; authenticated services
  store SHA-256 verifiers of random credentials and never log plaintext tokens.
- Compressed/decoded body caps, receive/scrape deadlines, shared inflight permits,
  bounded queue/batch bytes/samples, and cardinality/key-byte budgets.
- Outgoing HTTPS uses Rustls/WebPKI certificate verification. Redirects and ambient
  proxy discovery are disabled. Endpoint credentials/query/fragment are rejected.
- HTTP to non-loopback targets and non-loopback metrics receive require explicit
  development opt-ins. Logs omit payloads, endpoints, and downstream diagnostic bodies.
- Workspace Rust forbids unsafe code. Release dependencies are lockfile-pinned;
  compiler/base images are pinned. Advisory checks must run regularly in CI.

## Deployment boundaries

The gateway supports TLS 1.2 and 1.3 with bounded connections and handshake and
header deadlines. Every TLS connection, in and out, offers the hybrid post-quantum
key exchange X25519MLKEM768 first and falls back to X25519 or a NIST curve.
Certificates remain classical. It derives tenant identity from bearer credentials and enforces
route authorization, per-tenant quotas and queues. Its separate admin listener
binds to loopback by default. The four backends authenticate storage and query
requests independently. Keep standalone agent intake and plaintext backend paths
within a trusted boundary. A host-loopback port mapping still permits peers on the
same Compose network to reach the container listener.

The Kubernetes profile uses restricted pods, default-deny network policy and
separate gateway client and backend writer credentials. Restart affected workloads
after changing certificates or credentials. Keep TLS verification enabled and
validate allowed and denied traffic on the target CNI. Buffer budgets bound the
accounted queues and batches. Set process and container memory limits separately.
Keep the Docker socket and host privileges out of workload containers. The CPU
probe has its own privileged attach path. See the
[Kubernetes profile](deploy/kubernetes/README.md) and
[Phase 8 evidence](docs/development/phase-8-progress.md).

## Dependency and container review

Run `cargo audit --deny warnings` against the committed lockfile and current RustSec
database. CI installs pinned cargo-audit 0.22.2. One informational unmaintained
`bincode` notice has a narrowly documented, dated
[exception](docs/security/dependency-exceptions.md) for the parser table machinery;
the raw audit retains it. Other advisories/warnings still fail the policy gate.
A passing policy report is a
point-in-time dependency check, not an application security audit. Review license
metadata and newly introduced features alongside dependency updates.

Before publishing an image, scan its digest and record the scanner and database
versions. The Phase 8 Trivy 0.76.2 scan used the November 9, 2026 database and
reported zero High or Critical OS-package findings in each of the six Linux
arm64 Distroless images. Each image had 34 Medium and 12 Low findings. Repeat the
scan for other digests, architectures and database revisions. See the
[validation record](docs/development/phase-8-result.json).

The [18 November rescan](docs/security/review-2026-11-19.md#container-scan) of six
existing images reported zero High/Critical, 43 Medium, 12 Low and 5 Unknown
OS-package findings per image. Its separate Cargo audit failed on `chrono` at
that time; the later source migration resolves it without adding an exception.

See the [threat model](docs/security/threat-model.md).
