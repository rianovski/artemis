package artemis

import (
	"context"
	"fmt"
	"sort"
	"time"
)

// Phase 5: security. Image vulnerabilities and configuration findings come
// from Kubescape's metric names, runtime process events from Tetragon's —
// produced since agent 0.14.0 by the Artemis Sensor itself (security_native.go). Both label everything
// the agent sees with its cluster's project, cluster-wide resources and host
// processes included, so detail is limited to the namespaces the workspace
// has pods in; what lies outside them is only counted.

var severities = []string{"critical", "high", "medium", "low"}

// ownedHosts are the machines whose agent labels their metrics with the
// workspace itself (a VM), as opposed to shared cluster nodes.
func ownedHosts(w Workspace) string {
	return fmt.Sprintf("group by (cluster, node) (node_boot_time_seconds{cluster=%s,project=%s})", quote(w.Cluster), quote(w.Project))
}

// SeverityCounts is one count per severity.
type SeverityCounts struct {
	Critical int `json:"critical"`
	High     int `json:"high"`
	Medium   int `json:"medium"`
	Low      int `json:"low"`
}

func (c *SeverityCounts) add(severity string, v float64) {
	n := int(v + 0.5)
	switch severity {
	case "critical":
		c.Critical += n
	case "high":
		c.High += n
	case "medium":
		c.Medium += n
	case "low":
		c.Low += n
	}
}

// WorkloadFindings is one workload's vulnerabilities and misconfigurations.
type WorkloadFindings struct {
	Namespace       string         `json:"namespace"`
	Workload        string         `json:"workload"`
	Kind            string         `json:"kind"`
	Containers      []string       `json:"containers"`
	Vulnerabilities SeverityCounts `json:"vulnerabilities"`
	Misconfigs      SeverityCounts `json:"misconfigurations"`
}

// RuntimeRow is a workload's process executions, or one program's on a host.
type RuntimeRow struct {
	Namespace string `json:"namespace"`
	Workload  string `json:"workload"`
	// Node is set for a process on the host itself (no pod).
	Node string `json:"node"`
	// Binary is set on a host's row. The agent counts a pod's per workload;
	// their names are an answer of their own (security_runtime.go).
	Binary string  `json:"binary"`
	Execs  float64 `json:"execs"`
	// New is set when the host did not run this binary, or the workload
	// started nothing, in the week before the range.
	New bool `json:"new"`
}

// Security is the security page.
type Security struct {
	Workspace       Workspace          `json:"workspace"`
	Range           string             `json:"range"`
	GeneratedAt     time.Time          `json:"generated_at"`
	Vulnerabilities SeverityCounts     `json:"vulnerabilities"`
	Misconfigs      SeverityCounts     `json:"misconfigurations"`
	Workloads       []WorkloadFindings `json:"workloads"`
	// ClusterFindings counts misconfigurations on cluster-wide resources
	// (roles, nodes, webhooks): the cluster's, not the workspace's.
	ClusterFindings SeverityCounts `json:"cluster_findings"`
	Runtime         []RuntimeRow   `json:"runtime"`
	RuntimeByType   []NameCount    `json:"runtime_by_type"`
	// HostEvents counts process events outside any pod (the node itself).
	HostEvents float64       `json:"host_events"`
	Activity   []NamedSeries `json:"activity"`
	// Scanners and Signals come from the Artemis Sensor's own security
	// (security_native.go).
	Scanners ScannerStatus  `json:"scanners"`
	Signals  []ThreatSignal `json:"signals"`
	// RuntimeNewMissing is set when the stores refused the week-before
	// comparison: no program is marked New, which says nothing.
	RuntimeNewMissing bool `json:"runtime_new_missing,omitempty"`
	// CanTriage is set per caller by the handler.
	CanTriage bool `json:"can_triage"`
}

// maxRuntimeRows keeps the runtime table to the busiest pairs.
const maxRuntimeRows = 25

// runtimeBaseline is the week before the range that "new" binaries are
// compared with.
const runtimeBaseline = 7 * 24 * time.Hour

// Security is read through shared (shared.go).
func (s *Service) Security(ctx context.Context, w Workspace, r Range) (*Security, error) {
	key := "security|" + w.Key() + "|" + r.Key
	value, err := s.sharedSlow(ctx, key, r, func(ctx context.Context) (any, error) { return s.securityRead(ctx, w, r) })
	if err != nil {
		return nil, err
	}
	return value.(*Security), nil
}

func (s *Service) securityRead(ctx context.Context, w Workspace, r Range) (*Security, error) {
	window := promDuration(r.Duration)
	b := s.newBatch(ctx, r)
	for _, sev := range severities {
		// Since agent 0.14 these carry the cluster only (security_native.go).
		b.instant("vuln_"+sev, inNamespaces(w, fmt.Sprintf("sum by (cluster, namespace, workload, workload_kind, workload_container_name) (%s)", fromMatcher(fmt.Sprintf("kubescape_vulnerabilities_total_workload_%s%s", sev, nodeSelector(w))))))
		b.instant("ctrl_"+sev, inNamespaces(w, fmt.Sprintf(`sum by (cluster, namespace, workload, workload_kind) (kubescape_controls_total_workload_%s%s)`, sev, nodeSelector(w, `namespace!=""`))))
	}
	// Cluster-wide objects one by one, so Kubernetes' own defaults count out.
	b.instant("cluster_controls", inCluster(w, fmt.Sprintf(`max by (workload, workload_kind, control, severity) (artemis_posture_control_failed%s)`, nodeSelector(w, `namespace=""`))))
	// Tetragon's own labels do not say whose a process is: a pod's events
	// carry its namespace, a host's carry none. Pod events count in the
	// workspace's namespaces, host events only on hosts that are the
	// workspace's own (a VM whose agent reports the workspace).
	tetragon := func(fn, by string, window time.Duration, extra ...string) string {
		podSel := nodeSelector(w, append([]string{`namespace!=""`}, extra...)...)
		hostSel := nodeSelector(w, append([]string{`namespace=""`}, extra...)...)
		// The points of a chart look back their window more than the range.
		days := b.days()
		if fn == "rate" {
			days = b.daysBy(window)
		}
		counted := func(sel string) string {
			switch {
			case !days:
				return fmt.Sprintf("%s(tetragon_events_total%s[%s])", fn, sel, promDuration(window))
			case fn == "rate":
				return fmt.Sprintf("(sum_over_time(%s%s[%s]) / %d)", dayTetragon, sel, promDuration(window), int(window.Seconds()))
			}
			return fmt.Sprintf("sum_over_time(%s%s[%s])", dayTetragon, sel, promDuration(window))
		}
		pods := inNamespaces(w, fmt.Sprintf("sum by (cluster, namespace, %s) (%s)", by, counted(podSel)))
		hosts := fmt.Sprintf("sum by (cluster, node, %s) (%s) * on (cluster, node) group_left() %s", by, counted(hostSel), ownedHosts(w))
		return fmt.Sprintf("(%s) or (%s)", pods, hosts)
	}
	b.instant("runtime", topPods(tetragon("increase", "workload, binary", r.Duration, `type="PROCESS_EXEC"`), maxRuntimeRows))
	// Binaries started in the range that the same workload or host did not
	// start in the week before it.
	// A pod's row has no node and a host's no namespace: each baseline keeps
	// the same labels as its rows, so "unless" matches them.
	baseline := func(by, sel string) string {
		if hasDays(r, runtimeBaseline) {
			return fmt.Sprintf("group by (%s) (last_over_time(%s%s[%s] offset %s))", by, dayTetragon, sel, promDuration(runtimeBaseline), window)
		}
		return fmt.Sprintf("group by (%s) (increase(tetragon_events_total%s[%s] offset %s) > 0)", by, sel, promDuration(runtimeBaseline), window)
	}
	// Optional: on a cluster whose CronJobs give every run its own workload
	// name, the week before can hold more series than the stores allow; the
	// page then stands without the New marks.
	b.optional("runtime_new", topPods(fmt.Sprintf("((%s) > 0) unless on (cluster, namespace, node, workload, binary) (%s or %s)",
		tetragon("increase", "workload, binary", r.Duration, `type="PROCESS_EXEC"`),
		baseline("cluster, namespace, workload, binary", nodeSelector(w, `namespace!=""`, `type="PROCESS_EXEC"`)),
		baseline("cluster, node, workload, binary", nodeSelector(w, `namespace=""`, `type="PROCESS_EXEC"`))), maxRuntimeRows))
	b.instant("runtime_types", tetragon("increase", "type", r.Duration))
	hostEvents := fmt.Sprintf("increase(tetragon_events_total%s[%s])", nodeSelector(w, `namespace=""`), window)
	if b.days() {
		hostEvents = fmt.Sprintf("sum_over_time(%s%s[%s])", dayTetragon, nodeSelector(w, `namespace=""`), window)
	}
	b.instant("host_events", fmt.Sprintf("sum(sum by (cluster, node) (%s) * on (cluster, node) group_left() %s)", hostEvents, ownedHosts(w)))
	b.rangeQuery("activity", fmt.Sprintf("sum by (type) (%s)", tetragon("rate", "type", r.Window)))
	s.securityExtras(b, w, r)
	if err := b.wait(); err != nil {
		return nil, err
	}
	out := &Security{Workspace: w, Range: r.Key, GeneratedAt: b.at.UTC(), Workloads: []WorkloadFindings{}, Runtime: []RuntimeRow{}, RuntimeByType: []NameCount{}}
	workloads := map[string]*WorkloadFindings{}
	get := func(l map[string]string) *WorkloadFindings {
		k := l["namespace"] + "/" + l["workload_kind"] + "/" + l["workload"]
		if workloads[k] == nil {
			workloads[k] = &WorkloadFindings{Namespace: l["namespace"], Workload: l["workload"], Kind: l["workload_kind"], Containers: []string{}}
		}
		return workloads[k]
	}
	for _, sev := range severities {
		for _, sample := range b.samples["vuln_"+sev] {
			wl := get(sample.Labels)
			wl.Vulnerabilities.add(sev, sample.Value)
			out.Vulnerabilities.add(sev, sample.Value)
			if c := sample.Labels["workload_container_name"]; c != "" && !contains(wl.Containers, c) {
				wl.Containers = append(wl.Containers, c)
			}
		}
		for _, sample := range b.samples["ctrl_"+sev] {
			get(sample.Labels).Misconfigs.add(sev, sample.Value)
			out.Misconfigs.add(sev, sample.Value)
		}
	}
	for _, sample := range b.samples["cluster_controls"] {
		if l := sample.Labels; !KubernetesDefault(l["workload_kind"], l["workload"], l["control"]) {
			out.ClusterFindings.add(l["severity"], 1)
		}
	}
	for _, wl := range workloads {
		sort.Strings(wl.Containers)
		out.Workloads = append(out.Workloads, *wl)
	}
	weight := func(c SeverityCounts) int { return c.Critical*1000000 + c.High*1000 + c.Medium }
	sort.Slice(out.Workloads, func(i, j int) bool {
		a, b := out.Workloads[i], out.Workloads[j]
		if wa, wb := weight(a.Vulnerabilities)+weight(a.Misconfigs), weight(b.Vulnerabilities)+weight(b.Misconfigs); wa != wb {
			return wa > wb
		}
		return a.Namespace+"/"+a.Workload < b.Namespace+"/"+b.Workload
	})
	for _, sample := range b.samples["runtime"] {
		l := sample.Labels
		if sample.Value < 0.5 {
			continue
		}
		out.Runtime = append(out.Runtime, RuntimeRow{Namespace: l["namespace"], Workload: l["workload"], Node: l["node"], Binary: l["binary"], Execs: sample.Value})
	}
	// New binaries are marked, and listed even when they are not among the busiest.
	rowKey := func(l map[string]string) string {
		return l["namespace"] + "|" + l["node"] + "|" + l["workload"] + "|" + l["binary"]
	}
	listed := map[string]int{}
	for i, row := range out.Runtime {
		listed[rowKey(map[string]string{"namespace": row.Namespace, "node": row.Node, "workload": row.Workload, "binary": row.Binary})] = i
	}
	out.RuntimeNewMissing = b.wasSkipped("runtime_new")
	for _, sample := range b.samples["runtime_new"] {
		l := sample.Labels
		if sample.Value < 0.5 {
			continue
		}
		if i, ok := listed[rowKey(l)]; ok {
			out.Runtime[i].New = true
			continue
		}
		out.Runtime = append(out.Runtime, RuntimeRow{Namespace: l["namespace"], Workload: l["workload"], Node: l["node"], Binary: l["binary"], Execs: sample.Value, New: true})
	}
	sort.Slice(out.Runtime, func(i, j int) bool {
		if out.Runtime[i].New != out.Runtime[j].New {
			return out.Runtime[i].New
		}
		return out.Runtime[i].Execs > out.Runtime[j].Execs
	})
	types := map[string]float64{}
	for _, sample := range b.samples["runtime_types"] {
		types[sample.Labels["type"]] += sample.Value
	}
	for name, count := range types {
		out.RuntimeByType = append(out.RuntimeByType, NameCount{Name: name, Count: count})
	}
	sort.Slice(out.RuntimeByType, func(i, j int) bool { return out.RuntimeByType[i].Name < out.RuntimeByType[j].Name })
	if samples := b.samples["host_events"]; len(samples) > 0 {
		if v := number(samples[0].Value); v != nil {
			out.HostEvents = *v
		}
	}
	out.Activity = named(b.series["activity"], "type", 1)
	s.fillSecurityExtras(b, out)
	return out, nil
}
