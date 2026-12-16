#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 2 ]]; then
    echo "usage: tests/kubernetes/validate.sh KUBECONFIG OUTPUT_DIRECTORY" >&2
    exit 2
fi

config=$1
output=$2
context=${ARTEMIS_KIND_CONTEXT:-kind-artemis-phase8}
kube() { kubectl --kubeconfig "$config" --context "$context" "$@"; }

kube config view --minify -o json | python3 -c '
import json, sys
from urllib.parse import urlsplit
view = json.load(sys.stdin)
host = urlsplit(view["clusters"][0]["cluster"]["server"]).hostname
if view["current-context"] not in ("kind-artemis-phase8", "kind-artemis-resilience") or host not in ("127.0.0.1", "localhost", "::1"):
    raise SystemExit("validation requires a disposable loopback Artemis Kind context")
'
if [[ -n $(kube get namespace artemis --ignore-not-found -o name) ]]; then
    echo "validation requires a fresh artemis namespace" >&2
    exit 1
fi
mkdir -p "$output"
chmod 0700 "$output"
python3 tests/kubernetes/fixtures.py "$output/fixtures"
fixtures="$output/fixtures"

kube apply -f deploy/kubernetes/namespace.yaml
kube apply --dry-run=server -k deploy/kubernetes > "$output/server-dry-run.log"
kube -n artemis create secret generic artemis-config --from-file="$fixtures/config"
kube -n artemis create secret generic artemis-gateway-upstreams --from-file="$fixtures/upstreams"
kube -n artemis create secret generic artemis-agent-export --from-file="$fixtures/agent"
kube -n artemis create secret generic artemis-validation-credentials --from-file="$fixtures/probe"
kube -n artemis create secret tls artemis-gateway-tls --cert="$fixtures/tls.crt" --key="$fixtures/tls.key"
kube -n artemis create configmap artemis-gateway-trust --from-file=ca.crt="$fixtures/ca.crt"
kube -n artemis create configmap artemis-validation-probe --from-file=probe.py=tests/kubernetes/probe.py --from-file=load.py=tests/kubernetes/load.py --from-file=resilience.py=tests/kubernetes/resilience.py
kube apply -k deploy/kubernetes

for kind in metrics traces logs profiles; do
    kube -n artemis rollout status "statefulset/artemis-$kind" --timeout=120s
done
for kind in agent gateway; do
    kube -n artemis rollout status "deployment/artemis-$kind" --timeout=120s
done
kube -n artemis apply -f tests/kubernetes/probes.yaml
kube -n artemis wait --for=condition=Ready pod/artemis-validation pod/artemis-denied --timeout=90s
kube -n artemis exec artemis-validation -- python3 /probe/probe.py seed | tee "$output/seed.json"
kube -n artemis exec artemis-denied -- python3 /probe/probe.py denied | tee "$output/network-denial.json"

volumes() {
    kube -n artemis get pvc -o json | python3 -c '
import json, sys
items = json.load(sys.stdin)["items"]
assert len(items) == 4 and all(item["status"]["phase"] == "Bound" for item in items)
print(json.dumps({item["metadata"]["name"]: [item["metadata"]["uid"], item["spec"]["volumeName"]]
                  for item in items}, sort_keys=True))
'
}

volumes > "$output/pvc-before.json"
for kind in metrics traces logs profiles; do
    pod="artemis-$kind-0"
    before=$(kube -n artemis get "pod/$pod" -o jsonpath='{.metadata.uid}')
    kube -n artemis delete "pod/$pod" --timeout=90s
    kube -n artemis rollout status "statefulset/artemis-$kind" --timeout=120s
    after=$(kube -n artemis get "pod/$pod" -o jsonpath='{.metadata.uid}')
    [[ "$before" != "$after" ]]
    printf '%s\t%s\t%s\n' "$pod" "$before" "$after" >> "$output/pod-replacements.tsv"
done
volumes > "$output/pvc-after.json"
cmp "$output/pvc-before.json" "$output/pvc-after.json"
kube -n artemis exec artemis-validation -- python3 /probe/probe.py verify | tee "$output/after-replacement.json"

restore_metrics() { kube -n artemis scale statefulset/artemis-metrics --replicas=1; }
trap restore_metrics EXIT
kube -n artemis scale statefulset/artemis-metrics --replicas=0
kube -n artemis wait --for=delete pod/artemis-metrics-0 --timeout=90s
kube -n artemis exec artemis-validation -- python3 /probe/probe.py outage | tee "$output/outage.json"
restore_metrics
trap - EXIT
kube -n artemis rollout status statefulset/artemis-metrics --timeout=120s
volumes > "$output/pvc-after-outage.json"
cmp "$output/pvc-before.json" "$output/pvc-after-outage.json"
kube -n artemis exec artemis-validation -- python3 /probe/probe.py verify | tee "$output/after-outage.json"
kube -n artemis get pod,pvc,networkpolicy -o wide > "$output/resources.txt"
