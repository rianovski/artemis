import type { AxiosAdapter, AxiosResponse, InternalAxiosRequestConfig } from "axios";
import * as admin from "./admin";
import * as apm from "./apm";
import * as core from "./core";
import * as explore from "./explore";
import * as incidents from "./incidents";
import * as infra from "./infra";
import * as sec from "./security";
import * as tokens from "./tokens";

// The demo build (VITE_DEMO=1) answers the API itself, so the app can be shown
// with no server behind it: any username and password sign in, and every page
// reads a made-up shop running in one cluster. Changes answer 403.

const SIGNED_IN = "artemis-demo-signed-in";
type Params = URLSearchParams;
type Answer = { status: number; data: unknown };
const ok = (data: unknown): Answer => ({ status: 200, data });

/** GET /api/v1/observability/<key>: what each page reads. */
const OBSERVABILITY: Record<string, (p: Params) => unknown> = {
  workspaces: () => ({ workspaces: [{ ...core.WORKSPACE, namespaces: ["storefront", "orders", "catalog", "identity", "messaging"], pods: 27, services: core.SERVICES.length, hosts: 4, registered: true, reporting: true, project_id: 1, project_name: "Shop", kind: "agent", workspace_id: 1, workspace_slug: "demo", workspace_name: "Demo shop" }], ranges: core.RANGES, can_manage: true, can_siem: true }),
  // Home and APM
  health: core.health, overview: core.overview, service: core.serviceDetail, map: core.serviceMap, errors: core.errors, "error-samples": core.traces,
  traces: core.traces, trace: core.trace, spans: core.spans, "trace-flow": core.traceFlow, "trace-facets": () => core.facets("traces"), "trace-analytics": apm.traceAnalytics,
  deployments: core.deployments, slos: core.slos, "slo-budget": core.sloBudget, "service-insights": core.serviceInsights, "service-links": core.serviceLinks, "service-calls": apm.serviceCalls,
  endpoint: apm.endpoint, "endpoint-breakdown": apm.endpointBreakdown, issue: apm.issue, source: apm.source, "span-percentile": apm.spanPercentile,
  catalog: apm.catalog, scorecards: apm.scorecards, usm: apm.usm, profiling: apm.profiling, profile: apm.profile, watchdog: apm.watchdog, monitors: apm.monitors, "monitor-history": apm.monitorHistory,
  databases: apm.databases, "db-queries": apm.dbQueries, "db-query": apm.dbQuery, "db-instance": apm.dbInstance, "db-query-match": apm.dbQueryMatch, queues: apm.queues,
  // Infrastructure
  hosts: core.hosts, "host-detail": infra.hostDetail, processes: core.processes, workloads: core.workloads, pod: infra.podMetrics, "pod-detail": infra.podDetail,
  kubernetes: infra.kubernetes, network: infra.network, "network-flows": infra.networkFlows, dns: infra.dns, events: core.events,
  agents: infra.agents, agent: infra.agent, hub: infra.hub, "hub-settings": infra.hubSettings,
  // Logs, metrics, dashboards
  logs: core.logs, "log-facets": () => core.facets("logs"), "log-patterns": core.logPatterns, "log-analytics": apm.logAnalytics,
  "metrics-catalog": explore.metricsCatalog, "metrics-labels": explore.metricLabels, dashboards: explore.dashboards, dashboard: explore.dashboard,
  notebooks: explore.notebooks, notebook: explore.notebook, "saved-views": () => ({ views: [], can_create: false }),
  // User experience
  rum: explore.rum, "rum-explorer": explore.rumExplorer, mobile: explore.mobile, "mobile-counts": explore.mobileCounts, "mobile-facets": explore.mobileFacets,
  "mobile-summary": explore.mobileSummary, "mobile-issues": explore.mobileIssues, "mobile-issue": explore.mobileIssue, "mobile-vital": explore.mobileVital,
  "mobile-explorer": explore.mobileExplorer, "mobile-replay": explore.emptyReplay, "mobile-replay-data": explore.emptyReplay, "web-replay": explore.emptyReplay, "web-replay-data": explore.emptyReplay,
  synthetics: explore.synthetics,
  // Security and Azure
  security: sec.security, "security-workload": sec.securityWorkload, "security-programs": sec.securityPrograms, "security-priorities": sec.securityPriorities, "security-trend": sec.securityTrend,
  "security-overview": sec.securityOverview, "security-cluster": sec.securityCluster, "security-checks": sec.securityChecks, "security-check": sec.securityCheck,
  "security-decisions": sec.securityDecisions, vulnerability: sec.vulnerability, advisory: sec.advisory, image: sec.image,
  "siem-signals": sec.siemSignals, "siem-signal": sec.siemSignal, "siem-paths": sec.siemPaths, "siem-rules": sec.siemRules,
  azure: sec.azure, "azure-cost": sec.azureCost, "azure-resource": sec.azureResource, "azure-endpoints": sec.azureEndpoints, "azure-catalog": sec.azureCatalog, "azure-selection": sec.azureSelection,
  // Manage
  registry: admin.registry, "agent-clusters": admin.agentClusters, "agent-apm": admin.agentApm, "synthetic-checks": admin.syntheticChecks, "managed-databases": admin.managedDatabases,
  "enrollment-tokens": admin.enrollTokens, "notify-settings": admin.notifySettings, "notify-outbox": admin.notifyOutbox, "notify-channels": admin.notifyChannels, access: admin.grants,
};

/** Reads sent as POST: they change nothing. */
const POST_READS: Record<string, (p: Params, body: unknown) => unknown> = {
  "metrics-query": explore.metricQuery, "siem-rule-test": () => sec.siemRuleTest(),
};

function route(method: string, path: string, params: Params, body: unknown): Answer {
  const signedIn = sessionStorage.getItem(SIGNED_IN) === "1";
  if (path === "/auth/config") return ok({ password_login: true, sso: { enabled: false, name: "" } });
  if (path === "/auth/login" && method === "POST") {
    const name = (body as { username?: string } | null)?.username || "demo";
    sessionStorage.setItem(SIGNED_IN, "1");
    sessionStorage.setItem(`${SIGNED_IN}:name`, name);
    return ok({ ok: true });
  }
  if (path === "/auth/logout") { sessionStorage.removeItem(SIGNED_IN); return ok({ ok: true }); }
  if (!signedIn) return { status: 401, data: { error: "Sign in to continue" } };
  if (path === "/auth/me") {
    const name = sessionStorage.getItem(`${SIGNED_IN}:name`) || "demo";
    return ok({ user: { ...admin.USERS[0], username: name, full_name: name === "demo" ? admin.USERS[0].full_name : name } });
  }

  if (path === "/auth/tokens") return ok(method === "POST" ? tokens.createToken(body as never) : tokens.tokens());
  if (path.startsWith("/auth/tokens/") && method === "DELETE") return ok(tokens.revokeToken(Number(path.slice("/auth/tokens/".length))));

  const obs = path.startsWith("/v1/observability/") ? path.slice("/v1/observability/".length) : "";
  // Incidents can be opened and worked in the demo; the rest is read-only.
  if (obs === "incidents") return ok(incidents.incidents());
  if (obs === "incident") {
    const answer = method === "POST" ? incidents.openIncident(body as never) : method === "PATCH" ? incidents.changeIncident(params, body as never) : incidents.incident(params);
    return answer ? ok(answer) : { status: 404, data: { error: "incident not found" } };
  }
  if (method === "POST" && POST_READS[obs]) return ok(POST_READS[obs](params, body));
  if (method !== "GET") return { status: 403, data: { error: "Changes are turned off in the demo" } };
  if (OBSERVABILITY[obs]) return ok(OBSERVABILITY[obs](params));
  if (path === "/teams") return ok(admin.TEAMS);
  if (path === "/admin/users") return ok(admin.USERS);
  if (path.startsWith("/project-access")) return ok(admin.projectAccess(path));

  console.info(`[demo] not covered: ${method} ${path}`);
  return { status: 503, data: { error: "Not available in the demo" } };
}

export const demoAdapter: AxiosAdapter = async (config: InternalAxiosRequestConfig) => {
  const url = new URL(config.url ?? "/", "http://demo");
  const params = new URLSearchParams(url.search);
  for (const [k, v] of Object.entries((config.params ?? {}) as Record<string, unknown>)) if (v !== undefined) params.set(k, String(v));
  let body: unknown = config.data;
  if (typeof body === "string") { try { body = JSON.parse(body); } catch { /* keep the text */ } }
  const method = (config.method ?? "get").toUpperCase();
  // A short wait, so loading states and chart easing look as they do live.
  await new Promise((resolve) => setTimeout(resolve, 120 + Math.random() * 180));
  const answer = route(method, url.pathname, params, body);
  const response: AxiosResponse = { data: answer.data, status: answer.status, statusText: String(answer.status), headers: {}, config, request: {} };
  if (answer.status >= 400) {
    const error = Object.assign(new Error(`Request failed with status code ${answer.status}`), { isAxiosError: true, config, response });
    throw error;
  }
  return response;
};
