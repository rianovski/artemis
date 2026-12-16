package httpapi

import (
	"context"
	"errors"
	"net/http"
	"strconv"
	"strings"
	"time"

	"artemis-insight/internal/observability/artemis"
)

// ObservabilityAzureLogs reads an Azure application's logs and traces from
// Log Analytics (artemis.AzureLogs).
type ObservabilityAzureLogs interface {
	Logs(ctx context.Context, w artemis.Workspace, items []artemis.AzureCatalogItem, r artemis.Range, f artemis.LogFilter) (*artemis.Logs, error)
	LogFacets(ctx context.Context, w artemis.Workspace, items []artemis.AzureCatalogItem, r artemis.Range, search string) (*artemis.Facets, error)
	LogPatterns(ctx context.Context, w artemis.Workspace, items []artemis.AzureCatalogItem, r artemis.Range, f artemis.LogFilter) (*artemis.LogPatterns, error)
	LogAnalytics(ctx context.Context, w artemis.Workspace, items []artemis.AzureCatalogItem, r artemis.Range, f artemis.LogFilter, groupBy string) (*artemis.LogAnalytics, error)
	Traces(ctx context.Context, w artemis.Workspace, items []artemis.AzureCatalogItem, r artemis.Range, f artemis.TraceFilter) (*artemis.Traces, error)
	Spans(ctx context.Context, w artemis.Workspace, items []artemis.AzureCatalogItem, r artemis.Range, f artemis.TraceFilter) (*artemis.SpanHits, error)
	TraceFlow(ctx context.Context, w artemis.Workspace, items []artemis.AzureCatalogItem, r artemis.Range, f artemis.TraceFilter) (*artemis.TraceFlow, error)
	TraceFacets(ctx context.Context, w artemis.Workspace, items []artemis.AzureCatalogItem, r artemis.Range, search string) (*artemis.Facets, error)
	TraceAnalytics(ctx context.Context, w artemis.Workspace, items []artemis.AzureCatalogItem, r artemis.Range, q artemis.TraceAnalyticsQuery) (*artemis.TraceAnalytics, error)
	TraceDetail(ctx context.Context, w artemis.Workspace, items []artemis.AzureCatalogItem, traceID string, around time.Time) (*artemis.TraceDetail, error)
	Endpoints(ctx context.Context, item artemis.AzureCatalogItem, r artemis.Range) (*artemis.AzureEndpoints, error)
	SiteP95(ctx context.Context, items []artemis.AzureCatalogItem, r artemis.Range) (map[string]float64, error)
}

// WithAzureLogs adds an Azure application's Logs and Traces; nil (no
// principal) answers them empty.
func (h *ConsoleObservabilityHandler) WithAzureLogs(logs ObservabilityAzureLogs) *ConsoleObservabilityHandler {
	h.azureLogs = logs
	return h
}

// azureTelemetryPages are the pages an Azure application reads from Log Analytics.
var azureTelemetryPages = map[string]bool{"logs": true, "log-facets": true, "log-patterns": true, "log-analytics": true,
	"traces": true, "spans": true, "trace-flow": true, "trace-facets": true, "trace-analytics": true, "trace": true, "azure-endpoints": true}

// azureSiteP95Budget is how long Performance waits for the App Services'
// p95 from Log Analytics before it shows their average response time.
const azureSiteP95Budget = 6 * time.Second

// azureTelemetry answers an Azure application's Logs and Traces pages.
func (h *ConsoleObservabilityHandler) azureTelemetry(w http.ResponseWriter, r *http.Request, want artemis.Workspace, page string, rng artemis.Range) {
	query := r.URL.Query()
	items, err := h.azureItems(r, want)
	if err != nil {
		h.logFailure(r, "azure "+page, err)
		writeJSONError(w, http.StatusBadGateway, observabilityUnavailable)
		return
	}
	logs := h.azureLogs
	if logs == nil {
		h.azureTelemetryEmpty(w, r, want, page, rng)
		return
	}
	logFilter := func() (artemis.LogFilter, bool) {
		f := artemis.LogFilter{Service: strings.TrimSpace(query.Get("service")), Level: strings.TrimSpace(query.Get("level")), Text: strings.TrimSpace(query.Get("q")),
			TraceID: traceIDParam(query.Get("trace_id")), Query: strings.TrimSpace(query.Get("search"))}
		before, ok := beforeParam(query.Get("before"))
		f.Before = before
		return f, ok && f.Validate() == nil
	}
	traceFilter := func() (artemis.TraceFilter, bool) {
		f := artemis.TraceFilter{Service: strings.TrimSpace(query.Get("service")), ErrorsOnly: query.Get("errors") == "1", Query: strings.TrimSpace(query.Get("search"))}
		if raw := strings.TrimSpace(query.Get("min_ms")); raw != "" {
			n, err := strconv.Atoi(raw)
			if err != nil || n < 0 || n > 600000 {
				return f, false
			}
			f.MinMs = n
		}
		return f, f.Service == "" || artemis.ValidLabel(f.Service)
	}
	var body any
	switch page {
	case "logs", "log-patterns", "log-analytics":
		f, ok := logFilter()
		if !ok {
			writeJSONError(w, http.StatusBadRequest, "invalid filter")
			return
		}
		switch page {
		case "logs":
			body, err = logs.Logs(r.Context(), want, items, rng, f)
		case "log-patterns":
			body, err = logs.LogPatterns(r.Context(), want, items, rng, f)
		default:
			body, err = logs.LogAnalytics(r.Context(), want, items, rng, f, query.Get("group_by"))
		}
	case "log-facets":
		body, err = logs.LogFacets(r.Context(), want, items, rng, strings.TrimSpace(query.Get("search")))
	case "traces", "spans", "trace-flow":
		f, ok := traceFilter()
		if !ok {
			writeJSONError(w, http.StatusBadRequest, "invalid filter")
			return
		}
		switch page {
		case "spans":
			body, err = logs.Spans(r.Context(), want, items, rng, f)
		case "trace-flow":
			body, err = logs.TraceFlow(r.Context(), want, items, rng, f)
		default:
			body, err = logs.Traces(r.Context(), want, items, rng, f)
		}
	case "trace-facets":
		body, err = logs.TraceFacets(r.Context(), want, items, rng, strings.TrimSpace(query.Get("search")))
	case "trace-analytics":
		body, err = logs.TraceAnalytics(r.Context(), want, items, rng, artemis.TraceAnalyticsQuery{GroupBy: query.Get("group_by"), Measure: query.Get("measure"),
			Service: strings.TrimSpace(query.Get("service")), Query: strings.TrimSpace(query.Get("search"))})
	case "trace":
		var around time.Time
		if raw := strings.TrimSpace(query.Get("at")); raw != "" {
			around, _ = time.Parse(time.RFC3339Nano, raw)
		}
		body, err = logs.TraceDetail(r.Context(), want, items, traceIDParam(query.Get("trace_id")), around)
		if errors.Is(err, artemis.ErrNotFound) {
			writeJSONError(w, http.StatusNotFound, "trace not found")
			return
		}
	case "azure-endpoints":
		id := strings.ToLower(strings.TrimSpace(query.Get("id")))
		var site *artemis.AzureCatalogItem
		for i := range items {
			if items[i].ID == id && strings.EqualFold(items[i].Type, "microsoft.web/sites") {
				site = &items[i]
			}
		}
		if site == nil {
			writeJSONError(w, http.StatusNotFound, "resource not found")
			return
		}
		body, err = logs.Endpoints(r.Context(), *site, rng)
	}
	switch {
	case errors.Is(err, artemis.ErrInvalidSearch):
		writeJSONError(w, http.StatusBadRequest, "invalid search")
		return
	case errors.Is(err, artemis.ErrInvalidGrouping):
		writeJSONError(w, http.StatusBadRequest, "invalid grouping")
		return
	case err != nil:
		h.logFailure(r, "azure "+page, err)
		writeJSONError(w, http.StatusBadGateway, observabilityUnavailable)
		return
	}
	writeJSON(w, r, http.StatusOK, body)
}

// azureTelemetryEmpty is what the pages read on an install with no Azure
// principal: nothing, not an error.
func (h *ConsoleObservabilityHandler) azureTelemetryEmpty(w http.ResponseWriter, r *http.Request, want artemis.Workspace, page string, rng artemis.Range) {
	now := time.Now().UTC()
	var body any
	switch page {
	case "logs":
		body = &artemis.Logs{Workspace: want, Range: rng.Key, GeneratedAt: now, Lines: []artemis.LogLine{}, Volume: []artemis.NamedSeries{}, Services: []string{}}
	case "log-facets", "trace-facets":
		body = &artemis.Facets{Workspace: want, Range: rng.Key, GeneratedAt: now, Facets: []artemis.Facet{}}
	case "log-patterns":
		body = &artemis.LogPatterns{Workspace: want, Range: rng.Key, GeneratedAt: now, Patterns: []artemis.LogPattern{}}
	case "log-analytics":
		body = &artemis.LogAnalytics{Workspace: want, Range: rng.Key, GeneratedAt: now, Series: []artemis.NamedSeries{}, Totals: []artemis.NameCount{}}
	case "traces":
		body = &artemis.Traces{Workspace: want, Range: rng.Key, GeneratedAt: now, Traces: []artemis.TraceSummary{}}
	case "spans":
		body = &artemis.SpanHits{Workspace: want, Range: rng.Key, GeneratedAt: now, Spans: []artemis.SpanHit{}}
	case "trace-flow":
		body = &artemis.TraceFlow{Workspace: want, Range: rng.Key, GeneratedAt: now, Nodes: []artemis.FlowNode{}, Edges: []artemis.FlowEdge{}, Traces: []artemis.TraceCost{}}
	case "trace-analytics":
		body = &artemis.TraceAnalytics{Workspace: want, Range: rng.Key, GeneratedAt: now, Series: []artemis.NamedSeries{}, Totals: []artemis.NameValue{}}
	case "azure-endpoints":
		body = &artemis.AzureEndpoints{Range: rng.Key, Endpoints: []artemis.AzureEndpoint{}}
	default:
		writeJSONError(w, http.StatusNotFound, "trace not found")
		return
	}
	writeJSON(w, r, http.StatusOK, body)
}

// withSiteP95 puts each App Service's p95 (Log Analytics) on Performance in
// place of its average; one Log Analytics cannot read in time keeps the average.
func (h *ConsoleObservabilityHandler) withSiteP95(ctx context.Context, overview *artemis.Overview, items []artemis.AzureCatalogItem, rng artemis.Range) {
	if h.azureLogs == nil || overview == nil || len(overview.Services) == 0 {
		return
	}
	ctx, cancel := context.WithTimeout(ctx, azureSiteP95Budget)
	defer cancel()
	p95, err := h.azureLogs.SiteP95(ctx, items, rng)
	if err != nil && len(p95) == 0 {
		return
	}
	var worst *float64
	for i := range overview.Services {
		row := &overview.Services[i]
		if v, ok := p95[row.Name]; ok {
			value := v
			row.P95Ms, row.LatencyIsMean = &value, false
		}
		if row.P95Ms != nil && (worst == nil || *row.P95Ms > *worst) {
			value := *row.P95Ms
			worst = &value
		}
	}
	overview.Tiles.WorstP95Ms = worst
}
