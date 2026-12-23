package artemis

import (
	"context"
	"fmt"
	"math"
	"net"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"
)

// Noise and naming (phase 15.4). Three things keep a service's latency and
// error rate honest without a name rule: health checks (kubelet probes come
// from the node itself), long polls by the shape of their durations, and
// operations the agent could not name (HTTP/2 or encrypted requests show up
// as just "POST").

const (
	// noiseTTL is how long a service's detected noise is reused.
	noiseTTL = 5 * time.Minute
	// noiseTraceWait is how long a page waits for the trace store's half of
	// the noise (up to 10 s on a busy hub, before any of the page's own
	// queries started; 15-20 s service pages on 2026-12-22). Past it the page
	// answers without that half and is read again within traceFreshMin.
	noiseTraceWait = traceNamesWait
	// noiseTraceStale is how long the last half read is used while it is read again.
	noiseTraceStale = time.Hour
	// noiseTraceTimeout bounds one trace query of that half.
	noiseTraceTimeout = 10 * time.Second
	// noiseSpanMax limits the trace read health checks come from. Tempo
	// answers TraceQL metrics for little more than the last hour anyway.
	noiseSpanMax = 6 * time.Hour
	// healthShare is the share of an operation's requests that must come from
	// the nodes for it to be a health check.
	healthShare = 0.9
	// minNoiseRequests is how few requests are too few to call anything.
	minNoiseRequests = 5
	// longPollShare is the share of requests above longPollEdgeSeconds that
	// makes an operation a long poll.
	longPollShare       = 0.8
	longPollEdgeSeconds = 10.0
	// longPollMedianSeconds with longPollSpread is the second rule: a median
	// of 20 s or more, with the median close to the 95th percentile.
	longPollMedianSeconds = 20.0
	longPollSpread        = 0.8
	// maxNoiseNames bounds the regex a PromQL matcher carries.
	maxNoiseNames = 100
	// maxOutgoing bounds the unnamed outgoing operations listed.
	maxOutgoing = 10
)

// UnnamedOperationHint is the tooltip on a name the agent could not read.
const UnnamedOperationHint = "The agent could not read the path of this request (HTTP/2 or encrypted)."

var httpMethods = map[string]bool{"GET": true, "POST": true, "PUT": true, "PATCH": true, "DELETE": true, "HEAD": true, "OPTIONS": true, "CONNECT": true, "TRACE": true}

// bareOperation reports whether a span name is only an HTTP method (or
// "request"), and the label to show for it.
func bareOperation(name string) (string, bool) {
	n := strings.TrimSpace(name)
	if httpMethods[strings.ToUpper(n)] {
		return strings.ToUpper(n), true
	}
	if strings.EqualFold(n, "request") {
		return "Request", true
	}
	return "", false
}

// serverDisplayName is the name shown for a server-side operation.
func serverDisplayName(name string) string {
	if label, ok := bareOperation(name); ok {
		return label + " (path not captured)"
	}
	return name
}

// bareOperationTraceQL matches the same names in a TraceQL regex.
const bareOperationTraceQL = `(?i)(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS|CONNECT|TRACE|request)`

// OutgoingOperation is a client-side operation the agent could not name,
// shown as "<METHOD> → <peer>". Peer is a service or a kind of endpoint,
// never an address.
type OutgoingOperation struct {
	Name           string   `json:"name"`
	DisplayName    string   `json:"display_name"`
	Peer           string   `json:"peer"`
	PeerKind       string   `json:"peer_kind"`
	RPS            *float64 `json:"rps"`
	P50Ms          *float64 `json:"p50_ms"`
	P95Ms          *float64 `json:"p95_ms"`
	LongPoll       bool     `json:"long_poll,omitempty"`
	LongPollReason string   `json:"long_poll_reason,omitempty"`
}

// noiseSet is what one service's operations are made of beyond real traffic.
// A nil set means nothing was detected.
type noiseSet struct {
	healthChecks map[string]bool
	shapePolls   map[string]bool
	outgoing     []OutgoingOperation
}

func (n *noiseSet) isHealthCheck(name string) bool { return n != nil && n.healthChecks[name] }

// longPollReason is "name" for a name rule, "shape" for the durations' shape
// and "" when the operation is not a long poll.
func (n *noiseSet) longPollReason(name string) string {
	switch {
	case LongPollOperation(name):
		return "name"
	case n != nil && n.shapePolls[name]:
		return "shape"
	}
	return ""
}

func sortedNames(set map[string]bool) []string {
	out := make([]string, 0, len(set))
	for name := range set {
		out = append(out, name)
	}
	sort.Strings(out)
	if len(out) > maxNoiseNames {
		out = out[:maxNoiseNames]
	}
	return out
}

// spanRegex is an anchored RE2 alternation of the escaped names, or "".
func spanRegex(sets ...map[string]bool) string {
	merged := map[string]bool{}
	for _, set := range sets {
		for name := range set {
			merged[name] = true
		}
	}
	names := sortedNames(merged)
	if len(names) == 0 {
		return ""
	}
	for i, name := range names {
		names[i] = regexp.QuoteMeta(name)
	}
	return strings.Join(names, "|")
}

func (n *noiseSet) sets(health, polls bool) []map[string]bool {
	var out []map[string]bool
	if n == nil {
		return out
	}
	if health {
		out = append(out, n.healthChecks)
	}
	if polls {
		out = append(out, n.shapePolls)
	}
	return out
}

// latencyExclusionsFor is latencyExclusions plus this service's health
// checks and long polls found by shape.
func latencyExclusionsFor(n *noiseSet) []string {
	out := latencyExclusions()
	if re := spanRegex(n.sets(true, true)...); re != "" {
		out = append(out, `span_name!~`+quote(re))
	}
	return out
}

// errorExclusionsFor is errorExclusions plus this service's health checks.
func errorExclusionsFor(n *noiseSet) []string {
	out := errorExclusions()
	if re := spanRegex(n.sets(true, false)...); re != "" {
		out = append(out, `span_name!~`+quote(re))
	}
	return out
}

// traceQLExclusionFor is the TraceQL condition leaving out probes, long polls
// by name or shape and health checks.
func traceQLExclusionFor(n *noiseSet) string {
	out := " && name !~ " + quote(probeSpanRegex) + " && name !~ " + quote(longPollSpanRegex)
	if re := spanRegex(n.sets(true, true)...); re != "" {
		out += " && name !~ " + quote(re)
	}
	return out
}

// skips reports whether an operation is left out of status-code lists.
func (n *noiseSet) skips(name string) bool {
	return LongPollOperation(name) || ProbeOperation(name) || n.isHealthCheck(name) || (n != nil && n.shapePolls[name])
}

// --- long polls by shape ---

type bucketEdge struct{ le, count float64 }

// bucketQuantile is Prometheus's histogram_quantile on cumulative buckets: the
// last finite edge when the rank falls in the +Inf bucket.
func bucketQuantile(edges []bucketEdge, q float64) float64 {
	if len(edges) == 0 {
		return math.NaN()
	}
	total := edges[len(edges)-1].count
	if total <= 0 {
		return math.NaN()
	}
	rank := q * total
	for i, e := range edges {
		if e.count < rank {
			continue
		}
		if math.IsInf(e.le, 1) {
			if i == 0 {
				return math.NaN()
			}
			return edges[i-1].le
		}
		lower, before := 0.0, 0.0
		if i > 0 {
			lower, before = edges[i-1].le, edges[i-1].count
		}
		if e.count == before {
			return e.le
		}
		return lower + (e.le-lower)*(rank-before)/(e.count-before)
	}
	return math.NaN()
}

// shapeIsLongPoll applies the two shape rules to cumulative buckets (sorted):
// at least 80 % of the requests above 10 s, or a median of 20 s or more that
// is within 80 % of the 95th percentile. Too few requests decide nothing.
func shapeIsLongPoll(edges []bucketEdge) bool {
	if len(edges) == 0 {
		return false
	}
	total := edges[len(edges)-1].count
	if total < minNoiseRequests {
		return false
	}
	for _, e := range edges {
		if e.le == longPollEdgeSeconds && (total-e.count)/total >= longPollShare {
			return true
		}
	}
	p50, p95 := bucketQuantile(edges, 0.5), bucketQuantile(edges, 0.95)
	return p50 >= longPollMedianSeconds && p95 > 0 && p50/p95 >= longPollSpread
}

// shapePollNames reads span_name × le increases and returns the operations
// that are long polls by shape.
func shapePollNames(samples []Sample) map[string]bool {
	byName := map[string][]bucketEdge{}
	for _, sample := range samples {
		name := sample.Labels["span_name"]
		le, err := strconv.ParseFloat(sample.Labels["le"], 64)
		if name == "" || err != nil || math.IsNaN(sample.Value) {
			continue
		}
		byName[name] = append(byName[name], bucketEdge{le: le, count: sample.Value})
	}
	out := map[string]bool{}
	for name, edges := range byName {
		if LongPollOperation(name) || ProbeOperation(name) {
			continue
		}
		sort.Slice(edges, func(i, j int) bool { return edges[i].le < edges[j].le })
		// Cumulative buckets never fall; a sparse series can, so keep them monotone.
		for i := 1; i < len(edges); i++ {
			if edges[i].count < edges[i-1].count {
				edges[i].count = edges[i-1].count
			}
		}
		if shapeIsLongPoll(edges) {
			out[name] = true
		}
	}
	return out
}

// --- health checks ---

// healthPathPattern matches the paths that exist only to be probed.
var healthPathPattern = regexp.MustCompile(`(?i)^(GET|HEAD) /(healthz?|readyz?|livez?|ping|status|actuator/health|health/[a-z]+|_health|-/healthy|-/ready)/?$`)

func healthPath(name string) bool { return healthPathPattern.MatchString(name) }

// rootPath is a request for "/" alone, what load balancers probe by default.
func rootPath(name string) bool { return name == "GET /" || name == "HEAD /" }

// privateAddress reports an RFC 1918 or CGNAT IPv4 address, or a ULA IPv6 one.
func privateAddress(v string) bool {
	ip := net.ParseIP(v)
	if ip == nil {
		return false
	}
	if ip.IsPrivate() {
		return true
	}
	_, cgnat, _ := net.ParseCIDR("100.64.0.0/10")
	return cgnat.Contains(ip)
}

// healthCheckNames finds the operations that nearly only the nodes call.
// nodes holds node addresses and names (lower case); a request also counts
// when its user agent says kube-probe.
func healthCheckNames(series []Series, nodes, pods map[string]bool, step time.Duration) map[string]bool {
	total, fromNode := map[string]float64{}, map[string]float64{}
	for _, se := range series {
		name := spanLabel(se.Labels, "name")
		if name == "" {
			continue
		}
		requests := 0.0
		for _, p := range se.Points {
			if !math.IsNaN(p.V) && !math.IsInf(p.V, 0) {
				requests += p.V * step.Seconds()
			}
		}
		if requests <= 0 {
			continue
		}
		total[name] += requests
		node := healthPath(name) || strings.Contains(strings.ToLower(spanLabel(se.Labels, "span.user_agent.original")), "kube-probe")
		for _, key := range []string{"span.client.address", "span.network.peer.address"} {
			v := strings.ToLower(spanLabel(se.Labels, key))
			if v == "" {
				continue
			}
			// A node (kubelet probes), or for the root path a private
			// address that is no pod: a load balancer's own health checks.
			if nodes[v] || (rootPath(name) && pods != nil && !pods[v] && privateAddress(v)) {
				node = true
			}
		}
		if node {
			fromNode[name] += requests
		}
	}
	out := map[string]bool{}
	for name, all := range total {
		if all >= minNoiseRequests && fromNode[name]/all >= healthShare {
			out[name] = true
		}
	}
	return out
}

// nodeAddresses are the cluster's node internal addresses and names, cached
// five minutes per workspace. They only decide who a caller is; no address is
// ever returned.
func (s *Service) nodeAddresses(ctx context.Context, w Workspace) map[string]bool {
	key := "nodes|" + w.Key()
	s.mu.Lock()
	entry, ok := s.cache[key]
	fresh := ok && s.now().Sub(entry.at) <= noiseTTL
	s.mu.Unlock()
	if fresh {
		return entry.value.(map[string]bool)
	}
	samples, err := s.q.Query(ctx, fmt.Sprintf(`max by (node, internal_ip) (kube_node_info{cluster=%s})`, quote(w.Cluster)), s.now())
	out := map[string]bool{}
	for _, sample := range samples {
		for _, k := range []string{"internal_ip", "node"} {
			if v := strings.ToLower(strings.TrimSpace(sample.Labels[k])); v != "" {
				out[v] = true
			}
		}
	}
	if err == nil {
		s.mu.Lock()
		s.cache[key] = cacheEntry{at: s.now(), value: out}
		s.mu.Unlock()
	}
	return out
}

// podAddresses are the cluster's pod addresses, cached five minutes per
// workspace; nil when they cannot be read, so the root-path rule stays off.
func (s *Service) podAddresses(ctx context.Context, w Workspace) map[string]bool {
	key := "podips|" + w.Key()
	s.mu.Lock()
	entry, ok := s.cache[key]
	fresh := ok && s.now().Sub(entry.at) <= noiseTTL
	s.mu.Unlock()
	if fresh {
		return entry.value.(map[string]bool)
	}
	samples, err := s.q.Query(ctx, fmt.Sprintf(`max by (pod_ip) (kube_pod_info{cluster=%s,pod_ip!=""})`, quote(w.Cluster)), s.now())
	if err != nil || len(samples) == 0 {
		return nil
	}
	out := map[string]bool{}
	for _, sample := range samples {
		out[strings.ToLower(sample.Labels["pod_ip"])] = true
	}
	s.mu.Lock()
	s.cache[key] = cacheEntry{at: s.now(), value: out}
	s.mu.Unlock()
	return out
}

// --- unnamed outgoing operations ---

var grpcPorts = map[int]bool{7233: true, 50051: true}

type outgoingKey struct{ name, addr string }

type outgoingStat struct {
	port             int
	system           string
	rate             float64
	p20, p50, p95    float64
	hasP20, hasQuant bool
}

// outgoingOperations names the service's client operations that carry only a
// method by where they go, and flags the ones that are long polls.
func (s *Service) outgoingOperations(ctx context.Context, w Workspace, name string, group bool, r Range, known map[string]bool) []OutgoingOperation {
	if s.lt == nil {
		return nil
	}
	span := r.Duration
	if span > noiseSpanMax {
		span = noiseSpanMax
	}
	end := s.endOf(r)
	base := "{ " + traceQLWorkspace(w) + " && " + traceServiceCond(name, group) + " && kind=client && name =~ " + quote(bareOperationTraceQL) + " }"
	rates, err := s.lt.TempoMetrics(ctx, base+" | rate() by (name, span.server.address, span.network.peer.address, span.server.port, span.rpc.system)", end.Add(-span), end, stepFor(span))
	if err != nil || len(rates) == 0 {
		return nil
	}
	quantiles, qerr := s.lt.TempoMetrics(ctx, base+" | quantile_over_time(duration, 0.2, 0.5, 0.95) by (name, span.server.address, span.network.peer.address, span.server.port)", end.Add(-span), end, stepFor(span))

	stats := map[outgoingKey]*outgoingStat{}
	addrOf := func(labels map[string]string) string {
		if a := spanLabel(labels, "span.server.address"); a != "" {
			return a
		}
		return spanLabel(labels, "span.network.peer.address")
	}
	get := func(labels map[string]string) (outgoingKey, *outgoingStat) {
		k := outgoingKey{name: spanLabel(labels, "name"), addr: addrOf(labels)}
		st := stats[k]
		if st == nil {
			st = &outgoingStat{}
			stats[k] = st
		}
		return k, st
	}
	step := stepFor(span).Seconds()
	for _, se := range rates {
		if _, ok := bareOperation(spanLabel(se.Labels, "name")); !ok || addrOf(se.Labels) == "" {
			continue
		}
		_, st := get(se.Labels)
		for _, p := range se.Points {
			if !math.IsNaN(p.V) {
				st.rate += p.V * step
			}
		}
		if port, err := strconv.Atoi(spanLabel(se.Labels, "span.server.port")); err == nil {
			st.port = port
		}
		if sys := normalizeSystem(spanLabel(se.Labels, "span.rpc.system")); sys != "" {
			st.system = sys
		}
	}
	if qerr == nil {
		for _, se := range quantiles {
			k, st := get(se.Labels)
			if _, ok := bareOperation(k.name); !ok || k.addr == "" {
				continue
			}
			var sum float64
			var n int
			for _, p := range se.Points {
				if !math.IsNaN(p.V) && p.V > 0 {
					sum += p.V
					n++
				}
			}
			if n == 0 {
				continue
			}
			v := sum / float64(n)
			switch spanLabel(se.Labels, "p") {
			case "0.2":
				st.p20, st.hasP20 = v, true
			case "0.5":
				st.p50, st.hasQuant = v, true
			case "0.95":
				st.p95 = v
			}
		}
	}
	// One row per method: the busiest peer.
	best := map[string]outgoingKey{}
	for k, st := range stats {
		if st.rate <= 0 {
			continue
		}
		if cur, ok := best[k.name]; !ok || st.rate > stats[cur].rate || (st.rate == stats[cur].rate && k.addr < cur.addr) {
			best[k.name] = k
		}
	}
	if len(best) == 0 {
		return nil
	}
	table, _ := s.peerResolver(ctx, w, r)
	hosts := []string{}
	for _, k := range best {
		hosts = append(hosts, k.addr)
	}
	sort.Strings(hosts)
	peers := table.resolveAll(hosts, known, nil)
	out := []OutgoingOperation{}
	for opName, k := range best {
		st := stats[k]
		method, _ := bareOperation(opName)
		peer := peers[k.addr]
		peerName := peer.Name
		if peer.Kind == PeerService || peer.Kind == PeerPrivate || peer.Kind == PeerExternal {
			if st.system == "grpc" || grpcPorts[st.port] {
				peerName += " (gRPC)"
			}
		}
		op := OutgoingOperation{Name: opName, DisplayName: method + " → " + peerName, Peer: peer.Name, PeerKind: peer.Kind}
		if st.hasQuant {
			op.P50Ms, op.P95Ms = number(st.p50*1000), number(st.p95*1000)
			if st.p95 > 0 && st.p50 >= longPollMedianSeconds && st.p50/st.p95 >= longPollSpread {
				op.LongPoll, op.LongPollReason = true, "shape"
			}
		}
		if st.hasP20 && st.p20 >= longPollEdgeSeconds {
			op.LongPoll, op.LongPollReason = true, "shape"
		}
		if secs := span.Seconds(); secs > 0 {
			op.RPS = number(st.rate / secs)
		}
		out = append(out, op)
	}
	sort.Slice(out, func(i, j int) bool {
		a, b := 0.0, 0.0
		if out[i].RPS != nil {
			a = *out[i].RPS
		}
		if out[j].RPS != nil {
			b = *out[j].RPS
		}
		if a != b {
			return a > b
		}
		return out[i].Name < out[j].Name
	})
	if len(out) > maxOutgoing {
		out = out[:maxOutgoing]
	}
	return out
}

// --- the detector ---

// serviceNoise finds one service's health checks, long polls by shape and
// unnamed outgoing operations. Every part is best effort: a source that
// cannot be read leaves that part empty. Cached five minutes per workspace,
// service and range.
func (s *Service) serviceNoise(ctx context.Context, w Workspace, name string, group bool, r Range, sel []string) *noiseSet {
	key := "noise|" + w.Key() + "|" + name + "|" + r.Key + "|" + strings.Join(sel, ",")
	s.mu.Lock()
	entry, ok := s.cache[key]
	fresh := ok && s.now().Sub(entry.at) <= noiseTTL
	s.mu.Unlock()
	if fresh {
		return entry.value.(*noiseSet)
	}
	out := &noiseSet{healthChecks: map[string]bool{}, shapePolls: map[string]bool{}}
	// The trace store's half is waited for noiseTraceWait only.
	traced := make(chan *traceNoise, 1)
	go func() {
		traceKey := "noise-traces|" + w.Key() + "|" + name + "|" + strconv.FormatBool(group) + "|" + r.Key
		value, ok := s.sharedWithin(ctx, traceKey, noiseTTL, noiseTraceStale, noiseTraceWait, func(ctx context.Context) (any, error) {
			return s.traceNoiseRead(ctx, w, name, group, r, traceKey), nil
		})
		if !ok {
			traced <- nil
			return
		}
		traced <- value.(*traceNoise)
	}()
	b := s.newBatch(ctx, r)
	b.instant("buckets", fmt.Sprintf("sum by (span_name, le) (%s)", bucketIncrease(durationMetric+apmSelector(w, sel...), "span_name", r.Duration)))
	failed := b.wait() != nil
	if !failed {
		for n := range shapePollNames(b.samples["buckets"]) {
			out.shapePolls[n] = true
		}
	}
	if half := <-traced; half != nil {
		for n := range half.health {
			out.healthChecks[n] = true
		}
		out.outgoing = half.outgoing
	} else {
		failed = true
	}
	if !failed {
		s.mu.Lock()
		s.cache[key] = cacheEntry{at: s.now(), value: out}
		s.mu.Unlock()
	}
	return out
}

// traceNoise is what the trace store tells of a service's noise: the
// operations only the nodes call, and where its unnamed client calls go.
type traceNoise struct {
	health   map[string]bool
	outgoing []OutgoingOperation
}

// traceNoiseRead reads both parts at once; health checks that cannot be read
// stay as last known until the next read (noiseTTL).
func (s *Service) traceNoiseRead(ctx context.Context, w Workspace, name string, group bool, r Range, key string) *traceNoise {
	out := &traceNoise{}
	if last, ok := s.lastAnswer(key).(*traceNoise); ok {
		out.health = last.health
	}
	if s.lt == nil {
		return out
	}
	var wg sync.WaitGroup
	wg.Add(2)
	go func() {
		defer wg.Done()
		nodes, pods := s.nodeAddresses(ctx, w), s.podAddresses(ctx, w)
		span := r.Duration
		if span > noiseSpanMax {
			span = noiseSpanMax
		}
		end := s.endOf(r)
		tctx, cancel := context.WithTimeout(ctx, noiseTraceTimeout)
		defer cancel()
		q := "{ " + traceQLWorkspace(w) + " && " + traceServiceCond(name, group) + " && kind=server } | rate() by (name, span.client.address, span.network.peer.address, span.user_agent.original)"
		series, err := s.lt.TempoMetrics(tctx, q, end.Add(-span), end, stepFor(span))
		if err != nil {
			return
		}
		out.health = healthCheckNames(series, nodes, pods, stepFor(span))
	}()
	go func() {
		defer wg.Done()
		known := map[string]bool{}
		if overview, err := s.Overview(ctx, w, r); err == nil {
			known = knownServices(overview)
		}
		octx, cancel := context.WithTimeout(ctx, noiseTraceTimeout)
		defer cancel()
		out.outgoing = s.outgoingOperations(octx, w, name, group, r, known)
	}()
	wg.Wait()
	return out
}
