package artemis

import (
	"fmt"
	"strings"
	"testing"
	"time"
)

var overviewNow = time.Date(2026, 12, 15, 12, 0, 0, 0, time.UTC)

func at(d time.Duration) *time.Time { t := overviewNow.Add(-d); return &t }

func placement(ns, workload string) ImagePlacement {
	return ImagePlacement{Placement: Placement{Namespace: ns, Workload: workload, WorkloadKind: "Deployment", Container: "app", ImageID: "img-" + workload}}
}

func kevVuln(id, ns, workload, exposed string, score float64) PriorityVuln {
	return PriorityVuln{ID: id, Severity: "critical", Package: "openssl", Version: "3.0.1", Fixed: "3.0.9", Workloads: []ImagePlacement{placement(ns, workload)},
		KEV: &KEV{}, Exposed: exposed, Score: score, Reasons: []string{"Known exploited (CISA KEV)"}}
}

func overviewInput() OverviewInput {
	return OverviewInput{Workspace: demo, Range: "1h", Now: overviewNow,
		Security: &Security{Scanners: ScannerStatus{PostureAt: at(5 * time.Minute), MatchedAt: at(10 * time.Minute), VulnDBAt: at(time.Hour), Images: 9, Running: 10, Threat: true, ThreatWatching: 40}},
		Exposure: map[string]string{"apps/api": ExposedInternet, "apps/web": ExposedIngress},
		Priorities: &SecurityPriorities{FixFirst: []PriorityVuln{
			kevVuln("CVE-2024-1", "apps", "api", ExposedInternet, 180),
			kevVuln("CVE-2024-2", "apps", "batch", "", 140),
			{ID: "CVE-2024-3", Severity: "critical", Workloads: []ImagePlacement{placement("apps", "api")}, Score: 90},
		}},
		SiemVisible: true, SiemUntil: at(time.Minute),
		Siem: []SiemSignal{
			{ID: 7, Namespace: "apps", Workload: "web", Rule: "TD-001", Title: "Shell started in a container", Severity: "high", Status: "open", Matches: 4, LastSeen: overviewNow.Add(-time.Hour)},
			{ID: 8, Namespace: "apps", Workload: "web", Rule: "TD-003", Title: "Noisy", Severity: "medium", Status: "open", Matches: 900},
			{ID: 9, Namespace: "apps", Workload: "api", Rule: "TD-002", Title: "Closed", Severity: "critical", Status: "closed"},
		},
		Checks: &PostureFailures{Titles: map[string]string{"AE-001": "Privileged container", "AE-003": "Runs as root"}, Failures: []PostureFailure{
			{Namespace: "apps", Workload: "api", Kind: "Deployment", Control: "AE-001", Severity: "critical"},
			{Namespace: "apps", Workload: "api", Kind: "Deployment", Control: "AE-003", Severity: "high"},
			{Namespace: "apps", Workload: "batch", Kind: "Deployment", Control: "AE-001", Severity: "critical"},
		}},
		Trend: &SecurityTrend{Overdue: SeverityCounts{Critical: 1}, OverdueByWorkload: map[string]int{"apps/batch": 1}, OldestOverdue: []AgedFinding{
			{TrackedFinding: TrackedFinding{Namespace: "apps", Workload: "batch", Vuln: "CVE-2023-9", Severity: "critical", Fixed: "1.2"}, AgeDays: 45, DueDays: 30, OverdueDays: 15},
			{TrackedFinding: TrackedFinding{Namespace: "apps", Workload: "batch", Vuln: "CVE-2024-2", Severity: "critical"}, AgeDays: 20, DueDays: 14, OverdueDays: 6, KEV: true},
		}},
		Cluster: []ClusterFinding{
			{Key: "control||ops-all|AE-203", Object: "ops-all", Kind: "ClusterRole", Control: "AE-203", Title: "Cluster role grants every verb or resource", Severity: "high"},
			{Key: "control||system:public-info-viewer|AE-202", Object: "system:public-info-viewer", Kind: "ClusterRoleBinding", Control: "AE-202", Severity: "info", Default: true},
		},
		Decisions: []FindingDecision{
			{Key: "vuln|apps|web|CVE-2022-5", FindingState: FindingState{Status: "accepted", Reason: "vendor patch in January", UpdatedBy: "rina", ExpiresAt: at(-3 * 24 * time.Hour)}},
			{Key: "vuln|apps|web|CVE-2022-6", FindingState: FindingState{Status: "accepted", Reason: "later", UpdatedBy: "rina", ExpiresAt: at(-60 * 24 * time.Hour)}},
		},
	}
}

func kinds(list []OverviewAction) string {
	out := []string{}
	for _, a := range list {
		out = append(out, a.Kind+":"+a.Target)
	}
	return strings.Join(out, " ")
}

// Most urgent first: a known exploited vulnerability on an exposed workload,
// open signals, the other known exploited ones, then checks failed by an
// exposed workload, overdue findings, cluster objects and lapsing decisions.
func TestOverviewRanksWhatToDoFirst(t *testing.T) {
	got := BuildSecurityOverview(overviewInput())
	want := "kev:CVE-2024-1 signal:7 kev:CVE-2024-2 misconfig:apps/api overdue:CVE-2023-9 cluster:control||ops-all|AE-203 decision:vuln|apps|web|CVE-2022-5"
	if kinds(got.Actions) != want {
		t.Fatalf("actions =\n%s\nwant\n%s", kinds(got.Actions), want)
	}
	// An overdue known exploited finding joins its row instead of repeating it.
	if kev := got.Actions[2]; !contains(kev.Reasons, "Past its fix window") {
		t.Errorf("the known exploited row lacks its overdue reason: %v", kev.Reasons)
	}
	if m := got.Actions[3]; m.Severity != "critical" || m.Exposed != ExposedInternet || !strings.Contains(m.Detail, "Privileged container; Runs as root") {
		t.Errorf("misconfig row = %+v", m)
	}
	if got.MoreActions != 0 {
		t.Errorf("more = %d", got.MoreActions)
	}
	tot := got.Totals
	if tot.ClusterHigh != 1 || tot.OpenSignals != 2 || tot.Overdue != 1 || tot.ExpiringDecisions != 1 || tot.MisconfigHigh != 3 {
		t.Errorf("totals = %+v", tot)
	}
	if len(got.Sources) != 4 || got.Sources[1].State != SourceOK || got.Sources[3].Name != "signals" {
		t.Errorf("sources = %+v", got.Sources)
	}
}

// Each rank first gets three places, so one kind cannot fill the list; the
// rest fill in rank order and the overflow is counted.
func TestOverviewKeepsOneKindFromFillingTheList(t *testing.T) {
	in := OverviewInput{Workspace: demo, Now: overviewNow, Security: &Security{}, Exposure: map[string]string{}, Priorities: &SecurityPriorities{}}
	for i := 0; i < 8; i++ {
		ns := fmt.Sprintf("ns%d", i)
		in.Exposure[ns+"/api"] = ExposedInternet
		in.Priorities.FixFirst = append(in.Priorities.FixFirst, kevVuln(fmt.Sprintf("CVE-2024-%d", 10+i), ns, "api", ExposedInternet, float64(200-i)))
	}
	in.SiemVisible = true
	for i := 0; i < 4; i++ {
		in.Siem = append(in.Siem, SiemSignal{ID: int64(i + 1), Namespace: "apps", Workload: "web", Severity: "high", Status: "open", Matches: int64(10 - i)})
	}
	for i := 0; i < 3; i++ {
		in.Cluster = append(in.Cluster, ClusterFinding{Key: fmt.Sprintf("control||role-%d|AE-203", i), Object: fmt.Sprintf("role-%d", i), Kind: "ClusterRole", Control: "AE-203", Severity: "high"})
	}
	got := BuildSecurityOverview(in)
	count := map[string]int{}
	for _, a := range got.Actions {
		count[a.Kind]++
	}
	if len(got.Actions) != maxOverviewActions || count["kev"] != 4 || count["signal"] != 3 || count["cluster"] != 3 || got.MoreActions != 5 {
		t.Fatalf("got %v, more %d: %s", count, got.MoreActions, kinds(got.Actions))
	}
	if got.Actions[0].Target != "CVE-2024-10" || got.Actions[3].Target != "CVE-2024-13" {
		t.Errorf("known exploited rows out of order: %s", kinds(got.Actions))
	}
}

// Decided findings, closed or suppressed signals and Kubernetes' own
// defaults are nothing to do.
func TestOverviewLeavesOutWhatIsDecided(t *testing.T) {
	in := overviewInput()
	in.States = map[string]FindingState{
		FindingKey("control", "apps", "api", "AE-001"): {Status: "accepted"},
		FindingKey("control", "apps", "api", "AE-003"): {Status: "false_positive"},
	}
	in.Siem[0].SuppressedUntil = at(-time.Hour)
	in.Cluster[0].State = &FindingState{Status: "accepted"}
	got := BuildSecurityOverview(in)
	for _, a := range got.Actions {
		if a.Kind == "misconfig" || a.Kind == "signal" || a.Kind == "cluster" {
			t.Errorf("decided item listed: %+v", a)
		}
	}
	if got.Totals.ClusterHigh != 0 || got.Totals.OpenSignals != 1 || got.Totals.MisconfigHigh != 1 {
		t.Errorf("totals = %+v", got.Totals)
	}
}

// The riskiest workloads weigh what they carry, raised by exposure.
func TestRiskyWorkloadsWeighExposure(t *testing.T) {
	in := overviewInput()
	in.Inventory = &SecurityInventory{Placements: []ImagePlacement{placement("apps", "api"), placement("apps", "batch")},
		Vulns: []ImageFinding{
			{ImageID: "img-api", ID: "CVE-2024-1", Severity: "critical", Fixed: "3.0.9"},
			{ImageID: "img-batch", ID: "CVE-2024-1", Severity: "critical", Fixed: "3.0.9"},
			{ImageID: "img-batch", ID: "CVE-2024-4", Severity: "high"},
		}}
	in.Exploits = map[string]Exploitability{"CVE-2024-1": {KEV: &KEV{}}}
	got := BuildSecurityOverview(in)
	if len(got.Workloads) < 3 {
		t.Fatalf("workloads = %+v", got.Workloads)
	}
	api, batch := got.Workloads[0], got.Workloads[1]
	// api: (30 KEV + 4 fixable + 8 critical + 2 high check) × 1.5 internet = 66.
	if api.Workload != "api" || api.Score != 66 || api.Exposed != ExposedInternet || api.KnownExploited != 1 || api.Reasons[1] != "Reachable from the internet" {
		t.Errorf("api = %+v", api)
	}
	if want := (RiskParts{KnownExploited: 45, Fixable: 6, Checks: 15}); api.Parts != want {
		t.Errorf("api parts = %+v, want %+v", api.Parts, want)
	}
	// batch: 30 KEV + 4 fixable + 8 critical check + 3 overdue = 45.
	if batch.Workload != "batch" || batch.Score != 45 || batch.Overdue != 1 {
		t.Errorf("batch = %+v", batch)
	}
	if got.Totals.KnownExploited != 1 || got.Totals.ExposedKnownExploited != 1 || got.Totals.Critical != 1 || got.Totals.High != 1 {
		t.Errorf("totals = %+v", got.Totals)
	}
}

// A source that stopped says since when; one that never reported is off.
func TestOverviewSourcesSayWhatStopped(t *testing.T) {
	got := overviewSources(ScannerStatus{LastMatchAt: at(72 * time.Hour)}, overviewNow, overviewNow, true, nil)
	state := map[string]string{}
	for _, s := range got {
		state[s.Name] = s.State
	}
	if state["posture"] != SourceOff || state["vulnerabilities"] != SourceStopped || state["threat"] != SourceOff || state["signals"] != SourceOff {
		t.Fatalf("states = %v", state)
	}
	if !strings.Contains(got[1].Note, "3 days ago") {
		t.Errorf("note = %q", got[1].Note)
	}
}

func TestDecisionSubject(t *testing.T) {
	for key, want := range map[string]string{
		"vuln|apps|web|CVE-2022-5": "CVE-2022-5 in apps/web",
		"control||ops-all|AE-203":  "AE-203 on ops-all",
		"signal|apps|web|TD-001":   "signal TD-001 on apps/web",
		"not a key":                "not a key",
	} {
		if got := decisionSubject(key); got != want {
			t.Errorf("%q = %q, want %q", key, got, want)
		}
	}
}

// A part with no lines still answers lists, not null, for the page.
func TestOverviewChartsAreNeverNull(t *testing.T) {
	got := BuildSecurityOverview(OverviewInput{Workspace: demo, Now: overviewNow, Security: &Security{}, Trend: &SecurityTrend{}, Extra: &SecurityOverviewTrend{}})
	if got.Trend.Vulnerabilities == nil || got.Trend.Misconfigs == nil || got.Trend.Detections == nil {
		t.Fatalf("trend = %+v", got.Trend)
	}
}

func TestSecurityOverviewSaysTheKEVListIsMissing(t *testing.T) {
	in := overviewInput()
	in.Missing = []string{"cluster"}
	in.Priorities.Sources = map[string]string{"kev": "ok", "epss": "unavailable"}
	if got := BuildSecurityOverview(in).Missing; len(got) != 1 {
		t.Fatalf("missing = %v", got)
	}
	in.Priorities.Sources["kev"] = "unavailable"
	if got := BuildSecurityOverview(in).Missing; len(got) != 2 || got[1] != "kev" {
		t.Fatalf("missing = %v", got)
	}
}

// The first answer after a while is one kept for hours, shown while a newer
// one is read: its scans had not stopped when it was read.
func TestOverviewJudgesScansWhenTheyWereRead(t *testing.T) {
	states := func(read *time.Time) string {
		in := overviewInput()
		in.Security.GeneratedAt = *read
		in.Security.Scanners.PostureAt, in.Security.Scanners.MatchedAt, in.Security.Scanners.VulnDBAt = at(3*time.Hour+5*time.Minute), at(3*time.Hour+10*time.Minute), at(4*time.Hour)
		in.SiemUntil = at(3 * time.Hour)
		out := []string{}
		for _, s := range BuildSecurityOverview(in).Sources {
			out = append(out, s.Name+":"+s.State)
		}
		return strings.Join(out, " ")
	}
	// The signals' cursor is read with the page, so it is judged by the clock.
	if got, want := states(at(3*time.Hour)), "posture:"+SourceOK+" vulnerabilities:"+SourceOK+" threat:"+SourceOK+" signals:"+SourceStopped; got != want {
		t.Errorf("an answer of 3 hours ago: %s, want %s", got, want)
	}
	if got, want := states(at(0)), "posture:"+SourceStopped+" vulnerabilities:"+SourceStopped+" threat:"+SourceOK+" signals:"+SourceStopped; got != want {
		t.Errorf("the same scans read now: %s, want %s", got, want)
	}
}
