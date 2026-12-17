package artemis

import (
	"context"
	"errors"
	"strings"
	"testing"
)

func TestProcessesStayOnTheWorkspacesHostsAndSortByCPU(t *testing.T) {
	proc := func(node, pid, comm string, v float64) Sample {
		return Sample{Labels: map[string]string{"node": node, "pid": pid, "comm": comm, "command": comm + " --serve", "user": "root"}, Value: v}
	}
	f := &fakeQuerier{instant: []rule{
		{contains: "artemis_process_cpu_percent", samples: []Sample{proc("n1", "10", "java", 5), proc("n2", "20", "prometheus", 80)}},
		{contains: "artemis_process_memory_rss_bytes", samples: []Sample{proc("n1", "10", "java", 4e9), proc("n1", "30", "postgres", 2e9)}},
		{contains: "artemis_process_count", samples: []Sample{{Labels: map[string]string{"node": "n1"}, Value: 412}}},
	}}
	got, err := NewService(f).Processes(context.Background(), demo, "")
	if err != nil {
		t.Fatal(err)
	}
	for _, expr := range f.asked {
		if !strings.Contains(expr, `artemis_pod_tags{cluster="shop-k3s",project="shop-platform"}`) {
			t.Errorf("process query not joined to the workspace's hosts: %s", expr)
		}
	}
	if len(got.Processes) != 3 || got.Processes[0].Name != "prometheus" || got.Processes[1].Name != "java" || got.Processes[2].Name != "postgres" {
		t.Fatalf("processes = %+v", got.Processes)
	}
	if got.Processes[1].RSSBytes == nil || *got.Processes[1].RSSBytes != 4e9 || got.Processes[2].CPUPct != nil {
		t.Errorf("values = %+v", got.Processes)
	}
	if len(got.Counts) != 1 || got.Counts[0].Count != 412 {
		t.Errorf("counts = %+v", got.Counts)
	}
	f.asked = nil
	if _, err := NewService(f).Processes(context.Background(), demo, "node-drsmoke01"); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(f.asked[0], `node="node-drsmoke01"`) {
		t.Errorf("node filter missing: %s", f.asked[0])
	}
	if _, err := NewService(f).Processes(context.Background(), demo, `x"}`); !errors.Is(err, ErrInvalidQuery) {
		t.Errorf("bad node err = %v", err)
	}
}
