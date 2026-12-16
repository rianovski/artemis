{{- define "unified.render" -}}
{{- $s := .root.Files.Get .path -}}
{{- if not $s }}{{ fail (printf "Missing generated resource %s; run scripts/compose.py" .path) }}{{ end -}}
{{- $s = replace "__DOMAIN__" .root.Values.gateway.domain $s -}}
{{- $s = replace "__STORAGE_CLASS__" .root.Values.hub.storageClass $s -}}
{{- $s = replace "__STORAGE_CA_BASE64__" (.root.Values.storageCA | default "") $s -}}
{{- $s = replace "__TARGET_CLUSTER__" .root.Values.hub.targetCluster $s -}}
{{- $s = replace "__AGENT_CLUSTER__" .root.Values.agent.clusterName $s -}}
{{- $s = replace "__AGENT_ENVIRONMENT__" .root.Values.agent.environment $s -}}
{{- $s = replace "__BEYLA_CONTEXT_PROPAGATION__" .root.Values.agent.contextPropagation $s -}}
{{- $s = replace "__ALLOY_PORT__" (toString .root.Values.agent.localPorts.alloy) $s -}}
{{- $s = replace "__PROFILER_PORT__" (toString .root.Values.agent.localPorts.profiler) $s -}}
{{- $s = replace "__TELEMETRY_PORT__" (toString .root.Values.agent.localPorts.telemetry) $s -}}
{{- $s = replace "__TETRAGON_METRICS_PORT__" (toString .root.Values.agent.localPorts.tetragonMetrics) $s -}}
{{- $s = replace "__POD_TAGS_PORT__" (toString .root.Values.agent.localPorts.podTags) $s -}}
{{- $s = replace "__POD_TAGS_TELEMETRY_PORT__" (toString .root.Values.agent.localPorts.podTagsTelemetry) $s -}}
{{- $s = replace "__AGENT_PROJECT__" (.root.Values.agent.project | default .root.Values.agent.clusterName) $s -}}
{{- $s = replace "__TARGET_API_HOST__" .root.Values.hub.targetApiHost $s -}}
{{- $s = replace "__TARGET_METADATA_NODE__" .root.Values.hub.targetMetadataNode $s -}}
{{- $s = replace "__VULNERABILITY_NAMESPACES__" .root.Values.hub.vulnerabilityNamespaces $s -}}
{{- $s = replace "__PEM_TABLE_STORE_MB__" (quote (toString .root.Values.agent.pemTableStoreMB)) $s -}}
{{- $s = replace "__PEM_PERF_DATA__" (printf "%.0f" (float64 .root.Values.agent.pemPerfDataBytesPerCPU)) $s -}}
{{- $s = replace "__PEM_PERF_CONTROL__" (printf "%.0f" (float64 .root.Values.agent.pemPerfControlBytesPerCPU)) $s -}}
{{- $s = replace "__PEM_MEMORY_LIMIT__" .root.Values.agent.pemMemoryLimit $s -}}
{{- $s = replace "__CVE_SCAN_WLID__" (quote .root.Values.hub.cveScanWlid) $s -}}
{{- $s = replace "__STORAGE_LOG_LEVEL__" (ternary "debug" "info" .root.Values.hub.debugStorage) $s -}}
{{- $s = replace "__ALLOY_IMAGE__" .root.Values.images.alloy $s -}}
{{- $s = replace "__TETRAGON_IMAGE__" .root.Values.images.tetragon $s -}}
{{- $s = replace "__PYROSCOPE_IMAGE__" .root.Values.images.pyroscope $s -}}
{{- $s = replace "__KUBE_STATE_METRICS_IMAGE__" .root.Values.images.kubeStateMetrics $s -}}
{{- $s = replace "__BRIDGE_IMAGE__" .root.Values.images.bridge $s -}}
{{- $s = replace "__GATEWAY_IMAGE__" .root.Values.images.gateway $s -}}
{{- $s = replace "__OPERATOR_IMAGE__" .root.Values.images.operator $s -}}
{{- $s = replace "__KUBEVULN_IMAGE__" .root.Values.images.kubevuln $s -}}
{{- $s = replace "__KUBESCAPE_EXPORTER_IMAGE__" .root.Values.images.kubescapeExporter $s -}}
{{- $s = replace "__QUERY_BROKER_IMAGE__" .root.Values.images.queryBroker $s -}}
{{- $s = replace "__CLOUD_PROXY_IMAGE__" .root.Values.images.cloudProxy $s -}}
{{- $s = replace "__SCHEDULER_IMAGE__" .root.Values.images.scheduler $s -}}
{{- if eq (toString .root.Values.gateway.nodePortEnabled) "false" -}}
{{- /* Gateway reached through the klipper-lb LoadBalancer only (templates/artemis-gateway-lb.yaml). */ -}}
{{- $s = replace "  type: NodePort\n" "" $s -}}
{{- $s = regexReplaceAll "\n    nodePort: __(HTTPS|NATS)_NODEPORT__" $s "" -}}
{{- end -}}
{{- $s = replace "__HTTPS_NODEPORT__" (toString .root.Values.gateway.httpsNodePort) $s -}}
{{- $s = replace "__NATS_NODEPORT__" (toString .root.Values.gateway.natsNodePort) $s -}}
{{- $s = replace "__GATEWAY_TLS_SECRET__" .root.Values.gateway.tlsSecret $s -}}
{{- $s = replace "__TEMPO_IMAGE__" .root.Values.images.tempo $s -}}
{{- $s = replace "__LOKI_IMAGE__" .root.Values.images.loki $s -}}
{{- $s = replace "__APM_NAMESPACES__" .root.Values.agent.apmNamespaces $s -}}
{{- $s = replace "__LOG_NAMESPACES__" (ternary ".*" .root.Values.agent.logNamespaces (eq .root.Values.agent.logNamespaces "*")) $s -}}
{{- $s = replace "secretName: unified-collector-tls" (printf "secretName: %s" ((.root.Values.tls).existingSecret | default "unified-collector-tls")) $s -}}
{{- if and (eq .root.Values.role "agent") (ne .root.Release.Namespace "plc") -}}
{{- /* Agent may live in any namespace; generated sources are written for plc. */ -}}
{{- $s = regexReplaceAll "(namespace: |PL_POD_NAMESPACE: |\\\\\"namespace\\\\\": \\\\\"|value: )plc\\b" $s (printf "${1}%s" .root.Release.Namespace) -}}
{{- end -}}
{{- $s -}}
{{- end -}}
{{- define "artemis.prometheusContainer" -}}
name: prometheus
image: {{ .Values.prometheus.image }}
args:
- --config.file=/etc/prometheus/prometheus.yml
- --storage.tsdb.path=/prometheus
- --storage.tsdb.retention.time={{ .Values.prometheus.retention }}
- --storage.tsdb.retention.size={{ .Values.prometheus.retentionSize }}
- --web.listen-address=0.0.0.0:{{ .Values.prometheus.port }}
# Config and rule edits (ConfigMap) are picked up without restarting the hub pod.
- --enable-feature=auto-reload-config
- --config.auto-reload-interval=30s
ports:
- {name: prom-http, containerPort: {{ .Values.prometheus.port }}}
readinessProbe:
  httpGet: {path: /-/ready, port: {{ .Values.prometheus.port }}}
  initialDelaySeconds: 10
  periodSeconds: 15
resources: {{ toYaml .Values.prometheus.resources | nindent 2 }}
securityContext: {runAsUser: 65534, runAsGroup: 65534, runAsNonRoot: true, allowPrivilegeEscalation: false, readOnlyRootFilesystem: true, capabilities: {drop: [ALL]}}
volumeMounts:
- {name: artemis-prometheus-config, mountPath: /etc/prometheus, readOnly: true}
- {name: artemis-prometheus-data, mountPath: /prometheus}
{{- end -}}

{{- /* The APM webhook's certificate as YAML {ca, crt, key} (base64): the one in
the artemis-apm-tls Secret when it holds one, so upgrades keep it, else a new CA
and serving certificate (10 years). Computed once per render: both the Secret
and the webhook's caBundle (and the pod's checksum) must see the same one. */ -}}
{{- define "artemis.apmTLS" -}}
{{- if not (hasKey .Values.apm "_tls") -}}
{{- $s := lookup "v1" "Secret" .Release.Namespace "artemis-apm-tls" -}}
{{- if and $s $s.data (index $s.data "ca.crt") (index $s.data "tls.crt") (index $s.data "tls.key") -}}
{{- $_ := set .Values.apm "_tls" (dict "ca" (index $s.data "ca.crt") "crt" (index $s.data "tls.crt") "key" (index $s.data "tls.key")) -}}
{{- else -}}
{{- $svc := printf "artemis-apm.%s.svc" .Release.Namespace -}}
{{- $ca := genCA "artemis-apm-ca" 3650 -}}
{{- $cert := genSignedCert $svc nil (list $svc (printf "%s.cluster.local" $svc)) 3650 $ca -}}
{{- $_ := set .Values.apm "_tls" (dict "ca" ($ca.Cert | b64enc) "crt" ($cert.Cert | b64enc) "key" ($cert.Key | b64enc)) -}}
{{- end -}}
{{- end -}}
{{- toYaml .Values.apm._tls -}}
{{- end -}}
