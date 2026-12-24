package artemis

import (
	"fmt"
	"math"
	"sort"
	"strings"
	"time"
)

// Observability phase 14.0: what needs attention in a workspace, on one page.
//
// Every other page explains one thing once someone has opened it. Health reads
// the pages core-api already builds (each cached, each scoped to the
// workspace) and joins what they report into issues: one per service,
// workload, pod, node, volume or check, however many sources speak about it.
// BuildHealth is a pure function of those pages, so the rules can be tested
// without a metrics store, and a page that could not be read is a source
// marked "unavailable", never a source that found nothing.

const (
	HealthCritical = "critical"
	HealthWarning  = "warning"
	HealthInfo     = "info"
	HealthOK       = "ok"
)

// HealthEntity is what an issue is about. Kind is service, workload, pod,
// node, volume, check or workspace.
type HealthEntity struct {
	Kind      string `json:"kind"`
	Namespace string `json:"namespace,omitempty"`
	Name      string `json:"name"`
}

func (e HealthEntity) key() string { return e.Kind + "|" + e.Namespace + "|" + e.Name }

// HealthSignal is one source's statement about an entity. Reason carries what
// the page's explanation rules match on: a monitor's template, an anomaly's
// signal, a container's waiting or termination reason.
type HealthSignal struct {
	Source   string     `json:"source"`
	Severity string     `json:"severity"`
	Title    string     `json:"title"`
	Detail   string     `json:"detail"`
	Reason   string     `json:"reason,omitempty"`
	Since    *time.Time `json:"since,omitempty"`
	Value    *float64   `json:"value,omitempty"`
	Change   *float64   `json:"change_pct,omitempty"`
	// View is the Observability view that shows the evidence.
	View string `json:"view"`
	// Ref names the row there: an error issue's id, a pod of the workload.
	Ref string `json:"ref,omitempty"`
}

// HealthChange is something that happened to the entity shortly before or
// while the issue was open: a release, a Kubernetes event, a restart.
type HealthChange struct {
	Time   time.Time `json:"time"`
	Kind   string    `json:"kind"`
	Title  string    `json:"title"`
	Detail string    `json:"detail"`
	Reason string    `json:"reason,omitempty"`
}

// HealthIssue is everything known to be wrong with one entity.
type HealthIssue struct {
	ID       string         `json:"id"`
	Severity string         `json:"severity"`
	Entity   HealthEntity   `json:"entity"`
	Title    string         `json:"title"`
	Since    *time.Time     `json:"since,omitempty"`
	Sources  []string       `json:"sources"`
	Signals  []HealthSignal `json:"signals"`
	Changes  []HealthChange `json:"changes"`
}

// HealthSource says whether one kind of evidence was read and how much of it
// there was, so "nothing needs attention" can say what that covers.
type HealthSource struct {
	Key     string `json:"key"`
	Label   string `json:"label"`
	Status  string `json:"status"` // ok, unavailable, none, pending (still being read)
	Checked int    `json:"checked"`
	Unit    string `json:"unit"`
	Found   int    `json:"found"`
}

// HealthCounts are the issues per severity.
type HealthCounts struct {
	Critical int `json:"critical"`
	Warning  int `json:"warning"`
	Info     int `json:"info"`
}

// Health is the Home page.
type Health struct {
	Workspace   Workspace      `json:"workspace"`
	Range       string         `json:"range"`
	GeneratedAt time.Time      `json:"generated_at"`
	Status      string         `json:"status"`
	Counts      HealthCounts   `json:"counts"`
	Issues      []HealthIssue  `json:"issues"`
	Sources     []HealthSource `json:"sources"`
	// Releases in the range, newest first, whether or not anything is wrong.
	Releases []HealthChange `json:"releases"`
	// Pending: this answer joins the parts read so far, while the others are
	// still being read; the page shows it and asks again (Progress counts
	// the parts). Absent on a whole answer.
	Pending  bool            `json:"pending,omitempty"`
	Progress *HealthProgress `json:"progress,omitempty"`
}

// HealthProgress counts the parts of a Home answer: done were read or gave
// up, of total.
type HealthProgress struct {
	Done  int `json:"done"`
	Total int `json:"total"`
}

// HealthInputs are the pages Health joins. A nil page was not readable.
// MonitorsRead and SignalsRead tell an empty list from an unread one;
// SignalsAllowed is false for a session without observability:siem, whose
// page then says nothing about security signals at all.
type HealthInputs struct {
	Workspace Workspace
	Range     Range
	Now       time.Time

	Overview    *Overview
	SLOs        *SLOs
	Errors      *Errors
	IssueStates map[string]IssueState
	Watchdog    *Watchdog
	Kubernetes  *Kubernetes
	Workloads   *Workloads
	Hosts       *Hosts
	Synthetics  *Synthetics
	Events      *Events
	Databases   *Databases
	Queues      *Queues
	DNS         *DNS
	// Connects are the connections the pods could not open (health_connects.go).
	Connects *ConnectFailures
	// Apps are the web and mobile apps people use (health_apps.go).
	Apps []AppCheck
	// Deploys is the latest deployments, judged (phase 15.5).
	Deploys *DeploymentChecks

	Monitors     []Monitor
	MonitorsRead bool

	Signals        []SiemSignal
	SignalsRead    bool
	SignalsAllowed bool

	// Pending holds the source keys (HealthSource.Key) whose parts are still
	// being read, and Progress how many parts are done, for an answer given
	// before the read is over; both are empty on a whole answer.
	Pending  map[string]bool
	Progress *HealthProgress
}

const (
	// A service's error rate, as the service list colours it.
	healthErrorWarn, healthErrorCritical = 1.0, 5.0
	// Hosts: the monitors' default thresholds.
	healthDiskWarn, healthDiskCritical     = 80.0, 90.0
	healthMemoryWarn, healthMemoryCritical = 85.0, 95.0
	healthCPUWarn                          = 95.0
	// Pressure stall information: the share of time tasks waited.
	healthMemPressureWarn, healthMemPressureCritical = 10.0, 25.0
	healthIOPressureWarn, healthIOPressureCritical   = 20.0, 50.0
	healthConntrackWarn, healthConntrackCritical     = 75.0, 90.0
	healthDiskBusyWarn, healthDiskBusyCritical       = 80.0, 95.0
	healthVolumeWarn, healthVolumeCritical           = 80.0, 90.0
	// A disk or volume that is full within this many days at its present rate.
	healthFullSoonDays = 3.0
	// A transaction left open this many seconds holds locks and stops vacuum.
	healthLongTxWarn, healthLongTxCritical    = 300.0, 1800.0
	healthBlockedWarn, healthBlockedCritical  = 1.0, 5.0
	healthConnWarn, healthConnCritical        = 80.0, 95.0
	healthRedisMemoryWarn, healthRedisHitWarn = 90.0, 50.0
	// DNS: a pod is failing when at least this share of its queries got a
	// resolver failure or no answer, at a rate worth judging.
	healthDNSFailurePct, healthDNSMinRPS   = 5.0, 0.2
	healthCertWarnDays, healthCertCritDays = 14.0, 3.0
	// An error is new when it first appeared after this share of the range.
	healthNewErrorAfter = 0.1
	healthMaxNewErrors  = 3
	healthMaxChanges    = 6
	healthMaxIssues     = 200
	// Changes are read from this long before an issue started.
	healthChangeLead = time.Hour
)

var healthSeverityRank = map[string]int{HealthCritical: 3, HealthWarning: 2, HealthInfo: 1}

// waitingCritical are the waiting reasons that mean a container cannot start.
var waitingCritical = map[string]bool{
	"CrashLoopBackOff": true, "ImagePullBackOff": true, "ErrImagePull": true, "InvalidImageName": true,
	"CreateContainerConfigError": true, "CreateContainerError": true, "RunContainerError": true,
}

type healthBuilder struct {
	in     HealthInputs
	issues map[string]*HealthIssue
	order  []string
	owner  map[string]HealthEntity // namespace/pod → its workload
}

func (b *healthBuilder) add(e HealthEntity, s HealthSignal) {
	if e.Name == "" {
		return
	}
	// A CronJob's runs report under their own names (orders-sync-29949000);
	// the service a person looks after is the CronJob, as the service list
	// shows it, so every run speaks about one issue.
	if e.Kind == "service" && ServiceKind(e.Name, "") == KindJob {
		e.Name = ServiceGroup(e.Name)
	}
	issue, ok := b.issues[e.key()]
	if !ok {
		issue = &HealthIssue{ID: e.key(), Entity: e, Signals: []HealthSignal{}, Changes: []HealthChange{}, Sources: []string{}}
		b.issues[e.key()] = issue
		b.order = append(b.order, e.key())
	}
	issue.Signals = append(issue.Signals, s)
}

// podEntity is the workload a pod belongs to, or the pod itself when its
// owner is not known. Ref keeps the pod's name for the link.
func (b *healthBuilder) podEntity(namespace, pod string) HealthEntity {
	if owner, ok := b.owner[namespace+"/"+pod]; ok {
		return owner
	}
	if cronJobRunPod.MatchString(pod) {
		return HealthEntity{Kind: "workload", Namespace: namespace, Name: cronJobRunPod.ReplaceAllString(pod, "")}
	}
	return HealthEntity{Kind: "pod", Namespace: namespace, Name: pod}
}

// healthWorkload is the workload a person looks after: the Jobs a CronJob
// starts (<cronjob>-<scheduled minute>) are the CronJob, so a schedule whose
// runs keep failing is one issue instead of one per run.
func healthWorkload(owner, kind string) string {
	if kind == "Job" {
		return ServiceGroup(owner)
	}
	return owner
}

func pctText(v float64) string { return fmt.Sprintf("%.1f%%", v) }

func timePtr(t time.Time) *time.Time {
	if t.IsZero() {
		return nil
	}
	return &t
}

func valuePtr(v float64) *float64 { return &v }

// BuildHealth joins the pages into issues.
func BuildHealth(in HealthInputs) *Health {
	b := &healthBuilder{in: in, issues: map[string]*HealthIssue{}, owner: map[string]HealthEntity{}}
	out := &Health{Workspace: in.Workspace, Range: in.Range.Key, GeneratedAt: in.Now.UTC(), Issues: []HealthIssue{}, Sources: []HealthSource{}, Releases: []HealthChange{}}
	if in.Workloads != nil {
		for _, pod := range in.Workloads.Pods {
			if pod.Owner != "" {
				b.owner[pod.Namespace+"/"+pod.Pod] = HealthEntity{Kind: "workload", Namespace: pod.Namespace, Name: healthWorkload(pod.Owner, pod.OwnerKind)}
			}
		}
	}
	if in.Progress != nil && in.Progress.Done < in.Progress.Total {
		out.Pending = true
		progress := *in.Progress
		out.Progress = &progress
	}
	source := func(key, label, unit string, read bool, checked int, found int) {
		status := "ok"
		switch {
		case in.Pending[key]:
			status = "pending"
		case !read:
			status = "unavailable"
		case checked == 0:
			status = "none"
		}
		out.Sources = append(out.Sources, HealthSource{Key: key, Label: label, Status: status, Checked: checked, Unit: unit, Found: found})
	}

	if in.Workspace.Cluster == ProjectAzure {
		// An Azure application: its monitors and its App Services, nothing an
		// agent sends.
		monitors, found := b.monitors()
		source("monitors", "Monitors", "monitors", in.MonitorsRead, monitors, found)
		sites, found := b.appServices()
		source("azure", "App Services", "App Services", in.Overview != nil, sites, found)
	} else {
		b.agentSources(out, source)
	}

	for _, key := range b.order {
		issue := b.issues[key]
		b.finish(issue)
		out.Issues = append(out.Issues, *issue)
	}
	sort.SliceStable(out.Issues, func(i, j int) bool {
		x, y := out.Issues[i], out.Issues[j]
		if healthSeverityRank[x.Severity] != healthSeverityRank[y.Severity] {
			return healthSeverityRank[x.Severity] > healthSeverityRank[y.Severity]
		}
		if len(x.Sources) != len(y.Sources) {
			return len(x.Sources) > len(y.Sources)
		}
		// Newest first; an issue with no start time goes after the dated ones.
		switch {
		case x.Since != nil && y.Since != nil && !x.Since.Equal(*y.Since):
			return x.Since.After(*y.Since)
		case (x.Since == nil) != (y.Since == nil):
			return x.Since != nil
		}
		return x.ID < y.ID
	})
	for _, issue := range out.Issues {
		switch issue.Severity {
		case HealthCritical:
			out.Counts.Critical++
		case HealthWarning:
			out.Counts.Warning++
		default:
			out.Counts.Info++
		}
	}
	if len(out.Issues) > healthMaxIssues {
		out.Issues = out.Issues[:healthMaxIssues]
	}
	out.Status = HealthOK
	switch {
	case out.Counts.Critical > 0:
		out.Status = HealthCritical
	case out.Counts.Warning > 0:
		out.Status = HealthWarning
	}
	if in.Events != nil {
		for _, e := range in.Events.Events {
			if e.Kind == "deploy" && len(out.Releases) < 10 {
				out.Releases = append(out.Releases, HealthChange{Time: e.Time, Kind: e.Kind, Title: e.Title, Detail: e.Detail})
			}
		}
	}
	return out
}

// agentSources reads what an agent's application has: services, SLOs,
// errors, workloads, hosts and the rest.
func (b *healthBuilder) agentSources(out *Health, source func(key, label, unit string, read bool, checked int, found int)) {
	in := b.in
	monitors, found := b.monitors()
	source("monitors", "Monitors", "monitors", in.MonitorsRead, monitors, found)
	services, found := b.services()
	source("services", "Service error rate", "services", in.Overview != nil, services, found)
	services, found = b.slos()
	source("slo", "SLO burn", "services", in.SLOs != nil, services, found)
	groups, found := b.errors()
	source("errors", "New errors", "error groups", in.Errors != nil, groups, found)
	checked, found := b.anomalies()
	source("watchdog", "Watchdog", "signals", in.Watchdog != nil, checked, found)
	pods, found := b.workloads()
	source("workloads", "Pods and deployments", "pods", in.Workloads != nil, pods, found)
	objects, found := b.kubernetes()
	source("kubernetes", "Containers, nodes and volumes", "objects", in.Kubernetes != nil, objects, found)
	hosts, found := b.hosts()
	source("hosts", "Hosts", "hosts", in.Hosts != nil, hosts, found)
	probes, found := b.synthetics()
	source("synthetics", "Synthetic checks", "checks", in.Synthetics != nil, probes, found)
	// A source shown only once read is shown while it is being read too.
	if in.Databases != nil || in.Pending["database"] {
		instances, found := 0, 0
		if in.Databases != nil {
			instances, found = b.databases()
		}
		source("database", "Databases", "instances", true, instances, found)
	}
	// Queues are listed once the workspace has some.
	if in.Queues != nil && len(in.Queues.RabbitMQ)+len(in.Queues.Kafka) > 0 || in.Pending["queue"] {
		queues, found := 0, 0
		if in.Queues != nil {
			queues, found = b.queues()
		}
		source("queue", "Queues", "queues", true, queues, found)
	}
	// Apps are listed once a browser or a phone has reported.
	if len(in.Apps) > 0 || in.Pending["app"] {
		apps, found := b.apps()
		source("app", "Web and mobile apps", "apps", true, apps, found)
	}
	// Connections appear once the agent's network capture reports them.
	if (in.Connects != nil && in.Connects.Pods > 0) || in.Pending["connects"] {
		pods, found := 0, 0
		if in.Connects != nil {
			pods, found = b.connects()
		}
		source("connects", "Connections", "pods", true, pods, found)
	}
	// DNS appears only once the agent sends it; before that it is not a source.
	if (in.DNS != nil && in.DNS.Available) || in.Pending["dns"] {
		pods, found := 0, 0
		if in.DNS != nil {
			pods, found = b.dns()
		}
		source("dns", "DNS", "pods", true, pods, found)
	}
	// Deployments appear once the workspace has image versions to judge.
	if in.Deploys != nil || in.Pending["deployments"] {
		judged, found := 0, 0
		if in.Deploys != nil {
			judged, found = b.deployments()
		}
		source("deployments", "Deployments", "deployments", true, judged, found)
	}
	if in.SignalsAllowed {
		signals, found := b.signals()
		// No open signal is the normal state, not a source with nothing to read.
		status := "ok"
		switch {
		case in.Pending["security"]:
			status = "pending"
		case !in.SignalsRead:
			status = "unavailable"
		}
		out.Sources = append(out.Sources, HealthSource{Key: "security", Label: "Security signals", Status: status, Checked: signals, Unit: "signals", Found: found})
	}
}

// Azure App Services (azure_apm.go): 5xx share and average response time over
// the last 10 minutes, as Azure Monitor gives them.
const (
	healthAzureSlowWarn, healthAzureSlowCritical = 1000.0, 3000.0
)

func (b *healthBuilder) appServices() (checked, found int) {
	if b.in.Overview == nil {
		return 0, 0
	}
	for _, row := range b.in.Overview.Services {
		checked++
		entity := HealthEntity{Kind: "service", Name: row.Name}
		if row.ErrorPct != nil && *row.ErrorPct >= healthErrorWarn {
			found++
			severity := HealthWarning
			if *row.ErrorPct >= healthErrorCritical {
				severity = HealthCritical
			}
			detail := "share of its requests answered with a 5xx over the last 10 minutes (Azure Monitor)"
			if row.RPS != nil {
				detail = fmt.Sprintf("%s, at %.2f requests/s", detail, *row.RPS)
			}
			b.add(entity, HealthSignal{Source: "error_rate", Severity: severity, Title: "5xx rate " + pctText(*row.ErrorPct), Detail: detail,
				Reason: "error_rate", Value: row.ErrorPct, View: "overview"})
		}
		if row.P95Ms != nil && *row.P95Ms >= healthAzureSlowWarn {
			found++
			severity := HealthWarning
			if *row.P95Ms >= healthAzureSlowCritical {
				severity = HealthCritical
			}
			b.add(entity, HealthSignal{Source: "latency", Severity: severity, Title: fmt.Sprintf("Average response %.0f ms", *row.P95Ms),
				Detail: "average response time over the last 10 minutes (Azure Monitor)", Reason: "latency", Value: row.P95Ms, View: "overview"})
		}
	}
	return checked, found
}

// finish gives an issue its severity, title, start, sources and changes.
func (b *healthBuilder) finish(issue *HealthIssue) {
	issue.Signals = foldSignals(issue.Signals)
	sort.SliceStable(issue.Signals, func(i, j int) bool {
		return healthSeverityRank[issue.Signals[i].Severity] > healthSeverityRank[issue.Signals[j].Severity]
	})
	seen := map[string]bool{}
	for _, s := range issue.Signals {
		if healthSeverityRank[s.Severity] > healthSeverityRank[issue.Severity] {
			issue.Severity = s.Severity
		}
		if !seen[s.Source] {
			seen[s.Source] = true
			issue.Sources = append(issue.Sources, s.Source)
		}
		if s.Since != nil && (issue.Since == nil || s.Since.Before(*issue.Since)) {
			issue.Since = s.Since
		}
	}
	issue.Title = issue.Signals[0].Title
	issue.Changes = b.changes(issue)
}

// changes are the entity's releases, Kubernetes events and restarts from an
// hour before the issue started (or the whole range when it has no start).
func (b *healthBuilder) changes(issue *HealthIssue) []HealthChange {
	out := []HealthChange{}
	if b.in.Events == nil {
		return out
	}
	var from time.Time
	if issue.Since != nil {
		from = issue.Since.Add(-healthChangeLead)
	}
	e := issue.Entity
	for _, event := range b.in.Events.Events {
		if event.Time.Before(from) || event.Kind == "anomaly" || event.Kind == "synthetic_up" {
			continue
		}
		match := false
		switch e.Kind {
		case "service":
			match = event.Service == e.Name && event.Kind == "deploy"
		case "pod":
			match = event.Pod == e.Name && event.Namespace == e.Namespace
		case "workload":
			if event.Pod != "" {
				owner, ok := b.owner[event.Namespace+"/"+event.Pod]
				match = ok && owner == e
			} else if event.Kind == "k8s" && event.Namespace == e.Namespace {
				// "Deployment api ScalingReplicaSet": the object's name is the title's second word.
				parts := strings.Fields(event.Title)
				match = len(parts) >= 2 && (parts[1] == e.Name || strings.HasPrefix(parts[1], e.Name+"-"))
			}
		}
		if match {
			out = append(out, HealthChange{Time: event.Time, Kind: event.Kind, Title: event.Title, Detail: event.Detail, Reason: event.Reason})
			if len(out) == healthMaxChanges {
				break
			}
		}
	}
	return out
}

// foldSignals says each thing once. The same statement about the same
// entity from several pods or runs (a workload with many failed pods, a
// CronJob whose every run fails, a check repeated by each run's service)
// becomes one signal that says how many; the first stays as the example,
// with the earliest start of them all.
func foldSignals(signals []HealthSignal) []HealthSignal {
	out := make([]HealthSignal, 0, len(signals))
	at := map[string]int{}
	count := map[string]int{}
	latest := map[string]HealthSignal{}
	for _, s := range signals {
		key := s.Source + "|" + s.Severity + "|" + s.Reason + "|" + s.Title
		if !countedReason(s.Reason) {
			// Only word-for-word repeats fold; distinct statements stay apart.
			key += "|" + s.Detail
		}
		i, ok := at[key]
		if !ok {
			at[key], count[key], latest[key] = len(out), 1, s
			out = append(out, s)
			continue
		}
		count[key]++
		kept := &out[i]
		if s.Since != nil && (kept.Since == nil || s.Since.Before(*kept.Since)) {
			kept.Since = s.Since
		}
		if s.Since != nil && (latest[key].Since == nil || s.Since.After(*latest[key].Since)) {
			latest[key] = s
		}
	}
	for key, i := range at {
		n := count[key]
		if n < 2 || !countedReason(out[i].Reason) {
			continue
		}
		s := &out[i]
		example := latest[key].Ref
		if example == "" {
			example = s.Ref
		}
		switch {
		case s.Reason == "job_failed":
			s.Title = fmt.Sprintf("%d runs failed", n)
			s.Detail = fmt.Sprintf("%d runs failed and did not succeed; the latest is job %s", n, example)
		default: // phase_<Phase>
			phase := strings.TrimPrefix(s.Reason, "phase_")
			s.Title = fmt.Sprintf("%d pods %s", n, strings.ToLower(phase))
			s.Detail = fmt.Sprintf("%d pods are %s, for example %s", n, phase, example)
		}
		s.Ref = example
		v := float64(n)
		s.Value = &v
	}
	return out
}

// countedReason is a statement that holds for each of many pods or runs
// alike, so they fold into a count whatever their own detail says.
func countedReason(reason string) bool {
	return reason == "job_failed" || strings.HasPrefix(reason, "phase_")
}

func monitorSeverity(status string) string {
	if status == MonitorCritical {
		return HealthCritical
	}
	return HealthWarning
}

// monitorEntity turns a monitor's group into what it is about.
func (b *healthBuilder) monitorEntity(t MonitorTemplate, group string) HealthEntity {
	parts := strings.Split(group, "/")
	switch t.GroupedBy {
	case "service":
		return HealthEntity{Kind: "service", Name: group}
	case "endpoint":
		// "service/METHOD /route": the entity is the service.
		return HealthEntity{Kind: "service", Name: parts[0]}
	case "host":
		return HealthEntity{Kind: "node", Name: group}
	case "app pool", "windows service":
		// "node/name": the entity is the Windows Server.
		return HealthEntity{Kind: "node", Name: parts[0]}
	case "instance":
		// "instance/namespace": a database or cache, the row Home's own
		// database source has.
		if len(parts) == 2 {
			return HealthEntity{Kind: "database", Namespace: parts[1], Name: parts[0]}
		}
		return b.databaseEntity(group)
	case "table":
		// "instance/database/schema/table".
		return b.databaseEntity(parts[0])
	case "queue":
		// "instance/queue", named as the queues source names it.
		if _, queue, ok := strings.Cut(group, "/"); ok {
			return HealthEntity{Kind: "queue", Name: queue}
		}
	case "pod":
		if len(parts) == 2 {
			return b.podEntity(parts[0], parts[1])
		}
	case "container":
		if len(parts) == 3 {
			return b.podEntity(parts[0], parts[1])
		}
	case "workload":
		if len(parts) >= 2 {
			return HealthEntity{Kind: "workload", Namespace: parts[0], Name: parts[1]}
		}
	case "pvc":
		if len(parts) == 2 {
			return HealthEntity{Kind: "volume", Namespace: parts[0], Name: parts[1]}
		}
	case "check":
		return HealthEntity{Kind: "check", Name: group}
	case "App Service", "resource":
		// Azure: the resource name, which App Services share with their rows.
		return HealthEntity{Kind: "service", Name: group}
	}
	return HealthEntity{Kind: "workspace", Name: group}
}

// databaseEntity is a database known by its instance only, with the namespace
// the databases page has for it.
func (b *healthBuilder) databaseEntity(instance string) HealthEntity {
	e := HealthEntity{Kind: "database", Name: instance}
	if b.in.Databases == nil {
		return e
	}
	for _, list := range [][]PostgresInstance{b.in.Databases.Postgres, b.in.Databases.MySQL, b.in.Databases.MSSQL} {
		for _, row := range list {
			if row.Instance == instance {
				e.Namespace = row.Namespace
				return e
			}
		}
	}
	return e
}

func (b *healthBuilder) monitors() (checked, found int) {
	for _, m := range b.in.Monitors {
		if !m.Enabled {
			continue
		}
		checked++
		t, ok := monitorTemplate(m.Template)
		if !ok {
			continue
		}
		for _, g := range m.Groups {
			if g.Status != MonitorCritical && g.Status != MonitorWarn {
				continue
			}
			found++
			detail := t.Label
			if g.Value != nil {
				detail = fmt.Sprintf("%s: %s %s, threshold %s", t.Label, trimFloat(*g.Value), t.Unit, trimFloat(m.Critical))
				if g.Status == MonitorWarn && m.Warn != nil {
					detail = fmt.Sprintf("%s: %s %s, warning from %s", t.Label, trimFloat(*g.Value), t.Unit, trimFloat(*m.Warn))
				}
			}
			since := g.Since
			b.add(b.monitorEntity(t, g.Group), HealthSignal{Source: "monitor", Severity: monitorSeverity(g.Status), Title: m.Name, Detail: detail,
				Reason: m.Template, Since: timePtr(since), Value: g.Value, View: "monitors"})
		}
	}
	return checked, found
}

func trimFloat(v float64) string {
	if v == math.Trunc(v) {
		return fmt.Sprintf("%.0f", v)
	}
	return fmt.Sprintf("%.1f", v)
}

func (b *healthBuilder) services() (checked, found int) {
	if b.in.Overview == nil {
		return 0, 0
	}
	for _, row := range b.in.Overview.Services {
		checked++
		if row.ErrorPct == nil || *row.ErrorPct < healthErrorWarn {
			continue
		}
		found++
		severity := HealthWarning
		if *row.ErrorPct >= healthErrorCritical {
			severity = HealthCritical
		}
		detail := "share of its requests that ended in an error over the last 5 minutes"
		if row.RPS != nil {
			detail = fmt.Sprintf("%s, at %.2f requests/s", detail, *row.RPS)
		}
		b.add(HealthEntity{Kind: "service", Name: row.Name}, HealthSignal{Source: "error_rate", Severity: severity,
			Title: "Error rate " + pctText(*row.ErrorPct), Detail: detail, Reason: "error_rate", Value: row.ErrorPct, View: "errors"})
	}
	return checked, found
}

func (b *healthBuilder) slos() (checked, found int) {
	if b.in.SLOs == nil {
		return 0, 0
	}
	for _, row := range b.in.SLOs.Services {
		if row.Status == "no-data" {
			continue
		}
		checked++
		var s HealthSignal
		switch row.Status {
		case "burning":
			s = HealthSignal{Severity: HealthCritical, Title: "Error budget burning fast", Detail: "at this rate the budget is gone long before the window ends"}
			if row.Burn1h != nil {
				s.Detail = fmt.Sprintf("failing %s times faster than the target allows over the last hour", trimFloat(*row.Burn1h))
				s.Value = row.Burn1h
			}
			if row.ExhaustHours != nil {
				s.Detail += fmt.Sprintf("; the budget runs out in about %s hours", trimFloat(*row.ExhaustHours))
			}
		case "breached":
			s = HealthSignal{Severity: HealthWarning, Title: "Error budget spent", Detail: fmt.Sprintf("the %d-day budget for its target is used up", row.Target.WindowDays)}
		case "warning":
			s = HealthSignal{Severity: HealthWarning, Title: "Error budget burning", Detail: "failing faster than the target allows"}
			if row.Burn6h != nil {
				s.Detail = fmt.Sprintf("failing %s times faster than the target allows over the last 6 hours", trimFloat(*row.Burn6h))
				s.Value = row.Burn6h
			}
		default:
			continue
		}
		found++
		s.Source, s.Reason, s.View = "slo", "slo_burn", "slos"
		b.add(HealthEntity{Kind: "service", Name: row.Service}, s)
	}
	return checked, found
}

// errors reports each service's newest error groups: ones that first appeared
// inside the range and are still open.
func (b *healthBuilder) errors() (checked, found int) {
	if b.in.Errors == nil {
		return 0, 0
	}
	window := b.in.Range.Duration
	if b.in.Errors.Capped && window > tempoMetricsMax {
		window = tempoMetricsMax
	}
	// Where the trace store began measuring, the window begins: an error
	// first counted there says data began, not that the error did.
	from := b.in.Now.Add(-window)
	if c := b.in.Errors.CoveredFrom; c != nil && c.After(from) {
		from = *c
	}
	window = b.in.Now.Sub(from)
	newAfter := from.Add(time.Duration(float64(window) * healthNewErrorAfter))
	perService := map[string]int{}
	issues := append([]Issue{}, b.in.Errors.Issues...)
	sort.SliceStable(issues, func(i, j int) bool { return issues[i].Count > issues[j].Count })
	for _, issue := range issues {
		checked++
		if st, ok := b.in.IssueStates[issue.ID]; ok && st.Status != "open" {
			continue
		}
		if issue.SinceCoverage || issue.FirstSeen.Before(newAfter) || perService[issue.Service] >= healthMaxNewErrors {
			continue
		}
		perService[issue.Service]++
		found++
		message := issue.Message
		if message == "" {
			message = "HTTP " + issue.HTTPStatus
		}
		first := issue.FirstSeen
		b.add(HealthEntity{Kind: "service", Name: issue.Service}, HealthSignal{Source: "new_error", Severity: HealthWarning,
			Title: "New error in " + issue.Operation, Detail: fmt.Sprintf("%s (%d times)", truncateMessage(message), issue.Count),
			Reason: issue.HTTPStatus, Since: timePtr(first), Value: valuePtr(float64(issue.Count)), View: "errors", Ref: issue.ID})
	}
	return checked, found
}

func (b *healthBuilder) anomalies() (checked, found int) {
	if b.in.Watchdog == nil {
		return 0, 0
	}
	for _, a := range b.in.Watchdog.Anomalies {
		found++
		severity := HealthWarning
		direction := "above"
		if a.Change < 0 {
			direction = "below"
		}
		// More traffic alone is worth knowing, not worth a warning.
		if a.Signal == "requests" && a.Change > 0 {
			severity = HealthInfo
		}
		current, change := a.Current, a.Change
		b.add(HealthEntity{Kind: "service", Name: a.Service}, HealthSignal{Source: "anomaly", Severity: severity,
			Title: "Unusual " + a.Signal, Detail: fmt.Sprintf("%.0f%% %s its 24-hour average", math.Abs(a.Change), direction),
			Reason: a.Signal, Value: &current, Change: &change, View: "watchdog"})
	}
	return b.in.Watchdog.Checked, found
}

// deployments reports a deployment that made its service worse: the error
// rate or the p95 of the half hour after it against the half hour before.
func (b *healthBuilder) deployments() (checked, found int) {
	for _, d := range b.in.Deploys.Faulty {
		found++
		b.add(HealthEntity{Kind: "service", Name: d.Service}, HealthSignal{Source: "deployment", Severity: HealthCritical,
			Title: "Version " + d.Version + " made the service worse", Detail: d.evidenceText(), Reason: "faulty_deployment",
			Since: timePtr(d.FirstSeen), View: "deployments", Ref: d.Version})
	}
	return b.in.Deploys.Checked, found
}

func (b *healthBuilder) workloads() (checked, found int) {
	if b.in.Workloads == nil {
		return 0, 0
	}
	for _, d := range b.in.Workloads.Deployments {
		if d.Unavailable <= 0 || d.Desired <= 0 {
			continue
		}
		found++
		severity := HealthWarning
		title := "Short of replicas"
		if d.Available == 0 {
			severity, title = HealthCritical, "No replica available"
		}
		b.add(HealthEntity{Kind: "workload", Namespace: d.Namespace, Name: d.Name}, HealthSignal{Source: "workload", Severity: severity, Title: title,
			Detail: fmt.Sprintf("%d of %d replicas are available", d.Available, d.Desired), Reason: "replicas", View: "workloads"})
	}
	for _, pod := range b.in.Workloads.Pods {
		checked++
		if pod.Phase != "Pending" && pod.Phase != "Failed" && pod.Phase != "Unknown" {
			continue
		}
		found++
		b.add(b.podEntity(pod.Namespace, pod.Pod), HealthSignal{Source: "workload", Severity: HealthWarning, Title: "Pod " + strings.ToLower(pod.Phase),
			Detail: fmt.Sprintf("pod %s is %s", pod.Pod, pod.Phase), Reason: "phase_" + pod.Phase, View: "workloads", Ref: pod.Pod})
	}
	return checked, found
}

func (b *healthBuilder) kubernetes() (checked, found int) {
	k := b.in.Kubernetes
	if k == nil {
		return 0, 0
	}
	rangeStart := b.in.Now.Add(-b.in.Range.Duration)
	for _, c := range k.Issues {
		var severity string
		switch {
		case c.State == "waiting" && waitingCritical[c.Reason]:
			severity = HealthCritical
		case c.State == "waiting":
			severity = HealthWarning
		case c.At != nil && !c.At.Before(rangeStart):
			// A termination counts while it is inside the range being looked at.
			severity = HealthWarning
		default:
			continue
		}
		found++
		kind, reason := "container", c.State+":"+c.Reason
		if c.Init {
			kind, reason = "init container", "init-waiting:"+c.Reason
		}
		detail := fmt.Sprintf("%s %s of pod %s is waiting", kind, c.Container, c.Pod)
		if c.State == "terminated" {
			detail = fmt.Sprintf("container %s of pod %s was terminated", c.Container, c.Pod)
			if c.ExitCode != nil {
				detail += fmt.Sprintf(" with exit code %.0f", *c.ExitCode)
			}
		}
		title := c.Reason
		if c.Init {
			title = "Init container " + c.Reason
		}
		b.add(b.podEntity(c.Namespace, c.Pod), HealthSignal{Source: "container", Severity: severity, Title: title, Detail: detail,
			Reason: reason, Since: c.At, Value: c.ExitCode, View: "kubernetes", Ref: c.Pod})
	}
	// A memory kill inside a container that is still running leaves no
	// termination reason; one that did end the container is already listed above.
	oomKilled := map[string]bool{}
	for _, c := range k.Issues {
		if c.State == "terminated" && c.Reason == "OOMKilled" && c.At != nil && !c.At.Before(rangeStart) {
			oomKilled[c.Namespace+"/"+c.Pod+"/"+c.Container] = true
		}
	}
	for _, o := range k.OOMEvents {
		checked++
		if o.Kills <= 0 || oomKilled[o.Namespace+"/"+o.Pod+"/"+o.Container] {
			continue
		}
		found++
		kills := o.Kills
		b.add(b.podEntity(o.Namespace, o.Pod), HealthSignal{Source: "container", Severity: HealthWarning, Title: "Process killed for memory",
			Detail: fmt.Sprintf("a process in container %s of pod %s was killed for exceeding the memory limit %s times; the container kept running, so restarts do not show it", o.Container, o.Pod, trimFloat(math.Round(kills))),
			Reason: "oom_kill_process", Value: &kills, View: "kubernetes", Ref: o.Pod})
	}
	for _, c := range k.Controllers {
		checked++
		if c.Desired <= 0 || c.Ready >= c.Desired {
			continue
		}
		found++
		severity := HealthWarning
		if c.Ready == 0 {
			severity = HealthCritical
		}
		b.add(HealthEntity{Kind: "workload", Namespace: c.Namespace, Name: c.Name}, HealthSignal{Source: "workload", Severity: severity,
			Title: c.Kind + " not ready", Detail: fmt.Sprintf("%d of %d pods are ready", c.Ready, c.Desired), Reason: "replicas", View: "kubernetes"})
	}
	for _, n := range k.Nodes {
		checked++
		switch {
		case !n.Ready:
			found++
			b.add(HealthEntity{Kind: "node", Name: n.Node}, HealthSignal{Source: "node", Severity: HealthCritical, Title: "Node not ready",
				Detail: fmt.Sprintf("%d of this workspace's pods run on it", n.Pods), Reason: "NodeNotReady", View: "kubernetes"})
		case len(n.Pressure) > 0:
			found++
			b.add(HealthEntity{Kind: "node", Name: n.Node}, HealthSignal{Source: "node", Severity: HealthWarning, Title: "Node under pressure",
				Detail: "the kubelet reports " + strings.Join(n.Pressure, ", "), Reason: n.Pressure[0], View: "kubernetes"})
		}
	}
	for _, v := range k.PVCs {
		checked++
		e := HealthEntity{Kind: "volume", Namespace: v.Namespace, Name: v.Name}
		if v.Phase != "" && v.Phase != "Bound" {
			found++
			b.add(e, HealthSignal{Source: "volume", Severity: HealthWarning, Title: "Volume " + strings.ToLower(v.Phase),
				Detail: "the claim is not bound to a volume", Reason: "pvc_" + v.Phase, View: "kubernetes"})
			continue
		}
		if v.Used == nil || v.Capacity == nil || *v.Capacity <= 0 {
			continue
		}
		used := 100 * *v.Used / *v.Capacity
		if used < healthVolumeWarn {
			if v.FullDays != nil && *v.FullDays < healthFullSoonDays {
				found++
				b.add(e, HealthSignal{Source: "volume", Severity: HealthWarning, Title: "Volume filling fast",
					Detail: fmt.Sprintf("%s full now, and full in about %s days at the last 6 hours' rate", pctText(used), trimFloat(*v.FullDays)), Reason: "pvc_full", Value: v.FullDays, View: "kubernetes"})
			}
			continue
		}
		found++
		severity := HealthWarning
		if used >= healthVolumeCritical {
			severity = HealthCritical
		}
		detail := "a full volume stops whatever writes to it"
		if v.FullDays != nil {
			detail += fmt.Sprintf("; full in about %s days at the last 6 hours' rate", trimFloat(*v.FullDays))
		}
		b.add(e, HealthSignal{Source: "volume", Severity: severity, Title: "Volume " + pctText(used) + " full",
			Detail: detail, Reason: "pvc_full", Value: &used, View: "kubernetes"})
	}
	for _, p := range k.PDBs {
		checked++
		if !p.Blocking() {
			continue
		}
		found++
		// A budget is usually named after its workload, often with "-pdb".
		b.add(HealthEntity{Kind: "workload", Namespace: p.Namespace, Name: strings.TrimSuffix(p.Name, "-pdb")}, HealthSignal{Source: "workload", Severity: HealthWarning, Title: "Disruption budget blocks evictions",
			Detail: fmt.Sprintf("budget %s has %d of %d wanted pods healthy and allows no pod to be taken down", p.Name, p.CurrentHealthy, p.DesiredHealthy),
			Reason: "pdb_blocking", View: "kubernetes", Ref: p.Name})
	}
	for _, a := range k.HPAs {
		checked++
		target := HealthEntity{Kind: "workload", Namespace: a.Namespace, Name: a.TargetName}
		if a.AtMaximum() {
			found++
			b.add(target, HealthSignal{Source: "workload", Severity: HealthWarning, Title: "Autoscaler at its maximum",
				Detail: fmt.Sprintf("autoscaler %s runs %d pods, its maximum, with a minimum of %d; traffic above this cannot get more pods", a.Name, a.Current, a.Min),
				Reason: "hpa_at_max", View: "kubernetes", Ref: a.Name})
		}
		if a.MetricsUnavailable() {
			found++
			b.add(target, HealthSignal{Source: "workload", Severity: HealthWarning, Title: "Autoscaler cannot read its metrics",
				Detail: fmt.Sprintf("autoscaler %s has scaling switched off, usually because the metric it scales on is not available", a.Name),
				Reason: "hpa_metrics_unavailable", View: "kubernetes", Ref: a.Name})
		}
		if a.CannotScale() {
			found++
			b.add(target, HealthSignal{Source: "workload", Severity: HealthWarning, Title: "Autoscaler cannot scale",
				Detail: fmt.Sprintf("autoscaler %s reports it is unable to change the number of pods", a.Name),
				Reason: "hpa_cannot_scale", View: "kubernetes", Ref: a.Name})
		}
	}
	for _, j := range k.Jobs {
		checked++
		if j.Failed <= 0 || j.Succeeded > 0 || j.Started == nil || j.Started.Before(rangeStart) {
			continue
		}
		found++
		name := healthWorkload(j.Name, "Job")
		if j.Owner != "" {
			name = j.Owner
		}
		b.add(HealthEntity{Kind: "workload", Namespace: j.Namespace, Name: name}, HealthSignal{Source: "workload", Severity: HealthWarning, Title: "Job failed",
			Detail: fmt.Sprintf("job %s failed %d times and has not succeeded", j.Name, j.Failed), Reason: "job_failed", Since: j.Started, View: "kubernetes", Ref: j.Name})
	}
	return checked, found
}

// DNSFailing says whether a pod's DNS queries are failing: resolver failures
// or unanswered queries make up at least healthDNSFailurePct of them, at a
// rate worth judging. Timed-out queries have no answer code, so they are
// counted beside the answered ones.
func DNSFailing(p DNSPod) (failing bool, errorPct, timeoutPct float64) {
	var rps, timeouts float64
	if p.RequestsPS != nil {
		rps = *p.RequestsPS
	}
	if p.TimeoutsPS != nil {
		timeouts = *p.TimeoutsPS
	}
	if p.ErrorPct != nil {
		errorPct = *p.ErrorPct
	}
	total := rps + timeouts
	if total < healthDNSMinRPS {
		return false, errorPct, 0
	}
	timeoutPct = 100 * timeouts / total
	return errorPct >= healthDNSFailurePct || timeoutPct >= healthDNSFailurePct, errorPct, timeoutPct
}

func (b *healthBuilder) dns() (checked, found int) {
	for _, p := range b.in.DNS.Pods {
		checked++
		failing, errorPct, timeoutPct := DNSFailing(p)
		if !failing {
			continue
		}
		found++
		var title, detail string
		var value float64
		switch {
		case errorPct >= healthDNSFailurePct && timeoutPct >= healthDNSFailurePct:
			title, value = "DNS queries failing", math.Max(errorPct, timeoutPct)
			detail = fmt.Sprintf("pod %s: %s of its DNS queries got a resolver failure and %s got no answer", p.Pod, pctText(errorPct), pctText(timeoutPct))
		case errorPct >= healthDNSFailurePct:
			title, value = "DNS lookups failing", errorPct
			detail = fmt.Sprintf("pod %s: %s of its DNS queries ended in SERVFAIL, REFUSED, FORMERR or NOTIMP", p.Pod, pctText(errorPct))
		default:
			title, value = "DNS queries unanswered", timeoutPct
			detail = fmt.Sprintf("pod %s: %s of its DNS queries got no answer within 5 seconds", p.Pod, pctText(timeoutPct))
		}
		b.add(b.podEntity(p.Namespace, p.Pod), HealthSignal{Source: "network", Severity: HealthWarning, Title: title, Detail: detail,
			Reason: "dns_failing", Value: valuePtr(value), View: "network", Ref: p.Pod})
	}
	return checked, found
}

// databases are Home's database rows (phase 17.2): an instance down, a long
// transaction, sessions waiting on a lock, connections near the limit and
// deadlocks, as the DBM monitors judge them.
func (b *healthBuilder) databases() (checked, found int) {
	instances := append(append(append([]PostgresInstance{}, b.in.Databases.Postgres...), b.in.Databases.MySQL...), b.in.Databases.MSSQL...)
	for _, pg := range instances {
		checked++
		// Reasons name the engine: pg_down, mysql_down, ...
		engine, product, holds := "pg", "PostgreSQL", "it holds locks and stops vacuum from cleaning"
		switch pg.System {
		case "mysql":
			engine, product, holds = "mysql", "MySQL", "it holds row locks and keeps old row versions"
		case "mssql":
			engine, product, holds = "mssql", "SQL Server", "it holds locks and keeps the transaction log from truncating"
		}
		e := HealthEntity{Kind: "database", Namespace: pg.Namespace, Name: pg.Instance}
		signals := 0
		add := func(severity, title, detail, reason string, value *float64) {
			signals++
			b.add(e, HealthSignal{Source: "database", Severity: severity, Title: title, Detail: detail, Reason: reason, Value: value, View: "databases"})
		}
		if !pg.Up {
			add(HealthCritical, "Database not answering", fmt.Sprintf("the agent cannot reach %s", pg.Instance), engine+"_down", nil)
		}
		if v := pg.LongestTxSec; v != nil && *v >= healthLongTxWarn {
			severity, minutes := HealthWarning, math.Floor(*v/60)
			if *v >= healthLongTxCritical {
				severity = HealthCritical
			}
			add(severity, fmt.Sprintf("Transaction open for %.0f minutes", minutes),
				fmt.Sprintf("the longest open transaction on %s has run for %.0f minutes; %s", pg.Instance, minutes, holds), engine+"_long_transaction", v)
		}
		if v := pg.Blocked; v != nil && *v >= healthBlockedWarn {
			severity := HealthWarning
			if *v >= healthBlockedCritical {
				severity = HealthCritical
			}
			add(severity, fmt.Sprintf("%.0f sessions waiting on a lock", *v),
				fmt.Sprintf("sessions on %s are blocked by another transaction; the instance page shows who holds the lock", pg.Instance), engine+"_blocked_sessions", v)
		}
		if pg.Connections != nil && pg.MaxConnections != nil && *pg.MaxConnections > 0 {
			used := 100 * *pg.Connections / *pg.MaxConnections
			if used >= healthConnWarn {
				severity := HealthWarning
				if used >= healthConnCritical {
					severity = HealthCritical
				}
				add(severity, fmt.Sprintf("Connections at %.0f%% of the limit", used),
					fmt.Sprintf("%s has %.0f of %.0f connections in use; new ones are refused at the limit", pg.Instance, *pg.Connections, *pg.MaxConnections), engine+"_connections_used", &used)
			}
		}
		if v := pg.Deadlocks; v != nil && *v >= 1 {
			add(HealthWarning, fmt.Sprintf("%.0f deadlocks", *v),
				fmt.Sprintf("%s cancelled transactions on %s to break a deadlock in this range", product, pg.Instance), engine+"_deadlocks", v)
		}
		if signals > 0 {
			found++
		}
	}
	for _, rd := range b.in.Databases.Redis {
		checked++
		if signal, ok := redisSignal(rd); ok {
			found++
			b.add(HealthEntity{Kind: "database", Namespace: rd.Namespace, Name: rd.Instance}, signal)
		}
	}
	return checked, found
}

// redisSignal is what is wrong with one Redis. A cache that sits at its limit
// and evicts what it needs least works as intended, so a full memory counts
// only while nothing is evicted (writes are refused next), and evictions only
// when most reads miss.
func redisSignal(rd RedisInstance) (HealthSignal, bool) {
	s := HealthSignal{Source: "database", Severity: HealthWarning, View: "databases"}
	evicting := rd.EvictedPS != nil && *rd.EvictedPS > 0
	switch {
	case !rd.Up:
		s.Severity, s.Title, s.Reason = HealthCritical, "Redis not answering", "redis_down"
		s.Detail = fmt.Sprintf("the agent cannot reach %s", rd.Instance)
	case evicting && rd.HitPct != nil && *rd.HitPct < healthRedisHitWarn:
		s.Title, s.Reason, s.Value = "Cache too small: it evicts keys and most reads miss", "redis_evicting", rd.HitPct
		s.Detail = fmt.Sprintf("%s removes %s keys/s for memory and answers only %.0f%% of its reads", rd.Instance, trimFloat(*rd.EvictedPS), *rd.HitPct)
	case !evicting && rd.MemoryBytes != nil && rd.MaxMemory != nil && *rd.MaxMemory > 0 && 100**rd.MemoryBytes / *rd.MaxMemory >= healthRedisMemoryWarn:
		used := 100 * *rd.MemoryBytes / *rd.MaxMemory
		s.Title, s.Reason, s.Value = fmt.Sprintf("Redis memory at %.0f%% of its limit", used), "redis_memory", &used
		s.Detail = fmt.Sprintf("%s evicts nothing yet; at the limit it starts to, or refuses writes, depending on its policy", rd.Instance)
	default:
		return s, false
	}
	return s, true
}

func (b *healthBuilder) hosts() (checked, found int) {
	if b.in.Hosts == nil {
		return 0, 0
	}
	for _, h := range b.in.Hosts.Hosts {
		checked++
		e := HealthEntity{Kind: "node", Name: h.Node}
		level := func(v *float64, warn, critical float64) string {
			switch {
			case v == nil || *v < warn:
				return ""
			case *v >= critical:
				return HealthCritical
			}
			return HealthWarning
		}
		if severity := level(h.DiskPct, healthDiskWarn, healthDiskCritical); severity != "" {
			found++
			detail := "its fullest filesystem"
			if h.DiskFullDays != nil {
				detail = fmt.Sprintf("its fullest filesystem; full in about %s days at the last 6 hours' rate", trimFloat(*h.DiskFullDays))
			}
			b.add(e, HealthSignal{Source: "host", Severity: severity, Title: "Disk " + pctText(*h.DiskPct) + " full", Detail: detail, Reason: "host_disk", Value: h.DiskPct, View: "hosts"})
		} else if h.DiskFullDays != nil && *h.DiskFullDays < healthFullSoonDays {
			found++
			b.add(e, HealthSignal{Source: "host", Severity: HealthWarning, Title: "Disk filling up",
				Detail: fmt.Sprintf("a filesystem is full in about %s days at the last 6 hours' rate", trimFloat(*h.DiskFullDays)), Reason: "host_disk", Value: h.DiskFullDays, View: "hosts"})
		}
		if severity := level(h.MemoryPct, healthMemoryWarn, healthMemoryCritical); severity != "" {
			found++
			b.add(e, HealthSignal{Source: "host", Severity: severity, Title: "Memory " + pctText(*h.MemoryPct) + " used",
				Detail: "little memory is left before the kernel starts killing processes", Reason: "host_memory", Value: h.MemoryPct, View: "hosts"})
		}
		if severity := level(h.MemoryPressurePct, healthMemPressureWarn, healthMemPressureCritical); severity != "" {
			found++
			b.add(e, HealthSignal{Source: "host", Severity: severity, Title: "Waiting for memory " + pctText(*h.MemoryPressurePct) + " of the time",
				Detail: "tasks stall while the kernel reclaims memory, long before it kills anything", Reason: "host_memory_pressure", Value: h.MemoryPressurePct, View: "hosts"})
		}
		if severity := level(h.IOPressurePct, healthIOPressureWarn, healthIOPressureCritical); severity != "" {
			found++
			b.add(e, HealthSignal{Source: "host", Severity: severity, Title: "Waiting for disk I/O " + pctText(*h.IOPressurePct) + " of the time",
				Detail: "tasks are blocked on reads or writes, so requests on this host slow down", Reason: "host_io_pressure", Value: h.IOPressurePct, View: "hosts"})
		}
		if severity := level(h.ConntrackPct, healthConntrackWarn, healthConntrackCritical); severity != "" {
			found++
			b.add(e, HealthSignal{Source: "host", Severity: severity, Title: "Connection table " + pctText(*h.ConntrackPct) + " full",
				Detail: "when the table is full the kernel drops new connections", Reason: "host_conntrack", Value: h.ConntrackPct, View: "hosts"})
		}
		if severity := level(h.DiskBusyPct, healthDiskBusyWarn, healthDiskBusyCritical); severity != "" {
			found++
			b.add(e, HealthSignal{Source: "host", Severity: severity, Title: "Disk " + pctText(*h.DiskBusyPct) + " busy",
				Detail: "its busiest block device has requests queued behind it", Reason: "host_disk_busy", Value: h.DiskBusyPct, View: "hosts"})
		}
		if h.RetransPct != nil && *h.RetransPct >= healthRetransPct && h.NetTxBps != nil && *h.NetTxBps >= healthRetransMinBps {
			found++
			b.add(e, HealthSignal{Source: "host", Severity: HealthWarning, Title: "Network drops packets: " + pctText(*h.RetransPct) + " sent again",
				Detail: "every lost packet makes the request behind it wait at least 200 ms", Reason: "host_retrans", Value: h.RetransPct, View: "network"})
		}
		if h.CPUPct != nil && *h.CPUPct >= healthCPUWarn {
			found++
			b.add(e, HealthSignal{Source: "host", Severity: HealthWarning, Title: "CPU " + pctText(*h.CPUPct) + " busy",
				Detail: "everything on this host waits for CPU", Reason: "host_cpu", Value: h.CPUPct, View: "hosts"})
		}
	}
	return checked, found
}

func (b *healthBuilder) synthetics() (checked, found int) {
	if b.in.Synthetics == nil {
		return 0, 0
	}
	for _, p := range b.in.Synthetics.Probes {
		checked++
		e := HealthEntity{Kind: "check", Name: p.Name}
		if p.Up != nil && !*p.Up {
			found++
			detail := "the check is failing right now"
			if p.HTTPStatus != nil && *p.HTTPStatus > 0 {
				detail = fmt.Sprintf("the check is failing right now; last answer HTTP %.0f", *p.HTTPStatus)
			}
			b.add(e, HealthSignal{Source: "synthetic", Severity: HealthCritical, Title: "Check failing", Detail: detail, Reason: "synthetic_down", View: "synthetics"})
		}
		if p.CertExpiresIn != nil && *p.CertExpiresIn < healthCertWarnDays {
			found++
			severity := HealthWarning
			if *p.CertExpiresIn < healthCertCritDays {
				severity = HealthCritical
			}
			title := fmt.Sprintf("Certificate expires in %.0f days", math.Max(*p.CertExpiresIn, 0))
			if *p.CertExpiresIn <= 0 {
				title = "Certificate expired"
			}
			b.add(e, HealthSignal{Source: "synthetic", Severity: severity, Title: title, Detail: "browsers and clients refuse an expired certificate",
				Reason: "certificate_expiry", Value: p.CertExpiresIn, View: "synthetics"})
		}
	}
	return checked, found
}

// healthSignalEntity is what a security signal is about: a workload, a host
// (its signals have no namespace) or an Azure resource, whose namespace is
// made up and never shown.
func healthSignalEntity(s SiemSignal) HealthEntity {
	switch {
	case strings.HasPrefix(s.Rule, "SC-"):
		return HealthEntity{Kind: "azure", Name: s.Workload}
	case s.Namespace == "" && (strings.HasPrefix(s.Rule, "SH-") || strings.HasPrefix(s.Rule, "SW-") || strings.HasPrefix(s.Rule, "ER-") || strings.HasPrefix(s.Rule, "TD-")):
		return HealthEntity{Kind: "node", Name: s.Workload}
	}
	return HealthEntity{Kind: "workload", Namespace: s.Namespace, Name: s.Workload}
}

// signals are the open security signals of high or critical severity.
func (b *healthBuilder) signals() (checked, found int) {
	for _, s := range b.in.Signals {
		if s.Status == "closed" {
			continue
		}
		checked++
		var severity string
		switch s.Severity {
		case "critical":
			severity = HealthCritical
		case "high":
			severity = HealthWarning
		default:
			continue
		}
		found++
		first := s.FirstSeen
		b.add(healthSignalEntity(s), HealthSignal{Source: "security", Severity: severity, Title: s.Title,
			Detail: fmt.Sprintf("%s · %d detections", s.Rule, s.Matches), Reason: s.Rule, Since: timePtr(first), Value: valuePtr(float64(s.Matches)), View: "siem", Ref: fmt.Sprint(s.ID)})
	}
	return checked, found
}
