package artemis

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"net/http"
	"net/url"
	"slices"
	"sort"
	"strings"
	"sync"
	"time"
)

// An Azure application's logs and traces (2026-12-16). App Services send
// their HTTP, console, app and platform logs to Log Analytics through a
// diagnostic setting, and those wired to Application Insights send requests,
// dependencies, exceptions and traces to a workspace too. AzureLogs reads
// both with the collector's read-only principal (Reader on the resources is
// enough), on demand, for the App Services a workspace checked.
//
// Log Analytics allows a principal about 200 queries in 30 seconds and five
// at a time, so AzureLogs asks one query per Log Analytics workspace (every
// checked App Service that logs there at once), runs at most
// azureLogSlots at a time and keeps each answer azureLogKeep: the pages that
// re-read every 15 seconds ask Azure at most every 30.

// AzureLogs reads Log Analytics for checked App Services.
type AzureLogs struct {
	m   *AzureMonitor
	api string
	// graph runs a Resource Graph query (tests swap it).
	graph func(ctx context.Context, query string) ([]map[string]any, error)
	// diagnostics reads a resource's diagnostic settings' workspace ids.
	diagnostics func(ctx context.Context, id string) ([]string, error)
	slots       chan struct{}

	mu      sync.Mutex
	links   azureLinks
	diag    map[string]azureDiag
	answers map[string]azureAnswer
	// signIns are the workspaces with Entra's sign-in log (azure_signins.go).
	signIns azureDiag
}

// azureLinks are where every App Service's telemetry may be, read from
// Resource Graph at most every azureLinkKeep.
type azureLinks struct {
	at time.Time
	// workspaces maps a Log Analytics workspace id to its customer id.
	workspaces map[string]string
	// insights maps an App Service id to its Application Insights component.
	insights map[string]string
	// components maps a component id to its workspace id.
	components map[string]string
}

type azureDiag struct {
	at         time.Time
	workspaces []string
}

type azureAnswer struct {
	at   time.Time
	rows []map[string]any
}

const (
	azureLogsAPI  = "https://api.loganalytics.io"
	azureLogSlots = 4
	azureLogKeep  = 30 * time.Second
	azureLinkKeep = time.Hour
	// azureLogTimeout bounds one query; Log Analytics answers most in a few seconds.
	azureLogTimeout = 25 * time.Second
	// azureInsightsTag is the tag the portal sets on an App Service wired to
	// Application Insights.
	azureInsightsTag = "hidden-link: /app-insights-resource-id"
)

// ErrAzureLogsUnavailable is an install without an Azure principal.
var ErrAzureLogsUnavailable = errors.New("artemis: azure logs unavailable")

// NewAzureLogs reads Log Analytics with the collector's principal; nil
// without one.
func NewAzureLogs(m *AzureMonitor) *AzureLogs {
	if m == nil {
		return nil
	}
	l := &AzureLogs{m: m, api: azureLogsAPI, slots: make(chan struct{}, azureLogSlots), diag: map[string]azureDiag{}, answers: map[string]azureAnswer{}}
	l.graph = l.resourceGraph
	l.diagnostics = l.diagnosticWorkspaces
	return l
}

// azureLogSource is where one checked App Service's telemetry is: the Log
// Analytics workspaces (customer ids) its diagnostic logs go to, and its
// Application Insights component with that component's workspace.
type azureLogSource struct {
	site       AzureCatalogItem
	logs       []string
	component  string
	insightsWS string
}

// sources finds each App Service's workspaces. Sites with neither are left out.
func (l *AzureLogs) sources(ctx context.Context, items []AzureCatalogItem) ([]azureLogSource, error) {
	links, err := l.linksNow(ctx)
	if err != nil {
		return nil, err
	}
	sites := []AzureCatalogItem{}
	for _, item := range items {
		if strings.EqualFold(item.Type, "microsoft.web/sites") && ValidAzureResource(item.ID) {
			sites = append(sites, item)
		}
	}
	out := make([]azureLogSource, len(sites))
	var wg sync.WaitGroup
	limit := make(chan struct{}, 8)
	for i, site := range sites {
		out[i].site = site
		if component := links.insights[site.ID]; component != "" {
			if ws := links.workspaces[links.components[component]]; ws != "" {
				out[i].component, out[i].insightsWS = component, ws
			}
		}
		wg.Add(1)
		go func(i int, id string) {
			defer wg.Done()
			limit <- struct{}{}
			defer func() { <-limit }()
			for _, ws := range l.siteDiagnostics(ctx, id) {
				if customer := links.workspaces[ws]; customer != "" {
					out[i].logs = append(out[i].logs, customer)
				}
			}
		}(i, site.ID)
	}
	wg.Wait()
	kept := out[:0]
	for _, s := range out {
		if len(s.logs) > 0 || s.component != "" {
			kept = append(kept, s)
		}
	}
	return kept, nil
}

// siteDiagnostics is a site's diagnostic workspaces, kept azureLinkKeep;
// a failure reads as none (and is tried again after a minute).
func (l *AzureLogs) siteDiagnostics(ctx context.Context, id string) []string {
	now := l.m.now()
	l.mu.Lock()
	if d, ok := l.diag[id]; ok && now.Before(d.at) {
		l.mu.Unlock()
		return d.workspaces
	}
	l.mu.Unlock()
	workspaces, err := l.diagnostics(ctx, id)
	keep := azureLinkKeep
	if err != nil {
		slog.WarnContext(ctx, "azure logs: diagnostic settings unread", slog.String("resource", id), slog.String("cause", err.Error()))
		workspaces, keep = nil, time.Minute
	}
	l.mu.Lock()
	l.diag[id] = azureDiag{at: now.Add(keep), workspaces: workspaces}
	l.mu.Unlock()
	return workspaces
}

func (l *AzureLogs) linksNow(ctx context.Context) (azureLinks, error) {
	now := l.m.now()
	l.mu.Lock()
	if l.links.workspaces != nil && now.Sub(l.links.at) < azureLinkKeep {
		links := l.links
		l.mu.Unlock()
		return links, nil
	}
	l.mu.Unlock()
	links := azureLinks{at: now, workspaces: map[string]string{}, insights: map[string]string{}, components: map[string]string{}}
	rows, err := l.graph(ctx, `resources | where type =~ 'microsoft.operationalinsights/workspaces' | project id = tolower(id), customer = tostring(properties.customerId)`)
	if err != nil {
		return links, err
	}
	for _, row := range rows {
		if id, customer := azStr(row["id"]), azStr(row["customer"]); id != "" && customer != "" {
			links.workspaces[id] = customer
		}
	}
	rows, err = l.graph(ctx, `resources | where type =~ 'microsoft.insights/components' | project id = tolower(id), name = tolower(name), workspace = tolower(tostring(properties.WorkspaceResourceId))`)
	if err != nil {
		return links, err
	}
	byName := map[string]string{}
	for _, row := range rows {
		if id := azStr(row["id"]); id != "" {
			links.components[id] = azStr(row["workspace"])
			byName[azStr(row["name"])] = id
		}
	}
	rows, err = l.graph(ctx, `resources | where type =~ 'microsoft.web/sites' | project id = tolower(id), name = tolower(name), insights = tolower(tostring(tags['`+azureInsightsTag+`']))`)
	if err != nil {
		return links, err
	}
	for _, row := range rows {
		id := azStr(row["id"])
		if component := azStr(row["insights"]); component != "" {
			if _, ok := links.components[component]; ok {
				links.insights[id] = component
				continue
			}
		}
		// A component named as the App Service is the portal's default.
		if component, ok := byName[azStr(row["name"])]; ok {
			links.insights[id] = component
		}
	}
	l.mu.Lock()
	l.links = links
	l.mu.Unlock()
	return links, nil
}

// resourceGraph runs one Resource Graph query over every subscription the
// principal reads (up to 5000 rows: the catalog is about two thousand).
func (l *AzureLogs) resourceGraph(ctx context.Context, query string) ([]map[string]any, error) {
	token, err := l.m.token(ctx, azureManagement)
	if err != nil {
		return nil, err
	}
	body, _ := json.Marshal(map[string]any{"query": query, "options": map[string]any{"resultFormat": "objectArray", "$top": 5000}})
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, l.m.management+"/providers/Microsoft.ResourceGraph/resources?api-version=2021-03-01", bytes.NewReader(body))
	if err != nil {
		return nil, err
	}
	req.Header.Set("Authorization", "Bearer "+token)
	req.Header.Set("Content-Type", "application/json")
	var out struct {
		Data []map[string]any `json:"data"`
	}
	if err := l.m.do(req, &out); err != nil {
		return nil, fmt.Errorf("azure resource graph: %w", err)
	}
	return out.Data, nil
}

// diagnosticWorkspaces reads which Log Analytics workspaces a resource's
// diagnostic settings send to.
func (l *AzureLogs) diagnosticWorkspaces(ctx context.Context, id string) ([]string, error) {
	token, err := l.m.token(ctx, azureManagement)
	if err != nil {
		return nil, err
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, l.m.management+id+"/providers/microsoft.insights/diagnosticSettings?api-version=2021-05-01-preview", nil)
	if err != nil {
		return nil, err
	}
	req.Header.Set("Authorization", "Bearer "+token)
	var out struct {
		Value []struct {
			Properties struct {
				WorkspaceID string `json:"workspaceId"`
			} `json:"properties"`
		} `json:"value"`
	}
	if err := l.m.do(req, &out); err != nil {
		return nil, err
	}
	list := []string{}
	for _, v := range out.Value {
		if ws := strings.ToLower(strings.TrimSpace(v.Properties.WorkspaceID)); ws != "" && !slices.Contains(list, ws) {
			list = append(list, ws)
		}
	}
	return list, nil
}

// query runs KQL in one Log Analytics workspace over [from, to), its answer
// kept azureLogKeep. Rows come as column name → value.
func (l *AzureLogs) query(ctx context.Context, workspace, kql string, from, to time.Time) ([]map[string]any, error) {
	sum := sha256.Sum256([]byte(workspace + "\x00" + kql + "\x00" + from.UTC().Format(time.RFC3339) + "\x00" + to.UTC().Format(time.RFC3339)))
	key := hex.EncodeToString(sum[:])
	now := l.m.now()
	l.mu.Lock()
	if a, ok := l.answers[key]; ok && now.Sub(a.at) < azureLogKeep {
		l.mu.Unlock()
		return a.rows, nil
	}
	for k, a := range l.answers {
		if now.Sub(a.at) >= azureLogKeep {
			delete(l.answers, k)
		}
	}
	l.mu.Unlock()
	select {
	case l.slots <- struct{}{}:
	case <-ctx.Done():
		return nil, ctx.Err()
	}
	defer func() { <-l.slots }()
	ctx, cancel := context.WithTimeout(ctx, azureLogTimeout)
	defer cancel()
	token, err := l.m.token(ctx, azureLogsAPI)
	if err != nil {
		return nil, err
	}
	body, _ := json.Marshal(map[string]string{"query": kql, "timespan": from.UTC().Format(time.RFC3339) + "/" + to.UTC().Format(time.RFC3339)})
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, l.api+"/v1/workspaces/"+url.PathEscape(workspace)+"/query", bytes.NewReader(body))
	if err != nil {
		return nil, err
	}
	req.Header.Set("Authorization", "Bearer "+token)
	req.Header.Set("Content-Type", "application/json")
	var out struct {
		Tables []struct {
			Columns []struct {
				Name string `json:"name"`
			} `json:"columns"`
			Rows [][]any `json:"rows"`
		} `json:"tables"`
	}
	if err := l.m.do(req, &out); err != nil {
		// A workspace with none of the tables (nothing ever logged there) has no rows.
		var e *azureHTTPError
		if errors.As(err, &e) && e.status == http.StatusBadRequest && strings.Contains(strings.ToLower(e.message), "resolve table") {
			return []map[string]any{}, nil
		}
		return nil, fmt.Errorf("azure log query: %w", err)
	}
	rows := []map[string]any{}
	if len(out.Tables) > 0 {
		t := out.Tables[0]
		for _, raw := range t.Rows {
			row := make(map[string]any, len(t.Columns))
			for i, c := range t.Columns {
				if i < len(raw) {
					row[c.Name] = raw[i]
				}
			}
			rows = append(rows, row)
		}
	}
	l.mu.Lock()
	l.answers[key] = azureAnswer{at: now, rows: rows}
	l.mu.Unlock()
	return rows, nil
}

// azureQueryPart is one workspace's query and the sites it covers.
type azureQueryPart struct {
	workspace string
	ids       []string
	// names maps a resource id (site or component) to its App Service's name.
	names map[string]string
}

// logParts groups the sources by the workspace their diagnostic logs go to.
func logParts(sources []azureLogSource) []azureQueryPart {
	return groupParts(sources, func(s azureLogSource) []azurePartID {
		out := []azurePartID{}
		for _, ws := range s.logs {
			out = append(out, azurePartID{ws, s.site.ID})
		}
		return out
	})
}

// insightParts groups the sources by their Application Insights workspace.
func insightParts(sources []azureLogSource) []azureQueryPart {
	return groupParts(sources, func(s azureLogSource) []azurePartID {
		if s.component == "" {
			return nil
		}
		return []azurePartID{{s.insightsWS, s.component}}
	})
}

// httpParts groups the sources with no Application Insights by the
// workspaces their HTTP logs go to: their requests stand in for traces.
func httpParts(sources []azureLogSource) []azureQueryPart {
	return groupParts(sources, func(s azureLogSource) []azurePartID {
		if s.component != "" {
			return nil
		}
		out := []azurePartID{}
		for _, ws := range s.logs {
			out = append(out, azurePartID{ws, s.site.ID})
		}
		return out
	})
}

type azurePartID struct{ workspace, id string }

func groupParts(sources []azureLogSource, of func(azureLogSource) []azurePartID) []azureQueryPart {
	byWS := map[string]*azureQueryPart{}
	order := []string{}
	for _, s := range sources {
		for _, p := range of(s) {
			part := byWS[p.workspace]
			if part == nil {
				part = &azureQueryPart{workspace: p.workspace, names: map[string]string{}}
				byWS[p.workspace] = part
				order = append(order, p.workspace)
			}
			if _, ok := part.names[p.id]; !ok {
				part.ids = append(part.ids, p.id)
				part.names[p.id] = s.site.Name
			}
		}
	}
	sort.Strings(order)
	out := make([]azureQueryPart, 0, len(order))
	for _, ws := range order {
		out = append(out, *byWS[ws])
	}
	return out
}

// queryParts runs one query per part (the KQL made for its ids) side by
// side and joins the rows, each with "_site" set to its App Service. A
// workspace that fails is reported; the rest still answer.
func (l *AzureLogs) queryParts(ctx context.Context, parts []azureQueryPart, from, to time.Time, kql func(ids string) string) ([]map[string]any, error) {
	var (
		mu   sync.Mutex
		rows []map[string]any
		errs []error
		wg   sync.WaitGroup
	)
	for _, part := range parts {
		wg.Add(1)
		go func(part azureQueryPart) {
			defer wg.Done()
			got, err := l.query(ctx, part.workspace, kql(kqlList(part.ids)), from, to)
			mu.Lock()
			defer mu.Unlock()
			if err != nil {
				errs = append(errs, err)
				return
			}
			for _, row := range got {
				copyRow := make(map[string]any, len(row)+1)
				for k, v := range row {
					copyRow[k] = v
				}
				copyRow["_site"] = part.names[strings.ToLower(azStr(row["_ResourceId"]))]
				rows = append(rows, copyRow)
			}
		}(part)
	}
	wg.Wait()
	if len(errs) > 0 && len(errs) == len(parts) {
		return nil, errors.Join(errs...)
	}
	for _, err := range errs {
		slog.WarnContext(ctx, "azure logs: a workspace did not answer", slog.String("cause", err.Error()))
	}
	return rows, nil
}

// kqlString is a KQL string literal of s.
func kqlString(s string) string {
	s = strings.NewReplacer(`\`, `\\`, `"`, `\"`, "\n", " ", "\r", " ", "\x00", "").Replace(s)
	return `"` + s + `"`
}

// kqlList is a KQL list of string literals: ("a", "b").
func kqlList(values []string) string {
	quoted := make([]string, 0, len(values))
	for _, v := range values {
		quoted = append(quoted, kqlString(v))
	}
	return "(" + strings.Join(quoted, ", ") + ")"
}

func azStr(v any) string {
	switch t := v.(type) {
	case string:
		return t
	case nil:
		return ""
	case float64:
		return fmt.Sprintf("%g", t)
	case bool:
		if t {
			return "true"
		}
		return "false"
	default:
		return fmt.Sprint(t)
	}
}

func azNum(v any) float64 {
	switch t := v.(type) {
	case float64:
		return t
	case int:
		return float64(t)
	case int64:
		return float64(t)
	case json.Number:
		f, _ := t.Float64()
		return f
	case string:
		var f float64
		_, _ = fmt.Sscan(t, &f)
		return f
	}
	return 0
}

func azTime(v any) time.Time {
	t, _ := time.Parse(time.RFC3339Nano, azStr(v))
	return t.UTC()
}
