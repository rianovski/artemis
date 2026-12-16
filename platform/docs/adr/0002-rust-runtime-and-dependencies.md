# ADR 0002: Rust baseline and dependency admission

Date: 2026-11-04. Status: accepted for Phase 0; deferred choices remain open.

Phase 1 amendment: [ADR 0004](0004-metrics-agent-pipeline.md) admits Prost/upstream
OTLP messages, verified HTTP export, compression, URL validation, and property tests.
The historical dependency count and deferred selections below describe Phase 0.

## Decision

Pin stable Rust 1.99.1 in the toolchain, workspace minimum version, and container.
This is the installed, locally tested stable compiler; the pin is a reproducibility
choice, not a claim that older compilers cannot build the source. Use edition 2024,
resolver 3, safe Rust, and a committed lockfile. Upgrades happen in reviewed changes
with native and Docker checks.

Use the following direct production dependencies. Versions resolve in Cargo.lock.
The license entries are package metadata, not a substitute for legal review.

| Dependency | Purpose / cost considered | License metadata | Alternative / decision |
| --- | --- | --- | --- |
| Tokio | Mature async HTTP ecosystem; explicit net/signal/sync/time features, two worker threads initially | MIT | Thread-per-request complicates future concurrent collection; measure thread count in Phase 1 |
| Axum 0.8 | Typed routing and Tokio/Hyper integration; HTTP/1, JSON, and Tokio features only | MIT | Hyper directly needs more routing code; full Axum defaults are unnecessary |
| Serde | Typed config and JSON health serialization; derive compile cost, no schema runtime | MIT OR Apache-2.0 | Handwritten serializers add correctness work without measured benefit |
| TOML 0.9 | Small human-edited local config, strict typed decoding and bounded file size | MIT OR Apache-2.0 | YAML adds parser surface and unnecessary flexibility; revisit TOML major-version updates separately |
| tracing + tracing-subscriber | Structured lifecycle events; JSON formatter with explicit level, no environment filter | MIT / MIT | Plain output complicates log processing; subscriber overhead must be measured under ingestion |
| thiserror | Explicit error types with standard Error implementations; proc-macro build cost | MIT OR Apache-2.0 | Handwritten Display/Error boilerplate has no runtime advantage here |

`serde_json` and Tower util are test dependencies for real response and router checks.
Cargo resolves 70 packages in the initial lockfile. This is not a memory footprint
estimate. Package count, compile time, binary size, idle RSS, and CPU are distinct
measurements.

Maintenance/security admission checks: maintained upstream projects, stable public
APIs used in minimal scope, lockfile-based advisory audit, and explicit feature
selection where meaningful. No dependency is assumed vulnerability-free. Audit
results and limitations belong in the validation record. Review transitive license
metadata with `cargo metadata --locked` before distribution.

The scrape relabeling extension admits `md5 0.8.1` for Prometheus-compatible
`hashmod` shard assignment. It adds one package with no transitive dependencies
and Apache-2.0 OR MIT license metadata. Using the library avoids maintaining
a digest implementation inside the configuration crate. Credential hashing
continues to use its established security implementation.
[MD5 package](https://docs.rs/md5/0.8.1/md5/), [Prometheus relabel implementation](https://github.com/prometheus/prometheus/blob/v3.15.1/model/relabel/relabel.go)

The case conversion extension uses `icu_casemap 2.4.0` with only
`compiled_data` enabled. Its simple character mappings implement the casing
semantics used by Prometheus relabeling. ICU collections, properties and provider
are already dependencies of URL handling. This adds the casemap and casemap-data
packages, both under Unicode-3.0. Versioned tables avoid maintaining a second
Unicode mapping table in Artemis. The compatibility fixture includes mappings
whose simple and full forms differ.
[ICU simple case mapping](https://docs.rs/icu_casemap/2.4.0/icu_casemap/struct.CaseMapperBorrowed.html#method.simple_uppercase)

## Deferred decisions

- Tonic/Prost: expected for OTLP gRPC, introduced only with real protobuf contracts.
- Zstandard/LZ4: compare ratio, CPU, RSS, and query decompression before selection.
- Aya/libbpf-rs: compare kernel/toolchain portability, capabilities, safety boundary,
  overhead, maintenance, and licensing using Linux experiments in Phase 4.
- Storage: no RocksDB dependency or custom encoding selected in Phase 0. A versioned
  WAL and memtable design precedes compression, immutable segments, and compaction.
- TLS: choose certificate handling and termination architecture with Phase 1/2
  ingress; never disable peer verification for exports.

## Consequences

No performance superiority is inferred from language choice. A newer dependency
major version is not adopted automatically without API, maintenance, license, and
security review. Cargo.lock pins code, while advisory information changes over time.

## References

- [Rust releases](https://doc.rust-lang.org/releases.html)
- [Axum serve and graceful shutdown](https://docs.rs/axum/0.8.9/axum/serve/index.html)
- [Tokio documentation](https://docs.rs/tokio/)
- [RustSec cargo-audit](https://github.com/rustsec/rustsec/tree/main/cargo-audit)
