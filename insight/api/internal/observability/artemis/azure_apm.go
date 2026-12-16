package artemis

import (
	"context"
	"fmt"
	"regexp"
	"sort"
	"strings"
	"sync"
)

// An Azure application's APM pages (2026-12-16): its workspace's checked App
// Services are its services. Azure Monitor gives each one a per-minute total
// of requests and of 5xx and an average response time, no percentile, no
// endpoint and no trace; the pages show what there is. P95Ms carries the
// average response time (the page says so for an Azure application).

const (
	azureSitePrefix = "azure_microsoft_web_sites_"
	// azureAPMWindow is how far back "now" averages: Azure's minutes arrive
	// two or three minutes late, so a five-minute window can hold one point.
	azureAPMWindow = "[10m]"
	// azureAPMStep fills the gap between two of the collector's minutes.
	azureAPMStep = "[3m]"
)

// azureSiteSelector matches the App Services among items by resource id.
func azureSiteSelector(items []AzureCatalogItem) string {
	ids := []string{}
	for _, item := range items {
		if item.Kind == "appservice" {
			ids = append(ids, regexp.QuoteMeta(item.ID))
		}
	}
	if len(ids) == 0 {
		return ""
	}
	sort.Strings(ids)
	return fmt.Sprintf(`{resourceID=~%s}`, quote(strings.Join(ids, "|")))
}

type azureSiteNow struct {
	name, group string
	rps, errPct *float64
	meanMs      *float64
}

type azureSiteRead struct {
	sites                    []azureSiteNow
	traffic, errors, latency []NamedSeries
	at                       Range
}

func (s *Service) azureSites(ctx context.Context, items []AzureCatalogItem, r Range) (*azureSiteRead, error) {
	sel := azureSiteSelector(items)
	if sel == "" {
		return &azureSiteRead{}, nil
	}
	key := "azure-apm|" + sel + "|" + r.Key
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.azureSitesRead(ctx, sel, r) })
	if err != nil {
		return nil, err
	}
	return value.(*azureSiteRead), nil
}

func (s *Service) azureSitesRead(ctx context.Context, sel string, r Range) (*azureSiteRead, error) {
	const by = "resourceID, resourceName, resourceGroup"
	metric := func(name string) string { return azureSitePrefix + name + sel }
	now := func(name string) string {
		return fmt.Sprintf("max by (%s) (avg_over_time(%s%s))", by, metric(name), azureAPMWindow)
	}
	line := func(name string) string {
		return fmt.Sprintf("max by (resourceName) (last_over_time(%s%s))", metric(name), azureAPMStep)
	}
	b := s.newBatch(ctx, r)
	b.instant("req", now("requests_total_count"))
	b.instant("5xx", now("http5xx_total_count"))
	b.instant("resp", now("httpresponsetime_average_seconds"))
	b.rangeQuery("traffic", line("requests_total_count")+" / 60")
	b.rangeQuery("errors", fmt.Sprintf("100 * %s / (%s > 0)", line("http5xx_total_count"), line("requests_total_count")))
	b.rangeQuery("latency", line("httpresponsetime_average_seconds")+" * 1000")
	if err := b.wait(); err != nil {
		return nil, err
	}
	byID := map[string]*azureSiteNow{}
	order := []string{}
	site := func(labels map[string]string) *azureSiteNow {
		id := labels["resourceID"]
		if byID[id] == nil {
			byID[id] = &azureSiteNow{name: azureName(labels), group: labels["resourceGroup"]}
			order = append(order, id)
		}
		return byID[id]
	}
	requests := map[string]float64{}
	for _, sample := range b.samples["req"] {
		site(sample.Labels).rps = number(sample.Value / 60)
		requests[sample.Labels["resourceID"]] = sample.Value
	}
	for _, sample := range b.samples["5xx"] {
		row := site(sample.Labels)
		if total := requests[sample.Labels["resourceID"]]; total > 0 {
			row.errPct = number(100 * sample.Value / total)
		} else if row.rps != nil {
			zero := 0.0
			row.errPct = &zero
		}
	}
	for _, sample := range b.samples["resp"] {
		site(sample.Labels).meanMs = number(sample.Value * 1000)
	}
	out := &azureSiteRead{at: r,
		traffic: named(b.series["traffic"], "resourceName", 1),
		errors:  named(b.series["errors"], "resourceName", 1),
		latency: named(b.series["latency"], "resourceName", 1)}
	for _, id := range order {
		out.sites = append(out.sites, *byID[id])
	}
	sort.Slice(out.sites, func(i, j int) bool { return strings.ToLower(out.sites[i].name) < strings.ToLower(out.sites[j].name) })
	return out, nil
}

// AzureOverview is the APM Performance page of an Azure application.
func (s *Service) AzureOverview(ctx context.Context, w Workspace, items []AzureCatalogItem, r Range) (*Overview, error) {
	read, err := s.azureSites(ctx, items, r)
	if err != nil {
		return nil, err
	}
	out := &Overview{Workspace: w, Range: r.Key, GeneratedAt: s.now().UTC(), Services: []ServiceRow{},
		Traffic: nonNilSeries(read.traffic), Errors: nonNilSeries(read.errors), Latency: nonNilSeries(read.latency)}
	var rps, failed float64
	seen := false
	for _, site := range read.sites {
		out.Services = append(out.Services, ServiceRow{Name: site.name, Namespace: site.group, RPS: site.rps, ErrorPct: site.errPct,
			P95Ms: site.meanMs, LatencyIsMean: true, Traced: true, Kind: "application"})
		if site.rps != nil {
			seen = true
			rps += *site.rps
			if site.errPct != nil {
				failed += *site.rps * *site.errPct / 100
			}
		}
		if site.meanMs != nil && (out.Tiles.WorstP95Ms == nil || *site.meanMs > *out.Tiles.WorstP95Ms) {
			worst := *site.meanMs
			out.Tiles.WorstP95Ms = &worst
		}
	}
	out.Tiles.Services = len(out.Services)
	if seen {
		out.Tiles.RPS = number(rps)
		if rps > 0 {
			out.Tiles.ErrorPct = number(100 * failed / rps)
		} else {
			zero := 0.0
			out.Tiles.ErrorPct = &zero
		}
	}
	return out, nil
}

// AzureUniversalServices is the Discovered Services page of an Azure
// application: each App Service a row, its resource group in place of a
// namespace.
func (s *Service) AzureUniversalServices(ctx context.Context, w Workspace, items []AzureCatalogItem, r Range) (*UniversalServices, error) {
	read, err := s.azureSites(ctx, items, r)
	if err != nil {
		return nil, err
	}
	out := &UniversalServices{Workspace: w, Range: r.Key, GeneratedAt: s.now().UTC(), Services: []UniversalService{}, Requests: nonNilSeries(read.traffic)}
	for _, site := range read.sites {
		out.Services = append(out.Services, UniversalService{Namespace: site.group, Workload: site.name, Kind: "App Service", Pods: 1,
			RPS: site.rps, ErrorPct: site.errPct, MeanMs: site.meanMs})
	}
	return out, nil
}

func nonNilSeries(series []NamedSeries) []NamedSeries {
	if series == nil {
		return []NamedSeries{}
	}
	return series
}

// azureScopes is each Azure application's resource selector, set by the API
// from its workspace's checks before a metric page reads it.
var azureScopes sync.Map

// azureNothing matches no series: an Azure application with nothing checked.
const azureNothing = `{resourceID="-"}`

// SetAzureScope records what an Azure application's metric pages read: its
// workspace's checked Azure resources (every kind, not only App Services).
func SetAzureScope(w Workspace, items []AzureCatalogItem) {
	ids := []string{}
	for _, item := range items {
		ids = append(ids, regexp.QuoteMeta(item.ID))
	}
	sel := azureNothing
	if len(ids) > 0 {
		sort.Strings(ids)
		sel = fmt.Sprintf(`{job="artemis-azure",resourceID=~%s}`, quote(strings.Join(ids, "|")))
	}
	azureScopes.Store(w.Key(), sel)
}

func azureScopeOf(w Workspace) string {
	if sel, ok := azureScopes.Load(w.Key()); ok {
		return sel.(string)
	}
	return azureNothing
}
