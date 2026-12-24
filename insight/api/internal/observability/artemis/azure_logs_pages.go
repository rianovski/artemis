package artemis

import (
	"context"
	"errors"
	"fmt"
	"math"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"time"
)

// The Logs and Traces pages of an Azure application, read from Log
// Analytics (azure_logs.go) in the shapes the agent-fed pages answer, so the
// same explorers show them. A checked App Service is a "service"; its
// instance is the "pod"; Application Insights' operation id is the trace id.

const (
	azureLogLines     = 300
	azurePatternLines = 2000
	azureTraceRows    = 200
	azureEndpointRows = 50
)

// azureProbe leaves out the platform's own requests (Always On, the local
// cache warm-up and the health check) from App Service HTTP logs.
const azureProbe = `not(UserAgent startswith "AlwaysOn" or UserAgent startswith "ReadyForRequest" or UserAgent startswith "HealthCheck")`

// azureLogBase is every checked App Service's diagnostic and Application
// Insights lines as TimeGenerated, _ResourceId, level, host, message, trace.
func azureDiagLogs(ids string) string {
	return `union isfuzzy=true AppServiceConsoleLogs, AppServiceAppLogs, AppServicePlatformLogs
| where _ResourceId in~ ` + ids + `
| extend message = tostring(coalesce(column_ifexists("Message", ""), column_ifexists("ResultDescription", ""), column_ifexists("OperationName", "")))
| extend lv = tolower(tostring(column_ifexists("Level", "")))
| extend host = tostring(coalesce(column_ifexists("Host", ""), column_ifexists("ContainerId", "")))
| extend level = case(lv contains "err" or lv contains "crit" or lv contains "fatal", "error", lv contains "warn", "warn", lv contains "verbose" or lv contains "debug", "debug", "info"), trace = ""
| project TimeGenerated, _ResourceId, level, host, message, trace`
}

func azureInsightLogs(ids string) string {
	return `union isfuzzy=true AppTraces, AppExceptions
| where _ResourceId in~ ` + ids + `
| extend ex = tostring(column_ifexists("ExceptionType", ""))
| extend message = iff(isnotempty(ex), strcat(ex, ": ", tostring(coalesce(column_ifexists("OuterMessage", ""), column_ifexists("InnermostMessage", ""), column_ifexists("ProblemId", "")))), tostring(column_ifexists("Message", "")))
| extend lvn = iff(isnotempty(ex), 3, toint(column_ifexists("SeverityLevel", 1)))
| extend level = case(lvn >= 3, "error", lvn == 2, "warn", lvn == 0, "debug", "info"), host = tostring(column_ifexists("AppRoleInstance", "")), trace = tostring(column_ifexists("OperationId", ""))
| project TimeGenerated, _ResourceId, level, host, message, trace`
}

// azureSpans is every checked App Service's requests and dependencies as one
// span list (Application Insights).
func azureSpans(ids string) string {
	return `union isfuzzy=true withsource = src AppRequests, AppDependencies
| where _ResourceId in~ ` + ids + `
| extend skind = iff(src == "AppRequests", "server", "client"), target = tostring(column_ifexists("Target", "")), dtype = tostring(column_ifexists("DependencyType", ""))
| extend status = iff(Success == false, "error", "ok"), code = tostring(ResultCode), method = tostring(split(Name, " ")[0])`
}

// azureHTTPSpans is an App Service's HTTP log as Application Insights
// requests: one span a request, its log record's id its trace id. The query
// string and cookies are never read.
func azureHTTPSpans(ids string) string {
	return `AppServiceHTTPLogs
| where _ResourceId in~ ` + ids + ` and ` + azureProbe + `
| extend OperationId = replace_string(tostring(_ItemId), "-", ""), ParentId = "", Name = strcat(CsMethod, " ", CsUriStem), Url = CsUriStem,
    DurationMs = todouble(TimeTaken), Success = ScStatus < 500, ResultCode = tostring(ScStatus)
| extend Id = substring(OperationId, 0, 16), status = iff(ScStatus >= 500, "error", "ok"), code = tostring(ScStatus), method = CsMethod, skind = "server", target = "", dtype = ""`
}

// azureHTTPLogs is an App Service's HTTP log as log lines, each linked to its request.
func azureHTTPLogs(ids string) string {
	return `AppServiceHTTPLogs
| where _ResourceId in~ ` + ids + ` and ` + azureProbe + `
| extend level = case(ScStatus >= 500, "error", ScStatus >= 400, "warn", "info"), host = tostring(column_ifexists("ComputerName", "")),
    message = strcat(CsMethod, " ", CsUriStem, " ", ScStatus, " ", TimeTaken, " ms"), trace = replace_string(tostring(_ItemId), "-", "")
| project TimeGenerated, _ResourceId, level, host, message, trace`
}

func azureRequests(ids string) string {
	return `AppRequests
| where _ResourceId in~ ` + ids + `
| extend status = iff(Success == false, "error", "ok"), code = tostring(ResultCode), method = tostring(split(Name, " ")[0]), skind = "server"`
}

// azureFilter is a search turned into KQL on the shared columns, and the
// App Services it names (by name, lower case).
type azureFilter struct {
	where     []string
	only, not map[string]bool
}

func (f azureFilter) kql() string {
	if len(f.where) == 0 {
		return ""
	}
	return "\n| where " + strings.Join(f.where, " and ")
}

// keep says whether an App Service passes the search's service terms.
func (f azureFilter) keep(name string) bool {
	name = strings.ToLower(name)
	return (len(f.only) == 0 || f.only[name]) && !f.not[name]
}

var azureDuration = regexp.MustCompile(`^([<>]=?)?(\d+(?:\.\d+)?)(ms|s)?$`)

// azureSearch reads the explorers' search syntax. columns maps a search key
// to the KQL column it compares (equality); text searches textCols.
func azureSearch(search string, columns map[string]string, textCols []string, extra []QueryTerm) (azureFilter, error) {
	out := azureFilter{only: map[string]bool{}, not: map[string]bool{}}
	q, err := ParseSearch(search)
	if err != nil {
		return out, err
	}
	keys, values := SearchQuery{Terms: append(q.Terms, extra...)}.grouped()
	for _, k := range keys {
		terms := values[k]
		key := strings.TrimPrefix(k, "-")
		negate := strings.HasPrefix(k, "-")
		if key == "service" {
			for _, t := range terms {
				if negate {
					out.not[strings.ToLower(t.Value)] = true
				} else {
					out.only[strings.ToLower(t.Value)] = true
				}
			}
			continue
		}
		if key == "duration" && columns["duration"] != "" {
			for _, t := range terms {
				m := azureDuration.FindStringSubmatch(strings.ReplaceAll(t.Value, " ", ""))
				if m == nil {
					return out, ErrInvalidSearch
				}
				v, _ := strconv.ParseFloat(m[2], 64)
				if m[3] == "s" {
					v *= 1000
				}
				op := m[1]
				if op == "" {
					op = ">="
				}
				cond := fmt.Sprintf("%s %s %g", columns["duration"], op, v)
				if negate {
					cond = "not(" + cond + ")"
				}
				out.where = append(out.where, cond)
			}
			continue
		}
		col, ok := columns[key]
		if !ok {
			return out, ErrInvalidSearch
		}
		list := []string{}
		for _, t := range terms {
			list = append(list, t.Value)
		}
		if negate {
			out.where = append(out.where, col+" !in~ "+kqlList(list))
		} else {
			out.where = append(out.where, col+" in~ "+kqlList(list))
		}
	}
	for _, text := range q.Text {
		parts := []string{}
		for _, c := range textCols {
			parts = append(parts, c+" contains "+kqlString(text))
		}
		out.where = append(out.where, "("+strings.Join(parts, " or ")+")")
	}
	return out, nil
}

var azureLogColumns = map[string]string{"level": "level", "pod": "host", "host": "host", "trace_id": "trace"}

var azureSpanColumns = map[string]string{"status": "status", "resource": "Name", "operation": "Name", "name": "Name",
	"http.status_code": "code", statusCodeKey: "code", "http.method": "method", "kind": "skind", "trace_id": "OperationId", "duration": "DurationMs"}

// azureWindow is the range's [from, to), to rounded down to 30 seconds so
// the pages' 15-second re-reads share Log Analytics answers.
func (l *AzureLogs) azureWindow(r Range) (time.Time, time.Time) {
	to := r.End
	if to.IsZero() {
		to = l.m.now().UTC().Truncate(30 * time.Second)
	}
	return to.Add(-r.Duration), to
}

// azureStep is the chart step for a range, in KQL.
func azureStep(r Range) (string, time.Duration) {
	step := r.Step
	if step < time.Minute {
		step = time.Minute
	}
	if n := r.Duration / step; n > 300 {
		step = r.Duration / 300
	}
	step = step.Truncate(time.Second)
	return fmt.Sprintf("%ds", int(step.Seconds())), step
}

// logSources keeps the sources the search's service terms allow.
func (l *AzureLogs) filtered(ctx context.Context, items []AzureCatalogItem, f azureFilter) ([]azureLogSource, error) {
	if l == nil {
		return nil, ErrAzureLogsUnavailable
	}
	sources, err := l.sources(ctx, items)
	if err != nil {
		return nil, err
	}
	kept := sources[:0:0]
	for _, s := range sources {
		if f.keep(s.site.Name) {
			kept = append(kept, s)
		}
	}
	return kept, nil
}

// logFilter is a Logs request as KQL.
func azureLogFilter(f LogFilter) (azureFilter, error) {
	extra := []QueryTerm{}
	if f.Service != "" {
		extra = append(extra, QueryTerm{Key: "service", Value: f.Service})
	}
	if f.Level != "" {
		extra = append(extra, QueryTerm{Key: "level", Value: f.Level})
	}
	if f.TraceID != "" {
		extra = append(extra, QueryTerm{Key: "trace_id", Value: f.TraceID})
	}
	af, err := azureSearch(f.Query, azureLogColumns, []string{"message"}, extra)
	if err != nil {
		return af, err
	}
	if f.Text != "" {
		af.where = append(af.where, "message contains "+kqlString(f.Text))
	}
	if !f.Before.IsZero() {
		af.where = append(af.where, "TimeGenerated < datetime("+f.Before.UTC().Format(time.RFC3339Nano)+")")
	}
	return af, nil
}

// logRows runs a tail over both log sources.
func (l *AzureLogs) logRows(ctx context.Context, sources []azureLogSource, af azureFilter, from, to time.Time, tail string) ([]map[string]any, error) {
	var rows []map[string]any
	var firstErr error
	diag, insights := logParts(sources), insightParts(sources)
	got, err := l.queryParts(ctx, diag, from, to, func(ids string) string { return azureDiagLogs(ids) + af.kql() + tail })
	if err != nil {
		firstErr = err
	}
	rows = append(rows, got...)
	got, err = l.queryParts(ctx, insights, from, to, func(ids string) string { return azureInsightLogs(ids) + af.kql() + tail })
	if err != nil && firstErr == nil {
		firstErr = err
	}
	rows = append(rows, got...)
	// An App Service without Application Insights: its requests, from its HTTP log.
	http := httpParts(sources)
	got, err = l.queryParts(ctx, http, from, to, func(ids string) string { return azureHTTPLogs(ids) + af.kql() + tail })
	if err != nil && firstErr == nil {
		firstErr = err
	}
	rows = append(rows, got...)
	if firstErr != nil && len(rows) == 0 && (len(diag)+len(insights)+len(http)) > 0 {
		return nil, firstErr
	}
	return rows, nil
}

// spanParts runs a span query over Application Insights and, for the App
// Services without it, over their HTTP logs; query gets the span table.
func (l *AzureLogs) spanParts(ctx context.Context, sources []azureLogSource, from, to time.Time, query func(base func(string) string) func(string) string) ([]map[string]any, error) {
	insights, http := insightParts(sources), httpParts(sources)
	rows, err := l.queryParts(ctx, insights, from, to, query(azureSpans))
	more, err2 := l.queryParts(ctx, http, from, to, query(azureHTTPSpans))
	rows = append(rows, more...)
	if len(rows) == 0 {
		if err != nil {
			return nil, err
		}
		if err2 != nil {
			return nil, err2
		}
	}
	return rows, nil
}

func azureLine(row map[string]any) LogLine {
	return LogLine{Time: azTime(row["TimeGenerated"]), Service: azStr(row["_site"]), Level: azStr(row["level"]), Pod: azStr(row["host"]),
		Message: azStr(row["message"]), TraceID: NormalizeTraceID(azStr(row["trace"]))}
}

// Logs is an Azure application's log list, newest first.
func (l *AzureLogs) Logs(ctx context.Context, w Workspace, items []AzureCatalogItem, r Range, f LogFilter) (*Logs, error) {
	af, err := azureLogFilter(f)
	if err != nil {
		return nil, err
	}
	sources, err := l.filtered(ctx, items, af)
	if err != nil {
		return nil, err
	}
	from, to := l.azureWindow(r)
	out := &Logs{Workspace: w, Range: r.Key, GeneratedAt: to, Lines: []LogLine{}, Volume: []NamedSeries{}, Services: []string{}, VolumeByLevel: true}
	out.RangeStart = from
	for _, s := range sources {
		out.Services = append(out.Services, s.site.Name)
	}
	sort.Strings(out.Services)
	rows, err := l.logRows(ctx, sources, af, from, to, fmt.Sprintf("\n| order by TimeGenerated desc\n| take %d", azureLogLines))
	if err != nil {
		return nil, err
	}
	for _, row := range rows {
		out.Lines = append(out.Lines, azureLine(row))
	}
	sort.SliceStable(out.Lines, func(i, j int) bool { return out.Lines[i].Time.After(out.Lines[j].Time) })
	if len(out.Lines) > azureLogLines {
		out.Lines = out.Lines[:azureLogLines]
	}
	if len(out.Lines) == azureLogLines {
		out.Older = true
		oldest := out.Lines[len(out.Lines)-1].Time
		out.From = &oldest
	}
	stepKQL, step := azureStep(r)
	volume, err := l.logRows(ctx, sources, azureFilter{where: af.where}, from, to, "\n| summarize n = count() by bin(TimeGenerated, "+stepKQL+"), level")
	if err != nil {
		out.VolumePartial = true
	}
	out.Volume = azureSeries(volume, "level", "n", step, func(row map[string]any) string { return azStr(row["level"]) }, nil, true)
	return out, nil
}

// azureSeries makes one series per group from rows of TimeGenerated, a
// group column and a value. scale turns a value into the series' unit.
// add sums one group's values at a time from several workspaces (counts);
// otherwise the largest is kept (an average or a percentile cannot be summed).
func azureSeries(rows []map[string]any, _ string, value string, _ time.Duration, group func(map[string]any) string, scale func(float64) float64, add bool) []NamedSeries {
	by := map[string]map[int64]float64{}
	for _, row := range rows {
		t := azTime(row["TimeGenerated"])
		if t.IsZero() {
			continue
		}
		g := group(row)
		if by[g] == nil {
			by[g] = map[int64]float64{}
		}
		v := azNum(row[value])
		if scale != nil {
			v = scale(v)
		}
		if add {
			by[g][t.Unix()] += v
		} else {
			by[g][t.Unix()] = math.Max(by[g][t.Unix()], v)
		}
	}
	names := make([]string, 0, len(by))
	for name := range by {
		names = append(names, name)
	}
	sort.Strings(names)
	out := make([]NamedSeries, 0, len(names))
	for _, name := range names {
		points := make([]Point, 0, len(by[name]))
		for t, v := range by[name] {
			points = append(points, Point{T: t, V: v})
		}
		sort.Slice(points, func(i, j int) bool { return points[i].T < points[j].T })
		out = append(out, NamedSeries{Name: name, Points: points})
	}
	return out
}

// LogFacets counts an Azure application's lines by service, level and instance.
func (l *AzureLogs) LogFacets(ctx context.Context, w Workspace, items []AzureCatalogItem, r Range, search string) (*Facets, error) {
	af, err := azureLogFilter(LogFilter{Query: search})
	if err != nil {
		return nil, err
	}
	sources, err := l.filtered(ctx, items, af)
	if err != nil {
		return nil, err
	}
	from, to := l.azureWindow(r)
	rows, err := l.logRows(ctx, sources, af, from, to, "\n| summarize n = count() by _ResourceId, level, host")
	if err != nil {
		return nil, err
	}
	counts := map[string]map[string]float64{"service": {}, "level": {}, "pod": {}}
	for _, row := range rows {
		n := azNum(row["n"])
		counts["service"][azStr(row["_site"])] += n
		counts["level"][azStr(row["level"])] += n
		if h := azStr(row["host"]); h != "" {
			counts["pod"][h] += n
		}
	}
	out := &Facets{Workspace: w, Range: r.Key, GeneratedAt: to, Facets: []Facet{}}
	for _, key := range []string{"service", "level", "pod"} {
		out.Facets = append(out.Facets, facetOf(key, counts[key]))
	}
	return out, nil
}

// LogPatterns groups an Azure application's newest lines by template.
func (l *AzureLogs) LogPatterns(ctx context.Context, w Workspace, items []AzureCatalogItem, r Range, f LogFilter) (*LogPatterns, error) {
	af, err := azureLogFilter(f)
	if err != nil {
		return nil, err
	}
	sources, err := l.filtered(ctx, items, af)
	if err != nil {
		return nil, err
	}
	from, to := l.azureWindow(r)
	rows, err := l.logRows(ctx, sources, af, from, to, fmt.Sprintf("\n| order by TimeGenerated desc\n| take %d", azurePatternLines))
	if err != nil {
		return nil, err
	}
	lines := make([]LogLine, 0, len(rows))
	for _, row := range rows {
		lines = append(lines, azureLine(row))
	}
	truncated := len(rows) >= azurePatternLines
	if truncated {
		from = oldestLine(lines, to)
	}
	return &LogPatterns{Workspace: w, Range: r.Key, GeneratedAt: to, Lines: len(lines), Truncated: truncated, CoveredFrom: from.UTC(),
		Patterns: patternsOf(lines, from, to.Sub(from), nil)}, nil
}

// azureLogGroups maps log analytics groupings to the shared columns.
var azureLogGroups = map[string]string{"service_name": "_ResourceId", "detected_level": "level", "pod": "host"}

// LogAnalytics counts an Azure application's lines over time by a grouping.
func (l *AzureLogs) LogAnalytics(ctx context.Context, w Workspace, items []AzureCatalogItem, r Range, f LogFilter, groupBy string) (*LogAnalytics, error) {
	col, ok := azureLogGroups[groupBy]
	if !ok {
		return nil, ErrInvalidGrouping
	}
	af, err := azureLogFilter(f)
	if err != nil {
		return nil, err
	}
	sources, err := l.filtered(ctx, items, af)
	if err != nil {
		return nil, err
	}
	from, to := l.azureWindow(r)
	stepKQL, step := azureStep(r)
	rows, err := l.logRows(ctx, sources, af, from, to, "\n| summarize n = count() by bin(TimeGenerated, "+stepKQL+"), "+col)
	if err != nil {
		return nil, err
	}
	name := func(row map[string]any) string {
		if col == "_ResourceId" {
			return azStr(row["_site"])
		}
		return azStr(row[col])
	}
	out := &LogAnalytics{Workspace: w, Range: r.Key, GeneratedAt: to, GroupBy: groupBy, Series: azureSeries(rows, col, "n", step, name, nil, true), Totals: []NameCount{}}
	totals := map[string]float64{}
	for _, row := range rows {
		totals[name(row)] += azNum(row["n"])
	}
	for n, c := range totals {
		out.Totals = append(out.Totals, NameCount{Name: n, Count: c})
	}
	sort.Slice(out.Totals, func(i, j int) bool { return out.Totals[i].Count > out.Totals[j].Count })
	if len(out.Series) > azureMaxGroups {
		keep := map[string]bool{}
		for i := 0; i < len(out.Totals) && i < azureMaxGroups; i++ {
			keep[out.Totals[i].Name] = true
		}
		series := out.Series[:0:0]
		for _, s := range out.Series {
			if keep[s.Name] {
				series = append(series, s)
			}
		}
		out.Series = series
	}
	return out, nil
}

// azureTraceFilter is a Traces request as KQL over the span columns.
func azureTraceFilter(f TraceFilter) (azureFilter, error) {
	extra := []QueryTerm{}
	if f.Service != "" {
		extra = append(extra, QueryTerm{Key: "service", Value: f.Service})
	}
	if f.ErrorsOnly {
		extra = append(extra, QueryTerm{Key: "status", Value: "error"})
	}
	af, err := azureSearch(f.Query, azureSpanColumns, []string{"Name", "tostring(column_ifexists(\"Url\", \"\"))", "target"}, extra)
	if err != nil {
		return af, err
	}
	if f.MinMs > 0 {
		af.where = append(af.where, fmt.Sprintf("DurationMs >= %d", f.MinMs))
	}
	return af, nil
}

// spanRows runs a tail over the checked App Services' Application Insights.
func (l *AzureLogs) spanRows(ctx context.Context, sources []azureLogSource, af azureFilter, from, to time.Time, tail string) ([]map[string]any, error) {
	return l.spanParts(ctx, sources, from, to, func(base func(string) string) func(string) string {
		return func(ids string) string { return base(ids) + af.kql() + tail }
	})
}

// Traces lists an Azure application's requests (Application Insights), newest first.
func (l *AzureLogs) Traces(ctx context.Context, w Workspace, items []AzureCatalogItem, r Range, f TraceFilter) (*Traces, error) {
	af, err := azureTraceFilter(f)
	if err != nil {
		return nil, err
	}
	sources, err := l.filtered(ctx, items, af)
	if err != nil {
		return nil, err
	}
	from, to := l.azureWindow(r)
	// Each listed request's operation: how many spans and failures it has.
	rows, err := l.queryParts(ctx, insightParts(sources), from, to, func(ids string) string {
		return "let top = " + azureRequests(ids) + "\n| extend target = \"\"" + af.kql() + fmt.Sprintf(`
| order by TimeGenerated desc
| take %d
| project TimeGenerated, _ResourceId, OperationId, Name, Url, code, DurationMs, status;
let ops = top | distinct OperationId;
top
| join kind=leftouter (union isfuzzy=true AppRequests, AppDependencies
  | where _ResourceId in~ %s and OperationId in (ops)
  | summarize spans = count(), failed = countif(Success == false) by OperationId) on OperationId`, azureTraceRows, ids)
	})
	http, err2 := l.queryParts(ctx, httpParts(sources), from, to, func(ids string) string {
		return azureHTTPSpans(ids) + af.kql() + fmt.Sprintf(`
| order by TimeGenerated desc
| take %d
| project TimeGenerated, _ResourceId, OperationId, Name, Url, code, DurationMs, status`, azureTraceRows)
	})
	rows = append(rows, http...)
	if len(rows) == 0 && (err != nil || err2 != nil) {
		return nil, errors.Join(err, err2)
	}
	out := &Traces{Workspace: w, Range: r.Key, GeneratedAt: to, Traces: []TraceSummary{}}
	for _, row := range rows {
		errs := int(azNum(row["failed"]))
		if errs == 0 && azStr(row["status"]) == "error" {
			errs = 1
		}
		spans := max(int(azNum(row["spans"])), 1)
		name := azStr(row["Name"])
		out.Traces = append(out.Traces, TraceSummary{TraceID: NormalizeTraceID(azStr(row["OperationId"])), RootService: azStr(row["_site"]), RootName: name,
			Start: azTime(row["TimeGenerated"]), DurationMs: azNum(row["DurationMs"]), Matched: 1, Spans: spans, Errors: errs, SpanName: name, Route: azureRoute(name), Status: azStr(row["code"])})
	}
	sort.SliceStable(out.Traces, func(i, j int) bool { return out.Traces[i].Start.After(out.Traces[j].Start) })
	if len(out.Traces) > azureTraceRows {
		out.Traces = out.Traces[:azureTraceRows]
		out.Sampled = true
	}
	return out, nil
}

// azureRoute is the route of a request named "GET /api/orders/{id}".
func azureRoute(name string) string {
	if _, route, ok := strings.Cut(name, " "); ok {
		return route
	}
	return ""
}

// Spans lists an Azure application's requests and dependencies, newest first.
func (l *AzureLogs) Spans(ctx context.Context, w Workspace, items []AzureCatalogItem, r Range, f TraceFilter) (*SpanHits, error) {
	af, err := azureTraceFilter(f)
	if err != nil {
		return nil, err
	}
	sources, err := l.filtered(ctx, items, af)
	if err != nil {
		return nil, err
	}
	from, to := l.azureWindow(r)
	rows, err := l.spanRows(ctx, sources, af, from, to,
		fmt.Sprintf("\n| order by TimeGenerated desc\n| take %d\n| project TimeGenerated, _ResourceId, OperationId, Id, Name, skind, DurationMs, status", azureTraceRows))
	if err != nil {
		return nil, err
	}
	out := &SpanHits{Workspace: w, Range: r.Key, GeneratedAt: to, Spans: []SpanHit{}}
	for _, row := range rows {
		out.Spans = append(out.Spans, SpanHit{TraceID: NormalizeTraceID(azStr(row["OperationId"])), SpanID: azStr(row["Id"]), Service: azStr(row["_site"]),
			Name: azStr(row["Name"]), Kind: azStr(row["skind"]), Status: azStr(row["status"]), Start: azTime(row["TimeGenerated"]), DurationMs: azNum(row["DurationMs"])})
	}
	sort.SliceStable(out.Spans, func(i, j int) bool { return out.Spans[i].Start.After(out.Spans[j].Start) })
	if len(out.Spans) > azureTraceRows {
		out.Spans = out.Spans[:azureTraceRows]
		out.Sampled = true
	}
	return out, nil
}

// azurePeerKind is the flow map kind of an Application Insights dependency type.
func azurePeerKind(dtype string) string {
	t := strings.ToLower(dtype)
	switch {
	case strings.Contains(t, "sql"), strings.Contains(t, "table"), strings.Contains(t, "cosmos"), strings.Contains(t, "redis"),
		strings.Contains(t, "mongo"), strings.Contains(t, "postgres"), strings.Contains(t, "mysql"), strings.Contains(t, "blob"):
		return "db"
	case strings.Contains(t, "queue"), strings.Contains(t, "service bus"), strings.Contains(t, "event hub"), strings.Contains(t, "kafka"):
		return "queue"
	}
	return "service"
}

// TraceFlow is an Azure application's App Services and what they call.
func (l *AzureLogs) TraceFlow(ctx context.Context, w Workspace, items []AzureCatalogItem, r Range, f TraceFilter) (*TraceFlow, error) {
	af, err := azureTraceFilter(f)
	if err != nil {
		return nil, err
	}
	sources, err := l.filtered(ctx, items, af)
	if err != nil {
		return nil, err
	}
	from, to := l.azureWindow(r)
	rows, err := l.spanRows(ctx, sources, af, from, to,
		"\n| summarize spans = count(), errors = countif(status == \"error\"), avg = avg(DurationMs), traces = dcount(OperationId) by _ResourceId, skind, dtype, target")
	if err != nil {
		return nil, err
	}
	out := &TraceFlow{Workspace: w, Range: r.Key, GeneratedAt: to, Nodes: []FlowNode{}, Edges: []FlowEdge{}, Traces: []TraceCost{}}
	nodes := map[string]*FlowNode{}
	node := func(id, name, kind string, inferred bool) *FlowNode {
		if n := nodes[id]; n != nil {
			return n
		}
		nodes[id] = &FlowNode{ID: id, Name: name, Kind: kind, Inferred: inferred}
		return nodes[id]
	}
	sites := map[string]bool{}
	for _, s := range sources {
		sites[strings.ToLower(s.site.Name)] = true
	}
	weighted := func(n *FlowNode, spans, avg float64) {
		total := n.AvgMs*float64(n.Spans) + avg*spans
		n.Spans += int(spans)
		if n.Spans > 0 {
			n.AvgMs = total / float64(n.Spans)
		}
	}
	for _, row := range rows {
		site := azStr(row["_site"])
		spans, errs, avg := azNum(row["spans"]), int(azNum(row["errors"])), azNum(row["avg"])
		if azStr(row["skind"]) == "server" {
			n := node(site, site, "service", false)
			weighted(n, spans, avg)
			n.Errors += errs
			out.Matched += int(spans)
			continue
		}
		target := azStr(row["target"])
		if target == "" {
			target = azStr(row["dtype"])
		}
		kind := azurePeerKind(azStr(row["dtype"]))
		id := kind + ":" + target
		if kind == "service" && sites[strings.ToLower(strings.Split(target, ".")[0])] {
			// A call to another checked App Service (its host name).
			id, target = strings.Split(target, ".")[0], strings.Split(target, ".")[0]
		}
		peer := node(id, target, kind, kind != "service" || !sites[strings.ToLower(target)])
		weighted(peer, spans, avg)
		peer.Errors += errs
		node(site, site, "service", false)
		out.Edges = append(out.Edges, FlowEdge{From: site, To: id, Calls: int(spans), Traces: int(azNum(row["traces"])), Errors: errs, AvgMs: avg})
	}
	out.Sampled = out.Matched
	for _, n := range nodes {
		out.Nodes = append(out.Nodes, *n)
	}
	sort.Slice(out.Nodes, func(i, j int) bool { return out.Nodes[i].ID < out.Nodes[j].ID })
	sort.Slice(out.Edges, func(i, j int) bool { return out.Edges[i].Calls > out.Edges[j].Calls })
	return out, nil
}

// TraceFacets counts an Azure application's spans by the trace facets.
func (l *AzureLogs) TraceFacets(ctx context.Context, w Workspace, items []AzureCatalogItem, r Range, search string) (*Facets, error) {
	af, err := azureTraceFilter(TraceFilter{Query: search})
	if err != nil {
		return nil, err
	}
	sources, err := l.filtered(ctx, items, af)
	if err != nil {
		return nil, err
	}
	from, to := l.azureWindow(r)
	keys := [][2]string{{"resource", "Name"}, {"status", "status"}, {"http.status_code", "code"}, {"http.method", "method"}, {"kind", "skind"}}
	parts := []string{`(base | summarize n = count() by k = "service", v = tostring(_ResourceId))`}
	for _, k := range keys {
		parts = append(parts, fmt.Sprintf(`(base | summarize n = count() by k = %s, v = tostring(%s) | top %d by n)`, kqlString(k[0]), k[1], maxFacetValues))
	}
	rows, err := l.spanParts(ctx, sources, from, to, func(spans func(string) string) func(string) string {
		return func(ids string) string {
			return "let base = " + spans(ids) + af.kql() + ";\nunion " + strings.Join(parts, ", ")
		}
	})
	if err != nil {
		return nil, err
	}
	counts := map[string]map[string]float64{}
	for _, row := range rows {
		k, v := azStr(row["k"]), azStr(row["v"])
		if k == "service" {
			// The service facet's value is the row's resource id: its App Service.
			v = azStr(row["_site"])
			if v == "" {
				for _, s := range sources {
					if strings.EqualFold(s.component, azStr(row["v"])) {
						v = s.site.Name
					}
				}
			}
		}
		if counts[k] == nil {
			counts[k] = map[string]float64{}
		}
		if v != "" {
			counts[k][v] += azNum(row["n"])
		}
	}
	out := &Facets{Workspace: w, Range: r.Key, GeneratedAt: to, Facets: []Facet{}}
	for _, k := range append([][2]string{{"service", ""}}, keys...) {
		out.Facets = append(out.Facets, facetOf(k[0], counts[k[0]]))
	}
	return out, nil
}

// azureTraceGroups maps trace analytics groupings to span columns.
var azureTraceGroups = map[string]string{"resource.service.name": "_ResourceId", "name": "Name", "span.http.route": "Name", "span.http.method": "method",
	statusCodeKey: "code", "span.http.status_code": "code", "status": "status", "kind": "skind"}

// TraceAnalytics charts an Azure application's spans by a grouping.
func (l *AzureLogs) TraceAnalytics(ctx context.Context, w Workspace, items []AzureCatalogItem, r Range, q TraceAnalyticsQuery) (*TraceAnalytics, error) {
	col, ok := azureTraceGroups[q.GroupBy]
	if !ok {
		return nil, ErrInvalidGrouping
	}
	measure, unit := "", "ms"
	switch q.Measure {
	case "count":
		measure, unit = "count()", "/s"
	case "errors":
		measure, unit = `countif(status == "error")`, "/s"
	case "avg":
		measure = "avg(DurationMs)"
	case "p50", "p95", "p99":
		measure = "percentile(DurationMs, " + strings.TrimPrefix(q.Measure, "p") + ")"
	default:
		return nil, ErrInvalidGrouping
	}
	af, err := azureTraceFilter(TraceFilter{Service: q.Service, Query: q.Query})
	if err != nil {
		return nil, err
	}
	sources, err := l.filtered(ctx, items, af)
	if err != nil {
		return nil, err
	}
	from, to := l.azureWindow(r)
	stepKQL, step := azureStep(r)
	rows, err := l.spanParts(ctx, sources, from, to, func(spans func(string) string) func(string) string {
		return func(ids string) string {
			by := "g = tostring(" + col + ")"
			if col == "_ResourceId" {
				by = "_ResourceId"
			}
			return "let base = " + spans(ids) + af.kql() + ";\nunion (base | summarize v = " + measure + " by bin(TimeGenerated, " + stepKQL + "), " + by + "), " +
				"(base | summarize v = " + measure + " by " + by + " | extend total = true)"
		}
	})
	if err != nil {
		return nil, err
	}
	name := func(row map[string]any) string {
		if col == "_ResourceId" {
			return azStr(row["_site"])
		}
		return azStr(row["g"])
	}
	perSecond := func(v float64) float64 { return v / step.Seconds() }
	var scale func(float64) float64
	if unit == "/s" {
		scale = perSecond
	}
	series, totalRows := []map[string]any{}, []map[string]any{}
	for _, row := range rows {
		if azStr(row["total"]) == "true" {
			totalRows = append(totalRows, row)
		} else {
			series = append(series, row)
		}
	}
	out := &TraceAnalytics{Workspace: w, Range: r.Key, GeneratedAt: to, GroupBy: q.GroupBy, Measure: q.Measure, Unit: unit,
		Series: azureSeries(series, "g", "v", step, name, scale, unit == "/s"), Totals: []NameValue{}}
	totals := map[string]float64{}
	for _, row := range totalRows {
		v := azNum(row["v"])
		if unit == "/s" {
			v /= r.Duration.Seconds()
			totals[name(row)] += v
		} else {
			// Percentiles and averages of one group come from one workspace.
			totals[name(row)] = math.Max(totals[name(row)], v)
		}
	}
	for n, v := range totals {
		value := v
		out.Totals = append(out.Totals, NameValue{Name: n, Value: &value})
	}
	sort.Slice(out.Totals, func(i, j int) bool { return *out.Totals[i].Value > *out.Totals[j].Value })
	out.Series = azureTopSeries(out.Series, out.Totals)
	return out, nil
}

// azureMaxGroups is how many groups an analytics chart draws: the largest.
const azureMaxGroups = 10

// azureTopSeries keeps the series of the largest totals (sorted largest first).
func azureTopSeries(series []NamedSeries, totals []NameValue) []NamedSeries {
	if len(series) <= azureMaxGroups {
		return series
	}
	keep := map[string]bool{}
	for i := 0; i < len(totals) && i < azureMaxGroups; i++ {
		keep[totals[i].Name] = true
	}
	out := series[:0:0]
	for _, s := range series {
		if keep[s.Name] {
			out = append(out, s)
		}
	}
	return out
}

// TraceDetail is one Application Insights operation of an Azure
// application's App Services: its requests and dependencies as spans, its
// exceptions as span events and its traces as the trace's log lines.
func (l *AzureLogs) TraceDetail(ctx context.Context, w Workspace, items []AzureCatalogItem, traceID string, around time.Time) (*TraceDetail, error) {
	if traceID == "" {
		return nil, ErrNotFound
	}
	sources, err := l.filtered(ctx, items, azureFilter{})
	if err != nil {
		return nil, err
	}
	to := l.m.now().UTC().Truncate(30 * time.Second)
	from := to.Add(-7 * 24 * time.Hour)
	if !around.IsZero() {
		from, to = around.Add(-time.Hour), around.Add(time.Hour)
	}
	// Application Insights writes W3C ids without dashes; a dashed id reads the same.
	rows, err := l.queryParts(ctx, insightParts(sources), from, to, func(ids string) string {
		return `union isfuzzy=true withsource = src AppRequests, AppDependencies, AppExceptions, AppTraces
| extend skind = case(src == "AppRequests", "server", src == "AppDependencies", "client", src == "AppExceptions", "exception", "log"),
    target = tostring(column_ifexists("Target", "")), dtype = tostring(column_ifexists("DependencyType", ""))
| where OperationId in~ ` + kqlList([]string{traceID, strings.ReplaceAll(traceID, "-", "")}) + ` and _ResourceId in~ ` + ids + `
| take 2000
| project TimeGenerated, _ResourceId, skind, Id, ParentId, Name, DurationMs, Success, ResultCode, Url = column_ifexists("Url", ""), target, dtype,
    Data = column_ifexists("Data", ""), Message = column_ifexists("Message", ""), SeverityLevel = column_ifexists("SeverityLevel", int(null)),
    ExceptionType = column_ifexists("ExceptionType", ""), OuterMessage = column_ifexists("OuterMessage", ""), AppRoleInstance, AppVersion = column_ifexists("AppVersion", "")`
	})
	// A request from an App Service's HTTP log is a trace of one span.
	http, err2 := l.queryParts(ctx, httpParts(sources), from, to, func(ids string) string {
		return azureHTTPSpans(ids) + `
| where OperationId in~ ` + kqlList([]string{traceID, strings.ReplaceAll(traceID, "-", "")}) + `
| take 1
| project TimeGenerated, _ResourceId, skind, Id, ParentId, Name, DurationMs, Success, ResultCode, Url, target, dtype`
	})
	rows = append(rows, http...)
	if len(rows) == 0 && (err != nil || err2 != nil) {
		return nil, errors.Join(err, err2)
	}
	return azureTraceOf(traceID, rows)
}

// azureTraceOf builds a trace from its Application Insights rows.
func azureTraceOf(traceID string, rows []map[string]any) (*TraceDetail, error) {
	type item struct {
		row   SpanRow
		start time.Time
	}
	spans := []*item{}
	byID := map[string]*item{}
	exceptions, logs := []map[string]any{}, []LogLine{}
	for _, row := range rows {
		switch azStr(row["skind"]) {
		case "server", "client":
			start := azTime(row["TimeGenerated"])
			it := &item{start: start, row: SpanRow{ID: azStr(row["Id"]), ParentID: azStr(row["ParentId"]), Service: azStr(row["_site"]),
				Name: azStr(row["Name"]), Kind: azStr(row["skind"]), DurationMs: azNum(row["DurationMs"]), Error: azStr(row["Success"]) == "false",
				Status: azStr(row["ResultCode"]), Attributes: map[string]string{}, Events: []SpanEvent{},
				Resource: map[string]string{"k8s.pod.name": azStr(row["AppRoleInstance"]), "service.version": azStr(row["AppVersion"])}}}
			set := func(k, v string) {
				if v != "" {
					it.row.Attributes[k] = v
				}
			}
			set("http.url", azStr(row["Url"]))
			set("http.status_code", azStr(row["ResultCode"]))
			set("dependency.type", azStr(row["dtype"]))
			set("peer.service", azStr(row["target"]))
			if data := azStr(row["Data"]); data != "" {
				if len(data) > 2000 {
					data = data[:2000]
				}
				set("dependency.data", data)
			}
			if it.row.Kind == "client" && it.row.Name == "" {
				it.row.Name = strings.TrimSpace(azStr(row["dtype"]) + " " + azStr(row["target"]))
			}
			spans = append(spans, it)
			if it.row.ID != "" {
				byID[it.row.ID] = it
			}
		case "exception":
			exceptions = append(exceptions, row)
		case "log":
			level := "info"
			switch sev := azNum(row["SeverityLevel"]); {
			case sev >= 3:
				level = "error"
			case sev == 2:
				level = "warn"
			}
			logs = append(logs, LogLine{Time: azTime(row["TimeGenerated"]), Service: azStr(row["_site"]), Level: level, Pod: azStr(row["AppRoleInstance"]),
				Message: azStr(row["Message"]), TraceID: NormalizeTraceID(traceID)})
		}
	}
	if len(spans) == 0 {
		return nil, ErrNotFound
	}
	first, last := spans[0].start, spans[0].start
	for _, it := range spans {
		if it.start.Before(first) {
			first = it.start
		}
		if end := it.start.Add(time.Duration(it.row.DurationMs * float64(time.Millisecond))); end.After(last) {
			last = end
		}
	}
	for _, row := range exceptions {
		target := byID[azStr(row["ParentId"])]
		if target == nil {
			target = spans[0]
			for _, it := range spans {
				if it.start.Before(target.start) {
					target = it
				}
			}
		}
		target.row.Error = true
		target.row.Events = append(target.row.Events, SpanEvent{Name: "exception", OffsetMs: float64(azTime(row["TimeGenerated"]).Sub(target.start)) / 1e6,
			Attributes: map[string]string{"exception.type": azStr(row["ExceptionType"]), "exception.message": azStr(row["OuterMessage"])}})
	}
	children := map[string][]*item{}
	roots := []*item{}
	for _, it := range spans {
		it.row.StartMs = float64(it.start.Sub(first)) / 1e6
		if parent := byID[it.row.ParentID]; parent != nil && parent != it {
			children[parent.row.ID] = append(children[parent.row.ID], it)
		} else {
			it.row.ParentID = ""
			roots = append(roots, it)
		}
	}
	byStart := func(list []*item) {
		sort.SliceStable(list, func(i, j int) bool { return list[i].start.Before(list[j].start) })
	}
	byStart(roots)
	out := &TraceDetail{TraceID: NormalizeTraceID(traceID), Start: first, DurationMs: float64(last.Sub(first)) / 1e6, Spans: []SpanRow{}, Logs: logs, NearbyLogs: []LogLine{}}
	seen := map[*item]bool{}
	var walk func(it *item, depth int)
	walk = func(it *item, depth int) {
		if seen[it] {
			return
		}
		seen[it] = true
		it.row.Depth = depth
		out.Spans = append(out.Spans, it.row)
		kids := children[it.row.ID]
		byStart(kids)
		for _, k := range kids {
			walk(k, depth+1)
		}
	}
	for _, root := range roots {
		walk(root, 0)
	}
	selfTimes(out.Spans)
	sort.SliceStable(out.Logs, func(i, j int) bool { return out.Logs[i].Time.Before(out.Logs[j].Time) })
	return out, nil
}

// AzureEndpoint is one route of an App Service.
type AzureEndpoint struct {
	Method   string   `json:"method"`
	Route    string   `json:"route"`
	Requests float64  `json:"requests"`
	RPS      float64  `json:"rps"`
	ErrorPct *float64 `json:"error_pct"`
	P50Ms    *float64 `json:"p50_ms"`
	P95Ms    *float64 `json:"p95_ms"`
	P99Ms    *float64 `json:"p99_ms"`
}

// AzureEndpoints is an App Service's busiest routes over a range.
type AzureEndpoints struct {
	Range string `json:"range"`
	// Source is where they were read: "insights" (Application Insights
	// requests, routes as the app names them) or "http_logs" (App Service
	// HTTP logs, ids in paths replaced by {id}); "" when neither is there.
	Source    string          `json:"source"`
	Endpoints []AzureEndpoint `json:"endpoints"`
}

// azureIDSegment is a path segment that is an id: a number, a GUID or a long hex string.
const azureIDSegment = `/([0-9]+|[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}|[0-9a-fA-F]{24,})(/|$)`

// Endpoints reads one checked App Service's routes.
func (l *AzureLogs) Endpoints(ctx context.Context, item AzureCatalogItem, r Range) (*AzureEndpoints, error) {
	sources, err := l.filtered(ctx, []AzureCatalogItem{item}, azureFilter{})
	if err != nil {
		return nil, err
	}
	out := &AzureEndpoints{Range: r.Key, Endpoints: []AzureEndpoint{}}
	if len(sources) == 0 {
		return out, nil
	}
	from, to := l.azureWindow(r)
	var rows []map[string]any
	if parts := insightParts(sources); len(parts) > 0 {
		out.Source = "insights"
		rows, err = l.queryParts(ctx, parts, from, to, func(ids string) string {
			return azureRequests(ids) + fmt.Sprintf(`
| summarize requests = count(), errors = countif(status == "error"), p50 = percentile(DurationMs, 50), p95 = percentile(DurationMs, 95), p99 = percentile(DurationMs, 99) by Name
| top %d by requests
| extend method = tostring(split(Name, " ")[0]), route = iff(indexof(Name, " ") > 0, substring(Name, indexof(Name, " ") + 1), Name)`, azureEndpointRows)
		})
	} else {
		out.Source = "http_logs"
		rows, err = l.queryParts(ctx, logParts(sources), from, to, func(ids string) string {
			return `AppServiceHTTPLogs
| where _ResourceId in~ ` + ids + ` and ` + azureProbe + `
| extend route = replace_regex(replace_regex(CsUriStem, @"` + azureIDSegment + `", @"/{id}\2"), @"` + azureIDSegment + `", @"/{id}\2")` + fmt.Sprintf(`
| summarize requests = count(), errors = countif(ScStatus >= 500), p50 = percentile(TimeTaken, 50), p95 = percentile(TimeTaken, 95), p99 = percentile(TimeTaken, 99) by method = CsMethod, route
| top %d by requests`, azureEndpointRows)
		})
	}
	if err != nil {
		return nil, err
	}
	for _, row := range rows {
		requests := azNum(row["requests"])
		e := AzureEndpoint{Method: azStr(row["method"]), Route: azStr(row["route"]), Requests: requests, RPS: requests / r.Duration.Seconds(),
			P50Ms: number(azNum(row["p50"])), P95Ms: number(azNum(row["p95"])), P99Ms: number(azNum(row["p99"]))}
		if requests > 0 {
			e.ErrorPct = number(100 * azNum(row["errors"]) / requests)
		}
		out.Endpoints = append(out.Endpoints, e)
	}
	sort.SliceStable(out.Endpoints, func(i, j int) bool { return out.Endpoints[i].Requests > out.Endpoints[j].Requests })
	return out, nil
}

// SiteP95 is each App Service's p95 response time over a range, by name,
// from Application Insights where it is wired, else from its HTTP logs.
func (l *AzureLogs) SiteP95(ctx context.Context, items []AzureCatalogItem, r Range) (map[string]float64, error) {
	sources, err := l.filtered(ctx, items, azureFilter{})
	if err != nil {
		return nil, err
	}
	from, to := l.azureWindow(r)
	out := map[string]float64{}
	insights := insightParts(sources)
	rows, err := l.queryParts(ctx, insights, from, to, func(ids string) string {
		return "AppRequests\n| where _ResourceId in~ " + ids + "\n| summarize p95 = percentile(DurationMs, 95) by _ResourceId"
	})
	if err != nil {
		return nil, err
	}
	for _, row := range rows {
		out[azStr(row["_site"])] = azNum(row["p95"])
	}
	rest := []azureLogSource{}
	for _, s := range sources {
		if _, ok := out[s.site.Name]; !ok {
			rest = append(rest, s)
		}
	}
	rows, err = l.queryParts(ctx, logParts(rest), from, to, func(ids string) string {
		return "AppServiceHTTPLogs\n| where _ResourceId in~ " + ids + " and " + azureProbe + "\n| summarize p95 = percentile(TimeTaken, 95) by _ResourceId"
	})
	if err != nil {
		return out, err
	}
	for _, row := range rows {
		out[azStr(row["_site"])] = azNum(row["p95"])
	}
	return out, nil
}
