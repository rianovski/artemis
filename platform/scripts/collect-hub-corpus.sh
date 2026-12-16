#!/bin/sh
# Collect the queries the Artemis hub actually serves, read-only.
#
#   PromQL  vmselect /api/v1/status/top_queries (every vmselect pod)
#   LogQL   loki-read "metrics.go" query log lines
#   TraceQL tempo query-frontend/querier request log lines (slow requests only)
#
# Usage: KUBECONFIG=<hub kubeconfig> scripts/collect-hub-corpus.sh <raw-dir> [since]
# Then:  python3 -I scripts/hub_corpus.py <raw-dir> tests/hub-corpus
#
# Nothing here writes to the cluster: kubectl get/logs/exec of wget GET only.
set -eu
out=${1:?raw output directory}
since=${2:-24h}
ns=artemis-hub
mkdir -p "$out"
: > "$out/loki.log"
: > "$out/tempo.log"
for p in $(kubectl -n "$ns" get pod -o name); do
  name=${p#pod/}
  case "$name" in
    artemis-vmselect-*)
      kubectl -n "$ns" exec "$name" -- wget -qO- \
        "http://127.0.0.1:8481/select/0/prometheus/api/v1/status/top_queries?topN=5000&maxLifetime=$since" \
        > "$out/vm-top-$name.json" ;;
    artemis-loki-read-*)
      kubectl -n "$ns" logs "$name" --since="$since" | grep 'metrics.go' >> "$out/loki.log" || true ;;
    artemis-tempo-query-frontend-*|artemis-tempo-querier-*)
      kubectl -n "$ns" logs "$name" --since="$since" | grep -E 'query stats|api/(search|metrics|v2/traces|traces)' >> "$out/tempo.log" || true ;;
  esac
done
ls -l "$out"
