# AGENTS.md

Guidance for coding agents in this repository. `CLAUDE.md` carries the same
text; change both together.

## What this is

The Artemis Sensor, rewritten in Rust (plan: `docs/PLAN.md`, approved
2026-10-26). It sends to the existing Artemis hub (`/agent/otlp`,
`/agent/logs/otlp`, mTLS with the collector certificates). The hub is read
by Artemis Insight (repository `console`,
`services/core-api/internal/artemis`).

## Rules

- **Nothing is cut.** Every capability and metric today's agent has stays.
  `contract/metrics.json` is the list; `artemis-compare` is the gate. A change
  that makes it fail does not ship.
- **Resource budget**, in `docs/PLAN.md`. The budget is a target; the gate
  is "never heavier than today's agent". Measure with the agent's own
  `artemis_sensor_*` metrics.
- **Same names and labels** as the series Artemis Insight reads. Renaming a
  metric means changing Artemis Insight first.
- **Shadow mode.** While a phase is being proven, the agent reports as
  cluster `lab-k3s-next` and never doubles the real workspace.
- **No address leaves the agent** in labels or messages that pages show:
  mask IPs, host names and node names, as the phase 11 exporters do.
- Kernels in use: 4.18 (Rocky 8), 5.4 (Ubuntu 20.04), 5.14 and 5.15. BTF is
  on every node. The cgroup mode is mixed (v1 and v2); support both.
- Hub changes are separate phases that need the user's go-ahead.
- **System namespaces send nothing** (`src/system.rs`, user's choice
  2026-11-05): Kubernetes, cloud node agents, policy engines and security
  agents (Cortex XDR and the like) — no metrics, pod tags, logs, profiles,
  spans, flows they open, object state or events. The list's default is in
  the binary (an auto-update swaps only the image); `ARTEMIS_SYSTEM_NAMESPACES`
  / chart `agent.systemNamespaces` replaces it, `none` sends everything.
- **Namespace choice per cluster** (0.16.0, user's request 2026-11-11): an
  administrator picks in Artemis Insight (Manage Observability › Clusters)
  all, only some, or all but some namespaces. The controller writes the
  choice as annotation `artemis.example.com/namespaces` on its own Deployment
  (metadata only, no rollout); Kubernetes copies it to the ReplicaSet, which
  every agent may already list, so `system::follow_policy` reads it every
  30 s with no chart change and no restart. `system::sent(ns)` is the one
  check every signal uses (system list first, then the choice; "" = no pod,
  always sent); a new signal that names a pod must call it. The cluster agent
  sends `artemis_cluster_namespace_pods{namespace,system,sent}` for every
  namespace (names and counts only) so Artemis Insight can offer the ones
  left out; agents report `artemis_sensor_namespace_policy_revision`.

- **One TLS provider.** Build every rustls config with `export::provider()`
  (aws-lc-rs, X25519MLKEM768 first), never `rustls::crypto::ring`: ring has no
  post-quantum key exchange. The agent's traffic is post-quantum only when the
  hub's edge also supports the group (nginx: built with OpenSSL 3.5 or newer).

## Building

- **Toolchain.** rustup stable, with the target
  `x86_64-unknown-linux-musl`. `scripts/build.sh` links with `rust-lld`, or
  with `cargo zigbuild` when it is installed (needed once a crate has C
  code).
- **Images.** Built `FROM scratch` on jump2 and pushed to
  `registry.example.com/platform/artemis-sensor` (`scripts/build-image.sh`).
- **Host packages (phase 18).** `scripts/package-host.sh` builds the Linux
  VM package (musl) and the Windows package (`x86_64-pc-windows-gnu` with
  `cargo zigbuild`) and pushes both as one image index to
  `registry.example.com/artemis/artemis-sensor-host:vX.Y.Z`
  (`scripts/push-host-release.py`, registry auth from
  `registry-config.json`). Enrolled hosts update themselves to the newest
  tag, so a tag is never pushed twice; `--dry-run` builds without pushing.
  Both scripts sign the release once `crates/release/keys.txt` holds a key
  (README, "Signed releases").
  Clippy covers both targets: `cargo clippy --target
  x86_64-unknown-linux-musl --target x86_64-pc-windows-gnu`.
- **Validation.** `cargo fmt --check`, `cargo clippy -- -D warnings`,
  `cargo test`.

## Cluster access

The default kube context on this Mac is an unrelated EKS production cluster.
Always pass the lab-k3s kubeconfig, through the tunnel via jump2.
