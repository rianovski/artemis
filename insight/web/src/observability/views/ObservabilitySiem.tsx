import { useMemo, useState, type FormEvent } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObservabilityApi, ObsNameCount, ObsSiemChange, ObsSiemResolution, ObsSiemSignal, ObsSiemSignalDetail, ObsSiemSignals, ObsWorkspace } from "../api/observability.ts";
import { formatQuery, matchesQuery, parseQuery } from "../domain/observabilityQuery.ts";
import { RESOLUTION_LABELS, ago, noisiestSignals, SEVERITY_LINE, severityTone, siemFacets, siemSummary, signalFields, shownNamespace, signalSource, signalTarget, sortSignals, statusText, trendGaps } from "../domain/observabilitySiem.ts";
import { FacetPanel, QueryBar, SidePanel } from "./observabilityKit.tsx";
import { EmptyCard, LoadError, Stat, TimeChart, usePageData } from "./observabilityShared.tsx";
import { useUrlFilter } from "./observabilityUrl.ts";
import { EntityLink } from "./observabilityEntity.tsx";
import { Paged } from "../components/Pager.tsx";

// SIEM phase S0 (docs/OBSERVABILITY_SIEM_PLAN.md): Security › Signals. One
// signal per detection rule and workload, read from the agents' runtime
// detections; triage (review, close with a resolution, suppress, assign,
// notes) is kept per signal with a timeline.

interface TabProps { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number }

const when = (iso: string) => new Date(iso).toLocaleString("en-GB", { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
const count = (n: number) => Math.round(n).toLocaleString("en-GB");

export function SeverityChip({ severity }: { severity: string }) {
  return <span className={`obs-chip is-${severityTone(severity)}`}>{severity}</span>;
}

/** What a signal is about: a workload, a host, or a cluster-wide object. */
function Target({ signal, block = false }: { signal: Pick<ObsSiemSignal, "rule" | "namespace" | "workload">; block?: boolean }) {
  const t = signalTarget(signal);
  const name = t.kind === "workload" ? <EntityLink entity={{ kind: "workload", namespace: signal.namespace, name: t.name }} />
    : t.kind === "host" ? <EntityLink entity={{ kind: "node", name: t.name }} /> : <code className="obs-break">{t.name}</code>;
  const where = t.kind === "workload" ? <EntityLink entity={{ kind: "namespace", name: signal.namespace }} /> : t.label;
  return block ? <>{name}<small className="muted obs-block">{where}</small></> : <>{name} <small className="muted">{where}</small></>;
}

export function StatusChip({ signal }: { signal: Pick<ObsSiemSignal, "status" | "resolution"> }) {
  const tone = signal.status === "closed" ? (signal.resolution === "true_positive" ? "bad" : "ok") : signal.status === "review" ? "info" : "warn";
  return <span className={`obs-chip is-${tone}`}>{statusText(signal)}</span>;
}

export function SignalsTab({ api, workspace, range, tick, canTriage }: TabProps & { canTriage: boolean }) {
  const [version, setVersion] = useState(0);
  const { data, error } = usePageData<ObsSiemSignals>(() => api.siemSignals(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick, version]);
  const [state, setState] = useUrlFilter<{ search?: string; signal?: number }>("siem", {});
  const search = state.search ?? "";
  const query = useMemo(() => parseQuery(search), [search]);
  const setSearch = (next: string) => setState({ ...state, search: next || undefined });
  const open = (id: number | undefined) => setState({ ...state, signal: id });
  // A signal opened from "Noisiest" opens on its close form.
  const [closeId, setCloseId] = useState<number | null>(null);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={6} />;
  const all = sortSignals(data.signals);
  const shown = all.filter((s) => matchesQuery(signalFields(s), query));
  const facets = siemFacets(all);
  const sum = siemSummary(all);
  const freshness = data.ingested_until ? `Detections read up to ${when(data.ingested_until)}.` : "Detections have not been read yet; the first pass runs within a minute of starting.";
  const noisy = noisiestSignals(all);
  const gaps = trendGaps(data, when);
  const panel = state.signal ? <SignalPanel key={state.signal} api={api} workspace={workspace} id={state.signal} canTriage={canTriage} startClosing={closeId === state.signal}
    onOpen={open} onChanged={() => setVersion((v) => v + 1)} onClose={() => { setCloseId(null); open(undefined); }} /> : null;
  if (!all.length) return <div className="obs-page">
    <EmptyCard icon="lock" tone="ok" title="No security signals in this range">
      <small className="muted obs-block">Signals come from the agents' runtime rules (shells and package managers in containers, programs run from temporary directories or memory, network and cluster tools, crypto-miners, programs new to a workload) and from the detection rules this workspace has on: SSH and sudo on hosts, new database users, risky changes to workloads and cluster access, and detections that add up. {freshness}</small>
    </EmptyCard>
    {panel}
  </div>;
  return <div className="obs-page">
    <div className="card-grid obs-stats">
      <Stat label="To triage" value={String(sum.open)} note={sum.review ? `${sum.review} under review` : "open and under review"} state={sum.critical ? "bad" : sum.open ? "warn" : undefined} />
      <Stat label="Critical or high" value={String(sum.critical + sum.high)} note={sum.critical ? `${sum.critical} critical` : "still to triage"} state={sum.critical + sum.high ? "bad" : undefined} />
      <Stat label="Unassigned" value={String(sum.unassigned)} note="nobody has picked them up" state={sum.unassigned ? "warn" : undefined} />
      <Stat label="Oldest untriaged" value={sum.oldestOpen ? ago(sum.oldestOpen) : "-"} note={sum.oldestOpen ? `since ${when(sum.oldestOpen)}` : `${sum.closed} closed in range`} />
    </div>
    {noisy.length > 0 && <section className="card obs-noisy" aria-label="Noisiest signals">
      <h3>Noisiest</h3>
      <p className="muted">{noisy.length === 1 ? "One signal makes" : `${noisy.length} signals make`} most of this range's open detections. If it is expected, close it once and suppress the rule on that workload: later detections are counted on the closed signal and open nothing.</p>
      <ul className="obs-finding-list">{noisy.map(({ signal: s, share, program }) => <li key={s.id} className={`is-${severityTone(s.severity)}`}>
        <div className="obs-finding-head"><SeverityChip severity={s.severity} /><strong>{s.title}</strong><span className="muted">on</span><Target signal={s} /></div>
        <small className="muted">{count(s.matches)} detections, {share}% of the open ones{program && <> · mostly <code className="obs-break">{program}</code></>}</small>
        <div className="button-row">
          {canTriage && <button type="button" className="button" onClick={() => { setCloseId(s.id); open(s.id); }}>Close and suppress…</button>}
          <button type="button" className="button-link" onClick={() => open(s.id)}>Open signal</button>
        </div>
      </li>)}</ul>
    </section>}
    <div className="obs-explorer">
      <FacetPanel facets={facets} query={query} onChange={(next) => setSearch(formatQuery(next))} />
      <div className="obs-explorer-main">
        <QueryBar value={search} onSubmit={setSearch} facets={Object.fromEntries(facets.map((f) => [f.key, f.values.map((v) => v.value)]))} placeholder="e.g. -status:closed severity:high yarn" />
        {gaps.unread && <p className="notice warning">{gaps.unread}</p>}
        {data.trend.length > 0 && <TimeChart title="Detections" hint={data.trend.length > 1 ? "per severity" : `${data.trend[0].name} severity only`} series={data.trend} colorOf={(name) => SEVERITY_LINE[name]} rangeKey={data.range} format={count} integer totals />}
        {gaps.earlier && <small className="muted obs-block">{gaps.earlier}</small>}
        {!shown.length ? <p className="muted obs-empty">No signals match the search.</p> : <Paged rows={shown} reset={search}>{(page, pager) => <><div className="table-wrap ui-analytics-table-shell">
          <table className="ui-analytics-table obs-table">
            <thead><tr><th>Signal</th><th>Affected</th><th>Status</th><th className="num">Detections</th></tr></thead>
            <tbody>{page.map((s) => <tr key={s.id} className={`obs-row-open obs-event-row is-${s.status === "closed" ? "ok" : severityTone(s.severity) === "info" ? "ok" : severityTone(s.severity)}`} onClick={() => open(s.id)}>
              <td className="wrap-cell obs-siem-title"><SeverityChip severity={s.severity} /> <strong>{s.title}</strong><small className="muted obs-block">{s.rule} · {signalSource(s.rule)}{s.tactic ? ` · ${s.tactic}` : ""}{s.technique_id ? ` · ${s.technique_id}` : ""}</small></td>
              <td><Target signal={s} block /></td>
              <td><StatusChip signal={s} /><small className="muted obs-block">{s.assignee ? s.assignee : s.status === "closed" ? "" : "Unassigned"}</small></td>
              <td className="num"><strong>{count(s.matches)}</strong>{s.suppressed_matches > 0 && <small className="muted obs-block">+{count(s.suppressed_matches)} suppressed</small>}<small className="muted obs-block obs-nowrap" title={when(s.last_seen)}>last {ago(s.last_seen)} ago</small></td>
            </tr>)}</tbody>
          </table>
        </div>{pager}</>}</Paged>}
        <p className="muted">{freshness} A runtime detection is written once per workload, rule and program in ten minutes, and a detection rule once per window; later ones join the open signal. Closed signals stay listed for the range. Which rules run is set on Detection rules.</p>
      </div>
    </div>
    {panel}
  </div>;
}

export function SignalPanel({ api, workspace, id, canTriage, startClosing = false, onOpen, onChanged, onClose }: {
  api: ObservabilityApi; workspace: ObsWorkspace; id: number; canTriage: boolean;
  startClosing?: boolean; onOpen: (id: number) => void; onChanged: () => void; onClose: () => void;
}) {
  const [version, setVersion] = useState(0);
  const { data, error } = usePageData<ObsSiemSignalDetail>(() => api.siemSignal(workspace.cluster, workspace.project, id), [api, workspace.cluster, workspace.project, id, version]);
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState("");
  const [closing, setClosing] = useState(startClosing);
  const change = async (c: ObsSiemChange) => {
    setBusy(true);
    setProblem("");
    try {
      await api.changeSiemSignal(workspace.cluster, workspace.project, c);
      setVersion((v) => v + 1);
      setClosing(false);
      onChanged();
    } catch (e) {
      setProblem(e instanceof Error ? e.message : "The change could not be saved");
    } finally {
      setBusy(false);
    }
  };
  const s = data?.signal;
  // The agents' runtime rules report programs; detection rules report log lines.
  const newScript = s?.rule === "TD-013", runtime = Boolean(s?.rule.startsWith("TD-")) && !newScript;
  const header = <div><small className="muted">Signal #{id}{s ? ` · ${s.rule} · ${shownNamespace(s) ? `${s.namespace}/${s.workload}` : s.workload}` : ""}</small>
    <h3 className="obs-panel-title">{s ? s.title : "Security signal"}</h3>
    {s && <div className="obs-chip-row"><SeverityChip severity={s.severity} /><StatusChip signal={s} />{s.assignee && <span className="obs-chip">Assigned to {s.assignee}</span>}</div>}</div>;
  return <SidePanel label={`Security signal ${id}`} onClose={onClose} header={header}>
    {error ? <LoadError message={error} /> : !data || !s ? <Skeleton lines={8} /> : <div className="obs-page">
      {canTriage && <section className="obs-section">
        <div className="button-row">
          {s.status === "open" && <button type="button" className="button" disabled={busy} onClick={() => void change({ id, action: "status", status: "review" })}>Start review</button>}
          {s.status !== "closed" && <button type="button" className="button primary" disabled={busy} onClick={() => setClosing(true)}>Close…</button>}
          {s.status === "closed" && <button type="button" className="button" disabled={busy} onClick={() => void change({ id, action: "status", status: "open" })}>Reopen</button>}
          {s.assignee ? <button type="button" className="button" disabled={busy} onClick={() => void change({ id, action: "assign", assignee: "" })}>Unassign</button>
            : <button type="button" className="button" disabled={busy} onClick={() => void change({ id, action: "assign", assignee: "me" })}>Assign to me</button>}
        </div>
        {closing && s.status !== "closed" && <CloseForm busy={busy} suppressFirst={startClosing} onCancel={() => setClosing(false)} onSave={(resolution, note, days, reason) => void change({ id, action: "status", status: "closed", resolution, note, suppress_days: days || undefined, suppress_reason: reason || undefined })} />}
        {problem && <small className="notice error">{problem}</small>}
      </section>}
      {s.status === "closed" && s.suppressed_until && new Date(s.suppressed_until) > new Date() && <p className="notice">Suppressed until {when(s.suppressed_until)}: new detections of this rule on this workload are counted here ({count(s.suppressed_matches)} so far) and open nothing.</p>}
      <section className="obs-section">
        <h4>What happened</h4>
        <p>{data.rule.what || `Rule ${s.rule} fired on this workload.`}</p>
        {data.rule.why && <><h5 className="obs-subhead">Why it matters</h5><p className="muted">{data.rule.why}</p></>}
        <dl className="obs-kv">
          <dt>MITRE ATT&amp;CK</dt><dd>{s.tactic || "-"}{s.technique_id && <> · <a href={`https://attack.mitre.org/techniques/${s.technique_id.replace(".", "/")}/`} target="_blank" rel="noreferrer noopener">{s.technique_id} {s.technique}</a></>}</dd>
          <dt>{{ workload: "Workload", host: "Host", cluster: "Object", cloud: "Azure resource" }[signalTarget(s).kind]}</dt><dd><Target signal={s} /></dd>
          <dt>Source</dt><dd>{signalSource(s.rule)}</dd>
          <dt>Detections</dt><dd>{count(s.matches)}{s.suppressed_matches > 0 && <span className="muted"> · {count(s.suppressed_matches)} while suppressed</span>}</dd>
          <dt>First seen</dt><dd>{when(s.first_seen)}</dd>
          <dt>Last seen</dt><dd>{when(s.last_seen)} <span className="muted">({ago(s.last_seen)} ago)</span></dd>
        </dl>
      </section>
      <section className="obs-section">
        <h4>Evidence</h4>
        <dl className="obs-kv">
          {(runtime || s.entities.binaries.length > 0) && <>
            <dt>Programs</dt><dd>{s.entities.binaries.length ? s.entities.binaries.map((b) => <div key={b.name}><code className="obs-break">{b.name}</code> <small className="muted">×{count(b.count)}</small></div>) : "-"}</dd>
            <dt>Started by</dt><dd>{s.entities.parents.length ? s.entities.parents.map((b) => <div key={b.name}><code className="obs-break">{b.name}</code> <small className="muted">×{count(b.count)}</small></div>) : <span className="muted">the container runtime</span>}</dd>
          </>}
          {named("Users", s.entities.users)}
          {named("Addresses", s.entities.ips)}
          {named(newScript ? "New files" : "Requested paths", s.entities.paths)}
          {(runtime || s.entities.pods.length > 0) && <><dt>Pods</dt><dd>{s.entities.pods.length ? s.entities.pods.map((p) => <div key={p.name}><EntityLink entity={{ kind: "pod", namespace: s.namespace, name: p.name }} code /> <small className="muted">×{count(p.count)}</small></div>) : "-"}</dd></>}
          {(runtime || s.entities.nodes.length > 0) && <><dt>Nodes</dt><dd>{s.entities.nodes.length ? s.entities.nodes.map((n) => <div key={n.name}><EntityLink entity={{ kind: "node", name: n.name }} /> <small className="muted">×{count(n.count)}</small></div>) : "-"}</dd></>}
        </dl>
        {s.samples && s.samples.length > 0 && <ul className="obs-siem-samples">{s.samples.map((x, i) => <li key={i}>
          <span className="obs-timeline-time">{when(x.time)}</span>
          {x.pod && shownNamespace(s) ? <EntityLink entity={{ kind: "pod", namespace: s.namespace, name: x.pod }} code /> : x.node ? <small className="muted">{x.node}</small> : runtime ? <span className="muted">pod unknown</span> : null}
          {x.binary ? <>
            <code className="obs-break">{x.binary}</code>
            <small className="muted">started by {x.parent ? <code className="obs-break">{x.parent}</code> : "the container runtime"}</small>
            {x.line && <small className="muted obs-break">{x.line}</small>}
          </> : x.line && <code className="obs-break">{x.line}</code>}
        </li>)}</ul>}
        <p className="muted">{(s.samples?.length ?? 0) === 1 ? "The newest detection." : `The newest ${s.samples?.length ?? 0} detections.`} {runtime ? "The agent sends program paths only, never command-line arguments." : newScript ? "The agent sends the file's path only, never its content." : "Log lines are cut at 500 characters."}</p>
      </section>
      {data.rule.check.length > 0 && <section className="obs-section"><h4>What to check</h4><ol className="obs-steps">{data.rule.check.map((x) => <li key={x}>{x}</li>)}</ol></section>}
      {data.rule.contain.length > 0 && <section className="obs-section"><h4>How to contain it</h4><ol className="obs-steps">{data.rule.contain.map((x) => <li key={x}>{x}</li>)}</ol></section>}
      {data.rule.benign && <section className="obs-section"><h4>When it is benign</h4><p className="muted">{data.rule.benign}</p></section>}
      <section className="obs-section">
        <h4>Timeline</h4>
        <ol className="obs-timeline">{data.events.map((e, i) => <li key={i} className={`is-${e.kind === "created" ? "warn" : e.kind === "status" ? "info" : "ok"}`}>
          <span className="obs-timeline-time">{when(e.at)}</span><strong>{e.actor || "Detection"}</strong><span className="obs-break">{e.detail}</span>
        </li>)}</ol>
        {canTriage && <NoteForm busy={busy} onSave={(note) => void change({ id, action: "note", note })} />}
      </section>
      {data.related.length > 0 && <section className="obs-section">
        <h4>Other signals on this workload <small className="muted">last 30 days</small></h4>
        <ul className="obs-finding-list">{data.related.map((r) => <li key={r.id} className={`is-${r.status === "closed" ? "ok" : severityTone(r.severity)}`}>
          <div className="obs-finding-head"><SeverityChip severity={r.severity} /><button type="button" className="button-link" onClick={() => onOpen(r.id)}>{r.title}</button><StatusChip signal={r} /></div>
          <small className="muted">{r.rule} · {count(r.matches)} detections · last {ago(r.last_seen)} ago</small>
        </li>)}</ul>
      </section>}
    </div>}
  </SidePanel>;
}

/** A list of names a signal's lines named, with counts; nothing when there are none. */
function named(label: string, items: ObsNameCount[] | undefined) {
  if (!items?.length) return null;
  return <><dt>{label}</dt><dd>{items.map((x) => <div key={x.name}><code className="obs-break">{x.name}</code> <small className="muted">×{count(x.count)}</small></div>)}</dd></>;
}

const SUPPRESS_DAYS = [7, 30, 90, 365];

function CloseForm({ busy, suppressFirst = false, onSave, onCancel }: { busy: boolean; suppressFirst?: boolean; onSave: (resolution: Exclude<ObsSiemResolution, "">, note: string, days: number, reason: string) => void; onCancel: () => void }) {
  const [resolution, setResolution] = useState<Exclude<ObsSiemResolution, "">>("benign");
  const [note, setNote] = useState("");
  const [suppress, setSuppress] = useState(suppressFirst);
  const [days, setDays] = useState(30);
  const [reason, setReason] = useState("");
  const canSuppress = resolution !== "true_positive";
  const submit = (e: FormEvent) => {
    e.preventDefault();
    onSave(resolution, note.trim(), canSuppress && suppress ? days : 0, canSuppress && suppress ? reason.trim() : "");
  };
  return <form className="obs-decide" onSubmit={submit}>
    <fieldset className="obs-choice"><legend>Resolution</legend>
      {(Object.keys(RESOLUTION_LABELS) as Array<Exclude<ObsSiemResolution, "">>).map((r) => <label key={r}><input type="radio" name="resolution" value={r} checked={resolution === r} onChange={() => setResolution(r)} />{RESOLUTION_LABELS[r]}</label>)}
    </fieldset>
    <label>Note<textarea value={note} maxLength={2000} rows={2} onChange={(e) => setNote(e.target.value)} placeholder={resolution === "true_positive" ? "What happened and what was done" : "Why this is expected"} /></label>
    {canSuppress && <label className="obs-check"><input type="checkbox" checked={suppress} onChange={(e) => setSuppress(e.target.checked)} />Suppress this rule on this workload</label>}
    {canSuppress && suppress && <>
      <label>For<select value={days} onChange={(e) => setDays(Number(e.target.value))}>{SUPPRESS_DAYS.map((d) => <option key={d} value={d}>{d === 365 ? "1 year" : `${d} days`}</option>)}</select></label>
      <label>Reason<input value={reason} maxLength={2000} required onChange={(e) => setReason(e.target.value)} placeholder="e.g. yarn unpacks node under /tmp" /></label>
    </>}
    <div className="obs-decide-actions">
      <button type="submit" className="button primary" disabled={busy || (canSuppress && suppress && !reason.trim())}>Close signal</button>
      <button type="button" className="button-link" onClick={onCancel}>Cancel</button>
    </div>
  </form>;
}

function NoteForm({ busy, onSave }: { busy: boolean; onSave: (note: string) => void }) {
  const [note, setNote] = useState("");
  return <form className="obs-decide" onSubmit={(e) => { e.preventDefault(); if (note.trim()) { onSave(note.trim()); setNote(""); } }}>
    <label>Add a note<textarea value={note} maxLength={2000} rows={2} onChange={(e) => setNote(e.target.value)} placeholder="What you checked, who you asked" /></label>
    <div className="obs-decide-actions"><button type="submit" className="button" disabled={busy || !note.trim()}>Add note</button></div>
  </form>;
}
