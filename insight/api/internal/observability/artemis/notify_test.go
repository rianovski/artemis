package artemis

import (
	"context"
	"database/sql"
	"database/sql/driver"
	"fmt"
	"io"
	"net/http"
	"strings"
	"sync"
	"testing"
	"time"
)

type fakeNotifyStore struct {
	mu         sync.Mutex
	enabled    bool
	unreadable bool
	teams      []string
	routes     []NotifyRoute
	rows       []NotifyOutboxRow
	channels   []NotifyChannel
	secrets    map[int64]NotifySecret
	silences   []Silence
}

func (f *fakeNotifyStore) NotifySettings(context.Context) (NotifySettings, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	if f.unreadable {
		return NotifySettings{Enabled: true}, fmt.Errorf("database unavailable")
	}
	return NotifySettings{Enabled: f.enabled}, nil
}

func (f *fakeNotifyStore) WorkspaceTeams(context.Context, Workspace) ([]string, error) {
	return f.teams, nil
}

func (f *fakeNotifyStore) NotifyRoutes(context.Context) ([]NotifyRoute, error) { return f.routes, nil }

func (f *fakeNotifyStore) Silences(context.Context, Workspace) ([]Silence, error) {
	return f.silences, nil
}
func (f *fakeNotifyStore) SilencedStillFiring(context.Context, time.Time) (map[int64][]MonitorEvent, []Monitor, error) {
	return nil, nil, nil
}
func (f *fakeNotifyStore) UnheardAlerts(context.Context, int64, string) (map[string]bool, error) {
	return nil, nil
}
func (f *fakeNotifyStore) PruneSilences(context.Context, time.Time) error { return nil }

func (f *fakeNotifyStore) NotifyChannels(context.Context) ([]NotifyChannel, error) {
	return f.channels, nil
}

func (f *fakeNotifyStore) NotifyChannelSecret(_ context.Context, id int64) (NotifyChannel, NotifySecret, error) {
	for _, c := range f.channels {
		if c.ID == id {
			return c, f.secrets[id], nil
		}
	}
	return NotifyChannel{}, NotifySecret{}, ErrNotifyChannelNotFound
}

func (f *fakeNotifyStore) EnqueueNotifications(_ context.Context, rows []NotifyOutboxRow, _ time.Time) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	for _, r := range rows {
		r.ID = int64(len(f.rows) + 1)
		if r.Status != NotifyPending && r.Status != NotifySilenced {
			r.Status = NotifyHeld
		}
		f.rows = append(f.rows, r)
	}
	return nil
}

func (f *fakeNotifyStore) ClaimPendingNotifications(_ context.Context, _ time.Time, limit int) ([]NotifyOutboxRow, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	var out []NotifyOutboxRow
	for _, r := range f.rows {
		if r.Status == NotifyPending && r.Attempts < notifyMaxAttempts && len(out) < limit {
			out = append(out, r)
		}
	}
	return out, nil
}

func (f *fakeNotifyStore) FinishNotification(_ context.Context, id int64, sent bool, _ string) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	for i := range f.rows {
		if f.rows[i].ID != id || f.rows[i].Status != NotifyPending {
			continue
		}
		f.rows[i].Attempts++
		switch {
		case sent:
			f.rows[i].Status = NotifySent
		case f.rows[i].Attempts >= notifyMaxAttempts:
			f.rows[i].Status = NotifyFailed
		}
	}
	return nil
}

func (f *fakeNotifyStore) ExpirePendingNotifications(context.Context, time.Time) error { return nil }
func (f *fakeNotifyStore) PruneNotifications(context.Context, time.Time) error         { return nil }

func (f *fakeNotifyStore) statuses() map[string]int {
	f.mu.Lock()
	defer f.mu.Unlock()
	out := map[string]int{}
	for _, r := range f.rows {
		out[r.Status]++
	}
	return out
}

type countingTransport struct {
	mu       sync.Mutex
	requests int
	bodies   []string
}

func (c *countingTransport) RoundTrip(r *http.Request) (*http.Response, error) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.requests++
	body, _ := io.ReadAll(r.Body)
	c.bodies = append(c.bodies, string(body))
	return &http.Response{StatusCode: 200, Body: io.NopCloser(strings.NewReader("ok")), Header: http.Header{}, Request: r}, nil
}

type forbiddenTransport struct{ t *testing.T }

func (f forbiddenTransport) RoundTrip(r *http.Request) (*http.Response, error) {
	f.t.Errorf("a request left while a lock was closed: %s", r.URL)
	return nil, fmt.Errorf("forbidden")
}

func notifyTestMonitor() Monitor {
	return Monitor{ID: 7, Name: "Orders errors", Template: "service_error_rate", Warn: floatPtr(5), Critical: 10, Enabled: true,
		workspace: Workspace{Cluster: "k3s", Project: "platform"}}
}

func notifyTestEvent(to string) MonitorEvent {
	v := 12.5
	return MonitorEvent{MonitorID: 7, Monitor: "Orders errors", Group: "orders", From: MonitorOK, To: to, Value: &v, At: time.Date(2026, 11, 10, 9, 0, 0, 0, time.UTC)}
}

func newTestNotifier(store *fakeNotifyStore, env string, client *http.Client) *Notifier {
	return &Notifier{
		Store:   store,
		Env:     func(name string) string { return map[string]string{NotifyEnv: env}[name] },
		Webhook: func() string { return "https://n8n.example.test/webhook/observability-alerts" },
		Secret:  func() string { return "secret" },
		Client:  client,
	}
}

func routedStore() *fakeNotifyStore {
	return &fakeNotifyStore{teams: []string{"lab"}, routes: []NotifyRoute{{TeamID: "lab", ChatID: "19:chat@thread.v2"}}}
}

type switchState struct {
	name       string
	enabled    bool
	unreadable bool
}

var switchStates = []switchState{{"off", false, false}, {"on", true, false}, {"unreadable", false, true}}

func TestNothingIsSentUnlessBothLocksAreOpen(t *testing.T) {
	for _, sw := range switchStates {
		for _, env := range []string{"", "false", "TRUE", "true ", "1", "yes", "true"} {
			name := fmt.Sprintf("switch %s, env %q", sw.name, env)
			open := sw.enabled && !sw.unreadable && env == "true"

			// A row that is already pending is still stopped by the sender itself.
			store := routedStore()
			store.enabled, store.unreadable = sw.enabled, sw.unreadable
			store.rows = []NotifyOutboxRow{
				{ID: 1, EventID: "e", Cluster: "k3s", Project: "platform", Team: "lab", Channel: NotifyGroup, Recipient: "19:chat@thread.v2", Severity: MonitorCritical, Title: "t", Body: "b", Status: NotifyPending},
				{ID: 2, EventID: "f", Cluster: "k3s", Project: "platform", Team: "lab", Channel: NotifyGroup, Recipient: "19:chat@thread.v2", Severity: MonitorWarn, Title: "t", Body: "b", Status: NotifyPending},
			}
			counter := &countingTransport{}
			client := &http.Client{Transport: counter}
			if !open {
				client = &http.Client{Transport: forbiddenTransport{t}}
			}
			newTestNotifier(store, env, client).Drain(context.Background())
			if open && counter.requests != 2 {
				t.Errorf("%s: %d requests, want 2", name, counter.requests)
			}
			if !open && store.statuses()[NotifySent] != 0 {
				t.Errorf("%s: a row was marked sent", name)
			}

			// And from a monitor change to the wire.
			store = routedStore()
			store.enabled, store.unreadable = sw.enabled, sw.unreadable
			counter = &countingTransport{}
			client = &http.Client{Transport: counter}
			if !open {
				client = &http.Client{Transport: forbiddenTransport{t}}
			}
			n := newTestNotifier(store, env, client)
			n.OnEvents(context.Background(), notifyTestMonitor(), []MonitorEvent{notifyTestEvent(MonitorCritical)})
			n.Drain(context.Background())
			got := store.statuses()
			if open && (counter.requests != 1 || got[NotifySent] != 1) {
				t.Errorf("%s: requests %d, statuses %v", name, counter.requests, got)
			}
			if !open && (got[NotifyHeld] != 1 || got[NotifyPending] != 0 || got[NotifySent] != 0) {
				t.Errorf("%s: statuses %v, want one held row", name, got)
			}
		}
	}
}

func TestEventsWhileOffAreHeldAndNeverSentLater(t *testing.T) {
	store := routedStore()
	counter := &countingTransport{}
	n := newTestNotifier(store, "true", &http.Client{Transport: counter})
	n.OnEvents(context.Background(), notifyTestMonitor(), []MonitorEvent{notifyTestEvent(MonitorCritical)})
	if got := store.statuses(); got[NotifyHeld] != 1 || len(store.rows) != 1 {
		t.Fatalf("with the switch off: %v", got)
	}

	store.enabled = true
	n.Drain(context.Background())
	n.Drain(context.Background())
	if counter.requests != 0 {
		t.Fatalf("turning the switch on sent %d held messages", counter.requests)
	}
	if got := store.statuses(); got[NotifyHeld] != 1 || got[NotifySent] != 0 {
		t.Fatalf("held rows changed: %v", got)
	}

	later := notifyTestEvent(MonitorWarn)
	later.Group = "billing"
	n.OnEvents(context.Background(), notifyTestMonitor(), []MonitorEvent{later})
	n.Drain(context.Background())
	if counter.requests != 1 || store.statuses()[NotifySent] != 1 || store.statuses()[NotifyHeld] != 1 {
		t.Fatalf("a new event: requests %d, %v", counter.requests, store.statuses())
	}
}

func TestEventsWhileTheServerLockIsClosedAreHeld(t *testing.T) {
	for _, env := range []string{"", "false", "TRUE", "true "} {
		store := routedStore()
		store.enabled = true
		n := newTestNotifier(store, env, &http.Client{Transport: forbiddenTransport{t}})
		n.OnEvents(context.Background(), notifyTestMonitor(), []MonitorEvent{notifyTestEvent(MonitorWarn)})
		if got := store.statuses(); got[NotifyHeld] != 1 || got[NotifyPending] != 0 {
			t.Errorf("env %q: %v", env, got)
		}
	}
}

func TestTheSwitchDefaultsToOff(t *testing.T) {
	if (NotifySettings{}).Enabled {
		t.Fatal("the zero value is on")
	}
	db := sql.OpenDB(emptyConnector{})
	t.Cleanup(func() { db.Close() })
	settings, err := NewSQLAdapter(db).NotifySettings(context.Background())
	if err != nil || settings.Enabled || settings.Revision != 0 {
		t.Fatalf("no row: %+v, %v", settings, err)
	}
	n := &Notifier{Store: NewSQLAdapter(db), Env: func(string) string { return "true" }}
	if n.unlocked(context.Background()) {
		t.Fatal("no row, yet unlocked")
	}
}

func TestAMessageNamesTheWorkspaceMonitorGroupValueAndThreshold(t *testing.T) {
	m := notifyTestMonitor()
	tpl, _ := monitorTemplate(m.Template)
	title, body := BuildNotification(m, tpl, notifyTestEvent(MonitorCritical), MonitorCritical)
	for _, want := range []string{"k3s/platform", "Orders errors", "Service error rate", "orders", "12.5%", "critical at 10.0%",
		"/observability?ws=k3s%2Fplatform&view=monitors"} {
		if !strings.Contains(body, want) {
			t.Errorf("body lacks %q:\n%s", want, body)
		}
	}
	if !strings.Contains(title, "Critical") || strings.Contains(title+body, "—") {
		t.Errorf("title = %q", title)
	}
}

func TestOnlyUsefulChangesAreAnnounced(t *testing.T) {
	cases := []struct{ from, to, want string }{
		{MonitorOK, MonitorWarn, MonitorWarn}, {MonitorOK, MonitorCritical, MonitorCritical}, {MonitorWarn, MonitorCritical, MonitorCritical},
		{MonitorCritical, MonitorWarn, ""}, {MonitorCritical, MonitorOK, "resolved"}, {MonitorWarn, MonitorOK, "resolved"},
		{MonitorOK, MonitorNoData, ""}, {MonitorNoData, MonitorOK, ""}, {MonitorNoData, MonitorWarn, MonitorWarn},
	}
	for _, c := range cases {
		if got := notifySeverity(MonitorEvent{From: c.from, To: c.to}); got != c.want {
			t.Errorf("%s to %s = %q, want %q", c.from, c.to, got, c.want)
		}
	}
}

func TestRoutesNeedAChatIdWithoutSpaces(t *testing.T) {
	good := NotifyRoute{TeamID: "lab", ChatID: "19:abc@thread.v2"}
	if err := good.Validate(); err != nil {
		t.Fatal(err)
	}
	for _, bad := range []NotifyRoute{{TeamID: "", ChatID: "x"}, {TeamID: "a,b", ChatID: "x"}, {TeamID: "a", ChatID: ""}, {TeamID: "a", ChatID: "19:a b"}, {TeamID: "a", ChatID: "19:a\nb"}} {
		if bad.Validate() == nil {
			t.Errorf("%+v passed", bad)
		}
	}
}

func TestACriticalAlertGoesOnlyToTheTeamsGroupChat(t *testing.T) {
	store := routedStore()
	store.enabled = true
	n := newTestNotifier(store, "true", &http.Client{Transport: &countingTransport{}})
	n.OnEvents(context.Background(), notifyTestMonitor(), []MonitorEvent{notifyTestEvent(MonitorCritical)})
	if len(store.rows) != 1 || store.rows[0].Channel != NotifyGroup || store.rows[0].Recipient != "19:chat@thread.v2" {
		t.Fatalf("rows = %+v", store.rows)
	}
}

type emptyConnector struct{}

func (emptyConnector) Connect(context.Context) (driver.Conn, error) { return emptyConn{}, nil }
func (emptyConnector) Driver() driver.Driver                        { return nil }

type emptyConn struct{}

func (emptyConn) Prepare(string) (driver.Stmt, error) { return nil, fmt.Errorf("unsupported") }
func (emptyConn) Close() error                        { return nil }
func (emptyConn) Begin() (driver.Tx, error)           { return nil, fmt.Errorf("unsupported") }
func (emptyConn) ExecContext(context.Context, string, []driver.NamedValue) (driver.Result, error) {
	return driver.ResultNoRows, nil
}
func (emptyConn) QueryContext(context.Context, string, []driver.NamedValue) (driver.Rows, error) {
	return emptyRows{}, nil
}

type emptyRows struct{}

func (emptyRows) Columns() []string {
	return []string{"enabled", "revision", "updated_by", "updated_at"}
}
func (emptyRows) Close() error              { return nil }
func (emptyRows) Next([]driver.Value) error { return io.EOF }
