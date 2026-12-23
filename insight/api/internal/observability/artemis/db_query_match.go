package artemis

import (
	"context"
	"fmt"
	"log/slog"
	"net"
	"regexp"
	"sort"
	"strings"
	"sync"
	"time"
)

// Phase 17.2: APM to Database Monitoring — from a database span of a trace
// to the normalized query it ran. The hub reads the span itself (the trace
// and span ids are all the browser sends), so the statement, which carries
// the request's literal values, never travels in a URL. The span's statement
// is matched against the workspace's normalized queries the same way the
// query page finds its services (db_query_services.go): placeholders match
// any value. A span with no statement (the agent's own capture) matches by
// operation and main table, which can name several queries.

// QueryMatch is the span's candidate queries, best first.
type QueryMatch struct {
	Queries []StatementRow `json:"queries"`
	// Exact is true when the span's statement matched the text; false when
	// only its operation and table did.
	Exact bool `json:"exact"`
	// Traced is true when the database itself saw this span run the query
	// (a sqlcommenter traceparent in a query sample): no text matching.
	Traced bool `json:"traced"`
	// Project is where the database is monitored when that is not the span's
	// own project: the queries open there.
	Project string `json:"project,omitempty"`
	// Monitored is the database the span names when no query was found though
	// the agent sends others of that database.
	Monitored string `json:"monitored,omitempty"`
	// Server is the address the span's query ran on when no monitored
	// database is at it: a read replica beside a monitored primary.
	Server string `json:"server,omitempty"`
}

const maxQueryMatches = 5

// statementOf is the span's statement and its operation and table.
func statementOf(attrs map[string]string) (text, op, table string) {
	text = attrs["db.statement"]
	if text == "" {
		text = attrs["db.query.text"]
	}
	op, table = strings.ToUpper(attrs["db.operation.name"]), attrs["db.collection.name"]
	if op == "" {
		op = strings.ToUpper(attrs["db.operation"])
	}
	if table == "" {
		table = attrs["db.sql.table"]
	}
	if i := strings.LastIndexByte(table, '.'); i >= 0 {
		table = table[i+1:]
	}
	return text, op, table
}

// matchQueries ranks queries for a span: by statement when it has one, the
// longest normalized text first (the most specific); else by operation and
// table, the busiest first.
func matchQueries(queries []QueryMetricRow, text, op, table string) QueryMatch {
	out := QueryMatch{Queries: []StatementRow{}}
	if text != "" {
		var hits []StatementRow
		for _, q := range queries {
			pattern := statementPattern(q.Text)
			if pattern == "" {
				continue
			}
			re, err := regexp.Compile(pattern)
			if err != nil || !re.MatchString(text) {
				continue
			}
			hits = append(hits, q.StatementRow)
		}
		sort.SliceStable(hits, func(i, j int) bool { return len(hits[i].Text) > len(hits[j].Text) })
		if len(hits) > 0 {
			out.Exact = true
			out.Queries = hits[:min(len(hits), maxQueryMatches)]
			return out
		}
		// A statement no normalized text matches still has an operation
		// and table.
		if op == "" {
			op, table = statementTable(text)
		}
	}
	if op == "" || table == "" {
		return out
	}
	for _, q := range queries {
		if qop, qtable := statementTable(q.Text); qop == op && strings.EqualFold(qtable, table) {
			out.Queries = append(out.Queries, q.StatementRow)
			if len(out.Queries) == maxQueryMatches {
				break
			}
		}
	}
	return out
}

// databaseOf is the database a span names; "" when it names none.
func databaseOf(attrs map[string]string) string {
	name := attrs["db.name"]
	if name == "" {
		name = attrs["db.namespace"]
	}
	// Newer conventions write PostgreSQL's as database|schema.
	name, _, _ = strings.Cut(name, "|")
	return name
}

// inDatabase keeps the queries of one database. Environments on one server
// run the same statements: only the name tells SIT's from UAT's.
func inDatabase(queries []QueryMetricRow, name string) []QueryMetricRow {
	var out []QueryMetricRow
	for _, q := range queries {
		if name != "" && strings.EqualFold(q.Database, name) {
			out = append(out, q)
		}
	}
	return out
}

// maxMatchProjects bounds the other projects a span is looked up in.
const maxMatchProjects = 20

// QueryMatchOf finds the normalized queries one span of a trace ran. A
// database is monitored in one project, while the services of others on the
// cluster use it too: also lists the projects the caller may open besides w,
// read only when they are on w's cluster, and matched only on the database the
// span names.
func (s *Service) QueryMatchOf(ctx context.Context, w Workspace, also []Workspace, r Range, traceID, spanID string) (*QueryMatch, error) {
	if spanID == "" || len(spanID) > 32 {
		return nil, ErrInvalidQuery
	}
	// The queries are read while the trace is: both take a second or more.
	type queries struct {
		metrics *QueryMetrics
		err     error
	}
	reading := make(chan queries, 1)
	go func() {
		metrics, err := s.matchableQueries(ctx, w, r)
		reading <- queries{metrics, err}
	}()
	trace, err := s.traceSpans(ctx, w, traceID)
	if err != nil {
		return nil, err
	}
	var span *SpanRow
	for i := range trace.Spans {
		if trace.Spans[i].ID == spanID {
			span = &trace.Spans[i]
		}
	}
	none := &QueryMatch{Queries: []StatementRow{}}
	if span == nil {
		return none, nil
	}
	attrs := span.Attributes
	ranAt := trace.Start.Add(time.Duration(span.StartMs * float64(time.Millisecond)))
	traced := make(chan *QueryMatch, 1)
	go func() { traced <- s.tracedQuery(ctx, w, ranAt, traceID, spanID) }()
	read := <-reading
	if read.err != nil {
		return nil, read.err
	}
	own := read.metrics
	if match := <-traced; match != nil {
		for _, q := range own.Queries {
			if q.QueryID == match.Queries[0].QueryID {
				match.Queries[0] = q.StatementRow
				break
			}
		}
		if match.Queries[0].Text == "" {
			id := match.Queries[0].QueryID
			match.Queries[0].Text = s.statementTexts(ctx, w, []string{id})[id]
		}
		return match, nil
	}
	text, op, table := statementOf(attrs)
	if text == "" && (op == "" || table == "") {
		return none, nil
	}
	// The queries of the database the span names, its own project's first.
	type group struct {
		workspace Workspace
		queries   []QueryMetricRow
	}
	database := databaseOf(attrs)
	var groups []group
	var best QueryMatch
	try := func(g group) bool {
		match := matchQueries(g.queries, text, op, table)
		if g.workspace != w {
			match.Project = g.workspace.Project
		}
		if match.Exact || len(best.Queries) == 0 {
			best = match
		}
		return match.Exact
	}
	add := func(workspace Workspace, all []QueryMetricRow) bool {
		if named := inDatabase(all, database); len(named) > 0 {
			groups = append(groups, group{workspace, named})
			return try(groups[len(groups)-1])
		}
		return false
	}
	if add(w, own.Queries) {
		return &best, nil
	}
	if database != "" {
		for _, other := range s.queriesOfProjects(ctx, w, also, r) {
			if add(other.Workspace, other.Queries) {
				return &best, nil
			}
		}
	}
	server := s.unmonitoredServer(ctx, w, also, r, attrs)
	if server == "" {
		// Only now the texts sent earlier in the day, of these databases alone.
		best = QueryMatch{}
		for _, g := range groups {
			s.addOlderTexts(ctx, g.workspace, g.queries)
			if try(g) {
				return &best, nil
			}
		}
		if len(best.Queries) > 0 {
			return &best, nil
		}
	}
	// The span names no database, or one that is not monitored by that name.
	all := append([]QueryMetricRow{}, own.Queries...)
	if len(groups) == 0 && server == "" {
		s.addOlderTexts(ctx, w, all)
	}
	match := matchQueries(all, text, op, table)
	if server != "" && !match.Exact {
		// Another server's queries on the same table are not this one.
		return &QueryMatch{Queries: []StatementRow{}, Server: server}, nil
	}
	if len(match.Queries) == 0 && len(groups) > 0 {
		match.Monitored = database
	}
	return &match, nil
}

// addOlderTexts fills in the texts a match's first read left out.
func (s *Service) addOlderTexts(ctx context.Context, w Workspace, queries []QueryMetricRow) {
	var ids []string
	for _, q := range queries {
		if q.Text == "" {
			ids = append(ids, q.QueryID)
		}
	}
	if len(ids) == 0 {
		return
	}
	texts := s.statementTexts(ctx, w, ids)
	for i := range queries {
		if queries[i].Text == "" {
			queries[i].Text = texts[queries[i].QueryID]
		}
	}
}

// unmonitoredServer is the address a span's query ran on when no database
// monitored in the projects is at it; "" when one is, or when it cannot be
// told: a host name and an address may be the same server.
func (s *Service) unmonitoredServer(ctx context.Context, w Workspace, also []Workspace, r Range, attrs map[string]string) string {
	address := attrs["server.address"]
	if address == "" {
		address = attrs["net.peer.name"]
	}
	if net.ParseIP(address) == nil {
		return ""
	}
	projects := []string{regexp.QuoteMeta(w.Project)}
	for _, other := range also {
		if other.Cluster == w.Cluster && other != w && len(projects) <= maxMatchProjects {
			projects = append(projects, regexp.QuoteMeta(other.Project))
		}
	}
	b := s.newBatch(ctx, r)
	b.instant("servers", fmt.Sprintf(`count by (server) (pg_settings_max_connections{cluster=%s, project=~%s})`, quote(w.Cluster), quote(strings.Join(projects, "|"))))
	if err := b.wait(); err != nil {
		slog.WarnContext(ctx, "database monitoring: monitored servers unread", slog.String("workspace", w.Key()), slog.String("cause", err.Error()))
		return ""
	}
	for _, sample := range b.samples["servers"] {
		host, _, err := net.SplitHostPort(sample.Labels["server"])
		if err != nil {
			host = sample.Labels["server"]
		}
		if net.ParseIP(host) == nil || host == address {
			return ""
		}
	}
	if len(b.samples["servers"]) == 0 {
		return ""
	}
	return address
}

// queriesOfProjects reads the queries of the other projects on w's cluster, in
// the order given. A project that cannot be read is left out.
func (s *Service) queriesOfProjects(ctx context.Context, w Workspace, also []Workspace, r Range) []*QueryMetrics {
	var others []Workspace
	for _, other := range also {
		if other.Cluster == w.Cluster && other != w && len(others) < maxMatchProjects {
			others = append(others, other)
		}
	}
	read := make([]*QueryMetrics, len(others))
	slots := make(chan struct{}, 4)
	var wg sync.WaitGroup
	for i, other := range others {
		wg.Add(1)
		slots <- struct{}{}
		go func() {
			defer func() { <-slots; wg.Done() }()
			metrics, err := s.matchableQueries(ctx, other, r)
			if err != nil {
				slog.WarnContext(ctx, "database monitoring: a project's queries unread", slog.String("workspace", other.Key()), slog.String("cause", err.Error()))
				return
			}
			read[i] = metrics
		}()
	}
	wg.Wait()
	out := read[:0]
	for _, metrics := range read {
		if metrics != nil {
			out = append(out, metrics)
		}
	}
	return out
}

// tracedQueryAround is how far from its span a query's sample is looked for:
// a long query is sampled until it ends.
const tracedQueryAround = 30 * time.Minute

// tracedQuery is the query a span ran as the database saw it: a query sample
// carrying the span's traceparent, sampled within minutes of when it ran. Nil
// when no sample names this span.
func (s *Service) tracedQuery(ctx context.Context, w Workspace, ranAt time.Time, traceID, spanID string) *QueryMatch {
	traceID, spanID = strings.ToLower(traceID), strings.ToLower(spanID)
	if !traceIDPattern.MatchString(traceID) || !spanIDPattern.MatchString(spanID) {
		return nil
	}
	base := fmt.Sprintf(`{cluster=%s, project=%s, source="dbo"}`, quote(w.Cluster), quote(w.Project))
	streams, err := s.lt.LokiStreams(ctx, base+` | op="query_sample" | logfmt | trace_id=`+quote(traceID), ranAt.Add(-tracedQueryAround), ranAt.Add(tracedQueryAround), 50)
	if err != nil {
		return nil
	}
	for _, stream := range streams {
		for _, e := range stream.Lines {
			if _, span := sampleTrace(e.Line); span != spanID {
				continue
			}
			id := logfmtValue(e.Line, "queryid")
			row := StatementRow{QueryID: id, Database: logfmtValue(e.Line, "datname")}
			return &QueryMatch{Queries: []StatementRow{row}, Exact: true, Traced: true}
		}
	}
	return nil
}
