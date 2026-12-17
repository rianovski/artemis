package artemis

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func agentLabels(cluster, name, service string, extra ...string) map[string]string {
	labels := map[string]string{"cluster": cluster, "service_instance_id": name, "service_name": service}
	for i := 0; i+1 < len(extra); i += 2 {
		labels[extra[i]] = extra[i+1]
	}
	return labels
}

func TestAgentsRankProblemsFirstAndExcuseOldKernels(t *testing.T) {
	now := time.Now()
	fresh := float64(now.Add(-30 * time.Second).Unix())
	old := agentLabels("k3s", "old-kernel", "artemis-sensor")
	broken := agentLabels("k3s", "broken", "artemis-sensor")
	gone := agentLabels("k3s", "gone", "artemis-sensor")
	cluster := agentLabels("k3s", "k3s", "artemis-sensor-cluster")
	f := &fakeQuerier{instant: []rule{
		{contains: "timestamp(artemis_sensor_memory_rss_bytes)", samples: []Sample{
			{Labels: old, Value: fresh}, {Labels: broken, Value: fresh}, {Labels: cluster, Value: fresh},
			{Labels: gone, Value: float64(now.Add(-time.Hour).Unix())},
		}},
		{contains: "container_memory_working_set_bytes", samples: []Sample{
			{Labels: map[string]string{"cluster": "k3s", "service_instance_id": "broken"}, Value: 200},
		}},
		{contains: "artemis_sensor_memory_rss_bytes", samples: []Sample{{Labels: broken, Value: 500}, {Labels: cluster, Value: 30}}},
		{contains: "artemis_sensor_module_up", samples: []Sample{
			{Labels: agentLabels("k3s", "old-kernel", "artemis-sensor", "module", "profiling"), Value: 0},
			{Labels: agentLabels("k3s", "broken", "artemis-sensor", "module", "profiling"), Value: 0},
		}},
		{contains: "node_uname_info", samples: []Sample{
			{Labels: map[string]string{"cluster": "k3s", "service_instance_id": "old-kernel", "release": "4.18.0-553.el8_10.x86_64"}, Value: 1},
			{Labels: map[string]string{"cluster": "k3s", "service_instance_id": "broken", "release": "5.15.0-143-generic"}, Value: 1},
		}},
		{contains: "artemis_sensor_export_batches_total", samples: []Sample{
			{Labels: agentLabels("k3s", "broken", "artemis-sensor", "result", "dropped"), Value: 2},
			{Labels: agentLabels("k3s", "old-kernel", "artemis-sensor", "result", "sent"), Value: 60},
		}},
		{contains: "artemis_sensor_list_success", samples: []Sample{
			{Labels: agentLabels("k3s", "k3s", "artemis-sensor-cluster", "resource", "pods"), Value: 0},
		}},
		{contains: "artemis_sensor_collect_duration_seconds", samples: []Sample{
			{Labels: agentLabels("k3s", "old-kernel", "artemis-sensor", "collector", "host"), Value: 0.2},
			{Labels: agentLabels("k3s", "old-kernel", "artemis-sensor", "collector", "flows"), Value: 3.5},
		}},
	}}
	got, err := NewService(f).Agents(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if len(got.Agents) != 4 {
		t.Fatalf("agents = %+v", got.Agents)
	}
	want := []struct{ name, status string }{{"gone", AgentSilent}, {"broken", AgentDegraded}, {"k3s", AgentDegraded}, {"old-kernel", AgentHealthy}}
	for i, w := range want {
		if a := got.Agents[i]; a.Name != w.name || a.Status != w.status {
			t.Errorf("agent %d = %s/%s %v, want %s/%s", i, a.Name, a.Status, a.Problems, w.name, w.status)
		}
	}
	oldKernel := got.Agents[3]
	if oldKernel.Modules[0].State != ModuleUnsupported || oldKernel.Role != "node" || oldKernel.MemoryBudgetBytes != agentNodeBudgetBytes {
		t.Errorf("old kernel agent = %+v", oldKernel)
	}
	if oldKernel.SlowestCollector != "flows" {
		t.Errorf("slowest = %s", oldKernel.SlowestCollector)
	}
	if brokenAgent := got.Agents[1]; brokenAgent.Modules[0].State != ModuleDown || len(brokenAgent.Problems) != 2 {
		t.Errorf("broken agent = %+v", brokenAgent)
	}
	if m := got.Agents[1].MemoryBytes; m == nil || *m != 200 {
		t.Errorf("working set should replace RSS, got %v", m)
	}
	if m := got.Agents[2].MemoryBytes; m == nil || *m != 30 {
		t.Errorf("a cluster agent keeps its RSS, got %v", m)
	}
	if c := got.Agents[2]; c.Role != "cluster" || c.MemoryBudgetBytes != agentClusterBudgetBytes || c.Problems[0] != "Cannot list pods" {
		t.Errorf("cluster agent = %+v", c)
	}
}

func TestSupportsProfiling(t *testing.T) {
	for release, want := range map[string]bool{
		"4.18.0-553.el8_10.x86_64": false, "5.4.0-216-generic": false, "5.10.0": true,
		"5.14.0-427.18.1.el9_4.x86_64": true, "6.6.119.3-1.azl3": true, "unknown": true,
	} {
		if got := supportsProfiling(release); got != want {
			t.Errorf("%s = %v", release, got)
		}
	}
}

// Run with ARTEMIS_LIVE_PROMETHEUS_URL, as TestLiveQueries.
func TestLiveAgents(t *testing.T) {
	base := strings.TrimRight(os.Getenv("ARTEMIS_LIVE_PROMETHEUS_URL"), "/")
	if base == "" {
		t.Skip("ARTEMIS_LIVE_PROMETHEUS_URL not set")
	}
	client := &Client{base: liveRoute(t, base) + "/prometheus", http: &http.Client{Timeout: 30 * time.Second}}
	got, err := NewService(client).Agents(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if dir := os.Getenv("ARTEMIS_LIVE_DUMP"); dir != "" {
		body, err := json.Marshal(got)
		if err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(filepath.Join(dir, "agents.json"), body, 0o644); err != nil {
			t.Fatal(err)
		}
	}
	for _, a := range got.Agents {
		t.Logf("%-12s %-14s %-34s %-6s %v %+v", a.Status, a.Cluster, a.Name, a.Kernel, a.Problems, a.Modules)
	}
}

func TestAgentHistoryRefusesABadName(t *testing.T) {
	r, _ := ParseRange("1h")
	if _, err := NewService(&fakeQuerier{}).AgentHistory(context.Background(), r, "k3s", `x"}`); !errors.Is(err, ErrInvalidQuery) {
		t.Errorf("err = %v", err)
	}
}

func TestAgentMonitorsStayOnTheWorkspacesHosts(t *testing.T) {
	for _, key := range []string{"agent_silent", "agent_export_failing", "agent_logs_dropped", "agent_memory_limit"} {
		tmpl, ok := monitorTemplate(key)
		if !ok {
			t.Fatalf("%s missing", key)
		}
		if expr := tmpl.expr(demo, Monitor{}); !strings.Contains(expr, "artemis_pod_tags") || !strings.Contains(expr, `cluster="shop-k3s"`) {
			t.Errorf("%s not scoped: %s", key, expr)
		}
	}
}
