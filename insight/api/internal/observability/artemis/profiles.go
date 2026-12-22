package artemis

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"net/http"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"time"
)

// Phase 4: continuous profiling from Pyroscope (CPU, eBPF and SDK profiles).
// Every selector carries the workspace's cluster and project labels.

// Profiler is what Service needs from Pyroscope; Client is the real one.
type Profiler interface {
	ProfileLabelValues(ctx context.Context, name, matcher string, start, end time.Time) ([]string, error)
	ProfileSeries(ctx context.Context, profileType, selector, groupBy string, step time.Duration, start, end time.Time) ([]Series, error)
	ProfileMerge(ctx context.Context, profileType, selector string, start, end time.Time, maxNodes int) (*Flamebearer, error)
}

// cpuProfile is the profile type the agent's eBPF profiler sends.
const cpuProfile = "process_cpu:cpu:nanoseconds:cpu:nanoseconds"

// ProfileType is one kind of profile the page can show (phase 11.3, Datadog's
// profile type picker). Only these are ever queried; the page offers those a
// workspace actually sends.
type ProfileType struct {
	Key   string `json:"key"`
	Label string `json:"label"`
	Unit  string `json:"unit"` // nanoseconds, bytes, count
	id    string
}

// ProfileTypes are the profile types Pyroscope may hold, CPU first.
var ProfileTypes = []ProfileType{
	{Key: "cpu", Label: "CPU", Unit: "nanoseconds", id: cpuProfile},
	{Key: "off_cpu", Label: "Waiting (off-CPU)", Unit: "nanoseconds", id: "offcpu:offcpu:nanoseconds::"},
	{Key: "wall", Label: "Wall time", Unit: "nanoseconds", id: "wall:wall:nanoseconds:wall:nanoseconds"},
	{Key: "alloc_space", Label: "Allocated memory", Unit: "bytes", id: "memory:alloc_space:bytes:space:bytes"},
	{Key: "inuse_space", Label: "Heap in use", Unit: "bytes", id: "memory:inuse_space:bytes:space:bytes"},
	{Key: "alloc_objects", Label: "Allocated objects", Unit: "count", id: "memory:alloc_objects:count:space:bytes"},
	{Key: "goroutine", Label: "Goroutine", Unit: "count", id: "goroutine:goroutine:count:goroutine:count"},
	{Key: "mutex", Label: "Mutex", Unit: "nanoseconds", id: "mutex:delay:nanoseconds:contentions:count"},
	{Key: "block", Label: "Block", Unit: "nanoseconds", id: "block:delay:nanoseconds:contentions:count"},
}

func profileTypeOf(key string) (ProfileType, bool) {
	for _, t := range ProfileTypes {
		if t.Key == key {
			return t, true
		}
	}
	return ProfileType{}, false
}

// Flamebearer is Pyroscope's flame graph: names, and per level a flat list of
// [offset, total, self, name index] quadruples, offsets relative to the end
// of the previous node on the same level.
type Flamebearer struct {
	Names   []string
	Levels  [][]int64
	Total   int64
	MaxSelf int64
}

func (c *Client) pyroscope(ctx context.Context, method string, request, into any) error {
	body, err := json.Marshal(request)
	if err != nil {
		return err
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, c.sibling("pyroscope")+"/querier.v1.QuerierService/"+method, bytes.NewReader(body))
	if err != nil {
		return fmt.Errorf("%w: %v", ErrUnavailable, err)
	}
	req.Header.Set("Content-Type", "application/json")
	raw, status, err := c.do(req)
	if err != nil {
		return err
	}
	if status != http.StatusOK {
		return fmt.Errorf("%w: status %d", ErrUnavailable, status)
	}
	if err := json.Unmarshal(raw, into); err != nil {
		return fmt.Errorf("%w: undecodable body", ErrUnavailable)
	}
	return nil
}

func (c *Client) ProfileLabelValues(ctx context.Context, name, matcher string, start, end time.Time) ([]string, error) {
	start = eventStart(start, end)
	var decoded struct {
		Names []string `json:"names"`
	}
	err := c.pyroscope(ctx, "LabelValues", map[string]any{"name": name, "matchers": []string{matcher}, "start": start.UnixMilli(), "end": end.UnixMilli()}, &decoded)
	return decoded.Names, err
}

func (c *Client) ProfileSeries(ctx context.Context, profileType, selector, groupBy string, step time.Duration, start, end time.Time) ([]Series, error) {
	start = eventStart(start, end)
	var decoded struct {
		Series []struct {
			Labels []struct {
				Name  string `json:"name"`
				Value string `json:"value"`
			} `json:"labels"`
			Points []struct {
				Value     float64 `json:"value"`
				Timestamp string  `json:"timestamp"`
			} `json:"points"`
		} `json:"series"`
	}
	err := c.pyroscope(ctx, "SelectSeries", map[string]any{"profileTypeID": profileType, "labelSelector": selector, "groupBy": []string{groupBy},
		"step": step.Seconds(), "start": start.UnixMilli(), "end": end.UnixMilli()}, &decoded)
	if err != nil {
		return nil, err
	}
	out := make([]Series, 0, len(decoded.Series))
	for _, s := range decoded.Series {
		labels := map[string]string{}
		for _, l := range s.Labels {
			labels[l.Name] = l.Value
		}
		points := make([]Point, 0, len(s.Points))
		for _, p := range s.Points {
			ms, _ := strconv.ParseInt(p.Timestamp, 10, 64)
			points = append(points, Point{T: ms / 1000, V: p.Value})
		}
		out = append(out, Series{Labels: labels, Points: points})
	}
	return out, nil
}

func (c *Client) ProfileMerge(ctx context.Context, profileType, selector string, start, end time.Time, maxNodes int) (*Flamebearer, error) {
	start = eventStart(start, end)
	var decoded struct {
		Flamegraph struct {
			Names  []string `json:"names"`
			Levels []struct {
				Values []string `json:"values"`
			} `json:"levels"`
			Total   string `json:"total"`
			MaxSelf string `json:"maxSelf"`
		} `json:"flamegraph"`
	}
	err := c.pyroscope(ctx, "SelectMergeStacktraces", map[string]any{"profileTypeID": profileType, "labelSelector": selector,
		"start": start.UnixMilli(), "end": end.UnixMilli(), "maxNodes": maxNodes}, &decoded)
	if err != nil {
		return nil, err
	}
	f := &Flamebearer{Names: make([]string, len(decoded.Flamegraph.Names))}
	for i, name := range decoded.Flamegraph.Names {
		f.Names[i] = frameName(name)
	}
	f.Total, _ = strconv.ParseInt(decoded.Flamegraph.Total, 10, 64)
	f.MaxSelf, _ = strconv.ParseInt(decoded.Flamegraph.MaxSelf, 10, 64)
	for _, level := range decoded.Flamegraph.Levels {
		values := make([]int64, 0, len(level.Values))
		for _, v := range level.Values {
			n, _ := strconv.ParseInt(v, 10, 64)
			values = append(values, n)
		}
		f.Levels = append(f.Levels, values)
	}
	return f, nil
}

// FlameNode is one box of the flame graph with absolute position.
type FlameNode struct {
	Level int   `json:"level"`
	Start int64 `json:"start"`
	Total int64 `json:"total"`
	Self  int64 `json:"self"`
	Name  int   `json:"name"`
}

// FunctionRow is one function's share of the profile.
type FunctionRow struct {
	Name        string   `json:"name"`
	SelfPct     float64  `json:"self_pct"`
	TotalPct    float64  `json:"total_pct"`
	BaselinePct *float64 `json:"baseline_self_pct"`
	SelfCores   float64  `json:"self_cores"`
}

// Profile is one service's CPU profile over the range.
type Profile struct {
	Workspace   Workspace     `json:"workspace"`
	Range       string        `json:"range"`
	GeneratedAt time.Time     `json:"generated_at"`
	Service     string        `json:"service"`
	Names       []string      `json:"names"`
	Nodes       []FlameNode   `json:"nodes"`
	Total       int64         `json:"total"`
	Functions   []FunctionRow `json:"functions"`
	CPU         []NamedSeries `json:"cpu"`
	// Type is the profile type shown; Diff is each function's self share now
	// less its share in the range just before, in points, for the compare
	// view (only changes of at least 0.1).
	Type ProfileType        `json:"type"`
	Diff map[string]float64 `json:"diff"`
	// Baseline is the period Diff compares with; Pods and Hosts are what the
	// service's profile can be narrowed to.
	Baseline string   `json:"baseline"`
	Pods     []string `json:"pods"`
	Hosts    []string `json:"hosts"`
	// BaselineTotal is how much the comparison period holds; 0 means nothing to compare with.
	BaselineTotal int64 `json:"baseline_total"`
	// Seconds is the range's length, for per-minute values. Series is this
	// type's value over the range, per second. ThrottlePct is how often the
	// service's pods hit their CPU limit; null when no limit or no data.
	Seconds     float64       `json:"seconds"`
	Series      []NamedSeries `json:"series"`
	ThrottlePct *float64      `json:"throttle_pct"`
}

// ProfileFilter narrows a profile to a pod, a node or one trace's samples, and
// picks the period it is compared with.
type ProfileFilter struct {
	Pod      string
	Node     string
	TraceID  string
	Baseline string // "" or previous, day, week
}

// Valid reports whether the filter can be put in a selector.
func (f ProfileFilter) Valid() bool {
	return (f.Pod == "" || ValidLabel(f.Pod)) && (f.Node == "" || ValidLabel(f.Node)) && (f.TraceID == "" || ValidTraceID(f.TraceID)) &&
		(f.Baseline == "" || f.Baseline == "previous" || f.Baseline == "day" || f.Baseline == "week")
}

// baselineStart is where the comparison period starts.
func (f ProfileFilter) baselineStart(start time.Time, length time.Duration) time.Time {
	switch f.Baseline {
	case "day":
		return start.Add(-24 * time.Hour)
	case "week":
		return start.Add(-7 * 24 * time.Hour)
	}
	return start.Add(-length)
}

func (f ProfileFilter) selector(w Workspace, service string) string {
	parts := []string{strings.TrimSuffix(profileSelector(w, service), "}")}
	if f.Pod != "" {
		parts = append(parts, "pod="+quote(f.Pod))
	}
	if f.Node != "" {
		parts = append(parts, "node="+quote(f.Node))
	}
	if f.TraceID != "" {
		parts = append(parts, "trace_id="+quote(strings.ToLower(f.TraceID)))
	}
	return strings.Join(parts, ",") + "}"
}

func validLabels(values []string) []string {
	out := []string{}
	for _, value := range values {
		if ValidLabel(value) {
			out = append(out, value)
		}
	}
	sort.Strings(out)
	return out
}

// Profiling is the profiling overview: which services have profiles, and
// their CPU over the range.
type Profiling struct {
	Workspace   Workspace     `json:"workspace"`
	Range       string        `json:"range"`
	GeneratedAt time.Time     `json:"generated_at"`
	Services    []string      `json:"services"`
	CPU         []NamedSeries `json:"cpu"`
	// Types are the profile types the workspace sends, in ProfileTypes order.
	Types []ProfileType `json:"types"`
	// Namespaces names each service's namespace where its spans say so.
	Namespaces map[string]string `json:"namespaces"`
	// Kinds is each service's ServiceKind, so the page can lead with
	// applications instead of the telemetry stack profiling itself.
	Kinds map[string]string `json:"kinds"`
}

// ErrProfilesUnavailable means the service was built without a Pyroscope reader.
var ErrProfilesUnavailable = errors.New("artemis: profiles are not configured")

func profileSelector(w Workspace, service string) string {
	parts := []string{"cluster=" + quote(w.Cluster), "project=" + quote(w.Project)}
	if service != "" {
		parts = append(parts, "service_name="+quote(service))
	}
	return "{" + strings.Join(parts, ",") + "}"
}

// cpuCores turns CPU nanoseconds per step into cores.
func cpuCores(series []Series, step time.Duration) []NamedSeries {
	return named(series, "service_name", 1/(step.Seconds()*1e9))
}

// Profiling is read through shared (shared.go).
func (s *Service) Profiling(ctx context.Context, w Workspace, r Range) (*Profiling, error) {
	key := "profiling|" + w.Key() + "|" + r.Key
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.profilingRead(ctx, w, r) })
	if err != nil {
		return nil, err
	}
	return value.(*Profiling), nil
}

func (s *Service) profilingRead(ctx context.Context, w Workspace, r Range) (*Profiling, error) {
	if s.pf == nil {
		return nil, ErrProfilesUnavailable
	}
	end := s.endOf(r)
	start := end.Add(-r.Duration)
	var (
		names, types []string
		series       []Series
	)
	err := parallel(
		func() error {
			// Which types exist is a nicety: CPU alone when Pyroscope cannot say.
			types, _ = s.pf.ProfileLabelValues(ctx, "__profile_type__", profileSelector(w, ""), start, end)
			return nil
		},
		func() (err error) {
			names, err = s.pf.ProfileLabelValues(ctx, "service_name", profileSelector(w, ""), start, end)
			return
		},
		func() (err error) {
			series, err = s.pf.ProfileSeries(ctx, cpuProfile, profileSelector(w, ""), "service_name", r.Step, start, end)
			return
		},
	)
	if err != nil {
		return nil, err
	}
	out := &Profiling{Workspace: w, Range: r.Key, GeneratedAt: end.UTC(), Services: []string{}, CPU: cpuCores(series, r.Step), Types: []ProfileType{}, Namespaces: map[string]string{}, Kinds: map[string]string{}}
	// A nicety on top of the profiles: they stay readable without it.
	if overview, err := s.Overview(ctx, w, r); err == nil {
		for _, row := range overview.Services {
			if row.Namespace != "" {
				out.Namespaces[row.Name] = row.Namespace
			}
		}
	}
	for _, t := range ProfileTypes {
		if t.id == cpuProfile || contains(types, t.id) {
			out.Types = append(out.Types, t)
		}
	}
	for _, name := range names {
		if ValidLabel(name) {
			out.Services = append(out.Services, name)
		}
	}
	sort.Strings(out.Services)
	for _, name := range out.Services {
		out.Kinds[name] = ServiceKind(name, out.Namespaces[name])
	}
	return out, nil
}

// maxFlameNodes keeps the flame graph readable and the response small.
const maxFlameNodes = 4096

// flameNodes turns Pyroscope's delta-encoded levels into absolute boxes.
func flameNodes(f *Flamebearer) []FlameNode {
	nodes := []FlameNode{}
	for level, values := range f.Levels {
		var x int64
		for i := 0; i+3 < len(values); i += 4 {
			x += values[i]
			nodes = append(nodes, FlameNode{Level: level, Start: x, Total: values[i+1], Self: values[i+2], Name: nameIndex(values[i+3], len(f.Names))})
			x += values[i+1]
		}
	}
	return nodes
}

// nameIndex is v as an index into n names, or -1 when it is outside them.
func nameIndex(v int64, n int) int {
	if v < 0 || v >= int64(n) {
		return -1
	}
	return int(v)
}

// selfByName sums each function's self time, and its total counting only the
// outermost call of a recursive function so a total cannot pass 100%.
func selfByName(f *Flamebearer, nodes []FlameNode) (self, total map[string]int64) {
	self, total = map[string]int64{}, map[string]int64{}
	parents := make([]int, len(nodes))
	cursor := 0 // first node of the level above
	for i, n := range nodes {
		parents[i] = -1
		if i > 0 && n.Level != nodes[i-1].Level {
			for cursor < i && nodes[cursor].Level < n.Level-1 {
				cursor++
			}
		}
		for j := cursor; j < i && nodes[j].Level == n.Level-1; j++ {
			if nodes[j].Start+nodes[j].Total > n.Start {
				if nodes[j].Start <= n.Start {
					parents[i] = j
				}
				cursor = j
				break
			}
		}
	}
	nameOf := func(n FlameNode) string {
		if n.Name < 0 || n.Name >= len(f.Names) {
			return ""
		}
		return f.Names[n.Name]
	}
	for i, n := range nodes {
		name := nameOf(n)
		if name == "" || n.Level == 0 {
			continue
		}
		self[name] += n.Self
		nested := false
		for p := parents[i]; p >= 0 && !nested; p = parents[p] {
			nested = nameOf(nodes[p]) == name
		}
		if !nested {
			total[name] += n.Total
		}
	}
	return self, total
}

// throttlePct is the share of CPU periods the pods spent throttled by their limit.
func (s *Service) throttlePct(ctx context.Context, w Workspace, pods []string, r Range, end time.Time) *float64 {
	if len(pods) == 0 {
		return nil
	}
	if len(pods) > 30 {
		pods = pods[:30]
	}
	quoted := make([]string, len(pods))
	for i, pod := range pods {
		quoted[i] = regexp.QuoteMeta(pod)
	}
	match := "{cluster=" + quote(w.Cluster) + ",pod=~" + quote(strings.Join(quoted, "|")) + "}"
	window := promDuration(r.Duration)
	samples, err := s.q.Query(ctx, fmt.Sprintf("100 * sum(rate(container_cpu_cfs_throttled_periods_total%s[%s])) / sum(rate(container_cpu_cfs_periods_total%s[%s]))", match, window, match, window), end)
	if err != nil || len(samples) == 0 {
		return nil
	}
	return number(samples[0].Value)
}

// ProfileOf returns a service's merged CPU profile over the range.
func (s *Service) ProfileOf(ctx context.Context, w Workspace, r Range, service string) (*Profile, error) {
	return s.ProfileOfType(ctx, w, r, service, "cpu")
}

// ProfileOfType returns a service's merged profile of one type over the range,
// with each function's self share against the previous range of the same
// length. The type must be one of ProfileTypes the workspace sends.
func (s *Service) ProfileOfType(ctx context.Context, w Workspace, r Range, service, kind string) (*Profile, error) {
	return s.ProfileFor(ctx, w, r, service, kind, ProfileFilter{})
}

// ProfileFor is ProfileOfType narrowed by a filter.
func (s *Service) ProfileFor(ctx context.Context, w Workspace, r Range, service, kind string, f ProfileFilter) (*Profile, error) {
	if s.pf == nil {
		return nil, ErrProfilesUnavailable
	}
	if !ValidLabel(service) {
		return nil, ErrUnknownService
	}
	overview, err := s.Profiling(ctx, w, r)
	if err != nil {
		return nil, err
	}
	known := false
	for _, name := range overview.Services {
		known = known || name == service
	}
	if !known {
		return nil, ErrUnknownService
	}
	pt, ok := profileTypeOf(kind)
	sent := false
	for _, t := range overview.Types {
		sent = sent || t.Key == pt.Key
	}
	if !ok || !sent || !f.Valid() {
		return nil, ErrInvalidQuery
	}
	key := fmt.Sprintf("profile|%s|%s|%s|%s|%q|%q|%q|%q", w.Key(), r.Key, service, pt.Key, f.Pod, f.Node, f.TraceID, f.Baseline)
	if value, ok := s.cached(key); ok {
		return value.(*Profile), nil
	}
	end := s.endOf(r)
	start := end.Add(-r.Duration)
	selector := f.selector(w, service)
	baselineFrom := f.baselineStart(start, r.Duration)
	var current, baseline *Flamebearer
	var pods, hosts []string
	var over []Series
	err = parallel(
		func() (err error) {
			current, err = s.pf.ProfileMerge(ctx, pt.id, selector, start, end, maxFlameNodes)
			return
		},
		func() (err error) {
			baseline, err = s.pf.ProfileMerge(ctx, pt.id, selector, baselineFrom, baselineFrom.Add(r.Duration), maxFlameNodes)
			return
		},
		func() error {
			// The chart is a nicety too.
			over, _ = s.pf.ProfileSeries(ctx, pt.id, selector, "service_name", r.Step, start, end)
			return nil
		},
		func() error {
			// The pickers are a nicety: without them the profile still shows.
			pods, _ = s.pf.ProfileLabelValues(ctx, "pod", profileSelector(w, service), start, end)
			return nil
		},
		func() error {
			hosts, _ = s.pf.ProfileLabelValues(ctx, "node", profileSelector(w, service), start, end)
			return nil
		},
	)
	if err != nil {
		return nil, err
	}
	nodes := flameNodes(current)
	out := &Profile{Workspace: w, Range: r.Key, GeneratedAt: end.UTC(), Service: service, Names: current.Names, Nodes: nodes,
		Total: current.Total, Functions: []FunctionRow{}, Type: pt, Diff: map[string]float64{}, Baseline: f.Baseline, Pods: validLabels(pods), Hosts: validLabels(hosts)}
	if out.Baseline == "" {
		out.Baseline = "previous"
	}
	out.Seconds = r.Duration.Seconds()
	out.Series = []NamedSeries{}
	for _, line := range named(over, "service_name", 1/r.Step.Seconds()) {
		line.Name = pt.Label
		out.Series = append(out.Series, line)
	}
	out.ThrottlePct = s.throttlePct(ctx, w, out.Pods, r, end)
	if baseline != nil {
		out.BaselineTotal = baseline.Total
	}
	for _, line := range overview.CPU {
		if line.Name == service && pt.id == cpuProfile && f.Pod == "" && f.Node == "" && f.TraceID == "" {
			out.CPU = []NamedSeries{{Name: "CPU", Points: line.Points}}
		}
	}
	if current.Total > 0 {
		self, total := selfByName(current, nodes)
		var baseSelf map[string]int64
		if baseline != nil && baseline.Total > 0 {
			baseSelf, _ = selfByName(baseline, flameNodes(baseline))
		}
		seconds := r.Duration.Seconds()
		if baseSelf != nil {
			for name, v := range self {
				change := 100*float64(v)/float64(current.Total) - 100*float64(baseSelf[name])/float64(baseline.Total)
				if math.Abs(change) >= 0.1 {
					out.Diff[name] = math.Round(change*100) / 100
				}
			}
		}
		for name, v := range self {
			if v == 0 {
				continue
			}
			row := FunctionRow{Name: name, SelfPct: 100 * float64(v) / float64(current.Total), TotalPct: 100 * float64(total[name]) / float64(current.Total),
				SelfCores: float64(v) / 1e9 / seconds}
			if baseSelf != nil {
				pct := 100 * float64(baseSelf[name]) / float64(baseline.Total)
				row.BaselinePct = &pct
			}
			out.Functions = append(out.Functions, row)
		}
		sort.Slice(out.Functions, func(i, j int) bool { return out.Functions[i].SelfPct > out.Functions[j].SelfPct })
		if len(out.Functions) > 30 {
			out.Functions = out.Functions[:30]
		}
	}
	s.remember(key, out)
	return out, nil
}
