# ADR 0001: Incremental workspace and single-node-first design

Date: 2026-11-04. Status: accepted for Phase 0.

## Context

The long-term platform spans collection, routing, four storage/query backends, and
eBPF. Generating those components simultaneously would hide durability and
compatibility gaps behind untested scaffolding.

## Decision

Use the project prefix `artemis`, a Cargo workspace, and independently deployable
service binaries. Create only `artemis-config` and `artemis-agent` in Phase 0. A
configuration library has immediate validation tests and a service consumer. The
agent health service makes image lifecycle and process behavior testable.

Keep existing Grafana external. Use standard telemetry protocols rather than a new
wire format. Do not implement distributed clustering before single-node storage
recovery works. New crates require concrete responsibilities and tests.

## Alternatives

One monolith would simplify early linking but obscure deployment boundaries. A
crate for every proposed module would increase maintenance with no behavior to
validate. Forking all upstream backends would not meet the incremental Rust design.

## Consequences

There are no placeholder gateway/storage services or simulated data planes. Phase 0
is deliberately insufficient for telemetry use. Milestone gates control when
compatibility and durability claims may be introduced.
