package artemis

import (
	"context"
	"sort"
	"strconv"
	"time"
)

// Phase 12.5: Infrastructure › Processes. Each agent reports its node's
// busiest and largest processes (artemis_process_*, top 30 by CPU plus top 30
// by memory, arguments masked); the page lists them for the workspace's hosts.

// ProcessRow is one live process.
type ProcessRow struct {
	Node      string   `json:"node"`
	PID       int      `json:"pid"`
	Name      string   `json:"name"`
	Command   string   `json:"command"`
	User      string   `json:"user"`
	Namespace string   `json:"namespace"`
	Pod       string   `json:"pod"`
	CPUPct    *float64 `json:"cpu_pct"`
	RSSBytes  *float64 `json:"rss_bytes"`
	Threads   *float64 `json:"threads"`
	StartedAt *int64   `json:"started_at"`
}

// Processes is the processes page.
type Processes struct {
	Workspace   Workspace    `json:"workspace"`
	Node        string       `json:"node"`
	GeneratedAt time.Time    `json:"generated_at"`
	Processes   []ProcessRow `json:"processes"`
	Counts      []NodeCount  `json:"counts"`
}

// NodeCount is how many processes a host runs in all.
type NodeCount struct {
	Node  string `json:"node"`
	Count int    `json:"count"`
}

// maxProcessRows bounds the page: 15 hosts × 60 reported processes.
const maxProcessRows = 1000

// Processes lists the live processes of the workspace's hosts, or of one
// host when node is set. A bad node name is ErrInvalidQuery.
func (s *Service) Processes(ctx context.Context, w Workspace, node string) (*Processes, error) {
	if node != "" && !ValidLabel(node) {
		return nil, ErrInvalidQuery
	}
	key := "processes|" + w.Key() + "|" + node
	// Shared and kept warm (shared.go): a cold read took 0.6-6.8 s on DemoShop
	// (2026-12-10) and the 5 s cache made each beat of the page cold again.
	value, err := s.shared(ctx, key, processesRange, func(ctx context.Context) (any, error) { return s.processesRead(ctx, w, node) })
	if err != nil {
		return nil, err
	}
	return value.(*Processes), nil
}

// processesRange gives the process list a freshness of 15 s (traceFreshFor).
var processesRange = Range{Key: "processes", Duration: 3 * time.Hour}

func (s *Service) processesRead(ctx context.Context, w Workspace, node string) (*Processes, error) {
	sel := nodeSelector(w)
	if node != "" {
		sel = nodeSelector(w, "node="+quote(node))
	}
	b := s.newBatch(ctx, Range{Key: "15m", Duration: 15 * time.Minute, Step: 30 * time.Second, Window: 5 * time.Minute})
	for name, metric := range map[string]string{"cpu": "artemis_process_cpu_percent", "rss": "artemis_process_memory_rss_bytes",
		"threads": "artemis_process_threads", "start": "artemis_process_start_time_seconds", "count": "artemis_process_count"} {
		b.instant(name, onHosts(w, metric+sel))
	}
	if err := b.wait(); err != nil {
		return nil, err
	}
	type id struct {
		node string
		pid  string
	}
	values := func(name string) map[id]float64 {
		out := map[id]float64{}
		for _, sample := range b.samples[name] {
			out[id{sample.Labels["node"], sample.Labels["pid"]}] = sample.Value
		}
		return out
	}
	rss, threads, start := values("rss"), values("threads"), values("start")
	out := &Processes{Workspace: w, Node: node, GeneratedAt: b.at.UTC(), Processes: []ProcessRow{}, Counts: []NodeCount{}}
	seen := map[id]bool{}
	for _, name := range []string{"cpu", "rss"} {
		for _, sample := range b.samples[name] {
			k := id{sample.Labels["node"], sample.Labels["pid"]}
			pid, err := strconv.Atoi(k.pid)
			if err != nil || seen[k] {
				continue
			}
			seen[k] = true
			row := ProcessRow{Node: k.node, PID: pid, Name: sample.Labels["comm"], Command: sample.Labels["command"], User: sample.Labels["user"],
				Namespace: sample.Labels["namespace"], Pod: sample.Labels["pod"]}
			if name == "cpu" {
				v := sample.Value
				row.CPUPct = &v
			}
			if v, ok := rss[k]; ok {
				row.RSSBytes = &v
			}
			if v, ok := threads[k]; ok {
				row.Threads = &v
			}
			if v, ok := start[k]; ok {
				at := int64(v)
				row.StartedAt = &at
			}
			out.Processes = append(out.Processes, row)
		}
	}
	value := func(p *float64) float64 {
		if p == nil {
			return -1
		}
		return *p
	}
	sort.Slice(out.Processes, func(i, j int) bool {
		a, b := out.Processes[i], out.Processes[j]
		if value(a.CPUPct) != value(b.CPUPct) {
			return value(a.CPUPct) > value(b.CPUPct)
		}
		if value(a.RSSBytes) != value(b.RSSBytes) {
			return value(a.RSSBytes) > value(b.RSSBytes)
		}
		if a.Node != b.Node {
			return a.Node < b.Node
		}
		return a.PID < b.PID
	})
	if len(out.Processes) > maxProcessRows {
		out.Processes = out.Processes[:maxProcessRows]
	}
	for _, sample := range b.samples["count"] {
		out.Counts = append(out.Counts, NodeCount{Node: sample.Labels["node"], Count: int(sample.Value)})
	}
	sort.Slice(out.Counts, func(i, j int) bool { return out.Counts[i].Node < out.Counts[j].Node })
	return out, nil
}
