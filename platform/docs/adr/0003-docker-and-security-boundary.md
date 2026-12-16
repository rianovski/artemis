# ADR 0003: Docker-first development and local-only Phase 0 exposure

Date: 2026-11-04. Status: accepted; local Linux arm64 container execution validated.

## Decision

Use a multi-stage Debian-based Dockerfile. The compiler image and runtime base are
pinned by multi-platform digest. Development contains Rust checks and Python smoke
tests; runtime contains only the compiled agent, its config, and the base system.
Use glibc initially to avoid a second linker/runtime target while validating service
lifecycle. Measure musl/static or distroless alternatives before adopting them.

Compose starts only the health-only agent by default. Tools and benchmark metadata
capture use opt-in profiles. Test runs use the copied source in the test image;
development uses a source mount and named Cargo registry/target cache volumes.
No telemetry storage volume exists because Phase 0 persists no telemetry. Add and
test persistent volumes with the first durable backend.

The runtime is non-root, read-only, capability-free, and restricted by CPU/memory/
PID limits. Publish only host loopback. No privileged mode, host PID namespace,
Docker socket mount, eBPF capability, or cloud credentials are required.

Health endpoints use plaintext with no auth in Phase 0. The native default is
loopback; the container bind must be wildcard for port forwarding. Loopback port
publishing does not isolate other containers on its Compose network. Do not attach
untrusted workloads. Public deployment, TLS, credentials, authorization, tenant
isolation, and per-request admission limits are future gates before data ingestion
is described as production ready.

## Consequences

Native tests provide a fallback when Docker is absent, but cannot demonstrate image
builds, Linux behavior, container resource enforcement, or multi-architecture support.
The validation report must preserve this distinction. CI is configured to execute
container tests and runtime health checks on Linux amd64; a hosted run remains
pending. Local Linux arm64 tests, runtime health/isolation checks, and clean
container shutdown passed using Docker Engine in Colima on 2026-11-04.
Docker image digests fix base contents; apt index contents in the development stage
still vary, so benchmark manifests must record the actual built image digest.

## References

- [Compose service configuration](https://docs.docker.com/reference/compose-file/services/)
- [Docker multi-stage builds](https://docs.docker.com/build/building/multi-stage/)
