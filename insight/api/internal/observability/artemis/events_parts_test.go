package artemis

import (
	"context"
	"strings"
	"testing"
	"time"
)

// slowDay holds the reads over a day of baselines until let go.
type slowDay struct {
	fakeQuerier
	gate chan struct{}
}

func (f *slowDay) Query(ctx context.Context, expr string, at time.Time) ([]Sample, error) {
	if strings.Contains(expr, "[12h:5m]") {
		select {
		case <-f.gate:
		case <-ctx.Done():
			return nil, ctx.Err()
		}
	}
	if strings.Contains(expr, "kube_pod_container_status_last_terminated_timestamp") {
		return []Sample{{Labels: map[string]string{"namespace": "demo-a", "pod": "api-1", "container": "api", "reason": "OOMKilled"}, Value: float64(at.Add(-time.Minute).Unix())}}, nil
	}
	return f.fakeQuerier.Query(ctx, expr, at)
}

// The anomalies' baselines take longest: what happened to the pods is given
// before them, and a caller that takes no parts still gets the whole stream.
func TestEventsComeBeforeTheAnomalies(t *testing.T) {
	shortPartials(t)
	f := &slowDay{gate: make(chan struct{})}
	s := NewService(f)
	r, _ := ParseRange("1h")
	waitFor(t, "the pods' events", func() bool {
		part, err := s.Events(WithPartial(context.Background()), demo, r)
		if err != nil {
			t.Fatal(err)
		}
		return len(part.Events) == 1 && part.Events[0].Kind == "terminated" && part.Events[0].Severity == "bad"
	})
	whole := make(chan *Events, 1)
	go func() {
		page, err := s.Events(context.Background(), demo, r)
		if err != nil {
			t.Error(err)
		}
		whole <- page
	}()
	select {
	case <-whole:
		t.Fatal("a caller that takes no parts was given one")
	case <-time.After(50 * time.Millisecond):
	}
	close(f.gate)
	if page := <-whole; page == nil || len(page.Events) != 1 {
		t.Fatalf("whole = %+v", page)
	}
}
