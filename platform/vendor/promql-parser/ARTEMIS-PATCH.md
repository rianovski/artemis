# Artemis maintenance patch: promql-parser 0.11.1

Maintainer: Artemis repository owners. Applied 2026-11-21. This is a local source
patch, not a new upstream release or an advisory exception.

The exact published `promql-parser 0.11.1` crate was extracted from Cargo's cache
only after its SHA-256 matched the preexisting root lockfile:

```
66a8af6f5cd47af26d5447890e5e18ff5531e9daaf9c93ca2e9226d8f0a784c0
```

The archive's unchanged `.cargo_vcs_info.json` identifies upstream commit
[`5af6b808a905837273dc495550de688be5c9473d`](https://github.com/GreptimeTeam/promql-parser/tree/5af6b808a905837273dc495550de688be5c9473d).
Upstream `main` still resolved to that commit on 2026-11-21, and its
[manifest](https://github.com/GreptimeTeam/promql-parser/blob/5af6b808a905837273dc495550de688be5c9473d/Cargo.toml)
still depends on Chrono. The published package version remains `0.11.1`; the root
`[patch.crates-io]` entry transparently selects this local source.

`LICENSE` and upstream copyright headers remain unchanged (Apache-2.0).
`UPSTREAM-SHA256SUMS` records each published file before patching.
`Cargo.toml.orig`, `.cargo_vcs_info.json`, and the published `Cargo.lock` remain
unchanged provenance records. The vendored `Cargo.lock` is not the resolved
Artemis dependency graph: as a workspace member, this package uses the root
`Cargo.lock`. Root lock resolution, SBOM generation and audit must use that root
lock. The retained original metadata is not a declaration that the old Chrono
resolution is still used.

Only two published files changed:

- `Cargo.toml`: replace Chrono with the already locked Time 0.3.55, enable its
  std/parsing/large-dates features, and set `publish = false`. Workspace membership
  permits the original parser/serde suites to run against the root lock.
- `src/parser/ast.rs`: replace Chrono only in `EvalStmt`'s UTC diagnostic display
  and its existing test constructor. The formatter preserves the UTC `+00:00`
  suffix, Chrono's zero/three/six/nine fractional digits, pre-epoch instants, and
  signed extended-year width. Added regressions cover these cases. Large-dates
  preserves the old formatter's extended-year use; values beyond Time's calendar
  range report `fmt::Error` rather than panicking during conversion.

The lexer, grammar, parsing/validation, AST structures, query behavior and serde
implementation have no edits. Existing grammar, custom-function, display and
serialization tests run unchanged. No dependency versions were renamed to evade
an advisory, no audit metadata was forged, and no new advisory ignore was added.

To verify the original archive and patch footprint without network access:

```sh
python3 vendor/promql-parser/verify-upstream.py \
  --archive /path/to/cargo/registry/cache/promql-parser-0.11.1.crate
cargo test --locked -p promql-parser --features ser
```

The migration removes the Chrono maintenance finding
[RUSTSEC-2026-0543](https://rustsec.org/advisories/RUSTSEC-2026-0543.html) from the
actual dependency graph. It does not transfer upstream maintenance promises to
Artemis. Repository owners now maintain this patch: review parser and Time
advisories, rerun original and regression suites on upgrades, and verify archive
checksums/licenses. Recheck upstream before the release candidate and at every
parser update. Remove the local patch when a reviewed upstream release provides
a maintained datetime dependency and preserves the tested API/display/serde
behavior. The independent existing bincode exception remains under its own review
and deadline in `docs/security/dependency-exceptions.md`.
