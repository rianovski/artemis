# Dependency exceptions

## RUSTSEC-2025-0141 — bincode 2.0.1

Accepted for the Phase 3 implementation on 2026-11-04; review by 2026-12-04
and before the Phase 8 security gate. This is the single explicit advisory
exception in `.cargo/audit.toml`; other advisories and warnings still fail CI.
Do not describe this dependency graph as free of maintenance warnings.

[RustSec](https://rustsec.org/advisories/RUSTSEC-2025-0141.html) classifies this
as an informational unmaintained-package notice with no patched version, rather
than a reported exploitable vulnerability. `promql-parser 0.11.1` depends on
`cfgrammar/lrlex/lrpar 0.14.2`, which use `bincode 2.0.1` to serialize generated
grammar tables at compile time and reconstitute those embedded constants at
runtime. The examined paths are the generated `__lrpar_parser_data` and
`_reconstitute` in `lrpar/src/lib/ctbuilder.rs`; no HTTP payload, WAL record or snapshot is sent to bincode
by Artemis. Those interfaces use bounded protobuf/JSON/Snappy instead.

The runtime dependency remains present; this is not a build-only exclusion.
Cargo.lock pins its checksum and the complete transitive graph. Vendoring the
whole parser stack or replacing its serialization machinery would add a
substantial maintenance surface during engine development. Replacing the mature
grammar with an ad hoc parser also adds query correctness risk. The current
exception accepts maintenance risk for this narrowly identified use, without
accepting future vulnerabilities automatically.

Removal: adopt a released parser/grmtools chain that drops the unmaintained
package, or evaluate a maintained parser alternative and run the same query,
malformed-input, reference-server and Grafana compatibility checks. Recheck
the upstream chain during Phase 8 even if the review date has not arrived.
The unfiltered Phase 3 engine audit JSON preserves the notice; the policy audit
records the ignored advisory ID. Neither result is an image vulnerability scan.
