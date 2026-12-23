package artemis

import (
	"context"
	"errors"
	"fmt"
	"strings"
	"testing"
	"time"
)

// stitchTempo answers TempoSearch with every stored trace (the stitcher
// filters on the attributes itself) and TempoTrace by id.
type stitchTempo struct {
	fakeLogsTraces
	traces    map[string]*OTLPTrace
	searchErr error
	searches  []string
}

func (f *stitchTempo) TempoSearch(_ context.Context, q string, _, _ time.Time, limit int) ([]TraceSummary, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.searches = append(f.searches, q)
	if f.searchErr != nil {
		return nil, f.searchErr
	}
	ids := []string{}
	for id := range f.traces {
		ids = append(ids, id)
	}
	sortStrings(ids)
	// Like Tempo, a search for one kind reads back only traces holding it.
	want := ""
	switch {
	case strings.Contains(q, "(kind=server"):
		want = "SERVER"
	case strings.Contains(q, "(kind=client"):
		want = "CLIENT"
	}
	out := []TraceSummary{}
	for _, id := range ids {
		if want != "" && !traceHasKind(f.traces[id], want) {
			continue
		}
		if len(out) < limit {
			out = append(out, TraceSummary{TraceID: id})
		}
	}
	return out, nil
}

func traceHasKind(t *OTLPTrace, kind string) bool {
	for _, rs := range t.Trace.ResourceSpans {
		for _, ss := range rs.ScopeSpans {
			for _, sp := range ss.Spans {
				if strings.HasSuffix(sp.Kind, kind) {
					return true
				}
			}
		}
	}
	return false
}

func (f *stitchTempo) TempoTrace(_ context.Context, id string, _ TraceTime) (*OTLPTrace, error) {
	if t, ok := f.traces[id]; ok {
		return t, nil
	}
	return nil, ErrNotFound
}

func sortStrings(s []string) {
	for i := range s {
		for j := i + 1; j < len(s); j++ {
			if s[j] < s[i] {
				s[i], s[j] = s[j], s[i]
			}
		}
	}
}

const stitchT0 = int64(1_700_000_000) * 1_000_000_000

type spec struct {
	trace, id, parent, service, pod, kind string
	startMs, endMs                        int64
	name                                  string // "<kind> <id>" when empty
	attrs                                 map[string]string
}

func (f *stitchTempo) add(sp spec) {
	if f.traces == nil {
		f.traces = map[string]*OTLPTrace{}
	}
	t := f.traces[sp.trace]
	if t == nil {
		t = &OTLPTrace{}
		f.traces[sp.trace] = t
	}
	name := sp.name
	if name == "" {
		name = sp.kind + " " + sp.id
	}
	span := otlpSpan{SpanID: sp.id, ParentSpanID: sp.parent, Name: name, Kind: "SPAN_KIND_" + strings.ToUpper(sp.kind),
		StartTimeUnixNano: itoa(stitchT0 + sp.startMs*1_000_000), EndTimeUnixNano: itoa(stitchT0 + sp.endMs*1_000_000)}
	for k, v := range sp.attrs {
		span.Attributes = append(span.Attributes, attr(k, v))
	}
	rs := struct {
		Resource struct {
			Attributes []otlpAttribute `json:"attributes"`
		} `json:"resource"`
		ScopeSpans []struct {
			Spans []otlpSpan `json:"spans"`
		} `json:"scopeSpans"`
	}{}
	rs.Resource.Attributes = []otlpAttribute{attr("k8s.cluster.name", demo.Cluster), attr("artemis.project", demo.Project), attr("service.name", sp.service), attr("k8s.pod.name", sp.pod)}
	rs.ScopeSpans = append(rs.ScopeSpans, struct {
		Spans []otlpSpan `json:"spans"`
	}{Spans: []otlpSpan{span}})
	t.Trace.ResourceSpans = append(t.Trace.ResourceSpans, rs)
}

const rootTrace = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa1"

func trace(n int) string { return fmt.Sprintf("bbbbbbbbbbbbbbbbbbbbbbbbbbbbb%03d", n) }

func connect(t *testing.T, f *stitchTempo) *ConnectedTraceDetail {
	t.Helper()
	got, err := NewService(f).ConnectedTrace(context.Background(), demo, rootTrace, Live)
	if err != nil {
		t.Fatal(err)
	}
	return got
}

func confidenceOf(got *ConnectedTraceDetail, child string) string {
	for _, l := range got.Stitched.Links {
		if l.ChildSpan == child {
			return l.Confidence
		}
	}
	return ""
}

func spanByID(got *ConnectedTraceDetail, id string) *SpanRow {
	for i := range got.Spans {
		if got.Spans[i].ID == id {
			return &got.Spans[i]
		}
	}
	return nil
}

func threadRoot(f *stitchTempo) {
	f.add(spec{trace: rootTrace, id: "root", service: "orders", pod: "orders-1", kind: "server", startMs: 0, endMs: 1000, attrs: map[string]string{"thread.id": "7"}})
}

func TestThreadLinksClientSpansOfTheSameThread(t *testing.T) {
	f := &stitchTempo{}
	threadRoot(f)
	f.add(spec{trace: trace(1), id: "db1", service: "orders", pod: "orders-1", kind: "client", startMs: 100, endMs: 200, attrs: map[string]string{"thread.id": "7"}})
	f.add(spec{trace: trace(2), id: "db2", service: "orders", pod: "orders-1", kind: "client", startMs: 300, endMs: 400, attrs: map[string]string{"thread.id": "7"}})
	f.add(spec{trace: trace(3), id: "other", service: "orders", pod: "orders-1", kind: "client", startMs: 300, endMs: 400, attrs: map[string]string{"thread.id": "8"}})
	f.add(spec{trace: trace(4), id: "late", service: "orders", pod: "orders-1", kind: "client", startMs: 2000, endMs: 2100, attrs: map[string]string{"thread.id": "7"}})
	f.add(spec{trace: trace(5), id: "elsewhere", service: "orders", pod: "orders-2", kind: "client", startMs: 300, endMs: 400, attrs: map[string]string{"thread.id": "7"}})
	got := connect(t, f)
	if got.TraceID != "stitched:"+rootTrace || got.Stitched.SpansAdded != 2 || got.Stitched.Partial {
		t.Fatalf("trace %s stitched %+v", got.TraceID, got.Stitched)
	}
	for _, id := range []string{"db1", "db2"} {
		sp := spanByID(got, id)
		if sp == nil || sp.ParentID != "root" || sp.Depth != 1 || confidenceOf(got, id) != LinkThread {
			t.Fatalf("%s = %+v", id, sp)
		}
	}
	if sp := spanByID(got, "db2"); sp.Attributes[StitchOriginAttribute] != trace(2) {
		t.Fatalf("origin = %q", sp.Attributes[StitchOriginAttribute])
	}
	for _, id := range []string{"other", "late", "elsewhere"} {
		if spanByID(got, id) != nil {
			t.Errorf("%s was linked", id)
		}
	}
	if got.Spans[0].SelfMs >= got.Spans[0].DurationMs {
		t.Errorf("self time ignores the attached calls: %+v", got.Spans[0])
	}
	for _, q := range f.searches {
		if !strings.HasPrefix(q, `{ resource.k8s.cluster.name="shop-k3s" && resource.artemis.project="shop-platform" && `) {
			t.Errorf("search without the workspace: %s", q)
		}
	}
}

func TestThreadRefusedWhenAnotherRequestSharesTheThread(t *testing.T) {
	f := &stitchTempo{}
	threadRoot(f)
	f.add(spec{trace: trace(1), id: "db1", service: "orders", pod: "orders-1", kind: "client", startMs: 100, endMs: 200, attrs: map[string]string{"thread.id": "7"}})
	// The neighbour runs during the call too, so neither the thread nor the
	// pod-alone rule may claim it.
	f.add(spec{trace: trace(2), id: "neighbour", service: "orders", pod: "orders-1", kind: "server", startMs: 150, endMs: 1500, attrs: map[string]string{"thread.id": "7"}})
	got := connect(t, f)
	if got.Stitched.SpansAdded != 0 || got.TraceID != rootTrace || len(got.Spans) != 1 {
		t.Fatalf("an ambiguous thread was linked: %+v %s", got.Stitched, got.TraceID)
	}
}

func TestWakeupLinksCallsAnIOThreadMadeForTheRequest(t *testing.T) {
	f := &stitchTempo{}
	threadRoot(f)
	io := func(n int, id, pod, caller string, start int64) {
		f.add(spec{trace: trace(n), id: id, service: "orders", pod: pod, kind: "client", startMs: start, endMs: start + 5,
			attrs: map[string]string{"thread.id": "834", CallerThreadAttribute: caller}})
	}
	io(1, "redis1", "orders-1", "7", 100)
	io(2, "redis2", "orders-1", "7", 200)
	io(3, "for-another", "orders-1", "8", 300)
	io(4, "other-pod", "orders-2", "7", 300)
	io(5, "after", "orders-1", "7", 1500)
	f.add(spec{trace: trace(6), id: "own", service: "orders", pod: "orders-1", kind: "client", startMs: 400, endMs: 450, attrs: map[string]string{"thread.id": "7"}})
	got := connect(t, f)
	if got.Stitched.SpansAdded != 3 || got.Stitched.Partial {
		t.Fatalf("stitched %+v", got.Stitched)
	}
	for id, want := range map[string]string{"redis1": LinkWakeup, "redis2": LinkWakeup, "own": LinkThread} {
		if sp := spanByID(got, id); sp == nil || sp.ParentID != "root" || confidenceOf(got, id) != want {
			t.Fatalf("%s = %+v (%s)", id, sp, confidenceOf(got, id))
		}
	}
	for _, id := range []string{"for-another", "other-pod", "after"} {
		if spanByID(got, id) != nil {
			t.Errorf("%s was linked", id)
		}
	}
	if n := len(f.searches); n != 2 {
		t.Errorf("searches = %d, want servers and clients only", n)
	}
	if q := f.searches[1]; !strings.Contains(q, "(span.thread.id=7 || span.artemis.caller.thread.id=7)") {
		t.Errorf("client search = %s", q)
	}
}

func TestWakeupRefusedWhenAnotherRequestSharesTheThread(t *testing.T) {
	f := &stitchTempo{}
	threadRoot(f)
	f.add(spec{trace: trace(1), id: "redis1", service: "orders", pod: "orders-1", kind: "client", startMs: 100, endMs: 105,
		attrs: map[string]string{"thread.id": "834", CallerThreadAttribute: "7"}})
	f.add(spec{trace: trace(2), id: "neighbour", service: "orders", pod: "orders-1", kind: "server", startMs: 102, endMs: 1500, attrs: map[string]string{"thread.id": "7"}})
	if got := connect(t, f); got.Stitched.SpansAdded != 0 {
		t.Fatalf("linked across two requests: %+v", got.Stitched)
	}
}

func TestConnectionKeyJoinsServicesAndRecurses(t *testing.T) {
	f := &stitchTempo{}
	f.add(spec{trace: rootTrace, id: "root", service: "orders", pod: "orders-1", kind: "server", startMs: 0, endMs: 1000})
	f.add(spec{trace: rootTrace, id: "call", parent: "root", service: "orders", pod: "orders-1", kind: "client", startMs: 100, endMs: 600,
		attrs: map[string]string{"artemis.conn.key": "00000000000000aa", "network.peer.address": "10.1.2.3"}})
	f.add(spec{trace: trace(1), id: "inv", service: "inventory", pod: "inv-1", kind: "server", startMs: 150, endMs: 550,
		attrs: map[string]string{"artemis.conn.key": "00000000000000aa", "thread.id": "9"}})
	f.add(spec{trace: trace(2), id: "inv-db", service: "inventory", pod: "inv-1", kind: "client", startMs: 200, endMs: 300, attrs: map[string]string{"thread.id": "9"}})
	f.add(spec{trace: trace(3), id: "stale", service: "inventory", pod: "inv-1", kind: "server", startMs: 5000, endMs: 5400, attrs: map[string]string{"artemis.conn.key": "00000000000000aa"}})
	got := connect(t, f)
	if got.Stitched.SpansAdded != 2 || confidenceOf(got, "inv") != LinkConnection || confidenceOf(got, "inv-db") != LinkThread {
		t.Fatalf("stitched = %+v", got.Stitched)
	}
	if sp := spanByID(got, "inv"); sp.ParentID != "call" || sp.Depth != 2 {
		t.Fatalf("inv = %+v", sp)
	}
	if sp := spanByID(got, "inv-db"); sp.ParentID != "inv" || sp.Depth != 3 {
		t.Fatalf("inv-db = %+v", sp)
	}
	if spanByID(got, "stale") != nil {
		t.Error("a request on the same connection at another time was joined")
	}
	if got.DurationMs != 1000 {
		t.Errorf("duration = %v", got.DurationMs)
	}
}

func natFixture(peer string, candidates ...string) *stitchTempo {
	f := &stitchTempo{}
	f.add(spec{trace: rootTrace, id: "root", service: "orders", pod: "orders-1", kind: "server", startMs: 0, endMs: 1000})
	f.add(spec{trace: rootTrace, id: "call", parent: "root", service: "orders", pod: "orders-1", kind: "client", startMs: 100, endMs: 600,
		attrs: map[string]string{"artemis.conn.key": "00000000000000aa", "artemis.conn.key_alt": "00000000000000bb", "server.address": peer}})
	for i, service := range candidates {
		f.add(spec{trace: trace(i + 1), id: fmt.Sprintf("srv%d", i), service: service, pod: service + "-1", kind: "server", startMs: 150, endMs: 550,
			attrs: map[string]string{"artemis.conn.key": "00000000000000cc", "artemis.conn.key_alt": "00000000000000bb"}})
	}
	return f
}

func connectWithKnown(t *testing.T, f *stitchTempo, known ...string) *ConnectedTraceDetail {
	t.Helper()
	s := NewService(f)
	table := newPeerTable(demo)
	for _, k := range known {
		table.known[k] = true
	}
	s.cache["peers|"+demo.Key()] = cacheEntry{at: s.now(), value: table}
	got, err := s.ConnectedTrace(context.Background(), demo, rootTrace, Live)
	if err != nil {
		t.Fatal(err)
	}
	return got
}

func TestAlternateKeyNeedsThePeerToAgree(t *testing.T) {
	got := connectWithKnown(t, natFixture("inventory", "inventory"), "inventory")
	if confidenceOf(got, "srv0") != LinkConnectionNAT || got.Stitched.SpansAdded != 1 {
		t.Fatalf("stitched = %+v", got.Stitched)
	}
	// The client called billing, so inventory's span is somebody else's.
	got = connectWithKnown(t, natFixture("billing", "inventory"), "inventory", "billing")
	if got.Stitched.SpansAdded != 0 {
		t.Fatalf("a disagreeing peer was joined: %+v", got.Stitched)
	}
	// A Service called by its short name and port, as the agent writes
	// server.address and server.port ("temporal:7233").
	f := natFixture("inventory", "inventory")
	f.traces[rootTrace].Trace.ResourceSpans[1].ScopeSpans[0].Spans[0].Attributes = append(f.traces[rootTrace].Trace.ResourceSpans[1].ScopeSpans[0].Spans[0].Attributes, attr("server.port", "7233"))
	if got = connectWithKnown(t, f, "inventory"); confidenceOf(got, "srv0") != LinkConnectionNAT {
		t.Fatalf("a short Service name with a port was not joined: %+v", got.Stitched)
	}
	f = natFixture("billing", "inventory")
	f.traces[rootTrace].Trace.ResourceSpans[1].ScopeSpans[0].Spans[0].Attributes = append(f.traces[rootTrace].Trace.ResourceSpans[1].ScopeSpans[0].Spans[0].Attributes, attr("server.port", "7233"))
	if got = connectWithKnown(t, f, "inventory", "billing"); got.Stitched.SpansAdded != 0 {
		t.Fatalf("a disagreeing peer with a port was joined: %+v", got.Stitched)
	}
	// A peer that is a database cannot be a service.
	f = natFixture("pg.internal.example.com:5432", "inventory")
	if got = connectWithKnown(t, f, "inventory"); got.Stitched.SpansAdded != 0 {
		t.Fatalf("a non-service peer was joined: %+v", got.Stitched)
	}
}

func TestAlternateKeyRefusesTwoCandidates(t *testing.T) {
	got := connectWithKnown(t, natFixture("inventory", "inventory", "inventory"), "inventory")
	if got.Stitched.SpansAdded != 0 {
		t.Fatalf("two candidates were joined: %+v", got.Stitched)
	}
}

func TestCallerIsFoundAboveTheOpenedRoot(t *testing.T) {
	f := &stitchTempo{}
	f.add(spec{trace: rootTrace, id: "root", service: "inventory", pod: "inv-1", kind: "server", startMs: 100, endMs: 500,
		attrs: map[string]string{"artemis.conn.key": "00000000000000aa"}})
	f.add(spec{trace: trace(1), id: "caller", service: "orders", pod: "orders-1", kind: "client", startMs: 50, endMs: 600,
		attrs: map[string]string{"artemis.conn.key": "00000000000000aa"}})
	got := connect(t, f)
	if got.Stitched.SpansAdded != 1 || got.Spans[0].ID != "caller" || spanByID(got, "root").ParentID != "caller" || confidenceOf(got, "root") != LinkConnection {
		t.Fatalf("spans %+v stitched %+v", got.Spans, got.Stitched)
	}
	if got.RootPercentile != nil {
		t.Error("the opened root's percentile was kept for another root")
	}
}

func TestStitchingStopsAtDepthAndSize(t *testing.T) {
	// A chain of services, each called over its own connection.
	f := &stitchTempo{}
	f.add(spec{trace: rootTrace, id: "s0", service: "svc0", pod: "p0", kind: "server", startMs: 0, endMs: 1000})
	f.add(spec{trace: rootTrace, id: "c0", parent: "s0", service: "svc0", pod: "p0", kind: "client", startMs: 10, endMs: 990, attrs: map[string]string{"artemis.conn.key": "0000000000000000"}})
	for i := 1; i <= 8; i++ {
		f.add(spec{trace: trace(i), id: fmt.Sprintf("s%d", i), service: fmt.Sprintf("svc%d", i), pod: fmt.Sprintf("p%d", i), kind: "server", startMs: int64(10 + i), endMs: int64(990 - i),
			attrs: map[string]string{"artemis.conn.key": fmt.Sprintf("%016x", i-1), "thread.id": itoa(int64(i))}})
		f.add(spec{trace: trace(100 + i), id: fmt.Sprintf("c%d", i), service: fmt.Sprintf("svc%d", i), pod: fmt.Sprintf("p%d", i), kind: "client", startMs: int64(10 + i), endMs: int64(990 - i),
			attrs: map[string]string{"artemis.conn.key": fmt.Sprintf("%016x", i), "thread.id": itoa(int64(i))}})
	}
	// Each hop is a connection (s_i) then a thread link (c_i): four hops from
	// the opened trace reach c2 and no further.
	got := connect(t, f)
	for id, want := range map[string]bool{"s1": true, "c1": true, "s2": true, "c2": true, "s3": false, "c3": false} {
		if (spanByID(got, id) != nil) != want {
			t.Errorf("%s present = %v, want %v", id, !want, want)
		}
	}

	// Many calls on one thread stop at the size cap.
	big := &stitchTempo{}
	threadRoot(big)
	for i := 0; i < 70; i++ {
		big.add(spec{trace: trace(i), id: fmt.Sprintf("c%02d", i), service: "orders", pod: "orders-1", kind: "client", startMs: int64(10 + i), endMs: int64(11 + i), attrs: map[string]string{"thread.id": "7"}})
	}
	got = connect(t, big)
	if got.Stitched.SpansAdded != maxStitchSpans || !got.Stitched.Partial {
		t.Fatalf("size cap: added %d partial %v", got.Stitched.SpansAdded, got.Stitched.Partial)
	}
}

func TestTempoFailureReturnsTheOpenedTrace(t *testing.T) {
	f := &stitchTempo{searchErr: errors.New("tempo down")}
	threadRoot(f)
	got := connect(t, f)
	if !got.Stitched.Partial || got.Stitched.SpansAdded != 0 || got.TraceID != rootTrace || len(got.Spans) != 1 {
		t.Fatalf("got %+v %s", got.Stitched, got.TraceID)
	}
	if got.Stitched.Links == nil {
		t.Error("links must be an empty list, not null")
	}
	f.searchErr = nil
	if _, err := NewService(f).ConnectedTrace(context.Background(), demo, "../x", Live); !errors.Is(err, ErrNotFound) {
		t.Errorf("bad id = %v", err)
	}
}

func TestConnectedTraceIsCached(t *testing.T) {
	f := &stitchTempo{}
	threadRoot(f)
	s := NewService(f)
	for i := 0; i < 2; i++ {
		if _, err := s.ConnectedTrace(context.Background(), demo, rootTrace, Live); err != nil {
			t.Fatal(err)
		}
	}
	// One pass: servers and clients of the thread, then of the pod (the thread
	// linked nothing).
	if len(f.searches) != 4 {
		t.Fatalf("searches = %d", len(f.searches))
	}
}

func TestSearchesBoundCandidatesByDuration(t *testing.T) {
	if got := durationBound("<=", 500*int64(time.Millisecond)); got != " && span:duration <= 600ms" {
		t.Errorf("callee bound = %q", got)
	}
	if got := durationBound(">=", 500*int64(time.Millisecond)); got != " && span:duration >= 400ms" {
		t.Errorf("caller bound = %q", got)
	}
	if got := durationBound(">=", 80*int64(time.Millisecond)); got != "" {
		t.Errorf("a bound below zero = %q, want none", got)
	}
	f := natFixture("inventory", "inventory")
	connectWithKnown(t, f, "inventory")
	bounded := false
	for _, q := range f.searches {
		if strings.Contains(q, "artemis.conn.key") && strings.Contains(q, "span:duration <= 600ms") {
			bounded = true
		}
	}
	if !bounded {
		t.Fatalf("key searches carry no duration bound: %v", f.searches)
	}
}

func TestAFullKeySearchLinksNothing(t *testing.T) {
	// A pooled connection: more spans share the key than one search reads.
	f := natFixture("inventory")
	for i := 0; i < stitchSearchLimit; i++ {
		f.add(spec{trace: trace(i + 1), id: fmt.Sprintf("srv%d", i), service: "inventory", pod: "inventory-1", kind: "server", startMs: 150, endMs: 550,
			attrs: map[string]string{"artemis.conn.key": "00000000000000aa"}})
	}
	got := connectWithKnown(t, f, "inventory")
	if got.Stitched.SpansAdded != 0 || !got.Stitched.Partial {
		t.Fatalf("stitched = %+v, want nothing joined and partial", got.Stitched)
	}
}

// A Go service: the goroutine's calls run on other OS threads than the
// request was read on, so only the pod-alone rule can join them.
func goRoot(f *stitchTempo, endMs int64) {
	f.add(spec{trace: rootTrace, id: "root", service: "mfa", pod: "mfa-1", kind: "server", startMs: 0, endMs: endMs, attrs: map[string]string{"thread.id": "7980"}})
}

func TestInferredLinksCallsOfAPodServingOneRequest(t *testing.T) {
	f := &stitchTempo{}
	goRoot(f, 1000)
	f.add(spec{trace: trace(1), id: "pg", service: "mfa", pod: "mfa-1", kind: "client", startMs: 100, endMs: 150, attrs: map[string]string{"thread.id": "7996"}})
	f.add(spec{trace: trace(2), id: "gcs", service: "mfa", pod: "mfa-1", kind: "client", startMs: 200, endMs: 400, attrs: map[string]string{"thread.id": "8001"}})
	// Another request from 600 ms: the call it overlaps is not claimed.
	f.add(spec{trace: trace(3), id: "next", service: "mfa", pod: "mfa-1", kind: "server", startMs: 600, endMs: 1400, attrs: map[string]string{"thread.id": "7981"}})
	f.add(spec{trace: trace(4), id: "shared", service: "mfa", pod: "mfa-1", kind: "client", startMs: 650, endMs: 700, attrs: map[string]string{"thread.id": "8002"}})
	// Outside the request, or in another pod.
	f.add(spec{trace: trace(5), id: "edge", service: "mfa", pod: "mfa-1", kind: "client", startMs: 950, endMs: 1100, attrs: map[string]string{"thread.id": "7996"}})
	f.add(spec{trace: trace(6), id: "elsewhere", service: "mfa", pod: "mfa-2", kind: "client", startMs: 100, endMs: 150, attrs: map[string]string{"thread.id": "7996"}})
	got := connect(t, f)
	for _, id := range []string{"pg", "gcs"} {
		sp := spanByID(got, id)
		if sp == nil || sp.ParentID != "root" || confidenceOf(got, id) != LinkInferred {
			t.Fatalf("%s = %+v (%s)", id, sp, confidenceOf(got, id))
		}
	}
	for _, id := range []string{"shared", "edge", "elsewhere", "next"} {
		if spanByID(got, id) != nil {
			t.Errorf("%s was linked", id)
		}
	}
}

func TestInferredLeavesLongRequestsAlone(t *testing.T) {
	f := &stitchTempo{}
	goRoot(f, 9400) // a long poll: background calls fall inside it
	f.add(spec{trace: trace(1), id: "poll", service: "mfa", pod: "mfa-1", kind: "client", startMs: 100, endMs: 150, attrs: map[string]string{"thread.id": "7996"}})
	if got := connect(t, f); got.Stitched.SpansAdded != 0 {
		t.Fatalf("linked under a long request: %+v", got.Stitched)
	}
}

func TestInferredFollowsTheCallIntoTheNextService(t *testing.T) {
	f := &stitchTempo{}
	goRoot(f, 1000)
	f.add(spec{trace: trace(1), id: "call", service: "mfa", pod: "mfa-1", kind: "client", startMs: 100, endMs: 300,
		attrs: map[string]string{"thread.id": "8001", "artemis.conn.key": "00000000000000c1"}})
	f.add(spec{trace: trace(2), id: "callee", service: "security", pod: "security-1", kind: "server", startMs: 120, endMs: 280,
		attrs: map[string]string{"thread.id": "12", "artemis.conn.key": "00000000000000c1"}})
	got := connect(t, f)
	if confidenceOf(got, "call") != LinkInferred || confidenceOf(got, "callee") != LinkConnection {
		t.Fatalf("links = %+v", got.Stitched.Links)
	}
	if sp := spanByID(got, "callee"); sp == nil || sp.ParentID != "call" || sp.Depth != 2 {
		t.Fatalf("callee = %+v", sp)
	}
}

func TestInferredLinksNothingWhenTheServerSearchIsFull(t *testing.T) {
	f := &stitchTempo{}
	goRoot(f, 1000)
	f.add(spec{trace: trace(1), id: "pg", service: "mfa", pod: "mfa-1", kind: "client", startMs: 100, endMs: 150})
	for k := 0; k < stitchSearchLimit; k++ { // servers elsewhere fill the read
		f.add(spec{trace: trace(100 + k), id: fmt.Sprintf("s%d", k), service: "other", pod: "other-1", kind: "server", startMs: 0, endMs: 10})
	}
	got := connect(t, f)
	if got.Stitched.SpansAdded != 0 || !got.Stitched.Partial {
		t.Fatalf("stitched = %+v", got.Stitched)
	}
}
