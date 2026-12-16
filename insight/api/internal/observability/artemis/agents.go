package artemis

import (
	"context"
	"fmt"
	"sort"
	"strconv"
	"strings"
	"time"
)

// Infrastructure › Agents: the health of the Artemis Sensors themselves, from
// the artemis_sensor_* series each one sends about itself. These series name a
// cluster and a node, not a project, so a team's workspace grant cannot scope
// them and only administrators open the page.

const (
	AgentHealthy  = "healthy"
	AgentDegraded = "degraded"
	AgentSilent   = "silent"

	ModuleUp          = "up"
	ModuleDown        = "down"
	ModuleUnsupported = "unsupported"
)

const (
	agentSilentAfter = 5 * time.Minute
	agentLookback    = "24h"
	agentWindow      = "15m"
	agentGroup       = "cluster, service_instance_id, service_name"

	// What the container is charged for, which is what its limit applies to.
	// The process's RSS also counts mapped eBPF memory charged elsewhere and
	// can read far above the limit. A cluster agent and a VM have no such
	// series and keep their RSS.
	agentWorkingSet = `container_memory_working_set_bytes{namespace="artemis",container="artemis-sensor"`

	// docs/PLAN.md's resource budget: a target, so going over it warns and
	// never changes an agent's status.
	agentNodeBudgetBytes    = 80 << 20
	agentClusterBudgetBytes = 100 << 20
	clusterAgentService     = "artemis-sensor-cluster"
)

// AgentModule is one program the agent runs beside it.
type AgentModule struct {
	Name  string `json:"name"`
	State string `json:"state"`
}

// Agent is one running agent: one per node, plus one per cluster.
type Agent struct {
	Cluster           string        `json:"cluster"`
	Name              string        `json:"name"`
	Role              string        `json:"role"`
	Status            string        `json:"status"`
	Problems          []string      `json:"problems"`
	LastSeen          *time.Time    `json:"last_seen,omitempty"`
	Version           string        `json:"version,omitempty"`
	Kernel            string        `json:"kernel,omitempty"`
	CPUCores          *float64      `json:"cpu_cores"`
	MemoryBytes       *float64      `json:"memory_bytes"`
	MemoryBudgetBytes float64       `json:"memory_budget_bytes"`
	MemoryLimitBytes  *float64      `json:"memory_limit_bytes"`
	StartedAt         *time.Time    `json:"started_at,omitempty"`
	Series            *float64      `json:"series"`
	ExportBytesPerSec *float64      `json:"export_bytes_per_second"`
	ExportSent        float64       `json:"export_sent"`
	ExportFailed      float64       `json:"export_failed"`
	ExportDropped     float64       `json:"export_dropped"`
	LogsDropped       float64       `json:"logs_dropped"`
	LogSpoolBytes     *float64      `json:"log_spool_bytes"`
	SlowestCollector  string        `json:"slowest_collector,omitempty"`
	SlowestSeconds    *float64      `json:"slowest_seconds"`
	Modules           []AgentModule `json:"modules"`
}

// Agents is the Agents page.
type Agents struct {
	GeneratedAt time.Time `json:"generated_at"`
	Window      string    `json:"window"`
	Agents      []Agent   `json:"agents"`
}

func agentLatest(metric string) string {
	return "max by (" + agentGroup + ") (" + metric + ")"
}

func agentKey(labels map[string]string) string {
	return labels["cluster"] + "\x00" + labels["service_instance_id"]
}

// supportsProfiling is the profiler's own rule: it switches itself off on a
// kernel older than 5.10, which is not a fault. An unreadable release is not
// excused.
func supportsProfiling(release string) bool {
	parts := strings.SplitN(release, ".", 3)
	if len(parts) < 2 {
		return true
	}
	major, errMajor := strconv.Atoi(parts[0])
	minor, errMinor := strconv.Atoi(parts[1])
	if errMajor != nil || errMinor != nil {
		return true
	}
	return major > 5 || (major == 5 && minor >= 10)
}

func moduleState(module string, up bool, kernel string) string {
	switch {
	case up:
		return ModuleUp
	case module == "profiling" && kernel != "" && !supportsProfiling(kernel):
		return ModuleUnsupported
	default:
		return ModuleDown
	}
}

// classify sets an agent's status. Silence wins: an agent that stopped
// reporting says nothing true about its export or modules.
func (a *Agent) classify(now time.Time, listFailures []string) {
	a.Problems = []string{}
	if a.LastSeen == nil || now.Sub(*a.LastSeen) > agentSilentAfter {
		a.Status = AgentSilent
		a.Problems = append(a.Problems, "Stopped reporting")
		return
	}
	if a.ExportDropped >= 1 {
		a.Problems = append(a.Problems, "Dropped metric batches")
	} else if a.ExportFailed >= 1 {
		a.Problems = append(a.Problems, "Sending metrics failed")
	}
	if a.LogsDropped >= 1 {
		a.Problems = append(a.Problems, "Dropped log lines")
	}
	if a.LogSpoolBytes != nil && *a.LogSpoolBytes > 0 {
		a.Problems = append(a.Problems, "Logs waiting to be sent")
	}
	for _, m := range a.Modules {
		if m.State == ModuleDown {
			a.Problems = append(a.Problems, "Module not running: "+m.Name)
		}
	}
	for _, resource := range listFailures {
		a.Problems = append(a.Problems, "Cannot list "+resource)
	}
	a.Status = AgentHealthy
	if len(a.Problems) > 0 {
		a.Status = AgentDegraded
	}
}

func agentStatusRank(status string) int {
	switch status {
	case AgentSilent:
		return 0
	case AgentDegraded:
		return 1
	}
	return 2
}

// Agents reads every agent's health. An agent stays on the list for a day
// after its last report, so one that dies shows as silent instead of vanishing.
func (s *Service) Agents(ctx context.Context) (*Agents, error) {
	const key = "agents"
	if value, ok := s.cached(key); ok {
		return value.(*Agents), nil
	}
	b := s.newBatch(ctx, Range{Key: "15m", Duration: 15 * time.Minute, Step: time.Minute, Window: 5 * time.Minute})
	increase := func(metric string) string {
		return fmt.Sprintf("sum by (%s, result) (increase(%s[%s]))", agentGroup, metric, agentWindow)
	}
	b.instant("seen", fmt.Sprintf("max by (%s) (max_over_time(timestamp(artemis_sensor_memory_rss_bytes)[%s:1m]))", agentGroup, agentLookback))
	b.instant("cpu", fmt.Sprintf("max by (%s) (rate(artemis_sensor_cpu_seconds_total[5m]))", agentGroup))
	b.instant("memory", agentLatest("artemis_sensor_memory_rss_bytes"))
	b.instant("working_set", "max by (cluster, service_instance_id) ("+agentWorkingSet+"})")
	b.instant("limit", agentLatest("artemis_sensor_memory_limit_bytes"))
	b.instant("started", agentLatest("artemis_sensor_start_time_seconds"))
	b.instant("series", agentLatest("artemis_sensor_series"))
	b.instant("spool", agentLatest("artemis_sensor_log_spool_bytes"))
	b.instant("bytes", fmt.Sprintf("max by (%s) (rate(artemis_sensor_export_bytes_total[5m]))", agentGroup))
	b.instant("export", increase("artemis_sensor_export_batches_total"))
	b.instant("logs", increase("artemis_sensor_log_lines_total"))
	b.instant("build", "max by ("+agentGroup+", version) (artemis_sensor_build_info)")
	b.instant("modules", "max by ("+agentGroup+", module) (artemis_sensor_module_up)")
	b.instant("lists", "max by ("+agentGroup+", resource) (artemis_sensor_list_success) == 0")
	b.instant("collect", "max by ("+agentGroup+", collector) (artemis_sensor_collect_duration_seconds)")
	b.instant("kernel", "max by (cluster, service_instance_id, release) (node_uname_info)")
	if err := b.wait(); err != nil {
		return nil, err
	}

	byKey := map[string]*Agent{}
	for _, sample := range b.samples["seen"] {
		seen := time.Unix(int64(sample.Value), 0).UTC()
		role, budget := "node", float64(agentNodeBudgetBytes)
		if sample.Labels["service_name"] == clusterAgentService {
			role, budget = "cluster", agentClusterBudgetBytes
		}
		byKey[agentKey(sample.Labels)] = &Agent{Cluster: sample.Labels["cluster"], Name: sample.Labels["service_instance_id"], Role: role,
			LastSeen: &seen, MemoryBudgetBytes: budget, Modules: []AgentModule{}}
	}
	each := func(name string, apply func(a *Agent, sample Sample)) {
		for _, sample := range b.samples[name] {
			if a := byKey[agentKey(sample.Labels)]; a != nil {
				apply(a, sample)
			}
		}
	}
	each("kernel", func(a *Agent, sample Sample) { a.Kernel = sample.Labels["release"] })
	// During an upgrade the old build's series lingers beside the new one.
	each("build", func(a *Agent, sample Sample) {
		if sample.Labels["version"] > a.Version {
			a.Version = sample.Labels["version"]
		}
	})
	each("cpu", func(a *Agent, sample Sample) { a.CPUCores = number(sample.Value) })
	each("memory", func(a *Agent, sample Sample) { a.MemoryBytes = number(sample.Value) })
	each("working_set", func(a *Agent, sample Sample) { a.MemoryBytes = number(sample.Value) })
	each("limit", func(a *Agent, sample Sample) { a.MemoryLimitBytes = number(sample.Value) })
	each("started", func(a *Agent, sample Sample) {
		started := time.Unix(int64(sample.Value), 0).UTC()
		a.StartedAt = &started
	})
	each("series", func(a *Agent, sample Sample) { a.Series = number(sample.Value) })
	each("spool", func(a *Agent, sample Sample) { a.LogSpoolBytes = number(sample.Value) })
	each("bytes", func(a *Agent, sample Sample) { a.ExportBytesPerSec = number(sample.Value) })
	each("export", func(a *Agent, sample Sample) {
		switch sample.Labels["result"] {
		case "sent":
			a.ExportSent = sample.Value
		case "failed":
			a.ExportFailed = sample.Value
		case "dropped":
			a.ExportDropped = sample.Value
		}
	})
	each("logs", func(a *Agent, sample Sample) {
		if sample.Labels["result"] == "dropped" {
			a.LogsDropped = sample.Value
		}
	})
	each("modules", func(a *Agent, sample Sample) {
		a.Modules = append(a.Modules, AgentModule{Name: sample.Labels["module"], State: moduleState(sample.Labels["module"], sample.Value >= 1, a.Kernel)})
	})
	each("collect", func(a *Agent, sample Sample) {
		if a.SlowestSeconds == nil || sample.Value > *a.SlowestSeconds {
			a.SlowestCollector, a.SlowestSeconds = sample.Labels["collector"], number(sample.Value)
		}
	})
	listFailures := map[string][]string{}
	for _, sample := range b.samples["lists"] {
		k := agentKey(sample.Labels)
		listFailures[k] = append(listFailures[k], sample.Labels["resource"])
	}

	out := &Agents{GeneratedAt: b.at.UTC(), Window: agentWindow, Agents: make([]Agent, 0, len(byKey))}
	for k, a := range byKey {
		sort.Slice(a.Modules, func(i, j int) bool { return a.Modules[i].Name < a.Modules[j].Name })
		sort.Strings(listFailures[k])
		a.classify(s.endOf(Range{}), listFailures[k])
		out.Agents = append(out.Agents, *a)
	}
	sort.Slice(out.Agents, func(i, j int) bool {
		x, y := out.Agents[i], out.Agents[j]
		if rx, ry := agentStatusRank(x.Status), agentStatusRank(y.Status); rx != ry {
			return rx < ry
		}
		if x.Cluster != y.Cluster {
			return x.Cluster < y.Cluster
		}
		return x.Name < y.Name
	})
	s.remember(key, out)
	return out, nil
}

// AgentDetail is one agent's history.
type AgentDetail struct {
	Range      string        `json:"range"`
	CPU        []NamedSeries `json:"cpu"`
	Memory     []NamedSeries `json:"memory"`
	Series     []NamedSeries `json:"series"`
	Sent       []NamedSeries `json:"sent"`
	Failures   []NamedSeries `json:"failures"`
	Collectors []NamedSeries `json:"collectors"`
	Logs       []LogLine     `json:"logs"`
}

// AgentHistory reads one agent's charts over a range, and its recent logs.
// A log failure leaves the charts standing.
func (s *Service) AgentHistory(ctx context.Context, r Range, cluster, name string) (*AgentDetail, error) {
	if !ValidLabel(cluster) || !ValidLabel(name) {
		return nil, ErrInvalidQuery
	}
	key := "agent|" + r.Key + "|" + cluster + "|" + name
	if value, ok := s.cached(key); ok {
		return value.(*AgentDetail), nil
	}
	sel := "{cluster=" + quote(cluster) + ",service_instance_id=" + quote(name) + "}"
	b := s.newBatch(ctx, r)
	b.rangeQuery("cpu", "max(rate(artemis_sensor_cpu_seconds_total"+sel+"[5m]))")
	b.rangeQuery("memory", "max("+agentWorkingSet+",cluster="+quote(cluster)+",service_instance_id="+quote(name)+"}) or max(artemis_sensor_memory_rss_bytes"+sel+")")
	b.rangeQuery("limit", "max(artemis_sensor_memory_limit_bytes"+sel+")")
	b.rangeQuery("series", "max(artemis_sensor_series"+sel+")")
	b.rangeQuery("sent", "max(rate(artemis_sensor_export_bytes_total"+sel+"[5m]))")
	b.rangeQuery("failures", "sum by (result) (increase(artemis_sensor_export_batches_total"+strings.Replace(sel, "}", `,result!="sent"}`, 1)+"[5m]))")
	b.rangeQuery("collectors", "max by (collector) (artemis_sensor_collect_duration_seconds"+sel+")")
	if err := b.wait(); err != nil {
		return nil, err
	}
	single := func(series []Series, name string) []NamedSeries {
		lines := named(series, "", 1)
		for i := range lines {
			lines[i].Name = name
		}
		return lines
	}
	out := &AgentDetail{Range: r.Key, CPU: single(b.series["cpu"], "CPU"), Series: single(b.series["series"], "Series"), Sent: single(b.series["sent"], "Sent"),
		Memory:     append(single(b.series["memory"], "Used"), single(b.series["limit"], "Limit")...),
		Failures:   named(b.series["failures"], "result", 1),
		Collectors: named(b.series["collectors"], "collector", 1),
		Logs:       s.agentLogs(ctx, cluster, name)}
	s.remember(key, out)
	return out, nil
}

const (
	agentLogLines  = 100
	agentLogWindow = time.Hour
)

// agentLogs reads an agent's own recent log lines. A node agent is found by
// its node; a cluster agent's name is its cluster, and its pod names it.
func (s *Service) agentLogs(ctx context.Context, cluster, name string) []LogLine {
	if s.lt == nil {
		return []LogLine{}
	}
	where := `container="artemis-sensor",node=` + quote(name)
	if name == cluster {
		where = `container="agent",pod=~"artemis-sensor-cluster-.*"`
	}
	query := "{cluster=" + quote(cluster) + `,namespace="artemis",` + where + "}"
	end := s.now()
	streams, err := s.lt.LokiStreams(ctx, query, end.Add(-agentLogWindow), end, agentLogLines)
	if err != nil {
		return []LogLine{}
	}
	lines := toLines(streams)
	if len(lines) > agentLogLines {
		lines = lines[:agentLogLines]
	}
	return lines
}
