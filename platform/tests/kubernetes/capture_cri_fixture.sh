#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 2 ]]; then
    printf '%s\n' 'Usage: bash tests/kubernetes/capture_cri_fixture.sh KUBECONFIG OUTPUT_LOG' >&2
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
    raise SystemExit("capture requires the loopback Kind context kind-artemis-phase8")
'
docker inspect --format '{{ index .Config.Labels "io.x-k8s.kind.cluster" }}' artemis-phase8-control-plane |
    grep -qx artemis-phase8

pod=$(kube -n artemis create -f - -o jsonpath='{.metadata.name}' <<'YAML'
apiVersion: v1
kind: Pod
metadata:
  generateName: artemis-cri-
spec:
  restartPolicy: Never
  automountServiceAccountToken: false
  securityContext:
    runAsNonRoot: true
    runAsUser: 65532
    runAsGroup: 65532
    seccompProfile:
      type: RuntimeDefault
  containers:
  - name: emitter
    image: artemis-operations-test:phase8
    imagePullPolicy: Never
    command:
    - python3
    - -u
    - -c
    - "import sys; print('short-stdout', flush=True); print('long-start-' + 'x' * 17000 + '-end', flush=True); print('short-stderr', file=sys.stderr, flush=True)"
    securityContext:
      allowPrivilegeEscalation: false
      readOnlyRootFilesystem: true
      capabilities:
        drop: [ALL]
    resources:
      limits:
        cpu: 250m
        memory: 64Mi
YAML
)
trap 'kube -n artemis delete "pod/$pod" --ignore-not-found >/dev/null' EXIT
kube -n artemis wait --for=jsonpath='{.status.phase}'=Succeeded "pod/$pod" --timeout=60s >&2
uid=$(kube -n artemis get "pod/$pod" -o jsonpath='{.metadata.uid}')
[[ $uid =~ ^[0-9a-f-]{36}$ ]]
docker exec artemis-phase8-control-plane cat "/var/log/pods/artemis_${pod}_$uid/emitter/0.log" > "$output"
