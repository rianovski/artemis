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
sh scripts/build-image.sh v0.x  # image on registry.example.com, built on jump2
sh scripts/compare-flows.sh     # direct eBPF output; phase 3 still fails this gate
```
