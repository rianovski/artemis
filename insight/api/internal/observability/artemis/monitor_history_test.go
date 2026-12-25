package artemis

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"testing"
)

func TestMonitorHistoryKeepsTheHighestGroups(t *testing.T) {
	f := &fakeQuerier{}
	lines := []Series{{Labels: map[string]string{"service_name": "idle"}, Points: []Point{{T: 1, V: math.NaN()}}}}
	for i := 0; i < 10; i++ {
		lines = append(lines, Series{Labels: map[string]string{"service_name": fmt.Sprintf("s%d", i)},
			Points: []Point{{T: 1, V: float64(i)}, {T: 2, V: math.NaN()}, {T: 3, V: 0}}})
	}
	f.ranges = []rule{{contains: "", series: lines}}
	r, _ := ParseRange("24h")
	got, err := NewService(f).MonitorHistoryOf(context.Background(), demo, r, Monitor{Template: "service_error_rate"})
	if err != nil {
		t.Fatal(err)
	}
	if !got.Drawable || got.Groups != 10 || len(got.Series) != monitorHistoryLines || got.StepSeconds != 900 {
		t.Fatalf("history: %+v", got)
	}
	if got.Series[0].Name != "s9" || len(got.Series[0].Points) != 2 {
		t.Fatalf("highest first, without the readings that are none: %+v", got.Series[0])
	}
	if _, err := json.Marshal(got); err != nil {
		t.Fatal(err)
	}
}

func TestMonitorHistoryRefusesWhatAMonitorWould(t *testing.T) {
	s, r := NewService(&fakeQuerier{}), Ranges[1]
	for _, m := range []Monitor{{Template: "nope"}, {Template: "log_pattern"}, {Template: "host_cpu", Service: "x"}, {Template: "azure_cpu"}} {
		if _, err := s.MonitorHistoryOf(context.Background(), demo, r, m); !errors.Is(err, ErrInvalidMonitor) {
			t.Errorf("%+v: %v", m, err)
		}
	}
	got, err := s.MonitorHistoryOf(context.Background(), demo, r, Monitor{Template: "faulty_deployment"})
	if err != nil || got.Drawable {
		t.Fatalf("a template of several queries has no history: %+v, %v", got, err)
	}
}
