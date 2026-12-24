import { useEffect, useMemo, useState, type FormEvent } from "react";
import { Dialog } from "../components/Dialog.tsx";
import { Icon } from "../components/Icon.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObsIncident, ObsIncidentChange, ObsIncidentDraft, ObsIncidentEvent, ObsIncidentSeverity, ObsIncidentStatus, ObservabilityApi, ObsWorkspace } from "../api/observability.ts";
import { SEVERITY_LABEL, SEVERITY_ORDER, STATUS_LABEL, duration, filterIncidents, incidentStats, lasted, sortIncidents, type IncidentFilter } from "../domain/incidents.ts";
import { IncidentStory } from "./IncidentStory.tsx";
import { useObsNav } from "./observabilityEntity.tsx";
import { useUrlFilter } from "./observabilityUrl.ts";
import { EmptyCard, LoadError, Stat, usePageData } from "./observabilityShared.tsx";

// Monitors › Incidents (2026-12-17): the problems people are working on.
// Opened from a Home issue or by hand; acknowledged by whoever takes it,
// resolved when it is fixed. The summary says how many need a person and how
// fast the team takes and fixes them (median time to acknowledge / resolve);
// the list puts what waits for a person first; the detail shows the steps as
// a track with the time each took, and every change on a timeline.

const SEVERITY_TONE: Record<ObsIncidentSeverity, string> = { critical: "bad", high: "warn", medium: "info", low: "muted" };
const STATUS_TONE: Record<ObsIncidentStatus, string> = { open: "bad", acknowledged: "warn", resolved: "ok" };
const EVENT_TEXT: Record<ObsIncidentEvent["kind"], (e: ObsIncidentEvent) => string> = {
  opened: (e) => `opened it${e.text ? ` as ${SEVERITY_LABEL[e.text as ObsIncidentSeverity]?.toLowerCase() ?? e.text}` : ""}`,
  acknowledged: () => "acknowledged it",
  resolved: () => "resolved it",
  reopened: () => "reopened it",
  assigned: (e) => (e.text ? `assigned it to ${e.text}` : "unassigned it"),
  severity: (e) => `changed severity to ${SEVERITY_LABEL[e.text as ObsIncidentSeverity]?.toLowerCase() ?? e.text}`,
  note: () => "added a note",
};
const EVENT_ICON: Record<ObsIncidentEvent["kind"], "alert" | "check" | "repeat" | "users" | "pulse" | "chat"> = {
  opened: "alert", acknowledged: "users", resolved: "check", reopened: "repeat", assigned: "users", severity: "pulse", note: "chat",
};

const clock = (iso: string) => new Date(iso).toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" });
const initials = (name: string) => name.split(/[\s._-]+/).filter(Boolean).slice(0, 2).map((p) => p[0]!.toUpperCase()).join("") || "?";

function SeverityChip({ severity }: { severity: ObsIncidentSeverity }) {
  return <span className={`obs-inc-sev is-${SEVERITY_TONE[severity]}`}>{SEVERITY_LABEL[severity] ?? severity}</span>;
}
function StatusChip({ status }: { status: ObsIncidentStatus }) {
  return <span className={`obs-inc-status is-${STATUS_TONE[status]}`}><span className="obs-inc-status-dot" aria-hidden="true" />{STATUS_LABEL[status] ?? status}</span>;
}

/** Opening an incident: from a Home issue (seeded) or from scratch. */
export function OpenIncidentDialog({ api, workspace, seed, onClose, onOpened }: {
  api: ObservabilityApi; workspace: ObsWorkspace; seed?: Partial<ObsIncidentDraft>; onClose: () => void; onOpened: (incident: ObsIncident) => void;
}) {
  const [draft, setDraft] = useState<ObsIncidentDraft>({ title: "", service: "", severity: "high", summary: "", assignee: "", ...seed });
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const set = <K extends keyof ObsIncidentDraft>(key: K, value: ObsIncidentDraft[K]) => setDraft((d) => ({ ...d, [key]: value }));
  async function submit(event: FormEvent) {
    event.preventDefault();
    if (busy || !draft.title.trim()) return;
    setBusy(true); setError("");
    try {
      const { incident } = await api.openIncident(workspace.cluster, workspace.project, { ...draft, title: draft.title.trim(), summary: draft.summary.trim() });
      onOpened(incident);
    } catch (err) { setError((err as Error).message); setBusy(false); }
  }
  return <Dialog label="Open an incident" className="obs-incident-dialog" onClose={() => { if (!busy) onClose(); }}>
    <h3>Open incident</h3>
    <p className="muted">Everyone on the workspace sees it under Monitors › Incidents. Whoever takes it acknowledges it there.</p>
    <form onSubmit={submit} noValidate>
      <fieldset disabled={busy} className="obs-page obs-editor">
        <label><span>Title</span><input required maxLength={255} value={draft.title} onChange={(e) => set("title", e.target.value)} placeholder="What is broken, for whom" /></label>
        <div className="obs-inc-form-row">
          <label><span>Service or host</span><input maxLength={255} value={draft.service} onChange={(e) => set("service", e.target.value)} /></label>
          <label><span>Severity</span><select value={draft.severity} onChange={(e) => set("severity", e.target.value as ObsIncidentSeverity)}>
            {SEVERITY_ORDER.map((s) => <option key={s} value={s}>{SEVERITY_LABEL[s]}</option>)}</select></label>
        </div>
        <label><span>Assign to <small className="muted">(optional)</small></span><input maxLength={255} value={draft.assignee ?? ""} onChange={(e) => set("assignee", e.target.value)} placeholder="Leave empty: whoever acknowledges takes it" /></label>
        <label><span>What is known</span><textarea rows={5} maxLength={4000} value={draft.summary} onChange={(e) => set("summary", e.target.value)} /></label>
        {error && <div className="notice error" role="alert">{error}</div>}
        <div className="button-row">
          <button type="submit" className="btn btn-primary" disabled={!draft.title.trim()}>{busy ? "Opening…" : "Open incident"}</button>
          <button type="button" className="btn btn-secondary" onClick={onClose}>Cancel</button>
        </div>
      </fieldset>
    </form>
  </Dialog>;
}

/** The three steps as a track: each reached step is filled, and the line between two steps says how long it took. */
function StepTrack({ incident, now }: { incident: ObsIncident; now: number }) {
  const created = Date.parse(incident.created_at);
  const acked = incident.acknowledged_at ? Date.parse(incident.acknowledged_at) : null;
  const resolved = incident.status === "resolved" && incident.resolved_at ? Date.parse(incident.resolved_at) : null;
  const steps = [
    { key: "opened", label: "Opened", at: created, done: true },
    { key: "acknowledged", label: "Acknowledged", at: acked, done: acked !== null },
    { key: "resolved", label: "Resolved", at: resolved, done: resolved !== null },
  ];
  // The running leg: from the last reached step to now.
  const legs = [
    acked !== null ? { text: duration(acked - created), live: false } : { text: duration(now - created), live: true },
    resolved !== null && acked !== null ? { text: duration(resolved - acked), live: false } : acked !== null ? { text: duration(now - acked), live: true } : null,
  ];
  return <ol className="obs-inc-track" aria-label="Progress">
    {steps.map((s, i) => <li key={s.key} className={`${s.done ? "is-done" : ""}${s.key === "resolved" && s.done ? " is-ok" : ""}`}>
      <span className="obs-inc-track-dot" aria-hidden="true">{s.done && <Icon name="check" />}</span>
      <span className="obs-inc-track-label">{s.label}<small className="muted">{s.at ? clock(new Date(s.at).toISOString()) : "not yet"}</small></span>
      {i < 2 && <span className={`obs-inc-track-leg${legs[i]?.live ? " is-live" : ""}${legs[i] ? "" : " is-empty"}`}>{legs[i] && <small>{legs[i]!.live ? `${legs[i]!.text} so far` : legs[i]!.text}</small>}</span>}
    </li>)}
  </ol>;
}

function IncidentDetail({ api, workspace, incident, canEdit, now, onChanged }: { api: ObservabilityApi; workspace: ObsWorkspace; incident: ObsIncident; canEdit: boolean; now: number; onChanged: (i: ObsIncident) => void }) {
  const nav = useObsNav();
  const [note, setNote] = useState("");
  const [assignee, setAssignee] = useState(incident.assignee);
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  useEffect(() => { setAssignee(incident.assignee); setError(""); }, [incident.id, incident.assignee]);
  async function change(what: string, ch: ObsIncidentChange) {
    setBusy(what); setError("");
    try {
      const { incident: next } = await api.changeIncident(workspace.cluster, workspace.project, incident.id, ch);
      if (ch.note) setNote("");
      onChanged(next);
    } catch (err) { setError((err as Error).message); } finally { setBusy(""); }
  }
  const events = [...incident.timeline].reverse();
  return <article className="card obs-inc-detail" aria-label={`Incident ${incident.id}`} key={incident.id}>
    <header className="obs-inc-detail-head">
      <div className="obs-inc-detail-chips"><span className="obs-inc-id">#{incident.id}</span><SeverityChip severity={incident.severity} /><StatusChip status={incident.status} /></div>
      <h3>{incident.title}</h3>
      <small className="muted">
        {incident.service && <>{nav ? <button type="button" className="obs-link" onClick={() => nav.open({ kind: "service", name: incident.service })}>{incident.service}</button> : incident.service} · </>}
        opened by {incident.created_by || "someone"} {duration(now - Date.parse(incident.created_at))} ago
      </small>
    </header>
    <StepTrack incident={incident} now={now} />
    {canEdit && <div className="obs-inc-actions">
      {incident.status === "open" && <button type="button" className="btn btn-primary" disabled={!!busy} onClick={() => void change("ack", { status: "acknowledged" })}><Icon name="users" />{busy === "ack" ? "Taking it…" : "Acknowledge"}</button>}
      {incident.status !== "resolved" && <button type="button" className={`btn ${incident.status === "open" ? "btn-secondary" : "btn-primary"}`} disabled={!!busy} onClick={() => void change("resolve", { status: "resolved" })}><Icon name="check" />{busy === "resolve" ? "Resolving…" : "Resolve"}</button>}
      {incident.status === "resolved" && <button type="button" className="btn btn-secondary" disabled={!!busy} onClick={() => void change("reopen", { status: "open" })}><Icon name="repeat" />Reopen</button>}
      <label className="obs-inc-inline"><span className="obs-sr">Severity</span><select aria-label="Severity" value={incident.severity} disabled={!!busy} onChange={(e) => void change("sev", { severity: e.target.value as ObsIncidentSeverity })}>
        {SEVERITY_ORDER.map((s) => <option key={s} value={s}>{SEVERITY_LABEL[s]}</option>)}</select></label>
    </div>}
    {error && <div className="notice error" role="alert">{error}</div>}
    {incident.summary && <section className="obs-inc-section"><h5>What is known</h5><p className="obs-inc-summary">{incident.summary}</p></section>}
    <IncidentStory key={incident.id} api={api} workspace={workspace} incident={incident} now={now} />
    <section className="obs-inc-section">
      <h5>Owner</h5>
      {canEdit ? <form className="obs-inc-assign" onSubmit={(e) => { e.preventDefault(); if (assignee.trim() !== incident.assignee) void change("assign", { assignee: assignee.trim() }); }}>
        <span className="obs-inc-avatar" aria-hidden="true">{incident.assignee ? initials(incident.assignee) : "–"}</span>
        <input aria-label="Assignee" maxLength={255} value={assignee} placeholder="Nobody yet" onChange={(e) => setAssignee(e.target.value)} />
        <button type="submit" className="btn btn-secondary" disabled={!!busy || assignee.trim() === incident.assignee}>Assign</button>
      </form> : <p>{incident.assignee || <span className="muted">Nobody yet</span>}</p>}
    </section>
    <section className="obs-inc-section">
      <h5>Timeline</h5>
      {canEdit && <form className="obs-inc-note" onSubmit={(e) => { e.preventDefault(); if (note.trim()) void change("note", { note: note.trim() }); }}>
        <textarea aria-label="Add a note" rows={2} maxLength={2000} value={note} placeholder="What you found, tried or decided" onChange={(e) => setNote(e.target.value)} />
        <button type="submit" className="btn btn-secondary" disabled={!!busy || !note.trim()}>{busy === "note" ? "Adding…" : "Add note"}</button>
      </form>}
      <ol className="obs-inc-timeline">{events.map((e, i) => <li key={`${e.time}-${e.kind}-${events.length - i}`} className={`is-${e.kind}`}>
        <span className="obs-inc-timeline-mark" aria-hidden="true"><Icon name={EVENT_ICON[e.kind] ?? "pulse"} /></span>
        <div><p><strong>{e.by || "someone"}</strong> {EVENT_TEXT[e.kind]?.(e) ?? e.kind}<time dateTime={e.time} className="muted"> · {clock(e.time)}</time></p>
          {e.kind === "note" && e.text && <p className="obs-inc-note-text">{e.text}</p>}</div>
      </li>)}</ol>
    </section>
  </article>;
}

/** Unresolved incidents by severity as one bar, so the mix reads at a glance. */
function SeverityMix({ active }: { active: Record<ObsIncidentSeverity, number> }) {
  const total = SEVERITY_ORDER.reduce((sum, s) => sum + active[s], 0);
  return <section className="card obs-inc-mix" aria-label="Active incidents by severity">
    <div className="obs-inc-mix-head"><strong>{total ? `${total} active` : "Nothing active"}</strong><small className="muted">by severity</small></div>
    <div className="obs-inc-mix-bar" role="img" aria-label={SEVERITY_ORDER.map((s) => `${active[s]} ${SEVERITY_LABEL[s].toLowerCase()}`).join(", ")}>
      {total === 0 ? <span className="is-empty" style={{ flexGrow: 1 }} /> : SEVERITY_ORDER.filter((s) => active[s] > 0).map((s) => <span key={s} className={`is-${SEVERITY_TONE[s]}`} style={{ flexGrow: active[s] }} title={`${active[s]} ${SEVERITY_LABEL[s]}`} />)}
    </div>
    <ul className="obs-inc-mix-legend">{SEVERITY_ORDER.map((s) => <li key={s}><span className={`obs-inc-mix-swatch is-${SEVERITY_TONE[s]}`} aria-hidden="true" />{SEVERITY_LABEL[s]} <strong>{active[s]}</strong></li>)}</ul>
  </section>;
}

const STATUS_FILTERS: ReadonlyArray<readonly [IncidentFilter["status"], string]> = [["active", "Active"], ["open", "Needs a person"], ["acknowledged", "In progress"], ["resolved", "Resolved"], ["all", "All"]];

export function IncidentsTab({ api, workspace, tick, showToast }: { api: ObservabilityApi; workspace: ObsWorkspace; tick: number; showToast: (m: string) => void }) {
  const [reload, setReload] = useState(0);
  const { data, error } = usePageData(() => api.incidents(workspace.cluster, workspace.project), [api, workspace.cluster, workspace.project, tick, reload]);
  const [filter, setFilter] = useUrlFilter<IncidentFilter & { id: number }>("incidents", { status: "active", severity: "", text: "", id: 0 });
  const [opening, setOpening] = useState(false);
  // A change shows at once, before the next read brings it back.
  const [local, setLocal] = useState<Record<number, ObsIncident>>({});
  useEffect(() => { setLocal({}); }, [data]);
  const now = Date.now();
  const all = useMemo(() => (data ? data.incidents.map((i) => local[i.id] ?? i) : []), [data, local]);
  const stats = useMemo(() => incidentStats(all, now), [all, now]);
  const shown = useMemo(() => sortIncidents(filterIncidents(all, filter)), [all, filter]);
  if (error) return <LoadError message={error} />;
  if (!data) return <div className="obs-page"><Skeleton lines={2} /><Skeleton lines={8} /></div>;
  const selected = all.find((i) => i.id === filter.id) ?? shown[0] ?? null;
  const pick = (id: number) => setFilter({ ...filter, id }, { push: true });
  const changed = (next: ObsIncident) => { setLocal((l) => ({ ...l, [next.id]: next })); setReload((v) => v + 1); };
  return <div className="obs-page obs-incidents">
    <div className="obs-dash-head">
      <p className="muted">The problems being worked on. Open one from an issue on Home or here; whoever takes it acknowledges it, and it is resolved once it is fixed.</p>
      {data.can_edit && <button type="button" className="btn btn-primary" onClick={() => setOpening(true)}><Icon name="plus" />Open incident</button>}
    </div>
    <div className="obs-inc-summary-row">
      <div className="card-grid obs-stats">
        <Stat label="Needs a person" value={String(stats.open)} state={stats.open ? "bad" : undefined} note="open, not acknowledged" hue="errors" />
        <Stat label="In progress" value={String(stats.acknowledged)} state={stats.acknowledged ? "warn" : undefined} note={stats.oldestActive !== null ? `oldest ${duration(stats.oldestActive)}` : "acknowledged"} hue="saturation" />
        <Stat label="Time to acknowledge" value={duration(stats.mtta)} note="median" hue="latency" />
        <Stat label="Time to resolve" value={duration(stats.mttr)} note={`median of ${stats.resolved} resolved`} hue="throughput" />
      </div>
      <SeverityMix active={stats.active} />
    </div>
    {all.length === 0 ? <EmptyCard icon="check" title="No incidents" tone="ok">
      <small className="muted obs-block">{data.can_edit ? "When something on Home needs people to work on it, open an incident from the issue: its context comes along." : "Incidents your team opens show here."}</small>
    </EmptyCard> : <>
      <div className="obs-inc-toolbar">
        <div className="obs-inc-seg" role="group" aria-label="Show incidents">
          {STATUS_FILTERS.map(([key, label]) => <button key={key} type="button" aria-pressed={filter.status === key} onClick={() => setFilter({ ...filter, status: key, id: 0 })}>{label}</button>)}
        </div>
        <label><span className="obs-sr">Severity</span><select aria-label="Severity" value={filter.severity} onChange={(e) => setFilter({ ...filter, severity: e.target.value as IncidentFilter["severity"], id: 0 })}>
          <option value="">Every severity</option>{SEVERITY_ORDER.map((s) => <option key={s} value={s}>{SEVERITY_LABEL[s]}</option>)}</select></label>
        <label className="obs-home-search"><span className="obs-sr">Search incidents</span><Icon name="search" /><input type="search" placeholder="Title, service or owner" value={filter.text} onChange={(e) => setFilter({ ...filter, text: e.target.value, id: 0 })} /></label>
      </div>
      <div className="obs-inc-split">
        <ul className="obs-inc-list" aria-label="Incidents">
          {shown.length === 0 && <li className="obs-inc-none muted">No incident matches.</li>}
          {shown.map((i) => <li key={i.id}>
            <button type="button" className={`obs-inc-row is-${STATUS_TONE[i.status]}${selected?.id === i.id ? " is-selected" : ""}`} aria-current={selected?.id === i.id} onClick={() => pick(i.id)}>
              <span className={`obs-inc-row-edge is-${SEVERITY_TONE[i.severity]}`} aria-hidden="true" />
              <span className="obs-inc-row-main">
                <span className="obs-inc-row-top"><span className="obs-inc-id">#{i.id}</span><SeverityChip severity={i.severity} /><StatusChip status={i.status} /></span>
                <strong>{i.title}</strong>
                <small className="muted">{i.service || "No service"} · {i.status === "resolved" ? `took ${duration(lasted(i, now))}` : `going ${duration(lasted(i, now))}`}</small>
              </span>
              <span className="obs-inc-avatar" title={i.assignee || "Nobody yet"} aria-label={i.assignee ? `Owner ${i.assignee}` : "No owner"}>{i.assignee ? initials(i.assignee) : "–"}</span>
            </button>
          </li>)}
        </ul>
        {selected && <IncidentDetail api={api} workspace={workspace} incident={selected} canEdit={data.can_edit} now={now} onChanged={changed} />}
      </div>
    </>}
    {opening && <OpenIncidentDialog api={api} workspace={workspace} onClose={() => setOpening(false)}
      onOpened={(incident) => { setOpening(false); changed(incident); setFilter({ status: "active", severity: "", text: "", id: incident.id }); showToast(`Incident #${incident.id} opened`); }} />}
  </div>;
}
