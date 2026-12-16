package artemis

import (
	"context"
	"fmt"
	"math"
	"sort"
	"strings"
	"time"
)

// Infrastructure › Hub: whether the hub keeps what the agents send. Each kind
// of data says how much arrived and how much was thrown away on the way, by
// an agent or by the store, so loss shows before anyone misses a trace or a
// log line. The series name the hub's own pods, not a workspace, so only
// administrators open it. Components carry a role, never a product name.

const (
	hubNamespace = "artemis-hub"
	// hubPodNamespaces are where the hub's pods and volumes run: the Artemis
	// stores (since 2026-12-02) live in their own namespace.
	hubPodNamespaces = "artemis-hub|artemis"
	hubWindow        = "1h"
	// The short window says whether loss is still happening: the hour keeps
	// a burst that already stopped for up to an hour.
	hubRecentWindow = "15m"
)

// HubSignal is one kind of data on its way through the hub.
type HubSignal struct {
	Key      string `json:"key"`
	Label    string `json:"label"`
	Measured bool   `json:"measured"`
	// Arrived per second at the store, over the window.
	PerSecond *float64 `json:"per_second"`
	// Thrown away in the window, by agents and by the store.
	DroppedByAgents float64 `json:"dropped_by_agents"`
	DroppedByStore  float64 `json:"dropped_by_store"`
	// Left out on purpose by an agent's sampling when a process sends more
	// than its share; failures and slow requests are never sampled. Not lost.
	SampledByAgents float64  `json:"sampled_by_agents"`
	DroppedPercent  *float64 `json:"dropped_percent"`
	// The same percent over the recent window.
	RecentDroppedPercent *float64 `json:"recent_dropped_percent"`
	// Arriving per second over the last 2 minutes, and that rate across the window.
	NowPerSecond *float64    `json:"now_per_second"`
	Trend        []Point     `json:"trend,omitempty"`
	Reasons      []NameCount `json:"reasons"`
	Clusters     []NameCount `json:"clusters"`
	Note         string      `json:"note,omitempty"`
}

// HubComponent is one of the hub's pods.
type HubComponent struct {
	Pod              string   `json:"pod"`
	Role             string   `json:"role"`
	Node             string   `json:"node,omitempty"`
	MemoryBytes      *float64 `json:"memory_bytes"`
	MemoryLimitBytes *float64 `json:"memory_limit_bytes"`
	Restarts         float64  `json:"restarts"`
}

// HubGuard is a store's disk guard: past HighPercent it deletes the oldest
// blocks instead of letting a full volume stop ingest.
type HubGuard struct {
	// Store is the guard's store label (tempo, pyroscope): the settings form
	// offers a guard only for a store whose guard is reporting.
	Store       string  `json:"store"`
	HighPercent float64 `json:"high_percent"`
	// Blocks and bytes deleted in the last 24 hours.
	DeletedBlocks float64    `json:"deleted_blocks"`
	DeletedBytes  float64    `json:"deleted_bytes"`
	LastDeletedAt *time.Time `json:"last_deleted_at"`
	// Over its limit with only data too recent to delete.
	Stuck bool `json:"stuck"`
}

// HubVolume is one of the hub's disks, named by the component that writes it.
type HubVolume struct {
	Role string `json:"role"`
	// Claim is the volume claim, which the hub's settings name volumes by.
	Claim         string    `json:"claim"`
	UsedBytes     float64   `json:"used_bytes"`
	CapacityBytes float64   `json:"capacity_bytes"`
	UsedPercent   *float64  `json:"used_percent"`
	Guard         *HubGuard `json:"guard"`
}

// HubAlert is a firing rule of the hub's own health (alert group
// artemis-hub-health, and artemis-hub-disk whose thresholds the hub-control
// controller writes from the settings; evaluated by the hub).
type HubAlert struct {
	Key      string `json:"key"`
	Severity string `json:"severity"`
	Summary  string `json:"summary"`
}

// Hub is the Hub page.
type Hub struct {
	GeneratedAt  time.Time      `json:"generated_at"`
	Window       string         `json:"window"`
	RecentWindow string         `json:"recent_window"`
	Signals      []HubSignal    `json:"signals"`
	Series       *float64       `json:"series"`
	Components   []HubComponent `json:"components"`
	Volumes      []HubVolume    `json:"volumes"`
	Alerts       []HubAlert     `json:"alerts"`
}

// hubActiveSeries is the series the metric store holds in memory: each
// Artemis ingester's head, halved because every series is written to two
// (replication = 2), or VictoriaMetrics' hourly series before it.
const hubActiveSeries = `sum(artemis_metrics_head_series{exported_instance=~"artemis-metrics-ingester-.*"}) / 2 or sum(vm_cache_entries{job="artemis-victoriametrics",type="storage/hour_metric_ids"})`

// hubArtemisGuards maps each Artemis store to the guard store label the
// settings form uses for it (hub-control writes that guard to the store).
var hubArtemisGuards = []struct{ metric, filter, store string }{
	{"traces", "", "tempo"},
	{"profiles", "", "pyroscope"},
	{"metrics", `{exported_instance=~"artemis-metrics-ingester-.*"}`, "vmstorage"},
	{"logs", "", "loki"},
}

// hubArtemisGuard is one disk-guard gauge of every Artemis store, by store label.
func hubArtemisGuard(gauge string) string {
	parts := make([]string, 0, len(hubArtemisGuards))
	for _, g := range hubArtemisGuards {
		parts = append(parts, fmt.Sprintf(`label_replace(max(artemis_%s_disk_guard_%s%s), "store", "%s", "", "")`, g.metric, gauge, g.filter, g.store))
	}
	return strings.Join(parts, " or ")
}

// hubVolumeRoles names a volume by the component writing it; guard is the
// store label of its disk guard, when it has one.
var hubVolumeRoles = []struct{ prefix, role, guard string }{
	{"data-artemis-traces-", "Trace store", "tempo"},
	{"data-artemis-logs-", "Log store", "loki"},
	{"data-artemis-profiles-", "Profile store", "pyroscope"},
	{"data-artemis-metrics-ingester-", "Metric store", "vmstorage"},
	{"data-artemis-metrics-distributor-", "Metric store, intake", ""},
	{"data-artemis-metrics-", "Metric store, standby", ""},
	{"queue-artemis-buffer-", "Trace buffer", ""},
	{"unified-tempo-data", "Trace store", "tempo"},
	{"unified-pyroscope-data", "Profile store", "pyroscope"},
	{"data-artemis-vmstorage-", "Metric store", ""},
	{"data-artemis-loki-write-", "Log store, write", ""},
	{"data-artemis-tempo-ingester-", "Trace store, write", ""},
	{"data-artemis-tempo-metrics-generator-", "Trace store, metrics", ""},
	{"data-artemis-loki-backend-", "Log store, index", ""},
	{"hub-alloy-data-artemis-alloy-apm-", "Trace processor", ""},
	{"artemis-vulns-data", "Vulnerability scanner", ""},
}

// hubStoreRoles names the store labels the hub's alerts carry.
var hubStoreRoles = map[string]string{"tempo": "Trace store", "pyroscope": "Profile store", "loki": "Log store", "object-store": "Object storage"}

// hubVolumeRole names a volume, numbering replicas from 1 ("Metric store 2").
func hubVolumeRole(claim string) (role, guard string) {
	for _, r := range hubVolumeRoles {
		if !strings.HasPrefix(claim, r.prefix) {
			continue
		}
		if strings.HasSuffix(r.prefix, "-") {
			var n int
			if _, err := fmt.Sscanf(strings.TrimPrefix(claim, r.prefix), "%d", &n); err == nil {
				return fmt.Sprintf("%s %d", r.role, n+1), r.guard
			}
		}
		return r.role, r.guard
	}
	return "Other", ""
}

// hubAlertSummary says what a firing hub alert means, about subject (a role).
func hubAlertSummary(name, subject string) string {
	if subject == "" {
		subject = "A component"
	}
	switch name {
	case "ArtemisHubVolumeFilling":
		return subject + " volume is over 80% full."
	case "ArtemisHubVolumeFull":
		return subject + " volume is over 90% full."
	case "ArtemisHubVolumeFullSoon":
		return subject + " volume will be full within 3 days at the current rate."
	case "ArtemisHubDiskGuardPruning":
		return subject + " deleted its oldest data to stay under its disk limit, so it keeps less than its full retention."
	case "ArtemisHubDiskGuardStuck":
		return subject + " is over its disk limit with only recent data left; its volume needs to grow."
	case "ArtemisHubDiskGuardDown":
		return subject + " disk guard is not reporting."
	case "ArtemisHubStoreDown":
		return subject + " is not answering."
	case "ArtemisHubTracesNotStored":
		return "No traces are being stored."
	case "ArtemisHubSpanMetricsStopped":
		return "Request, error and latency metrics from traces have stopped."
	case "ArtemisHubMetricStoreReadOnly":
		return "A metric storage node is out of disk and refuses new data."
	// The trace store in parts (hub chart 1.6.18): readers scale by
	// themselves, so these say when that is no longer enough.
	case "ArtemisHubTraceQueriesSlow":
		return "Trace queries are slow: 95% take over 20 seconds."
	case "ArtemisHubTraceReadersAtMax":
		return "The trace store has run at its most readers for 30 minutes; the cluster needs another node."
	case "ArtemisHubTraceIngesterMemory":
		return "A trace store writer is near its memory limit."
	case "ArtemisHubTraceCompactorBehind":
		return "The trace store's compactor is behind, so queries read more data than they should."
	case "ArtemisHubTraceBlocklistFailing":
		return "The trace store cannot list its stored data; new traces may not be found."
	case "ArtemisHubObjectStoreFilling":
		return "An object storage disk under the trace store is over 80% full."
	case "ArtemisHubObjectStoreFullSoon":
		return "An object storage disk under the trace store will be full within a week at the current rate."
	case "ArtemisHubTraceBucketGrowing":
		return "Stored traces grew by half in a week; check which workspaces send more."
	case "UnifiedVulnMatcherSilent":
		return "The CVE matcher has not matched images in over an hour, so vulnerabilities on the Security page are stale."
	case "UnifiedVulnFeedStale":
		return "A vulnerability feed has not updated in over 6 hours, so new CVEs are missed."
	}
	return name
}

// hubScannerAlerts are the hub's CVE matcher alerts (group unified-security).
const hubScannerAlerts = "UnifiedVulnMatcherSilent|UnifiedVulnFeedStale"

var hubSeverityOrder = map[string]int{"critical": 0, "warning": 1, "info": 2}

func hubAlerts(samples []Sample) []HubAlert {
	out := []HubAlert{}
	seen := map[string]bool{}
	for _, sample := range samples {
		l := sample.Labels
		subject := ""
		switch {
		case l["persistentvolumeclaim"] != "":
			subject, _ = hubVolumeRole(l["persistentvolumeclaim"])
		case hubStoreRoles[l["store"]] != "":
			subject = hubStoreRoles[l["store"]]
		case hubStoreRoles[l["component"]] != "":
			subject = hubStoreRoles[l["component"]]
		case l["pod"] != "":
			subject = hubRole(l["pod"])
		}
		alert := HubAlert{Key: l["alertname"], Severity: l["severity"], Summary: hubAlertSummary(l["alertname"], subject)}
		if id := alert.Key + "|" + alert.Summary; !seen[id] {
			seen[id] = true
			out = append(out, alert)
		}
	}
	sort.SliceStable(out, func(i, j int) bool {
		a, b := hubSeverityOrder[out[i].Severity], hubSeverityOrder[out[j].Severity]
		if a != b {
			return a < b
		}
		return out[i].Summary < out[j].Summary
	})
	return out
}

// HubVolumeUse is one hub volume's filesystem as its kubelet sees it.
type HubVolumeUse struct {
	UsedBytes     float64
	CapacityBytes float64
}

// HubVolumeUsage is how full each hub volume is now, by claim. Read fresh
// (not from the Hub page's cache): auto-grow acts on it.
func (s *Service) HubVolumeUsage(ctx context.Context) (map[string]HubVolumeUse, error) {
	b := s.newBatch(ctx, Range{Key: "5m", Duration: 5 * time.Minute, Step: time.Minute, Window: 5 * time.Minute})
	ns := `namespace=~"` + hubPodNamespaces + `"`
	b.instant("used", "max by (persistentvolumeclaim) (kubelet_volume_stats_used_bytes{"+ns+"})")
	b.instant("capacity", "max by (persistentvolumeclaim) (kubelet_volume_stats_capacity_bytes{"+ns+"})")
	if err := b.wait(); err != nil {
		return nil, err
	}
	used := byLabel(b.samples["used"], "persistentvolumeclaim")
	out := map[string]HubVolumeUse{}
	for claim, capacity := range byLabel(b.samples["capacity"], "persistentvolumeclaim") {
		if u, ok := used[claim]; ok && capacity > 0 {
			out[claim] = HubVolumeUse{UsedBytes: u, CapacityBytes: capacity}
		}
	}
	return out, nil
}

func hubVolumes(b *batch) []HubVolume {
	used, capacity := byLabel(b.samples["vol_used"], "persistentvolumeclaim"), byLabel(b.samples["vol_capacity"], "persistentvolumeclaim")
	guardHigh, guardStuck := byLabel(b.samples["guard_high"], "store"), byLabel(b.samples["guard_stuck"], "store")
	guardBlocks, guardBytes, guardLast := byLabel(b.samples["guard_blocks"], "store"), byLabel(b.samples["guard_bytes"], "store"), byLabel(b.samples["guard_last"], "store")
	out := []HubVolume{}
	for claim, size := range capacity {
		role, store := hubVolumeRole(claim)
		v := HubVolume{Role: role, Claim: claim, UsedBytes: used[claim], CapacityBytes: size}
		if size > 0 {
			v.UsedPercent = number(100 * used[claim] / size)
		}
		if high, ok := guardHigh[store]; ok && store != "" {
			g := &HubGuard{Store: store, HighPercent: high, DeletedBlocks: guardBlocks[store], DeletedBytes: guardBytes[store], Stuck: guardStuck[store] >= 1}
			if at := guardLast[store]; at > 0 {
				t := time.Unix(int64(at), 0).UTC()
				g.LastDeletedAt = &t
			}
			v.Guard = g
		}
		out = append(out, v)
	}
	sort.Slice(out, func(i, j int) bool { return out[i].Role < out[j].Role })
	return out
}

// hubRoles names a pod by what it does. Longer prefixes first: they are
// matched in order.
var hubRoles = []struct{ prefix, role string }{
	{"artemis-metrics-ingester", "Metric store, write"},
	{"artemis-metrics-distributor", "Metric store, intake"},
	{"artemis-metrics-querier", "Metric store, query"},
	{"artemis-metrics-", "Metric store, standby"},
	{"artemis-traces", "Trace store"},
	{"artemis-logs", "Log store"},
	{"artemis-profiles", "Profile store"},
	{"artemis-buffer", "Trace buffer"},
	{"artemis-ruler", "Rules and alerts"},
	{"artemis-scraper", "Hub scraper"},
	{"artemis-snapshots", "Snapshot job"},
	{"artemis-legacy-shim", "Legacy intake"},
	{"artemis-rum-tee", "Browser intake"},
	{"artemis-hub-control", "Hub controller"},
	{"artemis-mobile", "Mobile intake"},
	{"artemis-vulns", "Vulnerability scanner"},
	{"artemis-prometheus-lt", "Long-term metric store"},
	{"artemis-hub-prometheus", "Metric store"},
	{"artemis-hub-tempo", "Trace store"},
	{"artemis-tempo-distributor", "Trace store, intake"},
	{"artemis-tempo-ingester", "Trace store, write"},
	{"artemis-tempo-metrics-generator", "Trace store, metrics"},
	{"artemis-tempo-query-frontend", "Trace store, query"},
	{"artemis-tempo-querier", "Trace store, read"},
	{"artemis-tempo-compactor", "Trace store, compactor"},
	{"artemis-tempo-memcached", "Trace store, cache"},
	{"artemis-hub-pyroscope", "Profile store"},
	{"artemis-loki-write", "Log store, write"},
	{"artemis-loki-read", "Log store, read"},
	{"artemis-loki-backend", "Log store, index"},
	{"artemis-loki-gateway", "Log store, gateway"},
	{"artemis-alloy-apm", "Trace processor"},
	{"artemis-alloy-lb", "Trace router"},
	{"artemis-hub-gateway", "Intake gateway"},
	{"artemis-query-proxy", "Query gateway"},
	{"artemis-azure", "Azure collector"},
}

func hubRole(pod string) string {
	for _, r := range hubRoles {
		if strings.HasPrefix(pod, r.prefix) {
			return r.role
		}
	}
	return "Other"
}

// HubDroppedExpr is the percent of each kind of data thrown away over a
// window, labelled signal. A kind with nothing measured has no series.
func HubDroppedExpr(window string) string {
	traces := fmt.Sprintf(`100 * (sum(increase(tempo_discarded_spans_total[%[1]s])) + (sum(increase(artemis_sensor_spans_total{result="dropped"}[%[1]s])) or vector(0)))`+
		` / clamp_min(sum(increase(tempo_distributor_spans_received_total[%[1]s])), 1)`, window)
	logs := fmt.Sprintf(`100 * sum(increase(artemis_sensor_log_lines_total{result="dropped"}[%[1]s])) / clamp_min(sum(increase(artemis_sensor_log_lines_total[%[1]s])), 1)`, window)
	return fmt.Sprintf(`label_replace(%s, "signal", "traces", "", "") or label_replace(%s, "signal", "logs", "", "")`, traces, logs)
}

// hubGate holds while the workspace runs the hub's pods.
func hubGate(w Workspace) string {
	return fmt.Sprintf(`(count(artemis_pod_tags{cluster=%s,project=%s,namespace="%s"}) > 0)`, quote(w.Cluster), quote(w.Project), hubNamespace)
}

func percentOf(dropped, total float64) *float64 {
	if total <= 0 {
		return nil
	}
	return number(100 * dropped / total)
}

func nameCounts(samples []Sample, label string) []NameCount {
	out := []NameCount{}
	for _, sample := range samples {
		if sample.Value < 1 {
			continue
		}
		out = append(out, NameCount{Name: sample.Labels[label], Count: sample.Value})
	}
	sort.Slice(out, func(i, j int) bool { return out[i].Count > out[j].Count })
	return out
}

func sampleSum(samples []Sample) float64 {
	total := 0.0
	for _, sample := range samples {
		total += sample.Value
	}
	return total
}

// hubRates is what each signal counts as arriving, for its rate right now.
// The stores are Artemis (2026-12-02): each counts what it kept and, by
// reason, what it refused. Query refusals are not lost data.
var hubRates = map[string]string{
	"traces":   hubSpansIn,
	"logs":     `artemis_sensor_log_lines_total{result="sent"}`,
	"metrics":  hubSamplesIn,
	"profiles": hubProfilesIn,
}

const (
	hubSpansIn         = `artemis_traces_persisted_spans_total`
	hubSpansRefused    = `artemis_traces_rejected_by_reason_total{reason!~"query.*"}`
	hubLinesIn         = `artemis_logs_accepted_total`
	hubLinesRefused    = `artemis_logs_rejected_by_reason_total{reason!~"query.*"}`
	hubSamplesIn       = `artemis_metrics_accepted_samples_total`
	hubSamplesRefused  = `artemis_metrics_rejected_samples_total`
	hubProfilesIn      = `artemis_profiles_stored_total`
	hubProfilesRefused = `artemis_profiles_rejected_by_reason_total{reason!~"query.*"}`
)

// Hub reads the hub's intake and its components.
func (s *Service) Hub(ctx context.Context) (*Hub, error) {
	const key = "hub"
	if value, ok := s.cached(key); ok {
		return value.(*Hub), nil
	}
	b := s.newBatch(ctx, Range{Key: "1h", Duration: time.Hour, Step: time.Minute, Window: 5 * time.Minute})
	inc := func(expr string) string { return fmt.Sprintf("increase(%s[%s])", expr, hubWindow) }
	b.instant("spans_in", "sum("+inc(hubSpansIn)+")")
	b.instant("spans_store", "sum by (reason) ("+inc(hubSpansRefused)+")")
	b.instant("spans_agent", `sum by (cluster) (`+inc(`artemis_sensor_spans_total{result="dropped"}`)+")")
	b.instant("spans_sampled", "sum("+inc(`artemis_sensor_spans_total{result="sampled"}`)+")")
	b.instant("logs_agent", "sum by (cluster, result) ("+inc("artemis_sensor_log_lines_total")+")")
	b.instant("logs_in", "sum("+inc(hubLinesIn)+")")
	b.instant("logs_store", "sum by (reason) ("+inc(hubLinesRefused)+")")
	b.instant("profiles_in", "sum("+inc(hubProfilesIn)+")")
	b.instant("profiles_store", "sum by (reason) ("+inc(hubProfilesRefused)+")")
	b.instant("metrics_agent", `sum by (cluster) (`+inc(`artemis_sensor_export_batches_total{result="dropped"}`)+")")
	b.instant("metrics_batches", "sum("+inc("artemis_sensor_export_batches_total")+")")
	// The metric store's ingesters count what they took, its distributors what they refused.
	b.instant("metrics_in", "sum("+inc(hubSamplesIn)+")")
	b.instant("metrics_store", "sum by (reason) ("+inc(hubSamplesRefused)+")")
	recent := func(expr string) string { return fmt.Sprintf("sum(increase(%s[%s]))", expr, hubRecentWindow) }
	b.instant("r_spans_in", recent(hubSpansIn))
	b.instant("r_spans_store", recent(hubSpansRefused))
	b.instant("r_spans_agent", recent(`artemis_sensor_spans_total{result="dropped"}`))
	b.instant("r_logs_sent", recent(`artemis_sensor_log_lines_total{result="sent"}`))
	b.instant("r_logs_agent", recent(`artemis_sensor_log_lines_total{result="dropped"}`))
	b.instant("r_logs_store", recent(hubLinesRefused))
	b.instant("r_logs_in", recent(hubLinesIn))
	b.instant("r_profiles_in", recent(hubProfilesIn))
	b.instant("r_profiles_store", recent(hubProfilesRefused))
	b.instant("r_metrics_agent", recent(`artemis_sensor_export_batches_total{result="dropped"}`))
	b.instant("r_metrics_batches", recent("artemis_sensor_export_batches_total"))
	// Series written in the last hour, summed over the storage nodes (each series lives on one).
	for key, expr := range hubRates {
		b.rangeQuery("rate_"+key, fmt.Sprintf("sum(rate(%s[2m]))", expr))
	}
	b.instant("head", hubActiveSeries)
	ns := `namespace=~"` + hubPodNamespaces + `"`
	// The hub has no kube-state-metrics: its scraper reads each kubelet's
	// cAdvisor, so a pod is listed while it has a running container.
	b.instant("pods", "max by (pod, node) (kube_pod_info{"+ns+"}) or max by (pod, node) (container_memory_working_set_bytes{"+ns+`,container!=""})`)
	b.instant("working_set", `sum by (pod) (container_memory_working_set_bytes{`+ns+`,container!=""})`)
	b.instant("limit", `sum by (pod) (kube_pod_container_resource_limits{`+ns+`,resource="memory"}) or sum by (pod) (container_spec_memory_limit_bytes{`+ns+`,container!=""} > 0)`)
	b.instant("restarts", "sum by (pod) (increase(kube_pod_container_status_restarts_total{"+ns+"}[24h]))")
	// The hub's volumes (its own kubelet scrape) and the stores' disk guards.
	b.instant("vol_used", "max by (persistentvolumeclaim) (kubelet_volume_stats_used_bytes{"+ns+"})")
	b.instant("vol_capacity", "max by (persistentvolumeclaim) (kubelet_volume_stats_capacity_bytes{"+ns+"})")
	b.instant("guard_high", "max by (store) (artemis_disk_guard_high_percent) or "+hubArtemisGuard("high_percent"))
	b.instant("guard_stuck", "max by (store) (artemis_disk_guard_stuck) or "+hubArtemisGuard("stuck"))
	b.instant("guard_blocks", "sum by (store) (increase(artemis_disk_guard_deleted_blocks_total[24h]))")
	b.instant("guard_bytes", "sum by (store) (increase(artemis_disk_guard_deleted_bytes_total[24h]))")
	b.instant("guard_last", "max by (store) (max_over_time(artemis_disk_guard_last_delete_timestamp_seconds[7d]))")
	// The hub's CVE matcher alerts live in the security group; they are the
	// hub's own job, so they show here beside the stores' alerts.
	b.instant("alerts", `ALERTS{alertgroup=~"artemis-hub-health|artemis-hub-disk",alertstate="firing"} or ALERTS{alertname=~"`+hubScannerAlerts+`",alertstate="firing"}`)
	if err := b.wait(); err != nil {
		return nil, err
	}
	present := func(name string) bool { return len(b.samples[name]) > 0 }
	r := func(name string) float64 { return sampleSum(b.samples["r_"+name]) }

	spansIn := sampleSum(b.samples["spans_in"])
	traces := HubSignal{Key: "traces", Label: "Traces", Measured: present("spans_in"),
		DroppedByAgents: sampleSum(b.samples["spans_agent"]), DroppedByStore: sampleSum(b.samples["spans_store"]), SampledByAgents: sampleSum(b.samples["spans_sampled"]),
		Reasons: nameCounts(b.samples["spans_store"], "reason"), Clusters: nameCounts(b.samples["spans_agent"], "cluster")}
	if traces.Measured {
		traces.PerSecond = number(spansIn / time.Hour.Seconds())
		traces.DroppedPercent = percentOf(traces.DroppedByAgents+traces.DroppedByStore, spansIn+traces.DroppedByAgents)
		traces.RecentDroppedPercent = percentOf(r("spans_agent")+r("spans_store"), r("spans_in")+r("spans_agent"))
	}

	var logsSent, logsDropped float64
	logClusters := []Sample{}
	for _, sample := range b.samples["logs_agent"] {
		switch sample.Labels["result"] {
		case "sent":
			logsSent += sample.Value
		case "dropped":
			logsDropped += sample.Value
			logClusters = append(logClusters, sample)
		}
	}
	logs := HubSignal{Key: "logs", Label: "Logs", Measured: present("logs_agent"),
		DroppedByAgents: logsDropped, DroppedByStore: sampleSum(b.samples["logs_store"]),
		Reasons: nameCounts(b.samples["logs_store"], "reason"), Clusters: nameCounts(logClusters, "cluster")}
	if logs.Measured {
		logs.PerSecond = number(logsSent / time.Hour.Seconds())
		// The store also takes lines no agent counts (the RUM and mobile
		// intakes, database samples), and refuses them there: what it
		// received is the larger of the two counts.
		logs.DroppedPercent = percentOf(logs.DroppedByAgents+logs.DroppedByStore, math.Max(logsSent, sampleSum(b.samples["logs_in"]))+logsDropped)
		logs.RecentDroppedPercent = percentOf(r("logs_agent")+r("logs_store"), math.Max(r("logs_sent"), r("logs_in"))+r("logs_agent"))
	}
	if !present("logs_in") {
		logs.Note = "The log store does not report what it keeps, so only what agents dropped is counted."
	}

	batches := sampleSum(b.samples["metrics_batches"])
	metrics := HubSignal{Key: "metrics", Label: "Metrics", Measured: present("metrics_batches"),
		DroppedByAgents: sampleSum(b.samples["metrics_agent"]), DroppedByStore: sampleSum(b.samples["metrics_store"]),
		Reasons: nameCounts(b.samples["metrics_store"], "reason"), Clusters: nameCounts(b.samples["metrics_agent"], "cluster"),
		Note: "Agents count batches, the store counts samples it refused."}
	if present("metrics_in") {
		metrics.PerSecond = number(sampleSum(b.samples["metrics_in"]) / time.Hour.Seconds())
	}
	if metrics.Measured {
		metrics.DroppedPercent = percentOf(metrics.DroppedByAgents, batches)
		metrics.RecentDroppedPercent = percentOf(r("metrics_agent"), r("metrics_batches"))
	}

	profilesIn := sampleSum(b.samples["profiles_in"])
	profiles := HubSignal{Key: "profiles", Label: "Profiles", Measured: present("profiles_in"),
		DroppedByStore: sampleSum(b.samples["profiles_store"]), Reasons: nameCounts(b.samples["profiles_store"], "reason"), Clusters: []NameCount{}}
	if profiles.Measured {
		profiles.PerSecond = number(profilesIn / time.Hour.Seconds())
		profiles.DroppedPercent = percentOf(profiles.DroppedByStore, profilesIn+profiles.DroppedByStore)
		profiles.RecentDroppedPercent = percentOf(r("profiles_store"), r("profiles_in")+r("profiles_store"))
	} else {
		profiles.Note = "The profile store does not report what it keeps or refuses."
	}

	for _, signal := range []*HubSignal{&traces, &logs, &metrics, &profiles} {
		if lines := b.series["rate_"+signal.Key]; len(lines) > 0 && len(lines[0].Points) > 0 {
			signal.Trend = lines[0].Points
			signal.NowPerSecond = number(lines[0].Points[len(lines[0].Points)-1].V)
		}
	}

	out := &Hub{GeneratedAt: b.at.UTC(), Window: hubWindow, RecentWindow: hubRecentWindow, Signals: []HubSignal{traces, logs, metrics, profiles}, Components: []HubComponent{},
		Volumes: hubVolumes(b), Alerts: hubAlerts(b.samples["alerts"])}
	if head := b.samples["head"]; len(head) > 0 {
		out.Series = number(head[0].Value)
	}
	workingSet, limit, restarts := byLabel(b.samples["working_set"], "pod"), byLabel(b.samples["limit"], "pod"), byLabel(b.samples["restarts"], "pod")
	for _, sample := range b.samples["pods"] {
		pod := sample.Labels["pod"]
		out.Components = append(out.Components, HubComponent{Pod: pod, Role: hubRole(pod), Node: sample.Labels["node"],
			MemoryBytes: lookup(workingSet, pod), MemoryLimitBytes: lookup(limit, pod), Restarts: restarts[pod]})
	}
	sort.Slice(out.Components, func(i, j int) bool {
		x, y := out.Components[i], out.Components[j]
		if x.Role != y.Role {
			return x.Role < y.Role
		}
		return x.Pod < y.Pod
	})
	s.remember(key, out)
	return out, nil
}
