# Development

## Environment

The primary workflow uses Linux containers with the Docker Compose plugin. Native Rust on
macOS/Linux is a fallback for iteration, not evidence of container compatibility.
Rust is pinned to 1.99.1; `rustup` installs it from `rust-toolchain.toml`. Python
3.10+ is used for standard-library-only process smoke tests and environment capture.

Run all examples from the repository root. Docker builds need network access to
the image registry, Rust distribution server, Debian mirrors, and crates.io.

## macOS with Colima

Use the Homebrew Docker CLI and Colima for a Linux Docker Engine on macOS:

```sh
brew install docker docker-compose docker-buildx colima
```

Homebrew installs Compose and Buildx in `/opt/homebrew/lib/docker/cli-plugins` on
Apple Silicon. Add that absolute path to the `cliPluginsExtraDirs` array in
`~/.docker/config.json`, preserving all existing keys. Back up the file before
editing it. Intel Homebrew installations use `/usr/local/lib/docker/cli-plugins`.

```sh
colima start --runtime docker --vm-type vz --cpus 4 --memory 4 --disk 40 --ssh-config=false
docker context show
docker version
docker compose version
docker buildx version
docker run --rm hello-world
```

This starts an arm64 Linux VM on Apple Silicon with 4 virtual CPUs, 4 GiB RAM, and
a 40 GiB data disk. The active Docker context is `colima`. Colima also creates a
separate root disk. Existing data-disk sizes cannot be reduced by changing this
command. The `--ssh-config=false` flag avoids adding entries to the host SSH config.

Use `colima stop` to release VM resources and `colima start` to resume the saved
configuration. Login autostart is not configured. Docker client plugin discovery
and Colima context activation are host settings; no `DOCKER_HOST` shell export is
needed. The setup was installed and tested on the development host on 2026-11-04.

## Container workflow

```sh
docker compose -f deploy/compose/compose.yaml --profile tools --profile benchmarks config --quiet
make docker-test
make metrics-test
make gateway-test
make up
make down
```

For mounted-source editing and cached builds:

```sh
docker compose -f deploy/compose/compose.yaml --profile tools run --build --rm development cargo check --workspace --locked
docker compose -f deploy/compose/compose.yaml --profile tools run --rm development cargo test --workspace --locked
```

The development container runs build tooling as its base image user (root). Runtime
hardening applies to `artemis-agent`, not interactive development. The source mount
is writable; use a trusted repository. Linux-created artifacts may be root-owned on
Linux hosts. Target and registry cache volumes are development caches, not storage.

The `.dockerignore` excludes host target outputs and secrets in `.env`. Never put
secrets into the build context. Test targets copy source and do not mount it.

## Native workflow

```sh
export PATH="$HOME/.cargo/bin:$PATH"
rustup show
make check
make test
make run
```

`make check` enforces rustfmt and Clippy warnings. `make test` runs the Rust tests,
builds the binary, then tests CLI and real network/process behavior. Tests need a
free ephemeral loopback port. All Cargo commands use the lockfile.

## Configuration

```sh
cargo run --locked -p artemis-agent -- --config configs/agent.toml --check-config
```

`--config PATH` selects TOML; the default is `configs/agent.toml`. `--check-config`
validates and exits. `--healthcheck` probes readiness using the configured address
(wildcard addresses map to loopback). Modes are mutually exclusive; unknown or
duplicate flags fail. `--help` and `--version` do not require a config file.

The file must be UTF-8, at most 65,536 bytes, with no unknown fields. Bind addresses
must be IP literals with nonzero ports, not multicast/broadcast. Shutdown deadlines
range from 1 to 300 seconds. Logging levels: error, warn, info, debug, trace. Missing
values use the defaults in `artemis-config`. A missing file fails startup.
The agent accepts `SIGHUP` for supported processing changes on Unix. See
[reloadable settings](OPERATIONS.md#reload-agent-processing-rules).

## Metrics pipeline configuration

Phase 1 adds optional `[metrics]`. Without it, only health routes are exposed.
`configs/agent.metrics.toml` demonstrates a local receiver and scrape target; neither
external service is started by that config. `tests/compatibility/agent.toml` is the
trusted-container profile used by `make metrics-test`.

Set `metrics.exporter_url` to the exact OTLP HTTP metrics URL, including its path.
HTTPS verifies public roots normally; credentials, query strings, fragments, and
redirects are unsupported. Non-loopback HTTP requires `allow_insecure_http=true`.
Metrics ingress on a non-loopback bind additionally requires
`server.allow_remote_metrics=true`. Do not use those overrides for public exposure.

`metrics.filter` provides `include_names`, `drop_names`, and `required_labels`.
Names match exactly; required labels match scalar strings on points. Multiple
`[[metrics.scrape]]` entries need url/job and optional interval_ms (default 15000).
No source job/instance label conflicts are accepted. See
[ADR 0004](docs/adr/0004-metrics-agent-pipeline.md) for all limit defaults and contracts.

The upstream test profile installs pinned Python SDK/exporter packages only into
its test image. They are not part of the production agent image. Collector is also
a test dependency, not a new production requirement.

## Gateway configuration

Copy `configs/gateway.example.toml` to `configs/gateway.toml`, generate a real random
bearer key, and replace the zero verifier. The example verifier does not grant access
to any documented token. Keep the plaintext client key in a protected file:

```sh
mkdir -p artifacts
umask 077
python3 -c 'import secrets; print(secrets.token_urlsafe(32))' > artifacts/local-gateway.token
cargo run --locked -p artemis-gateway -- --hash-token < artifacts/local-gateway.token
```

Put only the printed SHA-256 verifier in the tenant's `token_sha256` setting. Never
use the known compatibility fixture keys outside tests. Configure the exact allowed
OTLP paths and upstream URLs, then run:

```sh
cargo run --locked -p artemis-gateway -- --config configs/gateway.toml --check-config
cargo run --locked -p artemis-gateway -- --config configs/gateway.toml
```

Data uses port 4318; admin uses 8081, both loopback by default. Configure a real
receiver before sending telemetry; the gateway does not create an upstream agent or
backend. `make gateway-test` creates two real Collector destinations and an upstream
SDK client with explicit test credentials, runs identity/rate/routing checks, then
cleans up the stack. See ADR 0005 for acknowledgement and quota semantics.

## Dependencies and checks

```sh
cargo metadata --locked --format-version 1 > /tmp/artemis-dependencies.json
cargo install cargo-audit --version 0.22.2 --locked
cargo audit --deny warnings
```

Review new dependencies using ADR 0002: runtime/compile costs, feature scope,
maintenance, advisories, license metadata, portability, and operating burden. Do not
edit Cargo.lock manually. CI runs Linux container checks and a separate advisory
audit. Neither a queued workflow nor a checked-in workflow constitutes a passing run.
