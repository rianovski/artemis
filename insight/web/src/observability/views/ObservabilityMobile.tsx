import { useContext, useEffect, useMemo, useRef, useState } from "react";
import type { ObsIssueStatus, ObsMobileIssue, ObsMobileIssueDetail, ObsMobileIssues } from "../api/observability.ts";
import { MOBILE_ISSUE_KINDS, aroundRange, mobileIssueBadges, mobileIssueCounts, mobileIssueSeed, mobileIssueTitle, sortMobileIssues } from "../domain/observabilityMobileIssues.ts";
import { Spark } from "./ObservabilityApm.tsx";
import { DiagnosisCard, StackView } from "./observabilityErrorParts.tsx";
import { useObsNav } from "./observabilityEntity.tsx";
import type { ObservedIncident } from "./ObservabilityIncident.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObservabilityApi, ObsMobile, ObsMobileBreakdown, ObsMobileCounts, ObsMobileExplorerQuery, ObsMobileSummary, ObsMobileEvent, ObsMobileFacets, ObsMobileInsight, ObsMobileSession, ObsWorkspace } from "../api/observability.ts";
import { EmptyState, Stat, TimeChart, ms, usePageData, LoadError } from "./observabilityShared.tsx";
import { MobileSetup, ObsCanManage } from "./ObservabilitySetupGuide.tsx";
import { setupLink } from "../domain/observabilitySetupCatalog.ts";
import { FacetPanel, InfoTip, ObsTimeContext, QueryBar, Segmented, SidePanel, Tabs, type Facet, type PanelSteps } from "./observabilityKit.tsx";
import { Icon } from "../components/Icon.tsx";
import { formatQuery, parseQuery } from "../domain/observabilityQuery.ts";
import type { Delta } from "../domain/observabilityCompare.ts";
import { countDelta, hasTerm, mobileSuggestions, narrowTo, previousLabel, shareDelta } from "../domain/observabilityMobileFilter.ts";
import { RankList, TraceLink } from "./ObservabilityTelemetry.tsx";
import { useUrlFilter } from "./observabilityUrl.ts";
import { MobileReplay } from "./ObservabilityMobileReplay.tsx";
import { MobileSummary, MobileVitalPanel } from "./ObservabilityMobileSummary.tsx";
import { MobileExplorerView } from "./ObservabilityMobileExplorer.tsx";
import { ownKey } from "../domain/observabilityMobileExplorer.ts";
import { countryNameOf } from "./mobileCountry.ts";
import { Chip, Recordings, SessionChips, UserChip, markWatched, when } from "./ObservabilityMobileRecordings.tsx";
import { AndroidLogo, AppleLogo, ControlMark, PersonMark, PhoneMark, ReactLogo } from "./mobileBrand.tsx";
import { platformOf, roughly, sessionStory } from "../domain/mobileRecordings.ts";
import { isError, isFailedCall } from "../domain/mobileTroubleshoot.ts";
import { DeviceTab, ErrorsTab, FailureCard, NetworkTab } from "./ObservabilityMobileSessionTabs.tsx";
import { Paged } from "../components/Pager.tsx";

// Mobile apps' sessions, crashes, ANRs, screens, GraphQL calls, journeys and
// releases, from the Artemis Mobile SDK (docs/mobile-monitoring.md), with a
// wireframe replay per session. Crash-free is the share of sessions that did
// not crash; below 99% it warns and below 95% it is bad.
type Props = { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number; onTrace: (id: string) => void;
  onIncident?: (seed: ObservedIncident) => void; onInvestigate?: (seed: ObservedIncident) => void };

type Tab = "overview" | "explorer" | "crashes" | "performance" | "network" | "journeys" | "releases" | "devices" | "sessions";

const clock = (iso: string) => new Date(iso).toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" });
const percent = (value: number | null | undefined) => value === null || value === undefined ? "-" : `${(value * 100).toFixed(value === 1 ? 0 : 1)}%`;
const crashState = (value: number | null | undefined) => value === null || value === undefined ? undefined : value < .95 ? "bad" as const : value < .99 ? "warn" as const : undefined;
const duration = (value: number | null | undefined) => value === null || value === undefined ? "-" : ms(value);
const count = (value: number) => value.toLocaleString("en-GB");

/** "ID" → "Indonesia"; the code itself when the browser cannot name it. */
export const countryName = countryNameOf;

/** Where a session was, most precise first. */
function placeOf(s: ObsMobileSession): string {
  return s.city ? [s.city, s.region].filter(Boolean).join(", ") : countryName(s.country);
}

const INSTALL_SOURCES: Record<string, string> = { "com.android.vending": "Google Play", sideload: "Sideloaded or MDM" };

const KIND_LABELS: Record<string, string> = {
  app_start: "App start", screen: "Screen", crash: "Crash", error: "Error", request: "Request", session: "Session", anr: "ANR", freeze: "Freeze",
  exit: "App exit", memory_warning: "Memory warning", action: "Tap", network: "Network change", vitals: "Device vitals",
  journey: "Journey step", custom: "Custom event",
};

const FIELD_LABELS: Record<string, string> = {
  ttid_ms: "Shown in", ttfd_ms: "Fully drawn in", time_spent_ms: "Time on screen", frames_slow: "Slow frames", frames_frozen: "Frozen frames",
  start_type: "Start", phase_application_ms: "Application", phase_first_frame_ms: "First frame", action_target: "Target", frustration: "Frustration",
  graphql_outcome: "GraphQL", graphql_error_code: "Error code", network_type: "Network", error_type: "Error", anr_source: "Detected by",
  exit_reason: "Reason", outcome: "Outcome", event: "Event", offline_ms: "Offline for",
  battery_level: "Battery", thermal: "Heat", user_name: "User", user_email: "Email",
};
const MS_FIELDS = new Set(["ttid_ms", "ttfd_ms", "time_spent_ms", "phase_application_ms", "phase_first_frame_ms", "offline_ms"]);

/** Adds key:value to the page's filter (or takes it away again). */
type Pick = (key: string, value: string) => void;

/** A value that narrows the page to itself when clicked, as Datadog's facet values do. */
function Pickable({ k, v, pick, search, children }: { k: string; v: string; pick?: Pick; search?: string; children?: React.ReactNode }) {
  if (!pick || !v || v === "Unknown") return <>{children ?? (v || "-")}</>;
  const on = search !== undefined && hasTerm(search, k, v);
  return <button type="button" className={`obs-link obs-pick${on ? " is-on" : ""}`} title={on ? `Remove the filter ${k}:${v}` : `Show only ${k}:${v}`} onClick={() => pick(k, v)}>{children ?? v}</button>;
}

/** The change against the period before, under a stat's number. */
function MobileDelta({ delta, range }: { delta: Delta | null; range: string }) {
  if (!delta) return null;
  const label = previousLabel(range);
  return <small className={`obs-delta is-${delta.tone}`} title={`Against the ${label}`}>
    <span aria-hidden="true">{delta.arrow}</span> {delta.text}<span className="obs-sr-only"> {delta.arrow === "▲" ? "up" : delta.arrow === "▼" ? "down" : "unchanged"} against the {label}</span>
    <span className="muted" aria-hidden="true"> vs prev.</span>
  </small>;
}

function Breakdown({ title, rows, name = (n) => n, facet, pick, search }: { title: string; rows: ObsMobileBreakdown[]; name?: (value: string) => string; facet?: string; pick?: Pick; search?: string }) {
  return <div className="table-wrap aira-analytics-table-shell"><table className="aira-analytics-table obs-table">
    <thead><tr><th>{title}</th><th className="num">Sessions</th><th className="num">Crashes</th><th className="num">Crash-free</th></tr></thead>
    <tbody>{rows.map((row) => <tr key={row.name} className={`obs-event-row is-${crashState(row.crash_free) ?? "ok"}`}>
      <td className="obs-break">{facet ? <Pickable k={facet} v={row.name} pick={pick} search={search}>{name(row.name)}</Pickable> : name(row.name)}</td><td className="num">{count(row.sessions)}</td><td className="num">{count(row.crashes)}</td><td className="num">{percent(row.crash_free)}</td>
    </tr>)}</tbody>
  </table></div>;
}

function AudienceTable({ title, rows, name, facet, pick, search }: { title: string; rows: ObsMobileBreakdown[]; name?: (value: string) => string; facet?: string; pick?: Pick; search?: string }) {
  return rows.length ? <Breakdown title={title} rows={rows} name={name} facet={facet} pick={pick} search={search} /> : <p className="muted obs-empty">No {title.toLowerCase()} reported yet.</p>;
}

/** How a facet's values read on the page; the search keeps the raw value. */
function facetLabels(key: string, values: string[]): Record<string, string> | undefined {
  const name = key === "country" ? countryName : key === "network" ? (n: string) => n === "wifi" ? "Wi-Fi" : n === "cellular" ? "Cellular" : n
    : key === "install_source" ? (n: string) => INSTALL_SOURCES[n] ?? n : key === "device.type" ? (n: string) => n === "tablet" ? "Tablet" : n === "phone" ? "Phone" : n : null;
  return name ? Object.fromEntries(values.map((value) => [value, name(value)])) : undefined;
}

function Fields({ fields }: { fields?: Record<string, string> }) {
  if (!fields) return null;
  const shown = Object.entries(fields).filter(([key]) => FIELD_LABELS[key] || key.startsWith("custom_"));
  if (!shown.length) return null;
  return <small className="muted obs-block obs-break">{shown.map(([key, value]) => `${FIELD_LABELS[key] ?? key.replace(/^custom_/, "")}: ${MS_FIELDS.has(key) && Number.isFinite(Number(value)) ? ms(Number(value)) : value}`).join(" · ")}</small>;
}

function Stack({ stack, state }: { stack?: string; state?: string }) {
  if (!stack) return null;
  return <details className="obs-mobile-stack"><summary>Stack trace{state === "pending" ? " (symbolicating, refresh in a minute)" : state === "missing" ? " (unreadable: no R8 mapping or dSYM for this build)" : ""}</summary><pre>{stack}</pre></details>;
}

function EventRows({ events, onTrace, onSession }: { events: ObsMobileEvent[]; onTrace: (id: string) => void; onSession?: (id: string, app: string) => void }) {
  return <div className="table-wrap aira-analytics-table-shell"><table className="aira-analytics-table obs-table">
    <thead><tr><th>Time</th><th>Event</th><th>Screen</th><th className="num">Status</th><th className="num">Duration</th>{onSession && <th>Session</th>}<th>Trace</th></tr></thead>
    <tbody>{events.map((e, index) => <tr key={`${e.time}/${index}`} className={`obs-event-row is-${e.kind === "crash" || e.kind === "anr" || (e.status ?? 0) >= 500 ? "bad" : e.kind === "error" || (e.status ?? 0) >= 400 || e.fields?.graphql_outcome === "error" ? "warn" : "ok"}`}>
      <td className="obs-nowrap">{clock(e.time)}</td>
      <td><strong>{KIND_LABELS[e.kind] ?? e.kind}</strong>{e.detail && <small className="muted obs-block obs-break"><code>{e.detail}</code></small>}{e.message && <small className="obs-block obs-break">{e.message}</small>}
        <Fields fields={e.fields} /><Stack stack={e.stack} state={e.deobfuscated} /></td>
      <td className="obs-break">{e.screen || "-"}</td>
      <td className="num">{e.status || ""}</td>
      <td className="num">{e.duration_ms === undefined ? "" : ms(e.duration_ms)}</td>
      {onSession && <td>{e.session ? <button type="button" className="obs-link obs-mono" onClick={() => onSession(e.session, e.app)}>{e.session.slice(0, 10)}</button> : "-"}</td>}
      <td><TraceLink id={e.trace_id} onTrace={onTrace} /></td>
    </tr>)}</tbody>
  </table></div>;
}

type Side = "details" | "network" | "errors" | "device" | "attributes";
const SIDES: ReadonlyArray<readonly [Side, string]> = [["details", "Details"], ["network", "Network"], ["errors", "Errors"], ["device", "Device"], ["attributes", "Attributes"]];
/** The count a side tab shows: calls, failures, device reports. */
function sideCount(side: Side, events: ObsMobileEvent[]): number {
  if (side === "network") return events.filter((e) => e.kind === "request").length;
  if (side === "errors") return events.filter((e) => isError(e) || isFailedCall(e)).length;
  return 0;
}

/**
 * One session on its own page, as Datadog's replay: the player on a black
 * stage, and beside it who it was, chips for what it ran on, a summary, the
 * issues it met and its events by screen. Escape or the arrow goes back.
 */
function ReplayPage({ api, workspace, range, tick, onTrace, session, app, summary, onClose, onIssues }: Props & { session: string; app: string; summary?: ObsMobileSession; onClose: () => void; onIssues: (session: string) => void }) {
  const { data, error } = usePageData<ObsMobile>(() => api.mobile(workspace.cluster, workspace.project, range, app || undefined, session), [api, workspace.cluster, workspace.project, range, tick, app, session]);
  const [side, setSide] = useState<Side>("details");
  const [story, setStory] = useState(true);
  const [copied, setCopied] = useState(false);
  const back = useRef<HTMLButtonElement>(null);
  const s = summary ?? data?.session_list[0];
  useEffect(() => { markWatched(session); }, [session]);
  useEffect(() => {
    back.current?.focus();
    const before = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    const esc = (e: KeyboardEvent) => { if (e.key === "Escape" && !document.fullscreenElement) onClose(); };
    document.addEventListener("keydown", esc);
    return () => { document.body.style.overflow = before; document.removeEventListener("keydown", esc); };
  }, [onClose]);
  const share = async () => {
    try { await navigator.clipboard.writeText(window.location.href); setCopied(true); window.setTimeout(() => setCopied(false), 2000); } catch { setCopied(false); }
  };
  const issues = s ? s.crashes + s.anrs + s.errors + s.failed_requests : 0;
  const env = s?.attributes?.env ?? s?.attributes?.environment;
  const details = s && <div className="obs-dd-detail">
    <div className="obs-dd-detail-top"><UserChip s={s} /><span className="muted">{when(s.first_seen)}</span></div>
    <p className="obs-dd-lasting"><PhoneMark size={16} /><strong>Mobile visit</strong> {data?.session_list[0]?.replay || s.replay ? "recorded for" : "lasted"} <span className="obs-dd-badge">{roughly(s.duration_ms)}</span></p>
    <div className="obs-dd-chips">
      {s.frustrations > 0 && <Chip title={`${s.frustrations} rage or error taps`}><span className="obs-dd-frown" aria-hidden="true">☹</span> user got frustrated</Chip>}
      <Chip><span className="obs-dd-chip-key">service:</span>{s.app}</Chip>
      {env && <Chip><span className="obs-dd-chip-key">env:</span>{env}</Chip>}
    </div>
    <SessionChips s={s} />
    {userOf(s) && <div className="obs-dd-chips"><Chip><PersonMark /> {userOf(s)}</Chip></div>}
    {data && <section className="obs-dd-story">
      <button type="button" className="obs-dd-story-head" aria-expanded={story} onClick={() => setStory(!story)}><ControlMark name="sparkle" size={14} /> Session summary<Icon name="chevron" className={story ? "is-up" : "is-down"} /></button>
      {story && <><p>{sessionStory(s, data.events)}</p><small className="muted">Written from this session's events.</small></>}
    </section>}
    <div className="obs-dd-diag">
      <span><svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.8"><path d="M4 20V10M10 20V4M16 20v-7M22 20H2" /></svg> Health check —</span>
      {issues ? <span className="obs-dd-issues"><span aria-hidden="true">!</span>{issues} {issues === 1 ? "issue" : "issues"}</span> : <span className="obs-dd-noissue">No issues</span>}
      <span className="obs-dd-spacer" />
      {issues > 0 && <button type="button" className="obs-dd-linkbtn" onClick={() => onIssues(session)}>See these issues <ControlMark name="external" size={14} /></button>}
    </div>
    {issues > 0 && <p className="obs-dd-diag-parts muted">{[s.crashes && `${s.crashes} crash${s.crashes > 1 ? "es" : ""}`, s.anrs && `${s.anrs} ANR${s.anrs > 1 ? "s" : ""}`, s.errors && `${s.errors} error${s.errors > 1 ? "s" : ""}`, s.failed_requests && `${s.failed_requests} failed call${s.failed_requests > 1 ? "s" : ""}`].filter(Boolean).join(" · ")}</p>}
  </div>;
  return <div className="obs-dd-page" role="dialog" aria-modal="true" aria-label={`Replay of session ${session}`}>
    <header className="obs-dd-page-head">
      <button type="button" ref={back} className="obs-dd-back" onClick={onClose} aria-label="Back to the session list" title="Back (Esc)"><ControlMark name="back" /></button>
      <div className="obs-dd-page-title"><strong>{s ? userOf(s) || "Anonymous user" : "Session"}</strong><span className="muted obs-mono">{app} · {session.slice(0, 12)}</span></div>
      <span className="obs-dd-spacer" />
      <button type="button" className="obs-dd-outline" onClick={() => void share()}><ControlMark name="share" size={16} />{copied ? "Link copied" : "Share"}</button>
      <div className="obs-dd-side-tabs" role="tablist" aria-label="Beside the replay">
        {SIDES.map(([id, label]) => { const n = data ? sideCount(id, data.events) : 0;
          return <button key={id} type="button" role="tab" aria-selected={side === id} className={side === id ? "active" : ""} onClick={() => setSide(id)}>{label}{n > 0 && <span className={`obs-tab-count${id === "errors" ? " is-bad" : ""}`}>{n}</span>}</button>; })}
      </div>
    </header>
    {error ? <LoadError message={error} /> : !data ? <div className="obs-dd-page-body"><Skeleton lines={8} /></div>
      : <MobileReplay tall api={api} workspace={workspace} range={range} app={app || s?.app || ""} session={session} events={data.events}
        onTrace={(id) => { onClose(); onTrace(id); }} hideEvents={side !== "details"}
        aside={(c) => side === "details" ? <>{details}<FailureCard c={c} onTrace={(id) => { onClose(); onTrace(id); }} /></>
          : side === "network" ? <NetworkTab c={c} onTrace={(id) => { onClose(); onTrace(id); }} />
          : side === "errors" ? <ErrorsTab c={c} onTrace={(id) => { onClose(); onTrace(id); }} />
          : side === "device" ? <DeviceTab c={c} />
          : s ? <div className="obs-dd-detail"><SessionFacts session={s} /></div> : null} />}
  </div>;
}

/** The app's logo in the header: React Native's when its views say so, else the OS's. */
function AppMark({ sessions }: { sessions: ObsMobileSession[] }) {
  if (sessions.some((s) => s.framework === "react-native")) return <ReactLogo size={18} />;
  const platforms = new Set(sessions.map((s) => platformOf(s.os)));
  if (platforms.size === 1 && platforms.has("ios")) return <AppleLogo size={18} />;
  if (platforms.size === 1 && platforms.has("android")) return <AndroidLogo size={18} />;
  return <PhoneMark size={18} />;
}

function userOf(s: ObsMobileSession): string {
  return s.user_name || s.user_email || s.user || "";
}

function attributeLabel(key: string): string {
  const words = key.replace(/[_.-]+/g, " ").trim();
  return words ? words[0].toUpperCase() + words.slice(1) : key;
}

function SessionFacts({ session: s }: { session: ObsMobileSession }) {
  const facts: [string, string | undefined][] = [
    ["Location", [s.city, s.region, countryName(s.country)].filter(Boolean).join(", ") || undefined],
    ["Time zone", s.timezone], ["Language", s.locale],
    ["Device", [s.manufacturer, s.device].filter(Boolean).join(" ") || undefined],
    ["Device type", s.device_type === "tablet" ? "Tablet" : s.device_type === "phone" ? "Phone" : s.device_type],
    ["Screen", [s.resolution, s.density].filter(Boolean).join(" · ") || undefined],
    ["OS", s.os || undefined], ["CPU", s.cpu],
    ["Network", [s.network === "wifi" ? "Wi-Fi" : s.network === "cellular" ? "Cellular" : s.network, s.carrier].filter(Boolean).join(" · ") || undefined],
    ["Installed from", s.install_source ? INSTALL_SOURCES[s.install_source] ?? s.install_source : undefined],
    ["User", s.user_name], ["Email", s.user_email], ["User id", s.user],
    ...Object.entries(s.attributes ?? {}).sort(([a], [b]) => a.localeCompare(b)).map(([key, value]): [string, string] => [attributeLabel(key), value]),
  ];
  const shown = facts.filter(([, value]) => value);
  if (!shown.length) return null;
  return <dl className="obs-mobile-facts">{shown.map(([label, value]) => <div key={label}><dt>{label}</dt><dd className="obs-break">{value}</dd></div>)}</dl>;
}

function Insights({ insights, onGo }: { insights: ObsMobileInsight[]; onGo: (tab: Tab) => void }) {
  if (!insights.length) return <p className="muted obs-empty">Nothing needs attention in this range.</p>;
  return <ul className="obs-mobile-insights">
    {insights.map((i, n) => <li key={`${i.kind}/${n}`} className={`is-${i.severity === "critical" ? "bad" : i.severity === "warning" ? "warn" : "ok"}`}>
      <div><strong>{i.title}</strong><small className="muted obs-block">{i.detail}</small></div>
      <button type="button" className="secondary-button" onClick={() => onGo(i.tab as Tab)}>Open</button>
    </li>)}
  </ul>;
}

function Section({ title, note, children }: { title: string; note?: string; children: React.ReactNode }) {
  return <div className="obs-section"><div className="aira-analytics-section-heading"><div><h3>{title}</h3>{note && <p className="muted">{note}</p>}</div></div>{children}</div>;
}

function Table({ head, children }: { head: React.ReactNode; children: React.ReactNode }) {
  return <div className="table-wrap aira-analytics-table-shell"><table className="aira-analytics-table obs-table"><thead><tr>{head}</tr></thead><tbody>{children}</tbody></table></div>;
}

const ISSUE_STATUS_LABELS: Record<ObsIssueStatus, string> = { open: "Open", ignored: "Ignored", resolved: "Resolved" };
const ISSUE_BREAKDOWNS: Record<string, string> = { version: "Version", os: "OS", device: "Device", screen: "Screen", country: "Country" };

const versionsOf = (i: ObsMobileIssue) => i.first_version === i.latest_version ? i.first_version : `${i.first_version || "?"} → ${i.latest_version || "?"}`;

function IssueBadges({ issue }: { issue: ObsMobileIssue }) {
  const badges = mobileIssueBadges(issue);
  if (!badges.length) return null;
  return <span className="obs-chip-row is-inline">{badges.map((b) => <span key={b.text} className={`obs-chip is-${b.tone === "info" ? "info" : b.tone}`}>{b.text}</span>)}</span>;
}

/** Mobile M4: crashes, ANRs and handled errors grouped by cause. */
function MobileIssueList({ data, error, status, onStatus, onOpen, selected }: { data: ObsMobileIssues | null; error: string; status: ObsIssueStatus | "all"; onStatus: (s: ObsIssueStatus | "all") => void; onOpen: (id: string) => void; selected?: string }) {
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={5} />;
  const counts = mobileIssueCounts(data.issues);
  const shown = sortMobileIssues(data.issues.filter((i) => status === "all" || i.status === status));
  const anonymous = data.issues.some((i) => i.users === null);
  return <div className="obs-section">
    {data.truncated && <p className="notice">This range held more failures than are read at once; counts cover the newest part of it.</p>}
    <div className="obs-table-toolbar">
      <Segmented value={status} onChange={onStatus} label="Issue status"
        options={[["open", "Open", counts.open], ["ignored", "Ignored", counts.ignored], ["resolved", "Resolved", counts.resolved], ["all", "All", data.issues.length]]} />
      <span className="obs-toolbar-meta"><span>{shown.length} {shown.length === 1 ? "issue" : "issues"}</span>
        <InfoTip label="How issues are grouped" text="Crashes, ANRs and handled errors with one cause: the same type, the message without its numbers and ids, and the innermost frame of the app's own code. People are counted from the user each session names." /></span>
    </div>
    {!shown.length ? <p className="muted obs-empty">{data.issues.length ? "No issues with this status." : "No crashes, ANRs or errors in this range."}</p>
      : <Paged rows={shown} reset={status}>{(page, pager) => <><div className="table-wrap aira-analytics-table-shell"><table className="aira-analytics-table obs-table obs-issues obs-mobile-issues" data-own-filter="">
        <thead><tr><th>Issue</th><th className="num">Count</th>
          <th className="num">People{anonymous && <InfoTip label="Why People can be empty" text="People is blank when the app does not say who is signed in (the SDK's setUser)." />}</th><th className="obs-wide-col">Last seen</th></tr></thead>
        <tbody>{page.map((i) => <tr key={i.id} aria-selected={i.id === selected} className={`obs-row-open obs-issue is-${i.status}`} onClick={() => onOpen(i.id)}>
          <td><span className={`obs-health-dot is-${i.status === "resolved" ? "ok" : i.status === "ignored" ? "idle" : i.kind === "error" ? "warn" : "bad"}`} role="img" aria-label={ISSUE_STATUS_LABELS[i.status]} />
            <button type="button" className="obs-link obs-issue-title" title={i.message || undefined} onClick={(e) => { e.stopPropagation(); onOpen(i.id); }}><strong>{mobileIssueTitle(i)}</strong></button>
            <small className="muted obs-block obs-issue-context">{MOBILE_ISSUE_KINDS[i.kind]} · {i.app}{versionsOf(i) && ` · ${versionsOf(i)}`}<IssueBadges issue={i} /></small></td>
          <td className="num"><span className="obs-count-trend"><Spark points={i.points} /><strong>{count(i.count)}</strong></span><small className="muted obs-block">{count(i.sessions)} sessions</small></td>
          <td className="num">{i.users === null ? <span className="muted">-</span> : count(i.users)}</td>
          <td className="obs-nowrap obs-wide-col">{clock(i.last_seen)}</td>
        </tr>)}</tbody>
      </table></div>{pager}</>}</Paged>}
  </div>;
}

function IssueBreakdownCards({ rows, label }: { rows: Array<{ key: string; values: Array<{ name: string; count: number }> }>; label: (key: string) => string }) {
  return <div className="obs-breakdowns">{rows.map((b) => { const max = Math.max(1, ...b.values.map((v) => v.count)); return <section key={b.key} className="card obs-breakdown">
    <h4>{label(b.key)}</h4>
    <ol className="obs-toplist">{b.values.slice(0, 6).map((v) => <li key={v.name}><span title={v.name}>{b.key === "country" ? countryName(v.name) : v.name}</span>
      <span className="obs-toplist-bar"><span style={{ width: `${(v.count / max) * 100}%` }} /></span><strong>{Math.round(v.count)}</strong></li>)}</ol>
  </section>; })}</div>;
}

function MobileIssuePanel({ api, workspace, range, onTrace, onIncident, onInvestigate, id, app, search, onClose, onChanged, onSession, steps }: Props & {
  id: string; app: string; search: string; onClose: () => void; onChanged: () => void; onSession: (id: string, app: string) => void; steps?: PanelSteps;
}) {
  const [reload, setReload] = useState(0);
  const [busy, setBusy] = useState(false);
  const [replay, setReplay] = useState(false);
  const nav = useObsNav();
  const time = useContext(ObsTimeContext);
  const { data, error } = usePageData<{ detail: ObsMobileIssueDetail; can_edit: boolean }>(
    () => api.mobileIssue(workspace.cluster, workspace.project, range, id, app || undefined, search), [api, workspace.cluster, workspace.project, range, id, app, search, reload]);
  const issue = data?.detail.issue;
  const change = async (status: ObsIssueStatus) => {
    setBusy(true);
    try { await api.setIssueStatus(workspace.cluster, workspace.project, id, status); setReload((v) => v + 1); onChanged(); } finally { setBusy(false); }
  };
  const seed = issue ? mobileIssueSeed(issue) : null;
  const crashAt = data?.detail.breadcrumbs.at(-1)?.time;
  const backendErrors = crashAt && nav?.view && time ? () => { time.setRange(aroundRange(crashAt)); nav.view?.("errors"); } : undefined;
  return <SidePanel label="Mobile issue" onClose={onClose} steps={steps} header={<div className="obs-trace-head">
    <div className="obs-trace-crumbs"><span className={`obs-chip is-${issue?.kind === "error" ? "warn" : "bad"}`}>{issue ? MOBILE_ISSUE_KINDS[issue.kind] : "Issue"}</span><strong>{issue ? mobileIssueTitle(issue) : "Mobile issue"}</strong></div>
    {issue && <div className="obs-trace-meta"><span>{issue.app}</span>{issue.frame && <code>{issue.frame}</code>}</div>}
  </div>} actions={<>
    {data?.can_edit && issue && <label className="obs-pill-select"><span>Status</span><select aria-label="Issue status" value={issue.status} disabled={busy} onChange={(e) => void change(e.target.value as ObsIssueStatus)}>
      {(["open", "ignored", "resolved"] as const).map((s) => <option key={s} value={s}>{ISSUE_STATUS_LABELS[s]}</option>)}</select></label>}
    {onInvestigate && seed && <button type="button" className="btn btn-secondary" onClick={() => { onClose(); onInvestigate(seed); }}>Investigate</button>}
    {onIncident && seed && <button type="button" className="btn btn-secondary" onClick={() => { onClose(); onIncident(seed); }}>Create incident</button>}
  </>}>
    {error ? <LoadError message={error} /> : !data || !issue ? <Skeleton lines={8} /> : <div className="obs-page">
      {issue.message && <p className="obs-break">{issue.message}</p>}
      <IssueBadges issue={issue} />
      {(issue.regressed_in || (issue.status !== "open" && issue.status_by)) && <p className="muted">{issue.regressed_in
        ? `Resolved${issue.status_by ? ` by ${issue.status_by}` : ""}, then seen again in ${issue.regressed_in}: open again.`
        : `${ISSUE_STATUS_LABELS[issue.status]} by ${issue.status_by}${issue.status_at ? ` on ${clock(issue.status_at)}` : ""}.`}</p>}
      <DiagnosisCard type={issue.type} message={data.detail.samples[0]?.message || issue.message} />
      {issue.frame && <p className="obs-failed-line"><span className="muted">Failed in</span> <code>{issue.frame}</code></p>}
      <Section title="Stack trace" note={issue.deobfuscated === "pending" ? "Symbolicating: refresh in a minute." : issue.deobfuscated === "missing" ? "Unreadable: no R8 mapping or dSYM was published for this build." : undefined}>
        {data.detail.stack ? <StackView text={data.detail.stack} /> : <p className="muted obs-empty">This occurrence sent no stack.</p>}
      </Section>
      <div className="card-grid obs-stats">
        <Stat label="Occurrences" value={count(issue.count)} />
        <Stat label="Sessions" value={count(issue.sessions)} />
        <Stat label="People" value={issue.users === null ? "-" : count(issue.users)} note={issue.users === null ? "the app names nobody" : undefined} />
        <Stat label="First seen" value={clock(issue.first_seen)} note={issue.since_history ? "or earlier: events are kept 15 days" : issue.first_version ? `in ${issue.first_version}` : undefined} />
      </div>
      <TimeChart title="Occurrences" series={[{ name: issue.kind, points: issue.points }]} rangeKey={data.detail.range} format={(v) => String(Math.round(v))} integer />
      <IssueBreakdownCards rows={data.detail.breakdowns} label={(k) => ISSUE_BREAKDOWNS[k] ?? k} />
      {data.detail.attributes.length > 0 && <Section title="The app's attributes" note="Values of the app's own attributes on these occurrences.">
        <IssueBreakdownCards rows={data.detail.attributes} label={(k) => attributeLabel(k.replace(/^custom\./, ""))} />
      </Section>}
      {data.detail.users.length > 0 && <Section title="People affected" note="From the user each session names, most occurrences first.">
        <RankList title="People" rows={data.detail.users.map((u) => ({ name: u.name, count: u.count }))} empty="" />
      </Section>}
      <Section title="Breadcrumbs" note={`What session ${data.detail.breadcrumb_session?.slice(0, 10) ?? ""} did before it, oldest first; a failed call's trace opens the backend side.`}>
        {!data.detail.breadcrumbs.length ? <p className="muted obs-empty">The session left nothing else in this range.</p> : <EventRows events={data.detail.breadcrumbs} onTrace={onTrace} />}
        <div className="obs-chip-row">
          {data.detail.breadcrumb_session && <button type="button" className="btn btn-secondary" aria-expanded={replay} onClick={() => setReplay(!replay)}>{replay ? "Hide replay" : "Replay at the moment it failed"}</button>}
          {backendErrors && <button type="button" className="btn btn-secondary" onClick={backendErrors}>Backend errors around this time</button>}
        </div>
        {replay && data.detail.breadcrumb_session && <MobileReplay api={api} workspace={workspace} range={range} app={issue.app} session={data.detail.breadcrumb_session}
          events={data.detail.breadcrumbs} startAt={crashAt ? new Date(crashAt).getTime() : undefined} onTrace={onTrace} />}
      </Section>
      <Section title="Samples" note="The newest occurrences; a session opens its replay and events.">
        <Table head={<><th>Time</th><th>Version</th><th>Device</th><th>Screen</th><th>Person</th><th>Session</th></>}>
          {data.detail.samples.map((s, index) => <tr key={`${s.time}/${index}`}>
            <td className="obs-nowrap">{clock(s.time)}</td><td>{s.version || "-"}</td><td className="obs-break">{[s.device, s.os].filter(Boolean).join(" · ") || "-"}</td>
            <td className="obs-break">{s.screen || "-"}</td><td className="obs-break">{s.user || "-"}</td>
            <td>{s.session ? <button type="button" className="obs-link obs-mono" onClick={() => onSession(s.session, s.app)}>{s.session.slice(0, 10)}</button> : "-"}</td>
          </tr>)}
        </Table>
      </Section>
    </div>}
  </SidePanel>;
}

const WIDER: ReadonlyArray<readonly [string, string]> = [["24h", "Past 24 hours"], ["7d", "Past 7 days"], ["30d", "Past 30 days"]];

export function MobileTab(props: Props) {
  const { api, workspace, range, tick, onTrace } = props;
  // rp: the session open in the replay page, in the address so Share can link it.
  const [state, setState] = useUrlFilter<{ app?: string; tab?: Tab; q?: string; status?: ObsIssueStatus | "all"; issue?: string; vital?: string; ex?: ObsMobileExplorerQuery; rp?: { id: string; app: string } }>("mobile", {});
  const open = state.rp ?? null;
  const setOpen = (rp: { id: string; app: string } | null) => setState({ ...state, rp: rp ?? undefined });
  const canManage = useContext(ObsCanManage);
  const [filtersOpen, setFiltersOpen] = useState(false);
  const app = state.app ?? "";
  const search = state.q ?? "";
  const tab: Tab = state.tab ?? "overview";
  const go = (next: Tab) => setState({ ...state, tab: next === "overview" ? undefined : next });
  const setSearch = (next: string) => setState({ ...state, q: next || undefined });
  const pick: Pick = (key, value) => setSearch(narrowTo(search, key, value));
  const parsed = useMemo(() => parseQuery(search), [search]);
  const { data, error } = usePageData<ObsMobile>(() => api.mobile(workspace.cluster, workspace.project, range, app || undefined, undefined, search), [api, workspace.cluster, workspace.project, range, tick, app, search]);
  // While the app sends nothing, only the main read follows the live beat (it shows when data
  // arrives); counts, issues, summary and facets would re-read four empty answers every beat.
  const quiet = !!data && !data.lines && !app && !search;
  const deps = [api, workspace.cluster, workspace.project, range, quiet ? -1 : tick, app, search];
  const counted = usePageData<ObsMobileCounts>(() => api.mobileCounts(workspace.cluster, workspace.project, range, app || undefined, search), deps);
  const [issueReload, setIssueReload] = useState(0);
  const issueData = usePageData<ObsMobileIssues>(() => api.mobileIssues(workspace.cluster, workspace.project, range, app || undefined, search), [...deps, issueReload]);
  const summaryData = usePageData<ObsMobileSummary>(() => api.mobileSummary(workspace.cluster, workspace.project, range, app || undefined, search), deps);
  const facetData = usePageData<ObsMobileFacets>(() => api.mobileFacets(workspace.cluster, workspace.project, range, app || undefined, search), deps);
  const facets: Facet[] = useMemo(() => (facetData.data?.facets ?? []).map((f) => ({
    key: f.key, label: f.measure === "events" ? `${f.label} (events)` : f.label, values: f.values, labels: facetLabels(f.key, f.values.map((x) => x.value)),
  })), [facetData.data]);
  const suggestions = useMemo(() => mobileSuggestions(facetData.data?.facets ?? []), [facetData.data]);
  const time = useContext(ObsTimeContext);
  const badSearch = [error, counted.error, facetData.error].includes("invalid search");
  const bar = <>
    <QueryBar value={search} onSubmit={setSearch} facets={suggestions} placeholder="version:2.4.1 -os:iOS user:budi*" />
    {badSearch && <p className="notice error">The search could not be read. Example: version:2.4.1 -os:iOS user:budi* custom.region:north</p>}
  </>;
  if (badSearch) return <div className="obs-page">{bar}</div>;
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={6} />;
  // An app that sent nothing in this range may still have reported recently (the server
  // names those from the log index): then the page offers a wider range, and the setup
  // guide is kept for an app that never reported.
  if (!data.lines && !app && !search) {
    if (data.recent_apps?.length) return <EmptyState kind="no-data" what="The app sent no sessions in this range, but it did in the past 30 days.">
      {time && <div className="obs-empty-actions">{WIDER.filter(([key]) => key !== range).map(([key, label]) =>
        <button key={key} type="button" className="btn btn-secondary" onClick={() => time.setRange(key)}>{label}</button>)}</div>}
    </EmptyState>;
    return <MobileSetup workspace={workspace} />;
  }
  const c = counted.data?.current, before = counted.data?.previous ?? null;
  const byVersion = new Map((counted.data?.versions ?? []).map((v) => [v.version, v]));
  const summary = open ? data.session_list.find((s) => s.id === open.id && s.app === open.app) : undefined;
  const openSession = (id: string, sessionApp: string) => setOpen({ id, app: sessionApp });
  // A mobile project is one app: the project picker already chose it, so a
  // second picker is shown only where the scope holds several apps.
  const ownProject = workspace.registered && workspace.kind === "mobile";
  const pickApp = data.apps.length > 1 || app !== "";
  // The six an investigation uses lead; Journeys, Releases and Devices sit under "More" (2026-11-13).
  const tabs: ReadonlyArray<readonly [Tab, string, number?]> = [
    ["overview", "Overview", data.insights.filter((i) => i.severity !== "info").length || undefined],
    ["crashes", "Issues", issueData.data ? mobileIssueCounts(issueData.data.issues).open || undefined : data.crash_groups.length || undefined],
    ["sessions", "Playback", data.session_list.length || undefined], ["explorer", "Explorer"], ["performance", "Performance"], ["network", "Network"],
    ["journeys", "Journeys"], ["releases", "Releases"], ["devices", "Devices & attributes"],
  ];
  const chosenFilters = parsed.terms.length;
  // ↑ / ↓ in an open issue walk the list it was opened from, in the order shown.
  const issueOrder = issueData.data ? sortMobileIssues(issueData.data.issues.filter((i) => (state.status ?? "open") === "all" || i.status === (state.status ?? "open"))) : [];
  const issueAt = state.issue ? issueOrder.findIndex((i) => i.id === state.issue) : -1;
  const issueSteps: PanelSteps | undefined = issueAt < 0 ? undefined : {
    onPrev: issueAt > 0 ? () => setState({ ...state, issue: issueOrder[issueAt - 1].id }) : undefined,
    onNext: issueAt < issueOrder.length - 1 ? () => setState({ ...state, issue: issueOrder[issueAt + 1].id }) : undefined,
    position: `${issueAt + 1} of ${issueOrder.length}`,
  };
  const dataNote = `${c ? `Numbers are counted over the whole range${counted.data?.covered_from ? ` from ${clock(counted.data.covered_from)} (events are kept 15 days)` : ""}. ` : ""}Lists come from the ${count(data.lines)} latest matching events${data.truncated ? ", the newest part of this range" : ""}.${counted.data?.distinct_capped ? " Some session counts were too many to count and show -." : ""}`;
  return <div className="obs-explorer obs-mobile-explorer">
    <div className={`obs-facet-sheet${filtersOpen ? " is-open" : ""}`} role={filtersOpen ? "dialog" : undefined} aria-modal={filtersOpen ? true : undefined} aria-label="Filters">
      <div className="obs-facet-sheet-head"><strong>Filters</strong><button type="button" className="btn btn-secondary" onClick={() => setFiltersOpen(false)}>Show results</button></div>
      <FacetPanel facets={facets} query={parsed} onChange={(next) => setSearch(formatQuery(next))} loading={!facetData.data && !facetData.error} />
    </div>
    <div className="obs-explorer-main obs-page">
    <div className="obs-dd-topbar">
      <span className="obs-dd-product"><span className="obs-dd-product-mark"><ControlMark name="play" size={11} /></span>Mobile Experience</span>
      <span className="obs-dd-app">
        <AppMark sessions={data.session_list} />
        {pickApp ? <label><span className="obs-sr">Mobile application</span><select aria-label="Mobile application" value={app} onChange={(e) => setState({ ...state, app: e.target.value || undefined })}>
          <option value="">All applications</option>{data.apps.map((name) => <option key={name} value={name}>{name}</option>)}
        </select></label> : <strong>{workspace.project_name || data.apps[0] || workspace.project}</strong>}
      </span>
      <Tabs label="Mobile views" value={tab} onChange={go} tabs={tabs} />
      <span className="obs-toolbar-meta"><InfoTip text={dataNote} label="How these numbers are counted" /></span>
    </div>
    <div className="obs-query-row obs-mobile-query">
      {bar}
      <button type="button" className="btn btn-secondary obs-filters-button" aria-expanded={filtersOpen} onClick={() => setFiltersOpen(true)}>Filters{chosenFilters > 0 && <span className="obs-tab-count">{chosenFilters}</span>}</button>
      {canManage && <a className="btn btn-secondary obs-icon-btn" href={setupLink("mobile", workspace)} title={ownProject ? "Keys and install steps for this app (Manage Observability › Setup)" : "Add an app (Manage Observability › Setup)"} aria-label={ownProject ? "Keys and install steps" : "Add an app"}><Icon name="more" /></a>}
    </div>
    {tab === "overview" && (c ? <div className="card-grid obs-stats">
      <Stat label="Crash-free sessions" value={percent(c.crash_free)} note={`${c.sessions === null ? "-" : count(c.sessions)} sessions · ${c.users === null ? "-" : count(c.users)} users`} state={crashState(c.crash_free)}
        delta={<MobileDelta range={range} delta={shareDelta(c.crash_free, before?.crash_free)} />} />
      <Stat label="ANR-free sessions" value={percent(c.anr_free)} note={`${count(c.anrs)} ANRs, ${count(data.freezes)} freezes`} state={crashState(c.anr_free)}
        delta={<MobileDelta range={range} delta={shareDelta(c.anr_free, before?.anr_free)} />} />
      <Stat label="Cold start p50" value={duration(c.app_start_cold.p50_ms)} note={`p95 ${duration(c.app_start_cold.p95_ms)} · warm p50 ${duration(c.app_start_warm.p50_ms)}`}
        delta={<MobileDelta range={range} delta={countDelta(c.app_start_cold.p50_ms, before?.app_start_cold.p50_ms, "higher")} />} />
      <Stat label="Failed calls" value={count(c.failed_requests)} note={`of ${count(c.requests)} calls · ${count(data.graphql_errors)} GraphQL errors behind HTTP 200`} state={c.failed_requests || data.graphql_errors ? "warn" : undefined}
        delta={<MobileDelta range={range} delta={countDelta(c.failed_requests, before?.failed_requests, "higher")} />} />
    </div> : <div className="card-grid obs-stats">
      <Stat label="Crash-free sessions" value={percent(data.crash_free)} note={`${count(data.sessions)} sessions`} state={crashState(data.crash_free)} />
      <Stat label="ANR-free sessions" value={percent(data.anr_free)} note={`${count(data.anrs)} ANRs, ${count(data.freezes)} freezes`} state={crashState(data.anr_free)} />
      <Stat label="Cold start p50" value={duration(data.startup.cold_p50_ms ?? data.app_start_p50_ms)} note={`p95 ${duration(data.startup.cold_p95_ms ?? data.app_start_p95_ms)}`} />
      <Stat label="Failed calls" value={count(data.failed_requests)} note={`${count(data.graphql_errors)} GraphQL errors behind HTTP 200`} state={data.failed_requests || data.graphql_errors ? "warn" : undefined} />
    </div>)}

    {tab === "overview" && <MobileSummary summary={summaryData} counts={counted.data} issues={issueData.data} range={range}
      attention={data.insights.length
        ? <Section title="What needs attention" note="Rules over this range's numbers, worst first."><Insights insights={data.insights} onGo={go} /></Section>
        : <p className="obs-all-clear"><Icon name="check" /> Nothing needs attention in this range.</p>}
      onVital={(vital) => setState({ ...state, vital })} onIssue={(id) => setState({ ...state, issue: id })}
      onVersion={(version) => pick("version", version)} onIssues={() => go("crashes")} />}

    {tab === "explorer" && <MobileExplorerView api={api} workspace={workspace} range={range} tick={tick} app={app} search={search} query={state.ex ?? {}}
      onQuery={(ex) => setState({ ...state, ex })} attributes={(data.attributes ?? []).map((a) => a.key)}
      screens={(facetData.data?.facets.find((f) => f.key === "screen")?.values ?? []).map((v) => v.value).concat(data.screen_perf.map((p) => p.name)).filter((v, i, all) => v && all.indexOf(v) === i)}
      countryName={countryName} onSession={openSession} onTrace={onTrace} onPick={pick} />}

    {tab === "crashes" && <>
      <MobileIssueList data={issueData.data} error={issueData.error} status={state.status ?? "open"} onStatus={(status) => setState({ ...state, status: status === "open" ? undefined : status })}
        onOpen={(id) => setState({ ...state, issue: id })} selected={state.issue} />
      {data.device.exits.length > 0 && <Section title="How the app ended" note="Android's own record of why the process stopped (Android 11 and later).">
        <RankList title="Exit reasons" rows={data.device.exits.map((e) => ({ name: e.name, count: e.count }))} empty="" />
      </Section>}
    </>}

    {tab === "performance" && <>
      <Section title="Startup" note="Cold start: from the process starting to the first screen drawn.">
        <div className="card-grid obs-stats">
          <Stat label="Cold start p50" value={duration(data.startup.cold_p50_ms)} note={`p95 ${duration(data.startup.cold_p95_ms)} · ${count(data.startup.cold_count)} starts`} />
          <Stat label="Warm start p50" value={duration(data.startup.warm_p50_ms)} note={`p95 ${duration(data.startup.warm_p95_ms)} · ${count(data.startup.warm_count)} starts`} />
          <Stat label="Application.onCreate" value={duration(data.startup.application_ms)} note="average, the app's own init" />
          <Stat label="To first frame" value={duration(data.startup.first_frame_ms)} note={`average; process ${duration(data.startup.process_ms)}`} />
        </div>
      </Section>
      <Section title="Screens" note="Shown in (TTID): open to first frame. Fully drawn (TTFD): until its data arrived. Slow frames miss 16 ms; frozen ones take over 700 ms.">
        {!data.screen_perf.length ? <p className="muted obs-empty">No screens yet.</p> : <Table head={<><th>Screen</th><th className="num">Views</th><th className="num">Shown in p75</th><th className="num">Fully drawn p75</th><th className="num">Time on screen</th><th className="num">Slow frames</th><th className="num">Frozen</th><th className="num">Rage taps</th><th className="num">Errors</th></>}>
          {data.screen_perf.map((s) => <tr key={`${s.app}/${s.name}`} className={`obs-event-row is-${s.crashes ? "bad" : (s.frozen_frames ?? 0) >= .01 || (s.ttid_p75_ms ?? 0) >= 2000 ? "warn" : "ok"}`}>
            <td className="obs-break"><Pickable k="screen" v={s.name} pick={pick} search={search} /></td><td className="num">{count(s.views)}</td><td className="num">{duration(s.ttid_p75_ms)}</td><td className="num">{duration(s.ttfd_p75_ms)}</td><td className="num">{duration(s.time_spent_p50_ms)}</td>
            <td className="num">{percent(s.slow_frames)}</td><td className="num">{percent(s.frozen_frames)}</td><td className="num">{count(s.rage_taps)}</td><td className="num">{count(s.errors + s.crashes)}</td>
          </tr>)}
        </Table>}
      </Section>
      <Section title="Frustration" note="Rage taps: 3 or more on the same spot within a second. Error taps: a tap followed by an error.">
        {!data.frustrations.length ? <p className="muted obs-empty">No frustration signals in this range.</p> : <Table head={<><th>Signal</th><th>Screen</th><th>Element</th><th className="num">Count</th><th className="num">Sessions</th></>}>
          {data.frustrations.map((f, i) => <tr key={i}><td>{f.kind === "rage_tap" ? "Rage tap" : "Error tap"}</td><td className="obs-break">{f.screen || "-"}</td><td className="obs-break"><code>{f.target || "-"}</code></td><td className="num">{count(f.count)}</td><td className="num">{count(f.sessions)}</td></tr>)}
        </Table>}
      </Section>
    </>}

    {tab === "network" && <>
      <Section title="Calls" note="Each GraphQL operation (or REST route) as the app saw it. A GraphQL error answered with HTTP 200 counts as failed.">
        {!data.operations.length ? <p className="muted obs-empty">No calls in this range.</p> : <Table head={<><th>Operation</th><th>Type</th><th className="num">Calls</th><th className="num">Failed</th><th className="num">GraphQL errors</th><th className="num">p75</th><th className="num">p95</th><th>Most common error</th><th>Trace</th></>}>
          {data.operations.map((o) => <tr key={`${o.app}/${o.name}`} className={`obs-event-row is-${o.error_rate >= .05 && o.requests >= 20 ? "warn" : "ok"}`}>
            <td className="obs-break"><code>{o.name || "-"}</code></td><td>{o.type}</td><td className="num">{count(o.requests)}</td><td className="num">{count(o.failed)} ({percent(o.error_rate)})</td><td className="num">{count(o.graphql_errors)}</td>
            <td className="num">{duration(o.p75_ms)}</td><td className="num">{duration(o.p95_ms)}</td><td className="obs-break">{o.top_error || "-"}</td><td>{o.sample_trace ? <TraceLink id={o.sample_trace} onTrace={onTrace} /> : "-"}</td>
          </tr>)}
        </Table>}
      </Section>
      <Section title="By connection" note="Whether calls fail or slow down on one kind of network.">
        {!data.networks.length ? <p className="muted obs-empty">No calls in this range.</p> : <Table head={<><th>Network</th><th className="num">Calls</th><th className="num">Failed</th><th className="num">p75</th></>}>
          {data.networks.map((n) => <tr key={n.type}><td>{n.type}</td><td className="num">{count(n.requests)}</td><td className="num">{count(n.failed)} ({percent(n.error_rate)})</td><td className="num">{duration(n.p75_ms)}</td></tr>)}
        </Table>}
        <p className="muted">{count(data.device.offline_sessions)} sessions went offline{data.device.offline_p50_ms !== null ? `, for ${ms(data.device.offline_p50_ms)} at the median` : ""}.</p>
      </Section>
    </>}

    {tab === "journeys" && <Section title="Business journeys" note="Sessions that reached each step in order, from the GraphQL operations they ran successfully; no change to the app is needed.">
      {!data.journeys.length ? <p className="muted obs-empty">No journeys are defined for this application yet.</p> : <div className="obs-mobile-journeys">
        {data.journeys.map((j) => <div key={j.key} className="obs-mobile-journey">
          <h4>{j.name}</h4>
          <p className="muted">{count(j.started)} started · {count(j.completed)} completed{j.started ? ` (${percent(j.completed / j.started)})` : ""}</p>
          <ol>{j.steps.map((s, i) => {
            const base = j.steps[0].sessions || 1;
            return <li key={s.name} className={s.failed ? "is-warn" : ""}>
              <span className="obs-break">{s.name}</span>
              <span className="obs-mobile-bar" aria-hidden="true"><span style={{ width: `${Math.round((s.sessions / base) * 100)}%` }} /></span>
              <span className="num">{count(s.sessions)}{i > 0 && j.steps[i - 1].sessions ? ` · ${percent(s.sessions / j.steps[i - 1].sessions)}` : ""}</span>
              <small className="muted">{s.failed ? `${count(s.failed)} failed · ` : ""}p75 {duration(s.p75_ms)}</small>
            </li>;
          })}</ol>
        </div>)}
      </div>}
    </Section>}

    {tab === "releases" && <>
      <Section title="Releases" note="Sessions and crash-free are counted over the range. Each version against the one before it: a regression is 2 points less crash- or ANR-free, twice the failed calls, or screens and starts 1.5 times slower.">
        {!data.releases.length ? <p className="muted obs-empty">No sessions yet.</p> : <Table head={<><th>Version</th><th>First seen</th><th className="num">Sessions</th><th className="num">Crash-free</th><th className="num">ANR-free</th><th className="num">Failed calls</th><th className="num">Shown in p75</th><th className="num">Cold start</th><th>Compared with the version before</th></>}>
          {data.releases.map((r) => <tr key={r.version} className={`obs-event-row is-${r.regressions.length ? "bad" : "ok"}`}>
            <td><strong><Pickable k="version" v={r.version} pick={pick} search={search} /></strong></td><td className="obs-nowrap">{r.first_seen ? clock(r.first_seen) : "-"}</td>
            <td className="num">{count(byVersion.get(r.version)?.sessions ?? r.sessions)}</td><td className="num">{percent(byVersion.get(r.version)?.crash_free ?? r.crash_free)}</td><td className="num">{percent(r.anr_free)}</td>
            <td className="num">{percent(r.failed_request_rate)}</td><td className="num">{duration(r.ttid_p75_ms)}</td><td className="num">{duration(r.cold_start_p50_ms)}</td>
            <td className="obs-break">{r.regressions.length ? r.regressions.join("; ") : <span className="muted">No regression</span>}</td>
          </tr>)}
        </Table>}
      </Section>
      <div className="obs-mobile-breakdowns">
        <Section title="Operating system">{data.systems.length ? <Breakdown title="OS" rows={data.systems} /> : <p className="muted obs-empty">No sessions yet.</p>}</Section>
        <Section title="Device">{data.devices.length ? <Breakdown title="Device" rows={data.devices} facet="model" pick={pick} search={search} /> : <p className="muted obs-empty">No sessions yet.</p>}</Section>
      </div>
    </>}

    {tab === "devices" && <>
      {data.audience && <>
        <Section title="Where sessions come from" note="Country comes from the mobile network. City and region need a location permission the app already holds; no coordinate is sent.">
          <div className="obs-mobile-breakdowns">
            <AudienceTable title="Country" rows={data.audience.countries} name={countryName} facet="country" pick={pick} search={search} />
            <AudienceTable title="City" rows={data.audience.cities} name={(n) => n.replace(/, ([A-Z]{2})$/, (_, c: string) => `, ${countryName(c)}`)} />
            <AudienceTable title="Time zone" rows={data.audience.timezones} facet="timezone" pick={pick} search={search} />
            <AudienceTable title="Language" rows={data.audience.locales} facet="locale" pick={pick} search={search} />
          </div>
        </Section>
        <Section title="What they run on" note="Sessions and crash-free sessions for each value.">
          <div className="obs-mobile-breakdowns">
            <AudienceTable title="Device type" rows={data.audience.device_types} name={(n) => n === "tablet" ? "Tablet" : n === "phone" ? "Phone" : n} facet="device.type" pick={pick} search={search} />
            <AudienceTable title="Screen resolution" rows={data.audience.resolutions} />
            <AudienceTable title="Manufacturer" rows={data.audience.manufacturers} facet="manufacturer" pick={pick} search={search} />
            <AudienceTable title="Carrier" rows={data.audience.carriers} facet="carrier" pick={pick} search={search} />
            <AudienceTable title="Network" rows={data.audience.networks} name={(n) => n === "wifi" ? "Wi-Fi" : n === "cellular" ? "Cellular" : n} facet="network" pick={pick} search={search} />
            <AudienceTable title="Installed from" rows={data.audience.install_sources} name={(n) => INSTALL_SOURCES[n] ?? n} facet="install_source" pick={pick} search={search} />
          </div>
        </Section>
      </>}
      <Section title="Custom events" note="The app's own events (custom.<name>): how often each ran, failed, and what its failures have in common.">
        {!data.custom_events?.length ? <p className="muted obs-empty">No custom events in this range. Apps send them with the SDK's event call.</p> : <Table head={<><th>Event</th><th className="num">Runs</th><th className="num">Failed</th><th className="num">Sessions</th><th className="num">p95</th><th>Most common error</th><th>Failures often carry</th></>}>
          {data.custom_events.map((e) => <tr key={e.name} className={`obs-event-row is-${e.failed && e.failed * 10 >= e.count ? "warn" : "ok"}`}><td className="obs-mono obs-break">{e.name}</td>
            <td className="num">{count(e.count)}</td><td className="num">{count(e.failed)}</td><td className="num">{count(e.sessions)}</td><td className="num">{duration(e.p95_ms)}</td><td className="obs-break">{e.top_error || "-"}</td>
            <td className="obs-break">{(e.failing_with ?? []).slice(0, 3).map((c) => `${c.name} (${count(c.count)})`).join(", ") || "-"}</td></tr>)}
        </Table>}
      </Section>
      {(data.attributes ?? []).map((a) => <Section key={a.key} title={`By ${attributeLabel(a.key).toLowerCase()}`} note={`Sessions by the app's own attribute ${a.key}, busiest values first.`}>
        <Table head={<><th>{attributeLabel(a.key)}</th><th className="num">Sessions</th><th className="num">Users</th><th className="num">Crash-free</th><th className="num">ANRs</th><th className="num">Errors</th><th className="num">Failed calls</th></>}>
          {a.values.map((v) => <tr key={v.value} className={`obs-event-row is-${crashState(v.crash_free) ?? "ok"}`}><td className="obs-break"><Pickable k={ownKey(a.key)} v={v.value} pick={pick} search={search} /></td>
            <td className="num">{count(v.sessions)}</td><td className="num">{count(v.users)}</td><td className="num">{percent(v.crash_free)}</td><td className="num">{count(v.anrs)}</td><td className="num">{count(v.errors)}</td><td className="num">{count(v.failed_requests)}</td></tr>)}
        </Table>
      </Section>)}
      <div className="card-grid obs-stats">
        <Stat label="Overheating devices" value={count(data.device.hot_sessions)} note="sessions" state={data.device.hot_sessions ? "warn" : undefined} />
        <Stat label="Low memory" value={count(data.device.low_memory_sessions)} note={`${count(data.device.memory_warnings)} memory warnings`} />
        <Stat label="Low battery or storage" value={`${count(data.device.low_battery_sessions)} / ${count(data.device.low_storage_sessions)}`} note="sessions" />
      </div>
    </>}

    {tab === "sessions" && (!data.session_list.length ? <p className="muted obs-empty">No sessions in this range.</p>
      : <Recordings sessions={data.session_list} onWatch={openSession} pick={pick} rangeLabel={range} />)}

    {state.vital && <MobileVitalPanel api={api} workspace={workspace} range={range} tick={tick} app={app} search={search} vital={state.vital}
      onClose={() => setState({ ...state, vital: undefined })} onSession={openSession} onPick={(key, value) => setState({ ...state, vital: undefined, q: narrowTo(search, key, value) || undefined })} />}
    {open && <ReplayPage {...props} session={open.id} app={open.app} summary={summary} onClose={() => setOpen(null)}
      onIssues={(id) => setState({ ...state, rp: undefined, tab: "crashes", q: narrowTo(search, "session", id) || undefined })} />}
    {state.issue && <MobileIssuePanel {...props} id={state.issue} app={app} search={search} onClose={() => setState({ ...state, issue: undefined })}
      onChanged={() => setIssueReload((v) => v + 1)} onSession={openSession} steps={issueSteps} />}
    </div>
  </div>;
}
