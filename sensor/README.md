# artemis-sensor

The Artemis Sensor in Rust: one small static binary that collects everything
Artemis Insight shows, and replaces today's agent bundle
(Alloy, kube-state-metrics, Pixie, the two exporters, …) without losing a
metric. The plan, with its phases and resource budget, is
[docs/PLAN.md](docs/PLAN.md); current progress is in `docs/phase*.md`.

| Crate | What it is |
|---|---|
| `crates/agent` | The agent binary (`artemis-sensor`) |
| `crates/contract` | The metric contract, from `contract/metrics.json` |
| `crates/compare` | `artemis-compare`, the gate between the old agent and the new one |

```bash
cargo test                      # all crates
sh bpf/test.sh                  # flow accounting with mocked kernel helpers
sh bpf/build.sh                 # rebuild the embedded Linux BPF object
sh scripts/build.sh             # static linux/amd64 binaries (musl)
sh scripts/build-image.sh v0.x  # signed image on ghcr.io/rianovski
sh scripts/compare-flows.sh     # direct eBPF output; phase 3 still fails this gate
```

## Private registry

Releases are private packages on `ghcr.io/rianovski`. Artemis Insight reads them
with `ARTEMIS_REGISTRY_USERNAME` and `ARTEMIS_REGISTRY_TOKEN` (read access only)
and offers updates. Hosts download theirs through Artemis Insight, with a link
that expires after 15 minutes, so its address needs a certificate from a public
CA. A cluster pulls the image itself: name a pull secret in the chart's
`imagePullSecrets`.

## Signed releases

Agent images and host packages are signed with an Ed25519 key that stays with
whoever publishes them. The agent checks an update against the public keys
built into it (`crates/release/keys.txt`) before installing it, and Artemis
Insight checks a host package before handing it out. A signature covers what
is released, its version and its digest. It is published as an annotation of
the tag `vX.Y.Z.sig` next to the release.

Signing is on since 0.21.0: `keys.txt` holds the public key. Without a key in it,
nothing is signed or checked. To set it up with another key:

1. Make the key on the machine that publishes, and store a copy offline. It
   cannot be made again, and a new one means reinstalling every agent:
   `mkdir -p ~/.config/artemis && cargo run -p artemis-release -- keygen ~/.config/artemis/release-key`
2. Add the printed line to `crates/release/keys.txt` and copy that file to
   `insight/api/internal/observability/artemis/release_keys.txt` (a test
   compares them).
3. Release as usual. `build-image.sh` and `package-host.sh` sign with that
   file, or the one `ARTEMIS_RELEASE_KEY` names, and stop before building
   when the key is missing or is not one of `keys.txt`.

Agents from before that release do not check, so they update to it as they
always did. From then on an unsigned or changed update is refused, and the
reason is shown with the cluster or host in Artemis Insight. A mirror of the
registry has to copy the `.sig` tags too. An agent takes a version Artemis
Insight already offers, so the new Artemis Insight goes out before the first
signed agents: an older one does not pass signatures on.

To replace the key, add the new public key next to the old one, release that
with the old key, and sign with the new one from the next release.
