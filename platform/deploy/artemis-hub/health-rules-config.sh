#!/bin/sh
# Builds the ConfigMap artemis-health-rules (artemis-hub) from
# deploy/rules/artemis-hub-health.yml; artemis-ruler reads it beside the
# hub's own rule ConfigMaps (ruler.yaml) and reloads it within 30 s.
#
#   sh deploy/artemis-hub/health-rules-config.sh
set -eu
RULES="$(dirname "$0")/../rules/artemis-hub-health.yml"
kubectl -n artemis-hub create configmap artemis-health-rules \
  --from-file=artemis-hub-health.yml="$RULES" \
  --dry-run=client -o yaml | kubectl apply -f -
