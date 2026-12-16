package artemis

import (
	"context"
	"strings"
	"testing"
	"time"
)

// An Azure application's App Services are its services: requests per minute
// become per second, 5xx over requests the error rate, the average response
// time (ms) stands in the p95 column; only checked App Services are asked for.
func TestAzureOverviewFromAppServices(t *testing.T) {
	site := "/subscriptions/s/resourcegroups/rg/providers/microsoft.web/sites/cms"
	idle := "/subscriptions/s/resourcegroups/rg/providers/microsoft.web/sites/idle.v2"
	f := &fakeQuerier{instant: []rule{
		{contains: "max by (resourceID, resourceName, resourceGroup) (avg_over_time(azure_microsoft_web_sites_requests_total_count", samples: []Sample{azureSample(site, "cms", 120), azureSample(idle, "idle.v2", 0)}},
		{contains: "max by (resourceID, resourceName, resourceGroup) (avg_over_time(azure_microsoft_web_sites_http5xx_total_count", samples: []Sample{azureSample(site, "cms", 6), azureSample(idle, "idle.v2", 0)}},
		{contains: "max by (resourceID, resourceName, resourceGroup) (avg_over_time(azure_microsoft_web_sites_httpresponsetime", samples: []Sample{azureSample(site, "cms", 0.25)}},
	}, ranges: []rule{{contains: "requests_total_count", series: []Series{{Labels: map[string]string{"resourceName": "cms"}, Points: []Point{{T: 1, V: 2}}}}}}}
	items := []AzureCatalogItem{{ID: site, Kind: "appservice"}, {ID: idle, Kind: "appservice"}, {ID: "/vm", Kind: "vm"}}
	got, err := NewService(f).AzureOverview(context.Background(), Workspace{Cluster: "azure", Project: "odysseus-azure"}, items, Ranges[0])
	if err != nil {
		t.Fatal(err)
	}
	if len(got.Services) != 2 || got.Services[0].Name != "cms" || got.Services[0].Namespace != "rg-one" {
		t.Fatalf("services = %+v", got.Services)
	}
	cms := got.Services[0]
	if *cms.RPS != 2 || *cms.ErrorPct != 5 || *cms.P95Ms != 250 {
		t.Fatalf("cms = rps %v err %v ms %v", *cms.RPS, *cms.ErrorPct, *cms.P95Ms)
	}
	if idle := got.Services[1]; *idle.ErrorPct != 0 || idle.P95Ms != nil {
		t.Fatalf("idle = %+v", idle)
	}
	if got.Tiles.Services != 2 || *got.Tiles.RPS != 2 || *got.Tiles.ErrorPct != 5 || *got.Tiles.WorstP95Ms != 250 || len(got.Traffic) != 1 {
		t.Fatalf("tiles = %+v traffic %v", got.Tiles, got.Traffic)
	}
	for _, expr := range f.asked {
		if strings.Contains(expr, "/vm") || !strings.Contains(expr, `idle\\.v2`) {
			t.Fatalf("asked %s", expr)
		}
	}
	usm, err := NewService(f).AzureUniversalServices(context.Background(), Workspace{Cluster: "azure", Project: "odysseus-azure"}, items, Ranges[0])
	if err != nil || len(usm.Services) != 2 || usm.Services[0].Kind != "App Service" || *usm.Services[0].MeanMs != 250 {
		t.Fatalf("usm = %+v %v", usm, err)
	}
	// Nothing checked: empty pages, no query.
	none := &fakeQuerier{}
	empty, err := NewService(none).AzureOverview(context.Background(), Workspace{Cluster: "azure", Project: "x"}, nil, Ranges[0])
	if err != nil || len(empty.Services) != 0 || empty.Services == nil || len(none.asked) != 0 {
		t.Fatalf("empty = %+v %v %v", empty, err, none.asked)
	}
}

// An Azure application's metric pages read only its checked resources, and
// Azure values (per-minute totals and averages) are graphed as they are.
func TestAzureMetricScope(t *testing.T) {
	w := Workspace{Cluster: ProjectAzure, Project: "scope-test"}
	if got := scopeMatchers(w)[scopeProject]; got != azureNothing {
		t.Fatalf("unset scope = %s", got)
	}
	SetAzureScope(w, []AzureCatalogItem{{ID: "/sites/cms.v2"}, {ID: "/vm"}})
	sel := scopeMatchers(w)[scopeProject]
	if sel != `{job="artemis-azure",resourceID=~"/sites/cms\\.v2|/vm"}` || len(scopeMatchers(w)) != 1 {
		t.Fatalf("scope = %s", sel)
	}
	info := MetricInfo{Name: "azure_microsoft_web_sites_requests_total_count", Kind: metricKind("azure_microsoft_web_sites_requests_total_count"), Scope: scopeProject}
	expr, err := buildMetricQuery(w, info, MetricQuery{Metric: info.Name, Function: "auto", Aggregation: "sum", GroupBy: []string{"resourceName"}}, 0)
	if err != nil || info.Kind != "gauge" || expr != `sum by (resourceName) (azure_microsoft_web_sites_requests_total_count{job="artemis-azure",resourceID=~"/sites/cms\\.v2|/vm"})` {
		t.Fatalf("expr = %s %v (%s)", expr, err, info.Kind)
	}
	SetAzureScope(w, nil)
	if got := scopeMatchers(w)[scopeProject]; got != azureNothing {
		t.Fatalf("cleared scope = %s", got)
	}
}

// An Azure application watches its checked resources with the Azure
// templates only; other applications never see those templates.
func TestAzureMonitorTemplates(t *testing.T) {
	azure := Workspace{Cluster: ProjectAzure, Project: "monitor-test"}
	for _, tpl := range MonitorTemplatesFor(azure) {
		if !IsAzureMonitorTemplate(tpl.Key) {
			t.Fatalf("azure app offered %s", tpl.Key)
		}
	}
	for _, tpl := range MonitorTemplatesFor(Workspace{Cluster: "k3s", Project: "p"}) {
		if IsAzureMonitorTemplate(tpl.Key) {
			t.Fatalf("cluster app offered %s", tpl.Key)
		}
	}
	SetAzureScope(azure, []AzureCatalogItem{{ID: "/sites/a"}})
	tpl, ok := monitorTemplate("azure_appservice_5xx_rate")
	if !ok {
		t.Fatal("template missing")
	}
	m := Monitor{Template: tpl.Key, Name: "5xx", Service: "cms-stg", Critical: 10}
	if err := m.Validate(); err != nil {
		t.Fatalf("validate: %v", err)
	}
	want := `100 * sum by (resourceName) (avg_over_time(azure_microsoft_web_sites_http5xx_total_count{job="artemis-azure",resourceID=~"/sites/a",resourceName="cms-stg"}[10m])) / (sum by (resourceName) (avg_over_time(azure_microsoft_web_sites_requests_total_count{job="artemis-azure",resourceID=~"/sites/a",resourceName="cms-stg"}[10m])) > 0)`
	if got := tpl.expr(azure, m); got != want {
		t.Fatalf("expr\n got %s\nwant %s", got, want)
	}
	cpu, _ := monitorTemplate("azure_cpu")
	if got := cpu.expr(azure, Monitor{}); !strings.Contains(got, `{job="artemis-azure",resourceID=~"/sites/a",__name__=~"azure_.+_(percentage_cpu|`) {
		t.Fatalf("cpu expr %s", got)
	}
}

// Every Azure template reads only its application's checked resources (the
// Azure counterpart of TestMonitorTemplatesStayInTheirWorkspace); with
// nothing checked it reads nothing.
func TestAzureMonitorTemplatesStayInTheirResources(t *testing.T) {
	w := Workspace{Cluster: ProjectAzure, Project: "isolation-test"}
	SetAzureScope(w, []AzureCatalogItem{{ID: "/subscriptions/s/resourcegroups/g/providers/microsoft.web/sites/mine"}})
	scope := `resourceID=~"/subscriptions/s/resourcegroups/g/providers/microsoft\\.web/sites/mine"`
	empty := Workspace{Cluster: ProjectAzure, Project: "isolation-empty"}
	SetAzureScope(empty, nil)
	for _, tpl := range MonitorTemplatesFor(w) {
		for _, m := range []Monitor{{}, {Service: "mine"}} {
			expr := tpl.expr(w, m)
			if n := strings.Count(expr, "{"); n == 0 || strings.Count(expr, scope) != n {
				t.Errorf("%s reads outside the checked resources: %s", tpl.Key, expr)
			}
			if expr := tpl.expr(empty, m); strings.Count(expr, `resourceID="-"`) != strings.Count(expr, "{") {
				t.Errorf("%s reads something with nothing checked: %s", tpl.Key, expr)
			}
		}
	}
}

// An Azure application's home judges its App Services and monitors only.
func TestAzureHealth(t *testing.T) {
	errPct, slow, ok := 6.0, 1500.0, 0.2
	h := BuildHealth(HealthInputs{Workspace: Workspace{Cluster: ProjectAzure, Project: "home"}, Now: time.Unix(0, 0), MonitorsRead: true,
		Overview: &Overview{Services: []ServiceRow{{Name: "cms", ErrorPct: &errPct, P95Ms: &slow}, {Name: "api", ErrorPct: &ok}}}})
	keys := []string{}
	for _, s := range h.Sources {
		keys = append(keys, s.Key)
	}
	if strings.Join(keys, ",") != "monitors,azure" {
		t.Fatalf("sources %v", keys)
	}
	if h.Status != HealthCritical || len(h.Issues) != 1 || h.Issues[0].Entity.Name != "cms" || len(h.Issues[0].Signals) != 2 {
		t.Fatalf("health %+v", h)
	}
	for _, sig := range h.Issues[0].Signals {
		if sig.View != "overview" {
			t.Fatalf("signal view %s", sig.View)
		}
	}
}
