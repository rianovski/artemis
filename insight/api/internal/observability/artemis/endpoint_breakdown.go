package artemis

import (
	"context"
	"fmt"
	"regexp"
	"sort"
	"strings"
	"sync"
	"time"
)

// Phase 16.1: where an endpoint's time goes, from connected requests.
//
// Every span the agent captures is its own trace, so TraceQL structural
// queries ({endpoint} >> {call}) find nothing. ConnectedTrace joins one
// request's calls on read; this joins a sample of the endpoint's recent
// requests and adds up, per downstream, how many calls a request makes and how
// much of its time they take. Calls are those the service makes itself while
// serving the request (a joined callee's own calls are its business), named
// without addresses: a joined callee by its service and endpoint, a database
// or queue by its system, anything else by peers.go's name.

const (
	// breakdownSamples is how many requests are joined: the slowest half and
	// the newest half of the last hour's, without repeats.
	breakdownSamples = 12
	// breakdownWorkers bounds the joins running at once.
	breakdownWorkers = 6
	// breakdownProbe requests are joined first; when none of them joins, the
	// runtime almost surely cannot be joined and the rest are not read.
	breakdownProbe   = 6
	breakdownTimeout = 25 * time.Second
	breakdownTTL     = 2 * time.Minute
	// RepeatedCallMin is how many identical calls in one request count as
	// repeated (N+1 when it is a database statement).
	RepeatedCallMin = 5
)

// BreakdownCall is one downstream over the joined requests that made calls.
type BreakdownCall struct {
	Name   string `json:"name"`
	Kind   string `json:"kind"` // service, database, queue, http
	System string `json:"system"`
	// PeerID and Peer name what was called as the service graph does
	// (peers.go): a service by its name, anything else without its address.
	PeerID string `json:"peer_id"`
	Peer   string `json:"peer"`
	// Requests is how many joined requests made this call at least once.
	Requests int `json:"requests"`
	// CallsPerRequest and TimePerRequestMs average over the joined requests
	// (including those that did not make this call).
	CallsPerRequest  float64 `json:"calls_per_request"`
	MedianMs         float64 `json:"median_ms"`
	TimePerRequestMs float64 `json:"time_per_request_ms"`
	// SharePct is TimePerRequestMs against the joined requests' mean
	// duration. Calls made in parallel each count fully.
	SharePct float64 `json:"share_pct"`
	// MaxPerRequest is the most such calls one request made.
	MaxPerRequest int `json:"max_per_request"`
	// Example is the trace id of a request that made it most, to open joined.
	Example string `json:"example"`
}

// RepeatedCall is a call one request made RepeatedCallMin times or more.
type RepeatedCall struct {
	Name   string `json:"name"`
	Kind   string `json:"kind"`
	System string `json:"system"`
	// Requests is how many joined requests repeated it.
	Requests int `json:"requests"`
	// MaxCalls and MaxTotalMs describe the worst request.
	MaxCalls   int     `json:"max_calls"`
	MaxTotalMs float64 `json:"max_total_ms"`
	Example    string  `json:"example"`
}

// RequestBreakdown is where an endpoint's joined sample requests spend time.
type RequestBreakdown struct {
	Workspace   Workspace `json:"workspace"`
	Service     string    `json:"service"`
	Endpoint    string    `json:"endpoint"`
	GeneratedAt time.Time `json:"generated_at"`
	From        time.Time `json:"from"`
	To          time.Time `json:"to"`
	// Sampled is how many requests were read, Joined how many of them had at
	// least one call joined under them. Averages cover the joined ones.
	Sampled int  `json:"sampled"`
	Joined  int  `json:"joined"`
	Partial bool `json:"partial"`
	// Pending says more of the sample is still being joined.
	Pending bool `json:"pending,omitempty"`
	// RequestMs is the joined requests' mean duration; SelfMs the part of it
	// spent in the service itself (outside every call).
	RequestMs *float64        `json:"request_ms"`
	SelfMs    *float64        `json:"self_ms"`
	Calls     []BreakdownCall `json:"calls"`
	Repeated  []RepeatedCall  `json:"repeated"`
}

// callKey names a call the way the breakdown groups it.
type callKey struct{ kind, system, name, peerID, peer string }

// sampleCall is one call of one request.
type sampleCall struct {
	key        callKey
	durationMs float64
	start, end float64
}

// EndpointBreakdownOf joins a sample of the endpoint's last hour of requests.
func (s *Service) EndpointBreakdownOf(ctx context.Context, w Workspace, service, endpoint string, r Range) (*RequestBreakdown, error) {
	if !ValidLabel(service) || !ValidEndpoint(endpoint) {
		return nil, ErrUnknownService
	}
	end := s.endOf(r)
	if s.lt == nil {
		return s.newBreakdown(w, service, endpoint, end), nil
	}
	value, err := s.sharedFresh(withoutWarming(ctx), breakdownKey(w, service, endpoint, end), Range{}, breakdownTTL, 0, func(ctx context.Context) (any, error) {
		return s.breakdownRead(ctx, w, service, endpoint, r, end)
	})
	if err != nil {
		return nil, err
	}
	return value.(*RequestBreakdown), nil
}

func (s *Service) newBreakdown(w Workspace, service, endpoint string, end time.Time) *RequestBreakdown {
	return &RequestBreakdown{Workspace: w, Service: service, Endpoint: endpoint, GeneratedAt: s.now().UTC(),
		From: end.Add(-recentWindow).UTC(), To: end.UTC(), Calls: []BreakdownCall{}, Repeated: []RepeatedCall{}}
}

// breakdownRead joins the first sample requests, gives the page what they
// show and then joins the rest.
func (s *Service) breakdownRead(ctx context.Context, w Workspace, service, endpoint string, r Range, end time.Time) (*RequestBreakdown, error) {
	out := s.newBreakdown(w, service, endpoint, end)
	ctx, cancel := context.WithTimeout(ctx, breakdownTimeout)
	defer cancel()
	// The names of the pods called are read beside the sample.
	tables := make(chan *peerTable, 1)
	go func() {
		table, _ := s.peerResolver(ctx, w, r)
		tables <- table
	}()
	group := s.isJobGroup(ctx, w, r, service)
	found, err := s.lt.TempoSearch(ctx, "{ "+endpointSpans(w, service, endpoint, group)+" }", out.From, out.To, 60)
	if err != nil {
		return nil, err
	}
	ids := breakdownSampleIDs(found, breakdownSamples)
	out.Sampled = len(ids)
	table := <-tables
	if table == nil {
		table = newPeerTable(w)
	}

	results := make([]joinedRequest, len(ids))
	run := func(from, to int) {
		var wg sync.WaitGroup
		work := make(chan int)
		for k := 0; k < breakdownWorkers; k++ {
			wg.Add(1)
			go func() {
				defer wg.Done()
				for i := range work {
					spans, err := s.traceSpans(ctx, w, ids[i])
					if err != nil {
						continue
					}
					d, _ := s.stitched(ctx, w, spans, r)
					calls, duration, ok := requestCalls(d, service, endpoint, group, table)
					results[i] = joinedRequest{id: ids[i], calls: calls, duration: duration, ok: ok, partial: d.Stitched.Partial}
				}
			}()
		}
		for i := from; i < to; i++ {
			work <- i
		}
		close(work)
		wg.Wait()
	}
	probe := min(breakdownProbe, len(ids))
	run(0, probe)
	anyJoined := false
	for _, res := range results[:probe] {
		anyJoined = anyJoined || (res.ok && len(res.calls) > 0)
	}
	if anyJoined {
		if probe < len(ids) {
			soFar := *out
			soFar.Sampled, soFar.Pending = probe, true
			soFar.add(results[:probe])
			publishPart(ctx, &soFar)
		}
		run(probe, len(ids))
	} else {
		results, out.Sampled = results[:probe], probe
	}

	out.add(results)
	return out, nil
}

// joinedRequest is one sample request with the calls joined under it.
type joinedRequest struct {
	id       string
	calls    []sampleCall
	duration float64
	ok       bool
	partial  bool
}

// add sums the calls of the sample requests; out has none yet.
func (out *RequestBreakdown) add(results []joinedRequest) {
	byKey := map[callKey]*breakdownAgg{}
	var requestSum, selfSum float64
	for _, res := range results {
		if res.partial {
			out.Partial = true
		}
		if !res.ok || len(res.calls) == 0 {
			continue
		}
		out.Joined++
		requestSum += res.duration
		selfSum += selfTime(res.calls, res.duration)
		per := map[callKey][]sampleCall{}
		for _, c := range res.calls {
			per[c.key] = append(per[c.key], c)
		}
		for k, list := range per {
			a := byKey[k]
			if a == nil {
				a = &breakdownAgg{}
				byKey[k] = a
			}
			a.requests++
			a.calls += len(list)
			var sum float64
			for _, c := range list {
				sum += c.durationMs
				a.durations = append(a.durations, c.durationMs)
			}
			a.total += sum
			if len(list) > a.max {
				a.max, a.example = len(list), res.id
			}
			if len(list) >= RepeatedCallMin {
				a.repeatReqs++
				if len(list) > a.repeatMax || (len(list) == a.repeatMax && sum > a.repeatMaxMs) {
					a.repeatMax, a.repeatMaxMs, a.repeatEx = len(list), sum, res.id
				}
			}
		}
	}
	if out.Joined == 0 {
		return
	}
	n := float64(out.Joined)
	out.RequestMs = number(requestSum / n)
	out.SelfMs = number(selfSum / n)
	for k, a := range byKey {
		call := BreakdownCall{Name: k.name, Kind: k.kind, System: k.system, PeerID: k.peerID, Peer: k.peer, Requests: a.requests,
			CallsPerRequest: float64(a.calls) / n, MedianMs: median(a.durations), TimePerRequestMs: a.total / n,
			MaxPerRequest: a.max, Example: a.example}
		if requestSum > 0 {
			call.SharePct = 100 * call.TimePerRequestMs / (requestSum / n)
		}
		out.Calls = append(out.Calls, call)
		if a.repeatReqs > 0 {
			out.Repeated = append(out.Repeated, RepeatedCall{Name: k.name, Kind: k.kind, System: k.system,
				Requests: a.repeatReqs, MaxCalls: a.repeatMax, MaxTotalMs: a.repeatMaxMs, Example: a.repeatEx})
		}
	}
	sort.Slice(out.Calls, func(i, j int) bool {
		if out.Calls[i].TimePerRequestMs != out.Calls[j].TimePerRequestMs {
			return out.Calls[i].TimePerRequestMs > out.Calls[j].TimePerRequestMs
		}
		return out.Calls[i].Name < out.Calls[j].Name
	})
	sort.Slice(out.Repeated, func(i, j int) bool {
		if out.Repeated[i].MaxTotalMs != out.Repeated[j].MaxTotalMs {
			return out.Repeated[i].MaxTotalMs > out.Repeated[j].MaxTotalMs
		}
		return out.Repeated[i].Name < out.Repeated[j].Name
	})
}

func breakdownKey(w Workspace, service, endpoint string, end time.Time) string {
	return fmt.Sprintf("endpoint-breakdown|%s|%s|%q|%d", w.Key(), service, endpoint, end.Unix()/int64(breakdownTTL/time.Second))
}

// cachedBreakdown is a breakdown joined less than breakdownTTL ago, or nil.
func (s *Service) cachedBreakdown(key string) *RequestBreakdown {
	s.mu.Lock()
	defer s.mu.Unlock()
	entry, ok := s.cache[key]
	if !ok || s.now().Sub(entry.at) > breakdownTTL {
		return nil
	}
	out, _ := entry.value.(*RequestBreakdown)
	return out
}

// breakdownAgg adds up one call over the joined requests.
type breakdownAgg struct {
	requests, calls, max int
	total                float64
	durations            []float64
	example              string
	repeatReqs           int
	repeatMax            int
	repeatMaxMs          float64
	repeatEx             string
}

// breakdownSampleIDs picks the slowest half and the newest half, no repeats.
func breakdownSampleIDs(found []TraceSummary, n int) []string {
	bySlow := append([]TraceSummary(nil), found...)
	sort.SliceStable(bySlow, func(i, j int) bool { return bySlow[i].DurationMs > bySlow[j].DurationMs })
	byNew := append([]TraceSummary(nil), found...)
	sort.SliceStable(byNew, func(i, j int) bool { return byNew[i].Start.After(byNew[j].Start) })
	seen := map[string]bool{}
	ids := []string{}
	take := func(list []TraceSummary, upTo int) {
		for _, t := range list {
			if len(ids) >= upTo {
				return
			}
			id := strings.ToLower(t.TraceID)
			if !ValidTraceID(id) || seen[id] {
				continue
			}
			seen[id] = true
			ids = append(ids, id)
		}
	}
	take(bySlow, n/2)
	take(byNew, n)
	return ids
}

// requestCalls finds the opened request's server span in a joined trace and
// lists the calls its service made under it, down to the next server span
// (a callee, a process behind a local proxy included, answers for its own). ok is false when the request
// span is not there.
func requestCalls(d *ConnectedTraceDetail, service, endpoint string, group bool, table *peerTable) ([]sampleCall, float64, bool) {
	root := -1
	for i, sp := range d.Spans {
		if sp.Attributes[StitchOriginAttribute] != "" || !isServerKind(sp.Kind) || sp.Name != endpoint {
			continue
		}
		if sp.Service == service || (group && ServiceGroup(sp.Service) == service) {
			root = i
			break
		}
	}
	if root < 0 {
		return nil, 0, false
	}
	children := map[string][]int{}
	for i, sp := range d.Spans {
		if sp.ParentID != "" {
			children[sp.ParentID] = append(children[sp.ParentID], i)
		}
	}
	rootSpan := d.Spans[root]
	own := rootSpan.Service
	calls := []sampleCall{}
	var walk func(id string)
	walk = func(id string) {
		for _, k := range children[id] {
			sp := d.Spans[k]
			if sp.Service != own || isServerKind(sp.Kind) {
				continue // a callee's own calls are its business, even in the same pod
			}
			if isClientKind(sp.Kind) {
				calls = append(calls, sampleCall{key: callKeyOf(d, sp, children, table), durationMs: sp.DurationMs,
					start: sp.StartMs, end: sp.StartMs + sp.DurationMs})
			}
			walk(sp.ID)
		}
	}
	walk(rootSpan.ID)
	for i := range calls {
		calls[i].start -= rootSpan.StartMs
		calls[i].end -= rootSpan.StartMs
	}
	return calls, rootSpan.DurationMs, true
}

// callKeyOf names a call: a joined callee by its service and endpoint, a
// database or queue by its system and the span's name, anything else by the
// peer's name. No address is ever part of a name.
// dbCallName adds the table a statement reads to a span named only by its
// operation and database ("SELECT shopm-demo-shopv2-uat"): three N+1 findings
// on three tables read as one repeated line. The table, not the statement
// text, so literals in the SQL still group calls of one query.
func dbCallName(name string, a map[string]string) string {
	table := firstOf(a, "db.collection.name", "db.sql.table", "db.mongodb.collection", "db.cassandra.table")
	if table == "" {
		// Older instrumentations name the span after the database and keep
		// only the statement: the first table it names.
		_, table = statementTable(firstOf(a, "db.query.text", "db.statement"))
	}
	if table == "" || strings.Contains(strings.ToLower(name), strings.ToLower(table)) {
		return name
	}
	return withTable(name, table)
}

// withTable adds the table the way instrumentations that know it name the span
// ("SELECT shop.prices"): after the database, or after the operation when the
// name has none. N+1 findings read "SELECT shop.prices" beside "SELECT shop · branch".
var sqlVerb = regexp.MustCompile(`^(?i:select|insert|update|delete|upsert|merge|with|call|exec|find|aggregate)$`)

func withTable(name, table string) string {
	fields := strings.Fields(name)
	switch {
	case len(fields) == 1 && sqlVerb.MatchString(name):
		return name + " " + table
	case len(fields) == 1 && !strings.Contains(name, "."), len(fields) == 2 && !strings.Contains(fields[1], "."):
		return name + "." + table
	}
	return name + " · " + table
}

func callKeyOf(d *ConnectedTraceDetail, sp SpanRow, children map[string][]int, table *peerTable) callKey {
	for _, k := range children[sp.ID] {
		if c := d.Spans[k]; isServerKind(c.Kind) {
			system := c.Service
			if c.Service == sp.Service {
				system += " (same pod)"
			}
			return callKey{kind: "service", system: system, name: c.Name, peerID: c.Service, peer: c.Service}
		}
	}
	a := sp.Attributes
	var peer Peer
	if name, port := peerAddress(a); name != "" {
		peer, _ = table.resolveOne(name+port, nil, "")
	}
	if sys := firstOf(a, "db.system.name", "db.system"); sys != "" {
		return callKey{kind: "database", system: sys, name: dbCallName(sp.Name, a), peerID: peer.ID, peer: peer.Name}
	}
	if sys := a["messaging.system"]; sys != "" {
		return callKey{kind: "queue", system: sys, name: sp.Name, peerID: peer.ID, peer: peer.Name}
	}
	if peer.ID == "" {
		return callKey{kind: "http", name: sp.Name}
	}
	kind := "http"
	switch peer.Kind {
	case PeerService:
		kind = "service"
	case PeerDatabase:
		kind = "database"
	case PeerQueue:
		kind = "queue"
	}
	return callKey{kind: kind, system: peer.Name, name: sp.Name, peerID: peer.ID, peer: peer.Name}
}

// peerAddress is the address a client span called, with ":port" when known.
func peerAddress(a map[string]string) (string, string) {
	name, port := a["server.address"], a["server.port"]
	if name == "" {
		name, port = a["network.peer.address"], a["network.peer.port"]
	}
	if name == "" || port == "" || strings.Contains(name, ":") {
		return name, ""
	}
	return name, ":" + port
}

func firstOf(a map[string]string, keys ...string) string {
	for _, k := range keys {
		if v := a[k]; v != "" {
			return v
		}
	}
	return ""
}

// selfTime is the part of a request's duration no call covers.
func selfTime(calls []sampleCall, duration float64) float64 {
	spans := make([][2]float64, 0, len(calls))
	for _, c := range calls {
		lo, hi := c.start, c.end
		if lo < 0 {
			lo = 0
		}
		if hi > duration {
			hi = duration
		}
		if hi > lo {
			spans = append(spans, [2]float64{lo, hi})
		}
	}
	sort.Slice(spans, func(i, j int) bool { return spans[i][0] < spans[j][0] })
	covered, until := 0.0, 0.0
	for _, s := range spans {
		if s[1] <= until {
			continue
		}
		if s[0] < until {
			s[0] = until
		}
		covered += s[1] - s[0]
		until = s[1]
	}
	if self := duration - covered; self > 0 {
		return self
	}
	return 0
}

func median(values []float64) float64 {
	if len(values) == 0 {
		return 0
	}
	v := append([]float64(nil), values...)
	sort.Float64s(v)
	if len(v)%2 == 1 {
		return v[len(v)/2]
	}
	return (v[len(v)/2-1] + v[len(v)/2]) / 2
}
