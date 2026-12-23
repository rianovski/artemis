package artemis

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/url"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"
)

// The Traces page's "List and Map": a flow map of the services the matching
// traces pass through, and how each trace's time splits among them, as
// Datadog's Flow Map and Latency Breakdown. Tempo has no such aggregate, so
// both are read from the latest matching traces themselves.

// flowWorkers is how many traces are read from Tempo at once.
const flowWorkers = 8

// FlowNode is a service, or something only its callers report (Inferred): a
// database, a queue, an HTTP host.
type FlowNode struct {
	ID       string  `json:"id"`
	Name     string  `json:"name"`
	Kind     string  `json:"kind"`
	Inferred bool    `json:"inferred"`
	Spans    int     `json:"spans"`
	Errors   int     `json:"errors"`
	AvgMs    float64 `json:"avg_ms"`
}

// FlowEdge is one caller → callee pair across the sampled traces.
type FlowEdge struct {
	From   string  `json:"from"`
	To     string  `json:"to"`
	Calls  int     `json:"calls"`
	Traces int     `json:"traces"`
	Errors int     `json:"errors"`
	AvgMs  float64 `json:"avg_ms"`
}

// ServiceCost is a service's own time in one trace.
type ServiceCost struct {
	Service string  `json:"service"`
	SelfMs  float64 `json:"self_ms"`
}

// TraceCost is one trace's size and latency breakdown.
type TraceCost struct {
	TraceID  string        `json:"trace_id"`
	Spans    int           `json:"spans"`
	Errors   int           `json:"errors"`
	Services []ServiceCost `json:"services"`
}

// TraceFlow is the map and the breakdowns of a trace search.
type TraceFlow struct {
	Workspace   Workspace   `json:"workspace"`
	Range       string      `json:"range"`
	GeneratedAt time.Time   `json:"generated_at"`
	Matched     int         `json:"matched"`
	Sampled     int         `json:"sampled"`
	Nodes       []FlowNode  `json:"nodes"`
	Edges       []FlowEdge  `json:"edges"`
	Traces      []TraceCost `json:"traces"`
}

// peerOf names what a span calls when only the caller reports it. Hosts and
// addresses never reach the page: HTTP calls share one node, and a database
// without a name shows its system.
func peerOf(kind string, a map[string]string) (string, string) {
	first := func(keys ...string) string {
		for _, k := range keys {
			if v := a[k]; v != "" {
				return v
			}
		}
		return ""
	}
	if system := first("db.system", "db.system.name"); system != "" {
		name := first("db.name", "db.namespace")
		if name == "" {
			name = system
		}
		return "db", name
	}
	if system := first("messaging.system"); system != "" {
		name := first("messaging.destination.name", "messaging.destination")
		if name == "" {
			name = system
		}
		return "queue", name
	}
	if peer := first("peer.service"); peer != "" {
		return "service", peer
	}
	if kind != "client" && kind != "producer" {
		return "", ""
	}
	for _, key := range []string{"server.address", "net.peer.name", "http.host", "url.full", "http.url"} {
		if a[key] != "" {
			return "http", "External HTTP"
		}
	}
	return "", ""
}

// traceSpans lists a trace's spans inside the workspace; other workspaces' stay hidden.
func traceSpans(trace *OTLPTrace, w Workspace) []SpanRow {
	var first int64
	type timed struct {
		row   SpanRow
		start int64
	}
	all := []timed{}
	for _, rs := range trace.Trace.ResourceSpans {
		resource := map[string]string{}
		for _, a := range rs.Resource.Attributes {
			resource[a.Key] = a.text()
		}
		if resource["k8s.cluster.name"] != w.Cluster || resource["artemis.project"] != w.Project {
			continue
		}
		for _, ss := range rs.ScopeSpans {
			for _, sp := range ss.Spans {
				start, end := nanos(sp.StartTimeUnixNano), nanos(sp.EndTimeUnixNano)
				row := SpanRow{ID: spanIDHex(sp.SpanID), ParentID: spanIDHex(sp.ParentSpanID), Service: resource["service.name"], Name: sp.Name,
					Kind: strings.ToLower(strings.TrimPrefix(sp.Kind, "SPAN_KIND_")), DurationMs: float64(end-start) / 1e6, Error: sp.Status.Code == "STATUS_CODE_ERROR", Attributes: map[string]string{}}
				for _, a := range sp.Attributes {
					row.Attributes[a.Key] = a.text()
				}
				if len(all) == 0 || start < first {
					first = start
				}
				all = append(all, timed{row: row, start: start})
			}
		}
	}
	out := make([]SpanRow, len(all))
	for i, sp := range all {
		out[i] = sp.row
		out[i].StartMs = float64(sp.start-first) / 1e6
	}
	selfTimes(out)
	return out
}

type flowTotals struct {
	nodes map[string]*FlowNode
	edges map[string]*FlowEdge
	total map[string]float64
}

func newFlowTotals() *flowTotals {
	return &flowTotals{nodes: map[string]*FlowNode{}, edges: map[string]*FlowEdge{}, total: map[string]float64{}}
}

func (f *flowTotals) node(id, name, kind string, inferred bool) *FlowNode {
	node := f.nodes[id]
	if node == nil {
		node = &FlowNode{ID: id, Name: name, Kind: kind, Inferred: inferred}
		f.nodes[id] = node
	}
	return node
}

// add counts one trace in the map and returns its breakdown.
func (f *flowTotals) add(traceID string, spans []SpanRow) TraceCost {
	byID := make(map[string]*SpanRow, len(spans))
	callees := map[string]bool{}
	for i := range spans {
		byID[spans[i].ID] = &spans[i]
	}
	for _, sp := range spans {
		if parent := byID[sp.ParentID]; parent != nil && parent.Service != sp.Service {
			callees[sp.ParentID] = true
		}
	}
	cost := TraceCost{TraceID: traceID, Spans: len(spans), Services: []ServiceCost{}}
	own := map[string]float64{}
	seen := map[string]bool{}
	link := func(from, to string, sp SpanRow) {
		key := from + "\x00" + to
		edge := f.edges[key]
		if edge == nil {
			edge = &FlowEdge{From: from, To: to}
			f.edges[key] = edge
		}
		edge.Calls++
		f.total["e"+key] += sp.DurationMs
		if sp.Error {
			edge.Errors++
		}
		if !seen[key] {
			seen[key] = true
			edge.Traces++
		}
	}
	for _, sp := range spans {
		own[sp.Service] += sp.SelfMs
		if sp.Error {
			cost.Errors++
		}
		node := f.node(sp.Service, sp.Service, "service", false)
		node.Spans++
		f.total["n"+sp.Service] += sp.DurationMs
		if sp.Error {
			node.Errors++
		}
		if parent := byID[sp.ParentID]; parent != nil && parent.Service != sp.Service {
			link(parent.Service, sp.Service, sp)
		}
		if callees[sp.ID] {
			continue
		}
		kind, name := peerOf(sp.Kind, sp.Attributes)
		if kind == "" {
			continue
		}
		id := kind + ":" + name
		if kind == "service" {
			id = name
		}
		if id == sp.Service {
			continue
		}
		peer := f.node(id, name, kind, kind != "service")
		peer.Spans++
		f.total["n"+id] += sp.DurationMs
		if sp.Error {
			peer.Errors++
		}
		link(sp.Service, id, sp)
	}
	for service, self := range own {
		cost.Services = append(cost.Services, ServiceCost{Service: service, SelfMs: self})
	}
	sort.Slice(cost.Services, func(i, j int) bool {
		if cost.Services[i].SelfMs != cost.Services[j].SelfMs {
			return cost.Services[i].SelfMs > cost.Services[j].SelfMs
		}
		return cost.Services[i].Service < cost.Services[j].Service
	})
	return cost
}

func (f *flowTotals) fill(out *TraceFlow) {
	for id, node := range f.nodes {
		if node.Spans > 0 {
			node.AvgMs = f.total["n"+id] / float64(node.Spans)
		}
		out.Nodes = append(out.Nodes, *node)
	}
	for key, edge := range f.edges {
		edge.AvgMs = f.total["e"+key] / float64(edge.Calls)
		out.Edges = append(out.Edges, *edge)
	}
	sort.Slice(out.Nodes, func(i, j int) bool { return out.Nodes[i].ID < out.Nodes[j].ID })
	sort.Slice(out.Edges, func(i, j int) bool {
		if out.Edges[i].From != out.Edges[j].From {
			return out.Edges[i].From < out.Edges[j].From
		}
		return out.Edges[i].To < out.Edges[j].To
	})
}

// TraceFlow reads the latest matching traces. A trace Tempo cannot return is
// left out, and Sampled says how many counted.
func (s *Service) TraceFlow(ctx context.Context, w Workspace, r Range, f TraceFilter) (*TraceFlow, error) {
	key := fmt.Sprintf("trace-flow|%s|%s|%q|%t|%d|%q", w.Key(), r.Key, f.Service, f.ErrorsOnly, f.MinMs, f.Query)
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.traceFlowRead(ctx, w, r, f, key) })
	if err != nil {
		return nil, err
	}
	return value.(*TraceFlow), nil
}

func (s *Service) traceFlowRead(ctx context.Context, w Workspace, r Range, f TraceFilter, key string) (*TraceFlow, error) {
	found, err := s.Traces(ctx, w, r, f)
	if err != nil {
		return nil, err
	}
	// The map reads every trace in full: the newest maxTraces are enough.
	if len(found.Traces) > maxTraces {
		cut := *found
		cut.Traces = found.Traces[:maxTraces]
		found = &cut
	}
	read := make([][]SpanRow, len(found.Traces))
	absent := make([]bool, len(found.Traces))
	var wait sync.WaitGroup
	slots := make(chan struct{}, flowWorkers)
	for i, t := range found.Traces {
		wait.Add(1)
		slots <- struct{}{}
		go func() {
			defer wait.Done()
			defer func() { <-slots }()
			trace, err := s.lt.TempoTrace(ctx, t.TraceID, t.when())
			if err == nil {
				read[i] = traceSpans(trace, w)
			}
			absent[i] = errors.Is(err, ErrNotFound)
		}()
	}
	wait.Wait()
	// Tempo refuses some reads under load; what failed gets one quiet retry in turn.
	for i, t := range found.Traces {
		if read[i] == nil && !absent[i] {
			if trace, err := s.lt.TempoTrace(ctx, t.TraceID, t.when()); err == nil {
				read[i] = traceSpans(trace, w)
			}
		}
	}
	out := &TraceFlow{Workspace: w, Range: r.Key, GeneratedAt: found.GeneratedAt, Matched: len(found.Traces), Nodes: []FlowNode{}, Edges: []FlowEdge{}, Traces: []TraceCost{}}
	totals := newFlowTotals()
	for i, spans := range read {
		if len(spans) == 0 {
			continue
		}
		out.Sampled++
		out.Traces = append(out.Traces, totals.add(found.Traces[i].TraceID, spans))
	}
	totals.fill(out)
	return out, nil
}

// SpanHit is one matching span of the Spans search.
type SpanHit struct {
	TraceID    string    `json:"trace_id"`
	SpanID     string    `json:"span_id"`
	Service    string    `json:"service"`
	Name       string    `json:"name"`
	Kind       string    `json:"kind"`
	Status     string    `json:"status"`
	Start      time.Time `json:"start"`
	DurationMs float64   `json:"duration_ms"`
}

// SpanHits is the Spans search page.
type SpanHits struct {
	Workspace   Workspace `json:"workspace"`
	Range       string    `json:"range"`
	GeneratedAt time.Time `json:"generated_at"`
	Spans       []SpanHit `json:"spans"`
	TraceSample
}

// TempoSpans is a search that returns the matching spans rather than their traces.
func (c *Client) TempoSpans(ctx context.Context, traceQL string, start, end time.Time, limit int) ([]SpanHit, error) {
	start = eventStart(start, end)
	params := url.Values{"q": {traceQL + " | select(name, kind, status, resource.service.name)"}, "start": {strconv.FormatInt(start.Unix(), 10)}, "end": {strconv.FormatInt(end.Unix(), 10)},
		"limit": {strconv.Itoa(limit)}, "spss": {"3"}}
	var decoded struct {
		Traces []struct {
			TraceID  string `json:"traceID"`
			SpanSets []struct {
				Spans []struct {
					SpanID            string `json:"spanID"`
					Name              string `json:"name"`
					StartTimeUnixNano string `json:"startTimeUnixNano"`
					DurationNanos     string `json:"durationNanos"`
					Attributes        []struct {
						Key   string          `json:"key"`
						Value json.RawMessage `json:"value"`
					} `json:"attributes"`
				} `json:"spans"`
			} `json:"spanSets"`
		} `json:"traces"`
	}
	if err := c.getJSON(ctx, c.sibling("tempo")+"/api/search?"+params.Encode(), &decoded); err != nil {
		return nil, err
	}
	out := []SpanHit{}
	for _, t := range decoded.Traces {
		for _, set := range t.SpanSets {
			for _, sp := range set.Spans {
				ns, _ := strconv.ParseInt(sp.StartTimeUnixNano, 10, 64)
				took, _ := strconv.ParseInt(sp.DurationNanos, 10, 64)
				hit := SpanHit{TraceID: NormalizeTraceID(t.TraceID), SpanID: sp.SpanID, Name: sp.Name, Start: time.Unix(0, ns).UTC(), DurationMs: float64(took) / 1e6}
				for _, a := range sp.Attributes {
					var value struct {
						StringValue string `json:"stringValue"`
					}
					if json.Unmarshal(a.Value, &value) != nil {
						continue
					}
					switch a.Key {
					case "service.name":
						hit.Service = value.StringValue
					case "kind":
						hit.Kind = value.StringValue
					case "status":
						hit.Status = value.StringValue
					}
				}
				out = append(out, hit)
			}
		}
	}
	return out, nil
}

// Spans lists matching spans, newest first.
func (s *Service) Spans(ctx context.Context, w Workspace, r Range, f TraceFilter) (*SpanHits, error) {
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	if _, err := f.queryConditions(); err != nil {
		return nil, err
	}
	key := fmt.Sprintf("spans|%s|%s|%q|%d", w.Key(), r.Key, f.Query, f.Round)
	value, err := s.shared(withoutWarming(ctx), key, r, func(ctx context.Context) (any, error) { return s.spansRead(ctx, w, r, f) })
	if err != nil {
		return nil, err
	}
	return value.(*SpanHits), nil
}

func (s *Service) spansRead(ctx context.Context, w Workspace, r Range, f TraceFilter) (*SpanHits, error) {
	end := s.endOf(r)
	read := func(ctx context.Context, from, to time.Time, limit int) ([]SpanHit, error) {
		return s.lt.TempoSpans(ctx, traceQL(w, f), from, to, limit)
	}
	page := func(list []SpanHit, sample TraceSample) *SpanHits {
		found := []SpanHit{}
		seen := map[string]bool{}
		for _, h := range list {
			if id := h.TraceID + "/" + h.SpanID; !seen[id] {
				seen[id] = true
				found = append(found, h)
			}
		}
		sort.Slice(found, func(i, j int) bool { return found[i].Start.After(found[j].Start) })
		return &SpanHits{Workspace: w, Range: r.Key, GeneratedAt: end.UTC(), Spans: found, TraceSample: sample}
	}
	list, sample, err := spreadPage(ctx, end.Add(-r.Duration), end, f.Round, read, func(h SpanHit) time.Time { return h.Start },
		func(list []SpanHit, sample TraceSample) { publishPart(ctx, page(list, sample)) })
	if err != nil {
		return nil, err
	}
	return page(list, sample), nil
}
