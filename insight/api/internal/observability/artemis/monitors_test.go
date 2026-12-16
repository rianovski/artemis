package artemis

import (
	"context"
	"strings"
	"testing"
	"time"
)

func monitorFor(warn *float64, critical float64, forMinutes int) Monitor {
	return Monitor{ID: 1, Name: "m", Template: "service_error_rate", Warn: warn, Critical: critical, ForMinutes: forMinutes, Enabled: true}
}

func TestMonitorValidate(t *testing.T) {
	good := monitorFor(floatPtr(5), 10, 5)
	if err := good.Validate(); err != nil {
		t.Fatalf("good monitor: %v", err)
	}
	logs := Monitor{Name: "l", Template: "log_pattern", Pattern: "panic", Critical: 1}
	if err := logs.Validate(); err != nil {
		t.Fatalf("log monitor: %v", err)
	}
	for name, m := range map[string]Monitor{
		"unknown template":    {Name: "x", Template: "promql", Critical: 1},
		"no name":             {Template: "host_cpu", Critical: 1},
		"warn above critical": {Name: "x", Template: "host_cpu", Warn: floatPtr(90), Critical: 80},
		"zero critical":       {Name: "x", Template: "host_cpu"},
		"service on a host":   {Name: "x", Template: "host_cpu", Critical: 1, Service: "a"},
		"bad service":         {Name: "x", Template: "service_error_rate", Critical: 1, Service: `a"}`},
		"log without text":    {Name: "x", Template: "log_pattern", Critical: 1},
		"text without logs":   {Name: "x", Template: "host_cpu", Critical: 1, Pattern: "a"},
		"negative hold":       {Name: "x", Template: "host_cpu", Critical: 1, ForMinutes: -1},
	} {
		if m.Validate() == nil {
			t.Errorf("%s passed validation", name)
		}
	}
}

func TestAdvanceStateWaitsForHold(t *testing.T) {
	start := time.Date(2026, 11, 2, 9, 0, 0, 0, time.UTC)
	hold := 5 * time.Minute
	state := MonitorState{Group: "a", Status: MonitorOK, Since: start}
	state, changed := advanceState(state, MonitorCritical, nil, start, hold)
	if changed || state.Status != MonitorOK || state.Pending != MonitorCritical {
		t.Fatalf("fired at once: %+v", state)
	}
	// A dip back to OK starts the wait over.
	state, _ = advanceState(state, MonitorOK, nil, start.Add(time.Minute), hold)
	if state.Pending != "" {
		t.Fatalf("pending survived recovery: %+v", state)
	}
	state, _ = advanceState(state, MonitorWarn, nil, start.Add(2*time.Minute), hold)
	// Warn turning critical keeps its clock.
	state, changed = advanceState(state, MonitorCritical, nil, start.Add(6*time.Minute), hold)
	if changed {
		t.Fatalf("fired early: %+v", state)
	}
	state, changed = advanceState(state, MonitorCritical, nil, start.Add(7*time.Minute), hold)
	if !changed || state.Status != MonitorCritical || state.Pending != "" {
		t.Fatalf("did not fire: %+v", state)
	}
}

func TestAdvanceStateNoDataWaitsAtLeastFiveMinutes(t *testing.T) {
	start := time.Date(2026, 11, 2, 9, 0, 0, 0, time.UTC)
	state := MonitorState{Group: "a", Status: MonitorOK, Since: start}
	state, _ = advanceState(state, MonitorNoData, nil, start, 0)
	if state.Status != MonitorOK {
		t.Fatalf("no data counted at once: %+v", state)
	}
	state, changed := advanceState(state, MonitorNoData, nil, start.Add(5*time.Minute), 0)
	if !changed || state.Status != MonitorNoData {
		t.Fatalf("no data never counted: %+v", state)
	}
}

func TestApplyReadings(t *testing.T) {
	now := time.Date(2026, 11, 2, 9, 0, 0, 0, time.UTC)
	m := monitorFor(floatPtr(5), 10, 0)
	service, _ := monitorTemplate("service_error_rate")
	host, _ := monitorTemplate("host_cpu")

	next, events, _ := applyReadings(m, service, nil, []MonitorReading{{Group: "a", Value: 50}, {Group: "b", Value: 1}}, now)
	if len(next) != 2 || len(events) != 1 || events[0].Group != "a" || events[0].To != MonitorCritical || events[0].From != MonitorOK {
		t.Fatalf("first pass: %+v %+v", next, events)
	}

	// A service with no traffic recovers; a silent host does not.
	bad := []MonitorState{{Group: "a", Status: MonitorCritical, Since: now.Add(-time.Hour), SeenAt: now.Add(-time.Minute)}}
	_, events, _ = applyReadings(m, service, bad, nil, now)
	if len(events) != 1 || events[0].To != MonitorOK {
		t.Fatalf("quiet service: %+v", events)
	}
	next, events, _ = applyReadings(m, host, bad, nil, now)
	if len(events) != 0 || next[0].Pending != MonitorNoData {
		t.Fatalf("silent host: %+v %+v", next, events)
	}

	old := []MonitorState{
		{Group: "gone", Status: MonitorNoData, Since: now.Add(-25 * time.Hour), SeenAt: now},
	}
	_, _, forgotten := applyReadings(m, host, old, nil, now)
	if len(forgotten) != 1 || forgotten[0] != "gone" {
		t.Fatalf("not forgotten: %v", forgotten)
	}
	idle := []MonitorState{{Group: "idle", Status: MonitorOK, Since: now.Add(-48 * time.Hour), SeenAt: now.Add(-25 * time.Hour)}}
	_, _, forgotten = applyReadings(m, service, idle, nil, now)
	if len(forgotten) != 1 {
		t.Fatalf("idle not forgotten: %v", forgotten)
	}
}

type recordingQuerier struct {
	stubMonitorQuerier
	expr string
}

type stubMonitorQuerier struct{}

func (stubMonitorQuerier) QueryRange(context.Context, string, time.Time, time.Time, time.Duration) ([]Series, error) {
	return nil, nil
}

func (q *recordingQuerier) Query(_ context.Context, expr string, _ time.Time) ([]Sample, error) {
	q.expr = expr
	return []Sample{
		{Labels: map[string]string{"namespace": "n", "pod": "p"}, Value: 2},
		{Labels: map[string]string{}, Value: 9},
	}, nil
}

// Every template stays inside its workspace: that is the isolation boundary.
func TestMonitorTemplatesStayInTheirWorkspace(t *testing.T) {
	w := Workspace{Cluster: "c1", Project: "p1"}
	for _, tpl := range MonitorTemplates {
		if tpl.expr == nil {
			continue // evaluated in Go; see TestFaultyDeploymentMonitor
		}
		if IsAzureMonitorTemplate(tpl.Key) {
			continue // bounded by the checked resources instead; see TestAzureMonitorTemplatesStayInTheirResources
		}
		expr := tpl.expr(w, Monitor{Service: "svc", Pattern: `a"b`})
		if !strings.Contains(expr, `"c1"`) {
			t.Errorf("%s does not name the cluster: %s", tpl.Key, expr)
		}
		if !strings.Contains(expr, `"p1"`) {
			t.Errorf("%s does not name the project: %s", tpl.Key, expr)
		}
		if tpl.Pattern && !strings.Contains(expr, `|= "a\"b"`) {
			t.Errorf("%s does not quote the text: %s", tpl.Key, expr)
		}
	}
}

func TestEvaluateMonitorGroups(t *testing.T) {
	q := &recordingQuerier{}
	readings, err := NewService(q).EvaluateMonitor(context.Background(), Workspace{Cluster: "c", Project: "p"}, Monitor{Template: "pod_restarts"})
	if err != nil {
		t.Fatal(err)
	}
	if len(readings) != 1 || readings[0].Group != "n/p" || readings[0].Value != 2 {
		t.Fatalf("readings: %+v", readings)
	}
	if !strings.Contains(q.expr, "[15m]") {
		t.Fatalf("restart window: %s", q.expr)
	}
}

// The agent sends pg_stat_activity_count twice over (totals per database and state, and the same
// sessions per user/application/wait): connections are counted from the totals only.
func TestPostgresConnectionsCountEachSessionOnce(t *testing.T) {
	w := Workspace{Cluster: "c1", Project: "p1"}
	for _, tpl := range MonitorTemplates {
		if tpl.Key != "pg_connections_used" {
			continue
		}
		expr := tpl.expr(w, Monitor{})
		if !strings.Contains(expr, `pg_stat_activity_count{cluster="c1",project="p1",backend_type=""}`) {
			t.Fatalf("connections not from the totals: %s", expr)
		}
		return
	}
	t.Fatal("pg_connections_used is gone")
}
