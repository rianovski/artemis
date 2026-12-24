package artemis

import (
	"strings"
	"testing"
	"time"
)

var healthNow = time.Date(2026, 11, 10, 9, 0, 0, 0, time.UTC)

func healthInputs() HealthInputs {
	hour, _ := ParseRange("1h")
	return HealthInputs{Workspace: Workspace{Cluster: "c", Project: "p"}, Range: hour, Now: healthNow}
}

func f64(v float64) *float64 { return &v }

func issueFor(t *testing.T, h *Health, kind, name string) HealthIssue {
	t.Helper()
	for _, issue := range h.Issues {
		if issue.Entity.Kind == kind && issue.Entity.Name == name {
			return issue
		}
	}
	t.Fatalf("no issue for %s %s in %+v", kind, name, h.Issues)
	return HealthIssue{}
}

func sourceFor(t *testing.T, h *Health, key string) HealthSource {
	t.Helper()
	for _, s := range h.Sources {
		if s.Key == key {
			return s
		}
	}
	t.Fatalf("no source %s", key)
	return HealthSource{}
}

func TestHealthJoinsEverySignalAboutOneServiceIntoOneIssue(t *testing.T) {
	in := healthInputs()
	since := healthNow.Add(-20 * time.Minute)
	in.Overview = &Overview{Services: []ServiceRow{{Name: "orders", ErrorPct: f64(7.5), RPS: f64(3)}, {Name: "quiet", ErrorPct: f64(0.2)}}}
	in.SLOs = &SLOs{Services: []SLORow{{Service: "orders", Status: "burning", Burn1h: f64(20), ExhaustHours: f64(3)}, {Service: "quiet", Status: "ok"}}}
	in.Watchdog = &Watchdog{Checked: 6, Anomalies: []Anomaly{{Service: "orders", Signal: "errors", Current: 7.5, Baseline: 0.5, Change: 1400}}}
	in.MonitorsRead = true
	in.Monitors = []Monitor{{Name: "Orders errors", Template: "service_error_rate", Critical: 10, Warn: f64(5), Enabled: true,
		Groups: []MonitorState{{Group: "orders", Status: MonitorWarn, Value: f64(7.5), Since: since}}}}
	in.Events = &Events{Events: []Event{
		{Time: healthNow.Add(-30 * time.Minute), Kind: "deploy", Title: "orders 1.4.2 started serving", Service: "orders"},
		{Time: healthNow.Add(-3 * time.Hour), Kind: "deploy", Title: "orders 1.4.1 started serving", Service: "orders"},
		{Time: healthNow.Add(-10 * time.Minute), Kind: "deploy", Title: "quiet 2.0 started serving", Service: "quiet"},
	}}

	h := BuildHealth(in)
	if len(h.Issues) != 1 {
		t.Fatalf("want one issue for orders, got %d: %+v", len(h.Issues), h.Issues)
	}
	issue := issueFor(t, h, "service", "orders")
	if issue.Severity != HealthCritical || len(issue.Signals) != 4 || len(issue.Sources) != 4 {
		t.Fatalf("severity %s, %d signals, sources %v", issue.Severity, len(issue.Signals), issue.Sources)
	}
	if issue.Since == nil || !issue.Since.Equal(since) {
		t.Fatalf("since = %v, want the monitor's %v", issue.Since, since)
	}
	// Only the release inside the hour before the issue started is a change.
	if len(issue.Changes) != 1 || issue.Changes[0].Title != "orders 1.4.2 started serving" {
		t.Fatalf("changes = %+v", issue.Changes)
	}
	if h.Status != HealthCritical || h.Counts.Critical != 1 {
		t.Fatalf("status %s counts %+v", h.Status, h.Counts)
	}
	if len(h.Releases) != 3 {
		t.Fatalf("releases = %d, want every release in the range", len(h.Releases))
	}
}

func TestHealthAPodsFailureBelongsToItsWorkload(t *testing.T) {
	in := healthInputs()
	at := healthNow.Add(-5 * time.Minute)
	in.Workloads = &Workloads{
		Pods:        []PodRow{{Namespace: "shop", Pod: "api-7d9f-x", Phase: "Running", Owner: "api", OwnerKind: "Deployment"}, {Namespace: "shop", Pod: "lonely", Phase: "Pending"}},
		Deployments: []DeploymentRow{{Namespace: "shop", Name: "api", Desired: 2, Available: 0, Unavailable: 2}},
	}
	in.Kubernetes = &Kubernetes{Issues: []ContainerIssue{
		{Namespace: "shop", Pod: "api-7d9f-x", Container: "api", State: "waiting", Reason: "CrashLoopBackOff", At: &at},
		// Terminated long before the range: history, not something to act on.
		{Namespace: "shop", Pod: "api-7d9f-x", Container: "api", State: "terminated", Reason: "Error", At: timePtr(healthNow.Add(-48 * time.Hour))},
	}}
	in.Events = &Events{Events: []Event{
		{Time: healthNow.Add(-6 * time.Minute), Kind: "k8s", Title: "Pod api-7d9f-x BackOff", Namespace: "shop", Pod: "api-7d9f-x", Reason: "BackOff"},
		{Time: healthNow.Add(-8 * time.Minute), Kind: "k8s", Title: "Deployment api ScalingReplicaSet", Namespace: "shop", Reason: "ScalingReplicaSet"},
		{Time: healthNow.Add(-8 * time.Minute), Kind: "k8s", Title: "Deployment other ScalingReplicaSet", Namespace: "shop", Reason: "ScalingReplicaSet"},
	}}

	h := BuildHealth(in)
	api := issueFor(t, h, "workload", "api")
	if api.Severity != HealthCritical || len(api.Signals) != 2 {
		t.Fatalf("api: severity %s signals %+v", api.Severity, api.Signals)
	}
	if len(api.Changes) != 2 {
		t.Fatalf("api changes = %+v, want its pod's event and its own", api.Changes)
	}
	// A pod with no known owner stays a pod.
	if lonely := issueFor(t, h, "pod", "lonely"); lonely.Severity != HealthWarning {
		t.Fatalf("lonely severity = %s", lonely.Severity)
	}
	if h.Issues[0].Entity.Name != "api" {
		t.Fatalf("critical issues come first, got %s", h.Issues[0].Entity.Name)
	}
}

func TestHealthSaysWhatWasNotRead(t *testing.T) {
	in := healthInputs()
	in.Overview = &Overview{Services: []ServiceRow{{Name: "a", ErrorPct: f64(0)}}}
	in.Hosts = &Hosts{}
	h := BuildHealth(in)
	if h.Status != HealthOK || len(h.Issues) != 0 {
		t.Fatalf("status %s issues %d", h.Status, len(h.Issues))
	}
	if s := sourceFor(t, h, "services"); s.Status != "ok" || s.Checked != 1 {
		t.Fatalf("services source = %+v", s)
	}
	if s := sourceFor(t, h, "hosts"); s.Status != "none" {
		t.Fatalf("a read page with nothing in it is %q, want none", s.Status)
	}
	for _, key := range []string{"monitors", "slo", "errors", "watchdog", "workloads", "kubernetes", "synthetics"} {
		if s := sourceFor(t, h, key); s.Status != "unavailable" {
			t.Errorf("%s was not read but is %q", key, s.Status)
		}
	}
	for _, s := range h.Sources {
		if s.Key == "security" {
			t.Fatal("a session without the SIEM permission must not hear about security signals")
		}
	}
}

func TestHealthHostsVolumesChecksAndSignals(t *testing.T) {
	in := healthInputs()
	down := false
	in.Hosts = &Hosts{Hosts: []HostRow{{Node: "n1", DiskPct: f64(93), MemoryPct: f64(50)}, {Node: "n2", DiskPct: f64(40), DiskFullDays: f64(1.5)}, {Node: "n3", DiskPct: f64(10)}}}
	in.Kubernetes = &Kubernetes{
		Nodes: []NodeRow{{Node: "n1", Ready: true}, {Node: "n4", Ready: false, Pods: 3}},
		PVCs:  []PVCRow{{Namespace: "db", Name: "data", Phase: "Bound", Used: f64(95), Capacity: f64(100)}, {Namespace: "db", Name: "small", Phase: "Bound", Used: f64(1), Capacity: f64(100)}},
	}
	in.Synthetics = &Synthetics{Probes: []ProbeRow{{Name: "site", Up: &down, HTTPStatus: f64(503)}, {Name: "cert", CertExpiresIn: f64(2)}, {Name: "fine", CertExpiresIn: f64(200)}}}
	in.SignalsAllowed, in.SignalsRead = true, true
	in.Signals = []SiemSignal{
		{ID: 7, Namespace: "shop", Workload: "api", Rule: "TD-003", Title: "Shell started in a container", Severity: "critical", Status: "open", Matches: 4, FirstSeen: healthNow.Add(-time.Hour)},
		{ID: 8, Namespace: "shop", Workload: "api", Rule: "TD-001", Title: "Closed one", Severity: "critical", Status: "closed"},
		{ID: 9, Namespace: "shop", Workload: "web", Rule: "TD-002", Title: "Medium one", Severity: "medium", Status: "open"},
	}
	h := BuildHealth(in)
	if got := issueFor(t, h, "node", "n1"); got.Severity != HealthCritical {
		t.Errorf("n1 at 93%% disk is %s", got.Severity)
	}
	if got := issueFor(t, h, "node", "n2"); got.Severity != HealthWarning {
		t.Errorf("n2 filling in 1.5 days is %s", got.Severity)
	}
	if got := issueFor(t, h, "node", "n4"); got.Severity != HealthCritical {
		t.Errorf("a node that is not ready is %s", got.Severity)
	}
	if got := issueFor(t, h, "volume", "data"); got.Severity != HealthCritical || got.Entity.Namespace != "db" {
		t.Errorf("volume = %+v", got)
	}
	if got := issueFor(t, h, "check", "site"); got.Severity != HealthCritical {
		t.Errorf("failing check is %s", got.Severity)
	}
	if got := issueFor(t, h, "check", "cert"); got.Severity != HealthCritical {
		t.Errorf("certificate with 2 days left is %s", got.Severity)
	}
	api := issueFor(t, h, "workload", "api")
	if len(api.Signals) != 1 || api.Signals[0].Ref != "7" {
		t.Errorf("only the open critical signal counts: %+v", api.Signals)
	}
	for _, issue := range h.Issues {
		if issue.Entity.Name == "n3" || issue.Entity.Name == "small" || issue.Entity.Name == "fine" || issue.Entity.Name == "web" {
			t.Errorf("%s is healthy and must not be an issue", issue.Entity.Name)
		}
	}
	if s := sourceFor(t, h, "security"); s.Status != "ok" || s.Checked != 2 || s.Found != 1 {
		t.Errorf("security source = %+v", s)
	}
}

func TestHealthNewErrorsOnlyAndNotTheTriagedOnes(t *testing.T) {
	in := healthInputs()
	old, fresh := healthNow.Add(-59*time.Minute), healthNow.Add(-10*time.Minute)
	in.Errors = &Errors{Issues: []Issue{
		{ID: "a", Service: "orders", Operation: "POST /pay", Message: "timeout", Count: 40, FirstSeen: fresh},
		{ID: "b", Service: "orders", Operation: "GET /cart", Message: "always there", Count: 900, FirstSeen: old},
		{ID: "c", Service: "orders", Operation: "GET /x", Message: "ignored", Count: 50, FirstSeen: fresh},
	}}
	in.IssueStates = map[string]IssueState{"c": {Status: "ignored"}}
	h := BuildHealth(in)
	issue := issueFor(t, h, "service", "orders")
	if len(issue.Signals) != 1 || issue.Signals[0].Ref != "a" {
		t.Fatalf("signals = %+v", issue.Signals)
	}
	if s := sourceFor(t, h, "errors"); s.Checked != 3 || s.Found != 1 {
		t.Fatalf("errors source = %+v", s)
	}
}

func TestHealthMoreTrafficAloneIsOnlyInformation(t *testing.T) {
	in := healthInputs()
	in.Watchdog = &Watchdog{Checked: 3, Anomalies: []Anomaly{{Service: "web", Signal: "requests", Change: 300}, {Service: "api", Signal: "requests", Change: -80}}}
	h := BuildHealth(in)
	if got := issueFor(t, h, "service", "web"); got.Severity != HealthInfo {
		t.Errorf("more traffic is %s", got.Severity)
	}
	if got := issueFor(t, h, "service", "api"); got.Severity != HealthWarning {
		t.Errorf("traffic falling 80%% is %s", got.Severity)
	}
	if h.Status != HealthWarning || h.Counts.Info != 1 {
		t.Errorf("status %s counts %+v", h.Status, h.Counts)
	}
}

func TestHealthInitContainersWaiting(t *testing.T) {
	in := healthInputs()
	in.Workloads = &Workloads{Pods: []PodRow{{Namespace: "shop", Pod: "api-7d9f-x", Phase: "Running", Owner: "api", OwnerKind: "Deployment"}}}
	in.Kubernetes = &Kubernetes{Issues: []ContainerIssue{
		{Namespace: "shop", Pod: "api-7d9f-x", Container: "init-config", State: "waiting", Init: true, Reason: "ImagePullBackOff"},
		{Namespace: "shop", Pod: "api-7d9f-x", Container: "init-wait", State: "waiting", Init: true, Reason: "PodInitializing"},
	}}
	h := BuildHealth(in)
	api := issueFor(t, h, "workload", "api")
	if api.Severity != HealthCritical || len(api.Signals) != 2 {
		t.Fatalf("api = %+v", api)
	}
	crit, warn := api.Signals[0], api.Signals[1]
	if crit.Source != "container" || crit.Reason != "init-waiting:ImagePullBackOff" || crit.Ref != "api-7d9f-x" || crit.View != "kubernetes" {
		t.Errorf("critical signal = %+v", crit)
	}
	if warn.Severity != HealthWarning || warn.Reason != "init-waiting:PodInitializing" {
		t.Errorf("other reasons are warnings: %+v", warn)
	}
	if s := sourceFor(t, h, "kubernetes"); s.Found != 2 {
		t.Errorf("kubernetes source = %+v", s)
	}
}

func TestHealthDisruptionBudgetBlocking(t *testing.T) {
	in := healthInputs()
	in.Kubernetes = &Kubernetes{PDBs: []PDBRow{
		{Namespace: "shop", Name: "api", Expected: 2, CurrentHealthy: 1, DesiredHealthy: 2, DisruptionsAllowed: 0},
		{Namespace: "shop", Name: "web", Expected: 3, CurrentHealthy: 3, DesiredHealthy: 2, DisruptionsAllowed: 1},
		{Namespace: "shop", Name: "empty", Expected: 0},
	}}
	h := BuildHealth(in)
	if len(h.Issues) != 1 {
		t.Fatalf("issues = %+v", h.Issues)
	}
	api := issueFor(t, h, "workload", "api")
	s := api.Signals[0]
	if api.Entity.Namespace != "shop" || s.Source != "workload" || s.Reason != "pdb_blocking" || s.Severity != HealthWarning || s.View != "kubernetes" || s.Ref != "api" ||
		!strings.Contains(s.Detail, "api") || !strings.Contains(s.Detail, "1 of 2") {
		t.Fatalf("signal = %+v", s)
	}
	if src := sourceFor(t, h, "kubernetes"); src.Checked != 3 || src.Found != 1 {
		t.Errorf("kubernetes source = %+v", src)
	}
}

func TestHealthAutoscalerSignals(t *testing.T) {
	in := healthInputs()
	off, stuck := false, false
	in.Kubernetes = &Kubernetes{HPAs: []HPARow{
		{Namespace: "shop", Name: "web", TargetKind: "Deployment", TargetName: "web", Min: 2, Max: 5, Current: 5},
		{Namespace: "shop", Name: "api", TargetKind: "Deployment", TargetName: "api", Min: 1, Max: 4, Current: 2, ScalingActive: &off, AbleToScale: &stuck},
		{Namespace: "shop", Name: "fine", TargetKind: "Deployment", TargetName: "fine", Min: 1, Max: 4, Current: 2},
		{Namespace: "shop", Name: "zero", TargetKind: "Deployment", TargetName: "zero", Max: 0, Current: 0},
	}}
	h := BuildHealth(in)
	if len(h.Issues) != 2 {
		t.Fatalf("issues = %+v", h.Issues)
	}
	web := issueFor(t, h, "workload", "web")
	s := web.Signals[0]
	if len(web.Signals) != 1 || s.Source != "workload" || s.Reason != "hpa_at_max" || s.Severity != HealthWarning || s.View != "kubernetes" || s.Ref != "web" ||
		!strings.Contains(s.Detail, "5 pods") || !strings.Contains(s.Detail, "minimum of 2") {
		t.Fatalf("web signal = %+v", web.Signals)
	}
	api := issueFor(t, h, "workload", "api")
	reasons := map[string]bool{}
	for _, sig := range api.Signals {
		reasons[sig.Reason] = sig.Severity == HealthWarning && sig.Source == "workload"
	}
	if len(api.Signals) != 2 || !reasons["hpa_metrics_unavailable"] || !reasons["hpa_cannot_scale"] {
		t.Fatalf("api signals = %+v", api.Signals)
	}
	if src := sourceFor(t, h, "kubernetes"); src.Checked != 4 || src.Found != 3 {
		t.Errorf("kubernetes source = %+v", src)
	}
}

func TestHealthLongTransactions(t *testing.T) {
	in := healthInputs()
	h := BuildHealth(in)
	for _, s := range h.Sources {
		if s.Key == "database" {
			t.Fatalf("an unread database page is not a source: %+v", s)
		}
	}
	in.Databases = &Databases{Postgres: []PostgresInstance{
		{Up: true, Instance: "pg-a", Namespace: "data", LongestTxSec: f64(299)},
		{Up: true, Instance: "pg-b", Namespace: "data", LongestTxSec: f64(300)},
		{Up: true, Instance: "pg-c", Namespace: "data", LongestTxSec: f64(5400)},
		{Up: true, Instance: "pg-d", Namespace: "data"},
	}}
	h = BuildHealth(in)
	if len(h.Issues) != 2 {
		t.Fatalf("issues = %+v", h.Issues)
	}
	b := issueFor(t, h, "database", "pg-b")
	if b.Severity != HealthWarning || b.Entity.Namespace != "data" || b.Signals[0].Source != "database" || b.Signals[0].Reason != "pg_long_transaction" ||
		b.Signals[0].View != "databases" || !strings.Contains(b.Signals[0].Detail, "5 minutes") || !strings.Contains(b.Signals[0].Detail, "pg-b") {
		t.Fatalf("pg-b = %+v", b)
	}
	if c := issueFor(t, h, "database", "pg-c"); c.Severity != HealthCritical || !strings.Contains(c.Signals[0].Detail, "90 minutes") {
		t.Fatalf("pg-c = %+v", c)
	}
	if src := sourceFor(t, h, "database"); src.Label != "Databases" || src.Status != "ok" || src.Checked != 4 || src.Found != 2 {
		t.Errorf("database source = %+v", src)
	}
	in.Databases.MySQL = []PostgresInstance{{Instance: "shop-db", Namespace: "data", System: "mysql"}}
	h = BuildHealth(in)
	if m := issueFor(t, h, "database", "shop-db"); m.Severity != HealthCritical || m.Signals[0].Reason != "mysql_down" {
		t.Fatalf("a MySQL server down = %+v", m)
	}
}

func TestHealthHostPressureConntrackAndBusyDisk(t *testing.T) {
	in := healthInputs()
	in.Hosts = &Hosts{Hosts: []HostRow{
		{Node: "n1", MemoryPressurePct: f64(30), IOPressurePct: f64(55), ConntrackPct: f64(92), DiskBusyPct: f64(96)},
		{Node: "n2", MemoryPressurePct: f64(12), IOPressurePct: f64(21), ConntrackPct: f64(76), DiskBusyPct: f64(81)},
		{Node: "n3", MemoryPressurePct: f64(9), IOPressurePct: f64(19), ConntrackPct: f64(74), DiskBusyPct: f64(79)},
	}}
	h := BuildHealth(in)
	for node, want := range map[string]string{"n1": HealthCritical, "n2": HealthWarning} {
		issue := issueFor(t, h, "node", node)
		if len(issue.Signals) != 4 {
			t.Fatalf("%s signals = %+v", node, issue.Signals)
		}
		reasons := map[string]bool{}
		for _, s := range issue.Signals {
			reasons[s.Reason] = true
			if s.Source != "host" || s.Severity != want || s.View != "hosts" {
				t.Errorf("%s signal = %+v, want %s", node, s, want)
			}
		}
		for _, reason := range []string{"host_memory_pressure", "host_io_pressure", "host_conntrack", "host_disk_busy"} {
			if !reasons[reason] {
				t.Errorf("%s has no %s", node, reason)
			}
		}
	}
	for _, issue := range h.Issues {
		if issue.Entity.Name == "n3" {
			t.Errorf("values under every warning level are no issue: %+v", issue)
		}
	}
	if s := sourceFor(t, h, "hosts"); s.Checked != 3 || s.Found != 8 {
		t.Errorf("hosts source = %+v", s)
	}
}

func TestHealthACronJobsRunsAreOneIssue(t *testing.T) {
	in := healthInputs()
	started := func(minutes int) *time.Time { return timePtr(healthNow.Add(-time.Duration(minutes) * time.Minute)) }
	in.Workloads = &Workloads{Pods: []PodRow{
		{Namespace: "jobs", Pod: "sync-cache-29949000-abcde", Phase: "Failed", Owner: "sync-cache-29949000", OwnerKind: "Job"},
		{Namespace: "jobs", Pod: "sync-cache-29949010-fghjk", Phase: "Failed", Owner: "sync-cache-29949010", OwnerKind: "Job"},
		{Namespace: "jobs", Pod: "sync-cache-29949020-lmnpq", Phase: "Failed", Owner: "sync-cache-29949020", OwnerKind: "Job"},
		// No owner reported: the pod's name still says which CronJob ran it.
		{Namespace: "jobs", Pod: "sync-cache-29949030-rstvw", Phase: "Failed"},
		{Namespace: "jobs", Pod: "api-7d9f-x", Phase: "Pending", Owner: "api", OwnerKind: "Deployment"},
	}}
	in.Kubernetes = &Kubernetes{Jobs: []JobRow{
		{Namespace: "jobs", Name: "sync-cache-29949000", Owner: "sync-cache", Failed: 6, Started: started(40)},
		{Namespace: "jobs", Name: "sync-cache-29949010", Owner: "sync-cache", Failed: 6, Started: started(30)},
		// A run whose CronJob is not reported is still the CronJob's.
		{Namespace: "jobs", Name: "sync-cache-29949020", Failed: 6, Started: started(20)},
	}}
	// Each run reports as a service of its own; the person looks after one.
	in.SLOs = &SLOs{Services: []SLORow{{Service: "sync-cache-29949000", Status: "breached"}, {Service: "sync-cache-29949010", Status: "breached"}}}

	h := BuildHealth(in)
	if len(h.Issues) != 3 || h.Counts.Warning != 3 {
		t.Fatalf("want the CronJob as a workload and a service, and api: %d issues, counts %+v: %+v", len(h.Issues), h.Counts, h.Issues)
	}
	cron := issueFor(t, h, "workload", "sync-cache")
	if len(cron.Signals) != 2 {
		t.Fatalf("want one line for the pods and one for the runs, got %+v", cron.Signals)
	}
	pods, runs := cron.Signals[0], cron.Signals[1]
	if pods.Title != "4 pods failed" || pods.Value == nil || *pods.Value != 4 || pods.Ref != "sync-cache-29949000-abcde" ||
		!strings.Contains(pods.Detail, "4 pods are Failed, for example sync-cache-29949000-abcde") {
		t.Fatalf("pods = %+v", pods)
	}
	if runs.Title != "3 runs failed" || runs.Ref != "sync-cache-29949020" || runs.Since == nil || !runs.Since.Equal(*started(40)) ||
		!strings.Contains(runs.Detail, "the latest is job sync-cache-29949020") {
		t.Fatalf("runs = %+v (want the latest run as the example and the first run's start)", runs)
	}
	if cron.Title != "4 pods failed" || cron.Since == nil || !cron.Since.Equal(*started(40)) {
		t.Fatalf("cron title %q since %v", cron.Title, cron.Since)
	}
	svc := issueFor(t, h, "service", "sync-cache")
	if len(svc.Signals) != 1 || svc.Signals[0].Title != "Error budget spent" {
		t.Fatalf("the same SLO statement from two runs is said once: %+v", svc.Signals)
	}
	// One pod reads as it always did.
	if api := issueFor(t, h, "workload", "api"); len(api.Signals) != 1 || api.Signals[0].Title != "Pod pending" || api.Signals[0].Value != nil {
		t.Fatalf("api = %+v", api.Signals)
	}
}

func TestHealthDistinctStatementsStayApart(t *testing.T) {
	in := healthInputs()
	first := healthNow.Add(-5 * time.Minute)
	in.Errors = &Errors{Issues: []Issue{
		{ID: "e1", Service: "orders", Operation: "POST /pay", Message: "timeout", HTTPStatus: "500", Count: 4, FirstSeen: first},
		{ID: "e2", Service: "orders", Operation: "GET /cart", Message: "boom", HTTPStatus: "500", Count: 2, FirstSeen: first},
	}}
	h := BuildHealth(in)
	orders := issueFor(t, h, "service", "orders")
	if len(orders.Signals) != 2 {
		t.Fatalf("two different new errors are two lines: %+v", orders.Signals)
	}
}

func TestHealthRedis(t *testing.T) {
	in := healthInputs()
	gb := 1e9
	in.Databases = &Databases{Redis: []RedisInstance{
		{Instance: "down", Namespace: "data"},
		{Instance: "cache", Namespace: "data", Up: true, MemoryBytes: f64(2 * gb), MaxMemory: f64(2 * gb), EvictedPS: f64(3.5), HitPct: f64(94)},
		{Instance: "small", Namespace: "data", Up: true, MemoryBytes: f64(2 * gb), MaxMemory: f64(2 * gb), EvictedPS: f64(80), HitPct: f64(31)},
		{Instance: "store", Namespace: "data", Up: true, MemoryBytes: f64(1.9 * gb), MaxMemory: f64(2 * gb), EvictedPS: f64(0)},
		{Instance: "free", Namespace: "data", Up: true, MemoryBytes: f64(9 * gb)},
	}}
	h := BuildHealth(in)
	if len(h.Issues) != 3 {
		t.Fatalf("issues = %+v", h.Issues)
	}
	for name, want := range map[string][2]string{"down": {HealthCritical, "redis_down"}, "small": {HealthWarning, "redis_evicting"}, "store": {HealthWarning, "redis_memory"}} {
		if s := issueFor(t, h, "database", name).Signals[0]; s.Severity != want[0] || s.Reason != want[1] {
			t.Errorf("%s = %+v", name, s)
		}
	}
	if src := sourceFor(t, h, "database"); src.Checked != 5 || src.Found != 3 {
		t.Errorf("source = %+v", src)
	}
}

// A firing database monitor and Home's own row about that database are one issue.
func TestHealthDatabaseMonitorJoinsItsDatabase(t *testing.T) {
	in := healthInputs()
	in.Databases = &Databases{Postgres: []PostgresInstance{{Up: true, Instance: "pg-a", Namespace: "data", LongestTxSec: f64(5400)}}}
	in.MonitorsRead = true
	in.Monitors = []Monitor{
		{ID: 1, Name: "Long transaction", Template: "pg_long_transaction", Enabled: true, Critical: 1800, Groups: []MonitorState{{Group: "pg-a/data", Status: MonitorCritical, Value: f64(5400)}}},
		{ID: 2, Name: "Dead rows", Template: "pg_dead_rows", Enabled: true, Critical: 40, Groups: []MonitorState{{Group: "pg-a/shop/public/orders", Status: MonitorCritical, Value: f64(55)}}},
	}
	h := BuildHealth(in)
	if len(h.Issues) != 1 || len(issueFor(t, h, "database", "pg-a").Sources) != 2 {
		t.Fatalf("issues = %+v", h.Issues)
	}
}

func TestHealthVolumeFillingFast(t *testing.T) {
	in := healthInputs()
	in.Kubernetes = &Kubernetes{PVCs: []PVCRow{
		{Namespace: "db", Name: "fast", Phase: "Bound", Used: f64(60), Capacity: f64(100), FullDays: f64(1.2)},
		{Namespace: "db", Name: "slow", Phase: "Bound", Used: f64(60), Capacity: f64(100), FullDays: f64(40)},
		{Namespace: "db", Name: "full", Phase: "Bound", Used: f64(92), Capacity: f64(100), FullDays: f64(0.5)},
	}}
	h := BuildHealth(in)
	if len(h.Issues) != 2 {
		t.Fatalf("issues = %+v", h.Issues)
	}
	if s := issueFor(t, h, "volume", "fast").Signals[0]; s.Severity != HealthWarning || !strings.Contains(s.Detail, "about 1.2 days") {
		t.Errorf("fast = %+v", s)
	}
	if s := issueFor(t, h, "volume", "full").Signals[0]; s.Severity != HealthCritical || !strings.Contains(s.Detail, "about 0.5 days") {
		t.Errorf("full = %+v", s)
	}
}
