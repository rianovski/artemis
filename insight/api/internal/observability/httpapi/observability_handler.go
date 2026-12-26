package httpapi

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/http"
	"sort"
	"strconv"
	"strings"
	"time"

	"artemis-insight/internal/observability/artemis"
)

// observabilityPath is where Artemis Insight serves the module.
const observabilityPath = "/api/v1/observability"

// ObservabilityRoutes is every path ObservabilityHandler serves.
var ObservabilityRoutes = []string{
	observabilityPath + "/enrollment-tokens",
	observabilityPath + "/agent-clusters",
	observabilityPath + "/agent-package",
	observabilityPath + "/agent-apm",
	observabilityPath + "/hub-settings",
	observabilityPath + "/synthetic-checks",
	observabilityPath + "/synthetic-checks/gatus",
	observabilityPath + "/managed-databases",
	observabilityPath + "/notify-settings",
	observabilityPath + "/notify-routes",
	observabilityPath + "/notify-outbox",
	observabilityPath + "/notify-channels",
	observabilityPath + "/notify-channel",
	observabilityPath + "/notify-channel-test",
	observabilityPath + "/workspaces",
	observabilityPath + "/live",
	observabilityPath + "/registry",
	observabilityPath + "/registry-workspace",
	observabilityPath + "/registry-project",
	observabilityPath + "/registry-team",
	observabilityPath + "/registry-app-key",
	observabilityPath + "/registry-origins",
	observabilityPath + "/registry-mobile-settings",
	observabilityPath + "/registry-project-merge",
	observabilityPath + "/registry-project-split",
	observabilityPath + "/registry-project-namespaces",
	observabilityPath + "/health",
	observabilityPath + "/siem-signals",
	observabilityPath + "/siem-signal",
	observabilityPath + "/siem-paths",
	observabilityPath + "/siem-rules",
	observabilityPath + "/siem-rule",
	observabilityPath + "/siem-rule-setting",
	observabilityPath + "/siem-rule-test",
	observabilityPath + "/overview",
	observabilityPath + "/service",
	observabilityPath + "/workloads",
	observabilityPath + "/map",
	observabilityPath + "/synthetics",
	observabilityPath + "/databases",
	observabilityPath + "/queues",
	observabilityPath + "/logs",
	observabilityPath + "/traces",
	observabilityPath + "/spans",
	observabilityPath + "/trace-flow",
	observabilityPath + "/trace",
	observabilityPath + "/rum",
	observabilityPath + "/rum-explorer",
	observabilityPath + "/web-replay",
	observabilityPath + "/web-replay-data",
	observabilityPath + "/mobile",
	observabilityPath + "/mobile-counts",
	observabilityPath + "/mobile-facets",
	observabilityPath + "/mobile-issues",
	observabilityPath + "/mobile-issue",
	observabilityPath + "/mobile-summary",
	observabilityPath + "/mobile-vital",
	observabilityPath + "/mobile-explorer",
	observabilityPath + "/mobile-replay",
	observabilityPath + "/mobile-replay-data",
	observabilityPath + "/errors",
	observabilityPath + "/error-samples",
	observabilityPath + "/hosts",
	observabilityPath + "/processes",
	observabilityPath + "/profiling",
	observabilityPath + "/profile",
	observabilityPath + "/deployments",
	observabilityPath + "/slos",
	observabilityPath + "/slo-budget",
	observabilityPath + "/security",
	observabilityPath + "/security-workload",
	observabilityPath + "/security-priorities",
	observabilityPath + "/security-trend",
	observabilityPath + "/security-cluster",
	observabilityPath + "/security-overview",
	observabilityPath + "/security-programs",
	observabilityPath + "/security-checks",
	observabilityPath + "/security-check",
	observabilityPath + "/security-decisions",
	observabilityPath + "/vulnerability",
	observabilityPath + "/image",
	observabilityPath + "/pod-detail",
	observabilityPath + "/service-links",
	observabilityPath + "/service-insights",
	observabilityPath + "/endpoint-breakdown",
	observabilityPath + "/service-calls",
	observabilityPath + "/security-state",
	observabilityPath + "/network",
	observabilityPath + "/kubernetes",
	observabilityPath + "/events",
	observabilityPath + "/watchdog",
	observabilityPath + "/catalog",
	observabilityPath + "/metrics-catalog",
	observabilityPath + "/metrics-labels",
	observabilityPath + "/metrics-query",
	observabilityPath + "/dashboards",
	observabilityPath + "/dashboard",
	observabilityPath + "/log-patterns",
	observabilityPath + "/log-analytics",
	observabilityPath + "/trace-analytics",
	observabilityPath + "/endpoint",
	observabilityPath + "/usm",
	observabilityPath + "/scorecards",
	observabilityPath + "/saved-views",
	observabilityPath + "/monitors",
	observabilityPath + "/monitor",
	observabilityPath + "/monitor-history",
	observabilityPath + "/monitor-silence",
	observabilityPath + "/notebooks",
	observabilityPath + "/notebook",
	observabilityPath + "/incidents",
	observabilityPath + "/incident",
	observabilityPath + "/span-percentile",
	observabilityPath + "/pod",
	observabilityPath + "/trace-facets",
	observabilityPath + "/log-facets",
	observabilityPath + "/issue",
	observabilityPath + "/source",
	observabilityPath + "/issue-status",
	observabilityPath + "/slo-target",
	observabilityPath + "/advisory",
	observabilityPath + "/host-detail",
	observabilityPath + "/db-query",
	observabilityPath + "/db-queries",
	observabilityPath + "/db-instance",
	observabilityPath + "/db-query-match",
	observabilityPath + "/network-flows",
	observabilityPath + "/dns",
	observabilityPath + "/agents",
	observabilityPath + "/agent",
	observabilityPath + "/hub",
	observabilityPath + "/azure",
	observabilityPath + "/azure-resource",
	observabilityPath + "/azure-endpoints",
	observabilityPath + "/azure-cost",
	observabilityPath + "/azure-catalog",
	observabilityPath + "/azure-selection",
	observabilityPath + "/access",
}

// ObservabilityMetrics is what the pages read; artemis.Service is the real one.
type ObservabilityMetrics interface {
	Workspaces(ctx context.Context) ([]artemis.WorkspaceSummary, error)
	Overview(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.Overview, error)
	ServiceDetailFor(ctx context.Context, w artemis.Workspace, service string, r artemis.Range, f artemis.ServiceFilter) (*artemis.ServiceDetail, error)
	Workloads(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.Workloads, error)
	ServiceMap(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.ServiceMap, error)
	Synthetics(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.Synthetics, error)
	Databases(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.Databases, error)
	Queues(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.Queues, error)
	Logs(ctx context.Context, w artemis.Workspace, r artemis.Range, f artemis.LogFilter) (*artemis.Logs, error)
	Traces(ctx context.Context, w artemis.Workspace, r artemis.Range, f artemis.TraceFilter) (*artemis.Traces, error)
	Spans(ctx context.Context, w artemis.Workspace, r artemis.Range, f artemis.TraceFilter) (*artemis.SpanHits, error)
	TraceFlow(ctx context.Context, w artemis.Workspace, r artemis.Range, f artemis.TraceFilter) (*artemis.TraceFlow, error)
	TraceDetail(ctx context.Context, w artemis.Workspace, traceID string) (*artemis.TraceDetail, error)
	ConnectedTrace(ctx context.Context, w artemis.Workspace, traceID string, r artemis.Range) (*artemis.ConnectedTraceDetail, error)
	RUM(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.RUM, error)
	RUMExplorerOf(ctx context.Context, w artemis.Workspace, r artemis.Range, f artemis.RumFilter) (*artemis.RumExplorer, error)
	MobileOf(ctx context.Context, w artemis.Workspace, r artemis.Range, f artemis.RumFilter) (*artemis.Mobile, error)
	MobileCountsOf(ctx context.Context, w artemis.Workspace, r artemis.Range, f artemis.RumFilter) (*artemis.MobileCounts, error)
	MobileFacetsOf(ctx context.Context, w artemis.Workspace, r artemis.Range, f artemis.RumFilter) (*artemis.MobileFacets, error)
	MobileIssuesOf(ctx context.Context, w artemis.Workspace, r artemis.Range, f artemis.RumFilter) (*artemis.MobileIssues, error)
	MobileIssueOf(ctx context.Context, w artemis.Workspace, r artemis.Range, f artemis.RumFilter, id string) (*artemis.MobileIssueDetail, error)
	MobileSummaryOf(ctx context.Context, w artemis.Workspace, r artemis.Range, f artemis.RumFilter) (*artemis.MobileSummary, error)
	MobileVitalOf(ctx context.Context, w artemis.Workspace, r artemis.Range, f artemis.RumFilter, key string) (*artemis.MobileVitalDetail, error)
	MobileExplorerOf(ctx context.Context, w artemis.Workspace, r artemis.Range, f artemis.RumFilter, q artemis.MobileExplorerQuery) (*artemis.MobileExplorer, error)
	MobileReplayIndexOf(ctx context.Context, w artemis.Workspace, r artemis.Range, f artemis.RumFilter) (*artemis.MobileReplay, error)
	MobileReplaySegmentsOf(ctx context.Context, w artemis.Workspace, r artemis.Range, f artemis.RumFilter, from, to int) (*artemis.MobileReplay, error)
	WebReplayIndexOf(ctx context.Context, w artemis.Workspace, r artemis.Range, f artemis.RumFilter) (*artemis.MobileReplay, error)
	WebReplaySegmentsOf(ctx context.Context, w artemis.Workspace, r artemis.Range, f artemis.RumFilter, from, to int) (*artemis.MobileReplay, error)
	Errors(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.Errors, error)
	IssueSamples(ctx context.Context, w artemis.Workspace, r artemis.Range, i artemis.IssueRef) (*artemis.Traces, error)
	Hosts(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.Hosts, error)
	Processes(ctx context.Context, w artemis.Workspace, node string) (*artemis.Processes, error)
	Agents(ctx context.Context) (*artemis.Agents, error)
	AgentHistory(ctx context.Context, r artemis.Range, cluster, name string) (*artemis.AgentDetail, error)
	Hub(ctx context.Context) (*artemis.Hub, error)
	Azure(ctx context.Context) (*artemis.Azure, error)
	AzureResource(ctx context.Context, r artemis.Range, id string) (*artemis.AzureDetail, error)
	Profiling(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.Profiling, error)
	ProfileFor(ctx context.Context, w artemis.Workspace, r artemis.Range, service, kind string, f artemis.ProfileFilter) (*artemis.Profile, error)
	Deployments(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.Deployments, error)
	SLOs(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.SLOs, error)
	Security(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.Security, error)
	Network(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.Network, error)
	Kubernetes(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.Kubernetes, error)
	Events(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.Events, error)
	Watchdog(ctx context.Context, w artemis.Workspace) (*artemis.Watchdog, error)
	MetricCatalog(ctx context.Context, w artemis.Workspace) (*artemis.MetricCatalog, error)
	MetricLabelsOf(ctx context.Context, w artemis.Workspace, metric string) (*artemis.MetricLabels, error)
	RunMetricQuery(ctx context.Context, w artemis.Workspace, r artemis.Range, q artemis.MetricQuery) (*artemis.MetricResult, error)
	LogPatternsOf(ctx context.Context, w artemis.Workspace, r artemis.Range, f artemis.LogFilter) (*artemis.LogPatterns, error)
	LogAnalyticsOf(ctx context.Context, w artemis.Workspace, r artemis.Range, f artemis.LogFilter, groupBy string) (*artemis.LogAnalytics, error)
	TraceAnalyticsOf(ctx context.Context, w artemis.Workspace, r artemis.Range, q artemis.TraceAnalyticsQuery) (*artemis.TraceAnalytics, error)
	EndpointWith(ctx context.Context, w artemis.Workspace, service, endpoint string, r artemis.Range, compare string) (*artemis.EndpointDetail, error)
	UniversalServicesOf(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.UniversalServices, error)
	ScorecardsOf(ctx context.Context, w artemis.Workspace, entries map[string]artemis.CatalogEntry) (*artemis.Scorecards, error)
	SpanPercentile(ctx context.Context, w artemis.Workspace, service, name string, durationMs float64, at time.Time) (*int, error)
	PodMetricsOf(ctx context.Context, w artemis.Workspace, r artemis.Range, namespace, pod string) (*artemis.PodMetrics, error)
	TraceFacetsOf(ctx context.Context, w artemis.Workspace, r artemis.Range, search string) (*artemis.Facets, error)
	LogFacetsOf(ctx context.Context, w artemis.Workspace, r artemis.Range, search string) (*artemis.Facets, error)
	IssueDetailOf(ctx context.Context, w artemis.Workspace, r artemis.Range, ref artemis.IssueRef) (*artemis.IssueDetail, error)
	QueryDetailOf(ctx context.Context, w artemis.Workspace, r artemis.Range, queryID string) (*artemis.QueryDetail, error)
	QueryMetricsOf(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.QueryMetrics, error)
	DatabaseInstanceOf(ctx context.Context, w artemis.Workspace, r artemis.Range, instance string) (*artemis.DatabaseInstance, error)
	QueryMatchOf(ctx context.Context, w artemis.Workspace, also []artemis.Workspace, r artemis.Range, traceID, spanID string) (*artemis.QueryMatch, error)
	NetworkFlowsOf(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.NetworkFlows, error)
	DNSOf(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.DNS, error)
}

// serviceDirectory is the overview with each service's language, when the
// metrics source can read traces (artemis.Service does).
type serviceDirectory interface {
	ServiceDirectory(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.Overview, error)
}

// observabilityMonitorHistory reads what a monitor would have read over a range.
type observabilityMonitorHistory interface {
	MonitorHistoryOf(ctx context.Context, w artemis.Workspace, r artemis.Range, m artemis.Monitor) (*artemis.MonitorHistory, error)
}

// ObservabilityFindingStates keeps decisions about security findings and
// signals; artemis.SQLAdapter, the issue-status store, is the real one.
type ObservabilityFindingStates interface {
	FindingStates(ctx context.Context, w artemis.Workspace) (map[string]artemis.FindingState, error)
	SetFindingState(ctx context.Context, w artemis.Workspace, key, status, reason string, expires *time.Time, actor string) error
}

// observabilitySecurityWorkloads reads one workload's security detail.
type observabilitySecurityWorkloads interface {
	SecurityWorkloadOf(ctx context.Context, w artemis.Workspace, r artemis.Range, namespace, workload, kind string) (*artemis.SecurityWorkload, error)
}

// observabilitySecurityInventory reads the workspace's images and their
// critical and high vulnerabilities, for "Fix first" and "Images".
type observabilitySecurityInventory interface {
	SecurityInventoryOf(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.SecurityInventory, error)
}

// ObservabilityExploits says which vulnerabilities are exploited or likely
// to be (CISA KEV, FIRST EPSS); artemis.AdvisoryReader is the real one.
type ObservabilityExploits interface {
	Exploits(ctx context.Context, ids []string) (map[string]artemis.Exploitability, map[string]string)
}

// observabilitySecurityTrend reads the open-vulnerability chart and the
// workspace's namespaces; ObservabilitySecurityHistory the stored ages.
type observabilitySecurityTrend interface {
	SecurityTrendOf(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.SecurityTrendSeries, error)
}

// ObservabilitySecurityHistory keeps when findings appeared and went away; artemis.SQLAdapter is the real one.
type ObservabilitySecurityHistory interface {
	SecurityHistory(ctx context.Context, cluster string, namespaces []string, from time.Time) (open, resolved []artemis.TrackedFinding, since *time.Time, err error)
}

// observabilitySecurityMore reads exposure and the cluster's own findings (security_more.go).
type observabilitySecurityMore interface {
	SecurityExposureOf(ctx context.Context, w artemis.Workspace, r artemis.Range) (map[string]string, error)
	ClusterFindingsOf(ctx context.Context, w artemis.Workspace, r artemis.Range) ([]artemis.ClusterFinding, error)
}

// observabilitySecurityChecks reads the failed controls behind the By check
// view (security_posture.go).
type observabilitySecurityChecks interface {
	PostureFailuresOf(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.PostureFailures, error)
}

// observabilitySecurityPrograms names the programs in the Runtime table
// (security_runtime.go).
type observabilitySecurityPrograms interface {
	RuntimePrograms(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.RuntimePrograms, error)
}

// ObservabilityFindingDecisions lists decisions and stores one on many
// findings; artemis.SQLAdapter is the real one.
type ObservabilityFindingDecisions interface {
	FindingDecisions(ctx context.Context, w artemis.Workspace) ([]artemis.FindingDecision, error)
	SetFindingStates(ctx context.Context, w artemis.Workspace, keys []string, status, reason string, expires *time.Time, actor string) error
}

// exploitsWait bounds the feeds' share of a Security page load: past it the
// page ranks with what is cached, and says a feed is unavailable.
const exploitsWait = 1500 * time.Millisecond

// exploitsReadTimeout bounds the detached feed read that fills the cache.
const exploitsReadTimeout = time.Minute

// observabilityEntities reads where a vulnerability or an image runs (phase 13.0 panels).
type observabilityEntities interface {
	VulnerabilityOf(ctx context.Context, w artemis.Workspace, r artemis.Range, id string) (*artemis.VulnerabilityUsage, error)
	ImageOf(ctx context.Context, w artemis.Workspace, r artemis.Range, image string) (*artemis.ImageUsage, error)
}

// observabilityPodDetails reads one pod complete (phase 13.1 pod panel).
type observabilityPodDetails interface {
	PodDetailOf(ctx context.Context, w artemis.Workspace, r artemis.Range, namespace, pod string) (*artemis.PodDetail, error)
}

// observabilityServiceLinks reads a service's connections (phase 15.2).
type observabilityServiceLinks interface {
	ServiceLinksOf(ctx context.Context, w artemis.Workspace, service string, r artemis.Range) (*artemis.ServiceLinks, error)
}

// observabilityEndpointBreakdowns joins sample requests of an endpoint (phase
// 16.1) and groups a service's joined calls by dependency (16.3).
type observabilityEndpointBreakdowns interface {
	EndpointBreakdownOf(ctx context.Context, w artemis.Workspace, service, endpoint string, r artemis.Range) (*artemis.RequestBreakdown, error)
	ServiceCallsOf(ctx context.Context, w artemis.Workspace, service string, r artemis.Range) (*artemis.ServiceCalls, error)
}

// observabilityServiceInsights reads what needs attention on a service page (phase 15.1).
type observabilityServiceInsights interface {
	ServiceInsightsOf(ctx context.Context, w artemis.Workspace, service string, r artemis.Range, f artemis.ServiceFilter, targets map[string]artemis.SLOTarget) (*artemis.ServiceInsights, error)
}

// serviceLinksResponse is the Linked panel with the service's catalog entry,
// which the handler holds.
type serviceLinksResponse struct {
	*artemis.ServiceLinks
	Catalog *artemis.CatalogEntry `json:"catalog"`
}

type observabilityHostDetails interface {
	HostDetailOf(ctx context.Context, w artemis.Workspace, r artemis.Range, node string) (*artemis.HostDetail, error)
}

// ObservabilityIssueStates keeps Error Tracking issue statuses; artemis.SQLAdapter is the real one.
type ObservabilityIssueStates interface {
	IssueStates(ctx context.Context, w artemis.Workspace) (map[string]artemis.IssueState, error)
	SetIssueState(ctx context.Context, w artemis.Workspace, id, status, actor string) error
}

// ObservabilitySLOTargets keeps per-service SLO targets; artemis.SQLAdapter is the real one.
type ObservabilitySLOTargets interface {
	SLOTargets(ctx context.Context, w artemis.Workspace) (map[string]artemis.SLOTarget, error)
	SaveSLOTarget(ctx context.Context, w artemis.Workspace, t artemis.SLOTarget, actor string) error
	DeleteSLOTarget(ctx context.Context, w artemis.Workspace, service string) error
}

// ObservabilityAdvisories describes a vulnerability from public advisories
// (OSV, FIRST EPSS, CISA KEV); artemis.AdvisoryReader is the real one.
type ObservabilityAdvisories interface {
	Advisory(ctx context.Context, id string) (*artemis.Advisory, error)
}

type observabilitySLOBudgets interface {
	SLOBudgetOf(ctx context.Context, w artemis.Workspace, service string, targets map[string]artemis.SLOTarget) (*artemis.SLOBudget, error)
}

type observabilitySLOsWith interface {
	SLOsWith(ctx context.Context, w artemis.Workspace, r artemis.Range, targets map[string]artemis.SLOTarget) (*artemis.SLOs, error)
}

// ObservabilitySavedViews keeps saved page filters; artemis.SQLAdapter is the real one.
type ObservabilitySavedViews interface {
	SavedViews(ctx context.Context, w artemis.Workspace, page, person string) ([]artemis.SavedView, error)
	SavedViewByID(ctx context.Context, w artemis.Workspace, id int64, person string) (*artemis.SavedView, error)
	SaveSavedView(ctx context.Context, w artemis.Workspace, v artemis.SavedView, actor string) (*artemis.SavedView, error)
	DeleteSavedView(ctx context.Context, w artemis.Workspace, id int64) error
}

// ObservabilityMonitors keeps monitors; artemis.SQLAdapter is the real one.
type ObservabilityMonitors interface {
	Monitors(ctx context.Context, w artemis.Workspace) ([]artemis.Monitor, error)
	MonitorEvents(ctx context.Context, w artemis.Workspace, limit int) ([]artemis.MonitorEvent, error)
	SaveMonitor(ctx context.Context, w artemis.Workspace, m artemis.Monitor, actor string) (*artemis.Monitor, error)
	DeleteMonitor(ctx context.Context, w artemis.Workspace, id int64) error
}

// ObservabilityNotebooks keeps notebooks; artemis.SQLAdapter is the real one.
type ObservabilityNotebooks interface {
	Notebooks(ctx context.Context, w artemis.Workspace) ([]artemis.Notebook, error)
	NotebookByID(ctx context.Context, w artemis.Workspace, id int64) (*artemis.Notebook, error)
	SaveNotebook(ctx context.Context, w artemis.Workspace, n artemis.Notebook, actor string) (*artemis.Notebook, error)
	DeleteNotebook(ctx context.Context, w artemis.Workspace, id int64) error
}

// ObservabilityIncidents keeps incidents; artemis.SQLAdapter is the real one.
type ObservabilityIncidents interface {
	Incidents(ctx context.Context, w artemis.Workspace) ([]artemis.Incident, error)
	IncidentByID(ctx context.Context, w artemis.Workspace, id int64) (*artemis.Incident, error)
	CreateIncident(ctx context.Context, w artemis.Workspace, in artemis.Incident, actor string) (*artemis.Incident, error)
	UpdateIncident(ctx context.Context, w artemis.Workspace, id int64, ch artemis.IncidentChange, actor string) (*artemis.Incident, error)
}

// ObservabilityDashboards keeps custom dashboards; artemis.SQLAdapter is the real one.
type ObservabilityDashboards interface {
	Dashboards(ctx context.Context, w artemis.Workspace) ([]artemis.Dashboard, error)
	DashboardByID(ctx context.Context, w artemis.Workspace, id int64) (*artemis.Dashboard, error)
	SaveDashboard(ctx context.Context, w artemis.Workspace, d artemis.Dashboard, actor string) (*artemis.Dashboard, error)
	DeleteDashboard(ctx context.Context, w artemis.Workspace, id int64) error
}

// ObservabilityCatalog keeps the service catalog; artemis.SQLAdapter is the real one.
type ObservabilityCatalog interface {
	CatalogEntries(ctx context.Context, w artemis.Workspace) (map[string]artemis.CatalogEntry, error)
	SaveCatalogEntry(ctx context.Context, w artemis.Workspace, e artemis.CatalogEntry, actor string) error
}

// ObservabilityGrants keeps which team sees which workspace; artemis.SQLAdapter
// is the real one.
type ObservabilityGrants interface {
	Grants(ctx context.Context) ([]artemis.Grant, error)
	AllowedWorkspaces(ctx context.Context, teamIDs []string) (map[string]bool, error)
	SetGrant(ctx context.Context, teamID string, w artemis.Workspace, allowed bool, actor string) error
}

// ObservabilityHandler serves Observability, the module that
// shows what Artemis collects (services, latency, errors, workloads).
//
//	GET /api/v1/observability/workspaces                  workspaces the caller may open
//	GET /api/v1/observability/live?every=5000             server-sent beats that tell an open page when to re-read (observability_live.go)
//	GET /api/v1/observability/overview?cluster&project&range
//	GET /api/v1/observability/service?cluster&project&service&range[&env&version][&compare=day|week]
//	GET /api/v1/observability/workloads?cluster&project&range
//	GET /api/v1/observability/{map,synthetics,databases,queues,rum}?cluster&project&range
//	GET /api/v1/observability/logs?cluster&project&range[&service&level&q&trace_id]
//	GET /api/v1/observability/traces?cluster&project&range[&service&errors=1&min_ms]
//	GET /api/v1/observability/trace?cluster&project&trace_id
//	GET /api/v1/observability/{errors,hosts,profiling,deployments,slos,security,network}?cluster&project&range
//	GET /api/v1/observability/error-samples?cluster&project&range&service&operation&message&status
//	GET /api/v1/observability/profile?cluster&project&range&service[&type=cpu|wall|alloc_space|…][&pod][&node][&trace_id][&baseline=previous|day|week]
//	GET /api/v1/observability/{kubernetes,events,watchdog}?cluster&project&range
//	GET /api/v1/observability/catalog?cluster&project      services with owner, tier, links
//	PUT /api/v1/observability/catalog?cluster&project      one service's entry (administrator or leader)
//	GET /api/v1/observability/metrics-catalog?cluster&project
//	GET /api/v1/observability/metrics-labels?cluster&project&metric
//	POST /api/v1/observability/metrics-query?cluster&project&range   {metric, aggregation, function, group_by, filters}
//	GET /api/v1/observability/dashboards?cluster&project
//	GET|PUT|DELETE /api/v1/observability/dashboard?cluster&project[&id]
//	GET /api/v1/observability/{log-patterns,log-analytics}?cluster&project&range[&service&level&q][&group_by]
//	GET /api/v1/observability/trace-analytics?cluster&project&range&group_by&measure[&service]
//	GET /api/v1/observability/logs?…&live=1 is the last five minutes, uncached
//	GET /api/v1/observability/endpoint?cluster&project&range&service&endpoint[&compare=day|week]
//	GET /api/v1/observability/{usm,scorecards}?cluster&project&range
//	GET /api/v1/observability/saved-views?cluster&project&page
//	PUT|DELETE /api/v1/observability/saved-views?cluster&project[&id]   {page, name, state, shared}
//	GET /api/v1/observability/monitors?cluster&project
//	PUT|DELETE /api/v1/observability/monitor?cluster&project[&id]
//	PUT|DELETE /api/v1/observability/monitor-silence?cluster&project[&id]   a time without alerts; monitors lists them
//	GET /api/v1/observability/monitor-history?cluster&project&range&template[&service&pattern]   what a monitor would have read
//	GET /api/v1/observability/notebooks?cluster&project
//	GET|PUT|DELETE /api/v1/observability/notebook?cluster&project[&id]
//	GET /api/v1/observability/incidents?cluster&project                       the workspace's incidents, open first
//	GET|POST|PATCH /api/v1/observability/incident?cluster&project[&id]       one incident; POST opens one, PATCH changes status, assignee, severity or adds a note
//	GET /api/v1/observability/span-percentile?cluster&project&service&name&duration_ms&at
//	GET /api/v1/observability/pod?cluster&project&range&namespace&pod
//	GET /api/v1/observability/{trace-facets,log-facets}?cluster&project&range[&search]
//	GET /api/v1/observability/db-query?cluster&project&range&query_id
//	GET /api/v1/observability/issue?cluster&project&range&service&operation&message&status
//	PUT /api/v1/observability/issue-status?cluster&project   {id, status} (not guests)
//	PUT|DELETE /api/v1/observability/slo-target?cluster&project[&service]   {service, availability_target, latency_target, latency_threshold_ms, window_days} (leaders and admins)
//	PUT /api/v1/observability/security-state?cluster&project {key | keys[], status, reason, expires_at} (not guests)
//	GET /api/v1/observability/security-overview?cluster&project&range   what to do first, riskiest workloads, sources (observability_security_overview.go)
//	GET /api/v1/observability/security-programs?cluster&project&range   what the Runtime table's workloads started, from the exec log
//	logs, traces, log-patterns, log-analytics and trace-analytics also take search=<Datadog-style search>
//	GET /api/v1/observability/mobile?cluster&project&range&app&session_id&search   mobile apps' sessions and crashes (a sample of lines)
//	GET /api/v1/observability/mobile-counts?cluster&project&range&app&session_id&search   the same counted over the whole range, with the period before
//	GET /api/v1/observability/mobile-facets?cluster&project&range&app&search   each facet's top values with their sessions
//	GET /api/v1/observability/mobile-issues?cluster&project&range&app&search   crashes, ANRs and errors grouped into issues (M4)
//	GET /api/v1/observability/mobile-issue?cluster&project&range&app&search&id   one issue: breakdowns, users, stack, samples, breadcrumbs
//	GET /api/v1/observability/mobile-summary?cluster&project&range&app&search   vitals against their bands, traffic per version, failing and slowest calls (M2)
//	GET /api/v1/observability/mobile-vital?cluster&project&range&app&search&vital   one vital per screen and version, and the sessions with its poor events (M5)
//	GET /api/v1/observability/mobile-explorer?cluster&project&range&app&search&type&viz&group&measure&step…&with   the Mobile RUM Explorer (M3)
//	GET /api/v1/observability/mobile-replay?cluster&project&range&app&session_id   a session's replay segments
//	GET /api/v1/observability/mobile-replay-data?…&from&to   those segments' wireframes (at most 12)
//	GET /api/v1/observability/agents                      the Artemis Sensors' own health (administrator)
//	GET /api/v1/observability/agent?cluster&name&range    one agent's history and logs (administrator)
//	GET /api/v1/observability/hub                         what the hub keeps and loses, and its components (administrator)
//	GET /api/v1/observability/azure?cluster&project       the workspace's checked Azure resources
//	GET /api/v1/observability/azure-cost                  what each Azure resource type costs (administrator)
//	GET /api/v1/observability/azure-resource?cluster&project&id&range   one checked resource's charts
//	GET /api/v1/observability/azure-endpoints?cluster&project&id&range  an App Service's routes (Log Analytics)
//	GET /api/v1/observability/azure-catalog[?refresh=1]   every Azure resource that may be checked (administrator)
//	GET|PUT /api/v1/observability/azure-selection         ?workspace_id | {workspace_id, ids} what a workspace monitors (administrator)
//	GET /api/v1/observability/notify-channels             alert channels, without secrets (administrator)
//	PUT|DELETE /api/v1/observability/notify-channel       {name, kind, target, secret, …}[?id] | ?id (administrator)
//	POST /api/v1/observability/notify-channel-test?id     sends a test message now (administrator)
//	GET /api/v1/observability/access                      grants (administrator)
//	PUT /api/v1/observability/access                      {team_id, cluster, project, allowed} (administrator)
//	GET /api/v1/observability/registry                    workspaces, projects, teams, unassigned pairs (administrator)
//	POST|PUT|DELETE /api/v1/observability/registry-workspace   {name, slug} | {id, name} | ?id (administrator)
//	POST|PUT|DELETE /api/v1/observability/registry-project     {workspace_id, kind, name, cluster, project} | {id, workspace_id, name} | ?id (administrator)
//	PUT /api/v1/observability/registry-team               {workspace_id, team_id, allowed} (administrator)
//	POST|DELETE /api/v1/observability/registry-app-key    {project_id, grace_hours, kind} (answers the key once; kind web|mobile on a cluster project) | ?id (administrator)
//	PUT /api/v1/observability/registry-origins            {id, origins} the sites of a web project or of a cluster project that takes browser RUM (administrator)
//	PUT /api/v1/observability/registry-mobile-settings    {id, settings} a mobile, web or cluster project's own app settings (administrator)
//	POST /api/v1/observability/registry-project-merge     {id, into} folds a web or mobile project into a cluster project of its workspace (administrator)
//	POST /api/v1/observability/registry-project-split     {id, name, kind} takes a cluster project's web or mobile app out into a project of its own (administrator)
//
// A session needs the opt-in observability permission; administrators always
// pass and see every workspace. Everyone else sees only the workspaces granted
// to one of their teams. Every answer is read-only, and the page is never told
// where the metrics come from or why a query failed: that goes to the log.
type ObservabilityHandler struct {
	intake         func() string
	azureCost      ObservabilityAzureCost
	azureSelect    ObservabilityAzureSelections
	azureCatalog   ObservabilityAzureCatalog
	azureLogs      ObservabilityAzureLogs
	metrics        ObservabilityMetrics
	grants         ObservabilityGrants
	callers        CallerResolver
	catalog        ObservabilityCatalog
	dashboards     ObservabilityDashboards
	enrollTokens   ObservabilityEnrollTokens
	agentControl   ObservabilityAgentControl
	releases       artemis.AgentReleases
	hostPackages   HostPackages
	views          ObservabilitySavedViews
	notebooks      ObservabilityNotebooks
	incidents      ObservabilityIncidents
	issues         ObservabilityIssueStates
	sources        *artemis.SourceReader
	monitors       ObservabilityMonitors
	silences       ObservabilitySilences
	hubSettings    ObservabilityHubSettings
	synthetics     ObservabilitySynthetics
	targetPolicy   artemis.TargetPolicy
	databases      ObservabilityManagedDatabases
	notify         ObservabilityNotify
	notifyServerOn func() bool
	notifyChannels ObservabilityNotifyChannels
	notifyMailOn   func() bool
	advisories     ObservabilityAdvisories
	registry       ObservabilityRegistry
	// healthMemo shares Home's joined read (observability_health.go).
	healthMemo healthMemo
	// prewarm reads the other tabs' first answers once a workspace is opened
	// (observability_prewarm.go).
	prewarm prewarmer
}

// WithPagePrewarm makes health start the other tabs' first reads
// (observability_prewarm.go).
func (h *ObservabilityHandler) WithPagePrewarm() *ObservabilityHandler {
	h.prewarm.on = true
	return h
}

// WithAdvisories adds public vulnerability advisories to the CVE panel.
func (h *ObservabilityHandler) WithAdvisories(reader ObservabilityAdvisories) *ObservabilityHandler {
	h.advisories = reader
	return h
}

// WithMonitors adds monitors.
func (h *ObservabilityHandler) WithMonitors(store ObservabilityMonitors) *ObservabilityHandler {
	h.monitors = store
	return h
}

// WithIncidents adds incidents.
func (h *ObservabilityHandler) WithIncidents(store ObservabilityIncidents) *ObservabilityHandler {
	h.incidents = store
	return h
}

// WithIssueStates adds Error Tracking issue statuses.
func (h *ObservabilityHandler) WithIssueStates(store ObservabilityIssueStates) *ObservabilityHandler {
	h.issues = store
	return h
}

// WithSources adds the code of a stack frame at its commit (phase 17.0).
func (h *ObservabilityHandler) WithSources(reader *artemis.SourceReader) *ObservabilityHandler {
	h.sources = reader
	return h
}

// WithSavedViews adds saved views.
func (h *ObservabilityHandler) WithSavedViews(store ObservabilitySavedViews) *ObservabilityHandler {
	h.views = store
	return h
}

// WithNotebooks adds notebooks.
func (h *ObservabilityHandler) WithNotebooks(store ObservabilityNotebooks) *ObservabilityHandler {
	h.notebooks = store
	return h
}

// WithDashboards adds custom dashboards.
func (h *ObservabilityHandler) WithDashboards(store ObservabilityDashboards) *ObservabilityHandler {
	h.dashboards = store
	return h
}

// WithCatalog adds the service catalog.
func (h *ObservabilityHandler) WithCatalog(catalog ObservabilityCatalog) *ObservabilityHandler {
	h.catalog = catalog
	return h
}

func NewObservabilityHandler(metrics ObservabilityMetrics, grants ObservabilityGrants, callers CallerResolver) *ObservabilityHandler {
	h := &ObservabilityHandler{metrics: metrics, grants: grants, callers: callers}
	if registry, ok := grants.(ObservabilityRegistry); ok {
		h.registry = registry
	}
	return h
}

// Caller is who a request comes from, as the host application's session
// says. The handler trusts nothing else about the person.
type Caller struct {
	// Authenticated: the request carried a valid session.
	Authenticated bool
	// Role is admin, leader, staff or guest: admin sees every workspace,
	// leader and admin edit shared things, guest only reads.
	Role     string
	Username string
	// Teams are the caller's team ids; a workspace opens when one of them
	// is granted it.
	Teams []string
	// Projects are project pairs (artemis Workspace.Key, "cluster/project")
	// opened to the caller directly, whatever their workspace's teams.
	Projects []string
	// Observability: the caller may open the module at all (admins always).
	Observability bool
	// SIEM: the caller may read security signals (admins always).
	SIEM bool
}

// CallerResolver turns a request into its Caller.
type CallerResolver func(*http.Request) Caller

type observabilityCaller struct {
	admin    bool
	leader   bool
	role     string
	username string
	teams    []string
	// projects: pairs opened to the caller directly (Caller.Projects).
	projects map[string]bool
	// siem: the opt-in observability:siem permission (admins always).
	siem bool
}

const observabilityUnavailable = "Monitoring data cannot be read right now. Try again in a moment."

func (h *ObservabilityHandler) caller(w http.ResponseWriter, r *http.Request) (observabilityCaller, bool) {
	if h.callers == nil {
		writeJSONError(w, http.StatusServiceUnavailable, "Observability access check unavailable")
		return observabilityCaller{}, false
	}
	auth := h.callers(r)
	if !auth.Authenticated {
		writeJSONError(w, http.StatusUnauthorized, "Unauthorized: Missing or invalid token")
		return observabilityCaller{}, false
	}
	role := strings.ToLower(strings.TrimSpace(auth.Role))
	caller := observabilityCaller{admin: role == "admin", leader: role == "leader", role: role,
		username: strings.TrimSpace(auth.Username)}
	if !caller.admin && !auth.Observability {
		writeJSONError(w, http.StatusForbidden, "You do not have access to Observability")
		return observabilityCaller{}, false
	}
	caller.siem = caller.admin || auth.SIEM
	for _, team := range auth.Teams {
		if team = strings.TrimSpace(team); team != "" {
			caller.teams = append(caller.teams, team)
		}
	}
	caller.projects = map[string]bool{}
	for _, pair := range auth.Projects {
		if pair = strings.TrimSpace(pair); pair != "" {
			caller.projects[pair] = true
		}
	}
	return caller, true
}

func (h *ObservabilityHandler) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	caller, ok := h.caller(w, r)
	if !ok {
		return
	}
	sub := strings.Trim(strings.TrimPrefix(r.URL.Path, observabilityPath), "/")
	if sub == "access" {
		h.access(w, r, caller)
		return
	}
	if strings.HasPrefix(sub, "registry") {
		h.registryRoute(w, r, caller, sub)
		return
	}
	if sub == "enrollment-tokens" {
		h.enrollmentTokens(w, r, caller)
		return
	}
	if sub == "agent-clusters" {
		h.agentClusters(w, r, caller)
		return
	}
	if sub == "agent-package" {
		h.agentPackage(w, r, caller)
		return
	}
	if sub == "agent-apm" {
		h.agentApm(w, r, caller)
		return
	}
	if sub == "hub-settings" {
		h.hubSettingsRoute(w, r, caller)
		return
	}
	if sub == "synthetic-checks" || sub == "synthetic-checks/gatus" {
		h.syntheticChecks(w, r, caller, sub)
		return
	}
	if sub == "managed-databases" {
		h.managedDatabases(w, r, caller)
		return
	}
	if sub == "notify-settings" {
		h.notifySettings(w, r, caller)
		return
	}
	if sub == "notify-routes" {
		h.notifyRoutes(w, r, caller)
		return
	}
	if sub == "notify-outbox" {
		h.notifyOutbox(w, r, caller)
		return
	}
	if sub == "notify-channels" {
		h.notifyChannelList(w, r, caller)
		return
	}
	if sub == "notify-channel" {
		h.notifyChannel(w, r, caller)
		return
	}
	if sub == "notify-channel-test" {
		h.notifyChannelTest(w, r, caller)
		return
	}
	if sub == "catalog" {
		h.serviceCatalog(w, r, caller)
		return
	}
	if sub == "dashboard" {
		h.dashboard(w, r, caller)
		return
	}
	if sub == "metrics-query" {
		h.metricsQuery(w, r, caller)
		return
	}
	if sub == "saved-views" {
		h.savedViews(w, r, caller)
		return
	}
	if sub == "monitors" {
		h.monitorList(w, r, caller)
		return
	}
	if sub == "monitor" {
		h.monitor(w, r, caller)
		return
	}
	if sub == "monitor-silence" {
		h.monitorSilence(w, r, caller)
		return
	}
	if sub == "notebook" {
		h.notebook(w, r, caller)
		return
	}
	if sub == "incidents" || sub == "incident" {
		h.incident(w, r, caller, sub)
		return
	}
	if sub == "slo-target" {
		h.sloTarget(w, r, caller)
		return
	}
	if sub == "siem-signals" || sub == "siem-signal" || sub == "siem-paths" {
		h.siem(w, r, caller, sub)
		return
	}
	if isSiemRulesRoute(sub) {
		h.siemRules(w, r, caller, sub)
		return
	}
	if sub == "issue-status" {
		h.issueStatus(w, r, caller)
		return
	}
	if sub == "health" {
		h.health(w, r, caller)
		return
	}
	if sub == "live" {
		h.live(w, r, caller)
		return
	}
	if sub == "security-state" {
		h.securityState(w, r, caller)
		return
	}
	if sub == "scorecards" {
		h.scorecards(w, r, caller)
		return
	}
	if sub == "agents" || sub == "agent" || sub == "hub" {
		h.agents(w, r, caller, sub)
		return
	}
	if sub == "azure-cost" {
		h.azureCostPage(w, r, caller)
		return
	}
	if sub == "azure" || sub == "azure-resource" {
		h.azure(w, r, caller, sub)
		return
	}
	if sub == "azure-catalog" || sub == "azure-selection" {
		h.azureSetup(w, r, caller, sub)
		return
	}
	if r.Method != http.MethodGet {
		writeMethodNotAllowed(w, "GET, OPTIONS")
		return
	}
	if h.metrics == nil {
		writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
		return
	}
	switch sub {
	case "workspaces":
		h.workspaces(w, r, caller)
	case "overview", "service", "workloads", "map", "synthetics", "databases", "queues", "logs", "traces", "spans", "trace-flow", "trace", "rum", "rum-explorer", "mobile", "mobile-counts", "mobile-facets", "mobile-issues", "mobile-issue", "mobile-summary", "mobile-vital", "mobile-explorer", "mobile-replay", "mobile-replay-data", "web-replay", "web-replay-data",
		"errors", "error-samples", "hosts", "processes", "profiling", "profile", "deployments", "slos", "slo-budget", "security", "security-overview", "security-workload", "security-priorities", "security-trend", "security-cluster", "security-programs", "security-checks", "security-check", "security-decisions", "vulnerability", "image", "advisory", "pod-detail", "service-links", "service-insights", "host-detail", "network", "kubernetes", "events", "watchdog",
		"metrics-catalog", "metrics-labels", "dashboards", "log-patterns", "log-analytics", "trace-analytics",
		"endpoint", "endpoint-breakdown", "service-calls", "usm", "notebooks", "span-percentile", "pod", "trace-facets", "log-facets", "issue", "source", "db-query", "db-queries", "db-instance", "db-query-match", "network-flows", "dns", "azure-endpoints", "monitor-history":
		h.page(w, r, caller, sub)
	default:
		writeJSONError(w, http.StatusNotFound, "not found")
	}
}

func (h *ObservabilityHandler) logFailure(r *http.Request, what string, err error) {
	slog.Default().WarnContext(r.Context(), "observability: "+what, slog.String("cause", err.Error()))
}

// visible lists the project pairs the caller may open: what the stores
// report joined with the registered projects (a project is listed before it
// sends anything). Administrators also see reporting pairs that belong to no
// project. It fails closed: grants that cannot be read show nothing to a
// non-administrator.
func (h *ObservabilityHandler) visible(r *http.Request, caller observabilityCaller) ([]artemis.WorkspaceSummary, error) {
	discovered, err := h.metrics.Workspaces(r.Context())
	if err != nil {
		return nil, err
	}
	if h.registry != nil {
		projects, err := h.registry.Projects(r.Context())
		if err != nil {
			h.logFailure(r, "projects could not be read; showing reporting workspaces only", err)
		} else {
			discovered = artemis.WithRegistry(discovered, projects)
		}
	}
	// A cluster an administrator removed stays out of every page, even while
	// its data is still within retention.
	removed, hostOS := h.agentClusterFacts(r)
	all := make([]artemis.WorkspaceSummary, 0, len(discovered))
	for _, summary := range discovered {
		if removed[summary.Cluster] {
			continue
		}
		// A group of hosts made before projects kept their platform: what its hosts run.
		if summary.Platform == "" && hostOS[summary.Cluster] != "" {
			summary.Platform = hostOS[summary.Cluster]
		}
		all = append(all, summary)
	}
	if caller.admin {
		return all, nil
	}
	// A pair opens through a team's workspace grant or a grant on the
	// project itself (caller.projects). Team grants that cannot be read open
	// nothing; the project grants still do.
	allowed := map[string]bool{}
	if h.grants != nil {
		granted, err := h.grants.AllowedWorkspaces(r.Context(), caller.teams)
		if err != nil {
			h.logFailure(r, "team grants could not be read; showing only projects granted directly", err)
		} else {
			allowed = granted
		}
	}
	out := []artemis.WorkspaceSummary{}
	for _, summary := range all {
		if allowed[summary.Key()] || caller.projects[summary.Key()] {
			out = append(out, summary)
		}
	}
	return out, nil
}

// removedClusters are the clusters an administrator removed on Manage
// Observability. A new install with a new token takes a cluster off the list.
// When the list cannot be read nothing is hidden: a page with an extra
// workspace is better than one with none.
func (h *ObservabilityHandler) removedClusters(r *http.Request) map[string]bool {
	removed, _ := h.agentClusterFacts(r)
	return removed
}

// agentClusterFacts reads the agent clusters once: those removed, and per
// group of hosts the OS its hosts run (HostGroupPlatform).
func (h *ObservabilityHandler) agentClusterFacts(r *http.Request) (map[string]bool, map[string]string) {
	removed, hostOS := map[string]bool{}, map[string]string{}
	if h.agentControl == nil {
		return removed, hostOS
	}
	clusters, err := h.agentControl.AgentClusters(r.Context())
	if err != nil {
		h.logFailure(r, "removed clusters could not be read", err)
		return removed, hostOS
	}
	for _, cluster := range clusters {
		if cluster.DesiredState == artemis.AgentRemoved {
			removed[cluster.Cluster] = true
		}
		if platform := artemis.HostGroupPlatform(cluster); platform != "" {
			hostOS[cluster.Cluster] = platform
		}
	}
	return removed, hostOS
}

func (h *ObservabilityHandler) workspaces(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	list, err := h.visible(r, caller)
	if err != nil {
		h.logFailure(r, "workspaces", err)
		writeJSONError(w, http.StatusBadGateway, observabilityUnavailable)
		return
	}
	ranges := make([]string, 0, len(artemis.Ranges))
	for _, rng := range artemis.Ranges {
		ranges = append(ranges, rng.Key)
	}
	writeJSON(w, r, http.StatusOK, map[string]any{"workspaces": list, "ranges": ranges, "can_manage": caller.admin, "can_siem": caller.siem,
		"mobile_intake": h.publicIntake()})
}

func (h *ObservabilityHandler) page(w http.ResponseWriter, r *http.Request, caller observabilityCaller, page string) {
	query := r.URL.Query()
	rng, ok := artemis.ParseRange(query.Get("range"))
	if page == "logs" && query.Get("live") == "1" {
		rng, ok = artemis.Live, true
	}
	if !ok {
		writeJSONError(w, http.StatusBadRequest, "unknown range")
		return
	}
	want := artemis.Workspace{Cluster: strings.TrimSpace(query.Get("cluster")), Project: strings.TrimSpace(query.Get("project"))}
	list, err := h.visible(r, caller)
	if err != nil {
		h.logFailure(r, "workspaces", err)
		writeJSONError(w, http.StatusBadGateway, observabilityUnavailable)
		return
	}
	found := false
	for _, summary := range list {
		found = found || summary.Workspace == want
	}
	if !found {
		// The same answer for a workspace that does not exist and one the
		// caller may not open.
		writeJSONError(w, http.StatusNotFound, "workspace not found")
		return
	}
	h.noteAzureScope(r, want)
	// An Azure application's services are its workspace's App Services.
	if want.Cluster == artemis.ProjectAzure && (page == "overview" || page == "usm") {
		h.azurePage(w, r, want, page, rng)
		return
	}
	// Its logs and traces are its App Services' Log Analytics.
	if want.Cluster == artemis.ProjectAzure && azureTelemetryPages[page] {
		h.azureTelemetry(w, r, want, page, rng)
		return
	}
	var body any
	switch page {
	case "overview":
		if directory, ok := h.metrics.(serviceDirectory); ok {
			body, err = directory.ServiceDirectory(r.Context(), want, rng)
		} else {
			body, err = h.metrics.Overview(r.Context(), want, rng)
		}
	case "workloads":
		body, err = h.metrics.Workloads(artemis.WithPartial(r.Context()), want, rng)
	case "map":
		body, err = h.metrics.ServiceMap(r.Context(), want, rng)
	case "synthetics":
		body, err = h.metrics.Synthetics(r.Context(), want, rng)
	case "databases":
		body, err = h.metrics.Databases(r.Context(), want, rng)
	case "queues":
		body, err = h.metrics.Queues(r.Context(), want, rng)
	case "rum":
		body, err = h.metrics.RUM(artemis.WithPartial(r.Context()), want, rng)
	case "rum-explorer":
		filter := artemis.RumFilter{App: query.Get("app"), Session: query.Get("session_id")}
		if filter.Validate() != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid browser filter")
			return
		}
		body, err = h.metrics.RUMExplorerOf(r.Context(), want, rng, filter)
	case "mobile", "mobile-counts", "mobile-facets", "mobile-issues", "mobile-issue", "mobile-summary", "mobile-vital", "mobile-explorer":
		// One filter for every Mobile view (artemis.ParseMobileSearch).
		filter := artemis.RumFilter{App: query.Get("app"), Session: query.Get("session_id"), Search: query.Get("search")}
		if filter.Validate() != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid mobile filter")
			return
		}
		if _, searchErr := artemis.ParseMobileSearch(filter.Search); searchErr != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid search")
			return
		}
		if page == "mobile-counts" {
			body, err = h.metrics.MobileCountsOf(r.Context(), want, rng, filter)
			break
		}
		if page == "mobile-facets" {
			body, err = h.metrics.MobileFacetsOf(r.Context(), want, rng, filter)
			break
		}
		if page == "mobile-issues" {
			body, err = h.metrics.MobileIssuesOf(r.Context(), want, rng, filter)
			break
		}
		if page == "mobile-summary" {
			body, err = h.metrics.MobileSummaryOf(r.Context(), want, rng, filter)
			break
		}
		if page == "mobile-explorer" {
			eq := artemis.MobileExplorerQuery{Type: query.Get("type"), Viz: query.Get("viz"), Group: query.Get("group"), Measure: query.Get("measure"), Steps: query["step"]}
			if with := query.Get("with"); with != "" {
				eq.With = strings.Split(with, ",")
			}
			body, err = h.metrics.MobileExplorerOf(r.Context(), want, rng, filter, eq)
			if errors.Is(err, artemis.ErrInvalidMobileExplorer) {
				writeJSONError(w, http.StatusBadRequest, "invalid explorer request")
				return
			}
			break
		}
		if page == "mobile-vital" {
			body, err = h.metrics.MobileVitalOf(r.Context(), want, rng, filter, query.Get("vital"))
			if errors.Is(err, artemis.ErrInvalidMobileVital) {
				writeJSONError(w, http.StatusBadRequest, "invalid vital")
				return
			}
			break
		}
		if page == "mobile-issue" {
			id := query.Get("id")
			if !artemis.ValidMobileIssueID(id) {
				writeJSONError(w, http.StatusBadRequest, "invalid issue")
				return
			}
			var detail *artemis.MobileIssueDetail
			detail, err = h.metrics.MobileIssueOf(r.Context(), want, rng, filter, id)
			if errors.Is(err, artemis.ErrMobileIssueNotFound) {
				writeJSONError(w, http.StatusNotFound, "This issue did not happen in the selected range")
				return
			}
			if err == nil {
				body = map[string]any{"detail": detail, "can_edit": h.issues != nil && (caller.role != "guest" || caller.admin)}
			}
			break
		}
		body, err = h.metrics.MobileOf(r.Context(), want, rng, filter)
	case "mobile-replay", "mobile-replay-data":
		// A session's wireframe replay: its segments, then their data a few at a time.
		filter := artemis.RumFilter{App: query.Get("app"), Session: query.Get("session_id")}
		if filter.App == "" || filter.Session == "" || filter.Validate() != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid replay request")
			return
		}
		if page == "mobile-replay" {
			body, err = h.metrics.MobileReplayIndexOf(r.Context(), want, rng, filter)
			break
		}
		from, fromErr := strconv.Atoi(query.Get("from"))
		to, toErr := strconv.Atoi(query.Get("to"))
		if fromErr != nil || toErr != nil || from < 0 || to < from {
			writeJSONError(w, http.StatusBadRequest, "invalid replay request")
			return
		}
		body, err = h.metrics.MobileReplaySegmentsOf(r.Context(), want, rng, filter, from, to)
	case "web-replay", "web-replay-data":
		// A browser session's rrweb replay: its segments, then their events a few at a time.
		filter := artemis.RumFilter{App: query.Get("app"), Session: query.Get("session_id")}
		if filter.Session == "" || filter.Validate() != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid replay request")
			return
		}
		// Optional: where the session lies (ms since the epoch), so only that stretch is read.
		if since, err1 := strconv.ParseInt(query.Get("since"), 10, 64); err1 == nil && since > 0 {
			if until, err2 := strconv.ParseInt(query.Get("until"), 10, 64); err2 == nil && until >= since {
				filter.Since, filter.Until = time.UnixMilli(since), time.UnixMilli(until)
			}
		}
		if page == "web-replay" {
			body, err = h.metrics.WebReplayIndexOf(r.Context(), want, rng, filter)
			break
		}
		from, fromErr := strconv.Atoi(query.Get("from"))
		to, toErr := strconv.Atoi(query.Get("to"))
		if fromErr != nil || toErr != nil || from < 0 || to < from {
			writeJSONError(w, http.StatusBadRequest, "invalid replay request")
			return
		}
		body, err = h.metrics.WebReplaySegmentsOf(r.Context(), want, rng, filter, from, to)
	case "errors":
		var page *artemis.Errors
		page, err = h.metrics.Errors(r.Context(), want, rng)
		if err == nil {
			states := map[string]artemis.IssueState{}
			if h.issues != nil {
				if found, stateErr := h.issues.IssueStates(r.Context(), want); stateErr == nil {
					states = found
				} else {
					h.logFailure(r, "issue states", stateErr)
				}
			}
			type issueRow struct {
				artemis.Issue
				Status string `json:"status"`
			}
			rows := make([]issueRow, 0, len(page.Issues))
			for _, issue := range page.Issues {
				status := "open"
				if st, ok := states[issue.ID]; ok {
					status = st.Status
				}
				rows = append(rows, issueRow{Issue: issue, Status: status})
			}
			body = map[string]any{"workspace": page.Workspace, "range": page.Range, "generated_at": page.GeneratedAt, "capped": page.Capped,
				"total": page.Total, "services": page.Services, "issues": rows, "can_triage": h.issues != nil && caller.role != "guest"}
		}
	case "error-samples":
		ref := artemis.IssueRef{Service: query.Get("service"), Operation: query.Get("operation"), Message: query.Get("message"), HTTPStatus: query.Get("status")}
		if ref.Validate() != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid issue")
			return
		}
		body, err = h.metrics.IssueSamples(r.Context(), want, rng, ref)
	case "hosts":
		body, err = h.metrics.Hosts(r.Context(), want, rng)
	case "processes":
		body, err = h.metrics.Processes(r.Context(), want, strings.TrimSpace(query.Get("node")))
		if errors.Is(err, artemis.ErrInvalidQuery) {
			writeJSONError(w, http.StatusBadRequest, "invalid host")
			return
		}
	case "profiling":
		body, err = h.metrics.Profiling(r.Context(), want, rng)
	case "profile":
		kind := strings.TrimSpace(query.Get("type"))
		if kind == "" {
			kind = "cpu"
		}
		body, err = h.metrics.ProfileFor(r.Context(), want, rng, strings.TrimSpace(query.Get("service")), kind, artemis.ProfileFilter{
			Pod: strings.TrimSpace(query.Get("pod")), Node: strings.TrimSpace(query.Get("node")),
			TraceID: traceIDParam(query.Get("trace_id")), Baseline: strings.TrimSpace(query.Get("baseline")),
		})
		if errors.Is(err, artemis.ErrInvalidQuery) {
			writeJSONError(w, http.StatusBadRequest, "invalid profile query")
			return
		}
		if errors.Is(err, artemis.ErrUnknownService) {
			writeJSONError(w, http.StatusNotFound, "service not found")
			return
		}
	case "deployments":
		body, err = h.metrics.Deployments(r.Context(), want, rng)
	case "slos":
		var page *artemis.SLOs
		var targets map[string]artemis.SLOTarget
		if store, ok := h.issues.(ObservabilitySLOTargets); ok {
			if found, targetErr := store.SLOTargets(r.Context(), want); targetErr == nil {
				targets = found
			} else {
				h.logFailure(r, "slo targets", targetErr)
			}
		}
		if with, ok := h.metrics.(observabilitySLOsWith); ok {
			page, err = with.SLOsWith(r.Context(), want, rng, targets)
		} else {
			page, err = h.metrics.SLOs(r.Context(), want, rng)
		}
		if err == nil {
			// The page is cached for every caller: the edit flag goes on a copy.
			copied := *page
			_, editable := h.issues.(ObservabilitySLOTargets)
			copied.CanEdit = editable && (caller.role == "leader" || caller.admin)
			body = &copied
		}
	case "slo-budget":
		reader, ok := h.metrics.(observabilitySLOBudgets)
		if !ok {
			writeJSONError(w, http.StatusNotFound, "not found")
			return
		}
		var targets map[string]artemis.SLOTarget
		if store, ok := h.issues.(ObservabilitySLOTargets); ok {
			// Without the stored target the steps would answer another question.
			if targets, err = store.SLOTargets(r.Context(), want); err != nil {
				break
			}
		}
		body, err = reader.SLOBudgetOf(r.Context(), want, strings.TrimSpace(query.Get("service")), targets)
		if errors.Is(err, artemis.ErrUnknownService) {
			writeJSONError(w, http.StatusNotFound, "service not found")
			return
		}
	case "security":
		var sec *artemis.Security
		sec, err = h.metrics.Security(r.Context(), want, rng)
		if err == nil {
			// The page is cached for every caller: decisions go on a copy.
			copied := *sec
			copied.Signals = append([]artemis.ThreatSignal{}, sec.Signals...)
			if store, ok := h.issues.(ObservabilityFindingStates); ok {
				copied.CanTriage = caller.role != "guest" || caller.admin
				if states, stateErr := store.FindingStates(r.Context(), want); stateErr == nil {
					artemis.ApplyFindingStates(&copied, states)
				}
			}
			body = &copied
		}
	case "advisory":
		// Public data, but only for someone who can open a workspace, so the
		// route is not an open relay to the advisory services.
		if h.advisories == nil {
			writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
			return
		}
		advisory, err := h.advisories.Advisory(r.Context(), strings.TrimSpace(query.Get("id")))
		if errors.Is(err, artemis.ErrInvalidAdvisoryID) {
			writeJSONError(w, http.StatusBadRequest, "invalid vulnerability id")
			return
		}
		if err != nil {
			h.logFailure(r, "advisory", err)
			writeJSONError(w, http.StatusBadGateway, observabilityUnavailable)
			return
		}
		writeJSON(w, r, http.StatusOK, advisory)
		return
	case "vulnerability", "image":
		reader, ok := h.metrics.(observabilityEntities)
		if !ok {
			writeJSONError(w, http.StatusNotFound, "not found")
			return
		}
		if page == "vulnerability" {
			body, err = reader.VulnerabilityOf(r.Context(), want, rng, strings.TrimSpace(query.Get("id")))
		} else {
			body, err = reader.ImageOf(r.Context(), want, rng, strings.TrimSpace(query.Get("image")))
		}
		if errors.Is(err, artemis.ErrUnknownFinding) {
			writeJSONError(w, http.StatusNotFound, "not found in this workspace")
			return
		}
	case "security-priorities":
		var ranked *securityRanked
		ranked, err = h.securityRanked(r, want, rng, h.findingStates(r.Context(), want))
		if errors.Is(err, errNotOffered) {
			writeJSONError(w, http.StatusNotFound, "not found")
			return
		}
		if err == nil {
			body = ranked.priorities
		}
	case "security-overview":
		body, err = h.securityOverview(r, caller, want, rng)
	case "security-cluster":
		more, ok := h.metrics.(observabilitySecurityMore)
		if !ok {
			writeJSONError(w, http.StatusNotFound, "not found")
			return
		}
		var list []artemis.ClusterFinding
		list, err = more.ClusterFindingsOf(r.Context(), want, rng)
		if err == nil {
			if store, ok := h.issues.(ObservabilityFindingStates); ok {
				if states, stateErr := store.FindingStates(r.Context(), want); stateErr == nil {
					list = artemis.ApplyClusterStates(list, states)
				}
			}
			body = map[string]any{"findings": list}
		}
	case "security-programs":
		reader, ok := h.metrics.(observabilitySecurityPrograms)
		if !ok {
			writeJSONError(w, http.StatusNotFound, "not found")
			return
		}
		body, err = reader.RuntimePrograms(r.Context(), want, rng)
	case "security-checks", "security-check":
		reader, ok := h.metrics.(observabilitySecurityChecks)
		if !ok {
			writeJSONError(w, http.StatusNotFound, "not found")
			return
		}
		var failures *artemis.PostureFailures
		failures, err = reader.PostureFailuresOf(r.Context(), want, rng)
		if err != nil {
			break
		}
		states := map[string]artemis.FindingState{}
		if store, ok := h.issues.(ObservabilityFindingStates); ok {
			if got, stateErr := store.FindingStates(r.Context(), want); stateErr == nil {
				states = got
			}
		}
		if page == "security-checks" {
			body = artemis.SecurityChecksFrom(failures, states)
			break
		}
		detail := artemis.SecurityCheckFrom(failures, strings.TrimSpace(query.Get("control")), states)
		if detail == nil {
			writeJSONError(w, http.StatusNotFound, "check not found")
			return
		}
		body = detail
	case "security-decisions":
		store, ok := h.issues.(ObservabilityFindingDecisions)
		if !ok {
			writeJSONError(w, http.StatusNotFound, "not found")
			return
		}
		var list []artemis.FindingDecision
		list, err = store.FindingDecisions(r.Context(), want)
		if err == nil {
			body = map[string]any{"decisions": list}
		}
	case "security-trend":
		var trend *artemis.SecurityTrend
		trend, err = h.securityTrend(r.Context(), want, rng, h.findingStates(r.Context(), want))
		if errors.Is(err, errNotOffered) {
			writeJSONError(w, http.StatusNotFound, "not found")
			return
		}
		if err == nil {
			body = trend
		}
	case "security-workload":
		reader, ok := h.metrics.(observabilitySecurityWorkloads)
		if !ok {
			writeJSONError(w, http.StatusNotFound, "not found")
			return
		}
		var detail *artemis.SecurityWorkload
		detail, err = reader.SecurityWorkloadOf(r.Context(), want, rng, strings.TrimSpace(query.Get("namespace")), strings.TrimSpace(query.Get("workload")), strings.TrimSpace(query.Get("kind")))
		if errors.Is(err, artemis.ErrUnknownWorkload) {
			writeJSONError(w, http.StatusNotFound, "workload not found")
			return
		}
		if err == nil {
			copied := *detail
			copied.Controls = append([]artemis.FailedControl{}, detail.Controls...)
			copied.Vulnerabilities = append([]artemis.ImageVulnerability{}, detail.Vulnerabilities...)
			if store, ok := h.issues.(ObservabilityFindingStates); ok {
				if states, stateErr := store.FindingStates(r.Context(), want); stateErr == nil {
					artemis.ApplyWorkloadStates(&copied, states)
				}
			}
			body = &copied
		}
	case "network":
		body, err = h.metrics.Network(artemis.WithPartial(r.Context()), want, rng)
	case "kubernetes":
		body, err = h.metrics.Kubernetes(r.Context(), want, rng)
	case "events":
		body, err = h.metrics.Events(artemis.WithPartial(r.Context()), want, rng)
	case "watchdog":
		body, err = h.metrics.Watchdog(r.Context(), want)
	case "metrics-catalog":
		body, err = h.metrics.MetricCatalog(artemis.WithPartial(r.Context()), want)
	case "metrics-labels":
		body, err = h.metrics.MetricLabelsOf(r.Context(), want, strings.TrimSpace(query.Get("metric")))
		if errors.Is(err, artemis.ErrInvalidQuery) {
			writeJSONError(w, http.StatusNotFound, "metric not found")
			return
		}
	case "dashboards":
		if h.dashboards == nil {
			writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
			return
		}
		list, listErr := h.dashboards.Dashboards(r.Context(), want)
		type dashboardSummary struct {
			artemis.Dashboard
			CanEdit bool `json:"can_edit"`
		}
		summaries := []dashboardSummary{}
		for _, d := range list {
			summaries = append(summaries, dashboardSummary{Dashboard: d, CanEdit: canEditDashboard(caller, &d)})
		}
		body, err = map[string]any{"dashboards": summaries, "can_create": canEditDashboard(caller, nil)}, listErr
	case "log-patterns", "log-analytics":
		filter := artemis.LogFilter{Service: strings.TrimSpace(query.Get("service")), Level: strings.TrimSpace(query.Get("level")), Text: strings.TrimSpace(query.Get("q")),
			Query: strings.TrimSpace(query.Get("search"))}
		if filter.Validate() != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid filter")
			return
		}
		if page == "log-patterns" {
			body, err = h.metrics.LogPatternsOf(r.Context(), want, rng, filter)
		} else {
			body, err = h.metrics.LogAnalyticsOf(r.Context(), want, rng, filter, query.Get("group_by"))
		}
		if errors.Is(err, artemis.ErrInvalidGrouping) {
			writeJSONError(w, http.StatusBadRequest, "invalid grouping")
			return
		}
	case "trace-analytics":
		body, err = h.metrics.TraceAnalyticsOf(r.Context(), want, rng, artemis.TraceAnalyticsQuery{GroupBy: query.Get("group_by"), Measure: query.Get("measure"),
			Service: strings.TrimSpace(query.Get("service")), Query: strings.TrimSpace(query.Get("search"))})
		if errors.Is(err, artemis.ErrInvalidGrouping) {
			writeJSONError(w, http.StatusBadRequest, "invalid grouping")
			return
		}
	case "logs":
		filter := artemis.LogFilter{Service: strings.TrimSpace(query.Get("service")), Level: strings.TrimSpace(query.Get("level")),
			Text: strings.TrimSpace(query.Get("q")), TraceID: traceIDParam(query.Get("trace_id")), Query: strings.TrimSpace(query.Get("search"))}
		before, ok := beforeParam(query.Get("before"))
		if filter.Validate() != nil || !ok {
			writeJSONError(w, http.StatusBadRequest, "invalid filter")
			return
		}
		filter.Before = before
		body, err = h.metrics.Logs(artemis.WithPartial(r.Context()), want, rng, filter)
	case "traces", "spans", "trace-flow":
		filter := artemis.TraceFilter{Service: strings.TrimSpace(query.Get("service")), ErrorsOnly: query.Get("errors") == "1", Query: strings.TrimSpace(query.Get("search")), Polls: query.Get("polls") == "1"}
		if _, searchErr := artemis.ParseSearch(filter.Query); searchErr != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid search")
			return
		}
		if raw := strings.TrimSpace(query.Get("min_ms")); raw != "" {
			if filter.MinMs, err = strconv.Atoi(raw); err != nil || filter.MinMs < 0 || filter.MinMs > 600000 {
				writeJSONError(w, http.StatusBadRequest, "invalid filter")
				return
			}
		}
		round, ok := 0, true
		if raw := strings.TrimSpace(query.Get("round")); raw != "" {
			round, err = strconv.Atoi(raw)
			ok = err == nil && round >= 0 && round <= 2
		}
		if (filter.Service != "" && !artemis.ValidLabel(filter.Service)) || !ok {
			writeJSONError(w, http.StatusBadRequest, "invalid filter")
			return
		}
		filter.Round = round
		// The first page may come in parts, which it asks for again; Load
		// more asks once and takes the whole answer.
		ctx := r.Context()
		if round == 0 {
			ctx = artemis.WithPartial(ctx)
		}
		switch page {
		case "spans":
			body, err = h.metrics.Spans(ctx, want, rng, filter)
		case "trace-flow":
			body, err = h.metrics.TraceFlow(r.Context(), want, rng, filter)
		default:
			body, err = h.metrics.Traces(ctx, want, rng, filter)
		}
	case "trace":
		if query.Get("connected") == "1" {
			body, err = h.metrics.ConnectedTrace(r.Context(), want, traceIDParam(query.Get("trace_id")), rng)
		} else {
			body, err = h.metrics.TraceDetail(artemis.WithPartial(r.Context()), want, traceIDParam(query.Get("trace_id")))
		}
		if errors.Is(err, artemis.ErrNotFound) {
			writeJSONError(w, http.StatusNotFound, "trace not found")
			return
		}
	case "endpoint":
		compare := strings.TrimSpace(query.Get("compare"))
		if !artemis.ValidCompare(compare) {
			writeJSONError(w, http.StatusBadRequest, "invalid compare")
			return
		}
		body, err = h.metrics.EndpointWith(artemis.WithPartial(r.Context()), want, strings.TrimSpace(query.Get("service")), query.Get("endpoint"), rng, compare)
		if errors.Is(err, artemis.ErrUnknownService) {
			writeJSONError(w, http.StatusNotFound, "endpoint not found")
			return
		}
	case "endpoint-breakdown":
		reader, ok := h.metrics.(observabilityEndpointBreakdowns)
		if !ok {
			writeJSONError(w, http.StatusNotFound, "not found")
			return
		}
		body, err = reader.EndpointBreakdownOf(artemis.WithPartial(r.Context()), want, strings.TrimSpace(query.Get("service")), query.Get("endpoint"), rng)
		if errors.Is(err, artemis.ErrUnknownService) {
			writeJSONError(w, http.StatusNotFound, "endpoint not found")
			return
		}
	case "service-calls":
		reader, ok := h.metrics.(observabilityEndpointBreakdowns)
		if !ok {
			writeJSONError(w, http.StatusNotFound, "not found")
			return
		}
		body, err = reader.ServiceCallsOf(r.Context(), want, strings.TrimSpace(query.Get("service")), rng)
		if errors.Is(err, artemis.ErrUnknownService) {
			writeJSONError(w, http.StatusNotFound, "service not found")
			return
		}
	case "usm":
		body, err = h.metrics.UniversalServicesOf(artemis.WithPartial(r.Context()), want, rng)
	case "trace-facets", "log-facets":
		search := strings.TrimSpace(query.Get("search"))
		if page == "trace-facets" {
			body, err = h.metrics.TraceFacetsOf(r.Context(), want, rng, search)
		} else {
			body, err = h.metrics.LogFacetsOf(r.Context(), want, rng, search)
		}
		if errors.Is(err, artemis.ErrInvalidSearch) || (err != nil && strings.HasPrefix(err.Error(), "invalid")) {
			writeJSONError(w, http.StatusBadRequest, "invalid search")
			return
		}
	case "network-flows":
		body, err = h.metrics.NetworkFlowsOf(r.Context(), want, rng)
	case "dns":
		body, err = h.metrics.DNSOf(r.Context(), want, rng)
	case "monitor-history":
		reader, ok := h.metrics.(observabilityMonitorHistory)
		if !ok {
			writeJSONError(w, http.StatusNotFound, "not found")
			return
		}
		body, err = reader.MonitorHistoryOf(r.Context(), want, rng, artemis.Monitor{Template: query.Get("template"),
			Service: strings.TrimSpace(query.Get("service")), Pattern: strings.TrimSpace(query.Get("pattern"))})
		if errors.Is(err, artemis.ErrInvalidMonitor) {
			writeJSONError(w, http.StatusBadRequest, "invalid monitor")
			return
		}
	case "db-queries":
		body, err = h.metrics.QueryMetricsOf(r.Context(), want, rng)
	case "db-query-match":
		// The database may be monitored in another project: only those the
		// caller may open are looked in.
		also := make([]artemis.Workspace, 0, len(list))
		for _, summary := range list {
			if summary.Cluster == want.Cluster && summary.Workspace != want {
				also = append(also, summary.Workspace)
			}
		}
		body, err = h.metrics.QueryMatchOf(r.Context(), want, also, rng, traceIDParam(query.Get("trace_id")), strings.TrimSpace(query.Get("span_id")))
		if errors.Is(err, artemis.ErrNotFound) || errors.Is(err, artemis.ErrInvalidQuery) {
			writeJSONError(w, http.StatusNotFound, "span not found")
			return
		}
	case "db-instance":
		body, err = h.metrics.DatabaseInstanceOf(r.Context(), want, rng, strings.TrimSpace(query.Get("instance")))
		if errors.Is(err, artemis.ErrInvalidQuery) {
			writeJSONError(w, http.StatusBadRequest, "invalid instance")
			return
		}
	case "db-query":
		body, err = h.metrics.QueryDetailOf(r.Context(), want, rng, strings.TrimSpace(query.Get("query_id")))
		if errors.Is(err, artemis.ErrInvalidQuery) {
			writeJSONError(w, http.StatusBadRequest, "invalid query id")
			return
		}
	case "source":
		// A frame of a span of this workspace, opened at its commit. The trace
		// it comes from must say it ran that code.
		if h.sources == nil {
			writeJSONError(w, http.StatusServiceUnavailable, "source links are not set up")
			return
		}
		line, _ := strconv.Atoi(query.Get("line"))
		ref := artemis.SourceRef{Repository: strings.TrimSpace(query.Get("repository")), Commit: query.Get("commit")}
		if !h.ranCode(r.Context(), want, traceIDParam(query.Get("trace_id")), ref) {
			writeJSONError(w, http.StatusNotFound, "no trace of this workspace ran this code")
			return
		}
		body, err = h.sources.Resolve(r.Context(), ref, query.Get("file"), query.Get("fn"), line)
		if errors.Is(err, artemis.ErrSourceRepository) {
			writeJSONError(w, http.StatusBadRequest, "this repository is not linked")
			return
		}
	case "issue":
		ref := artemis.IssueRef{Service: query.Get("service"), Operation: query.Get("operation"), Message: query.Get("message"), HTTPStatus: query.Get("status")}
		if ref.Validate() != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid issue")
			return
		}
		// part=traffic: every request to the operation, to hold the errors against.
		if traffic, ok := h.metrics.(observabilityIssueTraffic); ok && query.Get("part") == "traffic" {
			var all *artemis.IssueTraffic
			if all, err = traffic.IssueTrafficOf(r.Context(), want, rng, ref); err == nil {
				body = map[string]any{"traffic": all}
			}
			break
		}
		var detail *artemis.IssueDetail
		// part=summary: the samples and stack only, shown while the count is read.
		if summaries, ok := h.metrics.(observabilityIssueSummaries); ok && query.Get("part") == "summary" {
			detail, err = summaries.IssueSummaryOf(r.Context(), want, rng, ref)
		} else {
			detail, err = h.metrics.IssueDetailOf(r.Context(), want, rng, ref)
		}
		if err == nil {
			state := artemis.IssueState{Status: "open"}
			if h.issues != nil {
				if states, stateErr := h.issues.IssueStates(r.Context(), want); stateErr == nil {
					if found, ok := states[detail.Issue.ID]; ok {
						state = found
					}
				}
			}
			body = map[string]any{"detail": detail, "state": state, "can_edit": h.issues != nil && caller.role != "guest"}
		}
	case "span-percentile":
		duration, durErr := strconv.ParseFloat(query.Get("duration_ms"), 64)
		at, atErr := strconv.ParseInt(query.Get("at"), 10, 64)
		if durErr != nil || atErr != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid span")
			return
		}
		var percentile *int
		percentile, err = h.metrics.SpanPercentile(r.Context(), want, strings.TrimSpace(query.Get("service")), query.Get("name"), duration, time.Unix(at, 0))
		if errors.Is(err, artemis.ErrInvalidQuery) {
			writeJSONError(w, http.StatusBadRequest, "invalid span")
			return
		}
		body = map[string]any{"percentile": percentile}
	case "host-detail":
		reader, ok := h.metrics.(observabilityHostDetails)
		if !ok {
			writeJSONError(w, http.StatusNotFound, "not found")
			return
		}
		body, err = reader.HostDetailOf(artemis.WithPartial(r.Context()), want, rng, strings.TrimSpace(query.Get("node")))
		if errors.Is(err, artemis.ErrNotFound) {
			writeJSONError(w, http.StatusNotFound, "host not found")
			return
		}
	case "pod-detail":
		reader, ok := h.metrics.(observabilityPodDetails)
		if !ok {
			writeJSONError(w, http.StatusNotFound, "not found")
			return
		}
		body, err = reader.PodDetailOf(r.Context(), want, rng, strings.TrimSpace(query.Get("namespace")), strings.TrimSpace(query.Get("pod")))
		if errors.Is(err, artemis.ErrNotFound) {
			writeJSONError(w, http.StatusNotFound, "pod not found")
			return
		}
	case "service-links":
		reader, ok := h.metrics.(observabilityServiceLinks)
		if !ok {
			writeJSONError(w, http.StatusNotFound, "not found")
			return
		}
		links, linksErr := reader.ServiceLinksOf(artemis.WithPartial(r.Context()), want, strings.TrimSpace(query.Get("service")), rng)
		if errors.Is(linksErr, artemis.ErrUnknownService) {
			writeJSONError(w, http.StatusNotFound, "service not found")
			return
		}
		err = linksErr
		if err == nil {
			response := serviceLinksResponse{ServiceLinks: links}
			if h.catalog != nil {
				if entries, catErr := h.catalog.CatalogEntries(r.Context(), want); catErr != nil {
					h.logFailure(r, "service links catalog", catErr)
				} else if entry, found := entries[links.Service.Name]; found {
					entry.Service = links.Service.Name
					response.Catalog = &entry
				}
			}
			body = response
		}
	case "service-insights":
		reader, ok := h.metrics.(observabilityServiceInsights)
		if !ok {
			writeJSONError(w, http.StatusNotFound, "not found")
			return
		}
		filter := artemis.ServiceFilter{Env: strings.TrimSpace(query.Get("env")), Version: strings.TrimSpace(query.Get("version")), Compare: strings.TrimSpace(query.Get("compare"))}
		if !filter.Valid() {
			writeJSONError(w, http.StatusBadRequest, "invalid filter")
			return
		}
		var targets map[string]artemis.SLOTarget
		if store, ok := h.issues.(ObservabilitySLOTargets); ok {
			if found, targetErr := store.SLOTargets(r.Context(), want); targetErr == nil {
				targets = found
			} else {
				h.logFailure(r, "slo targets", targetErr)
			}
		}
		insights, insightsErr := reader.ServiceInsightsOf(artemis.WithPartial(r.Context()), want, strings.TrimSpace(query.Get("service")), rng, filter, targets)
		if errors.Is(insightsErr, artemis.ErrUnknownService) {
			writeJSONError(w, http.StatusNotFound, "service not found")
			return
		}
		err = insightsErr
		if err == nil {
			// The answer is cached for every caller: an error issue someone
			// ignored or resolved is taken out of a copy.
			copied := *insights
			copied.Findings = insights.Findings
			if h.issues != nil {
				if states, stateErr := h.issues.IssueStates(r.Context(), want); stateErr == nil {
					copied.Findings = make([]artemis.Finding, 0, len(insights.Findings))
					for _, finding := range insights.Findings {
						if state, found := states[finding.Target.ID]; found && finding.Kind == "new_error" && state.Status != "open" {
							continue
						}
						copied.Findings = append(copied.Findings, finding)
					}
				}
			}
			body = &copied
		}
	case "pod":
		body, err = h.metrics.PodMetricsOf(r.Context(), want, rng, strings.TrimSpace(query.Get("namespace")), strings.TrimSpace(query.Get("pod")))
		if errors.Is(err, artemis.ErrNotFound) {
			writeJSONError(w, http.StatusNotFound, "pod not found")
			return
		}
	case "notebooks":
		if h.notebooks == nil {
			writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
			return
		}
		list, listErr := h.notebooks.Notebooks(r.Context(), want)
		type notebookSummary struct {
			ID        int64     `json:"id"`
			Title     string    `json:"title"`
			Cells     int       `json:"cells"`
			Blocks    []string  `json:"blocks"`
			Excerpt   string    `json:"excerpt,omitempty"`
			CreatedBy string    `json:"created_by"`
			UpdatedBy string    `json:"updated_by"`
			UpdatedAt time.Time `json:"updated_at"`
		}
		summaries := []notebookSummary{}
		for _, n := range list {
			summaries = append(summaries, notebookSummary{ID: n.ID, Title: n.Title, Cells: len(n.Cells), Blocks: n.Blocks(), Excerpt: n.Excerpt(), CreatedBy: n.CreatedBy, UpdatedBy: n.UpdatedBy, UpdatedAt: n.UpdatedAt})
		}
		body, err = map[string]any{"notebooks": summaries, "can_create": canEditDashboard(caller, nil)}, listErr
	case "service":
		filter := artemis.ServiceFilter{Env: strings.TrimSpace(query.Get("env")), Version: strings.TrimSpace(query.Get("version")), Compare: strings.TrimSpace(query.Get("compare"))}
		if !filter.Valid() {
			writeJSONError(w, http.StatusBadRequest, "invalid filter")
			return
		}
		body, err = h.metrics.ServiceDetailFor(artemis.WithPartial(r.Context()), want, strings.TrimSpace(query.Get("service")), rng, filter)
		if errors.Is(err, artemis.ErrUnknownService) {
			writeJSONError(w, http.StatusNotFound, "service not found")
			return
		}
	}
	if err != nil {
		h.logFailure(r, page, err)
		writeJSONError(w, http.StatusBadGateway, observabilityUnavailable)
		return
	}
	writeJSON(w, r, http.StatusOK, body)
}

type observabilityGrantRequest struct {
	TeamID  string `json:"team_id"`
	Cluster string `json:"cluster"`
	Project string `json:"project"`
	Allowed bool   `json:"allowed"`
}

func (h *ObservabilityHandler) access(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if !caller.admin {
		writeJSONError(w, http.StatusForbidden, "Only administrators manage Observability access")
		return
	}
	if h.grants == nil {
		writeJSONError(w, http.StatusServiceUnavailable, "Observability access is unavailable")
		return
	}
	switch r.Method {
	case http.MethodGet:
		grants, err := h.grants.Grants(r.Context())
		if err != nil {
			h.logFailure(r, "grants", err)
			writeJSONError(w, http.StatusInternalServerError, "Observability access could not be read")
			return
		}
		writeJSON(w, r, http.StatusOK, map[string]any{"grants": grants})
	case http.MethodPut:
		var request observabilityGrantRequest
		if err := json.NewDecoder(io.LimitReader(r.Body, 16<<10)).Decode(&request); err != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
			return
		}
		workspace := artemis.Workspace{Cluster: strings.TrimSpace(request.Cluster), Project: strings.TrimSpace(request.Project)}
		err := h.grants.SetGrant(r.Context(), request.TeamID, workspace, request.Allowed, caller.username)
		if errors.Is(err, artemis.ErrInvalidGrant) {
			writeJSONError(w, http.StatusBadRequest, "team, cluster and project are required")
			return
		}
		if err != nil {
			h.logFailure(r, "grant", err)
			writeJSONError(w, http.StatusInternalServerError, "Observability access could not be saved")
			return
		}
		slog.Default().InfoContext(r.Context(), "observability: grant changed", slog.String("team", request.TeamID),
			slog.String("cluster", workspace.Cluster), slog.String("project", workspace.Project),
			slog.Bool("allowed", request.Allowed), slog.String("by", caller.username))
		grants, err := h.grants.Grants(r.Context())
		if err != nil {
			h.logFailure(r, "grants", err)
			writeJSONError(w, http.StatusInternalServerError, "Observability access could not be read")
			return
		}
		writeJSON(w, r, http.StatusOK, map[string]any{"grants": grants})
	default:
		writeMethodNotAllowed(w, "GET, PUT, OPTIONS")
	}
}

// CatalogService is one row of the service catalog page.
type CatalogService struct {
	artemis.CatalogEntry
	Namespace   string   `json:"namespace"`
	Environment string   `json:"environment"`
	RPS         *float64 `json:"rps"`
	ErrorPct    *float64 `json:"error_pct"`
	P95Ms       *float64 `json:"p95_ms"`
}

// workspaceFor resolves and authorizes the workspace a request names.
func (h *ObservabilityHandler) workspaceFor(w http.ResponseWriter, r *http.Request, caller observabilityCaller) (artemis.Workspace, bool) {
	query := r.URL.Query()
	want := artemis.Workspace{Cluster: strings.TrimSpace(query.Get("cluster")), Project: strings.TrimSpace(query.Get("project"))}
	list, err := h.visible(r, caller)
	if err != nil {
		h.logFailure(r, "workspaces", err)
		writeJSONError(w, http.StatusBadGateway, observabilityUnavailable)
		return want, false
	}
	for _, summary := range list {
		if summary.Workspace == want {
			h.noteAzureScope(r, want)
			return want, true
		}
	}
	writeJSONError(w, http.StatusNotFound, "workspace not found")
	return want, false
}

func (h *ObservabilityHandler) serviceCatalog(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if h.metrics == nil || h.catalog == nil {
		writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
		return
	}
	if r.Method != http.MethodGet && r.Method != http.MethodPut {
		writeMethodNotAllowed(w, "GET, PUT, OPTIONS")
		return
	}
	ws, ok := h.workspaceFor(w, r, caller)
	if !ok {
		return
	}
	if r.Method == http.MethodPut {
		if !caller.admin && !caller.leader {
			writeJSONError(w, http.StatusForbidden, "Only administrators and leaders edit the service catalog")
			return
		}
		var entry artemis.CatalogEntry
		if err := json.NewDecoder(io.LimitReader(r.Body, 16<<10)).Decode(&entry); err != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
			return
		}
		entry.RepositoryURL, entry.RunbookURL = strings.TrimSpace(entry.RepositoryURL), strings.TrimSpace(entry.RunbookURL)
		if err := h.catalog.SaveCatalogEntry(r.Context(), ws, entry, caller.username); err != nil {
			if errors.Is(err, artemis.ErrInvalidCatalogEntry) {
				writeJSONError(w, http.StatusBadRequest, "invalid catalog entry")
				return
			}
			h.logFailure(r, "catalog save", err)
			writeJSONError(w, http.StatusInternalServerError, "The catalog could not be saved")
			return
		}
	}
	rng, _ := artemis.ParseRange("1h")
	overview, err := h.metrics.Overview(r.Context(), ws, rng)
	if err != nil {
		h.logFailure(r, "catalog overview", err)
		writeJSONError(w, http.StatusBadGateway, observabilityUnavailable)
		return
	}
	entries, err := h.catalog.CatalogEntries(r.Context(), ws)
	if err != nil {
		h.logFailure(r, "catalog entries", err)
		entries = map[string]artemis.CatalogEntry{}
	}
	rows := []CatalogService{}
	seen := map[string]bool{}
	for _, svc := range overview.Services {
		seen[svc.Name] = true
		entry := entries[svc.Name]
		entry.Service = svc.Name
		rows = append(rows, CatalogService{CatalogEntry: entry, Namespace: svc.Namespace, Environment: svc.Environment, RPS: svc.RPS,
			ErrorPct: svc.ErrorPct, P95Ms: svc.P95Ms})
	}
	// A recorded service that sent nothing in the last hour stays listed.
	for name, entry := range entries {
		if !seen[name] {
			rows = append(rows, CatalogService{CatalogEntry: entry})
		}
	}
	sort.Slice(rows, func(i, j int) bool { return rows[i].Service < rows[j].Service })
	writeJSON(w, r, http.StatusOK, map[string]any{"services": rows, "tiers": artemis.CatalogTiers, "can_edit": caller.admin || caller.leader})
}

func (h *ObservabilityHandler) metricsQuery(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if h.metrics == nil {
		writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
		return
	}
	if r.Method != http.MethodPost {
		writeMethodNotAllowed(w, "POST, OPTIONS")
		return
	}
	rng, ok := artemis.ParseRange(r.URL.Query().Get("range"))
	if !ok {
		writeJSONError(w, http.StatusBadRequest, "unknown range")
		return
	}
	ws, ok := h.workspaceFor(w, r, caller)
	if !ok {
		return
	}
	var spec artemis.MetricQuery
	if err := json.NewDecoder(io.LimitReader(r.Body, 16<<10)).Decode(&spec); err != nil {
		writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
		return
	}
	result, err := h.metrics.RunMetricQuery(r.Context(), ws, rng, spec)
	if errors.Is(err, artemis.ErrInvalidQuery) {
		writeJSONError(w, http.StatusBadRequest, "invalid query")
		return
	}
	if err != nil {
		h.logFailure(r, "metrics query", err)
		writeJSONError(w, http.StatusBadGateway, observabilityUnavailable)
		return
	}
	writeJSON(w, r, http.StatusOK, result)
}

// canEditDashboard: administrators and leaders edit any dashboard of the
// workspace, others only the ones they created; guests none.
func canEditDashboard(caller observabilityCaller, d *artemis.Dashboard) bool {
	if caller.admin || caller.leader {
		return true
	}
	return caller.role != "guest" && (d == nil || (caller.username != "" && d.CreatedBy == caller.username))
}

func (h *ObservabilityHandler) dashboard(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if h.dashboards == nil {
		writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
		return
	}
	ws, ok := h.workspaceFor(w, r, caller)
	if !ok {
		return
	}
	var id int64
	if raw := r.URL.Query().Get("id"); raw != "" {
		parsed, err := strconv.ParseInt(raw, 10, 64)
		if err != nil || parsed <= 0 {
			writeJSONError(w, http.StatusBadRequest, "invalid id")
			return
		}
		id = parsed
	}
	existing := func() (*artemis.Dashboard, bool) {
		d, err := h.dashboards.DashboardByID(r.Context(), ws, id)
		if errors.Is(err, artemis.ErrDashboardNotFound) {
			writeJSONError(w, http.StatusNotFound, "dashboard not found")
			return nil, false
		}
		if err != nil {
			h.logFailure(r, "dashboard", err)
			writeJSONError(w, http.StatusInternalServerError, "The dashboard could not be read")
			return nil, false
		}
		return d, true
	}
	switch r.Method {
	case http.MethodGet:
		d, ok := existing()
		if ok {
			writeJSON(w, r, http.StatusOK, map[string]any{"dashboard": d, "can_edit": canEditDashboard(caller, d)})
		}
	case http.MethodPut:
		var d artemis.Dashboard
		if err := json.NewDecoder(io.LimitReader(r.Body, 128<<10)).Decode(&d); err != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
			return
		}
		d.ID = id
		var current *artemis.Dashboard
		if id != 0 {
			found, ok := existing()
			if !ok {
				return
			}
			current = found
		}
		if !canEditDashboard(caller, current) {
			writeJSONError(w, http.StatusForbidden, "You cannot edit this dashboard")
			return
		}
		saved, err := h.dashboards.SaveDashboard(r.Context(), ws, d, caller.username)
		if errors.Is(err, artemis.ErrInvalidDashboard) {
			writeJSONError(w, http.StatusBadRequest, "invalid dashboard")
			return
		}
		if err != nil {
			h.logFailure(r, "dashboard save", err)
			writeJSONError(w, http.StatusInternalServerError, "The dashboard could not be saved")
			return
		}
		writeJSON(w, r, http.StatusOK, map[string]any{"dashboard": saved, "can_edit": true})
	case http.MethodDelete:
		d, ok := existing()
		if !ok {
			return
		}
		if !canEditDashboard(caller, d) {
			writeJSONError(w, http.StatusForbidden, "You cannot delete this dashboard")
			return
		}
		if err := h.dashboards.DeleteDashboard(r.Context(), ws, id); err != nil {
			h.logFailure(r, "dashboard delete", err)
			writeJSONError(w, http.StatusInternalServerError, "The dashboard could not be deleted")
			return
		}
		writeJSON(w, r, http.StatusOK, map[string]any{"deleted": id})
	default:
		writeMethodNotAllowed(w, "GET, PUT, DELETE, OPTIONS")
	}
}

// requestID reads the optional positive id parameter; ok is false after an
// error answer was written.
func requestID(w http.ResponseWriter, r *http.Request) (int64, bool) {
	raw := r.URL.Query().Get("id")
	if raw == "" {
		return 0, true
	}
	id, err := strconv.ParseInt(raw, 10, 64)
	if err != nil || id <= 0 {
		writeJSONError(w, http.StatusBadRequest, "invalid id")
		return 0, false
	}
	return id, true
}

// canEditSavedView: a person edits their own views; administrators and
// leaders also edit shared ones. Guests save nothing.
func canEditSavedView(caller observabilityCaller, v *artemis.SavedView) bool {
	if caller.role == "guest" && !caller.admin {
		return false
	}
	if v == nil {
		return true
	}
	return (caller.username != "" && v.CreatedBy == caller.username) || (v.Shared && (caller.admin || caller.leader))
}

func (h *ObservabilityHandler) savedViews(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if h.views == nil {
		writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
		return
	}
	ws, ok := h.workspaceFor(w, r, caller)
	if !ok {
		return
	}
	id, ok := requestID(w, r)
	if !ok {
		return
	}
	existing := func() (*artemis.SavedView, bool) {
		v, err := h.views.SavedViewByID(r.Context(), ws, id, caller.username)
		if errors.Is(err, artemis.ErrSavedViewNotFound) {
			writeJSONError(w, http.StatusNotFound, "saved view not found")
			return nil, false
		}
		if err != nil {
			h.logFailure(r, "saved view", err)
			writeJSONError(w, http.StatusInternalServerError, "The saved view could not be read")
			return nil, false
		}
		return v, true
	}
	switch r.Method {
	case http.MethodGet:
		page := r.URL.Query().Get("page")
		if !artemis.ValidSavedViewPage(page) {
			writeJSONError(w, http.StatusBadRequest, "unknown page")
			return
		}
		list, err := h.views.SavedViews(r.Context(), ws, page, caller.username)
		if err != nil {
			h.logFailure(r, "saved views", err)
			writeJSONError(w, http.StatusInternalServerError, "Saved views could not be read")
			return
		}
		type viewRow struct {
			artemis.SavedView
			CanEdit bool `json:"can_edit"`
		}
		rows := []viewRow{}
		for i := range list {
			rows = append(rows, viewRow{SavedView: list[i], CanEdit: canEditSavedView(caller, &list[i])})
		}
		writeJSON(w, r, http.StatusOK, map[string]any{"views": rows, "can_create": canEditSavedView(caller, nil)})
	case http.MethodPut:
		var v artemis.SavedView
		if err := json.NewDecoder(io.LimitReader(r.Body, 16<<10)).Decode(&v); err != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
			return
		}
		v.ID = id
		var current *artemis.SavedView
		if id != 0 {
			found, ok := existing()
			if !ok {
				return
			}
			current, v.Page = found, found.Page
		}
		if !canEditSavedView(caller, current) {
			writeJSONError(w, http.StatusForbidden, "You cannot edit this saved view")
			return
		}
		saved, err := h.views.SaveSavedView(r.Context(), ws, v, caller.username)
		if errors.Is(err, artemis.ErrInvalidSavedView) {
			writeJSONError(w, http.StatusBadRequest, "invalid saved view")
			return
		}
		if err != nil {
			h.logFailure(r, "saved view save", err)
			writeJSONError(w, http.StatusInternalServerError, "The saved view could not be saved")
			return
		}
		writeJSON(w, r, http.StatusOK, map[string]any{"view": saved, "can_edit": true})
	case http.MethodDelete:
		v, ok := existing()
		if !ok {
			return
		}
		if !canEditSavedView(caller, v) {
			writeJSONError(w, http.StatusForbidden, "You cannot delete this saved view")
			return
		}
		if err := h.views.DeleteSavedView(r.Context(), ws, id); err != nil {
			h.logFailure(r, "saved view delete", err)
			writeJSONError(w, http.StatusInternalServerError, "The saved view could not be deleted")
			return
		}
		writeJSON(w, r, http.StatusOK, map[string]any{"deleted": id})
	default:
		writeMethodNotAllowed(w, "GET, PUT, DELETE, OPTIONS")
	}
}

// canEditMonitor: a monitor belongs to the workspace, not to whoever made it.
func canEditMonitor(caller observabilityCaller) bool {
	return caller.admin || caller.leader || caller.role == "staff"
}

// monitorEventsShown: the page draws the monitors' last days from these and
// treats time before the oldest as unknown when it gets this many (EVENTS_SHOWN
// in ObservabilityMonitors.tsx).
const monitorEventsShown = 500

func (h *ObservabilityHandler) monitorList(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if r.Method != http.MethodGet {
		writeMethodNotAllowed(w, "GET, OPTIONS")
		return
	}
	if h.monitors == nil {
		writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
		return
	}
	ws, ok := h.workspaceFor(w, r, caller)
	if !ok {
		return
	}
	monitors, err := h.monitors.Monitors(r.Context(), ws)
	if err != nil {
		h.logFailure(r, "monitors", err)
		writeJSONError(w, http.StatusInternalServerError, observabilityUnavailable)
		return
	}
	events, err := h.monitors.MonitorEvents(r.Context(), ws, monitorEventsShown)
	if err != nil {
		h.logFailure(r, "monitor events", err)
		writeJSONError(w, http.StatusInternalServerError, observabilityUnavailable)
		return
	}
	silences := h.showSilences(r, ws, monitors)
	writeJSON(w, r, http.StatusOK, map[string]any{"monitors": monitors, "silences": silences, "silence_labels": artemis.SilenceLabels(), "events": events, "templates": artemis.MonitorTemplatesFor(ws), "can_edit": canEditMonitor(caller), "channels": h.monitorChannels(r, ws)})
}

func (h *ObservabilityHandler) monitor(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if r.Method != http.MethodPut && r.Method != http.MethodDelete {
		writeMethodNotAllowed(w, "PUT, DELETE, OPTIONS")
		return
	}
	if h.monitors == nil {
		writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
		return
	}
	ws, ok := h.workspaceFor(w, r, caller)
	if !ok {
		return
	}
	id, ok := requestID(w, r)
	if !ok {
		return
	}
	if !canEditMonitor(caller) {
		writeJSONError(w, http.StatusForbidden, "You cannot change monitors")
		return
	}
	if r.Method == http.MethodDelete {
		err := h.monitors.DeleteMonitor(r.Context(), ws, id)
		switch {
		case errors.Is(err, artemis.ErrMonitorNotFound):
			writeJSONError(w, http.StatusNotFound, "monitor not found")
		case err != nil:
			h.logFailure(r, "monitor delete", err)
			writeJSONError(w, http.StatusInternalServerError, "The monitor could not be deleted")
		default:
			writeJSON(w, r, http.StatusOK, map[string]any{"deleted": true})
		}
		return
	}
	var m artemis.Monitor
	if err := json.NewDecoder(io.LimitReader(r.Body, 16<<10)).Decode(&m); err != nil {
		writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
		return
	}
	m.ID = id
	// An Azure application watches its Azure resources only, and only it does.
	if artemis.IsAzureMonitorTemplate(m.Template) != (ws.Cluster == artemis.ProjectAzure) {
		writeJSONError(w, http.StatusBadRequest, "invalid monitor")
		return
	}
	saved, err := h.monitors.SaveMonitor(r.Context(), ws, m, caller.username)
	switch {
	case errors.Is(err, artemis.ErrInvalidMonitor):
		writeJSONError(w, http.StatusBadRequest, "invalid monitor")
	case errors.Is(err, artemis.ErrMonitorNotFound):
		writeJSONError(w, http.StatusNotFound, "monitor not found")
	case err != nil:
		h.logFailure(r, "monitor save", err)
		writeJSONError(w, http.StatusInternalServerError, "The monitor could not be saved")
	default:
		writeJSON(w, r, http.StatusOK, map[string]any{"monitor": saved})
	}
}

func (h *ObservabilityHandler) notebook(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if h.notebooks == nil {
		writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
		return
	}
	ws, ok := h.workspaceFor(w, r, caller)
	if !ok {
		return
	}
	id, ok := requestID(w, r)
	if !ok {
		return
	}
	existing := func() (*artemis.Notebook, bool) {
		n, err := h.notebooks.NotebookByID(r.Context(), ws, id)
		if errors.Is(err, artemis.ErrNotebookNotFound) {
			writeJSONError(w, http.StatusNotFound, "notebook not found")
			return nil, false
		}
		if err != nil {
			h.logFailure(r, "notebook", err)
			writeJSONError(w, http.StatusInternalServerError, "The notebook could not be read")
			return nil, false
		}
		return n, true
	}
	// A notebook is edited under the same rule as a dashboard.
	owned := func(n *artemis.Notebook) *artemis.Dashboard {
		if n == nil {
			return nil
		}
		return &artemis.Dashboard{CreatedBy: n.CreatedBy}
	}
	switch r.Method {
	case http.MethodGet:
		if n, ok := existing(); ok {
			writeJSON(w, r, http.StatusOK, map[string]any{"notebook": n, "can_edit": canEditDashboard(caller, owned(n))})
		}
	case http.MethodPut:
		var n artemis.Notebook
		if err := json.NewDecoder(io.LimitReader(r.Body, 256<<10)).Decode(&n); err != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
			return
		}
		n.ID = id
		var current *artemis.Notebook
		if id != 0 {
			found, ok := existing()
			if !ok {
				return
			}
			current = found
		}
		if !canEditDashboard(caller, owned(current)) {
			writeJSONError(w, http.StatusForbidden, "You cannot edit this notebook")
			return
		}
		saved, err := h.notebooks.SaveNotebook(r.Context(), ws, n, caller.username)
		if errors.Is(err, artemis.ErrInvalidNotebook) {
			writeJSONError(w, http.StatusBadRequest, "invalid notebook")
			return
		}
		if err != nil {
			h.logFailure(r, "notebook save", err)
			writeJSONError(w, http.StatusInternalServerError, "The notebook could not be saved")
			return
		}
		writeJSON(w, r, http.StatusOK, map[string]any{"notebook": saved, "can_edit": true})
	case http.MethodDelete:
		n, ok := existing()
		if !ok {
			return
		}
		if !canEditDashboard(caller, owned(n)) {
			writeJSONError(w, http.StatusForbidden, "You cannot delete this notebook")
			return
		}
		if err := h.notebooks.DeleteNotebook(r.Context(), ws, id); err != nil {
			h.logFailure(r, "notebook delete", err)
			writeJSONError(w, http.StatusInternalServerError, "The notebook could not be deleted")
			return
		}
		writeJSON(w, r, http.StatusOK, map[string]any{"deleted": id})
	default:
		writeMethodNotAllowed(w, "GET, PUT, DELETE, OPTIONS")
	}
}

func (h *ObservabilityHandler) scorecards(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if r.Method != http.MethodGet {
		writeMethodNotAllowed(w, "GET, OPTIONS")
		return
	}
	if h.metrics == nil {
		writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
		return
	}
	ws, ok := h.workspaceFor(w, r, caller)
	if !ok {
		return
	}
	entries := map[string]artemis.CatalogEntry{}
	if h.catalog != nil {
		if found, err := h.catalog.CatalogEntries(r.Context(), ws); err == nil {
			entries = found
		} else {
			h.logFailure(r, "scorecard catalog", err)
		}
	}
	body, err := h.metrics.ScorecardsOf(r.Context(), ws, entries)
	if err != nil {
		h.logFailure(r, "scorecards", err)
		writeJSONError(w, http.StatusBadGateway, observabilityUnavailable)
		return
	}
	writeJSON(w, r, http.StatusOK, body)
}

// ObservabilityAzureCost is the billing behind Integrations › Azure.
type ObservabilityAzureCost interface {
	AzureCost(ctx context.Context) (*artemis.AzureCost, error)
}

// WithAzureCost adds what each Azure resource type costs.
func (h *ObservabilityHandler) WithAzureCost(cost ObservabilityAzureCost) *ObservabilityHandler {
	h.azureCost = cost
	return h
}

// azureCostPage is administrators-only, as the page it belongs to. Without
// billing data the page simply shows no cost.
func (h *ObservabilityHandler) azureCostPage(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if r.Method != http.MethodGet {
		writeMethodNotAllowed(w, "GET, OPTIONS")
		return
	}
	if !caller.admin {
		writeJSONError(w, http.StatusForbidden, "Only administrators can open Azure")
		return
	}
	if h.azureCost == nil {
		// No billing reader on this install: an empty answer, not an error,
		// so the live pages that ask on every tick do not read as failing.
		writeJSON(w, r, http.StatusOK, &artemis.AzureCost{Kinds: []artemis.AzureKindCost{}})
		return
	}
	body, err := h.azureCost.AzureCost(r.Context())
	if err != nil {
		h.logFailure(r, "azure cost", err)
		writeJSONError(w, http.StatusBadGateway, observabilityUnavailable)
		return
	}
	writeJSON(w, r, http.StatusOK, body)
}

func (h *ObservabilityHandler) agents(w http.ResponseWriter, r *http.Request, caller observabilityCaller, sub string) {
	if r.Method != http.MethodGet {
		writeMethodNotAllowed(w, "GET, OPTIONS")
		return
	}
	if !caller.admin {
		writeJSONError(w, http.StatusForbidden, "Only administrators can open Agents and Hub")
		return
	}
	if h.metrics == nil {
		writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
		return
	}
	var body any
	var err error
	switch sub {
	case "agents":
		var agents *artemis.Agents
		agents, err = h.metrics.Agents(r.Context())
		if err == nil && agents != nil {
			removed := h.removedClusters(r)
			kept := make([]artemis.Agent, 0, len(agents.Agents))
			for _, agent := range agents.Agents {
				if !removed[agent.Cluster] {
					kept = append(kept, agent)
				}
			}
			agents.Agents = kept
		}
		body = agents
	case "hub":
		body, err = h.metrics.Hub(r.Context())
	default:
		rng, ok := artemis.ParseRange(r.URL.Query().Get("range"))
		if !ok {
			writeJSONError(w, http.StatusBadRequest, "unknown range")
			return
		}
		body, err = h.metrics.AgentHistory(r.Context(), rng, r.URL.Query().Get("cluster"), r.URL.Query().Get("name"))
		if errors.Is(err, artemis.ErrInvalidQuery) {
			writeJSONError(w, http.StatusBadRequest, "invalid agent")
			return
		}
	}
	if err != nil {
		h.logFailure(r, "agents", err)
		writeJSONError(w, http.StatusBadGateway, observabilityUnavailable)
		return
	}
	writeJSON(w, r, http.StatusOK, body)
}

func (h *ObservabilityHandler) issueStatus(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if h.issues == nil {
		writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
		return
	}
	if r.Method != http.MethodPut {
		writeMethodNotAllowed(w, "PUT, OPTIONS")
		return
	}
	if caller.role == "guest" && !caller.admin {
		writeJSONError(w, http.StatusForbidden, "Guests cannot triage issues")
		return
	}
	ws, ok := h.workspaceFor(w, r, caller)
	if !ok {
		return
	}
	var request struct {
		ID     string `json:"id"`
		Status string `json:"status"`
	}
	if err := json.NewDecoder(io.LimitReader(r.Body, 4<<10)).Decode(&request); err != nil {
		writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
		return
	}
	if err := h.issues.SetIssueState(r.Context(), ws, request.ID, request.Status, caller.username); err != nil {
		if errors.Is(err, artemis.ErrInvalidIssueStatus) {
			writeJSONError(w, http.StatusBadRequest, "invalid issue status")
			return
		}
		h.logFailure(r, "issue status", err)
		writeJSONError(w, http.StatusInternalServerError, "The issue status could not be saved")
		return
	}
	writeJSON(w, r, http.StatusOK, map[string]any{"id": request.ID, "status": request.Status})
}

func (h *ObservabilityHandler) sloTarget(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	store, ok := h.issues.(ObservabilitySLOTargets)
	if !ok {
		writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
		return
	}
	if r.Method != http.MethodPut && r.Method != http.MethodDelete {
		writeMethodNotAllowed(w, "PUT, DELETE, OPTIONS")
		return
	}
	if caller.role != "leader" && !caller.admin {
		writeJSONError(w, http.StatusForbidden, "Only leaders and administrators set SLO targets")
		return
	}
	ws, ok := h.workspaceFor(w, r, caller)
	if !ok {
		return
	}
	if r.Method == http.MethodDelete {
		service := r.URL.Query().Get("service")
		if err := store.DeleteSLOTarget(r.Context(), ws, service); err != nil {
			if errors.Is(err, artemis.ErrInvalidSLOTarget) {
				writeJSONError(w, http.StatusBadRequest, "invalid service")
				return
			}
			h.logFailure(r, "slo target", err)
			writeJSONError(w, http.StatusInternalServerError, "The SLO target could not be reset")
			return
		}
		writeJSON(w, r, http.StatusOK, map[string]any{"service": service, "custom": false})
		return
	}
	var target artemis.SLOTarget
	if err := json.NewDecoder(io.LimitReader(r.Body, 4<<10)).Decode(&target); err != nil {
		writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
		return
	}
	if err := store.SaveSLOTarget(r.Context(), ws, target, caller.username); err != nil {
		if errors.Is(err, artemis.ErrInvalidSLOTarget) {
			writeJSONError(w, http.StatusBadRequest, strings.TrimPrefix(err.Error(), "artemis: "))
			return
		}
		h.logFailure(r, "slo target", err)
		writeJSONError(w, http.StatusInternalServerError, "The SLO target could not be saved")
		return
	}
	target.Custom = true
	writeJSON(w, r, http.StatusOK, target)
}

func (h *ObservabilityHandler) securityState(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	store, ok := h.issues.(ObservabilityFindingStates)
	if !ok {
		writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
		return
	}
	if r.Method != http.MethodPut {
		writeMethodNotAllowed(w, "PUT, OPTIONS")
		return
	}
	if caller.role == "guest" && !caller.admin {
		writeJSONError(w, http.StatusForbidden, "Guests cannot triage findings")
		return
	}
	ws, ok := h.workspaceFor(w, r, caller)
	if !ok {
		return
	}
	var request struct {
		Key string `json:"key"`
		// Keys sets one decision on many findings at once.
		Keys      []string   `json:"keys"`
		Status    string     `json:"status"`
		Reason    string     `json:"reason"`
		ExpiresAt *time.Time `json:"expires_at"`
	}
	if err := json.NewDecoder(io.LimitReader(r.Body, 256<<10)).Decode(&request); err != nil {
		writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
		return
	}
	var err error
	if len(request.Keys) > 0 {
		bulk, ok := h.issues.(ObservabilityFindingDecisions)
		if !ok {
			writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
			return
		}
		err = bulk.SetFindingStates(r.Context(), ws, request.Keys, request.Status, request.Reason, request.ExpiresAt, caller.username)
	} else {
		err = store.SetFindingState(r.Context(), ws, request.Key, request.Status, request.Reason, request.ExpiresAt, caller.username)
	}
	if err != nil {
		if errors.Is(err, artemis.ErrInvalidFindingState) {
			writeJSONError(w, http.StatusBadRequest, "Choose a status; accepted risk needs a reason and an expiry within a year, a false positive a reason")
			return
		}
		h.logFailure(r, "security state", err)
		writeJSONError(w, http.StatusInternalServerError, "The decision could not be saved")
		return
	}
	writeJSON(w, r, http.StatusOK, map[string]any{"key": request.Key, "keys": len(request.Keys), "status": request.Status})
}

// WithPublicIntake names the public address mobile apps send to, read on each
// request (ARTEMIS_MOBILE_PUBLIC_URL); the mobile install guide shows it. Web
// RUM keeps its own address.
func (h *ObservabilityHandler) WithPublicIntake(read func() string) *ObservabilityHandler {
	h.intake = read
	return h
}

func (h *ObservabilityHandler) publicIntake() string {
	if h.intake != nil {
		if clean, ok := artemis.CleanIntakeURL(h.intake()); ok {
			return clean
		}
	}
	return artemis.DefaultPublicIntake
}

// ranCode reports whether a trace of the workspace has a span that ran the code.
func (h *ObservabilityHandler) ranCode(ctx context.Context, w artemis.Workspace, traceID string, code artemis.SourceRef) bool {
	if traceID == "" {
		return false
	}
	detail, err := h.metrics.TraceDetail(ctx, w, traceID)
	return err == nil && detail.Ran(code)
}

// traceIDParam normalises a trace id from the address (pasted traceparent,
// upper case, an id Tempo shortened) and leaves an empty one empty.
func traceIDParam(raw string) string {
	if strings.TrimSpace(raw) == "" {
		return ""
	}
	return artemis.NormalizeTraceID(raw)
}

// observabilityIssueSummaries is the optional reader of an issue's samples
// and stack without its counts (artemis.Service.IssueSummaryOf).
type observabilityIssueSummaries interface {
	IssueSummaryOf(ctx context.Context, w artemis.Workspace, r artemis.Range, ref artemis.IssueRef) (*artemis.IssueDetail, error)
}

// observabilityIssueTraffic is the optional reader of all requests to an
// issue's operation (artemis.Service.IssueTrafficOf).
type observabilityIssueTraffic interface {
	IssueTrafficOf(ctx context.Context, w artemis.Workspace, r artemis.Range, ref artemis.IssueRef) (*artemis.IssueTraffic, error)
}

// beforeParam reads a list page's cursor (RFC 3339, from an earlier page's
// "from"); empty is the first page.
func beforeParam(raw string) (time.Time, bool) {
	raw = strings.TrimSpace(raw)
	if raw == "" {
		return time.Time{}, true
	}
	t, err := time.Parse(time.RFC3339Nano, raw)
	return t, err == nil
}

// canWorkIncidents: anyone but a guest opens and works incidents; reading
// them follows the workspace grant like every other page.
func canWorkIncidents(caller observabilityCaller) bool { return caller.admin || caller.role != "guest" }

func (h *ObservabilityHandler) incident(w http.ResponseWriter, r *http.Request, caller observabilityCaller, sub string) {
	if h.incidents == nil {
		writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
		return
	}
	ws, ok := h.workspaceFor(w, r, caller)
	if !ok {
		return
	}
	canWork := canWorkIncidents(caller)
	if sub == "incidents" {
		if r.Method != http.MethodGet {
			writeMethodNotAllowed(w, "GET, OPTIONS")
			return
		}
		list, err := h.incidents.Incidents(r.Context(), ws)
		if err != nil {
			h.logFailure(r, "incidents", err)
			writeJSONError(w, http.StatusInternalServerError, "The incidents could not be read")
			return
		}
		writeJSON(w, r, http.StatusOK, map[string]any{"incidents": list, "can_edit": canWork})
		return
	}
	id, ok := requestID(w, r)
	if !ok {
		return
	}
	answer := func(in *artemis.Incident, err error, what string) {
		switch {
		case errors.Is(err, artemis.ErrIncidentNotFound):
			writeJSONError(w, http.StatusNotFound, "incident not found")
		case errors.Is(err, artemis.ErrInvalidIncident):
			writeJSONError(w, http.StatusBadRequest, "invalid incident")
		case err != nil:
			h.logFailure(r, what, err)
			writeJSONError(w, http.StatusInternalServerError, "The incident could not be saved")
		default:
			writeJSON(w, r, http.StatusOK, map[string]any{"incident": in, "can_edit": canWork})
		}
	}
	switch r.Method {
	case http.MethodGet:
		if id == 0 {
			writeJSONError(w, http.StatusBadRequest, "invalid id")
			return
		}
		in, err := h.incidents.IncidentByID(r.Context(), ws, id)
		if err != nil && !errors.Is(err, artemis.ErrIncidentNotFound) {
			h.logFailure(r, "incident", err)
			writeJSONError(w, http.StatusInternalServerError, "The incident could not be read")
			return
		}
		answer(in, err, "incident")
	case http.MethodPost, http.MethodPatch:
		if !canWork {
			writeJSONError(w, http.StatusForbidden, "Guests cannot open or change incidents")
			return
		}
		body := io.LimitReader(r.Body, 16<<10)
		if r.Method == http.MethodPost {
			var in artemis.Incident
			if err := json.NewDecoder(body).Decode(&in); err != nil {
				writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
				return
			}
			created, err := h.incidents.CreateIncident(r.Context(), ws, in, caller.username)
			answer(created, err, "incident open")
			return
		}
		if id == 0 {
			writeJSONError(w, http.StatusBadRequest, "invalid id")
			return
		}
		var ch artemis.IncidentChange
		if err := json.NewDecoder(body).Decode(&ch); err != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
			return
		}
		updated, err := h.incidents.UpdateIncident(r.Context(), ws, id, ch, caller.username)
		answer(updated, err, "incident change")
	default:
		writeMethodNotAllowed(w, "GET, POST, PATCH, OPTIONS")
	}
}
