package artemis

import (
	"context"
	"errors"
	"fmt"
	"math"
	"strconv"
	"strings"
	"testing"
	"time"
)

func linkedParts() *slowParts {
	q := newSlowParts()
	q.instant = []rule{{contains: "traces_span_metrics_calls_total", samples: []Sample{{Labels: map[string]string{"service_name": "orders"}, Value: 2}}}}
	return q
}

// The operations come from stored traces, which take a week 8 s: what the
// service is connected to is given before them.
func TestServiceLinksComeBeforeTheOperations(t *testing.T) {
	shortPartials(t)
	q := linkedParts()
	q.held = []string{"span.db.operation.name"}
	s := NewService(q)
	r, _ := ParseRange("1h")
	ctx, note := WithStaleNote(WithPartial(context.Background()))
	part, err := s.ServiceLinksOf(ctx, demo, "orders", r)
	if err != nil || !note.Pending() || part.Service.Name != "orders" || !hasString(part.Pending, "operations") {
		t.Fatalf("part = %+v, pending %t, %v", part, note.Pending(), err)
	}
	close(q.gate)
	whole, err := s.ServiceLinksOf(context.Background(), demo, "orders", r)
	if err != nil || len(whole.Pending) != 0 || len(whole.Unavailable) != 0 || whole.Operations == nil {
		t.Fatalf("whole = %+v, %v", whole, err)
	}
	if !hasString(part.Pending, "operations") {
		t.Fatal("a published part changed afterwards")
	}
}

// Operations that could not be read are not shown as none.
func TestServiceLinksSayWhenTheOperationsCouldNotBeRead(t *testing.T) {
	q := linkedParts()
	q.fail = "span.db.operation.name"
	r, _ := ParseRange("1h")
	got, err := NewService(q).ServiceLinksOf(context.Background(), demo, "orders", r)
	if err != nil || !hasString(got.Unavailable, "operations") || len(got.Pending) != 0 {
		t.Fatalf("got = %+v, %v", got, err)
	}
}

// slowChart holds the chart of the range until let go.
type slowChart struct {
	fakeQuerier
	gate chan struct{}
}

func (f *slowChart) Query(ctx context.Context, expr string, at time.Time) ([]Sample, error) {
	if strings.Contains(expr, "http_status") {
		return []Sample{{Labels: map[string]string{"cluster": demo.Cluster, "namespace": "demo-a", "pod": "api-1", "http_status": "200"}, Value: 30}}, nil
	}
	return f.fakeQuerier.Query(ctx, expr, at)
}

func (f *slowChart) QueryRange(ctx context.Context, expr string, from, to time.Time, step time.Duration) ([]Series, error) {
	select {
	case <-f.gate:
	case <-ctx.Done():
		return nil, ctx.Err()
	}
	return []Series{{Labels: map[string]string{"cluster": demo.Cluster, "namespace": "demo-a", "pod": "api-1"}, Points: []Point{{T: from.Unix(), V: 30}}}}, nil
}

func TestUniversalServicesComeBeforeTheirChart(t *testing.T) {
	shortPartials(t)
	f := &slowChart{gate: make(chan struct{})}
	s := NewService(f)
	r, _ := ParseRange("7d")
	ctx, note := WithStaleNote(WithPartial(context.Background()))
	part, err := s.UniversalServicesOf(ctx, demo, r)
	if err != nil || !note.Pending() || len(part.Services) != 1 || len(part.Requests) != 0 || !hasString(part.Pending, "requests") {
		t.Fatalf("part = %+v, pending %t, %v", part, note.Pending(), err)
	}
	close(f.gate)
	whole, err := s.UniversalServicesOf(context.Background(), demo, r)
	if err != nil || len(whole.Services) != 1 || len(whole.Requests) != 1 || len(whole.Pending) != 0 {
		t.Fatalf("whole = %+v, %v", whole, err)
	}
	if len(part.Requests) != 0 || !hasString(part.Pending, "requests") {
		t.Fatal("a published part changed afterwards")
	}
}

// A week's columns are made of the service's hours, not of each endpoint's.
func TestHeatmapOfDaysReadsTheServicesHours(t *testing.T) {
	withRollup(t)
	for filter, want := range map[string]string{serviceLabel("orders"): serviceHours, `span_name="GET /a"`: hourlyRollup} {
		f := &rangeRecorder{}
		r, _ := ParseRange("7d")
		NewService(f).heatmapFor(context.Background(), demo, r, withMatchers([]string{filter}, latencyExclusions()))
		f.mu.Lock()
		for expr := range f.windows {
			if !strings.Contains(expr, "sum_over_time("+want+"{") {
				t.Errorf("%s: heatmap query = %s", filter, expr)
			}
		}
		if len(f.windows) != 1 {
			t.Errorf("%s: %d queries", filter, len(f.windows))
		}
		f.mu.Unlock()
	}
}

// slowRum holds the reads that take each browser event's line apart.
type slowRum struct {
	fakeLogsTraces
	gate chan struct{}
}

func (f *slowRum) LokiVector(ctx context.Context, q string, _ time.Time) ([]Sample, error) {
	if strings.Contains(q, "logfmt") {
		select {
		case <-f.gate:
		case <-ctx.Done():
			return nil, ctx.Err()
		}
		return []Sample{{Labels: map[string]string{"browser_name": "Chrome"}, Value: 3}}, nil
	}
	return []Sample{{Labels: map[string]string{"kind": "event"}, Value: 7}}, nil
}

func TestBrowserCountsComeBeforeWhatEachEventHolds(t *testing.T) {
	shortPartials(t)
	f := &slowRum{gate: make(chan struct{})}
	s := NewService(f)
	r, _ := ParseRange("30d")
	ctx, note := WithStaleNote(WithPartial(context.Background()))
	part, err := s.RUM(ctx, demo, r)
	if err != nil || !note.Pending() || len(part.Counts) != 1 || part.Counts[0].Count != 7 || len(part.Browsers) != 0 {
		t.Fatalf("part = %+v, pending %t, %v", part, note.Pending(), err)
	}
	for _, name := range []string{"apps", "failed", "pages", "sessions", "vitals"} {
		if !hasString(part.Pending, name) {
			t.Errorf("%s is not named as still being read: %v", name, part.Pending)
		}
	}
	close(f.gate)
	whole, err := s.RUM(context.Background(), demo, r)
	if err != nil || len(whole.Pending) != 0 || len(whole.Browsers) != 1 || whole.Browsers[0].Count != 3 {
		t.Fatalf("whole = %+v, %v", whole, err)
	}
	if len(part.Browsers) != 0 {
		t.Fatal("a published part changed afterwards")
	}
}

// busyDay has more events in its last day than the page lists.
type busyDay struct {
	fakeQuerier
	events int
}

func (f *busyDay) Query(ctx context.Context, expr string, at time.Time) ([]Sample, error) {
	if _, err := f.fakeQuerier.Query(ctx, expr, at); err != nil {
		return nil, err
	}
	if !strings.Contains(expr, dayEventSeen) || !strings.Contains(expr, `object_kind="Pod"`) {
		return nil, nil
	}
	out := make([]Sample, f.events)
	for i := range out {
		out[i] = Sample{Labels: map[string]string{"namespace": "demo-a", "object_kind": "Pod", "object_name": "api-" + strconv.Itoa(i), "reason": "BackOff", "type": "Warning"}, Value: float64(at.Add(-time.Minute).Unix())}
	}
	return out, nil
}

// A week of a busy cluster's events is read only where its last day does not
// fill the list.
func TestAWeekOfEventsIsReadOnlyWhenItsLastDayIsShort(t *testing.T) {
	withRollup(t)
	r, _ := ParseRange("7d")
	for events, wholeWeek := range map[int]bool{maxEvents: false, maxEvents - 1: true} {
		f := &busyDay{events: events}
		page, err := NewService(f).Events(context.Background(), demo, r)
		if err != nil || len(page.Events) != events {
			t.Fatalf("%d events: %d listed, %v", events, len(page.Events), err)
		}
		read := false
		f.mu.Lock()
		for _, expr := range f.asked {
			read = read || strings.Contains(expr, dayEventSeen) && strings.Contains(expr, "[168h]")
		}
		f.mu.Unlock()
		if read != wholeWeek {
			t.Errorf("%d events in the last day: read the week %t", events, read)
		}
	}
}

// slowCounts holds the counts of lines; the newest lines are quick.
type slowCounts struct {
	fakeLogsTraces
	gate chan struct{}
}

func (f *slowCounts) LokiVector(ctx context.Context, _ string, _ time.Time) ([]Sample, error) {
	select {
	case <-f.gate:
	case <-ctx.Done():
		return nil, ctx.Err()
	}
	return []Sample{{Labels: map[string]string{}, Value: 5}}, nil
}

func TestLogLinesComeBeforeTheirCount(t *testing.T) {
	shortPartials(t)
	now := time.Now()
	f := &slowCounts{gate: make(chan struct{})}
	f.streams = []LogStream{{Labels: map[string]string{"service_name": "api"}, Lines: []LogEntry{{Time: now.Add(-time.Minute), Line: "ready"}}}}
	s := NewService(f)
	r, _ := ParseRange("30d")
	ctx, note := WithStaleNote(WithPartial(context.Background()))
	part, err := s.Logs(ctx, demo, r, LogFilter{})
	if err != nil || !note.Pending() || len(part.Lines) != 1 || !hasString(part.Pending, "volume") || part.VolumePartial {
		t.Fatalf("part = %+v, pending %t, %v", part, note.Pending(), err)
	}
	close(f.gate)
	whole, err := s.Logs(context.Background(), demo, r, LogFilter{})
	if err != nil || len(whole.Lines) != 1 || len(whole.Pending) != 0 || whole.VolumePartial {
		t.Fatalf("whole = %+v, %v", whole, err)
	}
}

// refusedChart refuses the range reads, as the store does a month at once.
type refusedChart struct{ fakeQuerier }

func (f *refusedChart) QueryRange(context.Context, string, time.Time, time.Time, time.Duration) ([]Series, error) {
	return nil, ErrUnavailable
}

func TestNetworkServicesStandWithoutTheirChart(t *testing.T) {
	r, _ := ParseRange("30d")
	page, err := NewService(&refusedChart{}).UniversalServicesOf(context.Background(), demo, r)
	if err != nil || !hasString(page.Unavailable, "requests") || page.Requests == nil || page.Services == nil {
		t.Fatalf("page = %+v, %v", page, err)
	}
}

func TestHostsOfAChartAreReadOnce(t *testing.T) {
	r, _ := ParseRange("30d")
	f := &fakeQuerier{}
	NewService(f).Hosts(context.Background(), demo, r)
	f.mu.Lock()
	defer f.mu.Unlock()
	once, each := 0, 0
	for _, expr := range f.asked {
		if strings.Contains(expr, "artemis_pod_tags{cluster=") && strings.Contains(expr, "} @ end())") {
			once++
		} else if strings.Contains(expr, "artemis_pod_tags{cluster=") {
			each++
		}
	}
	if once < 2 || each == 0 {
		t.Fatalf("%d reads take the hosts once, %d at their own time", once, each)
	}
}

func TestChartsOfDaysReadTheirNamespacesAtBothEnds(t *testing.T) {
	expr := inNamespaces(demo, "sum by (cluster, namespace) (x)")
	once := namespacesOnce(expr)
	tags := fmt.Sprintf("artemis_pod_tags{cluster=%s,project=%s}", quote(demo.Cluster), quote(demo.Project))
	if want := "(" + tags + " @ end() or " + tags + " @ start())"; !strings.HasSuffix(once, want) {
		t.Fatalf("%s does not end in %s", once, want)
	}
	if pods := inPods(demo, "x"); namespacesOnce(pods) != pods {
		t.Fatal("the pods of a chart are read at each point: they come and go")
	}
}

func TestBurnOfDaysReadsHours(t *testing.T) {
	withRollup(t)
	if expr := sloErrorRatioFrom(demo, time.Hour, time.Hour); !strings.Contains(expr, "increase1h{") || strings.Contains(expr, callsMetric) {
		t.Errorf("a month's burn reads the raw counters: %s", expr)
	}
	if expr := sloErrorRatio(demo, time.Hour); strings.Contains(expr, "increase1h{") {
		t.Errorf("the burn of the last hour lags by an hour: %s", expr)
	}
}

// slowTraffic holds the charts of a page.
type slowTraffic struct {
	fakeQuerier
	gate chan struct{}
}

func (f *slowTraffic) QueryRange(ctx context.Context, _ string, _, _ time.Time, _ time.Duration) ([]Series, error) {
	select {
	case <-f.gate:
		return nil, nil
	case <-ctx.Done():
		return nil, ctx.Err()
	}
}

func TestNetworkNumbersComeBeforeTheCharts(t *testing.T) {
	shortPartials(t)
	f := &slowTraffic{gate: make(chan struct{})}
	s := NewService(f)
	r, _ := ParseRange("30d")
	ctx, note := WithStaleNote(WithPartial(context.Background()))
	part, err := s.Network(ctx, demo, r)
	if err != nil || !note.Pending() || !hasString(part.Pending, "traffic") || part.Receive == nil {
		t.Fatalf("part = %+v, pending %t, %v", part, note.Pending(), err)
	}
	close(f.gate)
	if whole, err := s.Network(context.Background(), demo, r); err != nil || len(whole.Pending) != 0 {
		t.Fatalf("whole = %+v, %v", whole, err)
	}
}

func TestWorkloadTablesComeBeforeTheCharts(t *testing.T) {
	shortPartials(t)
	f := &slowTraffic{gate: make(chan struct{})}
	s := NewService(f)
	r, _ := ParseRange("30d")
	ctx, note := WithStaleNote(WithPartial(context.Background()))
	part, err := s.Workloads(ctx, demo, r)
	if err != nil || !note.Pending() || !hasString(part.Pending, "charts") || part.PodCPU == nil || part.CPU == nil {
		t.Fatalf("part = %+v, pending %t, %v", part, note.Pending(), err)
	}
	if tables, err := s.workloadTables(context.Background(), demo, r); err != nil || len(tables.Pending) != 0 {
		t.Fatalf("the tables wait for the charts: %+v, %v", tables, err)
	}
	close(f.gate)
	if whole, err := s.Workloads(context.Background(), demo, r); err != nil || len(whole.Pending) != 0 {
		t.Fatalf("whole = %+v, %v", whole, err)
	}
}

// ownedHost answers that the workspace has the host, and holds its charts.
type ownedHost struct{ slowTraffic }

func (f *ownedHost) Query(_ context.Context, expr string, _ time.Time) ([]Sample, error) {
	if strings.Contains(expr, "node_boot_time_seconds") {
		return []Sample{{Labels: map[string]string{"node": "n1"}, Value: 1}}, nil
	}
	return nil, nil
}

func TestHostNumbersComeBeforeTheCharts(t *testing.T) {
	shortPartials(t)
	f := &ownedHost{slowTraffic{gate: make(chan struct{})}}
	s := NewService(f)
	r, _ := ParseRange("30d")
	ctx, note := WithStaleNote(WithPartial(context.Background()))
	part, err := s.HostDetailOf(ctx, demo, r, "n1")
	if err != nil || !note.Pending() || !hasString(part.Pending, "charts") || part.CPUModes == nil {
		t.Fatalf("part = %+v, pending %t, %v", part, note.Pending(), err)
	}
	close(f.gate)
	if whole, err := s.HostDetailOf(context.Background(), demo, r, "n1"); err != nil || len(whole.Pending) != 0 {
		t.Fatalf("whole = %+v, %v", whole, err)
	}
	if _, err := NewService(&fakeQuerier{}).HostDetailOf(context.Background(), demo, r, "n2"); !errors.Is(err, ErrNotFound) {
		t.Fatalf("a host of another workspace: %v", err)
	}
}

func TestAVersionOfDaysIsReadByTheHour(t *testing.T) {
	if got := figuresWindow(22*24*time.Hour + 6*time.Hour + 51*time.Minute + 1*time.Second); got != 22*24*time.Hour+6*time.Hour {
		t.Errorf("22 days and a part of an hour are read over %s", got)
	}
	if got := figuresWindow(47*time.Hour + time.Second); got != 47*time.Hour+time.Second {
		t.Errorf("two days are read over %s", got)
	}
}

func TestServicesOfAMonthComeFromTheHours(t *testing.T) {
	withRollup(t)
	month, _ := ParseRange("30d")
	if expr := servicesSeen(demo, month); !strings.Contains(expr, "increase1h{") || !strings.Contains(expr, callsMetric+"{") || strings.Contains(expr, "}[720h]) or last_over_time(artemis") || !strings.Contains(expr, "[2h]))") {
		t.Errorf("a month's services = %s", expr)
	}
	day, _ := ParseRange("24h")
	if expr := servicesSeen(demo, day); strings.Contains(expr, "increase1h") {
		t.Errorf("a day's services = %s", expr)
	}
}

func TestAVersionsRequestsAreCountedOverItsTime(t *testing.T) {
	f := &fakeQuerier{}
	if _, err := NewService(f).stat(context.Background(), demo, time.Now(), 20*time.Hour, nil, nil, nil); err != nil {
		t.Fatal(err)
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	counted := 0
	for _, expr := range f.asked {
		if strings.Contains(expr, "rate("+callsMetric) {
			t.Errorf("a pod's requests count for all of the version's time: %s", expr)
		}
		if strings.Contains(expr, "increase("+callsMetric) && strings.Contains(expr, "/ 72000)") {
			counted++
		}
	}
	if counted != 2 {
		t.Errorf("%d of 2 reads count requests over the window: %v", counted, f.asked)
	}
}

func TestPercentileLinesAreTheStoresOwn(t *testing.T) {
	r, _ := ParseRange("1h")
	b := NewService(&fakeQuerier{}).newBatch(context.Background(), r)
	bucket := func(service, le string, counts ...float64) Series {
		s := Series{Labels: map[string]string{"service_name": service, "le": le}}
		for i, v := range counts {
			s.Points = append(s.Points, Point{T: int64(i), V: v})
		}
		return s
	}
	// Step 0: 10 requests, half under 100 ms. Step 1: none. Step 2: a wider
	// bucket a hair below the narrower one, and the rest past the last edge.
	b.series[latencyBucketsPart] = []Series{
		bucket("orders", "+Inf", 10, 0, 100), bucket("orders", "0.2", 10, 0, 89.9), bucket("orders", "0.1", 5, 0, 90),
		bucket("jobs", "+Inf", 4), bucket("jobs", "1", 4),
	}
	lines := b.percentileLines("service_name")
	if len(lines) != 6 {
		t.Fatalf("%d lines, want each percentile of 2 services: %+v", len(lines), lines)
	}
	want := []NamedSeries{
		{Name: "p50", Points: []Point{{T: 0, V: 500}}},
		{Name: "p50", Points: []Point{{T: 0, V: 100}, {T: 2, V: 55.556}}},
		{Name: "p95", Points: []Point{{T: 0, V: 950}}},
		{Name: "p95", Points: []Point{{T: 0, V: 190}, {T: 2, V: 200}}},
	}
	for i, line := range want {
		if lines[i].Name != line.Name || len(lines[i].Points) != len(line.Points) {
			t.Fatalf("line %d = %+v, want %+v", i, lines[i], line)
		}
		for j, p := range line.Points {
			if got := lines[i].Points[j]; got.T != p.T || math.Abs(got.V-p.V) > 0.01 {
				t.Errorf("line %d point %d = %+v, want %+v", i, j, got, p)
			}
		}
	}
}

// The Linked panel needs the service's connections, not its whole page.
func TestServiceLinksDoNotWaitForTheServicePage(t *testing.T) {
	q := linkedParts()
	q.held = []string{"{status=error", "span_name, le"}
	defer close(q.gate)
	r, _ := ParseRange("1h")
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	got, err := NewService(q).ServiceLinksOf(ctx, demo, "orders", r)
	if err != nil || got.Service.Name != "orders" || got.Callers == nil || got.Dependencies == nil {
		t.Fatalf("got = %+v, %v", got, err)
	}
}

// The service page opens on its requests: its errors and latency wait for the
// noise and for heavier reads.
func TestAServicePageShowsItsRequestsBeforeItsErrorsAndLatency(t *testing.T) {
	shortPartials(t)
	r, _ := ParseRange("1h")
	for _, filter := range []ServiceFilter{{}, {Env: "prod"}} {
		q := &slowChart{gate: make(chan struct{})}
		q.instant = []rule{{contains: "group by (service_name", samples: []Sample{svcSample("orders", 1)}},
			{contains: "histogram_quantile(0.95, sum by (service_name, le)", samples: []Sample{svcSample("orders", 0.25)}}}
		charts := &heldLatency{slowChart: q}
		s := NewService(charts)
		short, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		ctx, note := WithStaleNote(WithPartial(short))
		part, err := s.ServiceDetailFor(ctx, demo, "orders", r, filter)
		if err != nil || !note.Pending() || len(part.Requests) != 1 || !hasString(part.Pending, servicePartCharts) || len(part.Latency) != 0 {
			t.Fatalf("%+v: part = %+v, pending %t, %v", filter, part, note.Pending(), err)
		}
		if filter.Env != "" && (part.Service.P95Ms != nil || part.Service.ErrorPct != nil) {
			t.Fatalf("figures of every environment shown for one: %+v", part.Service)
		}
		close(q.gate)
		whole, err := s.ServiceDetailFor(context.Background(), demo, "orders", r, filter)
		if err != nil || len(whole.Pending) != 0 || len(whole.Requests) != 1 || len(whole.Latency) != 3 || whole.Service.P95Ms == nil {
			t.Fatalf("%+v: whole = %+v, %v", filter, whole, err)
		}
		if len(part.Latency) != 0 || !hasString(part.Pending, servicePartCharts) {
			t.Fatal("a published part changed afterwards")
		}
	}
}

// heldLatency holds only the latency chart, and answers it with buckets.
type heldLatency struct{ *slowChart }

func (h *heldLatency) QueryRange(ctx context.Context, expr string, from, to time.Time, step time.Duration) ([]Series, error) {
	if !strings.Contains(expr, "sum by (service_name, le)") || !strings.Contains(expr, `service_name="orders"`) {
		return []Series{{Labels: map[string]string{"service_name": "orders"}, Points: []Point{{T: from.Unix(), V: 3}}}}, nil
	}
	select {
	case <-h.gate:
	case <-ctx.Done():
		return nil, ctx.Err()
	}
	at := []Point{{T: from.Unix(), V: 10}}
	return []Series{{Labels: map[string]string{"service_name": "orders", "le": "0.1"}, Points: at}, {Labels: map[string]string{"service_name": "orders", "le": "+Inf"}, Points: at}}, nil
}
