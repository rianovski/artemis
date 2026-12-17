import { Fragment, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import { Icon } from "../components/Icon.tsx";
import type { TeamDto } from "../api/roster.ts";
import {
  observabilityApi,
  type ObservabilityApi,
  type ObsHealthIssue,
  type ObsOverview,
  type ObsProcesses,
  type ObsServiceRow,
  type ObsWorkloads,
  type ObsWorkspace,
} from "../api/observability.ts";
import { EmptyState, Sparkline, Stat, TimeChart, bytes, errorState, stateTone, maxSeries, millicores, ms, pct, rps, seriesOf, sumSeries, usePageData, workspaceKey, LoadError } from "./observabilityShared.tsx";
import { DatabasesTab, QueuesTab, SyntheticsTab } from "./ObservabilityIntegrations.tsx";
import { ServiceMapTab } from "./ObservabilityServiceMap.tsx";
import { RumTab } from "./ObservabilityTelemetry.tsx";
import { ErrorTracking, LogExplorer, TraceExplorer } from "./ObservabilityExplorers.tsx";
import { TracePanel } from "./ObservabilityTrace.tsx";
import { SERVICE_TABS, ServiceWorkspace, type ServiceTab } from "./ObservabilityService.tsx";
import { DeploymentsTab, HostsTab, ProcessesTab, SloTab } from "./ObservabilityApm.tsx";
import { ProfilingTab } from "./ObservabilityProfiling.tsx";
import { AzureTab } from "./ObservabilityAzure.tsx";
import { MonitorsTab } from "./ObservabilityMonitors.tsx";
import { NetworkTab, SecurityTab } from "./ObservabilitySecurity.tsx";
import { CatalogTab, EventsTab, WatchdogTab } from "./ObservabilityOps.tsx";
import { ContainerMapTab, HostMapTab, KubernetesExplorer } from "./ObservabilityInfra.tsx";
import { MetricsExplorerTab, MetricsSummaryTab } from "./ObservabilityExplore.tsx";
import { DashboardsTab } from "./ObservabilityDashboards.tsx";
import { RumExplorerTab } from "./ObservabilityExperience.tsx";
import { MobileTab } from "./ObservabilityMobile.tsx";
import { QueryMetricsTab } from "./ObservabilityDbm.tsx";
import { ObservabilityIncident, type ObservedIncident } from "./ObservabilityIncident.tsx";
import type { ConsoleIncidentApi } from "../api/consoleIncidents.ts";
import type { SessionUser } from "../session/storage.ts";
import { EndpointPage, NotebooksTab, ScorecardsTab, UniversalServicesTab, investigationSeed, type NotebookSeed } from "./ObservabilityInvestigate.tsx";
import { urlParams, writeUrl } from "./observabilityUrl.ts";
import { groupOf, groupWorkspaces, projectLabel, setupViewFor } from "../domain/observabilityWorkspaces.ts";
import { SignalsTab } from "./ObservabilitySiem.tsx";
import { DetectionRulesTab } from "./ObservabilitySiemRules.tsx";
import { ObsCanManage, SetupPointer } from "./ObservabilitySetupGuide.tsx";
import { HomeTab } from "./ObservabilityHome.tsx";
import { EntityLink, ObsNavContext, useObsNav } from "./observabilityEntity.tsx";
import { EntityPanels } from "./ObservabilityEntityPanels.tsx";
import { opensFullPage } from "../domain/observabilityServicePage.ts";
import { panelsFromParam, panelsToParam, pushPanel, type ObsEntity, type PanelEntity } from "../domain/observabilityEntity.ts";
import { GlobalSearch, InfoTip, ObsTimeContext, Segmented, Tabs, TimePicker, type SearchItem } from "./observabilityKit.tsx";
import { LiveBadge, ObsLiveContext, useChangeHighlight, useLiveInterval, useLiveRefresh } from "./observabilityLive.tsx";
import { absoluteRange, isAbsolute, rangeBounds } from "../domain/observabilityQuery.ts";
import { setupLink } from "../domain/observabilitySetupCatalog.ts";
import { groupsForWorkspace, isViewShown, isViewVisible, onlyViewsFor, startView, startViewFor, visibleGroups } from "../domain/observabilityVisibility.ts";
import { handleObservabilityViews, publishObservabilityMenu } from "../domain/observabilityMenu.ts";
import { ALL_TABS, HIDDEN_VIEWS, SEARCH_NAMES, SUB_TABS, TAB_GROUPS, groupOfView, issueBadges, navTab, viewDirection, viewIssueBadges, type NavGroup, type Tab } from "../domain/observabilityNav.ts";
import "../styles/observability.css";
import { rangeText } from "../domain/observabilityQuery.ts";
import { KIND_FILTERS, countByKind, filterByKind, headline, kindOf, parseKindFilter, type KindFilter } from "../domain/observabilityServiceKinds.ts";
import { useUrlFilter } from "./observabilityUrl.ts";
import { imageShort, imageTech, podTech, techCounts } from "../domain/imageTech.ts";
import { TechLogo } from "./infraBrand.tsx";
import { LanguageMark, TechMark } from "./techBrand.tsx";
import { sharedPrefix } from "../domain/sharedPrefix.ts";
import { normalizeTraceId } from "../domain/observabilityStitch.ts";
import { serviceTracers, type ProcessTracer } from "../domain/processList.ts";
import { useTableTools } from "./tableTools.ts";
import { rememberList, WARM_AFTER_MS, warmPreview } from "./servicePrefetch.ts";
import { SERVICE_HEALTH, environmentsOf, healthCounts, healthOf, nextSort, shapeServices, type ServiceHealth, type ServiceListFilter, type ServiceSort } from "../domain/observabilityServiceList.ts";
import { Paged } from "../components/Pager.tsx";

/** Views whose address filter is named differently from the view. */
const FILTER_KEYS: Record<string, string> = { explorer: "metrics", "rum-explorer": "rum" };

// The navigation rail's mark for each group.

// Views offered to administrators only, without the application picker (none
// since Azure became per workspace on 2026-12-16).
const ADMIN_TABS = new Set<Tab>([]);
/** Views that show nothing bound to a time range or workspace. */
const TIMELESS_VIEWS = new Set<Tab>(["instrument"]);
// Signals need the opt-in observability:siem permission (SIEM phase S0).
const groupsFor = (isAdmin: boolean, canSiem = isAdmin, visible?: ReadonlySet<string>): NavGroup[] => visibleGroups(TAB_GROUPS, visible)
  .map((g) => ({ ...g, tabs: g.tabs.filter(([id]) => (isAdmin || !ADMIN_TABS.has(id)) && (canSiem || (id !== "siem" && id !== "siem-rules"))) }))
  .filter((g) => g.tabs.length > 0);

const MOVED_VIEWS: Record<string, { view: Tab; filter: Record<string, string> }> = {
  patterns: { view: "logs", filter: { viz: "patterns" } },
  "log-analytics": { view: "logs", filter: { viz: "timeseries" } },
  "trace-analytics": { view: "traces", filter: { viz: "timeseries" } },
};

const VIEW_ALIASES: Record<string, Tab> = {
  slo: "slos", trace: "traces", error: "errors", "error-inbox": "errors", issues: "errors",
  services: "overview", "service-directory": "overview", apm: "overview", topology: "map", "service-map": "map",
  dbm: "databases", database: "databases", "query-metrics": "db-queries", web: "rum", "web-apps": "rum",
  "rum-explorer-web": "rum-explorer", deployment: "deployments", host: "hosts", log: "logs", monitor: "monitors",
};

/** Where the address says to start: the link someone shared, or a reload. */
function readNavigation(visible?: ReadonlySet<string>) {
  const params = urlParams();
  let view = params.get("view") ?? "";
  // Agents and Hub live on the Manage page, not in Monitoring.
  if (view === "agents" || view === "hub") view = "";
  // A hand-typed or singular name ("slo", "trace", "dbm") opened Home without
  // a word: it opens the page it names.
  if (!ALL_TABS.has(view) && VIEW_ALIASES[view]) {
    view = VIEW_ALIASES[view];
    writeUrl({ view });
  }
  // Pages that became explorer tabs in phase 11.0 (as in Datadog): an old
  // link opens the explorer on the matching visualisation.
  const moved = MOVED_VIEWS[view];
  if (moved) {
    view = moved.view;
    if (!params.has(`f.${moved.view}`)) writeUrl({ view: moved.view, [`f.${moved.view}`]: JSON.stringify(moved.filter) });
    else writeUrl({ view: moved.view });
  }
  const id = Number(params.get("notebook"));
  return {
    ws: params.get("ws") ?? "",
    range: params.get("range") ?? "1h",
    // Home is where a workspace opens (phase 14.0). A link from before it
    // that names a service and no view still opens over Software Catalog.
    tab: (ALL_TABS.has(view) && isViewVisible(view, visible) ? view : params.get("service") ? "overview" : startView(visible)) as Tab,
    service: params.get("service") || null,
    endpoint: params.get("endpoint") || null,
    trace: params.get("trace") || null,
    notebook: Number.isInteger(id) && id > 0 ? id : null,
    panels: panelsFromParam(params.get("panel")),
    serviceTab: (SERVICE_TABS.some(([t]) => t === params.get("stab")) ? params.get("stab") : "summary") as ServiceTab,
  };
}

/** Views that read a fixed window whatever range is chosen, and that window. */
const FIXED_WINDOW: Partial<Record<Tab, string>> = { scorecards: "Past 24 hours" };

export function ObservabilityView({ showToast, isAdmin, teams, api = observabilityApi, user, incidentApi, visible }: { showToast: (message: string) => void; isAdmin: boolean; teams: ReadonlyArray<TeamDto>; api?: ObservabilityApi; user?: SessionUser | null; incidentApi?: ConsoleIncidentApi;
  /** Menu groups to show; every group when absent. */
  visible?: ReadonlySet<string> }) {
  const initial = useMemo(() => readNavigation(visible), [visible]);
  const [list, setList] = useState<ObsWorkspace[] | null>(null);
  const [canSiem, setCanSiem] = useState(isAdmin);
  const [selected, setSelected] = useState(initial.ws);
  const [range, setRange] = useState(initial.range);
  // Where Live returns after a paused or zoomed range.
  const [lastPreset, setLastPreset] = useState(isAbsolute(initial.range) ? "1h" : initial.range);
  const changeRange = useCallback((next: string) => { setRange(next); if (!isAbsolute(next)) setLastPreset(next); }, []);
  const timeContext = useMemo(() => ({ range, setRange: changeRange }), [range, changeRange]);
  const [tab, setTab] = useState<Tab>(initial.tab);
  const [service, setService] = useState<string | null>(initial.service);
  const [endpoint, setEndpoint] = useState<string | null>(initial.endpoint);
  const [serviceTab, setServiceTab] = useState<ServiceTab>(initial.serviceTab);
  // A trace opens over whatever tab or service it was reached from; Back returns there.
  const [trace, setTrace] = useState<string | null>(initial.trace);
  const [panels, setPanels] = useState<PanelEntity[]>(initial.panels);
  const [notebookId, setNotebookId] = useState<number | null>(initial.notebook);
  const [seed, setSeed] = useState<NotebookSeed | null>(null);
  const [copied, setCopied] = useState(false);
  const [error, setError] = useState("");
  // A range that follows the current time re-reads on a short beat; a frozen one stays still.
  const [liveMs, setLiveMs] = useLiveInterval();
  const { tick, refreshNow: refresh, tracker, status: liveStatus } = useLiveRefresh(liveMs, !isAbsolute(range));
  const root = useRef<HTMLElement>(null);
  useTableTools(root);
  useChangeHighlight(root);
  // Sticky children stick under the page header, whose height changes as it wraps.
  const topbar = useRef<HTMLElement>(null);
  useEffect(() => {
    const head = topbar.current, page = root.current;
    if (!head || !page || typeof ResizeObserver === "undefined") return;
    const set = () => page.style.setProperty("--topbar-h", `${Math.round(head.getBoundingClientRect().height)}px`);
    set();
    const watch = new ResizeObserver(set);
    watch.observe(head);
    return () => watch.disconnect();
  }, []);
  const [incident, setIncident] = useState<ObservedIncident | null>(null);
  const permissions = user?.menu_permissions as Record<string, boolean> | undefined;
  const canCreateIncident = Boolean(incidentApi && (isAdmin || (["staff", "leader"].includes(user?.role ?? "") && permissions?.["console:incident-management"] === true)));
  // Guests read notebooks but do not start one.
  const canInvestigate = isAdmin || user?.role !== "guest";

  // The list changes when an administrator edits it, not with the data: it
  // is re-read on every sixth beat, not on each one.
  const listBeat = Math.floor(tick / 6);
  useEffect(() => {
    let alive = true;
    api.workspaces().then((data) => {
      if (!alive) return;
      setList(data.mobile_intake ? data.workspaces.map((w) => ({ ...w, mobile_intake: data.mobile_intake })) : data.workspaces);
      setCanSiem(isAdmin || data.can_siem === true);
      setSelected((current) => current && data.workspaces.some((w) => workspaceKey(w) === current) ? current : data.workspaces[0] ? workspaceKey(data.workspaces[0]) : "");
      setError("");
    }).catch((err: Error) => { if (alive) { setError(err.message); setList([]); } });
    return () => { alive = false; };
  }, [api, listBeat]);

  // Opening or leaving a service is a new page: start it at the top.
  useEffect(() => { window.scrollTo({ top: 0 }); }, [service, endpoint, trace, notebookId]);

  // The address follows the page. Moving to another view, service, endpoint,
  // trace or notebook is a history entry, so Back returns; workspace and range
  // only replace the current one. A change that came from Back/Forward is
  // not written again.
  const fromHistory = useRef(true);
  // Closing a panel replaces the entry, so Back after a close does not reopen it.
  const closing = useRef(false);
  const openedPanel = useRef(false);
  const lastTab = useRef(tab);
  const pendingFilter = useRef<{ view: string; filter: string } | null>(null);
  // A drill-down into the view already open remounts it, so it reads the new filter from the address.
  const [drill, setDrill] = useState(0);
  useEffect(() => {
    const push = !fromHistory.current && !closing.current;
    fromHistory.current = false;
    closing.current = false;
    const tabChanged = lastTab.current !== tab;
    lastTab.current = tab;
    const panel = panelsToParam(panels);
    writeUrl({ view: tab === "home" ? null : tab, service, stab: service && serviceTab !== "summary" ? serviceTab : null, endpoint, trace, notebook: notebookId ? String(notebookId) : null, panel }, { push, clearFilters: push && tabChanged });
    // A drill-down (nav.view with a filter) keeps its filter in the address.
    if (pendingFilter.current && pendingFilter.current.view === tab) writeUrl({ [`f.${FILTER_KEYS[tab] ?? tab}`]: pendingFilter.current.filter });
    pendingFilter.current = null;
    // An entry a panel click pushed is marked, so closing that panel steps back instead.
    if (push && openedPanel.current && panel) window.history.replaceState({ ...window.history.state, obsPanel: panel }, "");
    openedPanel.current = false;
  }, [tab, service, serviceTab, endpoint, trace, notebookId, panels]);
  useEffect(() => { if (selected) writeUrl({ ws: selected, range: range === "1h" ? null : range }); }, [selected, range]);
  useEffect(() => {
    const follow = () => {
      const next = readNavigation();
      fromHistory.current = true;
      setTab(next.tab); setService(next.service); setServiceTab(next.serviceTab); setEndpoint(next.endpoint); setTrace(next.trace); setNotebookId(next.notebook); setPanels(next.panels);
      if (next.ws) setSelected(next.ws);
      setRange(next.range);
    };
    window.addEventListener("popstate", follow);
    return () => window.removeEventListener("popstate", follow);
  }, []);
  const copyLink = () => {
    void navigator.clipboard?.writeText(window.location.href).then(() => { setCopied(true); window.setTimeout(() => setCopied(false), 2000); }, () => showToast("The link could not be copied; copy it from the address bar."));
  };
  // An Azure application's services are App Services: they open in its Azure page.
  const azureApp = useRef(false);
  const openAzure = (name: string) => { setTab("azure"); setService(null); setEndpoint(null); setPanels([]); writeUrl({ view: "azure", resource: name }); };
  const openService = useCallback((name: string | null) => {
    if (name && azureApp.current) { openAzure(name); return; }
    setService(name); setServiceTab("summary"); setEndpoint(null);
  }, []);
  // Every EntityLink lands here: pages navigate, the rest stack as panels.
  const openEntity = useCallback((e: ObsEntity) => {
    if (e.kind === "trace") { setTrace(e.id); return; }
    if (azureApp.current && (e.kind === "service" || e.kind === "service-preview")) { openAzure(e.name); return; }
    if (e.kind === "service" || e.kind === "endpoint") {
      setPanels([]); setTrace(null);
      setService(e.kind === "service" ? e.name : e.service); setServiceTab("summary"); setEndpoint(e.kind === "endpoint" ? e.name : null);
      return;
    }
    openedPanel.current = true;
    setPanels((stack) => pushPanel(stack, e));
  }, []);
  const closePanel = (i: number) => {
    const marked = (window.history.state as { obsPanel?: string } | null)?.obsPanel;
    if (i === panels.length - 1 && marked && marked === panelsToParam(panels)) { window.history.back(); return; }
    closing.current = true;
    setPanels((stack) => stack.filter((_, n) => n !== i));
  };
  const investigate = (incidentSeed: ObservedIncident) => {
    setSeed(investigationSeed(incidentSeed.service, incidentSeed.title, incidentSeed.detail));
    setNotebookId(null); setService(null); setEndpoint(null); setTrace(null); setTab("notebooks");
  };
  const clearSeed = useCallback(() => setSeed(null), []);
  const [metricSeed, setMetricSeed] = useState<string | null>(null);
  const [azureKind, setAzureKind] = useState<string | undefined>(undefined);
  const clearMetricSeed = useCallback(() => setMetricSeed(null), []);

  const workspace = list?.find((w) => workspaceKey(w) === selected) ?? null;
  azureApp.current = workspace?.kind === "azure";
  const groups = useMemo(() => groupWorkspaces(list ?? []), [list]);
  const currentGroup = groupOf(groups, selected);
  const chooseProject = (key: string) => {
    writeUrl({}, { clearFilters: true }); setSelected(key); setService(null); setEndpoint(null); setTrace(null); setNotebookId(null); setIncident(null); setPanels([]);
    // A project that has sent nothing yet opens where its setup guide is.
    const next = list?.find((w) => workspaceKey(w) === key);
    const setup = next?.reporting === false ? setupViewFor(next.kind) : null;
    if (setup) setTab(setup);
  };
  // A kind of project can be limited to some views (a mobile project: Mobile Apps only).
  const limited = useMemo(() => Boolean(onlyViewsFor(workspace)), [workspace]);
  // The caller's own limits (administrator views, Signals) hold in a limited workspace too.
  const navGroups = useMemo(() => limited ? groupsForWorkspace(groupsFor(isAdmin, canSiem, visible), visible, workspace) : groupsFor(isAdmin, canSiem, visible), [isAdmin, canSiem, visible, workspace, limited]);
  const categories = useMemo(() => limited ? navGroups.map((g) => ({ label: g.label, view: g.tabs[0][0] })) : undefined, [limited, navGroups]);
  // Opened on a view this workspace does not show (an old link, or a switch from another project): go to its start.
  useEffect(() => {
    if (!workspace || isViewShown(tab, visible, workspace)) return;
    const start = startViewFor(visible, workspace);
    setTab(start); setService(null); setEndpoint(null); setTrace(null); setPanels([]);
    writeUrl({ view: start === "home" ? undefined : start });
  }, [workspace, tab, visible]);
  // A page with nothing bound to time (a guide) shows no scope, range or live controls.
  const timeless = TIMELESS_VIEWS.has(tab) && !service;
  const [healthIssues, setHealthIssues] = useState<ObsHealthIssue[] | null>(null);
  const healthKey = `${selected}|${range}`;
  const healthFor = useRef(healthKey);
  useEffect(() => {
    const w = list?.find((x) => workspaceKey(x) === selected);
    if (!w) return;
    let alive = true;
    if (healthFor.current !== healthKey) { healthFor.current = healthKey; setHealthIssues(null); }
    api.health(w.cluster, w.project, range).then((data) => { if (alive) setHealthIssues(data.issues); }).catch(() => { if (alive) setHealthIssues(null); });
    return () => { alive = false; };
  }, [api, list, selected, range, tick, healthKey]);
  const badges = useMemo(() => issueBadges(navGroups, healthIssues), [navGroups, healthIssues]);
  // The same issues per view: the open group's tabs say which view holds them (Infrastructure's are often Kubernetes, not Hosts).
  const viewBadges = useMemo(() => viewIssueBadges(healthIssues), [healthIssues]);
  const group = groupOfView(TAB_GROUPS, tab);
  // The app sidebar lists the categories (and their badges); this page shows the open category's views.
  const viewGroup = groupOfView(navGroups, tab);
  // Which way the last change of view went, for the panel's entrance.
  const shownTab = useRef(tab);
  const tabMove = useRef<-1 | 0 | 1>(0);
  if (shownTab.current !== tab) { tabMove.current = viewDirection(navGroups, shownTab.current, tab); shownTab.current = tab; }
  useEffect(() => { publishObservabilityMenu({ group: group?.label ?? null, badges, categories, views: viewGroup?.tabs, current: navTab(tab) }); }, [group, badges, categories, viewGroup, tab]);
  useEffect(() => () => publishObservabilityMenu(null), []);
  // A sub-view (Readiness under Service Directory) is named, not its parent's title alone.
  const subLabel = navTab(tab) !== tab ? SUB_TABS[navTab(tab)]?.find(([id]) => id === tab)?.[1] : undefined;
  const parentLabel = group?.tabs.find(([id]) => id === navTab(tab))?.[1];
  const viewTitle = HIDDEN_VIEWS[tab]?.label ?? (subLabel && parentLabel ? `${parentLabel}: ${subLabel}` : parentLabel) ?? "Access";
  const selectTab = (next: Tab) => {
    // A link into a group that is not switched on here says so instead of opening an empty page.
    if (!isViewShown(next, visible, workspace)) { showToast(isViewVisible(next, visible) ? "This application has no data for that view." : "That view is not available here yet."); return; }
    setTab(next); setService(null); setEndpoint(null); setTrace(null); setNotebookId(null); setIncident(null); setPanels([]);};
  const selectTabRef = useRef(selectTab);
  selectTabRef.current = selectTab;
  useEffect(() => handleObservabilityViews((next) => selectTabRef.current(next)), []);
  const teamNames = useMemo(() => new Map(teams.map((t) => [t.id, t.name])), [teams]);
  const nav = useMemo(() => ({ open: openEntity, view: (id: string, filter?: object) => {
    if (id === "agents" || id === "hub") { showToast("Agents and the hub are on the Manage page."); return; }
    if (filter) {
      // Written before the switch so the view reads it as it mounts, and kept
      // after the switch clears the previous view's filters.
      const encoded = JSON.stringify(filter);
      const key = FILTER_KEYS[id] ?? id;
      writeUrl({ [`f.${key}`]: encoded });
      pendingFilter.current = { view: id, filter: encoded };
      setDrill((n) => n + 1);
    }
    selectTabRef.current(id as Tab);
  } }), [openEntity]);

  const searchCache = useRef<{ key: string; items: Promise<SearchItem[]> } | null>(null);
  const searchLoad = useCallback(async (text: string): Promise<SearchItem[]> => {
    const itemLabel = (item: Tab) => TAB_GROUPS.flatMap((g) => g.tabs).find(([id]) => id === item)?.[1] ?? item;
    const views: SearchItem[] = [...navGroups.flatMap((g) => g.tabs.map(([id, label]) => ({ group: "View", label, detail: g.label, go: () => selectTab(id) }))),
      ...navGroups.flatMap((g) => g.tabs.flatMap(([item]) => (SUB_TABS[item] ?? []).slice(1).map(([id, label]) => ({ group: "View", label: SEARCH_NAMES[id] ?? label, detail: itemLabel(item), go: () => selectTab(id) })))),
      ...Object.entries(HIDDEN_VIEWS).filter(([id]) => isViewShown(id, visible, workspace)).map(([id, v]) => ({ group: "View", label: v!.label, detail: v!.group, go: () => selectTab(id as Tab) }))];
    if (workspace && (!searchCache.current || searchCache.current.key !== selected)) {
      const w = workspace;
      const open = (s: string) => { setTab("overview"); setService(s); setEndpoint(null); setTrace(null); };
      searchCache.current = { key: selected, items: Promise.allSettled([
        api.overview(w.cluster, w.project, "1h"), api.workloads(w.cluster, w.project, "1h"), api.hosts(w.cluster, w.project, "1h"),
        api.dashboards(w.cluster, w.project), api.notebooks(w.cluster, w.project),
      ]).then(([overview, workloads, hosts, dashboards, notebooks]) => [
        ...(overview.status === "fulfilled" ? overview.value.services.map((x) => ({ group: "Service", label: x.name, detail: [x.namespace, x.environment].filter(Boolean).join(" · "), go: () => open(x.name) })) : []),
        ...(workloads.status === "fulfilled" ? workloads.value.pods.map((p) => ({ group: "Pod", label: p.pod, detail: p.namespace, go: () => openEntity({ kind: "pod", namespace: p.namespace, name: p.pod }) })) : []),
        ...(hosts.status === "fulfilled" ? hosts.value.hosts.map((h) => ({ group: "Host", label: h.node, go: () => openEntity({ kind: "node", name: h.node }) })) : []),
        ...(dashboards.status === "fulfilled" ? dashboards.value.dashboards.map((d) => ({ group: "Dashboard", label: d.name, go: () => selectTab("dashboards") })) : []),
        ...(notebooks.status === "fulfilled" ? notebooks.value.notebooks.map((n) => ({ group: "Notebook", label: n.title, go: () => { selectTab("notebooks"); setNotebookId(n.id); } })) : []),
      ]) };
    }
    const apps: SearchItem[] = (list ?? []).filter((w) => workspaceKey(w) !== selected).map((w) => ({ group: "Application", label: projectLabel(w), detail: groupOf(groups, workspaceKey(w))?.name, go: () => chooseProject(workspaceKey(w)) }));
    const all = [...views, ...apps, ...(searchCache.current ? await searchCache.current.items : [])];
    const needle = text.trim().toLowerCase();
    const asTrace = normalizeTraceId(text);
    const traceId = asTrace ? [{ group: "Trace", label: asTrace, detail: "open trace", go: () => setTrace(asTrace) }] : [];
    // Nothing typed: a few other applications to jump to, then this one's services, pods and hosts.
    if (!needle) return [...apps.slice(0, 6), ...all.filter((item) => item.group !== "View" && item.group !== "Application")].slice(0, 30);
    return [...traceId, ...all.filter((item) => item.label.toLowerCase().includes(needle) || (item.detail ?? "").toLowerCase().includes(needle))].slice(0, 40);
  }, [api, workspace, selected, navGroups, openEntity, list, groups]);

  return <ObsCanManage.Provider value={isAdmin}><ObsNavContext.Provider value={nav}><ObsTimeContext.Provider value={timeContext}><ObsLiveContext.Provider value={tracker}><section ref={root} className="panel aira-native observability" aria-labelledby="observability-title">
    <div className="obs-layout">
    <div className="obs-content">
    <header className="obs-topbar" ref={topbar}>
      <div className="obs-content-heading">
        <div>
          {/* The breadcrumb is the way back: the view, then the service an endpoint belongs to. */}
          <p className="obs-breadcrumb">Observability <span aria-hidden="true">/</span> {group?.label ?? "Administration"}{service && <><span aria-hidden="true">/</span> <button type="button" className="obs-crumb" onClick={() => setService(null)}>{viewTitle}</button></>}
            {endpoint && service && <><span aria-hidden="true">/</span> <button type="button" className="obs-crumb" onClick={() => setEndpoint(null)}>{service}</button></>}</p>
          <h1 id="observability-title" tabIndex={-1}>{endpoint ?? service ?? viewTitle}</h1>
        </div>
        <div className="obs-heading-actions">
          <GlobalSearch load={searchLoad} />
          <button className="btn btn-secondary obs-icon-btn" type="button" onClick={copyLink} title="Copy a link to this view" aria-label={copied ? "Link copied" : "Copy link"}><Icon name={copied ? "check" : "link"} /></button>
        </div>
      </div>
      {viewGroup && viewGroup.tabs.length > 1 && <div className="obs-group-views"><Tabs value={navTab(tab)} onChange={selectTab} label={`${viewGroup.label} views`} tabs={viewGroup.tabs} issues={viewBadges} /></div>}
      {!timeless && <div className="obs-controls">
        {/* While the list loads the pickers hold their place, so the page does not jump when they arrive. */}
        {list === null && !ADMIN_TABS.has(tab) && <div className="obs-scope" aria-busy="true">
          <label className="obs-select obs-workspace obs-project"><span><Icon name="nodes" />Application</span><select aria-label="Application" disabled><option>Loading…</option></select></label>
        </div>}
        {/* One picker: every application, grouped by its workspace, so any of them is one choice away.
            The caption names the open application's workspace. */}
        {list && list.length > 0 && !ADMIN_TABS.has(tab) && <div className="obs-scope">
          <label className="obs-select obs-workspace obs-project" title={groups.length > 1 && currentGroup ? `Workspace ${currentGroup.name}` : undefined}>
            <span><Icon name="nodes" /><span className="obs-scope-caption">{groups.length > 1 && currentGroup ? currentGroup.name : "Application"}</span></span>
            <select aria-label={groups.length > 1 && currentGroup ? `Application, in workspace ${currentGroup.name}` : "Application"} value={selected} onChange={(event) => chooseProject(event.target.value)}>
              {groups.length > 1
                ? groups.map((g) => <optgroup key={g.key} label={g.name}>{g.projects.map(projectOption)}</optgroup>)
                : (currentGroup?.projects ?? []).map(projectOption)}
            </select>
          </label>
        </div>}
        <div className="obs-when">
          {/* Scorecards score a fixed window: a range picker there was a control that did nothing. */}
          {FIXED_WINDOW[tab] ? <span className="obs-chip" title="This view does not follow the time range">{FIXED_WINDOW[tab]}</span>
            : <TimePicker value={range} onChange={changeRange} lastPreset={lastPreset} liveToggle={false} />}
          <LiveBadge status={liveStatus} onRefresh={refresh} onInterval={setLiveMs} onToggle={() => {
            if (isAbsolute(range)) changeRange(lastPreset);
            else { const b = rangeBounds(range); if (b) changeRange(absoluteRange(b.from, b.to)); }
          }} />
        </div>
      </div>}
    </header>
    {error && <LoadError message={error} />}
    {workspace?.registered && workspace.reporting === false && workspace.kind !== "azure" && !ADMIN_TABS.has(tab) && <div className="notice obs-project-waiting" role="status">
      <strong>{projectLabel(workspace)} has not sent data yet.</strong>{" "}
      {workspace.kind === "agent" && workspace.platform
        ? <>Run the install line on each {workspace.platform === "windows" ? "Windows Server (PowerShell as administrator)" : "VM (as root)"}: {isAdmin
          ? <a className="obs-link" href={setupLink("hosts", workspace)}>Setup › VMs and Windows Servers</a> : "an administrator gets it from Manage Observability › Workspaces › Install line"}. Each one shows within a minute.</>
        : workspace.kind === "agent"
        ? <>Install the agent on cluster <code>{workspace.cluster}</code> from Manage Observability › Workspaces{workspace.project !== workspace.cluster ? <>, and label its pods <code>artemis.example.com/project: {workspace.project}</code></> : null}.</>
        : <>Follow the setup guide on the {workspace.kind === "mobile" ? "Mobile" : "RUM"} page. Data shows here within minutes of the first release.{setupViewFor(workspace.kind) !== tab && <> <button type="button" className="btn btn-secondary obs-btn-sm" onClick={() => setTab(setupViewFor(workspace.kind)!)}>Open setup guide</button></>}</>}
    </div>}
    {list === null ? <Skeleton lines={6} /> : list.length === 0 && !error
      ? <div className="notice">{isAdmin ? "No application yet. Create a workspace and add a cluster, mobile app or web app to it in Manage Observability › Workspaces." : "No application is assigned to you yet. Ask an administrator to give you or your team access to an application."}</div>
      : workspace && (service && endpoint
        ? <EndpointPage api={api} workspace={workspace} service={service} endpoint={endpoint} range={range} tick={tick} onTrace={setTrace} />
        : service
        ? <ServiceWorkspace api={api} workspace={workspace} service={service} range={range} tick={tick} tab={serviceTab} onTab={setServiceTab}
          onOpen={openService} onTrace={setTrace} onEndpoint={setEndpoint} onCatalog={() => selectTab("catalog")} teams={teamNames} />
        : <Fragment key={`${selected}/${drill}`}>
          {SUB_TABS[navTab(tab)] && <Tabs value={tab} onChange={selectTab} label={group?.tabs.find(([id]) => id === navTab(tab))?.[1] ?? "Views"} tabs={SUB_TABS[navTab(tab)]!.filter(([id]) => isViewShown(id, visible, workspace))} />}
          {/* A view arrives instead of appearing: from the right when it is further
              along the tab row, from the left when it is back, rising in place from
              another group. Keyed by view, so each opening plays once. */}
          <div key={tab} className="obs-tab-panel" data-enter={tabMove.current > 0 ? "next" : tabMove.current < 0 ? "back" : "rise"}>
            {tab === "home" && <HomeTab api={api} workspace={workspace} range={range} tick={tick} onIncident={canCreateIncident ? setIncident : undefined} onInvestigate={canInvestigate ? investigate : undefined} />}
            {tab === "overview" && <OverviewTab api={api} workspace={workspace} range={range} tick={tick} onOpen={openService} onTab={selectTab} />}
            {tab === "map" && <ServiceMapTab api={api} workspace={workspace} range={range} tick={tick} onOpen={openService} />}
            {tab === "instrument" && <div className="obs-page"><SetupPointer item="apm-sdk" workspace={workspace} label="Open Add Tracing in Setup"><span className="muted">Add Tracing moved to Manage Observability › Setup › Tracing by hand, with every other way to send data.</span></SetupPointer></div>}
            {tab === "usm" && <UniversalServicesTab api={api} workspace={workspace} range={range} tick={tick} onOpen={openService} />}
            {tab === "scorecards" && <ScorecardsTab api={api} workspace={workspace} tick={tick} onOpen={openService} onCatalog={() => selectTab("catalog")} />}
            {tab === "notebooks" && <NotebooksTab api={api} workspace={workspace} range={range} tick={tick} showToast={showToast} onTrace={setTrace} seed={seed} onSeedUsed={clearSeed} openId={notebookId} onOpenId={setNotebookId} />}
            {tab === "logs" && <LogExplorer api={api} workspace={workspace} range={range} tick={tick} onTrace={setTrace} />}
            {tab === "traces" && <TraceExplorer api={api} workspace={workspace} range={range} tick={tick} onTrace={setTrace} />}
            {tab === "rum" && <RumTab api={api} workspace={workspace} range={range} tick={tick} onTrace={setTrace} onExplorer={() => selectTab("rum-explorer")} />}
            {tab === "mobile" && <MobileTab api={api} workspace={workspace} range={range} tick={tick} onTrace={setTrace} onIncident={canCreateIncident ? setIncident : undefined} onInvestigate={canInvestigate ? investigate : undefined} />}
            {tab === "rum-explorer" && <RumExplorerTab api={api} workspace={workspace} range={range} tick={tick} onTrace={setTrace} />}
            {tab === "workloads" && <WorkloadsTab api={api} workspace={workspace} range={range} tick={tick} />}
            {tab === "errors" && <ErrorTracking api={api} workspace={workspace} range={range} tick={tick} onTrace={setTrace} onIncident={canCreateIncident ? setIncident : undefined} onInvestigate={canInvestigate ? investigate : undefined} />}
            {tab === "profiling" && <ProfilingTab api={api} workspace={workspace} range={range} tick={tick} />}
            {tab === "deployments" && <DeploymentsTab api={api} workspace={workspace} range={range} tick={tick} />}
            {tab === "slos" && <SloTab api={api} workspace={workspace} range={range} tick={tick} />}
            {tab === "hosts" && <HostsTab api={api} workspace={workspace} range={range} tick={tick} />}
            {tab === "processes" && <ProcessesTab api={api} workspace={workspace} range={range} tick={tick} />}
            {tab === "security" && <SecurityTab api={api} workspace={workspace} range={range} tick={tick} onIncident={canCreateIncident ? setIncident : undefined} teams={teamNames} />}
            {tab === "siem" && (canSiem ? <SignalsTab api={api} workspace={workspace} range={range} tick={tick} canTriage={canInvestigate} onIncident={canCreateIncident ? setIncident : undefined} />
              : <EmptyState kind="no-access" what="Security signals need the Observability · SIEM permission." />)}
            {tab === "siem-rules" && (canSiem ? <DetectionRulesTab api={api} workspace={workspace} tick={tick} />
              : <EmptyState kind="no-access" what="Detection rules need the Observability · SIEM permission." />)}
            {tab === "network" && <NetworkTab api={api} workspace={workspace} range={range} tick={tick} />}
            {tab === "kubernetes" && <KubernetesExplorer api={api} workspace={workspace} range={range} tick={tick} />}
            {tab === "hostmap" && <HostMapTab api={api} workspace={workspace} range={range} tick={tick} />}
            {tab === "containermap" && <ContainerMapTab api={api} workspace={workspace} range={range} tick={tick} />}
            {tab === "explorer" && <MetricsExplorerTab api={api} workspace={workspace} range={range} tick={tick} seed={metricSeed} onSeedUsed={clearMetricSeed} />}
            {tab === "metrics-summary" && <MetricsSummaryTab api={api} workspace={workspace} tick={tick} onExplore={(metric) => { setMetricSeed(metric); selectTab("explorer"); }} />}
            {tab === "dashboards" && <DashboardsTab api={api} workspace={workspace} range={range} tick={tick} showToast={showToast} onTrace={setTrace} />}
            {tab === "monitors" && <MonitorsTab api={api} workspace={workspace} tick={tick} showToast={showToast} isAdmin={isAdmin} />}
            {tab === "events" && <EventsTab api={api} workspace={workspace} range={range} tick={tick} onOpen={openService} />}
            {tab === "watchdog" && <WatchdogTab api={api} workspace={workspace} range={range} tick={tick} onIncident={canCreateIncident ? setIncident : undefined} onInvestigate={canInvestigate ? investigate : undefined} />}
            {tab === "catalog" && <CatalogTab api={api} workspace={workspace} range={range} tick={tick} teams={teams} showToast={showToast} onOpen={openService} />}
            {tab === "synthetics" && <SyntheticsTab api={api} workspace={workspace} range={range} tick={tick} isAdmin={isAdmin} showToast={showToast} />}
            {tab === "databases" && <DatabasesTab api={api} workspace={workspace} range={range} tick={tick} onOpenAzure={(kind) => { setAzureKind(kind); selectTab("azure"); }} isAdmin={isAdmin} showToast={showToast} />}
            {tab === "db-queries" && <QueryMetricsTab api={api} workspace={workspace} range={range} tick={tick} />}
            {tab === "queues" && <QueuesTab api={api} workspace={workspace} range={range} tick={tick} />}
            {tab === "azure" && <AzureTab api={api} workspace={workspace} range={range} tick={tick} initialKind={azureKind} isAdmin={isAdmin} />}
          </div>
        </Fragment>)}
    </div>
    </div>
    {workspace && panels.length > 0 && <EntityPanels api={api} workspace={workspace} range={range} teams={teamNames} panels={panels} onClose={closePanel} />}
    {trace && workspace && <TracePanel api={api} workspace={workspace} traceId={trace} onTrace={setTrace} onClose={() => setTrace(null)} onCopyLink={copyLink} />}
    {incident && workspace && incidentApi && canCreateIncident && <ObservabilityIncident seed={incident} workspace={workspace} range={range} api={api} incidentApi={incidentApi} requester={user?.name ?? ""} onClose={() => setIncident(null)} />}
  </section></ObsLiveContext.Provider></ObsTimeContext.Provider></ObsNavContext.Provider></ObsCanManage.Provider>;
}

/** An application in the picker: its name, what it runs on when that is not Kubernetes, and whether it reports yet. */
function projectOption(w: ObsWorkspace) {
  return <option key={workspaceKey(w)} value={workspaceKey(w)}>{projectLabel(w)}{w.platform === "windows" ? " · Windows Server" : w.platform === "linux" ? " · Linux VM" : ""}{w.reporting === false && w.kind !== "azure" ? " (no data yet)" : ""}</option>;
}

function KindTag({ row }: { row: ObsServiceRow }) {
  const kind = kindOf(row);
  if (kind === "job") return <span className="obs-chip is-quiet obs-kind-tag" title="Runs of one CronJob, merged into one row">CronJob</span>;
  if (kind === "platform") return <span className="obs-chip is-quiet obs-kind-tag" title="Infrastructure the applications run on">Platform</span>;
  return null;
}

/** The name of a service in the list: a click previews it, Ctrl/Cmd/Shift-click or the middle button opens its page. */
function ServiceNameButton({ name, onOpen, onWarm }: { name: string; onOpen: (name: string) => void; onWarm?: (name: string) => void }) {
  const nav = useObsNav();
  const full = () => (nav ? nav.open({ kind: "service", name }) : onOpen(name));
  // Resting on a name starts the preview's reads, so a click opens on answers already coming.
  const timer = useRef(0);
  const warm = () => { if (onWarm) { window.clearTimeout(timer.current); timer.current = window.setTimeout(() => onWarm(name), WARM_AFTER_MS); } };
  const cool = () => window.clearTimeout(timer.current);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  return <button type="button" className="obs-link" title={`Preview ${name}; Ctrl-click opens its page`}
    onMouseEnter={warm} onFocus={warm} onMouseLeave={cool} onBlur={cool}
    onClick={(event) => { event.stopPropagation(); if (opensFullPage(event)) full(); else if (nav) nav.open({ kind: "service-preview", name }); else onOpen(name); }}
    onMouseDown={(event) => { if (event.button === 1) event.preventDefault(); }}
    onAuxClick={(event) => { if (event.button === 1) { event.preventDefault(); event.stopPropagation(); full(); } }}>{name}</button>;
}

/** What the row's subtitle says about traffic when it served no request: a worker that only calls others is busy, not idle. */
function serviceTrafficNote(row: ObsServiceRow): string {
  const out = row.outbound_rps ?? 0;
  if (!row.rps && out > 0) return `${row.traced === false ? "serves no request" : "no request now"} · calls out ${out < 0.01 ? "<0.01" : rps(out)}/s`;
  return row.traced === false ? "no traced requests in range" : "";
}

/** What a pod's reason means, for its tooltip. */
const REASON_HINT: Record<string, string> = {
  Evicted: "The node ran short of memory or disk and removed the pod.",
  ImagePullBackOff: "The image cannot be pulled: a wrong tag, a missing image or no access to the registry.",
  ErrImagePull: "The image cannot be pulled: a wrong tag, a missing image or no access to the registry.",
  CrashLoopBackOff: "The container keeps exiting right after it starts; its logs say why.",
  CreateContainerConfigError: "A ConfigMap or Secret the pod names is missing.",
  Unschedulable: "No node has room for its requests, or none matches its selector or tolerations.",
  OOMKilled: "The container went over its memory limit and was killed.",
  ContainerCreating: "Still starting: pulling the image or mounting volumes.",
  Error: "The container exited with an error.",
};

const HEALTH_DOT: Record<ServiceHealth, string> = { failing: "bad", degraded: "warn", healthy: "ok", outbound: "info", quiet: "idle" };

function ServiceSortHead({ id, label, f, onSort, num = true, title }: { id: ServiceSort; label: string; f: ServiceListFilter; onSort: (id: ServiceSort) => void; num?: boolean; title?: string }) {
  const on = (f.sort ?? "error") === id, dir = f.dir ?? (id === "name" ? 1 : -1);
  return <th className={num ? "num" : undefined} title={title} aria-sort={on ? (dir > 0 ? "ascending" : "descending") : "none"}>
    <button type="button" className={`obs-th-sort obs-svc-sort${on ? " is-on" : ""}`} onClick={() => onSort(id)}>{label}<span className="obs-svc-arrow" aria-hidden="true">{on ? (dir > 0 ? "▲" : "▼") : "▼"}</span></button>
  </th>;
}

function ServicesTable({ services, onOpen, onWarm, trends, f, onSort, tracers, latencyLabel = "p95" }: { services: ObsServiceRow[]; onOpen: (name: string) => void; onWarm?: (name: string) => void; trends?: ObsOverview; f: ServiceListFilter; onSort: (id: ServiceSort) => void; tracers?: Map<string, ProcessTracer>; latencyLabel?: string }) {
  // Azure App Services have no SLO burn (no traces): the column goes.
  const slo = latencyLabel === "p95";
  const nav = useObsNav();
  const worstRps = Math.max(1e-9, ...services.map((row) => row.rps ?? 0));
  // One environment for every row (often the SDK's "default") says nothing per row: it moves to the heading.
  const envs = new Set(services.map((row) => row.environment || ""));
  const oneEnv = envs.size === 1 ? [...envs][0] : null;
  return <Paged rows={services} reset={JSON.stringify(f)}>{(page, pager) => <><div className="table-wrap aira-analytics-table-shell obs-phone-cards-wrap">
    <table className="aira-analytics-table obs-table obs-svc-table obs-phone-cards" data-own-filter="">
      <thead><tr>
        <ServiceSortHead id="name" label={oneEnv === null ? "Service / Environment" : "Service"} title={oneEnv ? `Every service here reports the environment "${oneEnv}"` : undefined} f={f} onSort={onSort} num={false} />
        <ServiceSortHead id="rps" label="Requests/s" f={f} onSort={onSort} />
        <ServiceSortHead id="error" label="Error" f={f} onSort={onSort} />
        <ServiceSortHead id="p95" label={latencyLabel} f={f} onSort={onSort} />
        {slo && <ServiceSortHead id="slo" label="1h SLO errors" f={f} onSort={onSort} />}
      </tr></thead>
      <tbody>{!services.length && <tr><td colSpan={5} className="muted obs-empty">No service matches these filters.</td></tr>}
        {page.map((row) => { const health = healthOf(row);
        return <tr key={row.name} className={`obs-row-open obs-svc-row is-${health}`} onClick={(event) => { if (nav) nav.open({ kind: "service-preview", name: row.name }); else if (!opensFullPage(event)) onOpen(row.name); }}>
        <td><span className="obs-svc-name"><span className={`obs-health-dot is-${HEALTH_DOT[health]}`} role="img" aria-label={SERVICE_HEALTH.find(([id]) => id === health)?.[1]} /><LanguageMark language={row.language} fallback /><ServiceNameButton name={row.name} onOpen={onOpen} onWarm={onWarm} /><KindTag row={row} />{(() => { const t = tracers?.get(row.name); return t && <span className={`obs-chip obs-tracer-chip is-${t.key}`} title={`Its pods load the ${t.label} agent`}>{t.label}</span>; })()}</span><small className="muted obs-block">{[row.namespace, oneEnv === null ? row.environment : "", serviceTrafficNote(row)].filter(Boolean).join(" · ") || (oneEnv === null ? "Environment not reported" : "")}</small></td>
        <td data-label="Requests/s" className="num"><span className="obs-trend-cell"><Sparkline points={seriesOf(trends?.traffic, row.name)} />{rps(row.rps)}</span><span className="obs-svc-share" aria-hidden="true"><span style={{ width: `${Math.round(100 * (row.rps ?? 0) / worstRps)}%` }} /></span></td>
        <td data-label="Error" className={`num${errorState(row.error_pct) ? ` is-${errorState(row.error_pct)}` : ""}`}><span className="obs-trend-cell"><Sparkline points={seriesOf(trends?.errors, row.name)} color={stateTone(errorState(row.error_pct))} />{pct(row.error_pct)}</span></td>
        <td data-label={latencyLabel} className="num"><span className="obs-trend-cell"><Sparkline points={seriesOf(trends?.latency, row.name)} color="var(--purple-500)" />{ms(row.p95_ms)}{row.latency_is_mean && latencyLabel === "p95 response" && <small className="muted"> avg</small>}</span></td>
        {slo && <td data-label="1h SLO errors" className="num">{row.slo_error_ratio_1h === null ? "-" : pct(row.slo_error_ratio_1h * 100)}</td>}
      </tr>; })}</tbody>
    </table>
  </div>{pager}</>}</Paged>;
}

function OverviewTab({ api, workspace, range, tick, onOpen, onTab }: { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number; onOpen: (name: string) => void; onTab: (tab: Tab) => void }) {
  const [state, setState] = useUrlFilter<{ kind?: KindFilter } & ServiceListFilter>("overview", {});
  const kind = parseKindFilter(state.kind);
  const { data, error } = usePageData<ObsOverview>(() => api.overview(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  // Which tracer each service's pods load, from the live process list; read once per workspace.
  const procs = usePageData<ObsProcesses | null>(() => api.processes(workspace.cluster, workspace.project).catch(() => null), [api, workspace.cluster, workspace.project]);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={6} />;
  rememberList(workspace, range, data);
  const tracers = procs.data ? serviceTracers(procs.data.processes, data.services) : undefined;
  const t = data.tiles;
  const counts = countByKind(data.services);
  const byKind = filterByKind(data.services, kind);
  const shown = new Set(byKind.map((row) => row.name));
  const lines = (series: ObsOverview["traffic"] | undefined) => (series ?? []).filter((line) => shown.has(line.name));
  const head = headline(byKind);
  // Worst first; the column headers re-sort, and the pills narrow by health.
  const rows = shapeServices(byKind, state);
  const health = healthCounts(byKind);
  const envs = environmentsOf(byKind);
  const narrowed = !!(state.q || state.health || state.env);
  const unhealthy = byKind.filter((row) => errorState(row.error_pct)).length;
  const untraced = byKind.filter((row) => row.traced === false).length;
  const traffic = lines(data.traffic), errors = lines(data.errors);
  // An Azure application: App Services, whose Azure Monitor minutes give an average response time, no percentile.
  const azure = workspace.kind === "azure";
  // An App Service's p95 comes from Application Insights or its HTTP logs; one with neither shows its average.
  const meanOnly = azure && data.services.every((row) => row.latency_is_mean);
  const latency = !azure ? "p95" : meanOnly ? "Avg response" : "p95 response";
  const note = azure ? (meanOnly
    ? `From Azure Monitor: requests/s, 5xx error rate and average response time of the last 10 minutes (Azure's minutes arrive two or three minutes late); the trends cover ${rangeText(data.range)}.`
    : `Requests/s and 5xx error rate from Azure Monitor (last 10 minutes); p95 response time over ${rangeText(data.range)} from Application Insights or the App Service's HTTP logs. An App Service with neither shows its average, marked avg.`) : `Requests/s, error and p95 are the last 5 minutes; the trends cover ${rangeText(data.range)}.${untraced ? ` ${untraced} running ${untraced === 1 ? "service has" : "services have"} no traced requests in ${rangeText(data.range)}.` : ""}`;
  return <div className="obs-page obs-overview">
    <div className="card-grid obs-stats">
      <Stat label="Services" value={String(byKind.length)} note={unhealthy ? `${unhealthy} with errors` : untraced ? `${untraced} without traces` : "All healthy"} state={unhealthy ? "warn" : undefined} />
      <Stat label="Requests/s" value={rps(head.rps)} note={azure ? "last 10 min" : "last 5 min"} trend={sumSeries(traffic)} />
      <Stat label="Error rate" value={pct(head.errorPct)} note={azure ? "5xx, last 10 min" : "last 5 min"} state={errorState(head.errorPct)} trend={maxSeries(errors)} />
      <Stat label={!azure ? "Worst p95" : meanOnly ? "Slowest average" : "Slowest p95"} value={ms(head.worstP95)} note={!azure ? "last 5 min" : meanOnly ? "last 10 min" : rangeText(data.range)} trend={maxSeries(lines(data.latency))} />
    </div>
    <div className="obs-section obs-service-list">
      {data.services.length > 0 && <div className="obs-table-toolbar">
        {!azure && <Segmented label="Kind of service" value={kind} onChange={(id) => setState({ ...state, kind: id === "application" ? undefined : id })}
          options={KIND_FILTERS.map((f) => [f.id, f.label, counts[f.id]] as const)} />}
        <label className="obs-toolbar-search"><span className="obs-sr">Search services</span><input type="search" value={state.q ?? ""} placeholder="Filter services" onChange={e => setState({ ...state, q: e.target.value || undefined })} /></label>
        {envs.length > 1 && <label className="obs-svc-env"><span className="obs-sr">Environment</span>
          <select value={state.env ?? ""} onChange={(e) => setState({ ...state, env: e.target.value || undefined })}><option value="">All environments</option>{envs.map((env) => <option key={env} value={env}>env:{env}</option>)}</select></label>}
        <span className="obs-toolbar-meta"><span>{narrowed ? `${rows.length} of ${byKind.length}` : rows.length} {byKind.length === 1 ? "service" : "services"}</span><InfoTip text={note} /></span>
      </div>}
      {byKind.length > 0 && <div className="obs-state-pills obs-svc-health" role="group" aria-label="Service health">
        {SERVICE_HEALTH.filter(([id]) => health[id] || state.health === id).map(([id, label]) => { const on = state.health === id;
          return <button key={id} type="button" aria-pressed={on} className={`obs-state-pill${on ? " is-on" : ""}`} onClick={() => setState({ ...state, health: on ? undefined : id })}>
            <span className={`obs-health-dot is-${HEALTH_DOT[id]}`} aria-hidden="true" />{label}<span className="obs-state-count">{health[id]}</span></button>; })}
        {narrowed && <button type="button" className="obs-svc-clear" onClick={() => setState({ kind: state.kind, sort: state.sort, dir: state.dir })}>Clear filters</button>}
      </div>}
      {data.services.length > 0 ? (byKind.length > 0 ? <ServicesTable services={rows} onOpen={onOpen} onWarm={(name) => warmPreview(api, workspace, range, name)} trends={data} f={state} onSort={(id) => setState({ ...state, ...nextSort(state, id) })} tracers={tracers} latencyLabel={latency} />
        : <p className="muted obs-empty">No {kind === "all" ? "" : `${KIND_FILTERS.find((f) => f.id === kind)?.label.toLowerCase()} `}services in this workspace. Choose another kind above.</p>)
        : workspace.platform === "windows" || workspace.platform === "linux" || workspace.platform === "hosts"
          ? <div className="obs-empty-state"><h4>No service traces yet</h4><p>Tracing is turned on per application: {workspace.platform === "windows" ? "an IIS application pool" : workspace.platform === "linux" ? "a systemd service" : "an IIS application pool or a systemd service"}, no code change. Its requests show here within a minute of turning it on.</p><a className="btn btn-secondary" href={setupLink("apm-auto", workspace)}>Turn on tracing</a></div>
          : azure ? <div className="obs-empty-state"><h4>No App Service checked yet</h4><p>The App Services this workspace checks under Setup › Azure are its services here, with their requests, errors and response time.</p><a className="btn btn-secondary" href={setupLink("azure", workspace)}>Choose App Services</a></div>
          : <div className="obs-empty-state"><h4>No service traces yet</h4><p>The workspace is available. Services appear once applications send traces. Try another time range if traffic is quiet.</p><button type="button" className="btn btn-secondary" onClick={() => onTab("workloads")}>View containers</button></div>}
    </div>
    {/* Charts only when there is something to draw: an empty chart beside a full table reads as a contradiction. */}
    {(traffic.length > 0 || errors.length > 0) && <div className="obs-chart-grid">
      <TimeChart title="Requests/s per service" series={traffic} rangeKey={data.range} format={(value) => value.toFixed(2)} />
      <TimeChart title="Error rate per service" series={errors} rangeKey={data.range} format={(value) => `${value.toFixed(1)}%`} />
    </div>}
  </div>;
}

const phaseState = (phase: string) => (phase === "Running" || phase === "Succeeded" ? "is-ok" : phase === "Pending" ? "is-warn" : "is-bad");

function Usage({ value, limit, format }: { value: number | null; limit: number | null; format: (v: number | null) => string }) {
  if (value === null) return <span>-</span>;
  if (!limit) return <span className="obs-usage"><span>{format(value)}</span><small className="muted">no limit</small></span>;
  const share = Math.round((value / limit) * 100);
  const tone = share >= 90 ? "is-bad" : share >= 75 ? "is-warn" : "is-ok";
  return <span className="obs-usage" title={`${format(value)} of ${format(limit)} limit (${share}%)`}>
    <span>{format(value)}</span>
    <small className="muted"><span className={`obs-usage-bar ${tone}`} aria-hidden="true"><span style={{ width: `${Math.min(100, share)}%` }} /></span>{share}% of {format(limit)}</small>
  </span>;
}

function WorkloadsTab({ api, workspace, range, tick }: { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number }) {
  const { data, error } = usePageData<ObsWorkloads>(() => api.workloads(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  const [state, setState] = useUrlFilter<{ q?: string; tech?: string; reason?: string }>("containers", {});
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={6} />;
  const needle = (state.q ?? "").trim().toLowerCase();
  const techs = techCounts(data.pods);
  const tech = techs.some((t) => t.key === state.tech) ? state.tech : undefined;
  // Problem pills: each reason a pod is not running as it should, most pods first.
  const problems = [...data.pods.reduce((m, pod) => (pod.reason ? m.set(pod.reason, (m.get(pod.reason) ?? 0) + 1) : m), new Map<string, number>())].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]));
  const reason = problems.some(([r]) => r === state.reason) ? state.reason : undefined;
  const pods = data.pods.filter((pod) => (!tech || podTech(pod.images) === tech) && (!reason || pod.reason === reason)
    && (!needle || `${pod.namespace}/${pod.pod} ${(pod.images ?? []).join(" ")}`.toLowerCase().includes(needle)));
  // Pods of one project share a long name start; the column keeps the part that differs.
  const podPrefix = sharedPrefix(data.pods.map((pod) => pod.pod));
  const imagePrefix = sharedPrefix(data.pods.map((pod) => (pod.images?.[0] ? imageShort(pod.images[0]) : "")));
  // An evicted pod is a leftover object: its replacement already runs elsewhere, so it is counted apart.
  const evicted = data.pods.filter((pod) => pod.phase === "Failed" && pod.reason === "Evicted").length;
  const stopped = data.pods.filter((pod) => pod.phase !== "Running" && pod.phase !== "Succeeded" && !(pod.phase === "Failed" && pod.reason === "Evicted"));
  const notRunning = stopped.length;
  // Say which phases they are in, and whether they belong to Jobs, so the tile never
  // reads "8 not running" beside "every deployment has its replicas" with no why.
  const phases = [...stopped.reduce((m, pod) => m.set(pod.phase || "Unknown", (m.get(pod.phase || "Unknown") ?? 0) + 1), new Map<string, number>())]
    .sort((a, b) => b[1] - a[1]).map(([phase, n]) => `${n} ${phase}`).join(" · ");
  const topReason = [...stopped.reduce((m, pod) => (pod.reason ? m.set(pod.reason, (m.get(pod.reason) ?? 0) + 1) : m), new Map<string, number>())].sort((a, b) => b[1] - a[1])[0];
  const fromJobs = stopped.filter((pod) => pod.owner_kind === "Job").length;
  const restarted = data.pods.filter((pod) => pod.restarts > 0);
  const nearLimit = data.pods.filter((pod) => (pod.memory_bytes !== null && pod.memory_limit_bytes ? pod.memory_bytes / pod.memory_limit_bytes >= 0.9 : false)
    || (pod.cpu_cores !== null && pod.cpu_limit_cores ? pod.cpu_cores / pod.cpu_limit_cores >= 0.9 : false)).length;
  const missing = data.deployments.reduce((sum, d) => sum + d.unavailable, 0);
  return <div className="obs-page">
    <div className="card-grid obs-stats">
      <Stat label="Pods" value={data.pods.length.toLocaleString("en-GB")} note={`${new Set(data.pods.map((pod) => pod.namespace)).size} namespaces · ${data.deployments.length} deployments`} />
      <Stat label="Not running" value={String(notRunning)} note={`${!notRunning ? "every pod is running or finished" : `${phases}${topReason ? ` (most ${topReason[0]})` : ""}${fromJobs === notRunning ? ", all from Jobs" : fromJobs ? `; ${fromJobs} from Jobs` : ""}${missing ? ` · ${missing} deployment replicas missing` : ""}`}${evicted ? ` · ${evicted} evicted left over` : ""}`} state={notRunning ? "warn" : undefined} />
      <Stat label="Restarted" value={String(restarted.length)} note={`${restarted.reduce((sum, pod) => sum + pod.restarts, 0)} restarts in ${rangeText(data.range)}`} state={restarted.length ? "warn" : undefined} />
      <Stat label="Near a limit" value={String(nearLimit)} note="CPU or memory at 90% of its limit" state={nearLimit ? "warn" : undefined} />
    </div>
    <div className="obs-chart-grid">
      <TimeChart title="CPU" hint="top 10 pods, millicores" series={data.cpu} rangeKey={data.range} format={millicores} />
      <TimeChart title="Memory" hint="top 10 pods, working set" series={data.memory} rangeKey={data.range} format={(value) => bytes(value)} />
    </div>
    <div className="obs-section">
      <div className="aira-analytics-section-heading">
        <div><h3>Pod</h3><p className="muted">{data.pods.length} pods. CPU from the last 5 minutes; restarts in {rangeText(data.range)}.</p></div>
        <input className="obs-filter" type="search" placeholder="Search namespace, pod or image" aria-label="Search pods" value={state.q ?? ""} onChange={(event) => setState({ ...state, q: event.target.value || undefined })} />
      </div>
      {techs.length > 1 && <div className="obs-state-pills obs-tech-pills" role="group" aria-label="Pods by technology">
        <button type="button" aria-pressed={!tech} className={`obs-state-pill${!tech ? " is-on" : ""}`} onClick={() => setState({ ...state, tech: undefined })}>All<span className="obs-state-count">{data.pods.length}</span></button>
        {techs.map((t) => <button key={t.key} type="button" aria-pressed={tech === t.key} className={`obs-state-pill${tech === t.key ? " is-on" : ""}`} onClick={() => setState({ ...state, tech: tech === t.key ? undefined : t.key })}>
          {t.key === "none" ? <span className="obs-pod-image-mark is-plain" aria-hidden="true" /> : t.key === "own" ? <TechMark tech="container" size={14} /> : <TechLogo tech={t.key} size={14} />}{t.label}<span className="obs-state-count">{t.count}</span>
        </button>)}
      </div>}
      {problems.length > 0 && <div className="obs-state-pills obs-problem-pills" role="group" aria-label="Pods by problem">
        <span className="obs-pills-label">Problems</span>
        {problems.map(([r, n]) => <button key={r} type="button" aria-pressed={reason === r} title={REASON_HINT[r] ?? r} className={`obs-state-pill${reason === r ? " is-on" : ""}`} onClick={() => setState({ ...state, reason: reason === r ? undefined : r })}>
          <span className={`obs-health-dot is-${r === "OOMKilled" || r === "CrashLoopBackOff" || /Image/.test(r) ? "bad" : "warn"}`} aria-hidden="true" />{r}<span className="obs-state-count">{n}</span>
        </button>)}
      </div>}
      <Paged rows={pods} reset={JSON.stringify(state)}>{(page, pager) => <><div className="table-wrap aira-analytics-table-shell">
        <table className="aira-analytics-table obs-table obs-pod-table" data-own-filter="">
          <thead><tr><th title={podPrefix ? `Pod names shown without ${podPrefix}` : undefined}>Pod / Namespace{podPrefix && <span className="obs-th-prefix"> · {podPrefix}…</span>}</th><th>Status</th><th title={imagePrefix ? `Image names shown without ${imagePrefix}` : undefined}>Image{imagePrefix && <span className="obs-th-prefix"> · {imagePrefix}…</span>}</th><th className="num">CPU / limit</th><th className="num">Memory / limit</th><th className="num">Restart</th></tr></thead>
          <tbody>{!pods.length && <tr><td colSpan={6} className="muted obs-empty">No pod matches this filter.</td></tr>}{page.map((pod) => <tr key={`${pod.namespace}/${pod.pod}`}>
            <td className="obs-pod-cell" title={pod.pod}><span className="obs-pod-name"><span className={`obs-health-dot ${phaseState(pod.phase)}`} aria-hidden="true" /><EntityLink entity={{ kind: "pod", namespace: pod.namespace, name: pod.pod }} code>{podPrefix && pod.pod.startsWith(podPrefix) ? pod.pod.slice(podPrefix.length) : pod.pod}</EntityLink></span>
              <small className="muted obs-block obs-pod-ns"><EntityLink entity={{ kind: "namespace", name: pod.namespace }} /></small></td>
            <td className="obs-nowrap"><span className={`obs-chip ${phaseState(pod.phase)}`}>{pod.phase}</span>{pod.reason && <small className="obs-block obs-pod-reason" title={REASON_HINT[pod.reason] ?? pod.reason}>{pod.reason}</small>}</td>
            <td className="obs-ident" title={pod.images?.join("\n") || undefined}><PodImage images={pod.images} prefix={imagePrefix} /></td>
            <td className="num"><span className="obs-trend-cell"><Sparkline points={seriesOf(data.pod_cpu, `${pod.namespace}/${pod.pod}`)} /><Usage value={pod.cpu_cores} limit={pod.cpu_limit_cores} format={millicores} /></span></td>
            <td className="num"><span className="obs-trend-cell"><Sparkline points={seriesOf(data.pod_memory, `${pod.namespace}/${pod.pod}`)} color="var(--green-500)" /><Usage value={pod.memory_bytes} limit={pod.memory_limit_bytes} format={bytes} /></span></td>
            <td className={`num${pod.restarts > 0 ? " is-warn" : ""}`}>{pod.restarts}</td>
          </tr>)}</tbody>
        </table>
      </div>{pager}</>}</Paged>
    </div>
    <div className="obs-section">
      <div className="aira-analytics-section-heading"><div><h3>Deployment</h3><p className="muted">Deployments in this workspace's namespaces.</p></div></div>
      {!data.deployments.length ? <p className="muted obs-empty">None.</p> : <Paged rows={data.deployments} reset={null}>{(page, pager) => <><div className="table-wrap aira-analytics-table-shell">
        <table className="aira-analytics-table obs-table">
          <thead><tr><th>Namespace</th><th>Deployment</th><th className="num">Ready</th><th className="num">Missing</th></tr></thead>
          <tbody>{page.map((d) => <tr key={`${d.namespace}/${d.name}`}>
            <td><EntityLink entity={{ kind: "namespace", name: d.namespace }} /></td>
            <td><EntityLink entity={{ kind: "workload", namespace: d.namespace, name: d.name }} /></td>
            <td className="num">{d.available}/{d.desired}</td>
            <td className={`num${d.unavailable > 0 ? " is-bad" : ""}`}>{d.unavailable}</td>
          </tr>)}</tbody>
        </table>
      </div>{pager}</>}</Paged>}
    </div>
  </div>;
}

/** The pod's first image with its technology mark, and how many more it runs. */
function PodImage({ images, prefix = "" }: { images?: string[]; prefix?: string }) {
  if (!images?.length) return <span className="muted">-</span>;
  const tech = imageTech(images[0]);
  const name = imageShort(images[0]);
  // The team's own image: a container mark, as a catalogue shows an unknown integration.
  return <span className="obs-web-agent-row obs-pod-image">{tech ? <span title={tech.label} className="obs-pod-image-mark"><TechLogo tech={tech.key} /></span> : <span className="obs-pod-image-mark" title="Own image"><TechMark tech="container" /></span>}
    <span className="obs-pod-image-name">{prefix && name.startsWith(prefix) ? name.slice(prefix.length) : name}</span>{images.length > 1 && <small className="muted">+{images.length - 1}</small>}</span>;
}
