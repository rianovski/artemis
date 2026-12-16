# artemis-rw-bridge

The Artemis hub's remote-write entry for its VictoriaMetrics cluster. The Rust
agent sends Prometheus Remote Write 2.0, which VictoriaMetrics does not accept
(it answers 204 and stores nothing), so this bridge translates 2.0 bodies to
1.0 and passes 1.0 bodies through. The store's status goes back to the sender
unchanged, so the agent's retry still sees every failure. Native histograms and
exemplars cannot be carried by 1.0 and are counted on `/metrics` as dropped.

Env: `ARTEMIS_BRIDGE_LISTEN` (default `0.0.0.0:8490`), `ARTEMIS_BRIDGE_UPSTREAM`
(required), `ARTEMIS_BRIDGE_CONCURRENCY` (translations at once, default 4).
Memory is bounded by the concurrency: a slot is held from translation until
the store answers.

Deployed by the artemis-hub chart (1.5.0+, `victoriaMetrics.bridge`). Build and
push the image with `scripts/build-image.sh`; it refuses an existing tag.
