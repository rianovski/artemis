#!/bin/sh
# Compare the replacement itself, excluding the old exporter it also scrapes.
set -eu
cd "$(dirname "$0")/.."
cargo run --quiet -p artemis-compare -- \
  --prometheus "${ARTEMIS_COMPARE_PROMETHEUS:-http://127.0.0.1:19190}" \
  --baseline lab-k3s --candidate lab-k3s-next \
  --producer node:flows --candidate-match 'artemis_collector="ebpf-flows"' \
  --coverage 'unified_pixie_(conn|http|flows)_.*' "$@"
