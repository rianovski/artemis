package artemis

import (
	"context"
	"errors"
	"regexp"
	"slices"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"
)

// Phase 15.8: connected requests. The agent gives every captured span a
// connection key (`artemis.conn.key`, a hash of the 4-tuple, equal on the
// caller's client span and the callee's server span), an alternate key
// (`artemis.conn.key_alt`, the client's address and port only, which survives
// a Service's DNAT) and the OS thread (`thread.id`). Every span has its own
// random trace id, so the request is joined here, on read:
//
//   - "thread": a client span of the same service, pod and thread that runs
//     inside a server span, and only when no other server span of that pod and
//     thread overlaps the window (a thread-per-request runtime serves one
//     request at a time; an async runtime fails this check and is left alone);
//   - "connection": the server span with the same connection key whose time
//     sits inside the client span's;
//   - "connection-nat": the same by the alternate key, accepted only when the
//     client's resolved peer agrees with the callee's service and exactly one
//     span remains;
//   - "wakeup": a client span sent and read on an I/O thread (Lettuce,
//     gRPC-Java, netty) whose `artemis.caller.thread.id` names the server
//     span's thread: once it had read the response, the I/O thread woke that
//     thread and no other (agent 0.16.2). The same one-request-per-thread
//     check as "thread" applies;
//   - "inferred": when neither of those links anything (Go moves a goroutine
//     between OS threads; Node.js and nginx serve many requests per thread), a
//     client span of the same pod that runs entirely inside the server span
//     while no other server span of that pod runs at all. The pod was serving
//     this one request, so the call is its own unless it was background work;
//     requests longer than maxInferredRequest (long polls, streams) are left
//     out because background calls are most likely to fall inside them.
//
// Nothing is stored and nothing is guessed: an ambiguous match links nothing,
// and so does a search that read as many spans as it asked for (Partial), since
// an unread one could be the match or a second candidate. Agents before 0.15.7
// send no keys; their traces come back as TraceDetail returns them.

const (
	// stitchTolerance is how far a callee may stick out of its caller's window
	// (clock difference between two pods).
	stitchTolerance = 50 * time.Millisecond
	// maxStitchDepth is how many hops away from the opened trace are followed.
	maxStitchDepth = 4
	// maxStitchSpans is how many spans are added to one trace.
	maxStitchSpans = 60
	// maxStitchQueries bounds the Tempo searches of one request.
	maxStitchQueries = 40
	// stitchSearchLimit is how many traces one search reads back. A pooled
	// connection carries many requests under one key, so a search also bounds
	// the candidates' duration by the span they must fit (durationBound).
	stitchSearchLimit = 30
	// stitchClientLimit is for the calls one request made, of which there can be many.
	stitchClientLimit = 100
	// stitchFetchWorkers bounds the traces one search reads at once.
	stitchFetchWorkers = 8
	stitchTimeout      = 8 * time.Second
	// maxInferredRequest is the longest server span an "inferred" link is
	// made under.
	maxInferredRequest = 5 * time.Second
	stitchCacheTTL     = 30 * time.Second

	// Link confidence levels.
	LinkThread        = "thread"
	LinkConnection    = "connection"
	LinkConnectionNAT = "connection-nat"
	LinkWakeup        = "wakeup"
	LinkInferred      = "inferred"

	// CallerThreadAttribute is the request thread a client span's I/O thread
	// woke once it had read the response.
	CallerThreadAttribute = "artemis.caller.thread.id"

	// StitchOriginAttribute holds, on every added span, the trace id the span
	// has on its own, so a page can open it alone.
	StitchOriginAttribute = "artemis.origin_trace_id"
)

var (
	connKeyPattern  = regexp.MustCompile(`^[0-9a-f]{16}$`)
	threadIDPattern = regexp.MustCompile(`^[0-9]{1,12}$`)
)

// StitchLink is one joined pair.
type StitchLink struct {
	ChildSpan  string `json:"child_span"`
	ParentSpan string `json:"parent_span"`
	Confidence string `json:"confidence"`
}

// Stitched says what the join added.
type Stitched struct {
	SpansAdded int          `json:"spans_added"`
	Links      []StitchLink `json:"links"`
	// Partial is true when a search failed (the trace is then the opened one,
	// unjoined) or a limit stopped the join early.
	Partial bool `json:"partial"`
}

// ConnectedTraceDetail is a TraceDetail whose spans may come from several
// traces, in one tree.
type ConnectedTraceDetail struct {
	TraceDetail
	Stitched Stitched `json:"stitched"`
}

type stitchNode struct {
	row        SpanRow
	start, end int64
	parent     int // index, -1 for a root
	link       string
	hop        int
	added      bool
}

type stitcher struct {
	s       *Service
	w       Workspace
	r       Range
	nodes   []stitchNode
	byID    map[string]int
	queries int
	traces  map[string][]stitchNode
	table   *peerTable
	partial bool
}

var errStitchBudget = errors.New("artemis: stitch budget used")

// ConnectedTrace returns the trace joined to the spans the agent's connection
// keys and thread ids tie to it, in one tree under the id "stitched:<id>".
// Search failures return the opened trace with Stitched.Partial set.
func (s *Service) ConnectedTrace(ctx context.Context, w Workspace, traceID string, r Range) (*ConnectedTraceDetail, error) {
	base, err := s.TraceDetail(ctx, w, traceID)
	if err != nil {
		return nil, err
	}
	traceID = strings.ToLower(traceID)
	key := "trace-connected|" + w.Key() + "|" + traceID
	s.mu.Lock()
	entry, ok := s.cache[key]
	fresh := ok && s.now().Sub(entry.at) <= stitchCacheTTL
	s.mu.Unlock()
	if fresh {
		return entry.value.(*ConnectedTraceDetail), nil
	}
	out, whole := s.stitched(ctx, w, base, r)
	if !whole {
		return out, nil
	}
	s.mu.Lock()
	s.cache[key] = cacheEntry{at: s.now(), value: out}
	s.mu.Unlock()
	return out, nil
}

// stitched joins the traces around base to it; whole says the answer is worth
// keeping, which one that failed half way is not.
func (s *Service) stitched(ctx context.Context, w Workspace, base *TraceDetail, r Range) (out *ConnectedTraceDetail, whole bool) {
	unjoined := &ConnectedTraceDetail{TraceDetail: *base, Stitched: Stitched{Links: []StitchLink{}}}
	if s.lt == nil {
		return unjoined, false
	}
	st := &stitcher{s: s, w: w, r: r, byID: map[string]int{}, traces: map[string][]stitchNode{}}
	sctx, cancel := context.WithTimeout(ctx, stitchTimeout)
	defer cancel()
	if err := st.run(sctx, base); err != nil {
		if errors.Is(err, errStitchBudget) {
			st.partial = true
		} else {
			unjoined.Stitched.Partial = true
			return unjoined, false
		}
	}
	return st.build(base), true
}

func isServerKind(kind string) bool { return kind == "server" || kind == "consumer" }
func isClientKind(kind string) bool { return kind == "client" || kind == "producer" }

func (st *stitcher) run(ctx context.Context, base *TraceDetail) error {
	first := base.Start.UnixNano()
	for i, sp := range base.Spans {
		st.nodes = append(st.nodes, stitchNode{row: sp, start: first + int64(sp.StartMs*1e6), end: first + int64((sp.StartMs+sp.DurationMs)*1e6), parent: -1})
		st.byID[sp.ID] = i
	}
	for i := range st.nodes {
		if p, ok := st.byID[st.nodes[i].row.ParentID]; ok && st.nodes[i].row.ParentID != "" {
			st.nodes[i].parent = p
		}
	}
	if len(st.nodes) == 0 {
		return nil
	}
	// The caller of the opened trace's root, one level up.
	if root := 0; isServerKind(st.nodes[root].row.Kind) && st.nodes[root].parent == -1 {
		if err := st.findCaller(ctx, root); err != nil {
			return err
		}
	}
	// Breadth first from the opened trace's own spans.
	queue := []int{}
	for i, n := range st.nodes {
		if !n.added {
			queue = append(queue, i)
		}
	}
	for len(queue) > 0 {
		i := queue[0]
		queue = queue[1:]
		if st.nodes[i].hop >= maxStitchDepth {
			continue
		}
		var added []int
		var err error
		switch {
		case isServerKind(st.nodes[i].row.Kind):
			added, err = st.linkThread(ctx, i)
		case isClientKind(st.nodes[i].row.Kind):
			added, err = st.linkConnection(ctx, i)
		}
		if err != nil {
			return err
		}
		queue = append(queue, added...)
	}
	return nil
}

// find searches Tempo for spans matching cond in [lo, hi], reading back whole
// traces (every span has its own, so they are small) and returning their
// workspace spans. The caller filters on the attributes again, so a search that
// matches more than asked costs nothing.
//
// full is true when the search returned as many traces as it asked for, so
// more may match than were read; each caller decides whether that matters.
func (st *stitcher) find(ctx context.Context, cond string, lo, hi int64, limit int) (out []stitchNode, full bool, err error) {
	if st.queries >= maxStitchQueries {
		return nil, false, errStitchBudget
	}
	st.queries++
	hits, err := st.s.lt.TempoSearch(ctx, "{ "+traceQLWorkspace(st.w)+" && "+cond+" }", time.Unix(0, lo).Add(-time.Second), time.Unix(0, hi).Add(time.Second), limit)
	if err != nil {
		return nil, false, err
	}
	full = len(hits) >= limit
	out = []stitchNode{}
	ids := make([]string, 0, len(hits))
	missing := []func() error{}
	slots := make(chan struct{}, stitchFetchWorkers)
	var mu sync.Mutex
	for _, hit := range hits {
		if !ValidTraceID(hit.TraceID) {
			continue
		}
		id := strings.ToLower(hit.TraceID)
		if slices.Contains(ids, id) {
			continue
		}
		ids = append(ids, id)
		if _, ok := st.traces[id]; ok {
			continue
		}
		missing = append(missing, func() error {
			slots <- struct{}{}
			defer func() { <-slots }()
			trace, err := st.s.lt.TempoTrace(ctx, id, hit.when())
			if err != nil && !errors.Is(err, ErrNotFound) {
				return err
			}
			var nodes []stitchNode
			if err == nil {
				nodes = decodeStitchNodes(trace, st.w, id)
			}
			mu.Lock()
			defer mu.Unlock()
			st.traces[id] = nodes
			return nil
		})
	}
	// Together: read one after the other, the traces of a search
	// took longer than the search (2026-12-23).
	if err := parallel(missing...); err != nil {
		return nil, false, err
	}
	for _, id := range ids {
		out = append(out, st.traces[id]...)
	}
	return out, full, nil
}

// durationBound limits a search to spans no longer than max (a callee inside
// its caller) or no shorter than min (a caller around its callee), with the
// clock tolerance on both, so a busy pooled connection's other requests drop
// out in Tempo instead of filling the read.
func durationBound(op string, ns int64) string {
	tol := 2 * stitchTolerance.Nanoseconds()
	if op == "<=" {
		ns += tol
	} else {
		ns -= tol
		if ns <= 0 {
			return ""
		}
	}
	ms := ns / int64(time.Millisecond)
	if op == "<=" && ns%int64(time.Millisecond) != 0 {
		ms++
	}
	return " && span:duration " + op + " " + strconv.FormatInt(ms, 10) + "ms"
}

func decodeStitchNodes(trace *OTLPTrace, w Workspace, id string) []stitchNode {
	out := []stitchNode{}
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
				row, start, end := spanRowOf(resource, sp)
				row.Attributes[StitchOriginAttribute] = id
				out = append(out, stitchNode{row: row, start: start, end: end, parent: -1, added: true})
			}
		}
	}
	return out
}

func within(inner stitchNode, outerStart, outerEnd int64) bool {
	tol := stitchTolerance.Nanoseconds()
	return inner.start >= outerStart-tol && inner.end <= outerEnd+tol
}

// attach adds cand under parent (-1 for a root) and returns its index, or -1
// when the cap is reached or the span is already in the tree.
func (st *stitcher) attach(cand stitchNode, parent int, link string) int {
	if _, dup := st.byID[cand.row.ID]; dup {
		return -1
	}
	added := 0
	for _, n := range st.nodes {
		if n.added {
			added++
		}
	}
	if added >= maxStitchSpans {
		st.partial = true
		return -1
	}
	cand.parent, cand.link, cand.added = parent, link, true
	if parent >= 0 {
		cand.hop = st.nodes[parent].hop + 1
	}
	st.nodes = append(st.nodes, cand)
	st.byID[cand.row.ID] = len(st.nodes) - 1
	return len(st.nodes) - 1
}

// linkThread attaches the client spans a server span ran: by its thread when
// the runtime serves one request per thread, else those the pod made while it
// served this request alone (linkAlone).
func (st *stitcher) linkThread(ctx context.Context, i int) ([]int, error) {
	n := st.nodes[i]
	thread, pod := n.row.Attributes["thread.id"], n.row.Resource["k8s.pod.name"]
	if pod == "" || n.row.Service == "" {
		return nil, nil
	}
	if threadIDPattern.MatchString(thread) {
		added, err := st.linkSameThread(ctx, i, thread, pod)
		if err != nil || len(added) > 0 {
			return added, err
		}
	}
	return st.linkAlone(ctx, i, pod)
}

// linkSameThread attaches the client spans a one-thread-per-request server
// span ran, when nothing else was served by that thread at the same time:
// those sent from the thread itself, and those an I/O thread sent for it
// (wakeup).
func (st *stitcher) linkSameThread(ctx context.Context, i int, thread, pod string) ([]int, error) {
	n := st.nodes[i]
	tol := stitchTolerance.Nanoseconds()
	lo, hi := n.start-tol, n.end+tol
	same := " && resource.service.name=" + quote(n.row.Service) + " && resource.k8s.pod.name=" + quote(pod)
	samePod := func(c stitchNode) bool {
		return c.row.Service == n.row.Service && c.row.Resource["k8s.pod.name"] == pod
	}
	sameThread := func(c stitchNode) bool { return c.row.Attributes["thread.id"] == thread && samePod(c) }
	wokeThread := func(c stitchNode) bool {
		return c.row.Attributes[CallerThreadAttribute] == thread && c.row.Attributes["thread.id"] != thread && samePod(c)
	}
	servers, full, err := st.find(ctx, "(kind=server || kind=consumer) && span.thread.id="+thread+same, lo, hi, stitchSearchLimit)
	if err != nil {
		return nil, err
	}
	for _, c := range servers {
		if c.row.ID != n.row.ID && sameThread(c) && isServerKind(c.row.Kind) && c.start < hi && c.end > lo {
			return nil, nil // another request on this thread: not one-per-thread
		}
	}
	if full {
		st.partial = true // an unread request may share the thread: link nothing
		return nil, nil
	}
	// One search for both: the budget is per request, not per link kind.
	clients, full, err := st.find(ctx, "(kind=client || kind=producer) && (span.thread.id="+thread+" || span."+CallerThreadAttribute+"="+thread+")"+same+durationBound("<=", n.end-n.start), lo, hi, stitchClientLimit)
	if err != nil {
		return nil, err
	}
	if full {
		st.partial = true // more calls than were read
	}
	sort.Slice(clients, func(a, b int) bool { return clients[a].start < clients[b].start })
	added := []int{}
	for _, c := range clients {
		if !isClientKind(c.row.Kind) || !within(c, n.start, n.end) {
			continue
		}
		link := LinkThread
		switch {
		case sameThread(c):
		case wokeThread(c):
			link = LinkWakeup
		default:
			continue
		}
		if idx := st.attach(c, i, link); idx >= 0 {
			added = append(added, idx)
		}
	}
	return added, nil
}

// linkAlone attaches the client spans of the server span's pod that ran
// entirely inside it while the pod served no other request ("inferred").
// Any doubt links nothing: a search that may have missed a request, a request
// longer than maxInferredRequest, or another request overlapping the call.
func (st *stitcher) linkAlone(ctx context.Context, i int, pod string) ([]int, error) {
	n := st.nodes[i]
	if n.end-n.start > maxInferredRequest.Nanoseconds() {
		return nil, nil
	}
	same := " && resource.service.name=" + quote(n.row.Service) + " && resource.k8s.pod.name=" + quote(pod)
	samePod := func(c stitchNode) bool {
		return c.row.Service == n.row.Service && c.row.Resource["k8s.pod.name"] == pod
	}
	servers, full, err := st.find(ctx, "(kind=server || kind=consumer)"+same, n.start, n.end, stitchSearchLimit)
	if err != nil {
		return nil, err
	}
	if full {
		st.partial = true // an unread request may overlap: link nothing
		return nil, nil
	}
	others := []stitchNode{}
	for _, c := range servers {
		if c.row.ID != n.row.ID && samePod(c) && isServerKind(c.row.Kind) && c.start < n.end && c.end > n.start {
			others = append(others, c)
		}
	}
	clients, full, err := st.find(ctx, "(kind=client || kind=producer)"+same+durationBound("<=", n.end-n.start), n.start, n.end, stitchClientLimit)
	if err != nil {
		return nil, err
	}
	if full {
		st.partial = true // more calls than were read
	}
	sort.Slice(clients, func(a, b int) bool { return clients[a].start < clients[b].start })
	added := []int{}
	for _, c := range clients {
		// Same pod, same clock: no tolerance.
		if !isClientKind(c.row.Kind) || !samePod(c) || c.start < n.start || c.end > n.end {
			continue
		}
		alone := true
		for _, o := range others {
			if o.start < c.end && o.end > c.start {
				alone = false
				break
			}
		}
		if !alone {
			continue
		}
		if idx := st.attach(c, i, LinkInferred); idx >= 0 {
			added = append(added, idx)
		}
	}
	return added, nil
}

func (st *stitcher) hasServerChild(i int) bool {
	for _, c := range st.nodes {
		if c.parent == i && isServerKind(c.row.Kind) {
			return true
		}
	}
	return false
}

// peerAgrees tells whether the client's resolved peer can be the service. A
// peer known as a service must be that service; one that resolves to a
// database, a cache, a queue, an outside host or the same pod cannot be.
func (st *stitcher) peerAgrees(ctx context.Context, client stitchNode, service string) bool {
	name := client.row.Attributes["server.address"]
	port := client.row.Attributes["server.port"]
	if name == "" {
		name, port = client.row.Attributes["network.peer.address"], client.row.Attributes["network.peer.port"]
	}
	if name == "" {
		return true
	}
	if st.table == nil {
		st.table, _ = st.s.peerResolver(ctx, st.w, st.r)
		if st.table == nil {
			st.table = newPeerTable(st.w)
		}
	}
	if port != "" && !strings.Contains(name, ":") {
		name += ":" + port
	}
	peer, _ := st.table.resolveOne(name, nil, "")
	switch peer.Kind {
	case PeerService:
		return peer.ID == service
	case PeerPrivate:
		return true
	}
	return false
}

// match picks the one span of cands joined to base by key and time, trying
// the exact connection key before the alternate one.
func (st *stitcher) match(ctx context.Context, base stitchNode, kinds, bound string, want func(stitchNode) bool, inWindow func(stitchNode) bool, peer func(stitchNode) bool) (stitchNode, string, bool, error) {
	lo, hi := base.start-stitchTolerance.Nanoseconds(), base.end+stitchTolerance.Nanoseconds()
	for _, attr := range []struct{ name, link string }{{"artemis.conn.key", LinkConnection}, {"artemis.conn.key_alt", LinkConnectionNAT}} {
		value := base.row.Attributes[attr.name]
		if !connKeyPattern.MatchString(value) {
			continue
		}
		cands, full, err := st.find(ctx, kinds+" && span."+attr.name+"="+quote(value)+bound, lo, hi, stitchSearchLimit)
		if err != nil {
			return stitchNode{}, "", false, err
		}
		kept := []stitchNode{}
		for _, c := range cands {
			if c.row.Attributes[attr.name] != value || !want(c) || !inWindow(c) {
				continue
			}
			if _, dup := st.byID[c.row.ID]; dup {
				continue
			}
			if attr.link == LinkConnectionNAT && !peer(c) {
				continue
			}
			kept = append(kept, c)
		}
		if full {
			// An unread span may be the match or make it ambiguous.
			st.partial = true
			return stitchNode{}, "", false, nil
		}
		switch len(kept) {
		case 1:
			return kept[0], attr.link, true, nil
		case 0:
			continue
		default:
			return stitchNode{}, "", false, nil // ambiguous: link nothing
		}
	}
	return stitchNode{}, "", false, nil
}

// linkConnection attaches the server span a client span called.
func (st *stitcher) linkConnection(ctx context.Context, i int) ([]int, error) {
	n := st.nodes[i]
	if st.hasServerChild(i) {
		return nil, nil
	}
	found, link, ok, err := st.match(ctx, n, "(kind=server || kind=consumer)", durationBound("<=", n.end-n.start),
		func(c stitchNode) bool { return isServerKind(c.row.Kind) },
		func(c stitchNode) bool { return within(c, n.start, n.end) },
		func(c stitchNode) bool { return st.peerAgrees(ctx, n, c.row.Service) })
	if err != nil || !ok {
		return nil, err
	}
	if idx := st.attach(found, i, link); idx >= 0 {
		return []int{idx}, nil
	}
	return nil, nil
}

// findCaller puts the client span that called the root above it.
func (st *stitcher) findCaller(ctx context.Context, i int) error {
	n := st.nodes[i]
	found, link, ok, err := st.match(ctx, n, "(kind=client || kind=producer)", durationBound(">=", n.end-n.start),
		func(c stitchNode) bool { return isClientKind(c.row.Kind) },
		func(c stitchNode) bool { return within(n, c.start, c.end) },
		func(c stitchNode) bool { return st.peerAgrees(ctx, c, n.row.Service) })
	if err != nil || !ok {
		return err
	}
	if _, dup := st.byID[found.row.ID]; dup {
		return nil
	}
	found.parent, found.added = -1, true
	st.nodes = append(st.nodes, found)
	caller := len(st.nodes) - 1
	st.byID[found.row.ID] = caller
	st.nodes[i].parent, st.nodes[i].link = caller, link
	return nil
}

// build lays the joined spans out as one waterfall.
func (st *stitcher) build(base *TraceDetail) *ConnectedTraceDetail {
	out := &ConnectedTraceDetail{TraceDetail: *base, Stitched: Stitched{Links: []StitchLink{}, Partial: st.partial}}
	added := 0
	for _, n := range st.nodes {
		if n.added {
			added++
		}
	}
	if added == 0 {
		return out
	}
	out.TraceID = "stitched:" + base.TraceID
	nodes := st.nodes
	children := map[int][]int{}
	roots := []int{}
	for i, n := range nodes {
		if n.parent >= 0 {
			children[n.parent] = append(children[n.parent], i)
		} else {
			roots = append(roots, i)
		}
	}
	var shift func(i int, by int64)
	shift = func(i int, by int64) {
		nodes[i].start += by
		nodes[i].end += by
		nodes[i].row.SkewMs += float64(by) / 1e6
		for _, k := range children[i] {
			shift(k, by)
		}
	}
	// A joined span outside its parent's window was timed by another clock:
	// centre it, as TraceDetail does.
	var adjust func(i int)
	adjust = func(i int) {
		p := nodes[i]
		for _, k := range children[i] {
			c := nodes[k]
			if c.link != "" && c.row.Service != p.row.Service && (c.start < p.start || c.end > p.end) {
				target := p.start
				if span, room := c.end-c.start, p.end-p.start; span <= room {
					target += (room - span) / 2
				}
				shift(k, target-c.start)
			}
			adjust(k)
		}
	}
	for _, r := range roots {
		adjust(r)
	}
	var first, last int64
	for i, n := range nodes {
		if i == 0 || n.start < first {
			first = n.start
		}
		if n.end > last {
			last = n.end
		}
		if skew := absFloat(n.row.SkewMs); skew > out.ClockSkewMs {
			out.ClockSkewMs = skew
		}
	}
	byStart := func(list []int) {
		sort.Slice(list, func(a, b int) bool { return nodes[list[a]].start < nodes[list[b]].start })
	}
	byStart(roots)
	out.Spans = make([]SpanRow, 0, len(nodes))
	var walk func(i, depth int)
	walk = func(i, depth int) {
		row := nodes[i].row
		row.StartMs = float64(nodes[i].start-first) / 1e6
		row.Depth = depth
		row.ParentID = ""
		if nodes[i].parent >= 0 {
			row.ParentID = nodes[nodes[i].parent].row.ID
		}
		out.Spans = append(out.Spans, row)
		kids := children[i]
		byStart(kids)
		for _, k := range kids {
			walk(k, depth+1)
		}
	}
	for _, r := range roots {
		walk(r, 0)
	}
	selfTimes(out.Spans)
	out.Start = time.Unix(0, first).UTC()
	out.DurationMs = float64(last-first) / 1e6
	if out.Spans[0].ID != base.Spans[0].ID {
		out.RootPercentile = nil // it described the opened trace's root
	}
	out.Stitched.SpansAdded = added
	for _, n := range nodes {
		if n.link != "" && n.parent >= 0 {
			out.Stitched.Links = append(out.Stitched.Links, StitchLink{ChildSpan: n.row.ID, ParentSpan: nodes[n.parent].row.ID, Confidence: n.link})
		}
	}
	return out
}

func absFloat(v float64) float64 {
	if v < 0 {
		return -v
	}
	return v
}
