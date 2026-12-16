# Troubleshooting

## cargo or rustc is not found

The initial macOS environment had Rust installed outside PATH. Add it for the shell:

```sh
export PATH="$HOME/.cargo/bin:$PATH"
rustup show
cargo --version
```

Do not change the pinned compiler silently. rustup may download the exact toolchain
and rustfmt/Clippy components on the first run.

## Docker is not found or cannot reach its daemon

Use the [Colima setup](DEVELOPMENT.md#macos-with-colima) on macOS, then verify
`colima status`, `docker context show`, `docker version`, and `docker compose version`.
Run `colima start` if its VM is stopped. If Compose/Buildx are missing, check
`cliPluginsExtraDirs` in the Docker client config. The repository does not install or
start Docker automatically. `make check` and `make test` are native fallbacks; record
container validation as pending until `make docker-test` and `make up` pass.

## Native Rust/C dependency builds fail with a macOS SDK linker error

The initial host combined an Xcode 26.1.1 linker with a macOS 27 Command Line Tools
SDK. A native C dependency can fail with `unknown architecture` in
`libSystem.B.tbd`. Use an SDK matching the installed Xcode toolchain for that
build/install command, without changing global settings. On this host, for example:

```sh
SDKROOT=/Applications/Xcode-26.1.1.app/Contents/Developer/Platforms/MacOSX.platform/Developer/SDKs/MacOSX26.1.sdk cargo install cargo-audit --version 0.22.2 --locked
```

Adapt the path to the installed Xcode version; do not copy it to portable Cargo or
Docker configuration. Container CI uses Linux and does not need this workaround.

## Address is already in use

Stop the process using port 8080, change `server.bind` for native development, or
change the host port in a Compose override. An occupied port causes an explicit
nonzero startup exit. Tests use ephemeral ports to avoid normal development ports.

## Configuration is rejected

Run `--config PATH --check-config`. Unknown fields, invalid UTF-8, files over 64 KiB,
invalid IP/port, and deadlines outside 1..300 seconds fail. Hostnames are not bind
addresses. Consult `configs/agent.toml`; there is no environment interpolation or
reload. Parser error messages intentionally omit source values.

## Container is unhealthy

Inspect logs and run:

```sh
docker compose -f deploy/compose/compose.yaml exec -T artemis-agent artemis-agent --config /etc/artemis/agent.toml --healthcheck
```

The probe uses the internal config, not the published host port. Wildcard bind
addresses map to loopback for the probe. Confirm container limits and the listener.

## Grafana cannot query Artemis / OTLP returns 404

Grafana query/data-source APIs are still unimplemented. `/v1/metrics` is exposed
only when `[metrics]` is enabled, accepts binary protobuf rather than JSON, and
supports the subset in COMPATIBILITY.md. The health or self-metrics endpoint is not
a Grafana Prometheus data source.

## Metrics ingestion returns 400, 413, 429, or 503

400 indicates malformed/unsupported metric data; 413 exceeds the compressed/decoded
body or sample/structure limits. 429 indicates active-series count/key-byte budget;
503 indicates inflight/queue capacity or draining. Inspect `/metrics` counters and
configured limits. No partial records enter the queue on those errors. Unsupported
histograms, nested attributes, and scrape source job/instance conflicts fail explicitly.

## Ready endpoint fails while health remains good

With metrics enabled, an export failure sets readiness false until a later batch
succeeds. Check the configured downstream URL/service and export/drop/retry metrics.
HTTP 200 only means volatile buffer admission. Exhausted retries can drop accepted
data with a warning/counter; no persistent spool exists.

## A shutdown is killed by Docker

Check for a deadline error and ensure Compose's stop grace period exceeds the agent
deadline. Do not treat a forced kill as proof of graceful shutdown. When exporters
and storage are added, their drain/recovery behavior needs separate failure tests.
