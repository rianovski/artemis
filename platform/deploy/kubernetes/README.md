# Kubernetes deployment

The Kustomize base runs an agent, a TLS gateway and four single-replica StatefulSets. Each backend gets its own retained ReadWriteOnce PVC. The workload namespace enforces restricted Pod Security. Pods run with CPU and memory limits, UID/GID 65532, seccomp and a read-only root. The agent and gateway have volatile queues. Grafana runs separately and uses read credentials over a network path permitted by the query policy.

## Configuration

Build the images with docker buildx bake --load -f deploy/docker/phase8-bake.hcl. The base uses local tags. For registry deployment, use a Kustomize overlay with digest-pinned registry images and the intended PVC storage class. The cluster needs a storage class and a CNI that enforces NetworkPolicy.

Create the namespace first. Supply the resources below before applying the Kustomize base.

| Resource | Expected contents |
| --- | --- |
| Secret artemis-config | agent.toml, gateway.toml, metrics.toml, traces.toml, logs.toml and profiles.toml. Data listeners bind to pod addresses with explicit opt-in. Gateway and backend admin listeners bind to loopback. |
| Secret artemis-gateway-upstreams | One key per environment name referenced by upstream_token_env in the gateway config. Put the matching writer verifiers in the backend configs. |
| Secret artemis-agent-export | Key token for the gateway client credential. The agent reads ARTEMIS_EXPORT_TOKEN. |
| Secret artemis-gateway-tls | TLS certificate chain in tls.crt and private key in tls.key. Configure the corresponding files under /etc/artemis/tls in gateway.toml. |
| ConfigMap artemis-gateway-trust | Key ca.crt for the gateway trust bundle. The agent uses /etc/artemis/trust/ca.crt. |

Use the example TOML files and the [fixture generator](../../tests/kubernetes/fixtures.py) for port and config details. Keep data directories below /var/lib/artemis. The agent exporter uses HTTPS with a hostname from the gateway certificate. The sample gateway uses authenticated HTTP for its policy-restricted backend connections. Keep that traffic and the agent intake inside the trusted network.

The base publishes only ClusterIP or headless services. Namespace workloads use artemis.io/ingest-client, artemis.io/query-client or artemis.io/profile-writer labels as applicable. Restrict who can create and relabel workloads. An external query network or ingress needs an explicit policy overlay and TLS configuration. Run both allowed and denied connection probes with the deployment's CNI.

Configuration and certificates are read at startup. Restart the affected pods after a change and wait for readiness. Coordinate writer key changes between gateway and backend and take an offline backup before a stateful upgrade. See the [operations guide](../../OPERATIONS.md).

## Node-local pod logs

The optional [node log DaemonSet](node-logs.yaml) discovers CRI files on each
Linux node and sends them to the existing TLS gateway. It uses the kubelet
log directory and the Downward API for the node name. It has no Kubernetes
API credentials. The restricted backend namespace keeps its existing Pod
Security policy. The collector uses a dedicated namespace that admits
`hostPath` volumes and runs as UID 65532 with all capabilities dropped.

On each selected node, create `/var/lib/artemis-node-logs` with mode 0700
and owner 65532:65532. Use a persistent node disk. The example mounts the
kubelet's `/var/log/pods` read-only. Update the host path if the kubelet uses a
different `podLogsDir`. The sample grants supplemental GID 0 to read
root-group-owned CRI files. Use the group that can read the files on your nodes.

Build and publish the agent image with the Dockerfile's `runtime` target.
Set the DaemonSet image to your registry digest and edit the namespace allowlist
and gateway address in the ConfigMap for your cluster. Create the
`artemis-node-logs` namespace and populate its
`artemis-agent-export` Secret with the `token` key and its
`artemis-gateway-trust` ConfigMap with the `ca.crt` key. The gateway must authorize
the token for `/v1/logs`. Apply the profile after the base gateway is ready.

```sh
kubectl apply -f deploy/kubernetes/node-logs.yaml
kubectl -n artemis-node-logs rollout status daemonset/artemis-node-logs
```

Restart the DaemonSet after changing the ConfigMap because the container
mounts the file with `subPath`. Use a CNI that enforces NetworkPolicy.
The profile allows collector egress to DNS and the gateway and gateway ingress
from this collector. See the [discovery and spool contract](../../OPERATIONS.md#kubernetes-container-logs).

## Disposable local validation

Use Kind 0.33.0, kubectl and OpenSSL. The scripts require a loopback Kind context named kind-artemis-phase8 and a fresh artemis namespace. Use a dedicated kubeconfig.

~~~sh
mkdir -p artifacts/kube-local
kind create cluster --name artemis-phase8 --kubeconfig "$PWD/artifacts/kube-local/kubeconfig" \
  --image kindest/node:v1.37.0@sha256:a1ed56cfb0e7b93589bdf97c8cd566405a265939e3620fc4f5de89adff580ae5
docker buildx bake --load -f deploy/docker/phase8-bake.hcl
kind load docker-image --name artemis-phase8 artemis-agent:phase8 artemis-gateway:phase8 \
  artemis-metrics:phase8 artemis-traces:phase8 artemis-logs:phase8 artemis-profiles:phase8 \
  artemis-operations-test:phase8
bash tests/kubernetes/validate.sh "$PWD/artifacts/kube-local/kubeconfig" "$PWD/artifacts/kube-local/validation"
bash tests/kubernetes/load.sh "$PWD/artifacts/kube-local/kubeconfig" "$PWD/artifacts/kube-local/load"
python3 tests/kubernetes/summarize_load.py artifacts/kube-local/load
bash tests/kubernetes/resilience.sh "$PWD/artifacts/kube-local/kubeconfig" "$PWD/artifacts/kube-local/outages"
python3 tests/kubernetes/summarize_resilience.py artifacts/kube-local/outages
kind delete cluster --name artemis-phase8 --kubeconfig "$PWD/artifacts/kube-local/kubeconfig"
~~~

The fixture creates short-lived certificates and random tokens in a private output directory. Remove its credentials when the test is finished. Cluster deletion removes the test namespace and local volumes. See the [validation result](../../benchmarks/results/phase8-kubernetes-linux-arm64-20261109/README.md).
