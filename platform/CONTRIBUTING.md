# Contributing

Artemis is proprietary. Only people with the copyright holder's written
permission may develop it: see [LICENSE](LICENSE). Pull requests from anyone
else are not accepted.

Keep changes within the active milestone in the [roadmap](docs/development/roadmap.md).
Open an ADR for significant dependencies, durability/protocol contracts, storage
formats, or deployment changes. Do not introduce empty crates for planned features.

Use stable Rust, `cargo fmt`, and Clippy without warnings. Workspace code forbids
unsafe Rust. If a future kernel/FFI boundary requires unsafe, isolate it, document
the invariant, and review the workspace policy explicitly. Avoid panics in ordinary
operational paths; tests may use assertions and unwraps. Use typed errors and
structured logs without payload/config secrets.

Every queue requires item and byte bounds; every network operation requires timeout
and cancellation behavior. Define retry and acknowledgement semantics before adding
ingestion. Prefer small modules and direct code over speculative abstraction.

Run `make check`, `make test`, and `make docker-test`. New API behavior needs tests
covering invalid inputs and unsupported routes. Storage/encoding changes need
property tests, corruption and crash-recovery tests. Performance-sensitive changes
need a reproducible benchmark, raw results, and a stated correctness invariant.
Do not create tests that merely duplicate implementation or assert guessed numbers.

Describe the concrete resulting behavior, why it is needed, tests actually run,
and remaining limitations in each change. Report compatibility only for tested
subsets and measured performance only for recorded workloads. Update documentation
and CHANGELOG.md when externally observable behavior changes.
