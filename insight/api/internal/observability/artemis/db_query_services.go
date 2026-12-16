package artemis

import (
	"context"
	"regexp"
	"sort"
	"strings"
	"time"
)

// Which services run a normalized query. The span metrics carry no database
// label and the service graph has no database edges, so spans are matched two
// ways. An SDK sends the statement (db.statement, or db.query.text in newer
// conventions), matched against the text pg_stat_statements normalized:
// placeholders ($1) match any value, runs of whitespace any whitespace, and
// only the statement's opening is compared, so a long IN list or a trailing
// comment does not break the match. The agent's own capture sends no text,
// only db.operation.name and db.collection.name, so those are matched with
// the query's operation and main table. The page says these are matches.

// statementPrefixMax is how much of the normalized text is compared.
const statementPrefixMax = 160

var (
	placeholderRE = regexp.MustCompile(`\$\d+`)
	spaceRE       = regexp.MustCompile(`\s+`)
	// The main table of a statement, after its operation.
	tableREs = []*regexp.Regexp{
		regexp.MustCompile(`(?is)^\s*(select)\b.*?\bfrom\s+([\w."]+)`),
		regexp.MustCompile(`(?is)^\s*(insert)\s+into\s+([\w."]+)`),
		regexp.MustCompile(`(?is)^\s*(update)\s+(?:only\s+)?([\w."]+)`),
		regexp.MustCompile(`(?is)^\s*(delete)\s+from\s+(?:only\s+)?([\w."]+)`),
	}
)

// statementTable is the operation (upper case) and main table, without schema
// or quotes, of a statement; empty when it is neither a plain select, insert,
// update nor delete (a CTE, a function call).
func statementTable(text string) (op, table string) {
	for _, re := range tableREs {
		if m := re.FindStringSubmatch(text); m != nil {
			name := strings.ReplaceAll(m[2], `"`, "")
			if i := strings.LastIndexByte(name, '.'); i >= 0 {
				name = name[i+1:]
			}
			if name == "" || strings.HasPrefix(name, "(") {
				return "", ""
			}
			return strings.ToUpper(m[1]), name
		}
	}
	return "", ""
}

// queryServicesTraceQL is the span filter for text: statement matches, or
// operation and table; "" when neither can be built.
func queryServicesTraceQL(w Workspace, text string) string {
	var any []string
	if pattern := statementPattern(text); pattern != "" {
		any = append(any, "span.db.statement =~ "+quote(pattern), "span.db.query.text =~ "+quote(pattern))
	}
	if op, table := statementTable(text); op != "" {
		any = append(any, "(span.db.operation.name = "+quote(op)+" && span.db.collection.name =~ "+quote(`(?i)(.*\.)?`+regexp.QuoteMeta(table))+")")
	}
	if len(any) == 0 {
		return ""
	}
	return "{ " + traceQLWorkspace(w) + " && (" + strings.Join(any, " || ") + ") } | count_over_time() by (resource.service.name)"
}

// statementPattern is an anchored RE2 pattern for spans whose db.statement
// starts like the normalized text; "" when the text is too short to tell
// queries apart.
func statementPattern(text string) string {
	text = strings.TrimSpace(spaceRE.ReplaceAllString(text, " "))
	if len(text) < 12 {
		return ""
	}
	if len(text) > statementPrefixMax {
		cut := strings.LastIndexByte(text[:statementPrefixMax], ' ')
		if cut < 12 {
			cut = statementPrefixMax
		}
		text = text[:cut]
	}
	var b strings.Builder
	b.WriteString(`(?is)\s*`)
	last := 0
	for _, loc := range placeholderRE.FindAllStringIndex(text, -1) {
		b.WriteString(literalPattern(text[last:loc[0]]))
		b.WriteString(`.+?`)
		last = loc[1]
	}
	b.WriteString(literalPattern(text[last:]))
	b.WriteString(`.*`)
	return b.String()
}

func literalPattern(s string) string {
	parts := strings.Split(s, " ")
	for i, p := range parts {
		parts[i] = regexp.QuoteMeta(p)
	}
	return strings.Join(parts, `\s+`)
}

// queryServices counts the spans per service whose statement matches text,
// over the range (TraceQL metrics reach back 7 days at most). Best effort:
// any failure gives nil, and the page shows no services rather than an error.
func (s *Service) queryServices(ctx context.Context, w Workspace, r Range, end time.Time, text string) []NameCount {
	q := queryServicesTraceQL(w, text)
	if s.lt == nil || q == "" {
		return nil
	}
	span := r.Duration
	if span > tempoMetricsMax {
		span = tempoMetricsMax
	}
	ctx, cancel := context.WithTimeout(ctx, 8*time.Second)
	defer cancel()
	series, err := s.lt.TempoMetrics(ctx, q, end.Add(-span), end, stepFor(span))
	if err != nil {
		return nil
	}
	out := []NameCount{}
	for _, se := range series {
		name := se.Labels["resource.service.name"]
		if name == "" || name == "nil" {
			continue
		}
		total := 0.0
		for _, p := range se.Points {
			total += p.V
		}
		if total > 0 {
			out = append(out, NameCount{Name: name, Count: total})
		}
	}
	sort.Slice(out, func(i, j int) bool { return out[i].Count > out[j].Count })
	return out
}

// stepFor gives TraceQL metrics about 60 buckets over the span.
func stepFor(span time.Duration) time.Duration {
	step := (span / 60).Truncate(time.Second)
	if step < 15*time.Second {
		step = 15 * time.Second
	}
	return step
}
