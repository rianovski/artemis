#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 2 ]]; then
    echo "usage: tests/kubernetes/load.sh KUBECONFIG OUTPUT_DIRECTORY" >&2
    exit 2
fi

config=$1
output=$2
kube() { kubectl --kubeconfig "$config" --context kind-artemis-phase8 "$@"; }

kube config view --minify -o json | python3 -c '
import json, sys
from urllib.parse import urlsplit
view = json.load(sys.stdin)
host = urlsplit(view["clusters"][0]["cluster"]["server"]).hostname
if view["current-context"] != "kind-artemis-phase8" or host not in ("127.0.0.1", "localhost", "::1"):
    raise SystemExit("load requires the loopback Kind context kind-artemis-phase8")
'
mkdir "$output"
for run in 1 2 3 4 5; do
    docker exec artemis-phase8-control-plane crictl stats -o json > "$output/$run-runtime-before.json"
    kube -n artemis exec artemis-validation -- python3 /probe/load.py --workers 24 --require-throttling > "$output/$run-load.json"
    docker exec artemis-phase8-control-plane crictl stats -o json > "$output/$run-runtime-after.json"
    sleep 1.25
done
