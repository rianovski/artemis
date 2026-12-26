package artemis

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"strings"
	"testing"
	"time"

	"artemis-insight/internal/observability/pgtesting"
)

// A monitor that fires in a window sends nothing and keeps its history; what is
// still wrong afterwards is announced once, and an end only to who heard of it.
func TestIntegrationSilencesHoldAlertsBackUntilTheyEnd(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	t.Cleanup(func() { db.Close() })
	ctx := context.Background()
	store := NewSQLAdapter(db)
	w, other := Workspace{Cluster: "silence-test", Project: "shop"}, Workspace{Cluster: "silence-test", Project: "other"}
	const team = "silence-test-team"
	if err := store.SetGrant(ctx, team, w, true, "ana"); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		for _, q := range []string{
			"DELETE FROM observability.observability_notify_outbox WHERE cluster = 'silence-test'",
			"DELETE FROM observability.observability_monitors WHERE cluster = 'silence-test'",
			"DELETE FROM observability.observability_monitor_silences WHERE cluster = 'silence-test'",
			"DELETE FROM observability.observability_notify_routes WHERE team_id = 'silence-test-team'",
			"DELETE FROM observability.observability_notify_settings",
			"DELETE FROM observability.observability_workspaces WHERE id IN (SELECT workspace_id FROM observability.observability_projects WHERE cluster = 'silence-test')",
		} {
			_, _ = db.ExecContext(ctx, q)
		}
	})
	if err := store.SaveNotifyRoute(ctx, NotifyRoute{TeamID: team, ChatID: "19:x"}, "ana"); err != nil {
		t.Fatal(err)
	}
	if _, err := store.SetNotifyEnabled(ctx, true, "ana"); err != nil {
		t.Fatal(err)
	}
	m, err := store.SaveMonitor(ctx, w, Monitor{Name: "Errors", Template: "service_error_rate", Critical: 10, Enabled: true}, "ana")
	if err != nil {
		t.Fatal(err)
	}
	m.workspace = w
	sent := &countingTransport{}
	n := &Notifier{Store: store, Env: func(string) string { return "true" }, Webhook: func() string { return "https://example.test/x" },
		Secret: func() string { return "s" }, Client: &http.Client{Transport: sent}}

	clock := time.Now()
	n.Now = func() time.Time { return clock }
	// evaluate is one turn of the monitor runner and of the notifier.
	evaluate := func(value float64) {
		t.Helper()
		events, err := store.applyEvaluation(ctx, *m, []MonitorReading{{Group: "orders", Value: value, Labels: map[string]string{"service_name": "orders"}}}, clock)
		if err != nil {
			t.Fatal(err)
		}
		n.OnEvents(ctx, *m, events)
		n.ReleaseSilenced(ctx)
		n.Drain(ctx)
	}
	expect := func(when string, want int) {
		t.Helper()
		if sent.requests != want {
			t.Fatalf("%s: %d sent, want %d (%v)", when, sent.requests, want, sent.bodies)
		}
	}
	// forget makes earlier messages too old to hold back a repeat.
	forget := func() {
		if _, err := db.ExecContext(ctx, "UPDATE observability.observability_notify_outbox SET created_at = created_at - interval '1 hour' WHERE cluster = 'silence-test'"); err != nil {
			t.Fatal(err)
		}
	}

	start, end := clock.Add(-time.Minute), clock.Add(time.Hour)
	silence, err := store.SaveSilence(ctx, w, Silence{Name: "deploy", Service: "orders", StartsAt: &start, EndsAt: &end}, "ana")
	if err != nil || !silence.Active || silence.ID == 0 {
		t.Fatalf("silence = %+v, %v", silence, err)
	}
	if list, _ := store.Silences(ctx, other); len(list) != 0 {
		t.Fatalf("another workspace sees %+v", list)
	}
	if err := store.DeleteSilence(ctx, other, silence.ID, "eve"); !errors.Is(err, ErrSilenceNotFound) {
		t.Fatalf("deleted from another workspace: %v", err)
	}

	evaluate(50)
	evaluate(50)
	expect("firing in the window", 0)
	history, err := store.MonitorEvents(ctx, w, 10)
	if err != nil || len(history) != 1 || history[0].To != MonitorCritical {
		t.Fatalf("history = %+v, %v", history, err)
	}
	outbox, _ := store.NotifyOutbox(ctx, 100)
	found := ""
	for _, r := range outbox {
		if r.Cluster == w.Cluster {
			found += r.Status + ":" + r.LastError + ";"
		}
	}
	if found != "silenced:silenced by deploy;" {
		t.Fatalf("outbox = %q", found)
	}
	monitors, _ := store.Monitors(ctx, w)
	silences, _ := store.Silences(ctx, w)
	ShowSilences(silences, monitors, clock)
	if monitors[0].Status != MonitorCritical || monitors[0].Groups[0].SilencedBy != "deploy" {
		t.Fatalf("monitor = %+v", monitors[0])
	}

	// It recovers in the window: nobody heard of it, so nobody hears it ended.
	evaluate(1)
	expect("recovered in the window", 0)

	// It fires again and the window ends: announced once.
	evaluate(50)
	expect("firing again in the window", 0)
	if _, err := db.ExecContext(ctx, "UPDATE observability.observability_monitor_silences SET ends_at = NOW() - interval '1 second' WHERE id = $1", silence.ID); err != nil {
		t.Fatal(err)
	}
	clock = time.Now()
	evaluate(50)
	evaluate(50)
	expect("still wrong after the window", 1)
	if !strings.Contains(sent.bodies[0], "after a silence ended") {
		t.Errorf("message = %s", sent.bodies[0])
	}

	// Its end is told, also while a new silence is active, since it was heard.
	start, end = clock.Add(-time.Minute), clock.Add(time.Hour)
	if _, err := store.SaveSilence(ctx, w, Silence{ID: silence.ID, Name: "deploy again", MonitorID: m.ID, StartsAt: &start, EndsAt: &end}, "ana"); err != nil {
		t.Fatal(err)
	}
	evaluate(1)
	expect("the end of a heard alert", 2)
	forget()
	evaluate(50)
	expect("firing in the second window", 2)

	// Deleting the silence announces what it hid.
	if err := store.DeleteSilence(ctx, w, silence.ID, "ana"); err != nil {
		t.Fatal(err)
	}
	evaluate(50)
	expect("after the silence was deleted", 3)

	// Repeating silences survive the database.
	saved, err := store.SaveSilence(ctx, w, Silence{Name: "nights", Repeats: true, Timezone: "Asia/Jakarta", Days: []int{5, 1}, From: "22:00", To: "07:00", Labels: map[string]string{"namespace": "a*"}}, "ana")
	if err != nil || fmt.Sprint(saved.Days, saved.From, saved.To, saved.Timezone, saved.Labels) != "[1 5]22:0007:00Asia/Jakartamap[namespace:a*]" {
		t.Fatalf("saved = %+v, %v", saved, err)
	}
	if err := store.PruneSilences(ctx, clock.Add(time.Hour)); err != nil {
		t.Fatal(err)
	}
	if list, _ := store.Silences(ctx, w); len(list) != 1 {
		t.Fatalf("a repeating silence without an end was pruned: %+v", list)
	}
}
