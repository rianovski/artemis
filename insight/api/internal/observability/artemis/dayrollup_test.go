package artemis

import (
	"context"
	"strings"
	"sync"
	"testing"
	"time"
)

// exprReader answers nothing and keeps what it was asked.
type exprReader struct {
	mu    sync.Mutex
	exprs []string
}

func (q *exprReader) keep(expr string) {
	q.mu.Lock()
	defer q.mu.Unlock()
	q.exprs = append(q.exprs, expr)
}

func (q *exprReader) Query(_ context.Context, expr string, _ time.Time) ([]Sample, error) {
	q.keep(expr)
	return nil, nil
}

func (q *exprReader) QueryRange(_ context.Context, expr string, _, _ time.Time, _ time.Duration) ([]Series, error) {
	q.keep(expr)
	return nil, nil
}

func TestPagesOfDaysReadHourlyPoints(t *testing.T) {
	withRollup(t)
	week, _ := ParseRange("7d")
	day, _ := ParseRange("24h")
	ask := func(at time.Time, r Range, read func(*Service)) string {
		q := &exprReader{}
		s := NewService(q)
		s.now = func() time.Time { return at }
		read(s)
		if len(q.exprs) == 0 {
			t.Fatal("nothing asked")
		}
		return strings.Join(q.exprs, "\n")
	}
	ctx := context.Background()
	now := time.Date(2026, 12, 23, 5, 20, 0, 0, time.UTC)
	for name, page := range map[string]struct {
		read  func(*Service, Range)
		hours []string
		raw   string
	}{
		"events": {func(s *Service, r Range) { _, _ = s.eventsRead(ctx, demo, r) },
			[]string{dayEventSeen, dayEventCount, dayRestarts}, "unified_k8s_event_count"},
		"images": {func(s *Service, r Range) { _, _ = s.ImageVersions(ctx, demo, r) },
			[]string{dayImageFirst, dayImageLast, dayPodTags, dayPodOwner}, "artemis_container_image_info"},
		"kubernetes": {func(s *Service, r Range) { _, _ = s.Kubernetes(ctx, demo, r) },
			[]string{dayCPU, dayCPUPeak, dayMemoryPeak, dayOOM}, "container_memory_working_set_bytes"},
		"security": {func(s *Service, r Range) { _, _ = s.securityRead(ctx, demo, r) },
			[]string{dayTetragon}, "tetragon_events_total"},
	} {
		hourly := ask(now, week, func(s *Service) { page.read(s, week) })
		for _, metric := range page.hours {
			if !strings.Contains(hourly, metric) {
				t.Errorf("%s: a week does not read %s", name, metric)
			}
		}
		if at := strings.Index(hourly, page.raw); name != "security" && (at < 0 || !strings.Contains(hourly[at:], "[2h]")) {
			t.Errorf("%s: the present is not read raw", name)
		}
		for _, line := range strings.Split(hourly, "\n") {
			if strings.Contains(line, page.raw) && strings.Contains(line, "[168h]") && !strings.Contains(line, "offset") && !strings.Contains(line, "label_replace(") {
				t.Errorf("%s: a week still read raw: %s", name, line)
			}
		}
		short := ask(now, day, func(s *Service) { page.read(s, day) })
		for _, metric := range page.hours {
			if strings.Contains(short, metric) {
				t.Errorf("%s: a day reads %s", name, metric)
			}
		}
	}
}

// Just after the hour the last points are an hour old, just before it two
// minutes less than two: the raw tail reaches back to them either way.
func TestTheRawTailMeetsTheHourlyPoints(t *testing.T) {
	hour := time.Date(2026, 12, 30, 5, 0, 0, 0, time.UTC)
	for _, at := range []time.Time{hour, hour.Add(time.Minute), hour.Add(59 * time.Minute)} {
		if since := hourPassed(at); since < 2*time.Minute || since > dayTail || !at.Add(-since).Equal(hour.Add(-2*time.Minute)) {
			t.Errorf("at %s the points end %s ago", at.Format("15:04"), since)
		}
	}
}
