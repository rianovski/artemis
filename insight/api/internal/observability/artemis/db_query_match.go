package artemis

import (
	"context"
	"fmt"
	"regexp"
	"sort"
	"strings"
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

// QueryMatchOf finds the normalized queries one span of a trace ran.
func (s *Service) QueryMatchOf(ctx context.Context, w Workspace, r Range, traceID, spanID string) (*QueryMatch, error) {
	if spanID == "" || len(spanID) > 32 {
		return nil, ErrInvalidQuery
	}
	trace, err := s.TraceDetail(ctx, w, traceID)
	if err != nil {
		return nil, err
	}
	var attrs map[string]string
	for _, span := range trace.Spans {
		if span.ID == spanID {
			attrs = span.Attributes
		}
	}
	if attrs == nil {
		return &QueryMatch{Queries: []StatementRow{}}, nil
	}
	metrics, err := s.QueryMetricsOf(ctx, w, r)
	if err != nil {
		return nil, err
	}
	if traced := s.tracedQuery(ctx, w, r, metrics.Queries, traceID, spanID); traced != nil {
		return traced, nil
	}
	text, op, table := statementOf(attrs)
	if text == "" && (op == "" || table == "") {
		return &QueryMatch{Queries: []StatementRow{}}, nil
	}
	match := matchQueries(metrics.Queries, text, op, table)
	return &match, nil
}

// tracedQuery is the query a span ran as the database saw it: a query sample
// carrying the span's traceparent. Nil when no sample names this span.
func (s *Service) tracedQuery(ctx context.Context, w Workspace, r Range, queries []QueryMetricRow, traceID, spanID string) *QueryMatch {
	traceID, spanID = strings.ToLower(traceID), strings.ToLower(spanID)
	if !traceIDPattern.MatchString(traceID) || !spanIDPattern.MatchString(spanID) {
		return nil
	}
	end := s.endOf(r)
	base := fmt.Sprintf(`{cluster=%s, project=%s, source="dbo"}`, quote(w.Cluster), quote(w.Project))
	streams, err := s.lt.LokiStreams(ctx, base+` | op="query_sample" | logfmt | trace_id=`+quote(traceID), end.Add(-r.Duration), end, 50)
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
			for _, q := range queries {
				if q.QueryID == id {
					row = q.StatementRow
					break
				}
			}
			if row.Text == "" {
				row.Text = s.statementTexts(ctx, w, []string{id})[id]
			}
			return &QueryMatch{Queries: []StatementRow{row}, Exact: true, Traced: true}
		}
	}
	return nil
}
