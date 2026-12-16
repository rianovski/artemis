import { activityKind, foldResourceRuns, sessionTimeline, type ActivityKind, type TimelineItem } from "../domain/rumTimeline.ts";
import { ChevronRight } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObservabilityApi, ObsRumEvent, ObsRumExplorer, ObsRumSession, ObsWorkspace } from "../api/observability.ts";
import { formatQuery, parseQuery, selected } from "../domain/observabilityQuery.ts";
import { ms, usePageData, LoadError } from "./observabilityShared.tsx";
import { RumSetup } from "./ObservabilitySetupGuide.tsx";
import { FacetPanel, SidePanel, Tabs, type Facet } from "./observabilityKit.tsx";
import { useUrlFilter } from "./observabilityUrl.ts";
import { BrowserLogo, SystemLogo } from "./webBrand.tsx";
import { ago, shortSpan } from "../domain/errorInbox.ts";
import { WebReplay, type ReplayClock } from "./ObservabilityWebReplay.tsx";
import { Paged } from "../components/Pager.tsx";

// Observability phase 10.6: Datadog's RUM Explorer — Sessions, Views,
// Actions, Errors and Resources over the sampled browser telemetry, with
// facets (application, browser, OS, page) and a session side panel whose
// timeline links to traces and their OpenReplay recordings.

interface Props { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number; onTrace: (id: string) => void }
type RumView = "sessions" | "views" | "actions" | "errors" | "resources";

/** A session's length; shortSpan says "now" under 10 s, which reads wrong for a duration. */
const span = (msLong: number) => (msLong < 10_000 ? "< 10s" : shortSpan(msLong));
// The same date form as the Web Apps summary.
const clock = (value: string) => new Date(value).toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit", second: "2-digit" });

// Faro's event names, as a person would say them.
const EVENT_LABELS: Record<string, string> = {
  "faro.tracing.fetch": "Request", "faro.tracing.xml-http-request": "Request", "faro.performance.resource": "Resource loaded",
  "faro.performance.navigation": "Page navigation", session_start: "Session started", session_resume: "Session resumed", session_extend: "Session extended",
  openreplay_session: "OpenReplay recording", "web-vitals": "Web vitals", view_changed: "View changed",
};
const eventLabel = (e: ObsRumEvent) => e.kind === "exception" ? "JavaScript error" : EVENT_LABELS[e.message] ?? e.message ?? e.kind;
const pathOf = (url: string) => { try { return new URL(url).pathname || "/"; } catch { return url; } };

const isResource = (e: ObsRumEvent) => e.message === "faro.performance.resource" || e.message.startsWith("faro.tracing.");
const isView = (e: ObsRumEvent) => e.message === "faro.performance.navigation" || e.message === "view_changed";
const isAction = (e: ObsRumEvent) => e.message.startsWith("faro.user.") || e.message === "click" || e.message.startsWith("action");

function facetsOf(pages: ObsRumExplorer["pages"], sessions: ObsRumSession[]): Facet[] {
  const count = (values: string[]) => {
    const m = new Map<string, number>();
    for (const v of values) if (v) m.set(v, (m.get(v) ?? 0) + 1);
    return [...m.entries()].map(([value, n]) => ({ value, count: n })).sort((a, b) => b.count - a.count);
  };
  return [
    { key: "app", label: "Application", values: count(sessions.map((s) => s.app)) },
    { key: "browser", label: "Browser", values: count(sessions.map((s) => s.browser)) },
    { key: "os", label: "OS", values: count(sessions.map((s) => s.os)) },
    // Every page read, not only the pages of the listed (at most 500) events; counted in events, as the Views tab.
    { key: "page", label: "Page", values: [...pages.reduce((m, p) => m.set(pathOf(p.url), (m.get(pathOf(p.url)) ?? 0) + p.events), new Map<string, number>())].map(([value, count]) => ({ value, count })).sort((a, b) => b.count - a.count) },
  ];
}

export function RumExplorerTab(props: Props) {
  const { api, workspace, range, tick, onTrace } = props;
  // A session id can repeat across applications (one origin, several frontends): the app is part of the choice.
  const [state, setState] = useUrlFilter<{ search?: string; view?: RumView; session?: string; sessionApp?: string; sessionAt?: number }>("rum", {});
  const openSession = (id: string, sessionApp?: string) => setState({ ...state, session: id, sessionApp: sessionApp || undefined, sessionAt: undefined }, { push: !state.session });
  const search = state.search ?? "";
  const view = state.view ?? "sessions";
  const query = useMemo(() => parseQuery(search), [search]);
  const app = selected(query, "app")[0] ?? "";
  const [summaryApps, setSummaryApps] = useState<string[] | null>(null);
  useEffect(() => {
    let alive = true;
    api.rum(workspace.cluster, workspace.project, range).then((r) => { if (alive) setSummaryApps(r.apps ?? []); }, () => undefined);
    return () => { alive = false; };
  }, [api, workspace.cluster, workspace.project, range]);
  const { data, error } = usePageData<ObsRumExplorer>(() => api.rumExplorer(workspace.cluster, workspace.project, range, app || undefined), [api, workspace.cluster, workspace.project, range, tick, app]);
  const want = (key: string) => selected(query, key);
  const sessions = (data?.sessions ?? []).filter((s) => (!want("browser").length || want("browser").includes(s.browser)) && (!want("os").length || want("os").includes(s.os)));
  const keep = new Set(sessions.map((s) => `${s.app}/${s.id}`));
  const events = (data?.events ?? []).filter((e) => (!e.session || keep.has(`${e.app}/${e.session}`) || !(want("browser").length || want("os").length)) && (!want("page").length || want("page").includes(pathOf(e.page))));
  const facets = data ? facetsOf(data.pages, data.sessions) : [];
  const current = data?.sessions.find((s) => s.id === state.session && (!state.sessionApp || s.app === state.sessionApp));
  const isCurrent = (row: ObsRumSession) => state.session === row.id && (!state.sessionApp || state.sessionApp === row.app);
  const views = events.filter(isView), actions = events.filter(isAction), errors = events.filter((e) => e.kind === "exception"), resources = events.filter(isResource);
  // Picking an app narrows the answer to it; keep offering the others seen in this range.
  // The explorer reads the latest 2,000 lines, where one chatty app could fill the sample:
  // the summary's app list names every app with data in the range.
  const seenApps = useRef(new Map<string, Set<string>>());
  const appKey = `${workspace.cluster}/${workspace.project}/${range}`;
  const known = seenApps.current.get(appKey) ?? new Set<string>();
  for (const name of data?.apps ?? []) known.add(name);
  for (const name of summaryApps ?? []) known.add(name);
  if (app) known.add(app);
  seenApps.current.set(appKey, known);
  const appOptions = [...known].sort();
  // Tab counts: every line read when no browser/OS/page facet narrows it, else what is listed.
  const narrowed = want("browser").length > 0 || want("os").length > 0 || want("page").length > 0;
  const tabCount = (tab: "views" | "actions" | "errors" | "resources", listed: number) => (!narrowed && data?.event_counts ? data.event_counts[tab] ?? 0 : listed);
  return <div className="obs-explorer obs-experience">
    <FacetPanel facets={facets} query={query} onChange={(next) => setState({ ...state, search: formatQuery(next) || undefined })} loading={!data && !error} />
    <div className="obs-explorer-main">
      <label className="obs-inline-label"><span>Browser application</span><select aria-label="Browser application" value={app} onChange={(e) => setState({ ...state, search: formatQuery({ ...query, terms: [...query.terms.filter((t) => t.key !== "app"), ...(e.target.value ? [{ key: "app", value: e.target.value, negate: false }] : [])] }) || undefined })}>
        <option value="">All applications</option>{appOptions.map((name) => <option key={name} value={name}>{name}</option>)}
      </select></label>
      <Tabs value={view} onChange={(v) => setState({ ...state, view: v })} label="Web Explorer" tabs={[["sessions", "Sessions", sessions.length], ["views", "Views", data?.pages.length], ["actions", "Actions", tabCount("actions", actions.length)], ["errors", "Errors", tabCount("errors", errors.length)], ["resources", "Resources", tabCount("resources", resources.length)]]} />
      {error ? <div className="notice error" role="alert">{error}</div> : !data ? <Skeleton lines={6} /> : !data.lines ? <RumSetup workspace={workspace} /> : <>
        <p className="muted">From the {data.lines.toLocaleString("en-GB")} latest browser entries (max. 2,000).{data.truncated ? " Limit reached; pick an application or a shorter range." : ""}{data.without_session > 0 ? ` ${data.without_session} entries without a session ID.` : ""}{data.events_capped ? ` Event lists show the latest ${data.events.length}; tab counts cover every entry read.` : ""}</p>
        {view === "sessions" && (!sessions.length ? <p className="muted obs-empty">No browser sessions in this range.</p> : <Paged rows={sessions} reset={JSON.stringify(state)}>{(page, pager) => <><div className="table-wrap aira-analytics-table-shell"><table className="aira-analytics-table obs-table obs-k8s-pods obs-rum-sessions">
          <thead><tr><th>Session / Application</th><th>Browser / OS</th><th>First / Last</th><th>Observed duration</th><th className="num">Event</th><th className="num">JS errors</th><th className="num">Failed requests</th><th>Page</th></tr></thead>
          <tbody>{page.map((row) => <tr key={`${row.app}/${row.id}`} className={`obs-row-open obs-k8s-row is-${row.errors ? "failed" : row.failed_requests ? "pending" : "running"}${isCurrent(row) ? " is-selected" : ""}`} onClick={() => openSession(row.id, row.app)}><td><button type="button" className="obs-link obs-break" onClick={(e) => { e.stopPropagation(); openSession(row.id, row.app); }}>{row.id}</button><small className="muted obs-block">{row.app}</small></td>
            <td><span className="obs-web-agent-row">{row.browser && <BrowserLogo name={row.browser} size={14} />}{row.browser || "N/A"}</span><small className="muted obs-block obs-web-agent-row">{row.os && <SystemLogo name={row.os} size={12} />}{row.os}</small></td><td className="obs-nowrap" title={`${clock(row.first_seen)} – ${clock(row.last_seen)}`}>{ago(row.first_seen, Date.now())}<small className="muted obs-block">last {ago(row.last_seen, Date.now())}</small></td>
            <td className="obs-nowrap">{span(Math.max(0, new Date(row.last_seen).getTime() - new Date(row.first_seen).getTime()))}</td><td className="num">{row.events}</td>
            <td className={`num${row.errors ? " is-bad" : ""}`}>{row.errors}</td><td className={`num${row.failed_requests ? " is-warn" : ""}`}>{row.failed_requests}</td>
            <td className="obs-break" title={row.pages.join("\n")}>{row.pages.map(pathOf).join(", ") || "N/A"}</td></tr>)}</tbody>
        </table></div>{pager}</>}</Paged>)}
        {view === "views" && <>
          {!data.pages.length ? <p className="muted obs-empty">No views reported by browsers yet.</p> : <div className="table-wrap aira-analytics-table-shell"><table className="aira-analytics-table obs-table">
            <thead><tr><th>View / Application</th><th className="num">Session</th><th className="num">Event</th><th className="num">JS errors</th><th className="num">Failed requests</th><th>LCP p75</th><th>INP p75</th><th>CLS p75</th><th>FCP p75</th><th>TTFB p75</th></tr></thead>
            <tbody>{data.pages.filter((p) => !want("page").length || want("page").includes(pathOf(p.url))).map((row) => <tr key={`${row.app}/${row.url}`}><td className="obs-break"><code>{pathOf(row.url)}</code><small className="muted obs-block">{row.app}</small></td>
              <td className="num">{row.sessions}</td><td className="num">{row.events}</td><td className="num">{row.errors}</td><td className="num">{row.failed_requests}</td>
              {["LCP", "INP", "CLS", "FCP", "TTFB"].map((name) => { const vital = row.vitals.find((v) => v.name === name); return <td key={name} className={vital?.rating === "poor" ? "is-bad" : vital?.rating === "needs-improvement" ? "is-warn" : ""}>{vital?.p75 === null || vital?.p75 === undefined ? "N/A" : vital.unit === "ms" ? ms(vital.p75) : vital.p75.toFixed(3)}</td>; })}</tr>)}</tbody>
          </table></div>}
          {views.length > 0 && <><h3 className="obs-subhead">Latest page navigations</h3><EventTable events={views} onTrace={onTrace} onSession={openSession} /></>}
        </>}
        {view === "actions" && (!actions.length ? <p className="muted obs-empty">No user actions (clicks) reported yet. Turn on Faro's user action instrumentation to fill this in.</p> : <EventTable events={actions} onTrace={onTrace} onSession={openSession} />)}
        {view === "errors" && (!errors.length ? <p className="muted obs-empty">No JavaScript errors in this range.</p> : <EventTable events={errors} onTrace={onTrace} onSession={openSession} />)}
        {view === "resources" && (!resources.length ? <p className="muted obs-empty">No resources or requests reported yet.</p> : <EventTable events={resources} onTrace={onTrace} onSession={openSession} />)}
      </>}
    </div>
    {state.session && <SessionPanel api={api} workspace={workspace} range={range} tick={tick} onTrace={onTrace} session={state.session} app={current?.app ?? state.sessionApp ?? app} summary={current} at={state.sessionAt} onClose={() => setState({ ...state, session: undefined, sessionApp: undefined, sessionAt: undefined })} />}
  </div>;
}

function EventTable({ events, onTrace, onSession }: { events: ObsRumEvent[]; onTrace: (id: string) => void; onSession: (id: string, app?: string) => void }) {
  return <div className="table-wrap aira-analytics-table-shell"><table className="aira-analytics-table obs-table obs-session-events">
    <thead><tr><th>Time</th><th>Activity</th><th className="num">Status</th><th className="num">Duration</th><th>Page</th><th>Session</th><th>Trace</th></tr></thead>
    <tbody>{events.map((e, i) => <tr key={`${e.time}/${i}`}>
      <td className="obs-nowrap">{clock(e.time)}</td>
      <td><strong>{eventLabel(e)}</strong>{e.detail && <small className="muted obs-break"><code>{e.detail}</code></small>}{e.kind === "exception" && e.message && <small className="obs-break">{e.message}</small>}</td>
      <td className={`num${e.status && e.status >= 400 ? " is-bad" : ""}`}>{e.status || ""}</td>
      <td className="num">{e.duration_ms === undefined ? "" : ms(e.duration_ms)}</td>
      <td className="obs-break" title={e.page}>{e.page ? pathOf(e.page) : ""}</td>
      <td>{e.session && <button type="button" className="obs-link obs-mono" onClick={() => onSession(e.session, e.app)}>{e.session.slice(0, 10)}</button>}</td>
      <td>{e.trace_id && <button type="button" className="obs-link" onClick={() => onTrace(e.trace_id)}>Open trace</button>}</td>
    </tr>)}</tbody>
  </table></div>;
}

function SessionPanel({ api, workspace, range, tick, onTrace, session, app, summary, at, onClose }: Props & { session: string; app: string; summary?: ObsRumSession; at?: number; onClose: () => void }) {
  const { data, error } = usePageData<ObsRumExplorer>(() => api.rumExplorer(workspace.cluster, workspace.project, range, app || undefined, session), [api, workspace.cluster, workspace.project, range, tick, app, session]);
  const current = summary ?? data?.sessions.find((s) => s.id === session);
  const [recorded, setRecorded] = useState<boolean | null>(null);
  const [seek, setSeek] = useState<{ t: number; n: number }>();
  const [playhead, setPlayhead] = useState<ReplayClock>();
  useEffect(() => { setRecorded(null); setSeek(undefined); setPlayhead(undefined); }, [session]);
  // Opened from a trace: the replay starts at that request.
  useEffect(() => { if (recorded && at) setSeek({ t: at, n: 1 }); }, [recorded, at]);
  const items = useMemo(() => (data ? sessionTimeline(data.events) : []), [data]);
  const errorTimes = useMemo(() => items.filter((i) => activityKind(i.event) === "error").map((i) => Date.parse(i.event.time)), [items]);
  // Where the session lies, so the replay reads only that stretch of the range.
  const firstSeen = current?.first_seen, lastSeen = current?.last_seen;
  const where = useMemo(() => {
    const since = firstSeen ? Date.parse(firstSeen) : NaN, until = lastSeen ? Date.parse(lastSeen) : NaN;
    return Number.isFinite(since) && Number.isFinite(until) ? { since, until } : undefined;
  }, [firstSeen, lastSeen]);
  const jump = (t: number) => setSeek((prev) => ({ t, n: (prev?.n ?? 0) + 1 }));
  return <SidePanel label={`Session ${session}`} onClose={onClose} xwide={recorded === true} header={<div><small className="muted">Browser session{current ? ` · ${current.app}` : ""}</small><h3 className="obs-panel-title"><code>{session}</code></h3></div>}>
    {error ? <LoadError message={error} /> : !data ? <Skeleton lines={6} /> : <div className="obs-page">
      {current && <div className="obs-session-facts">
        <span className="obs-session-fact"><span className="obs-meta-logos">{current.browser && <BrowserLogo name={current.browser} size={14} />}{current.os && <SystemLogo name={current.os} size={14} />}</span>{current.browser || "Unknown browser"}{current.os ? ` on ${current.os}` : ""}</span>
        <span className="obs-session-fact">{clock(current.first_seen)} – {new Date(current.last_seen).toLocaleTimeString("en-GB")}<small className="muted"> · {span(Date.parse(current.last_seen) - Date.parse(current.first_seen))}</small></span>
        <span className="obs-session-fact"><strong>{current.events}</strong> activities</span>
        <span className={`obs-session-fact${current.errors ? " is-bad" : ""}`}><strong>{current.errors}</strong> JS errors</span>
        <span className={`obs-session-fact${current.failed_requests ? " is-bad" : ""}`}><strong>{current.failed_requests}</strong> failed requests</span>
      </div>}
      <div className={`obs-playback${recorded ? " has-replay" : ""}`}><div className="obs-playback-inner">
        <div className="obs-playback-player"><WebReplay api={api} workspace={workspace} range={range} session={session} where={where} seekTo={seek} errorTimes={errorTimes} onRecorded={setRecorded} onClock={setPlayhead} /></div>
        <SessionActivity items={items} recorded={recorded === true} clock={playhead} onJump={jump} onTrace={onTrace} />
      </div></div>
    </div>}
  </SidePanel>;
}

const ACTIVITY_FILTERS: Array<{ key: "all" | ActivityKind; label: string }> = [
  { key: "all", label: "All" }, { key: "error", label: "Errors" }, { key: "request", label: "Requests" }, { key: "page", label: "Pages" }, { key: "resource", label: "Resources" },
];

/** The session's activity next to the replay: filterable, resource bursts folded, the row at the playhead marked and kept in view. */
function SessionActivity({ items, recorded, clock, onJump, onTrace }: { items: TimelineItem[]; recorded: boolean; clock?: ReplayClock; onJump: (t: number) => void; onTrace: (id: string) => void }) {
  const [filter, setFilter] = useState<"all" | ActivityKind>("all");
  const [open, setOpen] = useState<Set<number>>(new Set());
  const [follow, setFollow] = useState(true);
  const list = useRef<HTMLOListElement>(null);
  const counts = useMemo(() => {
    const m = new Map<string, number>([["all", items.length]]);
    for (const i of items) { const k = activityKind(i.event); m.set(k, (m.get(k) ?? 0) + 1); }
    return m;
  }, [items]);
  const shown = useMemo(() => filter === "all" ? items : items.filter((i) => activityKind(i.event) === filter), [items, filter]);
  const rows = useMemo(() => filter === "all" ? foldResourceRuns(shown) : shown.map((item) => ({ type: "item" as const, item })), [shown, filter]);
  // The last row at or before the playhead.
  const currentRow = useMemo(() => {
    if (!clock) return -1;
    let hit = -1;
    rows.forEach((row, i) => { const t = Date.parse((row.type === "item" ? row.item : row.items[0]).event.time); if (t <= clock.at) hit = i; });
    return hit;
  }, [rows, clock]);
  useEffect(() => {
    if (!follow || !clock?.playing || currentRow < 0) return;
    const el = list.current?.querySelector<HTMLElement>(`[data-row="${currentRow}"]`);
    const box = list.current;
    if (el && box) box.scrollTo({ top: el.offsetTop - box.clientHeight / 3, behavior: "smooth" });
  }, [currentRow, follow, clock?.playing]);

  const row = (item: TimelineItem, key: string, index: number, pagePrev?: string, nested = false) => {
    const e = item.event, kind = activityKind(e), t = Date.parse(e.time);
    const page = e.page ? pathOf(e.page) : "";
    const body = <>
      <span className="obs-act-time">{new Date(e.time).toLocaleTimeString("en-GB")}</span>
      <span className={`obs-act-dot is-${kind}`} aria-hidden="true" />
      <span className="obs-act-main">
        <span className="obs-act-head"><strong>{eventLabel(e)}</strong>{item.times > 1 && <span className="obs-chip" title={e.kind === "exception" ? `${item.times} times in this run of errors; the time is the first` : `${item.times} identical events in a row; the time is the first`}>×{item.times}</span>}
          {e.status ? <span className={`obs-status${e.status >= 400 ? " is-bad" : " is-ok"}`}>{e.status}</span> : null}
          {e.duration_ms !== undefined && <small className="muted obs-act-ms">{item.times > 1 && item.minMs !== undefined && item.maxMs !== undefined && item.maxMs - item.minMs >= 1 ? `${ms(item.minMs)}–${ms(item.maxMs)}` : ms(e.duration_ms)}</small>}</span>
        {e.detail ? <code className="obs-act-detail" title={e.detail}>{e.detail}</code> : e.kind === "exception" && e.message && <code className="obs-act-detail obs-clamp-3" title={e.message}>{e.message}</code>}
        {page && page !== pagePrev && !nested && <small className="muted obs-act-page">{page}</small>}
      </span>
    </>;
    return <li key={key} data-row={nested ? undefined : index} className={`obs-act is-${kind}${!nested && index === currentRow ? " is-current" : ""}${nested ? " is-nested" : ""}`}>
      {recorded ? <button type="button" className="obs-act-seek" title="Play the replay from here" onClick={() => onJump(t)}>{body}</button> : <div className="obs-act-seek">{body}</div>}
      {e.trace_id && <button type="button" className="obs-link obs-act-trace" onClick={() => onTrace(e.trace_id)}>Trace</button>}
    </li>;
  };

  let lastPage = "";
  return <section className="obs-activity" aria-label="Session activity">
    <div className="obs-activity-head">
      <div className="obs-activity-filters" role="group" aria-label="Show">{ACTIVITY_FILTERS.filter((f) => f.key === "all" || (counts.get(f.key) ?? 0) > 0).map((f) =>
        <button key={f.key} type="button" aria-pressed={filter === f.key} className={`obs-activity-filter${f.key === "error" ? " is-error" : ""}`} onClick={() => setFilter(f.key)}>{f.label}<span>{counts.get(f.key) ?? 0}</span></button>)}</div>
      {recorded && <label className="obs-activity-follow"><input type="checkbox" checked={follow} onChange={(e) => setFollow(e.currentTarget.checked)} /> Follow replay</label>}
    </div>
    {!rows.length ? <p className="muted obs-empty">{items.length ? "Nothing of this kind in the session." : "No session activity in this range."}</p> : <ol ref={list} className="obs-activity-list">{rows.map((r, i) => {
      if (r.type === "item") { const out = row(r.item, `${r.item.event.time}/${i}`, i, lastPage); lastPage = r.item.event.page ? pathOf(r.item.event.page) : lastPage; return out; }
      const first = r.items[0].event, isOpen = open.has(i);
      const slow = Math.max(...r.items.map((x) => x.maxMs ?? x.event.duration_ms ?? 0));
      const count = r.items.reduce((n, x) => n + x.times, 0);
      return <li key={`res/${first.time}/${i}`} data-row={i} className={`obs-act is-resource is-group${i === currentRow ? " is-current" : ""}`}>
        <button type="button" className="obs-act-seek" aria-expanded={isOpen} onClick={() => setOpen((prev) => { const next = new Set(prev); if (next.has(i)) next.delete(i); else next.add(i); return next; })}>
          <span className="obs-act-time">{new Date(first.time).toLocaleTimeString("en-GB")}</span>
          <span className="obs-act-dot is-resource" aria-hidden="true" />
          <span className="obs-act-main"><span className="obs-act-head"><ChevronRight size={14} className={`obs-act-chev${isOpen ? " is-open" : ""}`} aria-hidden="true" /><strong>{count} resources loaded</strong>{slow > 0 && <small className="muted obs-act-ms">slowest {ms(slow)}</small>}</span></span>
        </button>
        {isOpen && <ol className="obs-activity-sub">{r.items.map((x, j) => row(x, `${x.event.time}/${i}/${j}`, i, undefined, true))}</ol>}
      </li>;
    })}</ol>}
    <p className="muted obs-activity-note">Up to the 300 latest activities.{recorded ? " Pick a row to play the replay from there." : recorded === false ? " This session has no replay: set rum.replay.enabled: true in the frontend's chart values (Manage Observability › Setup › Web RUM shows the block), or the session started before replay was on." : ""}</p>
  </section>;
}
