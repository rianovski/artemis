package artemis

import (
	"context"
	"errors"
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
