# artemis-sensor

Artemis node agent: one pod per node (Rust agent eBPF APM + OTLP SDK intake, container logs, eBPF CPU
profiles, Tetragon runtime events, per-pod tags) pushing over mTLS to the Artemis hub domain.

```bash
# 1. certificate + Secret (needs the Artemis CA; from the Artemis source repo)
scripts/artemis install-agent --kubeconfig <kc> --cluster-name <cluster> --environment <env> \
  --app-namespaces <ns> --namespace artemis --secrets-only
# 2. chart
helm upgrade --install artemis-sensor oci://registry.example.com/platform/charts/artemis-sensor --version 0.9.6 \
  -n artemis -f values.yaml
# 3. dashboards
scripts/artemis install-dashboards --cluster <cluster>
```
Required values: `agent.clusterName`, `agent.environment`, `agent.apmNamespaces`, `agent.logNamespaces`
(validated by values.schema.json). Full guide: INSTALL.md in the Artemis repository.
