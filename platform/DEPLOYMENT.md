# Deployment

## Local Docker deployment

```sh
make docker-test
make metrics-test
make gateway-test
make up
docker compose -f deploy/compose/compose.yaml ps
curl --fail http://127.0.0.1:8080/readyz
docker compose -f deploy/compose/compose.yaml logs -f artemis-agent
make down
```

`artemis-agent:dev` is built from the repository, not pulled as a published Artemis
image. Compose waits for readiness. Port 8080 is published on host loopback only.
Change the host side of the port mapping if occupied. The internal service binds
0.0.0.0:8080 using `/etc/artemis/agent.toml`.

The runtime runs as UID/GID 65532, without Linux capabilities, with no-new-privileges,
an init process, and a read-only root filesystem. Default runtime limits are 0.5
CPU, 128 MiB RAM, and 64 PIDs. These are development limits, not measured capacity
recommendations. Docker rotates JSON logs at 10 MiB with three files.

The default agent requires no data volume: its telemetry buffer is volatile. Named Compose volumes cache
Cargo registry/target data for the development profile. `make down` preserves those
caches. Do not use `down -v` casually when durable data volumes are later introduced.

## Configuration changes

Edit `configs/agent.docker.toml` and rebuild for the default image. To mount another
configuration, provide a Compose override with a read-only file mount to
`/etc/artemis/agent.toml`. The probe reads the same config as the service. Keep
`stop_grace_period` longer than `server.shutdown_timeout_secs` with at least a few
seconds of margin. Restart to apply listener, storage, credential and certificate
changes. On Unix, supported agent processing rules can be reloaded with `SIGHUP`;
see the [reload contract](OPERATIONS.md#reload-agent-processing-rules).

## Development tools

`development` and `test` are opt-in `tools` profile services. `benchmark` is an
opt-in metadata service. Neither is part of the default runtime. Their 2 CPU / 2 GiB
limits are build/test budgets, not production sizing.

## Release gates

The default Compose service is health-only. Metrics are opt-in using `[metrics]`;
see `configs/agent.metrics.toml` and the tested container profile in
`tests/compatibility/agent.toml`. A container metrics configuration needs a wildcard
internal bind and explicit `server.allow_remote_metrics=true`, with network access
restricted to trusted clients. Keep host port publication on loopback.

`make metrics-test` starts an isolated scrape source, agent, upstream Collector, and
SDK test driver without publishing host ports. It removes containers/network on exit.
For custom deployments, mount the chosen configuration read-only at
`/etc/artemis/agent.toml`; the health probe reads that same file. Configure the exact
export URL and keep the shutdown deadline below Compose's stop grace period.

The agent intake and backend services sit inside the trusted network. The TLS
gateway enforces credential-derived tenant access and bounded admission. The
[Kubernetes base](deploy/kubernetes/README.md) has a verified local Linux arm64
deployment and restart drill. The [Flatcar profile](deploy/flatcar/README.md)
covers native installation, Docker, upgrades and rollback. Image release and
host validation are tracked by architecture in the
[completion audit](docs/development/completion-audit.md).

## Gateway image

Build `--target gateway-runtime` from the same Dockerfile and mount a valid gateway
configuration read-only at `/etc/artemis/gateway.toml`. The image contains an example,
not an active credential configuration; startup fails closed until a real file is
provided. UID/GID 65532 runs the service. Apply the same read-only/capability/PID/
CPU/memory controls as the tested `deploy/compose/gateway-test.yaml` service.

Keep data and admin bindings separate and trusted. Non-loopback listeners need
their explicit config opt-in. The test stack uses private container HTTP and
fixture keys with no host-published ports. Use TLS for the gateway data listener
when traffic crosses the trusted boundary. See the
[security guidance](SECURITY.md).

## Metrics runtime

`make metrics-runtime-test` builds `metrics-runtime` and tests UID/GID 65532,
read-only root, dropped capabilities, a private Docker volume, acknowledged
write -> SIGKILL -> replacement container -> query, and clean shutdown. It creates
random temporary credentials and removes its validation volume afterward. This
is an isolated validation harness, not an operational volume deletion pattern.
The engine's native CLI and volume/config requirements are in
[the metrics API guide](docs/metrics-api.md). Configure a persistent private data
directory and mount a real config; no active config/credential is baked in.
