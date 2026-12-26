package artemis

import (
	"context"
	"errors"
	"testing"
	"time"
)

func silenceTime(t *testing.T, text string) time.Time {
	t.Helper()
	v, err := time.Parse(time.RFC3339, text)
	if err != nil {
		t.Fatal(err)
	}
	return v
}

func TestWhenASilenceIsActive(t *testing.T) {
	start, end := silenceTime(t, "2026-12-26T01:00:00Z"), silenceTime(t, "2026-12-26T03:00:00Z")
	once := Silence{StartsAt: &start, EndsAt: &end}
	// Every night in Jakarta (UTC+7), over midnight: 15:00 to 00:00 UTC.
	nights := Silence{Repeats: true, Timezone: "Asia/Jakarta", Days: []int{0, 1, 2, 3, 4, 5, 6}, From: "22:00", To: "07:00"}
	// Fridays only, into Saturday.
	friday := Silence{Repeats: true, Timezone: "Asia/Jakarta", Days: []int{5}, From: "22:00", To: "07:00"}
	allDay := Silence{Repeats: true, Timezone: "UTC", Days: []int{6}, From: "00:00", To: "00:00"}
	// New York goes from UTC-4 to UTC-5 on 2026-11-01.
	newYork := Silence{Repeats: true, Timezone: "America/New_York", Days: []int{0, 1, 2, 3, 4, 5, 6}, From: "22:00", To: "23:00"}
	lastDay := silenceTime(t, "2026-12-26T16:00:00Z")
	limited := nights
	limited.EndsAt = &lastDay
	cases := []struct {
		name   string
		s      Silence
		now    string
		active bool
		edge   string // until when active, else the next start; "" for never
	}{
		{"before a window", once, "2026-12-26T00:59:59Z", false, "2026-12-26T01:00:00Z"},
		{"its first moment", once, "2026-12-26T01:00:00Z", true, "2026-12-26T03:00:00Z"},
		{"its end is outside", once, "2026-12-26T03:00:00Z", false, ""},
		{"evening", nights, "2026-12-26T15:30:00Z", true, "2026-12-27T00:00:00Z"},
		{"after midnight, still the evening before's", nights, "2026-12-26T18:30:00Z", true, "2026-12-27T00:00:00Z"},
		{"daytime", nights, "2026-12-26T05:00:00Z", false, "2026-12-26T15:00:00Z"},
		{"Friday night", friday, "2026-12-25T16:00:00Z", true, "2026-12-26T00:00:00Z"},
		{"Saturday night", friday, "2026-12-26T16:00:00Z", false, "2027-01-01T15:00:00Z"},
		{"the whole of Saturday", allDay, "2026-12-26T23:59:00Z", true, "2026-12-27T00:00:00Z"},
		{"summer time", newYork, "2026-10-31T02:30:00Z", true, "2026-10-31T03:00:00Z"},
		{"winter time", newYork, "2026-11-02T02:30:00Z", false, "2026-11-02T03:00:00Z"},
		{"cut at its last day", limited, "2026-12-26T15:30:00Z", true, "2026-12-26T16:00:00Z"},
		{"past its last day", limited, "2026-12-27T15:30:00Z", false, ""},
	}
	for _, c := range cases {
		active, until, next := c.s.At(silenceTime(t, c.now))
		edge := next
		if active {
			edge = until
		}
		got := ""
		if edge != nil {
			got = edge.UTC().Format(time.RFC3339)
		}
		if active != c.active || got != c.edge {
			t.Errorf("%s: active %v, %q; want %v, %q", c.name, active, got, c.active, c.edge)
		}
	}
}

func TestWhatASilenceCovers(t *testing.T) {
	errorsOf := Monitor{ID: 7}
	orders := map[string]string{"service_name": "orders-api", "span_name": "GET /a"}
	host := map[string]string{"node": "node-3"}
	cases := []struct {
		name   string
		s      Silence
		labels map[string]string
		want   bool
	}{
		{"everything", Silence{}, orders, true},
		{"its monitor", Silence{MonitorID: 7}, orders, true},
		{"another monitor", Silence{MonitorID: 8}, orders, false},
		{"its service", Silence{Service: "orders-*"}, orders, true},
		{"another service", Silence{Service: "orders"}, orders, false},
		{"a host's alert is no service's", Silence{Service: "*"}, host, false},
		{"its host", Silence{Host: "node-3"}, host, true},
		{"another host", Silence{Host: "node-4"}, host, false},
		{"both must match", Silence{Service: "orders-api", Host: "node-3"}, orders, false},
		{"a label", Silence{Labels: map[string]string{"namespace": "pay*"}}, map[string]string{"namespace": "payments", "pod": "x"}, true},
		{"a label it does not have", Silence{Labels: map[string]string{"namespace": "*"}}, orders, false},
	}
	for _, c := range cases {
		if got := c.s.covers(errorsOf, c.labels); got != c.want {
			t.Errorf("%s: %v", c.name, got)
		}
	}
	for _, c := range []struct {
		pattern, value string
		want           bool
	}{{"a*b*c", "a1b2c", true}, {"a*b*c", "acb", false}, {"ab*ba", "aba", false}, {"*", "", true}, {"*x", "x", true}, {"a.c", "abc", false}} {
		if matchesText(c.pattern, c.value) != c.want {
			t.Errorf("%q against %q: want %v", c.pattern, c.value, c.want)
		}
	}
}

func TestSilenceInputIsChecked(t *testing.T) {
	now := silenceTime(t, "2026-12-26T00:00:00Z")
	past, soon, later, far := now.Add(-time.Hour), now.Add(time.Hour), now.Add(2*time.Hour), now.Add(40*24*time.Hour)
	good := []Silence{
		{Name: "deploy", StartsAt: &soon, EndsAt: &later},
		{Name: "running already", StartsAt: &past, EndsAt: &later, Labels: map[string]string{"namespace": "shop"}},
		{Name: "nights", Repeats: true, Timezone: "Asia/Jakarta", Days: []int{1, 1, 0}, From: "22:00", To: "07:00"},
	}
	for _, s := range good {
		if _, err := s.Valid(now); err != nil {
			t.Errorf("%s: %v", s.Name, err)
		}
	}
	bad := []Silence{
		{StartsAt: &soon, EndsAt: &later},
		{Name: "no end", StartsAt: &soon},
		{Name: "backwards", StartsAt: &later, EndsAt: &soon},
		{Name: "over", StartsAt: &past, EndsAt: &past},
		{Name: "too long", StartsAt: &soon, EndsAt: &far},
		{Name: "label", StartsAt: &soon, EndsAt: &later, Labels: map[string]string{"colour": "red"}},
		{Name: "zone", Repeats: true, Timezone: "Mars/Base", Days: []int{1}, From: "22:00", To: "07:00"},
		{Name: "no zone", Repeats: true, Days: []int{1}, From: "22:00", To: "07:00"},
		{Name: "no days", Repeats: true, Timezone: "UTC", From: "22:00", To: "07:00"},
		{Name: "hours", Repeats: true, Timezone: "UTC", Days: []int{1}, From: "25:00", To: "07:00"},
	}
	for _, s := range bad {
		if _, err := s.Valid(now); !errors.Is(err, ErrInvalidSilence) {
			t.Errorf("%q passed: %v", s.Name, err)
		}
	}
}

func TestASilencedAlertIsRecordedAndNotSent(t *testing.T) {
	store := routedStore()
	store.enabled = true
	start, end := time.Now().Add(-time.Hour), time.Now().Add(time.Hour)
	store.silences = []Silence{{Name: "deploy", Service: "orders", StartsAt: &start, EndsAt: &end}}
	n := newTestNotifier(store, "true", nil)
	event := notifyTestEvent(MonitorCritical)
	event.Labels = map[string]string{"service_name": "orders"}
	other := notifyTestEvent(MonitorCritical)
	other.Group, other.Labels = "billing", map[string]string{"service_name": "billing"}
	n.OnEvents(context.Background(), notifyTestMonitor(), []MonitorEvent{event, other})
	if len(store.rows) != 2 || store.rows[0].Status != NotifySilenced || store.rows[0].LastError != "silenced by deploy" || store.rows[1].Status != NotifyPending {
		t.Fatalf("rows = %+v", store.rows)
	}
}
