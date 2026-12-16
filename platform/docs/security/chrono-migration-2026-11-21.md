# Chrono maintenance migration, 21 November 2026

The Chrono maintenance gate from the [19 November review](review-2026-11-19.md)
has been addressed in source. The resolved root lockfile no longer contains
Chrono, including through the PromQL parser. `cargo audit --deny warnings --json`
exits zero with no vulnerabilities or warnings under the existing repository
policy. This is a dependency maintenance fix, not completion of the RUM release
or the other security/operations gates.

RustSec [RUSTSEC-2026-0543](https://rustsec.org/advisories/RUSTSEC-2026-0543.html)
classifies every Chrono release as unmaintained and lists no patched release.
The upstream parser's `main` still resolved to
`5af6b808a905837273dc495550de688be5c9473d` on 21 November;
[its manifest](https://github.com/GreptimeTeam/promql-parser/blob/5af6b808a905837273dc495550de688be5c9473d/Cargo.toml)
continues to depend on Chrono. Updating only Artemis's four direct uses would
leave the advisory in the actual dependency graph.

## What changed

Agent CRI timestamps, metrics query times, logs query times and trace-metrics
query bounds now share `artemis_protocol::timestamp::rfc3339_nanos`, using the
already locked `time 0.3.55`. The four service manifests drop direct Chrono
references. Numeric timestamp parsing paths remain unchanged.

The common helper returns signed i128 POSIX nanoseconds. Callers retain their
previous bounds: CRI accepts positive signed-i64 nanoseconds, logs and traces
accept nonnegative signed-i64 nanoseconds, and metrics retains pre-epoch times
and its wider calendar range. Fractions above nanoseconds are truncated as
before. UTC offsets, lowercase T/Z and the existing space separator remain
accepted; unrelated separators, trailing data, impossible dates and malformed
offsets are rejected.

Leap-second inputs deliberately preserve the previous Chrono-to-POSIX behavior:
`:60` is parsed via the preceding `:59` and then advanced one second, retaining
its fraction. For example `2016-12-31T23:59:60.123Z` becomes the same POSIX instant
as `2017-01-01T00:00:00.123Z`. This is normalization, not leap-second-aware time
storage. Calling Time's RFC3339 parser directly on `:60` would clamp it to the
preceding nanosecond, so that behavior was not silently substituted. The helper
also preserves the old parser's acceptance of syntactically valid `:60` fields;
it does not add an authoritative historical leap-second table.

A narrow repository-owned source patch removes the remaining transitive Chrono
reference from `promql-parser 0.11.1`. Only the upstream normalized manifest and
`src/parser/ast.rs` differ from the verified published source. The runtime source
change is confined to `EvalStmt`'s UTC diagnostic display; grammar, parsing,
validation, AST layouts and serde code are untouched. Display retains `+00:00`,
zero/three/six/nine fraction digits, pre-epoch conversion and extended-year sign
width. The package version remains 0.11.1 and the local patch is explicit in the
root manifest and lockfile. Publishing the patched package is disabled.

See [patch provenance, license, maintenance and removal criteria](../../vendor/promql-parser/ARTEMIS-PATCH.md).
The archive checksum matches the preexisting lock:
`66a8af6f5cd47af26d5447890e5e18ff5531e9daaf9c93ca2e9226d8f0a784c0`.
All 36 published files have recorded upstream SHA-256 values; the verifier
confirms only the two intended files changed. Original license/copyright/VCS and
published-lock records are retained. The published nested lock is provenance
only; Cargo uses the root workspace lock. No advisory metadata or package version
was forged, no new audit ignore was added, and unrelated locked registry package
versions were not updated by this migration.

## Verification and limits

Evidence is under `artifacts/datetime-20261121/`. The audit used database commit
`55e1c3dfbd834237a05bbbf7b50ba3b5be27b662` (last updated
`2026-11-21T10:28:03+01:00`) and a 291-package root lockfile. The policy audit exits
zero with vulnerability count zero and an empty warnings map. The preexisting
[bincode exception](dependency-exceptions.md) is unchanged and still needs its
own review; a clean policy audit does not mean there are no policy exceptions.

Checked:

- Shared parsing and four caller regressions cover offset/fraction precision,
  pre-epoch acceptance/rejection, signed-nanosecond boundaries, broad metrics
  calendar range, malformed dates and explicit leap normalization.
- A one-off differential executable linked existing cached Chrono 0.4.45
  artifacts and the new helper: 15 offset/fraction/pre-epoch/leap/malformed
  cases matched. This did not add Chrono back to any manifest or resolved lock.
- Original parser grammar, formatting, custom-function and serde tests pass,
  including the new precision/pre-epoch/extended-year display regressions.
  The parser suite has 125 unit tests, two custom-function integration tests,
  one serde integration test and five passing doctests; one existing example
  doctest remains intentionally ignored upstream.
- Workspace/all-target/all-feature Clippy with `-D warnings` and workspace
  formatting checks pass. The final locked all-feature workspace run passed
  357 tests with zero failures; one existing upstream doctest is ignored. Its
  log and command/exit metadata are alongside audit/dependency-tree artifacts.
- `verify-upstream.py` checks the archive hash, all 36 published-file hashes and
  the narrow patch footprint without a network fetch.

Runtime tests and Clippy were run on the existing macOS ARM Rust 1.99.1 toolchain.
An attempted offline all-target dependency-tree listing could not obtain an
uncached Linux `aya-obj` dependency; the saved dependency tree is host-targeted,
and no cross-target build or runtime validation is claimed. Root lock inspection
still confirms Chrono is absent from the resolved package list for every target.

Repository owners now carry the parser patch maintenance burden: recheck upstream
before a release candidate, review Time/parser advisories, preserve licenses and
archive provenance, rerun the original suites on updates, and remove the patch
once a reviewed upstream release supplies the maintained datetime dependency
with equivalent tested behavior. Physical-device RUM/replay, load/efficiency,
selective erase/restore, packaging/signing and remaining operational findings
retain their separate release gates. No pilot or deployment was performed.
