package artemis

import (
	"context"
	"errors"
	"testing"
	"time"

	"artemis-insight/internal/observability/pgtesting"
)

func TestIntegrationMonitorsMoveAndStayInTheirWorkspace(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	t.Cleanup(func() { db.Close() })
	store := NewSQLAdapter(db)
	ctx := context.Background()
	w := Workspace{Cluster: "monitor-test", Project: t.Name()}
	other := Workspace{Cluster: w.Cluster, Project: "other"}
	t.Cleanup(func() {
		_, _ = db.ExecContext(ctx, "DELETE FROM observability.observability_monitors WHERE cluster = $1", w.Cluster)
	})

	warn := 5.0
	saved, err := store.SaveMonitor(ctx, w, Monitor{Name: " Errors ", Template: "service_error_rate", Warn: &warn, Critical: 10, Enabled: true}, "ana")
	if err != nil || saved.Name != "Errors" || saved.CreatedBy != "ana" {
		t.Fatalf("saved = %+v, %v", saved, err)
	}
	if list, _ := store.Monitors(ctx, other); len(list) != 0 {
		t.Fatalf("listed in another workspace: %+v", list)
	}
	if err := store.DeleteMonitor(ctx, other, saved.ID); !errors.Is(err, ErrMonitorNotFound) {
		t.Fatalf("deleted from another workspace: %v", err)
	}
	if _, err := store.SaveMonitor(ctx, other, Monitor{ID: saved.ID, Name: "x", Template: "host_cpu", Critical: 1}, "x"); !errors.Is(err, ErrMonitorNotFound) {
		t.Fatalf("replaced from another workspace: %v", err)
	}

	enabled, err := store.enabledMonitors(ctx)
	if err != nil {
		t.Fatal(err)
	}
	var m Monitor
	for _, candidate := range enabled {
		if candidate.ID == saved.ID {
			m = candidate
		}
	}
	if m.workspace != w {
		t.Fatalf("runner's monitor = %+v", m)
	}

	now := time.Date(2026, 11, 2, 9, 0, 0, 0, time.UTC)
	events, err := store.applyEvaluation(ctx, m, []MonitorReading{{Group: "orders", Value: 50}}, now)
	if err != nil || len(events) != 1 {
		t.Fatalf("first evaluation: %+v, %v", events, err)
	}
	// The same reading again records nothing new.
	if events, err = store.applyEvaluation(ctx, m, []MonitorReading{{Group: "orders", Value: 60}}, now.Add(time.Minute)); err != nil || len(events) != 0 {
		t.Fatalf("second evaluation: %+v, %v", events, err)
	}
	list, err := store.Monitors(ctx, w)
	if err != nil || len(list) != 1 || list[0].Status != MonitorCritical || len(list[0].Groups) != 1 || *list[0].Groups[0].Value != 60 || list[0].EvaluatedAt == nil {
		t.Fatalf("listed = %+v, %v", list, err)
	}
	history, err := store.MonitorEvents(ctx, w, 10)
	if err != nil || len(history) != 1 || history[0].To != MonitorCritical || history[0].Monitor != "Errors" {
		t.Fatalf("history = %+v, %v", history, err)
	}

	if err := store.recordFailure(ctx, m.ID); err != nil {
		t.Fatal(err)
	}
	if list, _ = store.Monitors(ctx, w); !list[0].EvalFailed || list[0].Status != MonitorCritical {
		t.Fatalf("a failed read changed the status: %+v", list[0])
	}

	// Measuring something else starts the groups over; a new threshold does not.
	warn = 6
	if _, err = store.SaveMonitor(ctx, w, Monitor{ID: m.ID, Name: "Errors", Template: "service_error_rate", Warn: &warn, Critical: 11, Enabled: true}, "budi"); err != nil {
		t.Fatal(err)
	}
	if list, _ = store.Monitors(ctx, w); len(list[0].Groups) != 1 || list[0].UpdatedBy != "budi" {
		t.Fatalf("threshold change: %+v", list[0])
	}
	if _, err = store.SaveMonitor(ctx, w, Monitor{ID: m.ID, Name: "Errors", Template: "service_latency_p95", Critical: 1000, Enabled: true}, "budi"); err != nil {
		t.Fatal(err)
	}
	if list, _ = store.Monitors(ctx, w); len(list[0].Groups) != 0 || list[0].Status != MonitorOK {
		t.Fatalf("template change kept groups: %+v", list[0])
	}

	// Switched off while being read: nothing is written.
	if _, err = store.SaveMonitor(ctx, w, Monitor{ID: m.ID, Name: "Errors", Template: "service_latency_p95", Critical: 1000, Enabled: false}, "budi"); err != nil {
		t.Fatal(err)
	}
	if events, err = store.applyEvaluation(ctx, m, []MonitorReading{{Group: "orders", Value: 5000}}, now.Add(2*time.Minute)); err != nil || events != nil {
		t.Fatalf("disabled monitor evaluated: %+v, %v", events, err)
	}
}
