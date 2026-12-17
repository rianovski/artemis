package artemis

import (
	"context"
	"strings"
	"testing"
)

func TestHubCountsWhatIsLostAndSaysWhatIsNotMeasured(t *testing.T) {
	f := &fakeQuerier{instant: []rule{
		{contains: "artemis_traces_persisted_spans_total", samples: []Sample{{Labels: map[string]string{}, Value: 9950}}},
		{contains: "artemis_traces_rejected_by_reason_total", samples: []Sample{{Labels: map[string]string{"reason": "live_traces_exceeded"}, Value: 50}, {Labels: map[string]string{"reason": "trace_too_large"}, Value: 0}}},
		{contains: `artemis_sensor_spans_total{result="sampled"}`, samples: []Sample{{Labels: map[string]string{}, Value: 400}}},
		{contains: "artemis_sensor_spans_total", samples: []Sample{{Labels: map[string]string{"cluster": "dev"}, Value: 50}}},
		{contains: "artemis_sensor_log_lines_total", samples: []Sample{
			{Labels: map[string]string{"cluster": "dev", "result": "sent"}, Value: 750},
			{Labels: map[string]string{"cluster": "dev", "result": "dropped"}, Value: 250},
			{Labels: map[string]string{"cluster": "k3s", "result": "dropped"}, Value: 0},
		}},
		{contains: "kube_pod_info", samples: []Sample{
			{Labels: map[string]string{"pod": "artemis-hub-tempo-0", "node": "n1"}, Value: 1},
			{Labels: map[string]string{"pod": "artemis-prometheus-lt-0", "node": "n2"}, Value: 1},
		}},
		{contains: "container_memory_working_set_bytes", samples: []Sample{{Labels: map[string]string{"pod": "artemis-hub-tempo-0"}, Value: 800}}},
		{contains: "kube_pod_container_resource_limits", samples: []Sample{{Labels: map[string]string{"pod": "artemis-hub-tempo-0"}, Value: 1000}}},
		{contains: "kube_pod_container_status_restarts_total", samples: []Sample{{Labels: map[string]string{"pod": "artemis-prometheus-lt-0"}, Value: 2}}},
	}}
	hub, err := NewService(f).Hub(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	signals := map[string]HubSignal{}
	for _, s := range hub.Signals {
		signals[s.Key] = s
	}
	traces := signals["traces"]
	if !traces.Measured || traces.DroppedPercent == nil || *traces.DroppedPercent != 1 {
		t.Errorf("traces: %+v", traces)
	}
	if traces.RecentDroppedPercent == nil || *traces.RecentDroppedPercent != 1 || hub.RecentWindow != "15m" {
		t.Errorf("recent traces: %v, window %q", traces.RecentDroppedPercent, hub.RecentWindow)
	}
	if traces.SampledByAgents != 400 {
		t.Errorf("sampled spans: %v", traces.SampledByAgents)
	}
	if len(traces.Reasons) != 1 || traces.Reasons[0].Name != "live_traces_exceeded" {
		t.Errorf("reasons with nothing lost are listed: %+v", traces.Reasons)
	}
	logs := signals["logs"]
	if logs.DroppedPercent == nil || *logs.DroppedPercent != 25 || len(logs.Clusters) != 1 || logs.Clusters[0].Name != "dev" || logs.Note == "" {
		t.Errorf("logs: %+v", logs)
	}
	if p := signals["profiles"]; p.Measured || p.DroppedPercent != nil || p.Note == "" {
		t.Errorf("profiles without a store reading: %+v", p)
	}
	if len(hub.Components) != 2 || hub.Components[0].Role != "Long-term metric store" || hub.Components[0].Restarts != 2 ||
		hub.Components[1].MemoryLimitBytes == nil || *hub.Components[1].MemoryLimitBytes != 1000 {
		t.Errorf("components: %+v", hub.Components)
	}
	for _, c := range hub.Components {
		if strings.Contains(strings.ToLower(c.Role), "tempo") || strings.Contains(strings.ToLower(c.Role), "prometheus") {
			t.Errorf("role names a product: %s", c.Role)
		}
	}
}

func TestHubMonitorsAnswerOnlyForTheHubsWorkspace(t *testing.T) {
	for _, key := range []string{"hub_data_dropped", "hub_memory_limit"} {
		tmpl, ok := monitorTemplate(key)
		if !ok {
			t.Fatalf("%s missing", key)
		}
		if expr := tmpl.expr(demo, Monitor{}); !strings.Contains(expr, `artemis_pod_tags{cluster="shop-k3s",project="shop-platform",namespace="artemis-hub"}`) {
			t.Errorf("%s not gated: %s", key, expr)
		}
	}
}

func TestHubShowsVolumesTheirDiskGuardsAndTheHubsAlerts(t *testing.T) {
	claim := func(name string, v float64) Sample {
		return Sample{Labels: map[string]string{"persistentvolumeclaim": name}, Value: v}
	}
	store := func(name string, v float64) Sample { return Sample{Labels: map[string]string{"store": name}, Value: v} }
	f := &fakeQuerier{instant: []rule{
		{contains: "kubelet_volume_stats_used_bytes", samples: []Sample{claim("unified-tempo-data", 80), claim("data-artemis-vmstorage-1", 10)}},
		{contains: "kubelet_volume_stats_capacity_bytes", samples: []Sample{claim("unified-tempo-data", 100), claim("data-artemis-vmstorage-1", 200)}},
		{contains: "artemis_disk_guard_high_percent", samples: []Sample{store("tempo", 85), store("pyroscope", 85)}},
		{contains: "artemis_disk_guard_stuck", samples: []Sample{store("tempo", 0)}},
		{contains: "artemis_disk_guard_deleted_blocks_total", samples: []Sample{store("tempo", 12)}},
		{contains: "artemis_disk_guard_deleted_bytes_total", samples: []Sample{store("tempo", 4096)}},
		{contains: "artemis_disk_guard_last_delete_timestamp_seconds", samples: []Sample{store("tempo", 1794190000)}},
		{contains: `ALERTS{alertgroup=~"artemis-hub-health|artemis-hub-disk"`, samples: []Sample{
			{Labels: map[string]string{"alertname": "ArtemisHubDiskGuardPruning", "severity": "info", "store": "tempo"}, Value: 1},
			{Labels: map[string]string{"alertname": "ArtemisHubVolumeFull", "severity": "critical", "persistentvolumeclaim": "data-artemis-vmstorage-1"}, Value: 1},
			{Labels: map[string]string{"alertname": "ArtemisHubStoreDown", "severity": "critical", "component": "tempo", "server_address": "a"}, Value: 1},
			{Labels: map[string]string{"alertname": "ArtemisHubStoreDown", "severity": "critical", "component": "tempo", "server_address": "b"}, Value: 1},
		}},
	}}
	hub, err := NewService(f).Hub(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if len(hub.Volumes) != 2 {
		t.Fatalf("volumes: %+v", hub.Volumes)
	}
	metric, trace := hub.Volumes[0], hub.Volumes[1]
	if metric.Role != "Metric store 2" || metric.Guard != nil || metric.UsedPercent == nil || *metric.UsedPercent != 5 {
		t.Errorf("metric volume: %+v", metric)
	}
	if trace.Role != "Trace store" || trace.Guard == nil || trace.Guard.HighPercent != 85 || trace.Guard.DeletedBlocks != 12 ||
		trace.Guard.DeletedBytes != 4096 || trace.Guard.Stuck || trace.Guard.LastDeletedAt == nil || trace.Guard.LastDeletedAt.Unix() != 1794190000 {
		t.Errorf("trace volume: %+v guard %+v", trace, trace.Guard)
	}
	want := []string{"Metric store 2 volume is over 90% full.", "Trace store is not answering.", "Trace store deleted its oldest data to stay under its disk limit, so it keeps less than its full retention."}
	if len(hub.Alerts) != len(want) {
		t.Fatalf("alerts (one per store, critical first): %+v", hub.Alerts)
	}
	for i, w := range want {
		if hub.Alerts[i].Summary != w {
			t.Errorf("alert %d: %q, want %q", i, hub.Alerts[i].Summary, w)
		}
	}
	for _, v := range hub.Volumes {
		for _, product := range []string{"tempo", "pyroscope", "victoria", "vmstorage", "loki", "alloy"} {
			if strings.Contains(strings.ToLower(v.Role), product) {
				t.Errorf("volume role names a product: %s", v.Role)
			}
		}
	}
}

func TestHubNamesTheTraceStoreParts(t *testing.T) {
	for pod, want := range map[string]string{
		"artemis-hub-tempo-0":                           "Trace store",
		"artemis-tempo-querier-5bf4b975f4-8rbfx":        "Trace store, read",
		"artemis-tempo-query-frontend-86cc4bdf9c-gs9zc": "Trace store, query",
		"artemis-tempo-ingester-2":                      "Trace store, write",
		"artemis-tempo-metrics-generator-0":             "Trace store, metrics",
		"artemis-tempo-memcached-6d8f-x":                "Trace store, cache",
	} {
		if got := hubRole(pod); got != want {
			t.Errorf("hubRole(%q) = %q, want %q", pod, got, want)
		}
	}
	if role, _ := hubVolumeRole("data-artemis-tempo-ingester-1"); role != "Trace store, write 2" {
		t.Errorf("ingester volume = %q", role)
	}
	if got := hubAlertSummary("ArtemisHubTraceBucketGrowing", "Object storage"); got == "ArtemisHubTraceBucketGrowing" {
		t.Errorf("bucket alert has no summary")
	}
	if got := hubAlertSummary("ArtemisHubTraceReadersAtMax", "Trace store"); !strings.Contains(got, "another node") {
		t.Errorf("readers-at-max summary = %q", got)
	}
	// The CVE matcher's alerts sit in the security group, not the hub's:
	// they must still be read and explained (it was silent for 6 days).
	for _, name := range strings.Split(hubScannerAlerts, "|") {
		if got := hubAlertSummary(name, ""); got == name {
			t.Errorf("%s has no summary", name)
		}
	}
}

// The store refuses lines no agent counts (the mobile intake's, say): loss is
// a share of what the store received, never more than all of it.
func TestHubLogLossIsAShareOfWhatTheStoreReceived(t *testing.T) {
	f := &fakeQuerier{instant: []rule{
		{contains: "artemis_sensor_log_lines_total", samples: []Sample{
			{Labels: map[string]string{"cluster": "dev", "result": "sent"}, Value: 750},
			{Labels: map[string]string{"cluster": "dev", "result": "dropped"}, Value: 0},
		}},
		{contains: "artemis_logs_accepted_total", samples: []Sample{{Labels: map[string]string{}, Value: 10000}}},
		{contains: "artemis_logs_rejected_by_reason_total", samples: []Sample{
			{Labels: map[string]string{"reason": "greater_than_max_sample_age"}, Value: 6000},
			{Labels: map[string]string{"reason": "too_far_behind"}, Value: 2600},
		}},
	}}
	hub, err := NewService(f).Hub(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	for _, s := range hub.Signals {
		if s.Key != "logs" {
			continue
		}
		if s.DroppedPercent == nil || *s.DroppedPercent != 86 {
			t.Errorf("logs lost: %v, want 86", deref(s.DroppedPercent))
		}
		// The fake answers both result filters alike, so only the bound holds.
		if s.RecentDroppedPercent == nil || *s.RecentDroppedPercent > 100 {
			t.Errorf("recent logs lost: %v, want at most 100", deref(s.RecentDroppedPercent))
		}
		return
	}
	t.Fatal("no logs signal")
}

func TestHubNamesTheArtemisParts(t *testing.T) {
	for pod, want := range map[string]string{
		"artemis-metrics-ingester-3":               "Metric store, write",
		"artemis-metrics-querier-76fbcb7899-6sf76": "Metric store, query",
		"artemis-metrics-0":                        "Metric store, standby",
		"artemis-traces-0":                         "Trace store",
		"artemis-buffer-1":                         "Trace buffer",
		"artemis-ruler-79c8fd99cd-2wfl5":           "Rules and alerts",
	} {
		if got := hubRole(pod); got != want {
			t.Errorf("hubRole(%q) = %q, want %q", pod, got, want)
		}
	}
	for claim, want := range map[string]string{
		"data-artemis-metrics-ingester-0":    "Metric store 1",
		"data-artemis-metrics-distributor-1": "Metric store, intake 2",
		"data-artemis-metrics-0":             "Metric store, standby 1",
		"data-artemis-traces-0":              "Trace store 1",
		"queue-artemis-buffer-1":             "Trace buffer 2",
	} {
		if got, _ := hubVolumeRole(claim); got != want {
			t.Errorf("hubVolumeRole(%q) = %q, want %q", claim, got, want)
		}
	}
}
