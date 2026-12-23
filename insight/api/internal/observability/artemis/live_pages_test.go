package artemis

import (
	"context"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"os"
	"reflect"
	"regexp"
	"sort"
	"strings"
	"sync"
	"testing"
	"time"
)

// TestLivePageTimes says how long each page's read takes with nothing kept
// from before (a new Service per page), slowest first. It reports and never
// fails on a slow page. Set as TestLiveQueries, plus:
//
//	ARTEMIS_LIVE_CLUSTER, ARTEMIS_LIVE_PROJECT  the workspace
//	ARTEMIS_LIVE_RANGE                         1h when unset
//	ARTEMIS_LIVE_ONLY                          a regexp of page names
//
// Every reader of (workspace, range) or (workspace) is found by itself; pages
// of one thing are read for the busiest service, its first endpoint and the
// newest trace. "first" is when a page that answers in parts shows something.
// Below a page over 2 s, the requests it made that took over 1 s.
func TestLivePageTimes(t *testing.T) {
	base := strings.TrimRight(os.Getenv("ARTEMIS_LIVE_PROMETHEUS_URL"), "/")
	if base == "" || os.Getenv("ARTEMIS_LIVE_CLUSTER") == "" {
		t.Skip("ARTEMIS_LIVE_PROMETHEUS_URL or ARTEMIS_LIVE_CLUSTER not set")
	}
	withRollup(t)
	slow := &slowRequests{}
	client := &Client{base: liveRoute(t, base) + "/prometheus", http: &http.Client{Timeout: 60 * time.Second, Transport: slow}}
	w := Workspace{Cluster: os.Getenv("ARTEMIS_LIVE_CLUSTER"), Project: os.Getenv("ARTEMIS_LIVE_PROJECT")}
	key := os.Getenv("ARTEMIS_LIVE_RANGE")
	if key == "" {
		key = "1h"
	}
	r, ok := ParseRange(key)
	if !ok {
		t.Fatalf("range %q", key)
	}
	only := regexp.MustCompile(os.Getenv("ARTEMIS_LIVE_ONLY"))

	type page struct {
		name string
		read func(ctx context.Context, s *Service) error
	}
	pages := []page{}
	kind := reflect.TypeOf(&Service{})
	ctxType, errType := reflect.TypeOf((*context.Context)(nil)).Elem(), reflect.TypeOf((*error)(nil)).Elem()
	for i := 0; i < kind.NumMethod(); i++ {
		m := kind.Method(i)
		in, out := m.Type.NumIn(), m.Type.NumOut()
		if m.Type.IsVariadic() || out != 2 || m.Type.Out(1) != errType || in < 3 || in > 4 || m.Type.In(1) != ctxType || m.Type.In(2) != reflect.TypeOf(w) || in == 4 && m.Type.In(3) != reflect.TypeOf(r) {
			continue
		}
		pages = append(pages, page{m.Name, func(ctx context.Context, s *Service) error {
			args := []reflect.Value{reflect.ValueOf(s), reflect.ValueOf(ctx), reflect.ValueOf(w)}
			if in == 4 {
				args = append(args, reflect.ValueOf(r))
			}
			err, _ := m.Func.Call(args)[1].Interface().(error)
			return err
		}})
	}

	ctx := context.Background()
	seed := NewService(client)
	service, endpoint, trace, node := "", "", "", ""
	if o, err := seed.Overview(ctx, w, r); err == nil {
		best := -1.0
		for _, row := range o.Services {
			if row.RPS != nil && *row.RPS > best && row.Kind != KindJob {
				service, best = row.Name, *row.RPS
			}
		}
	}
	if d, err := seed.ServiceDetail(ctx, w, service, r); err == nil && len(d.Endpoints) > 0 {
		endpoint = d.Endpoints[0].Name
	}
	if l, err := seed.Traces(WithPartial(ctx), w, r, TraceFilter{}); err == nil && len(l.Traces) > 0 {
		trace = l.Traces[0].TraceID
	}
	if h, err := seed.Hosts(ctx, w, r); err == nil && len(h.Hosts) > 0 {
		node = h.Hosts[0].Node
	}
	t.Logf("service %q, endpoint %q, trace %q, node %q", service, endpoint, trace, node)
	add := func(name string, read func(ctx context.Context, s *Service) error) {
		pages = append(pages, page{name, read})
	}
	add("ServiceDetail", func(ctx context.Context, s *Service) error { _, err := s.ServiceDetail(ctx, w, service, r); return err })
	add("ServiceInsightsOf", func(ctx context.Context, s *Service) error {
		_, err := s.ServiceInsightsOf(ctx, w, service, r, ServiceFilter{}, nil)
		return err
	})
	add("ServiceLinksOf", func(ctx context.Context, s *Service) error {
		_, err := s.ServiceLinksOf(ctx, w, service, r)
		return err
	})
	add("ServiceCallsOf", func(ctx context.Context, s *Service) error {
		_, err := s.ServiceCallsOf(ctx, w, service, r)
		return err
	})
	add("EndpointWith", func(ctx context.Context, s *Service) error {
		_, err := s.EndpointWith(ctx, w, service, endpoint, r, "")
		return err
	})
	add("EndpointBreakdownOf", func(ctx context.Context, s *Service) error {
		_, err := s.EndpointBreakdownOf(ctx, w, service, endpoint, r)
		return err
	})
	add("Logs", func(ctx context.Context, s *Service) error { _, err := s.Logs(ctx, w, r, LogFilter{}); return err })
	add("Logs(service)", func(ctx context.Context, s *Service) error {
		_, err := s.Logs(ctx, w, r, LogFilter{Service: service})
		return err
	})
	add("Logs(text)", func(ctx context.Context, s *Service) error {
		_, err := s.Logs(ctx, w, r, LogFilter{Text: "timeout"})
		return err
	})
	add("LogFacetsOf", func(ctx context.Context, s *Service) error { _, err := s.LogFacetsOf(ctx, w, r, ""); return err })
	add("LogPatternsOf", func(ctx context.Context, s *Service) error {
		_, err := s.LogPatternsOf(ctx, w, r, LogFilter{})
		return err
	})
	add("LogAnalyticsOf", func(ctx context.Context, s *Service) error {
		_, err := s.LogAnalyticsOf(ctx, w, r, LogFilter{}, "service_name")
		return err
	})
	add("Traces", func(ctx context.Context, s *Service) error { _, err := s.Traces(ctx, w, r, TraceFilter{}); return err })
	add("Traces(errors)", func(ctx context.Context, s *Service) error {
		_, err := s.Traces(ctx, w, r, TraceFilter{ErrorsOnly: true})
		return err
	})
	add("Traces(service)", func(ctx context.Context, s *Service) error {
		_, err := s.Traces(ctx, w, r, TraceFilter{Service: service})
		return err
	})
	add("Spans", func(ctx context.Context, s *Service) error { _, err := s.Spans(ctx, w, r, TraceFilter{}); return err })
	add("TraceFlow", func(ctx context.Context, s *Service) error {
		_, err := s.TraceFlow(ctx, w, r, TraceFilter{})
		return err
	})
	add("TraceFacetsOf", func(ctx context.Context, s *Service) error { _, err := s.TraceFacetsOf(ctx, w, r, ""); return err })
	add("TraceFacetsOf(errors)", func(ctx context.Context, s *Service) error {
		_, err := s.TraceFacetsOf(ctx, w, r, "status:error")
		return err
	})
	add("TraceDetail", func(ctx context.Context, s *Service) error { _, err := s.TraceDetail(ctx, w, trace); return err })
	add("ConnectedTrace", func(ctx context.Context, s *Service) error { _, err := s.ConnectedTrace(ctx, w, trace, r); return err })
	add("HostDetailOf", func(ctx context.Context, s *Service) error { _, err := s.HostDetailOf(ctx, w, r, node); return err })
	add("Processes", func(ctx context.Context, s *Service) error { _, err := s.Processes(ctx, w, node); return err })
	add("RUMExplorerOf", func(ctx context.Context, s *Service) error {
		_, err := s.RUMExplorerOf(ctx, w, r, RumFilter{})
		return err
	})
	add("MobileOf", func(ctx context.Context, s *Service) error { _, err := s.MobileOf(ctx, w, r, RumFilter{}); return err })
	add("MobileIssuesOf", func(ctx context.Context, s *Service) error {
		_, err := s.MobileIssuesOf(ctx, w, r, RumFilter{})
		return err
	})
	add("WebReplayIndexOf", func(ctx context.Context, s *Service) error {
		_, err := s.WebReplayIndexOf(ctx, w, r, RumFilter{})
		return err
	})
	add("ScorecardsOf", func(ctx context.Context, s *Service) error { _, err := s.ScorecardsOf(ctx, w, nil); return err })

	type row struct {
		name         string
		first, whole time.Duration
		err          error
		slow         []string
	}
	rows := []row{}
	for _, p := range pages {
		if !only.MatchString(p.name) {
			continue
		}
		s := NewService(client)
		got := row{name: p.name}
		slow.take()
		began := time.Now()
		for {
			pctx, note := WithStaleNote(ctx)
			err := p.read(WithPartial(pctx), s)
			if got.first == 0 {
				got.first = time.Since(began)
			}
			if err != nil || !note.Pending() || time.Since(began) > time.Minute {
				got.err = err
				break
			}
			time.Sleep(250 * time.Millisecond)
		}
		got.whole = time.Since(began)
		got.slow = slow.take()
		rows = append(rows, got)
	}
	sort.Slice(rows, func(i, j int) bool { return rows[i].whole > rows[j].whole })
	for _, row := range rows {
		note := ""
		if row.err != nil {
			note = "  " + row.err.Error()
		}
		t.Logf("%-26s first %5.1fs whole %5.1fs%s", row.name, row.first.Seconds(), row.whole.Seconds(), note)
		if row.whole < 2*time.Second {
			continue
		}
		for _, line := range row.slow {
			t.Log("    " + line)
		}
	}
}

// slowRequests notes the requests that took over a second.
type slowRequests struct {
	mu    sync.Mutex
	lines []string
}

func (s *slowRequests) RoundTrip(r *http.Request) (*http.Response, error) {
	began := time.Now()
	query := r.URL.RawQuery
	if r.GetBody != nil {
		if body, err := r.GetBody(); err == nil {
			sent, _ := io.ReadAll(io.LimitReader(body, 1<<16))
			query += string(sent)
		}
	}
	res, err := http.DefaultTransport.RoundTrip(r)
	if took := time.Since(began); took > time.Second {
		values, _ := url.ParseQuery(query)
		asked := values.Get("query") + values.Get("q")
		if len(asked) > 400 {
			asked = asked[:400] + "…"
		}
		s.mu.Lock()
		s.lines = append(s.lines, fmt.Sprintf("%5.1fs %s %s", took.Seconds(), r.URL.Path, asked))
		s.mu.Unlock()
	}
	return res, err
}

func (s *slowRequests) take() []string {
	s.mu.Lock()
	defer s.mu.Unlock()
	lines := s.lines
	s.lines = nil
	sort.Sort(sort.Reverse(sort.StringSlice(lines)))
	return lines
}
