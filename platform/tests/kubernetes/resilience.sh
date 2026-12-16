#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 2 ]]; then
    echo "usage: tests/kubernetes/resilience.sh KUBECONFIG OUTPUT_DIRECTORY" >&2
    exit 2
fi

config=$1
output=$2
context=${ARTEMIS_KIND_CONTEXT:-kind-artemis-phase8}
kube() { kubectl --kubeconfig "$config" --context "$context" -n artemis "$@"; }
kube config view --minify -o json | python3 -c '
import json, sys
from urllib.parse import urlsplit
view = json.load(sys.stdin)
host = urlsplit(view["clusters"][0]["cluster"]["server"]).hostname
if view["current-context"] not in ("kind-artemis-phase8", "kind-artemis-resilience") or host not in ("127.0.0.1", "localhost", "::1"):
    raise SystemExit("resilience requires a disposable loopback Artemis Kind context")
'

mkdir "$output"
kube wait --for=condition=Ready pod/artemis-validation --timeout=30s
kube get statefulset,deploy,pod -o wide > "$output/initial-resources.txt"
backend=
restore() {
    if [[ -n $backend ]]; then
        kube scale "statefulset/artemis-$backend" --replicas=1
    fi
}
trap restore EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

volumes() {
    kube get pvc -o json | python3 -c '
import json, sys
items = json.load(sys.stdin)["items"]
assert len(items) == 4 and all(item["status"]["phase"] == "Bound" for item in items)
print(json.dumps({item["metadata"]["name"]: [item["metadata"]["uid"], item["spec"]["volumeName"]]
                  for item in items}, sort_keys=True))
'
}

probe() {
    kube exec artemis-validation -- python3 /probe/resilience.py "$1" "$backend" > "$output/$backend-$1.json"
}

now_ns() { python3 -c 'import time; print(time.monotonic_ns())'; }

volumes > "$output/volumes-before.json"
for kind in metrics traces logs profiles; do
    backend=$kind
    pod="pod/artemis-$backend-0"
    before=$(kube get "$pod" -o jsonpath='{.metadata.uid}')
    probe before
    kube scale "statefulset/artemis-$backend" --replicas=0
    kube wait --for=delete "$pod" --timeout=90s
    # Allow the headless Service's cached record to expire before probing.
    kube exec artemis-validation -- python3 -c '
import socket, sys, time
for _ in range(80):
    try:
        socket.getaddrinfo(sys.argv[1], None)
    except socket.gaierror as error:
        if error.errno == socket.EAI_NONAME:
            break
    time.sleep(0.25)
else:
    raise SystemExit("service DNS still advertises an endpoint")
' "artemis-$backend"
    probe during
    recover_start=$(now_ns)
    restore
    kube rollout status "statefulset/artemis-$backend" --timeout=120s
    kube exec artemis-validation -- python3 -c '
import socket, sys, time
for _ in range(80):
    try:
        if socket.getaddrinfo(sys.argv[1], None):
            break
    except socket.gaierror:
        pass
    time.sleep(0.25)
else:
    raise SystemExit("service DNS has no endpoint after rollout")
' "artemis-$backend"
    after=$(kube get "$pod" -o jsonpath='{.metadata.uid}')
    printf '%s\t%s\n' "$backend" "$(( $(now_ns) - recover_start ))" >> "$output/recovery-ns.tsv"
    [[ "$before" != "$after" ]]
    printf '%s\t%s\t%s\n' "$backend" "$before" "$after" >> "$output/pod-replacements.tsv"
    volumes > "$output/$backend-volumes-after.json"
    cmp "$output/volumes-before.json" "$output/$backend-volumes-after.json"
    probe after
    probe verify
    backend=
done
