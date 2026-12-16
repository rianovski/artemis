# ADR 0005: Authenticated tenant gateway and response-preserving routing

Date: 2026-11-04. Status: implemented and tested locally for Phase 2.

## Identity and trust

The gateway is a separate Rust binary. Its data listener defaults to loopback:4318;
administrative health/readiness/metrics use loopback:8081. Either non-loopback bind
requires its own explicit development opt-in. No admin routes are exposed on the
data listener. TLS termination, certificate lifecycle and production secret-provider
integration remain Phase 8 requirements; plaintext public ingress is not enabled.

Bearer credentials are high-entropy API keys, not passwords. Generate at least 32
cryptographically random bytes and encode printable ASCII. The gateway stores only
64-hex SHA-256 verifiers. It hashes the supplied 32..256-byte token and compares all
configured tenant verifiers with constant-time digest equality. Duplicate verifiers
or tenant IDs fail startup. The `--hash-token` helper reads stdin, never argv, and
zeroizes its temporary plaintext buffer. Config parser errors and audit logs do not
print tokens, verifiers, request payloads, or downstream diagnostic bodies.

Tenant IDs are bounded ASCII identifiers from the authenticated configuration.
Caller-supplied X-Scope-OrgID/X-Artemis-Tenant headers are rejected, even if they
match the credential. The gateway injects its derived X-Scope-OrgID upstream and
never forwards the caller's Authorization header. Downstream services must trust
this header only on their protected gateway-facing boundary; it is not standalone
authentication for a public backend. Phase 3 adds an explicit optional
`upstream_token_env` per tenant. Startup resolves every configured secret before
spawning workers, validates token shape, zeroizes temporary strings and marks the
header sensitive. The gateway sends that separate credential, never the caller's.
The metrics backend authenticates it to a tenant/write role and checks the injected
tenant header matches. Missing/invalid secrets fail startup without echoing values.

## Authorization and isolation

Each tenant has an explicit path-to-upstream map for POST `/v1/metrics`,
`/v1/traces`, `/v1/logs`, and `/api/v1/write`. Actual Prometheus remote write and
two-tenant SDK -> gateway -> metrics tests pass; trace/log routes still await their
backend compatibility gates. Unknown/disallowed routes return 403 and absent/bad/
duplicate credentials return 401. Query parameters and non-POST methods are rejected.
No arbitrary proxy URL, caller forwarding header, or ambient proxy is accepted.

Each tenant owns a token bucket and shared limits for inflight requests, queued
items and buffered bytes. Metrics, traces and logs use separate FIFO workers per
tenant. OTLP metrics and Remote Write use the same metrics worker. When an item
or inflight limit fits all configured signals, one slot of that limit is reserved
for each signal and the remaining slots are shared. The limits still apply to the
tenant as a whole. Rate and byte limits are shared. Config validation requires
the sum of tenant inflight limits to fit the global budget. Queue byte permits
survive active requests and retries, and are released on completion or cancellation. Admission/authentication
also has a bounded global inflight budget. Untrusted connection/header flood defense
remains a production ingress gate rather than a claim of this local HTTP server.

## Response and retry contract

There is no optimistic success on queue admission. The caller waits for the actual
downstream status/body, bounded by a response deadline. Partial-success responses
remain byte-for-byte intact and are never retried. The queue is volatile and not a
durability acknowledgement. A transport failure or timeout can have ambiguous
delivery; producers must tolerate duplicates when retrying.

The gateway accepts identity/gzip binary OTLP. Compressed and decoded request sizes
are capped, bodies have deadlines, and decompressed data is forwarded as protobuf.
Downstream response size is independently capped before and after gzip decoding.
Only content type and Retry-After are forwarded from the response; hop-by-hop,
credential, cookie, and arbitrary request headers are not proxied.

Remote write preserves the raw Snappy body, bounds its advertised decoded size,
rejects v2/ambiguous protocol headers and supplies the standard v1 content type,
encoding/version plus an Artemis User-Agent upstream. The backend performs the
full Snappy/protobuf/domain validation before durable acknowledgement. A forwarded
204 is the backend response, not a gateway queue admission promise.

Retries use the shared bounded HTTP helper: connection/transport/timeouts and
429/502/503/504, finite attempts, exponential jitter, and numeric/date Retry-After.
A server delay beyond budget is returned to the caller instead of retried early.
Other response codes are returned without retry. Cancelled/expired callers release
queued work and cancel active requests; cancellation does not prove the backend
discarded an already-received payload.

Shutdown closes admission and receivers, drains pending work, and closes both HTTP
listeners. A configured hard deadline aborts outstanding tasks and exits nonzero.
Audit records contain configured tenant ID, authorized route and status only.

## Defaults and controls

Global inflight 64; max request 256 KiB; max response 64 KiB; body timeout 2 seconds;
response deadline 15 seconds; upstream timeout 2 seconds; at most 3 attempts with
100 ms base jitter and a 2-second permitted delay. Tenant defaults: 100 requests/s,
burst 100, 8 inflight, 16 queued items and 2 MiB encoded bytes. At most 32 tenants
with bounded explicit routes. Configuration limits are not a total RSS guarantee.

The gateway image is non-root, read-only, capability-free, and has no valid default
credential/configuration. Operators must mount a real configuration. The example
zero verifier is deliberately not a working bearer credential. Known fixture tokens
are confined to the compatibility test configuration and are not production defaults.

## Dependency decisions and reuse

SHA-2 0.10 (MIT OR Apache-2.0) supplies the standardized SHA-256 implementation;
Subtle 2.6 (BSD-3-Clause) supplies constant-time equality; Zeroize 1.9
(MIT OR Apache-2.0) clears the CLI token buffer. These small maintained libraries
avoid custom cryptographic primitives. This design supports random API keys, not
password authentication or an unmeasured password-hardening scheme.

`artemis-protocol` now owns the shared standard Status message, bounded gzip/HTTP
response handling, verified HTTP client, retry classification/delay and readiness
probe. Both agent and gateway use it. Agent exported helper names remain re-exports
so existing tests still cover their behavior. No new telemetry protocol was added.

## Evidence

Eleven gateway tests cover a known independent SHA-256 vector, token bucket bounds,
config validation, credentials/authorization/header spoofing, exact payload routing,
tenant rate/fairness, inflight/byte limits, retry/partial response behavior,
cancellation and shutdown. Real-process smoke covers CLI hashing/config/probes,
listener separation, body timeout, log redaction, clean SIGTERM, and forced deadline
with no false 200 acknowledgement. Docker interoperability uses upstream Python SDK
1.45.2 and two Collector 0.164.0 instances with independently captured destinations.

- [OTLP HTTP specification](https://opentelemetry.io/docs/specs/otlp/)
- [SHA-2 implementation](https://docs.rs/sha2/0.10.9/sha2/)
- [Subtle constant-time equality](https://docs.rs/subtle/2.6.1/subtle/trait.ConstantTimeEq.html)
