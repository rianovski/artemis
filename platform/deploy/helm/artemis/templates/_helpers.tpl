{{- define "artemis.name" -}}
{{- printf "%s-%s" .root.Release.Name .store | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "artemis.labels" -}}
app.kubernetes.io/name: artemis-{{ .store }}
app.kubernetes.io/instance: {{ .root.Release.Name }}
app.kubernetes.io/part-of: artemis
app.kubernetes.io/managed-by: {{ .root.Release.Service }}
helm.sh/chart: {{ .root.Chart.Name }}-{{ .root.Chart.Version | replace "+" "_" }}
{{- end -}}

{{- define "artemis.selector" -}}
app.kubernetes.io/name: artemis-{{ .store }}
app.kubernetes.io/instance: {{ .root.Release.Name }}
{{- end -}}

{{- define "artemis.image" -}}
{{- $image := .values.image | default dict -}}
{{- $registry := .root.Values.image.registry -}}
{{- $repository := printf "artemis-%s" .store -}}
{{- if $registry }}{{ $repository = printf "%s/%s" $registry $repository }}{{ end -}}
{{- if $image.digest -}}
{{ $repository }}@{{ $image.digest }}
{{- else -}}
{{ $repository }}:{{ $image.tag | default .root.Values.image.tag }}
{{- end -}}
{{- end -}}

{{/* The store's TOML: listeners, data, retention, extra config, credentials. */}}
{{- define "artemis.config" -}}
{{- $v := .values -}}
bind = "0.0.0.0:{{ $v.ports.data }}"
{{- if $v.ports.grpc }}
grpc_bind = "0.0.0.0:{{ $v.ports.grpc }}"
{{- end }}
admin_bind = "0.0.0.0:{{ $v.ports.admin }}"
allow_remote_ingress = true
allow_remote_admin = true
data_dir = "/var/lib/artemis/{{ .store }}"
retention_secs = {{ int $v.retentionSecs }}
maintenance_interval_secs = {{ int .root.Values.maintenanceIntervalSecs }}
{{- if ne .store "profiles" }}
shutdown_timeout_secs = {{ int .root.Values.shutdownTimeoutSecs }}
{{- end }}
{{- with .root.Values.admin.tokenSha256 }}
admin_token_sha256 = {{ . | quote }}
{{- end }}
{{ $v.extraConfig }}
{{- range ($v.credentials | default .root.Values.credentials) }}
[[credentials]]
tenant = {{ .tenant | quote }}
token_sha256 = {{ .tokenSha256 | quote }}
access = {{ .access | default "read_write" | quote }}
{{- end }}
{{- end -}}
