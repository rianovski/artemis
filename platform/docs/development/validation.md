# Phase 0 validation record

Date: 2026-11-04 (Asia/Jakarta). Workspace began empty.

This is the historical Phase 0 record. See [Phase 1 validation](phase-1-validation.md)
for the current metrics pipeline, lockfile audit, and upstream tests.

## Environment

- Native host: macOS (Darwin 27.0.0), arm64, Apple M5, 10 visible logical CPUs,
  24 GiB visible memory. Physical storage type is unrecorded.
- Rust and Cargo: pinned 1.99.1; installed in `~/.cargo/bin`, initially outside PATH.
- Docker CLI 29.9.2, Compose 5.6.1, Buildx 0.38.1, Colima 0.10.3, and Lima 2.2.1
  were installed through Homebrew after the initial native checks.
- Docker Engine 29.5.2 runs inside Colima's Ubuntu 24.04.4 LTS arm64 VM using
  Apple's Virtualization framework and VirtioFS. VM settings: 4 CPUs, 4 GiB RAM,
  40 GiB data disk, and Colima's separate default 20 GiB root disk.
- The active Docker context is `colima`. No Docker Desktop was installed. Login
  autostart was not configured. Existing Docker client settings were preserved;
  the original config was backed up before adding Homebrew's plugin directory.
- A local Git repository was initialized on `main`; no commit, remote, or hosted CI
  run has been created.

## Executed checks

| Command | Result |
| --- | --- |
| `cargo generate-lockfile` | Passed; 70 dependency packages locked |
| `cargo fmt --all --check` | Passed, including through `make check` |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | Passed |
| `cargo test --workspace --locked` | Passed: 7 config tests + 4 HTTP API tests |
| `cargo build --workspace --locked` | Passed |
| `python3 tests/integration/smoke.py target/debug/artemis-agent` | Passed: CLI/config failures, actual HTTP, live/dead probe, bind conflict, SIGTERM/SIGINT |
| `make check` / `make test` | Passed, including compiled-process smoke tests |
| `cargo audit --deny warnings --json` | Passed: 0 vulnerabilities, 0 warnings; cargo-audit 0.22.2 |
| `python3 benchmarks/environment.py` | Passed; metadata only, measurements explicitly null |
| Compose schema validation | Passed against upstream compose-spec JSON schema using PyYAML/jsonschema |
| CI YAML and local Markdown link validation | Passed; both jobs parse and all relative documentation links resolve |
| `docker run --rm hello-world` | Passed on Linux arm64 |
| `docker compose ... config --quiet` with all profiles | Passed with the installed Compose plugin |
| `make docker-test` | Passed in Linux arm64 container: formatting, Clippy, 11 Rust tests, build, real HTTP/CLI/probe/signal smoke |
| `make up` | Passed: release runtime image built, container healthy |
| Host HTTP health/readiness and runtime inspection | Passed: HTTP 200, correct JSON, UID 65532, non-writable config, read-only rootfs, dropped capabilities, no-new-privileges, loopback port, configured CPU/RAM/PID limits |
| Development profile with source/cache mounts | Passed: `cargo check --workspace --locked` |
| Benchmark image build and metadata command | Passed: Linux/aarch64 JSON environment metadata, pinned compiler, no measurements |
| Container stop and `make down` | Passed: SIGTERM clean shutdown, exit 0, no OOM; test containers/network removed |

## Remaining evidence

The local Linux arm64 container gate now passes. The CI workflow is prepared for
Linux amd64 container tests and an advisory audit, but no hosted workflow has run;
Linux amd64 remains unverified. No image vulnerability scan or sustained resource
exhaustion test was performed. No protocol compatibility, performance, storage
durability, tenant isolation, TLS, or production-readiness claim follows from these
foundation tests.

The raw [container validation record](container-validation-2026-11-04.json) includes
the runtime image ID, component versions, HTTP responses, configured runtime
restrictions, and clean shutdown result. Full local logs are in the ignored
`artifacts/` directory. Docker/Colima remain running and ready for use; Artemis
test containers and their Compose network were removed. Development cache volumes
and built images remain for subsequent builds.

## Audit evidence and tooling workaround

The raw [dependency audit](../security/dependency-audit-2026-11-04.json) records
RustSec commit `965bf9ad083b58e6340d65829d85217b18be9290`. The lockfile has 72
packages including the two workspace packages (70 external dependencies). No
advisories were ignored. This is a point-in-time check, not a security audit of
the application or container image.

Installing cargo-audit initially failed in its native C dependency because the
selected macOS 27 Command Line Tools SDK was incompatible with the active Xcode
26.1.1 linker. Re-running the tool installation with `SDKROOT` pointing to Xcode's
26.1 SDK succeeded. That override applied only to the command; host settings and
repository build configuration were not changed. The auditor was installed under
`/tmp/artemis-phase0-tools`, not added to the project dependencies.

Compose schema validation checks document structure only. The later container runs
provide separate evidence for image execution, Compose behavior, runtime UID,
readiness, and Linux signal handling. Resource configuration was checked through
Docker inspect; this is not a capacity or stress benchmark.
