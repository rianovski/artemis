package artemis

import (
	"context"
	"errors"
	"reflect"
	"strconv"
	"testing"
	"time"

	"artemis-insight/internal/observability/pgtesting"
)

func TestIntegrationSiemSignalsOpenJoinSuppressAndStayInTheirNamespaces(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	t.Cleanup(func() { db.Close() })
	ctx := context.Background()
	if _, err := db.ExecContext(ctx, `CREATE SCHEMA IF NOT EXISTS observability; CREATE TABLE IF NOT EXISTS observability.audit_events (
		id BIGSERIAL PRIMARY KEY, domain TEXT, entity_id TEXT, action TEXT, actor TEXT, details TEXT,
		created_at TIMESTAMPTZ DEFAULT NOW())`); err != nil {
		t.Fatal(err)
	}
	store := NewSQLAdapter(db)
	store.ensureSchema(ctx)
	cluster := "siem-test"
	t.Cleanup(func() {
		_, _ = db.ExecContext(ctx, `DELETE FROM observability.observability_siem_signals WHERE cluster = $1`, cluster)
		_, _ = db.ExecContext(ctx, `DELETE FROM observability.observability_siem_cursor WHERE source = 'siem-test'`)
	})
	if at, err := store.SiemCursor(ctx, "siem-test"); err != nil || at != nil {
		t.Fatalf("cursor before the first pass: %v %v", at, err)
	}
	now := time.Now().UTC().Truncate(time.Second)
	hit := func(min int, rule, binary string) siemHit {
		return siemHit{At: now.Add(time.Duration(min) * time.Minute), Cluster: cluster, Namespace: "shop", Workload: "api", Pod: "api-1", Node: "n1", Rule: rule, Severity: "high", Binary: binary}
	}
	created, err := store.IngestSiem(ctx, "siem-test", now, groupHits([]siemHit{hit(-10, "TD-003", "/tmp/a"), hit(-9, "TD-003", "/tmp/b"), hit(-8, "TD-004", "/usr/bin/curl")}), now)
	if err != nil || created != 2 {
		t.Fatalf("first pass: %d %v", created, err)
	}
	if at, _ := store.SiemCursor(ctx, "siem-test"); at == nil || !at.Equal(now) {
		t.Fatalf("cursor: %v", at)
	}
	// A later detection joins the open signal.
	if created, err = store.IngestSiem(ctx, "siem-test", now, groupHits([]siemHit{hit(-1, "TD-003", "/tmp/c")}), now); err != nil || created != 0 {
		t.Fatalf("second pass: %d %v", created, err)
	}
	list, err := store.SiemSignalList(ctx, cluster, []string{"shop"}, now.Add(-time.Hour))
	if err != nil || len(list) != 2 {
		t.Fatalf("list: %+v %v", list, err)
	}
	var tmp SiemSignal
	for _, s := range list {
		if s.Rule == "TD-003" {
			tmp = s
		}
	}
	if tmp.Matches != 3 || len(tmp.Entities.Binaries) != 3 || tmp.Title != "Program run from a temporary directory" || tmp.TechniqueID != "T1105" {
		t.Fatalf("joined signal: %+v", tmp)
	}
	if other, _ := store.SiemSignalList(ctx, cluster, []string{"elsewhere"}, now.Add(-time.Hour)); len(other) != 0 {
		t.Fatalf("listed outside its namespaces: %+v", other)
	}
	if _, err := store.SiemSignalDetail(ctx, cluster, []string{"elsewhere"}, tmp.ID); !errors.Is(err, ErrUnknownSignal) {
		t.Fatalf("detail outside its namespaces: %v", err)
	}
	if err := store.UpdateSiemSignal(ctx, cluster, []string{"elsewhere"}, SiemChange{ID: tmp.ID, Action: "note", Note: "x"}, "ana"); !errors.Is(err, ErrUnknownSignal) {
		t.Fatalf("changed outside its namespaces: %v", err)
	}

	// Close as benign with a suppression: later detections are counted, not opened.
	if err := store.UpdateSiemSignal(ctx, cluster, []string{"shop"}, SiemChange{ID: tmp.ID, Action: "assign", Assignee: "ana"}, "ana"); err != nil {
		t.Fatal(err)
	}
	if err := store.UpdateSiemSignal(ctx, cluster, []string{"shop"}, SiemChange{ID: tmp.ID, Action: "status", Status: "closed", Resolution: "benign",
		SuppressDays: 30, SuppressReason: "yarn unpacks node under /tmp", Note: "Checked with the team"}, "ana"); err != nil {
		t.Fatal(err)
	}
	if created, err = store.IngestSiem(ctx, "siem-test", now, groupHits([]siemHit{hit(0, "TD-003", "/tmp/d")}), now); err != nil || created != 0 {
		t.Fatalf("suppressed pass: %d %v", created, err)
	}
	detail, err := store.SiemSignalDetail(ctx, cluster, []string{"shop"}, tmp.ID)
	if err != nil {
		t.Fatal(err)
	}
	s := detail.Signal
	if s.Status != "closed" || s.Resolution != "benign" || s.Assignee != "ana" || s.SuppressedMatches != 1 || s.Matches != 3 || s.SuppressedUntil == nil || len(s.Samples) != 3 {
		t.Fatalf("suppressed signal: %+v", s)
	}
	kinds := []string{}
	for _, e := range detail.Events {
		kinds = append(kinds, e.Kind)
	}
	if len(kinds) != 5 || kinds[0] != "created" || kinds[1] != "assign" || kinds[2] != "status" || kinds[3] != "suppress" || kinds[4] != "note" {
		t.Fatalf("timeline: %v", kinds)
	}
	if len(detail.Related) != 1 || detail.Related[0].Rule != "TD-004" || detail.Rule.Tactic != "Command and Control" {
		t.Fatalf("related or rule: %+v %+v", detail.Related, detail.Rule)
	}
	var audited int
	if err := db.QueryRowContext(ctx, `SELECT COUNT(*) FROM observability.audit_events WHERE domain = 'observability-siem' AND entity_id = $1`, "signal-"+strconv.FormatInt(tmp.ID, 10)).Scan(&audited); err != nil || audited != 2 {
		t.Fatalf("audited %d, %v", audited, err)
	}

	// Closed without suppression: the next detection opens a new signal.
	curl := list[0]
	if curl.Rule != "TD-004" {
		curl = list[1]
	}
	if err := store.UpdateSiemSignal(ctx, cluster, []string{"shop"}, SiemChange{ID: curl.ID, Action: "status", Status: "closed", Resolution: "true_positive"}, "ana"); err != nil {
		t.Fatal(err)
	}
	if created, err = store.IngestSiem(ctx, "siem-test", now, groupHits([]siemHit{hit(1, "TD-004", "/usr/bin/curl")}), now); err != nil || created != 1 {
		t.Fatalf("after a close: %d %v", created, err)
	}
}

func TestIntegrationSiemRuleDetectionsAreCountedWhenTheyFired(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	t.Cleanup(func() { db.Close() })
	ctx := context.Background()
	if _, err := db.ExecContext(ctx, `CREATE SCHEMA IF NOT EXISTS observability; CREATE TABLE IF NOT EXISTS observability.audit_events (
		id BIGSERIAL PRIMARY KEY, domain TEXT, entity_id TEXT, action TEXT, actor TEXT, details TEXT,
		created_at TIMESTAMPTZ DEFAULT NOW())`); err != nil {
		t.Fatal(err)
	}
	store := NewSQLAdapter(db)
	store.ensureSchema(ctx)
	const cluster, rule = "siem-trend-test", siemRuleSource + "SP-002"
	clean := func() {
		_, _ = db.ExecContext(ctx, `DELETE FROM observability.observability_siem_signals WHERE cluster = $1`, cluster)
		_, _ = db.ExecContext(ctx, `DELETE FROM observability.observability_siem_cursor WHERE source IN ($1, $2)`, rule, siemSource)
	}
	clean()
	t.Cleanup(clean)
	if got, err := store.SiemRuleTrend(ctx, cluster, nil, time.Now().Add(-time.Hour), time.Now(), time.Minute); err != nil || len(got.Series) != 0 || got.Uncounted {
		t.Fatalf("before any detection: %+v %v", got, err)
	}
	now := time.Now().UTC().Truncate(time.Hour).Add(5 * time.Minute)
	pass := func(source string, minutes int, hit siemHit) {
		t.Helper()
		hit.At, hit.Cluster = now.Add(time.Duration(minutes)*time.Minute), cluster
		if _, err := store.IngestSiem(ctx, source, now, groupHits([]siemHit{hit}), now); err != nil {
			t.Fatal(err)
		}
	}
	admin := func(count float64) siemHit {
		return siemHit{Workload: "crb-*", Rule: "SP-002", Severity: "high", Count: count}
	}
	pass(rule, -50, admin(3)) // opens the signal, of a cluster-wide object
	pass(rule, -20, admin(2)) // joins it
	pass(rule, -20, admin(1)) // the same time again adds up instead of failing
	list, err := store.SiemSignalList(ctx, cluster, []string{"shop"}, now.Add(-time.Hour))
	if err != nil || len(list) != 1 || list[0].Matches != 6 {
		t.Fatalf("the signal: %+v %v", list, err)
	}
	if err := store.UpdateSiemSignal(ctx, cluster, []string{"shop"}, SiemChange{ID: list[0].ID, Action: "status", Status: "closed", Resolution: "benign",
		SuppressDays: 30, SuppressReason: "the pipeline's own bindings"}, "ana"); err != nil {
		t.Fatal(err)
	}
	pass(rule, -5, admin(4)) // suppressed: counted on the closed signal, and here
	pass(rule, -15, siemHit{Namespace: "shop", Workload: "api", Rule: "SP-001", Severity: "medium"})
	pass(rule, -15, siemHit{Namespace: "elsewhere", Workload: "api", Rule: "SP-001", Severity: "medium", Count: 9})
	pass(rule, -10, siemHit{Namespace: "shop", Workload: "web", Rule: "SP-001", Severity: "medium", sampleOnly: true}) // context, no detection
	pass(siemSource, -10, siemHit{Namespace: "shop", Workload: "api", Rule: "TD-003", Severity: "high"})               // a line in the log store
	pass(rule, -366*24*60, siemHit{Namespace: "shop", Workload: "old", Rule: "SP-001", Severity: "low"})               // kept a year

	trend := func(namespaces ...string) map[string]map[int]float64 {
		t.Helper()
		got, err := store.SiemRuleTrend(ctx, cluster, namespaces, now.Add(-65*time.Minute), now, 10*time.Minute)
		if err != nil || got.Since == nil || got.Since.After(now.Add(-50*time.Minute)) || got.Uncounted {
			t.Fatalf("every detection was counted: since %v, uncounted %t, %v", got.Since, got.Uncounted, err)
		}
		out := map[string]map[int]float64{}
		for _, one := range got.Series {
			out[one.Name] = map[int]float64{}
			for _, p := range one.Points {
				out[one.Name][int(time.Unix(p.T, 0).Sub(now)/time.Minute)] = p.V
			}
		}
		return out
	}
	// now is five past: steps end at -55, -45, … -5 and +5.
	if got, want := trend("shop"), map[string]map[int]float64{"high": {-45: 3, -15: 3, -5: 4}, "medium": {-15: 1}}; !reflect.DeepEqual(got, want) {
		t.Fatalf("per step: %v, want %v", got, want)
	}
	if got, want := trend(), map[string]map[int]float64{"high": {-45: 3, -15: 3, -5: 4}}; !reflect.DeepEqual(got, want) {
		t.Fatalf("a workspace without namespaces sees the cluster's own: %v", got)
	}
	if got := trend("elsewhere")["medium"]; !reflect.DeepEqual(got, map[int]float64{-15: 9}) {
		t.Fatalf("another workspace's namespace: %v", got)
	}
	// A signal from before detections were counted has more than its rows say,
	// suppressed ones too; it matters to who sees it, and to a chart that
	// begins before it was last seen.
	for _, column := range []string{"matches", "suppressed_matches"} {
		if _, err := db.ExecContext(ctx, `UPDATE observability.observability_siem_signals SET `+column+` = `+column+` + 388 WHERE cluster = $1 AND namespace = 'elsewhere'`, cluster); err != nil {
			t.Fatal(err)
		}
		for _, c := range []struct {
			namespace string
			after     time.Duration
			want      bool
		}{{"elsewhere", -65 * time.Minute, true}, {"elsewhere", -10 * time.Minute, false}, {"shop", -65 * time.Minute, false}} {
			if got, err := store.SiemRuleTrend(ctx, cluster, []string{c.namespace}, now.Add(c.after), now, time.Minute); err != nil || got.Uncounted != c.want {
				t.Fatalf("%s of %s from %s: uncounted %t, %v", column, c.namespace, c.after, got.Uncounted, err)
			}
		}
		if _, err := db.ExecContext(ctx, `UPDATE observability.observability_siem_signals SET `+column+` = `+column+` - 388 WHERE cluster = $1 AND namespace = 'elsewhere'`, cluster); err != nil {
			t.Fatal(err)
		}
	}
	var rows, firstID, lastID int
	if err := db.QueryRowContext(ctx, `SELECT COUNT(d.signal_id), MIN(s.id), MAX(s.id) FROM observability.observability_siem_signals s
		LEFT JOIN observability.observability_siem_rule_detections d ON d.signal_id = s.id WHERE s.cluster = $1`, cluster).Scan(&rows, &firstID, &lastID); err != nil || rows != 5 {
		t.Fatalf("%d rows kept, %v", rows, err)
	}
	if _, err := db.ExecContext(ctx, `DELETE FROM observability.observability_siem_signals WHERE cluster = $1`, cluster); err != nil {
		t.Fatal(err)
	}
	if err := db.QueryRowContext(ctx, `SELECT COUNT(*) FROM observability.observability_siem_rule_detections WHERE signal_id BETWEEN $1 AND $2`, firstID, lastID).Scan(&rows); err != nil || rows != 0 {
		t.Fatalf("%d rows outlive their signals, %v", rows, err)
	}
}
