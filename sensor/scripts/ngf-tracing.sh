#!/bin/sh
# ngf-tracing.sh NAMESPACE...: prints the manifests that make NGINX Gateway
# Fabric start or continue a W3C trace on every HTTPRoute in those namespaces
# and send its spans to the Artemis Sensor on the same node. Nothing is applied:
# review the output, then `kubectl apply -f`. Read-only kubectl access is
# enough to run it.
#
#   - Service artemis/artemis-intake: the agent's OTLP gRPC intake (host network,
#     :34317), kept on the caller's node (internalTrafficPolicy: Local), so
#     each span gets its pod's Kubernetes metadata from the agent.
#   - The NginxProxy patch: NGF's exporter, pointed at that Service. It applies
#     to every Gateway of the class, and NGF reloads nginx without a restart.
#   - ObservabilityPolicy per 16 HTTPRoutes (the CRD's limit): every request is
#     traced (ratio 100) and `propagate` passes an incoming traceparent on, or
#     starts one, so the backend's server span joins the gateway's trace.
#
# NGF 2.6 rejects every ObservabilityPolicy, in every namespace, while any one
# targeted route shares hostname:port/path with another route (wildcard hosts
# count). Leave such routes out with NGF_SKIP="ns/route ns/route ...".
#
# Cost: a span per request built and batched inside nginx, on the gateway pods
# only. Application pods are not touched.
set -e
[ $# -gt 0 ] || { echo "usage: $0 NAMESPACE..." >&2; exit 1; }

cat <<'YAML'
apiVersion: v1
kind: Service
metadata:
  name: artemis-intake
  namespace: artemis
spec:
  selector: {app: node-agent, unified-role: agent}
  internalTrafficPolicy: Local
  ports:
    - {name: otlp-grpc, port: 34317, targetPort: 34317, protocol: TCP}
YAML

for ns in "$@"; do
  kubectl get httproute -n "$ns" -o jsonpath='{range .items[*]}{.metadata.name}{"\n"}{end}' |
    awk -v ns="$ns" -v skip="$NGF_SKIP" '
      BEGIN { k = split(skip, s, /[ ,]+/); for (i = 1; i <= k; i++) skipped[s[i]] = 1 }
      (ns "/" $1) in skipped { next }
      NF {
        if (n % 16 == 0) {
          printf "---\napiVersion: gateway.nginx.org/v1alpha2\nkind: ObservabilityPolicy\nmetadata:\n  name: artemis-tracing-%d\n  namespace: %s\nspec:\n  tracing:\n    strategy: ratio\n    ratio: 100\n    context: propagate\n  targetRefs:\n", n / 16, ns
        }
        printf "    - {group: gateway.networking.k8s.io, kind: HTTPRoute, name: %s}\n", $1
        n++
      }'
done

cat >&2 <<'NOTE'
# Then point NGF's exporter at the intake (one NginxProxy for the class):
#   kubectl -n nginx-gateway patch nginxproxy ngf-proxy-config --type merge \
#     -p '{"spec":{"telemetry":{"exporter":{"endpoint":"artemis-intake.artemis.svc:34317"}}}}'
NOTE
