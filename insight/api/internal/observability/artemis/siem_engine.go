package artemis

import (
	"context"
	"fmt"
	"log/slog"
	"regexp"
	"slices"
	"sort"
	"strings"
	"time"
)

// How detection rules read. One evaluation covers one window (Start, End] of
// a rule; the runner (siem_rule_runner.go) walks the windows after a rule's
// cursor and stores what they find.

type siemLogReader interface {
	LokiStreams(ctx context.Context, query string, start, end time.Time, limit int) ([]LogStream, error)
	LokiVector(ctx context.Context, query string, at time.Time) ([]Sample, error)
	LokiMatrix(ctx context.Context, query string, start, end time.Time, step time.Duration) ([]Series, error)
}

type siemMetricReader interface {
	Query(ctx context.Context, expr string, at time.Time) ([]Sample, error)
}

// siemSeenReader answers what a new-value rule has already seen.
type siemSeenReader interface {
	SiemSeen(ctx context.Context, rule string, scopes []string) (map[string]*siemKnown, error)
}

// siemKnown is what a new-value rule knows of one host, server or workload:
// since when it learns there, and the values it saw.
type siemKnown struct {
	Since  time.Time
	Values map[string]bool
}

// siemWindow is one evaluation: what happened in (Start, End].
type siemWindow struct{ Start, End time.Time }

// siemResult is what one window of a rule found; Seen are the values a
// new-value rule remembers once the hits are stored.
type siemResult struct {
	Hits []siemHit
	Seen []siemSeenValue
}

type siemSeenValue struct {
	Scope, Value string
	At           time.Time
}

const (
	siemMaxFiring   = 20   // targets one window fires on; more wait for the next window
	siemSampleRead  = 10   // targets whose lines are read for samples
	siemSampleLines = 5    // lines read per target
	siemValueLines  = 5000 // lines a new-value or sequence rule reads per window
	siemReadTimeout = 30 * time.Second
)

type siemEngine struct {
	logs     siemLogReader
	metrics  siemMetricReader
	exploits ExploitReader
	seen     siemSeenReader
	// threatReads are the agent detections read in this pass, by window.
	threatReads map[string][]siemHit
	// watchedReads are the hosts, servers and workloads heard from, by read.
	watchedReads map[string][]siemSeenValue
	// azure is Azure's activity log, azureTargets what the workspaces checked.
	azure        siemAzureReader
	azureTargets []siemAzureTarget
	azureReads   map[string][]AzureActivity
	// signIns is Entra ID's sign-in log.
	signIns     siemSignInReader
	signInReads map[string][]AzureSignIn
}

func (e *siemEngine) evaluate(ctx context.Context, r *SiemDetectionRule, scope siemScope, win siemWindow) (siemResult, error) {
	var (
		hits []siemHit
		err  error
	)
	switch r.Kind {
	case siemThreshold:
		if siemReadsAzure(r.Source) {
			hits, err = e.azureHits(ctx, r, win)
			break
		}
		hits, err = e.threshold(ctx, r, scope, win)
	case siemNewValue:
		return e.newValue(ctx, r, scope, win)
	case siemSequence:
		hits, err = e.loginAfterFailures(ctx, r, scope, win)
	case siemCorrelation:
		hits, err = e.correlate(ctx, r, scope, win)
	case siemVolume:
		hits, err = e.sentMore(ctx, r, scope, win)
	case siemDrift:
		hits, err = e.drift(ctx, r, scope, win)
	default:
		err = fmt.Errorf("artemis: unknown rule kind %q", r.Kind)
	}
	return siemResult{Hits: hits}, err
}

func readCtx(ctx context.Context) (context.Context, context.CancelFunc) {
	return context.WithTimeout(ctx, siemReadTimeout)
}

// --- Threshold: N matching lines per target in a window ---

type siemCount struct {
	target   siemTarget
	count    float64
	pods     []string
	instance string
}

// countTargets adds a metric answer up per target; a workload sums its pods.
func countTargets(src SiemSource, samples []Sample) map[siemTarget]*siemCount {
	out := map[siemTarget]*siemCount{}
	for _, s := range samples {
		t, ok := src.targetOf(s.Labels)
		if !ok {
			continue
		}
		c := out[t]
		if c == nil {
			c = &siemCount{target: t, instance: s.Labels["instance"]}
			out[t] = c
		}
		c.count += s.Value
		if p := s.Labels["pod"]; p != "" && len(c.pods) < 10 {
			c.pods = append(c.pods, p)
		}
	}
	return out
}

// narrowTo are the matchers that read one target's lines.
func narrowTo(src SiemSource, c *siemCount) []string {
	out := []string{"cluster=" + quote(c.target.Cluster)}
	switch src.Scope {
	case "host":
		return append(out, "node="+quote(c.target.Node))
	case "database":
		out = append(out, "namespace="+quote(c.target.Namespace))
		if c.instance != "" {
			out = append(out, "instance="+quote(c.instance))
		}
		return out
	}
	out = append(out, "namespace="+quote(c.target.Namespace))
	if len(c.pods) > 0 {
		quoted := make([]string, len(c.pods))
		for i, p := range c.pods {
			quoted[i] = regexp.QuoteMeta(p)
		}
		out = append(out, "pod=~"+quote(strings.Join(quoted, "|")))
	}
	return out
}

func (e *siemEngine) threshold(ctx context.Context, r *SiemDetectionRule, scope siemScope, win siemWindow) ([]siemHit, error) {
	src, _ := siemSourceOf(r.Source)
	stream, err := r.streamQuery(scope)
	if err != nil {
		return nil, err
	}
	q := fmt.Sprintf("sum by (%s) (count_over_time(%s [%s]))", strings.Join(src.groupLabels(), ", "), stream, promDuration(win.End.Sub(win.Start)))
	rctx, cancel := readCtx(ctx)
	samples, err := e.logs.LokiVector(rctx, q, win.End)
	cancel()
	if err != nil {
		return nil, err
	}
	fired := []*siemCount{}
	for _, c := range countTargets(src, samples) {
		if c.count >= float64(r.Threshold) {
			fired = append(fired, c)
		}
	}
	sort.Slice(fired, func(i, j int) bool {
		if fired[i].count != fired[j].count {
			return fired[i].count > fired[j].count
		}
		return fired[i].target.Workload < fired[j].target.Workload
	})
	if len(fired) > siemMaxFiring {
		fired = fired[:siemMaxFiring]
	}
	hits := []siemHit{}
	for i, c := range fired {
		head := c.target.hit(r, win.End)
		head.Count = c.count
		if i >= siemSampleRead {
			hits = append(hits, head)
			continue
		}
		narrowed, err := r.streamQuery(scope, narrowTo(src, c)...)
		var streams []LogStream
		if err == nil {
			rctx, cancel := readCtx(ctx)
			streams, err = e.logs.LokiStreams(rctx, narrowed, win.Start.Add(time.Nanosecond), win.End, siemSampleLines)
			cancel()
		}
		lines := linesOf(streams, siemSampleLines)
		if err != nil || len(lines) == 0 {
			// Samples are best effort; the count is what fired.
			hits = append(hits, head)
			continue
		}
		for j, l := range lines {
			h := head
			h.withLine(l)
			if j > 0 {
				h.Count, h.sampleOnly = 0, true
			}
			hits = append(hits, h)
		}
	}
	return hits, nil
}

// siemLine is a line with its stream's labels.
type siemLine struct {
	LogEntry
	Labels map[string]string
}

// linesOf flattens streams, newest first, at most max.
func linesOf(streams []LogStream, max int) []siemLine {
	out := []siemLine{}
	for _, s := range streams {
		for _, l := range s.Lines {
			out = append(out, siemLine{LogEntry: l, Labels: s.Labels})
		}
	}
	sort.SliceStable(out, func(i, j int) bool { return out[i].Time.After(out[j].Time) })
	if max > 0 && len(out) > max {
		out = out[:max]
	}
	return out
}

// hit is a detection of rule r on the target at t.
func (t siemTarget) hit(r *SiemDetectionRule, at time.Time) siemHit {
	return siemHit{At: at, Cluster: t.Cluster, Project: t.Project, Namespace: t.Namespace, Workload: t.Workload, Node: t.Node,
		Rule: r.ID, Severity: r.Severity}
}

// withLine makes the hit carry a line as its sample, and what the line names.
func (h *siemHit) withLine(l siemLine) {
	h.At = l.Time
	if p := l.Labels["pod"]; p != "" {
		h.Pod = p
	}
	if n := l.Labels["node"]; n != "" {
		h.Node = n
	}
	h.Line = clipLine(l.Line, siemLineN)
	h.IPs, h.Users, h.Paths = lineEntities(l.Line)
}

// --- New value: a value not seen there in the last 7 days ---

type siemValue struct {
	target       siemTarget
	scope, value string
	count        float64
	line         siemLine
}

func (t siemTarget) scopeKey() string {
	return t.Cluster + "/" + t.Namespace + "/" + t.Workload
}

var siemValueSafe = regexp.MustCompile(`^[A-Za-z0-9._@$\\-]{1,64}$`)

// siemValueReads bounds the lines read back for new values in one pass.
const siemValueReads = 10

// accountName is a Windows account without its domain.
func accountName(v string) string { return v[strings.LastIndexByte(v, '\\')+1:] }

// values reads the rule's values in (start, end]: a logfmt field counted by
// the log store, or a line pattern read in Go.
func (e *siemEngine) values(ctx context.Context, r *SiemDetectionRule, scope siemScope, start, end time.Time) ([]siemValue, error) {
	if r.remote != "" {
		return e.destinations(ctx, r, scope, start, end)
	}
	if r.Source == siemAzureSource {
		return e.azureValues(ctx, r, start, end)
	}
	if r.Source == siemSignInSource {
		return e.signInValues(ctx, r, start, end)
	}
	src, _ := siemSourceOf(r.Source)
	stream, err := r.streamQuery(scope)
	if err != nil {
		return nil, err
	}
	out := []siemValue{}
	if r.valueField != "" {
		labels := append(src.readLabels(), r.valueField)
		q := fmt.Sprintf(`sum by (%s) (count_over_time(%s | logfmt %s | __error__="" [%s]))`,
			strings.Join(labels, ", "), stream, r.valueField, promDuration(end.Sub(start)))
		rctx, cancel := readCtx(ctx)
		samples, err := e.logs.LokiVector(rctx, q, end)
		cancel()
		if err != nil {
			return nil, err
		}
		// One user shows up in several kinds of lines.
		index := map[string]int{}
		for _, s := range samples {
			t, ok := src.targetOf(s.Labels)
			v := s.Labels[r.valueField]
			if !ok || !siemValueSafe.MatchString(v) {
				continue
			}
			valueScope := src.seenScope(t, s.Labels)
			key := valueScope + "\x00" + v
			if i, seen := index[key]; seen {
				out[i].count += s.Value
				continue
			}
			index[key] = len(out)
			out = append(out, siemValue{target: t, scope: valueScope, value: v, count: s.Value,
				line: siemLine{LogEntry: LogEntry{Time: end, Line: r.valueField + "=" + v}, Labels: s.Labels}})
		}
		return out, nil
	}
	rctx, cancel := readCtx(ctx)
	streams, err := e.logs.LokiStreams(rctx, stream, start.Add(time.Nanosecond), end, siemValueLines)
	cancel()
	if err != nil {
		return nil, err
	}
	index := map[string]int{}
	for _, l := range linesOf(streams, 0) {
		m := r.valuePattern.FindStringSubmatch(l.Line)
		if m == nil || !siemValueSafe.MatchString(m[1]) {
			continue
		}
		t, ok := src.targetOf(l.Labels)
		if !ok {
			continue
		}
		scope := src.seenScope(t, l.Labels)
		key := scope + "\x00" + m[1]
		if i, seen := index[key]; seen {
			out[i].count++
			continue
		}
		index[key] = len(out)
		out = append(out, siemValue{target: t, scope: scope, value: m[1], count: 1, line: l})
	}
	return out, nil
}

// flowSelector picks the connections workloads opened; the agent leaves the
// namespace empty for a host's own processes.
func flowSelector(scope siemScope, matchers ...string) (string, error) {
	return flowSelectorOf("unified_pixie_conn_active", scope, matchers...)
}

// flowSelectorOf is flowSelector over another metric of the connections.
func flowSelectorOf(metric string, scope siemScope, matchers ...string) (string, error) {
	m := append([]string{`src_namespace!=""`}, matchers...)
	if !scope.all() {
		if len(scope.Namespaces) == 0 {
			return "", errNoScope
		}
		quoted := make([]string, len(scope.Namespaces))
		for i, ns := range scope.Namespaces {
			quoted[i] = regexp.QuoteMeta(ns)
		}
		m = append(m, "cluster="+quote(scope.Cluster), "src_namespace=~"+quote(strings.Join(quoted, "|")))
	}
	return metricSelector(metric, m...), nil
}

// flowTargets are the workloads with matching connections in (start, end].
func (e *siemEngine) flowTargets(ctx context.Context, scope siemScope, start, end time.Time, matchers ...string) ([]siemTarget, error) {
	if e.metrics == nil {
		return nil, nil
	}
	sel, err := flowSelector(scope, matchers...)
	if err != nil {
		return nil, err
	}
	rctx, cancel := readCtx(ctx)
	defer cancel()
	samples, err := e.metrics.Query(rctx, fmt.Sprintf("group by (cluster, src_namespace, src_pod) (last_over_time(%s[%s]))", sel, promDuration(end.Sub(start))), end)
	if err != nil {
		return nil, err
	}
	out, seen := []siemTarget{}, map[siemTarget]bool{}
	for _, s := range samples {
		if t, _, ok := flowTarget(s.Labels); ok && !seen[t] {
			seen[t] = true
			out = append(out, t)
		}
	}
	return out, nil
}

// destinations: the workloads that opened connections to r.remote.
func (e *siemEngine) destinations(ctx context.Context, r *SiemDetectionRule, scope siemScope, start, end time.Time) ([]siemValue, error) {
	targets, err := e.flowTargets(ctx, scope, start, end, `role="client"`, "remote_service="+quote(r.remote))
	if err != nil {
		return nil, err
	}
	says := map[string]string{"unresolved": "a private address outside the cluster", "external": "an internet address"}[r.remote]
	out := []siemValue{}
	for _, t := range targets {
		out = append(out, siemValue{target: t, scope: t.scopeKey(), value: r.remote, count: 1,
			line: siemLine{LogEntry: LogEntry{Time: end, Line: t.Namespace + "/" + t.Workload + " opened connections to " + says}}})
	}
	return out, nil
}

// watched are the hosts, servers or workloads the rule's source heard from in
// (start, end], whatever they said, each with the empty value that marks its
// scope as known. Without it a host where nobody had ever logged in was
// unknown at its first login, and only began to learn.
func (e *siemEngine) watched(ctx context.Context, r *SiemDetectionRule, scope siemScope, start, end time.Time) ([]siemSeenValue, error) {
	key := strings.Join([]string{r.Source, scope.Cluster, scope.Project, start.Format(time.RFC3339Nano), end.Format(time.RFC3339Nano)}, "|")
	if known, ok := e.watchedReads[key]; ok {
		return known, nil
	}
	src, _ := siemSourceOf(r.Source)
	targets, sessions := []siemTarget{}, []siemSeenValue{}
	if r.Source == siemAzureSource {
		for _, t := range e.azureTargets {
			targets = append(targets, t.target(t.item.Name))
		}
	} else if r.Source == siemSignInSource {
		targets = e.signInTargets()
	} else if r.remote != "" {
		var err error
		if targets, err = e.flowTargets(ctx, scope, start, end); err != nil {
			return nil, err
		}
	} else {
		// The source's lines, without what the rule looks for in them.
		all := SiemDetectionRule{Source: r.Source}
		stream, err := all.streamQuery(scope)
		if err != nil {
			return nil, err
		}
		rctx, cancel := readCtx(ctx)
		samples, err := e.logs.LokiVector(rctx, fmt.Sprintf("sum by (%s) (count_over_time(%s [%s]))",
			strings.Join(src.readLabels(), ", "), stream, promDuration(end.Sub(start))), end)
		cancel()
		if err != nil {
			return nil, err
		}
		for _, s := range samples {
			t, ok := src.targetOf(s.Labels)
			if !ok {
				continue
			}
			if key := src.seenScope(t, s.Labels); key != t.scopeKey() {
				sessions = append(sessions, siemSeenValue{Scope: key, At: end})
			}
			if !slices.Contains(targets, t) {
				targets = append(targets, t)
			}
		}
	}
	out := sessions
	for _, t := range targets {
		out = append(out, siemSeenValue{Scope: t.scopeKey(), At: end})
	}
	if e.watchedReads == nil {
		e.watchedReads = map[string][]siemSeenValue{}
	}
	e.watchedReads[key] = out
	return out, nil
}

func (e *siemEngine) newValue(ctx context.Context, r *SiemDetectionRule, scope siemScope, win siemWindow) (siemResult, error) {
	values, err := e.values(ctx, r, scope, win.Start, win.End)
	if err != nil {
		return siemResult{}, err
	}
	watched, err := e.watched(ctx, r, scope, win.Start, win.End)
	if err != nil {
		return siemResult{}, err
	}
	res := siemResult{Seen: watched}
	if len(values) == 0 {
		return res, nil
	}
	scopes := []string{}
	for _, v := range values {
		scopes = append(scopes, v.scope)
	}
	known, err := e.seen.SiemSeen(ctx, r.ID, scopes)
	if err != nil {
		return siemResult{}, err
	}
	reads := 0
	for _, v := range values {
		res.Seen = append(res.Seen, siemSeenValue{Scope: v.scope, Value: v.value, At: v.line.Time})
		k := known[v.scope]
		// A host or server seen for the first time starts learning now.
		if k == nil || win.End.Sub(k.Since) < siemLearning || k.Values[v.value] {
			continue
		}
		k.Values[v.value] = true
		h := v.target.hit(r, win.End)
		h.withLine(v.line)
		if r.valueField != "" && reads < siemValueReads {
			reads++
			e.addLine(ctx, r, scope, win, v, &h)
		}
		h.Count = v.count
		switch r.valueIs {
		case "":
			h.Users = append([]string{accountName(v.value)}, slices.DeleteFunc(h.Users, func(u string) bool { return u == accountName(v.value) })...)
		case valueProgram:
			h.Binary = v.value
		}
		res.Hits = append(res.Hits, h)
	}
	return res, nil
}

// addLine gives the hit of a value that was only counted a line that has it,
// and the addresses its lines name: where a new database user came from. The
// hit stands without them.
func (e *siemEngine) addLine(ctx context.Context, r *SiemDetectionRule, scope siemScope, win siemWindow, v siemValue, h *siemHit) {
	stream, err := r.streamQuery(scope)
	if err != nil {
		return
	}
	q := fmt.Sprintf("%s | logfmt %s | %s=%s", stream, r.valueField, r.valueField, quote(v.value))
	if instance := v.line.Labels["instance"]; instance != "" {
		q += " | instance=" + quote(instance)
	}
	rctx, cancel := readCtx(ctx)
	defer cancel()
	streams, err := e.logs.LokiStreams(rctx, q, win.Start.Add(time.Nanosecond), win.End, 50)
	if err != nil {
		slog.Default().WarnContext(ctx, "observability: lines of a new value", slog.String("rule", r.ID), slog.String("cause", err.Error()))
		return
	}
	lines := linesOf(streams, 0)
	if len(lines) == 0 {
		return
	}
	h.withLine(lines[0])
	for _, l := range lines[1:] {
		ips, _, _ := lineEntities(l.Line)
		for _, ip := range ips {
			if !slices.Contains(h.IPs, ip) && len(h.IPs) < siemMaxEntities {
				h.IPs = append(h.IPs, ip)
			}
		}
	}
}

// learn reads the 7 days before end a day at a time, so a rule seen for the
// first time knows what is usual at once instead of learning for a week.
func (e *siemEngine) learn(ctx context.Context, r *SiemDetectionRule, scope siemScope, end time.Time) ([]siemSeenValue, error) {
	// What reported a week ago has been watched for a week, even if it never
	// showed a value.
	oldest := end.Add(-siemLearning)
	watched, err := e.watched(ctx, r, scope, oldest, oldest.Add(24*time.Hour))
	if err != nil {
		return nil, err
	}
	out := append([]siemSeenValue{}, watched...)
	for day := 0; day < 7; day++ {
		to := end.Add(-time.Duration(day) * 24 * time.Hour)
		values, err := e.values(ctx, r, scope, to.Add(-24*time.Hour), to)
		if err != nil {
			return nil, err
		}
		for _, v := range values {
			out = append(out, siemSeenValue{Scope: v.scope, Value: v.value, At: v.line.Time})
		}
	}
	return out, nil
}

// --- Sequence: a login after repeated failures ---

type loginEvent struct {
	at       time.Time
	ok       bool
	ip, user string
	line     siemLine
	target   siemTarget
}

func (e *siemEngine) loginAfterFailures(ctx context.Context, r *SiemDetectionRule, scope siemScope, win siemWindow) ([]siemHit, error) {
	src, _ := siemSourceOf(r.Source)
	stream, err := r.streamQuery(scope)
	if err != nil {
		return nil, err
	}
	rctx, cancel := readCtx(ctx)
	streams, err := e.logs.LokiStreams(rctx, stream, win.Start.Add(-r.lookback), win.End, siemValueLines)
	cancel()
	if err != nil {
		return nil, err
	}
	byFrom := map[string][]loginEvent{}
	for _, l := range linesOf(streams, 0) {
		t, ok := src.targetOf(l.Labels)
		if !ok {
			continue
		}
		ev := loginEvent{at: l.Time, line: l, target: t}
		ev.ok = r.login.ok.MatchString(l.Line)
		if !ev.ok && !r.login.failed.MatchString(l.Line) {
			continue
		}
		if m := r.login.from.FindStringSubmatch(l.Line); m != nil {
			ev.ip = m[1]
		}
		if m := r.login.user.FindStringSubmatch(l.Line); m != nil {
			ev.user = m[1]
		}
		if ev.ip == "" {
			continue
		}
		key := t.scopeKey() + "\x00" + ev.ip
		byFrom[key] = append(byFrom[key], ev)
	}
	hits := []siemHit{}
	for _, events := range byFrom {
		sort.Slice(events, func(i, j int) bool { return events[i].at.Before(events[j].at) })
		for i, ev := range events {
			if !ev.ok || !ev.at.After(win.Start) || ev.at.After(win.End) {
				continue
			}
			fails := []siemLine{}
			for _, before := range events[:i] {
				if !before.ok && !before.at.Before(ev.at.Add(-r.lookback)) {
					fails = append(fails, before.line)
				}
			}
			if len(fails) < r.Threshold {
				continue
			}
			h := ev.target.hit(r, ev.at)
			h.withLine(ev.line)
			h.IPs, h.Users = []string{ev.ip}, []string{ev.user}
			hits = append(hits, h)
			for j := len(fails) - 1; j >= 0 && j >= len(fails)-(siemSampleLines-1); j-- {
				s := ev.target.hit(r, fails[j].Time)
				s.withLine(fails[j])
				s.sampleOnly = true
				hits = append(hits, s)
			}
		}
	}
	return hits, nil
}

// --- Correlation: agent detections and what is known of their workloads ---

// threats are the agent's detections in (start, end], read once a pass.
func (e *siemEngine) threats(ctx context.Context, scope siemScope, start, end time.Time) ([]siemHit, error) {
	key := scope.Cluster + "|" + start.Format(time.RFC3339Nano) + "|" + end.Format(time.RFC3339Nano)
	if hits, ok := e.threatReads[key]; ok {
		return hits, nil
	}
	sel := []string{"source=" + quote(siemSource)}
	if !scope.all() {
		sel = append([]string{"cluster=" + quote(scope.Cluster)}, sel...)
	}
	rctx, cancel := readCtx(ctx)
	streams, err := e.logs.LokiStreams(rctx, "{"+strings.Join(sel, ", ")+"}", start.Add(time.Nanosecond), end, siemValueLines)
	cancel()
	if err != nil {
		return nil, err
	}
	hits := []siemHit{}
	for _, s := range streams {
		for _, line := range s.Lines {
			if hit, ok := parseThreatLine(s.Labels, line); ok && !hit.At.After(end) {
				hits = append(hits, hit)
			}
		}
	}
	if e.threatReads == nil {
		e.threatReads = map[string][]siemHit{}
	}
	e.threatReads[key] = hits
	return hits, nil
}

// siemQuietRule is the agent's "new program" detection: alone it is a
// baseline notice, so correlations leave it out.
const siemQuietRule = "TD-006"

func (e *siemEngine) correlate(ctx context.Context, r *SiemDetectionRule, scope siemScope, win siemWindow) ([]siemHit, error) {
	all, err := e.threats(ctx, scope, win.End.Add(-r.lookback), win.End)
	if err != nil {
		return nil, err
	}
	switch r.ID {
	case "SE-001":
		return chained(r, all, win), nil
	case "SE-002":
		return spread(r, all, win), nil
	case "SE-003", "SE-004":
		return e.onRiskyWorkload(ctx, r, all, win)
	}
	return nil, fmt.Errorf("artemis: no correlation for %s", r.ID)
}

// relabel makes an agent detection a detection of rule r.
func relabel(r *SiemDetectionRule, h siemHit, at time.Time, sampleOnly bool) siemHit {
	h.Line = fmt.Sprintf("%s %s: %s", h.Rule, siemRuleOf(h.Rule, h.Severity).Title, h.Binary)
	h.Rule, h.Severity, h.sampleOnly = r.ID, r.Severity, sampleOnly
	if h.At.IsZero() {
		h.At = at
	}
	return h
}

// chained: different techniques on one workload within the lookback.
func chained(r *SiemDetectionRule, all []siemHit, win siemWindow) []siemHit {
	byWorkload := map[siemKey][]siemHit{}
	for _, h := range all {
		if h.Rule == siemQuietRule {
			continue
		}
		k := siemKey{h.Cluster, h.Namespace, h.Workload, ""}
		byWorkload[k] = append(byWorkload[k], h)
	}
	out := []siemHit{}
	for _, hits := range byWorkload {
		rules, fresh := map[string]bool{}, false
		for _, h := range hits {
			rules[h.Rule] = true
			fresh = fresh || h.At.After(win.Start)
		}
		if len(rules) < r.Threshold || !fresh {
			continue
		}
		for _, h := range hits {
			out = append(out, relabel(r, h, win.End, !h.At.After(win.Start)))
		}
	}
	return out
}

// spread: one detection on many workloads of a cluster within the lookback.
// Each workload it is on gets the signal, with its own detections only: a
// workspace sees how many others there are, never their names.
func spread(r *SiemDetectionRule, all []siemHit, win siemWindow) []siemHit {
	type group struct {
		hits      []siemHit
		workloads map[string]bool
		fresh     bool
	}
	groups := map[[2]string]*group{}
	for _, h := range all {
		if h.Rule == siemQuietRule {
			continue
		}
		k := [2]string{h.Cluster, h.Rule}
		g := groups[k]
		if g == nil {
			g = &group{workloads: map[string]bool{}}
			groups[k] = g
		}
		g.hits = append(g.hits, h)
		g.workloads[h.Namespace+"/"+h.Workload] = true
		g.fresh = g.fresh || h.At.After(win.Start)
	}
	out := []siemHit{}
	for k, g := range groups {
		if len(g.workloads) < r.Threshold || !g.fresh {
			continue
		}
		others := len(g.workloads) - 1
		for _, h := range g.hits {
			c := relabel(r, h, win.End, !h.At.After(win.Start))
			c.Line += fmt.Sprintf(" · also on %d other workloads of %s within %s", others, k[0], promDuration(r.lookback))
			out = append(out, c)
		}
	}
	return out
}

// onRiskyWorkload: high or critical detections in the window on a workload
// that carries a known-exploited vulnerability (SE-003) or is reachable from
// outside (SE-004).
func (e *siemEngine) onRiskyWorkload(ctx context.Context, r *SiemDetectionRule, all []siemHit, win siemWindow) ([]siemHit, error) {
	byWorkload := map[siemKey][]siemHit{}
	for _, h := range all {
		if h.Namespace != "" && h.At.After(win.Start) && siemSeverities[h.Severity] <= siemSeverities["high"] {
			k := siemKey{h.Cluster, h.Namespace, h.Workload, ""}
			byWorkload[k] = append(byWorkload[k], h)
		}
	}
	keys := make([]siemKey, 0, len(byWorkload))
	for k := range byWorkload {
		keys = append(keys, k)
	}
	sort.Slice(keys, func(i, j int) bool {
		return keys[i].Cluster+keys[i].Namespace+keys[i].Workload < keys[j].Cluster+keys[j].Namespace+keys[j].Workload
	})
	if len(keys) > siemMaxFiring {
		keys = keys[:siemMaxFiring]
	}
	out := []siemHit{}
	for _, k := range keys {
		var fact string
		var err error
		if r.ID == "SE-003" {
			fact, err = e.knownExploited(ctx, k, win.End)
		} else {
			fact, err = e.reachable(ctx, k, win.End)
		}
		if err != nil {
			return nil, err
		}
		if fact == "" {
			continue
		}
		for _, h := range byWorkload[k] {
			c := relabel(r, h, win.End, false)
			c.Line += " · " + fact
			out = append(out, c)
		}
	}
	return out, nil
}

// knownExploited names a known-exploited vulnerability in the workload's
// images, or "".
func (e *siemEngine) knownExploited(ctx context.Context, k siemKey, at time.Time) (string, error) {
	if e.metrics == nil || e.exploits == nil {
		return "", nil
	}
	rctx, cancel := readCtx(ctx)
	defer cancel()
	images, err := e.metrics.Query(rctx, fmt.Sprintf("max by (image_id) (last_over_time(artemis_container_image_info{cluster=%s, namespace=%s, workload=%s}[1h]))",
		quote(k.Cluster), quote(k.Namespace), quote(k.Workload)), at)
	if err != nil {
		return "", err
	}
	ids := []string{}
	for _, s := range images {
		if id := s.Labels["image_id"]; id != "" {
			ids = append(ids, regexp.QuoteMeta(id))
		}
	}
	if len(ids) == 0 {
		return "", nil
	}
	// The matcher writes CVE series once per match, so they are read through
	// its window: a bare read between two matches finds none.
	vulns, err := e.metrics.Query(rctx, fmt.Sprintf("max by (vuln) (%s)",
		fromMatcher(fmt.Sprintf(`artemis_image_vulnerability{image_id=~%s, severity=~"critical|high"}`, quote(strings.Join(ids, "|"))))), at)
	if err != nil {
		return "", err
	}
	names := []string{}
	for _, s := range vulns {
		if v := s.Labels["vuln"]; v != "" {
			names = append(names, v)
		}
	}
	if len(names) == 0 {
		return "", nil
	}
	found, sources := e.exploits.Exploits(rctx, names)
	if sources["kev"] != "ok" {
		// Not read is not "none": the run fails, so its window is read again
		// and the rule shows under Need attention.
		return "", fmt.Errorf("artemis: CISA KEV is %s", sources["kev"])
	}
	kev := []string{}
	for id, x := range found {
		if x.KEV != nil {
			kev = append(kev, id)
		}
	}
	if len(kev) == 0 {
		return "", nil
	}
	sort.Strings(kev)
	return "known-exploited " + strings.Join(kev, ", "), nil
}

// reachable says how the workload is reached from outside, or "".
func (e *siemEngine) reachable(ctx context.Context, k siemKey, at time.Time) (string, error) {
	if e.metrics == nil {
		return "", nil
	}
	rctx, cancel := readCtx(ctx)
	defer cancel()
	for _, peer := range []struct{ match, says string }{
		{`remote_service="external"`, "receives connections from the internet"},
		{fmt.Sprintf("remote_pod=~%q", ingressPeers), "receives connections through an ingress"},
	} {
		samples, err := e.metrics.Query(rctx, namespaceExposureQuery(k.Cluster, k.Namespace, peer.match), at)
		if err != nil {
			return "", err
		}
		for _, s := range samples {
			if ownerWorkload(s.Labels["owner_kind"], s.Labels["owner_name"]) == k.Workload {
				return peer.says, nil
			}
		}
	}
	return "", nil
}

// namespaceExposureQuery is exposureQuery for one namespace of any workspace.
func namespaceExposureQuery(cluster, namespace, peer string) string {
	conns := fmt.Sprintf(`label_replace(label_replace(last_over_time(unified_pixie_conn_active{cluster=%s,src_namespace=%s,role="server",%s}[%s]), "namespace", "$1", "src_namespace", "(.*)"), "pod", "$1", "src_pod", "(?:.*/)?(.*)")`,
		quote(cluster), quote(namespace), peer, promDuration(exposureWindow))
	pods := fmt.Sprintf("group by (cluster, namespace, pod) (%s)", conns)
	owners := fmt.Sprintf("max by (cluster, namespace, pod, owner_kind, owner_name) (artemis_pod_owner{cluster=%s, namespace=%s})", quote(cluster), quote(namespace))
	return fmt.Sprintf("group by (owner_kind, owner_name) (%s * on (cluster, namespace, pod) group_left () %s)", owners, pods)
}

// --- Drift: a configuration check that newly fails ---

var postureTitles = map[string]string{
	"AE-001": "privileged container", "AE-002": "container runtime socket mounted", "AE-004": "shares the host's process or IPC namespace",
	"AE-005": "writable host path mounted", "AE-006": "dangerous capability added", "AE-009": "uses the host network",
	"AE-201": "cluster-admin bound to a user or service account", "AE-202": "anonymous or unauthenticated access bound",
	"AE-203": "cluster role grants every verb or resource", "AE-204": "cluster role can read secrets",
}

func metricSelector(name string, matchers ...string) string {
	if len(matchers) == 0 {
		return name
	}
	return name + "{" + strings.Join(matchers, ", ") + "}"
}

// driftQuery: series failing now that did not fail in the 24 hours before the
// window, in clusters (and namespaces) watched 24 hours ago, so a newly
// added cluster or namespace does not look like a wave of changes.
func (r *SiemDetectionRule) driftQuery(scope siemScope, window time.Duration) string {
	m := []string{"control=~" + quote(strings.Join(r.controls, "|")), `workload_kind!="Job"`}
	watchedM := []string{}
	if !scope.all() {
		m = append(m, "cluster="+quote(scope.Cluster))
		watchedM = append(watchedM, "cluster="+quote(scope.Cluster))
	}
	by, on := "cluster, namespace, workload", "cluster, namespace"
	watched := fmt.Sprintf("group by (cluster, namespace) (max_over_time(%s[1h] offset 24h))", metricSelector("artemis_pod_tags", watchedM...))
	if r.clusterWide {
		m = append(m, `namespace=""`)
		by, on = "cluster, workload", "cluster"
		watched = fmt.Sprintf("group by (cluster) (max_over_time(%s[1h] offset 24h))", metricSelector("artemis_posture_scan_timestamp_seconds", watchedM...))
	} else {
		m = append(m, `namespace!=""`)
	}
	failing := metricSelector("artemis_posture_control_failed", m...)
	now := fmt.Sprintf("max by (%s, workload_kind, control) (%s)", by, failing)
	before := fmt.Sprintf("max by (%s, control) (max_over_time(%s[24h] offset %s))", by, failing, promDuration(window))
	return fmt.Sprintf("(%s unless on (%s, control) %s) and on (%s) %s", now, by, before, on, watched)
}

// generatedSuffix: a UUID or a hex run with a digit, at the end of a name.
var generatedSuffix = regexp.MustCompile(`^(.*?[-_.])([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}|[0-9a-f]{8,})$`)

// stableName turns "crb-062eb832…" into "crb-*"; other names stay as they are.
func stableName(name string) string {
	m := generatedSuffix.FindStringSubmatch(name)
	if m == nil || !strings.ContainsAny(m[2], "0123456789") || m[1] == "" {
		return name
	}
	return m[1] + "*"
}

func (e *siemEngine) drift(ctx context.Context, r *SiemDetectionRule, scope siemScope, win siemWindow) ([]siemHit, error) {
	if e.metrics == nil {
		return nil, nil
	}
	rctx, cancel := readCtx(ctx)
	samples, err := e.metrics.Query(rctx, r.driftQuery(scope, win.End.Sub(win.Start)), win.End)
	cancel()
	if err != nil {
		return nil, err
	}
	hits := []siemHit{}
	for _, s := range samples {
		l := s.Labels
		t := siemTarget{Cluster: l["cluster"], Namespace: l["namespace"], Workload: l["workload"]}
		if !ValidLabel(t.Cluster) || !ValidLabel(t.Workload) || (t.Namespace != "" && !ValidLabel(t.Namespace)) {
			continue
		}
		name := t.Workload
		// Objects made over and over under generated names (a binding per
		// pipeline run) join one signal instead of opening one each.
		t.Workload = stableName(name)
		h := t.hit(r, win.End)
		h.Line = fmt.Sprintf("%s %s now fails %s (%s)", l["workload_kind"], name, l["control"], postureTitles[l["control"]])
		hits = append(hits, h)
	}
	sort.Slice(hits, func(i, j int) bool { return hits[i].Line < hits[j].Line })
	if len(hits) > siemMaxFiring*5 {
		hits = hits[:siemMaxFiring*5]
	}
	return hits, nil
}
