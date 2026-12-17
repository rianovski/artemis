import { useEffect, useMemo, useState, type MouseEvent } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import { Icon, type IconName } from "../components/Icon.tsx";
import type { ObservabilityApi, ObsHealth, ObsHealthIssue, ObsIncident, ObsHealthSignal, ObsLogLine, ObsWorkspace } from "../api/observability.ts";
import { ENTITY_KIND_LABELS, SOURCE_LABELS, coverage, evidenceTarget, explainIssue, filterIssues, headline, healthEntity, issueSeed, readingPercent, sinceText, unitCount } from "../domain/observabilityHealth.ts";
import { checkCauses, foldTimeline, issueStory, splitSignals, type CheckedCause } from "../domain/observabilityIssueStory.ts";
import type { Explanation } from "../domain/observabilityExplain.ts";
import { rangeText } from "../domain/observabilityQuery.ts";
import { EntityLink, useObsNav } from "./observabilityEntity.tsx";
import type { ObservedIncident } from "../domain/observedIncident.ts";
import { LoadError, usePageData } from "./observabilityShared.tsx";
import { OpenIncidentDialog } from "./ObservabilityIncidents.tsx";
import { activeIncidentFor, severityFromIssue } from "../domain/incidents.ts";
import { RootCausePanel } from "./ObservabilityRootCause.tsx";

// Observability › Home (phase 14.0): what needs attention in the workspace,
// one issue per service, workload, host, volume or check, worst first. The
// joining is core-api's (artemis.BuildHealth); this page shows it, explains it
// with phase 13's rules and links every name to where the evidence is.
//
// Layout (2026-11-11 redesign): one summary bar whose severity counts are the
// filter, a list of issues that open in place (the worst critical one starts
// open), and a side column with what was read and what was released.
// Since 2026-12-16 a root-cause panel sits between the summary and the list
// when something is wrong (ObservabilityRootCause.tsx).

const SEVERITY_CLASS: Record<string, string> = { critical: "bad", warning: "warn", info: "info" };
const SEVERITY_LABEL: Record<string, string> = { critical: "Critical", warning: "Warning", info: "For information" };
const SEVERITY_NOTE: Record<string, string> = { critical: "act now", warning: "look today", info: "unusual, not harmful" };
const CHANGE_LABEL: Record<string, string> = { deploy: "Release", k8s: "Kubernetes", restart: "Restart", terminated: "Terminated", synthetic_down: "Check failed" };
const KIND_ICON: Record<string, IconName> = { service: "service", workload: "grid", pod: "nodes", node: "topology", volume: "database", check: "globe", database: "database", workspace: "project" };

const FACT_HINT: Record<string, string> = { Ready: "replicas available", "Exit code": "last time it stopped", "Back-offs": "restart attempts" };
const clock = (iso: string) => new Date(iso).toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" });
const stop = (e: MouseEvent) => e.stopPropagation();

function SignalRow({ signal, entity, now }: { signal: ObsHealthSignal; entity: ObsHealthIssue["entity"]; now: number }) {
  const nav = useObsNav();
  const go = () => {
    const target = evidenceTarget(signal, entity);
    if ("entity" in target) nav?.open(target.entity);
    else nav?.view?.(target.view, target.filter);
  };
  return <li className={`obs-home-signal is-${SEVERITY_CLASS[signal.severity] ?? "info"}`}>
    <span className="obs-home-signal-source">{SOURCE_LABELS[signal.source] ?? signal.source}</span>
    <span className="obs-home-signal-text"><strong>{signal.title}</strong>{signal.detail && <span className="muted"> {signal.detail}</span>}
      {signal.since && <small className="muted"> · since {sinceText(signal.since, now)}</small>}</span>
    {nav?.view && <button type="button" className="obs-link obs-home-evidence" aria-label={`Evidence for ${signal.title}`} onClick={go}>Evidence<Icon name="chevron" /></button>}
  </li>;
}

type Seeded = (seed: ObservedIncident) => void;

/** The last lines the crashing pod wrote: for an exit code, what it printed before it stopped is the answer. */
function LogTail({ api, workspace, pod, container }: { api: ObservabilityApi; workspace: ObsWorkspace; pod: string; container?: string }) {
  const nav = useObsNav();
  const [lines, setLines] = useState<ObsLogLine[] | null>(null);
  useEffect(() => {
    let live = true;
    api.logs(workspace.cluster, workspace.project, "1h", { search: `pod:${pod}` })
      .then((r) => { if (live) setLines([...r.lines].sort((a, b) => Date.parse(b.time) - Date.parse(a.time)).slice(0, 6).reverse()); })
      .catch(() => { if (live) setLines([]); });
    return () => { live = false; };
  }, [api, workspace.cluster, workspace.project, pod]);
  return <div className="obs-home-logtail">
    <div className="obs-home-logtail-head"><h5 className="obs-home-section">Last output from {container ?? "the container"}</h5>
      {nav?.view && <button type="button" className="obs-link" onClick={() => nav.view?.("logs", { search: `pod:${pod}` })}>All logs →</button>}</div>
    {lines === null ? <Skeleton lines={3} />
      : lines.length === 0 ? <p className="muted obs-home-logtail-empty">The pod wrote no log lines in the last hour. It may exit before its logger starts: read the previous container's output with <code>kubectl logs --previous</code>.</p>
      : <pre>{lines.map((l, i) => <span key={`${l.time}-${i}`} className={`is-${l.level}`}>{l.message}{"\n"}</span>)}</pre>}
  </div>;
}

const VERDICT_ICON: Record<CheckedCause["verdict"], IconName> = { match: "check", ruled_out: "close", open: "more" };

/** Why, with each likely cause held against the signals: confirmed first, ruled out last and struck through. */
function CheckedWhy({ x, causes }: { x: Explanation; causes: CheckedCause[] }) {
  const nav = useObsNav();
  const checked = causes.some((c) => c.verdict !== "open");
  return <article className={`obs-home-why is-${x.severity === "info" ? "ok" : x.severity}`}>
    <div className="obs-home-why-head"><span className="obs-chip is-warn">Why</span><strong>{x.title}</strong></div>
    <p className="muted">{x.meaning}</p>
    <h5>{checked ? "Likely causes, checked against the signals" : "Likely causes, most likely first"}</h5>
    <ul className="obs-home-causes">{causes.map((c) => <li key={c.text} className={`is-${c.verdict}`}>
      <span className="obs-home-cause-mark" aria-label={c.verdict === "match" ? "Confirmed" : c.verdict === "ruled_out" ? "Ruled out" : "Not checked"}><Icon name={VERDICT_ICON[c.verdict]} /></span>
      <span><span className="obs-home-cause-text">{c.text}</span>{c.why && <small> {c.verdict === "match" ? "Seen: " : "No: "}{c.why}</small>}</span>
    </li>)}</ul>
    {x.steps.length > 0 && <><h5>What to check</h5><ol className="obs-steps">{x.steps.map((s) => <li key={s.text}>{s.text}
      {s.go && nav && (("entity" in s.go) || nav.view) && <> <button type="button" className="obs-link obs-explain-go" onClick={() => { const g = s.go!; if ("entity" in g) nav.open(g.entity); else nav.view?.(g.view); }}>{s.label ?? "Open"} →</button></>}</li>)}</ol></>}
  </article>;
}

function IssueRow({ issue, now, open, onToggle, onInvestigate, incident, onOpenIncident, api, workspace }: { issue: ObsHealthIssue; now: number; open: boolean; onToggle: () => void; onInvestigate?: Seeded; incident?: ObsIncident; onOpenIncident?: () => void; api: ObservabilityApi; workspace: ObsWorkspace }) {
  const nav = useObsNav();
  const entity = healthEntity(issue.entity);
  const story = useMemo(() => issueStory(issue), [issue]);
  const explanation = useMemo(() => (open ? explainIssue(issue) : null), [issue, open]);
  const causes = useMemo(() => (explanation ? checkCauses(explanation, issue, now) : []), [explanation, issue, now]);
  const timeline = useMemo(() => (open ? foldTimeline(issue.changes, issue.since) : []), [issue, open]);
  const { direct, background } = splitSignals(issue.signals);
  const tone = SEVERITY_CLASS[issue.severity] ?? "info";
  const bodyId = `obs-home-issue-${issue.id.replace(/[^a-zA-Z0-9_-]/g, "_")}`;
  const kind = ENTITY_KIND_LABELS[issue.entity.kind] ?? issue.entity.kind;
  const lasted = issue.since ? sinceText(issue.since, now).replace(/ ago$/, "") : "";
  const lastSeen = [...issue.changes.map((c) => c.time), ...issue.signals.map((x) => x.since ?? "")].filter(Boolean).sort().pop();
  const podEntity = story.pod && issue.entity.namespace ? { kind: "pod" as const, namespace: issue.entity.namespace, name: story.pod } : null;
  return <li className={`obs-home-issue is-${tone}${open ? " is-open" : ""}`}>
    <div className="obs-home-issue-head" onClick={onToggle}>
      <span className="obs-home-kind" aria-hidden="true" title={kind}><Icon name={KIND_ICON[issue.entity.kind] ?? "pulse"} /></span>
      <span className="obs-home-who" onClick={stop}>
        {entity && issue.entity.kind !== "volume" ? <EntityLink entity={entity} /> : <strong>{issue.entity.name}</strong>}
        <small className="muted">{kind}{issue.entity.namespace && <> in <EntityLink entity={{ kind: "namespace", name: issue.entity.namespace }} /></>}</small>
      </span>
      <span className="obs-home-title"><span className={`obs-home-sev is-${tone}`}>{SEVERITY_LABEL[issue.severity] ?? issue.severity}</span>
        <span className="obs-home-title-text">{story.headline ?? issue.title}
          {story.headline && <small className="muted">{issue.title}</small>}</span></span>
      <span className="obs-home-meta muted">
        {issue.sources.length > 1 && <span title={`Reported by ${issue.sources.length} independent sources: ${issue.sources.map((s) => SOURCE_LABELS[s] ?? s).join(", ")}`}>{issue.sources.length} sources agree</span>}
        {incident && <span className={`obs-home-incident is-${incident.status}`} title={`Incident #${incident.id}: ${incident.status === "open" ? "nobody has taken it yet" : `${incident.assignee || "someone"} is on it`}`}>#{incident.id} {incident.status === "open" ? "open" : incident.assignee || "in progress"}</span>}
        {lasted && <span title={`Since ${clock(issue.since!)}`}>{lasted === "just now" ? "just now" : `for ${lasted}`}</span>}
      </span>
      <button type="button" className="obs-home-toggle" aria-expanded={open} aria-controls={bodyId} aria-label={`${open ? "Hide" : "Show"} details for ${issue.entity.name}`} onClick={(e) => { e.stopPropagation(); onToggle(); }}><Icon name="chevron" /></button>
    </div>
    {open && <div className="obs-home-issue-body" id={bodyId}>
      {(story.facts.length > 0 || issue.since) && <div className="obs-home-highlights" aria-label="Highlights">
        {story.facts.length > 0 && <dl className="obs-home-stats">
          {story.facts.filter((f) => f.label !== "Image").map((f) => <div key={f.label} className={`obs-home-stat${f.tone ? ` is-${f.tone}` : ""}`}>
            <dt>{f.tone && <Icon name="alert" />}{f.label}</dt><dd>{f.value}</dd><small>{FACT_HINT[f.label] ?? ""}</small>
          </div>)}
        </dl>}
        <dl className="obs-home-meta-list">
          {story.facts.filter((f) => f.label === "Image").map((f) => <div key={f.label}><dt>Image</dt><dd className="obs-mono">{f.value}</dd></div>)}
          {issue.since && <div><dt>First seen</dt><dd>{clock(issue.since)} <span className="muted">· {sinceText(issue.since, now)}</span></dd></div>}
          {lastSeen && <div><dt>Last seen</dt><dd>{sinceText(lastSeen, now)} <span className="muted">· {clock(lastSeen)}</span></dd></div>}
        </dl>
      </div>}
      <div className="obs-home-split">
        <div className="obs-home-mainpane">
          {story.pod && <section className="obs-home-part"><LogTail api={api} workspace={workspace} pod={story.pod} container={story.container} /></section>}
          <section className="obs-home-part">
            <h5 className="obs-home-section">Signals right now</h5>
            <ul className="obs-home-signals" aria-label={`What is wrong with ${issue.entity.name}`}>
              {direct.map((s, i) => <SignalRow key={`${s.source}-${s.title}-${i}`} signal={s} entity={issue.entity} now={now} />)}
            </ul>
            {background.length > 0 && <>
              <h5 className="obs-home-section obs-home-subsection">Also on this {kind.toLowerCase()}, most likely not the cause</h5>
              <ul className="obs-home-signals is-background">{background.map((s, i) => <SignalRow key={`${s.source}-${s.title}-${i}`} signal={s} entity={issue.entity} now={now} />)}</ul>
            </>}
          </section>
          {timeline.length > 0 && <section className="obs-home-part">
            <h5 className="obs-home-section">What happened, newest first</h5>
            <ol className="obs-home-fold">{timeline.map((r, i) => <li key={`${r.time}-${r.label}-${i}`} className={`is-${r.kind}${r.first ? " is-first" : ""}`}>
              <time dateTime={r.time} title={clock(r.time)}>{r.first ? clock(r.time).slice(0, 6) : clock(r.time).slice(-5)}</time>
              <span className="obs-home-fold-text"><span className="obs-home-fold-label">{CHANGE_LABEL[r.label] ?? r.label}</span>{r.title}{r.detail && <small className="muted"> · {r.detail}</small>}</span>
              {r.count > 1 && <span className="obs-home-fold-count" title={`${r.count.toLocaleString("en-GB")} times`}>{r.count.toLocaleString("en-GB")}×</span>}
            </li>)}</ol>
          </section>}
        </div>
        <aside className="obs-home-sidepane">
          {issue.severity !== "info" && (onInvestigate || podEntity || onOpenIncident || incident) && <div className="obs-home-sideactions">
            {onInvestigate && <button type="button" className="btn btn-primary" onClick={() => onInvestigate(issueSeed(issue))}>Investigate</button>}
            <div>
              {incident && nav?.view ? <button type="button" className="btn btn-secondary" onClick={() => nav.view?.("incidents", { id: incident.id, status: "all" })}>Incident #{incident.id}</button>
                : onOpenIncident && <button type="button" className="btn btn-secondary" onClick={onOpenIncident}>Open incident</button>}
              {podEntity && nav && <button type="button" className="btn btn-secondary" onClick={() => nav.open(podEntity)}>Open the pod</button>}
            </div>
          </div>}
          {explanation && <CheckedWhy x={explanation} causes={causes} />}
        </aside>
      </div>
    </div>}
  </li>;
}

const KUBE_SOURCES = new Set(["workloads", "kubernetes", "dns"]);

export function HomeTab({ api, workspace, range, tick, onInvestigate }: { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number; onInvestigate?: Seeded }) {
  const nav = useObsNav();
  const { data, error } = usePageData<ObsHealth>(() => api.health(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  const [severity, setSeverity] = useState("");
  const [kind, setKind] = useState("");
  const [text, setText] = useState("");
  // Opened and closed by hand; until then the worst critical issue is open.
  const [toggled, setToggled] = useState<Record<string, boolean>>({});
  // Incidents already opened for these issues, and the one being opened.
  const [incidentsRead, setIncidentsRead] = useState(0);
  const incidents = usePageData(() => api.incidents(workspace.cluster, workspace.project).catch(() => ({ incidents: [] as ObsIncident[], can_edit: false })), [api, workspace.cluster, workspace.project, tick, incidentsRead]);
  const [openingFor, setOpeningFor] = useState<ObsHealthIssue | null>(null);
  if (error) return <LoadError message={error} />;
  if (!data) return <div className="obs-page obs-home"><Skeleton lines={2} /><Skeleton lines={8} /></div>;
  const now = Date.parse(data.generated_at);
  const shown = filterIssues(data.issues, { severity, kind, text });
  // A group of VMs or Windows Servers has no pods, Kubernetes objects or pod DNS: those are not its sources.
  const sources = workspace.platform ? data.sources.filter((src) => !KUBE_SOURCES.has(src.key)) : data.sources;
  const cover = coverage(sources);
  const kinds = [...new Set(data.issues.map((i) => i.entity.kind))];
  // An answer still being read shows the sources in so far; the rest follow
  // one by one as the page asks again (domain/staleAge.ts).
  const reading = readingPercent(data);
  const waiting = sources.filter((src) => src.status === "pending");
  const found = data.counts.critical + data.counts.warning > 0;
  const tone = reading !== null && !found ? "reading" : data.status === "critical" ? "bad" : data.status === "warning" ? "warn" : "ok";
  const read = sources.filter((src) => src.status !== "unavailable" && src.status !== "pending").length;
  const ring = <span className="obs-home-mark is-reading" aria-hidden="true"><span className="obs-load-ring" style={{ ["--p" as string]: `${reading ?? 0}` }} /></span>;
  const firstOpen = data.issues[0]?.severity === "critical" ? data.issues[0].id : "";
  const isOpen = (id: string) => toggled[id] ?? id === firstOpen;
  const toggle = (id: string) => setToggled((t) => ({ ...t, [id]: !isOpen(id) }));
  const pick = (value: string) => setSeverity((current) => (current === value ? "" : value));
  // An Azure application: App Services and monitors only, no releases.
  const azure = workspace.kind === "azure";
  return <div className="obs-page obs-home">
    <section className={`card obs-home-summary is-${tone}`} aria-label="Workspace health">
      <div className="obs-home-verdict" role="status">
        {tone === "reading" ? ring : <span className="obs-home-mark" aria-hidden="true"><Icon name={tone === "ok" ? "check" : "alert"} /></span>}
        <div>
          <strong>{reading === null ? headline(data.counts) : found ? `${headline(data.counts)} so far` : "Checking the workspace…"}</strong>
          <small className="muted">{cover.checked ? `Read ${read} of ${sources.length} sources: ${cover.checked}.` : reading !== null ? "Reading the sources…" : "Nothing could be checked yet."}</small>
          {reading !== null && <div className="obs-home-reading">
            <span className="skeleton-progress-track" role="progressbar" aria-label="Sources read" aria-valuemin={0} aria-valuemax={100} aria-valuenow={reading}><span style={{ width: `${reading}%` }} /></span>
            <small><strong>{reading}%</strong> · {waiting.length} {waiting.length === 1 ? "source" : "sources"} still reading</small>
          </div>}
          {cover.unread.length > 0 && <small className="obs-home-unread">Not read right now, so not part of this answer: {cover.unread.join(", ")}.</small>}
        </div>
      </div>
      <div className="obs-home-counts" role="group" aria-label="Show issues by severity">
        {(["critical", "warning", "info"] as const).map((s) => <button key={s} type="button" className={`obs-home-count is-${SEVERITY_CLASS[s]}${data.counts[s] ? " has-some" : ""}`} aria-pressed={severity === s} disabled={!data.counts[s]} onClick={() => pick(s)}>
          <span className="obs-home-count-num">{data.counts[s]}</span><span className="obs-home-count-label">{SEVERITY_LABEL[s]}</span><small>{SEVERITY_NOTE[s]}</small>
        </button>)}
        {!azure && <div className="obs-home-count is-release"><span className="obs-home-count-num">{data.releases.length}</span><span className="obs-home-count-label">Releases</span><small>in {rangeText(data.range)}</small></div>}
      </div>
    </section>

    {found && !azure && <RootCausePanel api={api} workspace={workspace} range={range} tick={tick} health={data} />}

    <div className="obs-home-grid">
      <section className="obs-home-main" aria-label="What needs attention">
        <div className="obs-home-toolbar">
          <h3>What needs attention <span className="obs-tab-count">{shown.length}</span></h3>
          {data.issues.length > 0 && <div className="obs-home-filters">
            {kinds.length > 1 && <label><span className="obs-sr">Kind</span><select aria-label="Kind" value={kind} onChange={(e) => setKind(e.target.value)}>
              <option value="">Every kind</option>{kinds.map((k) => <option key={k} value={k}>{ENTITY_KIND_LABELS[k] ?? k}</option>)}
            </select></label>}
            <label className="obs-home-search"><span className="obs-sr">Search issues</span><Icon name="search" /><input type="search" placeholder="Search name or message" value={text} onChange={(e) => setText(e.target.value)} /></label>
            {severity && <button type="button" className="obs-link" onClick={() => setSeverity("")}>Show all severities</button>}
          </div>}
        </div>
        {data.issues.length === 0 && reading !== null
          ? <div className="card obs-home-clear">{ring}<div><strong>Nothing found so far.</strong>
              <p className="muted">Still reading {waiting.map((s) => s.label).join(", ") || "the last parts"}. Each source shows here as soon as it is in.</p></div></div>
          : data.issues.length === 0
          ? <div className="card obs-home-clear"><span className="obs-home-mark" aria-hidden="true"><Icon name="check" /></span><div><strong>Nothing needs attention.</strong>
              <p className="muted">{azure ? "No monitor is in alert, and every checked App Service answers without 5xx errors and quickly, by Azure Monitor's last 10 minutes." : <>No monitor is in alert, no service is failing or burning its error budget, every workload has its replicas, and hosts, volumes and checks are within bounds{cover.unread.length ? ", among the sources that could be read" : ""}.</>}</p></div></div>
          : shown.length === 0 ? <p className="muted obs-empty">No issue matches the filter.</p>
          : <ul className="obs-home-list">{shown.map((issue) => <IssueRow key={issue.id} issue={issue} now={now} open={isOpen(issue.id)} onToggle={() => toggle(issue.id)} onInvestigate={onInvestigate}
            incident={activeIncidentFor(incidents.data?.incidents, issue.id)} onOpenIncident={incidents.data?.can_edit ? () => setOpeningFor(issue) : undefined} api={api} workspace={workspace} />)}</ul>}
      </section>

      <aside className="obs-home-aside">
        <section className="card obs-home-side">
          <div className="obs-home-side-head"><h4>What was checked</h4><small className="muted">{read}/{sources.length} read</small></div>
          <ul className="obs-home-sources">{sources.map((s) => {
            const state = s.status === "ok" ? "ok" : s.status === "unavailable" ? "warn" : s.status === "pending" ? "reading" : "none";
            // A new key when a source comes in, so its row shows it arriving.
            return <li key={`${s.key}-${state === "reading" ? "reading" : "in"}`} className={`is-${state}`}>
              <span className="obs-home-dot" aria-hidden="true" />
              <span className="obs-home-source-name">{s.label}<small className="muted">{s.status === "unavailable" ? "Not read" : s.status === "pending" ? "Reading…" : s.status === "none" ? "Nothing to check" : unitCount(s.checked, s.unit)}</small></span>
              {s.status !== "unavailable" && s.status !== "pending" && <span className={`obs-home-found${s.found ? " has-some" : ""}`} title="Problems found">{s.found || "0"}</span>}
            </li>;
          })}</ul>
        </section>
        {!azure && <section className="card obs-home-side">
          <div className="obs-home-side-head"><h4>Recent releases</h4>
            {nav?.view && <button type="button" className="obs-link" onClick={() => nav.view?.("deployments")}>All deployments</button>}</div>
          {data.releases.length === 0 ? <p className="muted obs-empty">No new version started serving in {rangeText(data.range)}.</p>
            : <ol className="obs-home-timeline">{data.releases.map((r, i) => <li key={`${r.time}-${i}`}><time dateTime={r.time}>{clock(r.time)}</time><span>{r.title}</span></li>)}</ol>}
        </section>}
      </aside>
    </div>
    {openingFor && <OpenIncidentDialog api={api} workspace={workspace} onClose={() => setOpeningFor(null)}
      seed={{ title: issueSeed(openingFor).title, service: issueSeed(openingFor).service, summary: issueSeed(openingFor).detail, severity: severityFromIssue(openingFor.severity), issue_id: openingFor.id }}
      onOpened={() => { setOpeningFor(null); setIncidentsRead((v) => v + 1); }} />}
  </div>;
}
