package artemis

import (
	"context"
	"fmt"
	"testing"
	"time"

	"artemis-insight/internal/observability/pgtesting"
)

// historyQuerier answers the runner's queries for one cluster: placements
// (workload → image), findings per image, image start times and the matcher's time.
func historyQuerier(now time.Time, placements map[string]string, findings map[string][][3]string, since map[string]time.Time) *fakeQuerier {
	place := []Sample{}
	for wl, image := range placements {
		place = append(place, Sample{Labels: map[string]string{"namespace": "shop", "workload": wl, "image_id": image}, Value: 1})
	}
	vulns := []Sample{}
	for image, list := range findings {
		for _, f := range list {
			vulns = append(vulns, Sample{Labels: map[string]string{"image_id": image, "vuln": f[0], "severity": f[1], "package": "openssl", "fixed": f[2]}, Value: 1})
		}
	}
	starts := []Sample{}
	for wl, t := range since {
		starts = append(starts, Sample{Labels: map[string]string{"namespace": "shop", "workload": wl, "image_id": placements[wl]}, Value: float64(t.Unix())})
	}
	return &fakeQuerier{instant: []rule{
		{contains: "artemis_vulns_match_timestamp_seconds", samples: []Sample{{Labels: map[string]string{}, Value: float64(now.Add(-5 * time.Minute).Unix())}}},
		{contains: "count by (cluster)", samples: []Sample{{Labels: map[string]string{"cluster": "hist-test"}, Value: 2}}},
		{contains: "min_over_time(timestamp(", samples: starts},
		{contains: "artemis_image_vulnerability[", samples: vulns},
		{contains: "artemis_container_image_info{cluster", samples: place},
	}}
}

func TestSecurityHistoryRunnerLifecycle(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	ctx := context.Background()
	if _, err := db.ExecContext(ctx, `CREATE SCHEMA IF NOT EXISTS observability`); err != nil {
		t.Fatal(err)
	}
	for _, statement := range securityHistorySchema {
		if _, err := db.ExecContext(ctx, statement); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := db.ExecContext(ctx, `DELETE FROM observability.observability_security_findings WHERE cluster = 'hist-test';
		DELETE FROM observability.observability_security_tracking WHERE cluster = 'hist-test'`); err != nil {
		t.Fatal(err)
	}
	store := NewSQLAdapter(db)
	t0 := time.Date(2026, 12, 1, 8, 0, 0, 0, time.UTC)
	clock := t0
	runner := &SecurityHistoryRunner{store: store, interval: time.Hour, now: func() time.Time { return clock }, log: func(context.Context, string, error) {}}
	placements := map[string]string{"orders": "sha256:a", "web": "sha256:b"}
	findings := map[string][][3]string{
		"sha256:a": {{"CVE-2024-0001", "critical", "3.0.9"}, {"CVE-2024-0002", "high", ""}, {"CVE-2024-0009", "medium", ""}},
		"sha256:b": {{"CVE-2024-0003", "high", "1.2"}},
	}
	pass := func(at time.Time) {
		t.Helper()
		clock = at
		runner.q = historyQuerier(at, placements, findings, map[string]time.Time{"orders": t0.Add(-20 * 24 * time.Hour)})
		if err := runner.Pass(ctx); err != nil {
			t.Fatal(err)
		}
	}
	history := func() (map[string]TrackedFinding, map[string]TrackedFinding) {
		t.Helper()
		open, resolved, since, err := store.SecurityHistory(ctx, "hist-test", []string{"shop"}, t0.Add(-time.Hour))
		if err != nil || since == nil || !since.Equal(t0) {
			t.Fatalf("history err %v since %v", err, since)
		}
		o, r := map[string]TrackedFinding{}, map[string]TrackedFinding{}
		for _, f := range open {
			o[f.Workload+"/"+f.Vuln] = f
		}
		for _, f := range resolved {
			r[f.Workload+"/"+f.Vuln] = f
		}
		return o, r
	}

	// First pass: a new cluster is dated from each workload's image start.
	pass(t0)
	open, _ := history()
	if len(open) != 3 {
		t.Fatalf("open after first pass = %v (medium findings are not tracked)", open)
	}
	if f := open["orders/CVE-2024-0001"]; !f.Estimated || !f.FirstSeen.Equal(t0.Add(-20*24*time.Hour)) {
		t.Fatalf("orders finding = %+v", f)
	}
	if f := open["web/CVE-2024-0003"]; f.Estimated || !f.FirstSeen.Equal(t0) {
		t.Fatalf("web finding without an image start = %+v", f)
	}

	// Missing for less than the grace: still open.
	findings["sha256:a"] = findings["sha256:a"][:1]
	pass(t0.Add(30 * time.Minute))
	if open, _ := history(); len(open) != 3 {
		t.Fatalf("resolved before the grace: %v", open)
	}

	// Past the grace: resolved when it went missing. A new finding now is dated now.
	findings["sha256:a"] = append(findings["sha256:a"], [3]string{"CVE-2024-0004", "high", "2.0"})
	pass(t0.Add(3 * time.Hour))
	open, resolved := history()
	if f, ok := resolved["orders/CVE-2024-0002"]; !ok || !f.ResolvedAt.Equal(t0.Add(30*time.Minute)) {
		t.Fatalf("resolved = %v", resolved)
	}
	if f := open["orders/CVE-2024-0004"]; f.Estimated || !f.FirstSeen.Equal(t0.Add(3*time.Hour)) {
		t.Fatalf("new finding after tracking began = %+v", f)
	}

	// An empty answer is a gap, not a clean cluster.
	saved := findings
	findings = map[string][][3]string{}
	pass(t0.Add(6 * time.Hour))
	findings = saved
	if open, _ := history(); len(open) != 3 {
		t.Fatalf("an empty matcher answer changed the history: %v", open)
	}

	// Back after being fixed: a new life from now.
	findings["sha256:a"] = append(findings["sha256:a"], [3]string{"CVE-2024-0002", "high", ""})
	pass(t0.Add(8 * time.Hour))
	open, resolved = history()
	if f, ok := open["orders/CVE-2024-0002"]; !ok || !f.FirstSeen.Equal(t0.Add(8*time.Hour)) || f.ResolvedAt != nil {
		t.Fatalf("reopened = %+v", f)
	}
	if _, ok := resolved["orders/CVE-2024-0002"]; ok {
		t.Fatal("reopened finding still listed as resolved")
	}
}

func TestSecurityHistoryWaitsForAFreshMatcher(t *testing.T) {
	now := time.Now()
	q := historyQuerier(now, map[string]string{"orders": "sha256:a"}, nil, nil)
	q.instant[0].samples = []Sample{{Labels: map[string]string{}, Value: float64(now.Add(-5 * time.Hour).Unix())}}
	runner := &SecurityHistoryRunner{q: q, now: func() time.Time { return now }}
	if err := runner.Pass(context.Background()); err != nil {
		t.Fatal(err)
	}
	for _, expr := range q.asked {
		if expr != "max(last_over_time(artemis_vulns_match_timestamp_seconds[25m]))" {
			t.Fatalf("read on with a stale matcher: %s", expr)
		}
	}
}

func TestBuildSecurityTrend(t *testing.T) {
	now := time.Date(2026, 12, 7, 0, 0, 0, 0, time.UTC)
	day := 24 * time.Hour
	from := now.Add(-30 * day)
	at := func(days int) time.Time { return now.Add(-time.Duration(days) * day) }
	ptr := func(t time.Time) *time.Time { return &t }
	open := []TrackedFinding{
		{Namespace: "shop", Workload: "orders", Vuln: "CVE-2024-0001", Severity: "critical", FirstSeen: at(45), Estimated: true}, // overdue 15 days
		{Namespace: "shop", Workload: "orders", Vuln: "DEBIAN-CVE-2024-0002", Severity: "high", FirstSeen: at(20)},               // KEV: overdue 6 days
		{Namespace: "shop", Workload: "web", Vuln: "CVE-2024-0003", Severity: "high", FirstSeen: at(3)},                          // new, within window
		{Namespace: "shop", Workload: "cart", Vuln: "CVE-2024-0008", Severity: "high", FirstSeen: at(2), Estimated: true},        // there before tracking: not new
		{Namespace: "shop", Workload: "web", Vuln: "CVE-2024-0004", Severity: "critical", FirstSeen: at(200)},                    // accepted risk
	}
	resolved := []TrackedFinding{
		{Namespace: "shop", Workload: "web", Vuln: "CVE-2024-0005", Severity: "critical", FirstSeen: at(40), ResolvedAt: ptr(at(30).Add(time.Hour))},
		{Namespace: "shop", Workload: "web", Vuln: "CVE-2024-0006", Severity: "critical", FirstSeen: at(10), ResolvedAt: ptr(at(4))},
		{Namespace: "shop", Workload: "web", Vuln: "CVE-2024-0007", Severity: "high", FirstSeen: at(60), ResolvedAt: ptr(at(40))}, // before the range
	}
	states := map[string]FindingState{FindingKey("vuln", "shop", "web", "CVE-2024-0004"): {Status: "accepted", Reason: "isolated"}}
	since := at(50)
	got := BuildSecurityTrend(&SecurityTrendSeries{Range: "30d"}, from, now, DefaultSecurityPolicy, open, resolved, &since, map[string]bool{"CVE-2024-0002": true}, states)

	if got.OpenNow != (SeverityCounts{Critical: 1, High: 3}) || got.Decided != 1 || got.Estimated != 2 {
		t.Fatalf("open %+v decided %d estimated %d", got.OpenNow, got.Decided, got.Estimated)
	}
	if got.Overdue != (SeverityCounts{Critical: 1, High: 1}) || got.OverdueKEV != 1 {
		t.Fatalf("overdue %+v kev %d", got.Overdue, got.OverdueKEV)
	}
	if len(got.OldestOverdue) != 2 || got.OldestOverdue[0].Vuln != "DEBIAN-CVE-2024-0002" || got.OldestOverdue[0].DueDays != 14 || got.OldestOverdue[1].OverdueDays != 15 {
		t.Fatalf("oldest overdue = %+v", got.OldestOverdue)
	}
	if got.Ages[0].High != 2 || got.Ages[1].High != 1 || got.Ages[2].Critical != 1 || got.Ages[3].Critical != 0 {
		t.Fatalf("ages = %+v", got.Ages)
	}
	if got.Fixed != (SeverityCounts{Critical: 2}) || got.New != (SeverityCounts{Critical: 1, High: 2}) {
		t.Fatalf("fixed %+v new %+v", got.Fixed, got.New)
	}
	if v := got.MeanDaysToFix["critical"]; v == nil || fmt.Sprintf("%.1f", *v) != "8.0" {
		t.Fatalf("mean days to fix = %v", v)
	}
	if got.MeanDaysToFix["high"] != nil {
		t.Fatalf("high mean without fixes in range = %v", *got.MeanDaysToFix["high"])
	}
}

func TestSecurityTrendOfSumsTheWorkspace(t *testing.T) {
	f := &fakeQuerier{instant: []rule{{contains: "artemis_pod_tags", samples: []Sample{
		{Labels: map[string]string{"namespace": "shop"}, Value: 1}, {Labels: map[string]string{"namespace": "cart"}, Value: 1}}}}}
	f.ranges = []rule{{contains: "kubescape_vulnerabilities_total_workload_critical", series: []Series{
		{Labels: map[string]string{"namespace": "shop"}, Points: []Point{{T: 1, V: 2}, {T: 2, V: 3}}},
		{Labels: map[string]string{"namespace": "cart"}, Points: []Point{{T: 1, V: 1}}},
	}}}
	r, _ := ParseRange("30d")
	got, err := NewService(f).SecurityTrendOf(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	if len(got.Open) != 2 || got.Open[0].Name != "critical" || len(got.Open[0].Points) != 2 || got.Open[0].Points[0].V != 3 || got.Open[0].Points[1].V != 3 {
		t.Fatalf("open = %+v", got.Open)
	}
	if len(got.Namespaces) != 2 || got.Namespaces[0] != "cart" {
		t.Fatalf("namespaces = %v", got.Namespaces)
	}
}
