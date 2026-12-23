// Manage Observability › Hub: whether the hub keeps what the agents send, and how
// its own components are doing. Administrators only: the rows are the hub's
// pods, not a workspace a team was granted.
import { useEffect, useState, type FormEvent, type ReactNode } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObservabilityApi } from "../api/observability.ts";
import type { ObsHubAlert, ObsHubAutoGrow, ObsHubClaim, ObsHubGuardSettings, ObsHubSettingsState, ObsHubSignal, ObsHubTraceThin, ObsHubVolume, ObsHubVolumeAlert } from "../api/observability.ts";
import { HUB_ALERT_DEFAULT, HUB_GROW_LIMITS, hubGrowDefault, hubGrowProblem, HUB_GUARD_STORES, HUB_METRIC_RETENTION_LIMITS, HUB_RETENTION_STORES, HUB_VOLUME_MAX_GIB, hubAlertOverrides, hubAlertProblem, hubGuardProblem, hubMetricRetentionDays, hubMetricRetentionProblem, hubGuardStoresShown, hubRetentionNote, hubRetentionProblem, hubSettingsStatus, hubTraceThinDefault, hubTraceThinProblem, hubVolumeGrowth, hubVolumeProblem, hubVolumeState } from "../domain/observabilityHubSettings.ts";
import { Meter, Sparkline, bytes, fixed, usePageData } from "./observabilityShared.tsx";
import { AnimatedText } from "./observabilityLive.tsx";
import { SidePanel } from "./observabilityKit.tsx";

// Above these a component is close to being killed for memory, or losing data.
const MEMORY_WARN = 0.85;
const DROPPED_WARN = 1;
const DROPPED_BAD = 5;

function droppedState(percent: number | null): "bad" | "warn" | undefined {
  if (percent === null) return undefined;
  if (percent >= DROPPED_BAD) return "bad";
  if (percent >= DROPPED_WARN) return "warn";
  return undefined;
}

function percentText(percent: number | null): string {
  if (percent === null) return "-";
  return percent > 0 && percent < 0.1 ? "<0.1%" : `${fixed(percent, 1)}%`;
}

const COUNT = new Intl.NumberFormat("en-US", { maximumFractionDigits: 0 });
const count = (n: number) => COUNT.format(n);

const STATE_CLASS = { bad: " is-bad", warn: " is-warn" } as const;

function stateClass(percent: number | null): string {
  const state = droppedState(percent);
  return state ? STATE_CLASS[state] : "";
}

function chips(items: Array<{ name: string; count: number }>) {
  return items.length ? items.map((r) => <span key={r.name} className="obs-chip">{r.name.replace(/_/g, " ")} {count(r.count)}</span>) : "-";
}

/** Seconds for a dot to cross the flow: faster as more arrives, between 0.9s and 6s. */
function flowSeconds(perSecond: number | null): number | null {
  if (perSecond === null || perSecond <= 0) return null;
  return Math.max(0.9, Math.min(6, 7 - 1.5 * Math.log10(perSecond + 1)));
}

/** Agents → hub → store for each signal; dots move at the rate data arrives, red while it is being lost. */
function HubFlow({ signals }: { signals: ObsHubSignal[] }) {
  return <div className="hub-flow" aria-label="Data flowing from the agents through the hub to the stores">
    {signals.map((s) => {
      const now = s.now_per_second ?? s.per_second;
      const seconds = s.measured ? flowSeconds(now) : null;
      const losing = (s.recent_dropped_percent ?? 0) >= DROPPED_WARN;
      return <div key={s.key} className={`hub-flow-row${seconds === null ? " is-idle" : ""}${losing ? " is-losing" : ""}`}>
        <span className="hub-flow-name">{s.label}</span>
        <span className="hub-flow-end">Agents</span>
        <span className="hub-flow-track" aria-hidden="true" style={seconds === null ? undefined : { ["--flow-duration" as string]: `${seconds}s` }}>
          {seconds !== null && [0, 1, 2].map((i) => <i key={i} style={{ animationDelay: `${(-seconds * i) / 3}s` }} />)}
        </span>
        <span className="hub-flow-end">Store</span>
        <span className="hub-flow-rate">{now === null || !s.measured ? "-" : <AnimatedText text={`${count(now)}/s`} />}</span>
      </div>;
    })}
  </div>;
}

const SEVERITY_STATE: Record<string, "bad" | "warn" | "ok"> = { critical: "bad", warning: "warn", info: "ok" };
const SEVERITY_LABEL: Record<string, string> = { critical: "Critical", warning: "Warning", info: "Info" };

/** The hub's own health rules that are firing now (the hub evaluates them every minute). */
function HubAlerts({ alerts }: { alerts: ObsHubAlert[] }) {
  return <section className="agent-install-card">
    <div className="manage-obs-head"><div><h3>Hub alerts</h3><p>Rules the hub checks every minute against itself: full or filling disks, stores not answering, traces or their metrics not being stored.</p></div></div>
    {!alerts.length ? <p className="muted obs-empty">Nothing firing.</p> :
    <ul className="hub-alerts">{alerts.map((a) => {
      const state = SEVERITY_STATE[a.severity] ?? "warn";
      return <li key={`${a.key}|${a.summary}`}>
        <span className="hub-signal"><span className={`hub-signal-dot is-${state}`} aria-hidden="true" /><strong>{SEVERITY_LABEL[a.severity] ?? a.severity}</strong></span>
        <span>{a.summary}</span>
      </li>;
    })}</ul>}
  </section>;
}

function when(iso: string | null): string {
  if (!iso) return "-";
  const date = new Date(iso);
  return `${date.toLocaleDateString("en-GB", { day: "2-digit", month: "short" })} ${date.toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" })}`;
}

/** A disk's Full cell: bad past its critical alert or with a stuck guard, warning past its warning alert or where its guard starts deleting. */
function fullState(v: ObsHubVolume, alert: ObsHubVolumeAlert): string {
  const pct = v.used_percent;
  if (v.guard?.stuck || (pct !== null && pct >= alert.critical_percent)) return " is-bad";
  if (pct !== null && pct >= Math.min(alert.warning_percent, v.guard?.high_percent ?? 100)) return " is-warn";
  return "";
}

function guardText(v: ObsHubVolume): string {
  if (!v.guard) return "Alert only";
  if (v.guard.stuck) return `Over ${fixed(v.guard.high_percent, 0)}% with only recent data left`;
  return `Oldest data deleted past ${fixed(v.guard.high_percent, 0)}%`;
}

function deletedCells(v: ObsHubVolume) {
  return <>
    <td className="num">{!v.guard ? "-" : v.guard.deleted_blocks ? <>{count(v.guard.deleted_blocks)} blocks<small className="muted obs-block">{bytes(v.guard.deleted_bytes)}</small></> : "0"}</td>
    <td>{v.guard ? when(v.guard.last_deleted_at) : "-"}</td>
  </>;
}

const DISK_INTRO = "A full disk stops a store from taking data. The trace and profile stores delete their oldest data once their disk passes its limit, so new data keeps arriving; deleted is over the last 24 hours.";

/** Each disk the hub writes, read only: before the settings load, or when they cannot. */
function HubVolumes({ volumes, note }: { volumes: ObsHubVolume[]; note?: string }) {
  return <section className="agent-install-card">
    <div className="manage-obs-head"><div><h3>Disks</h3><p>{DISK_INTRO}</p></div></div>
    {note && <div className="notice">{note}</div>}
    {!volumes.length ? <p className="muted obs-empty">No figures yet: disk usage is read from the hub's nodes every minute.</p> :
    <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
      <thead><tr><th>Component</th><th className="num">Used</th><th className="num">Size</th><th className="num">Full</th><th>When full</th><th className="num">Deleted, 24h</th><th>Last deleted</th></tr></thead>
      <tbody>{volumes.map((v) => <tr key={v.claim ?? v.role}>
        <td>{v.role}</td>
        <td className="num">{bytes(v.used_bytes)}</td>
        <td className="num">{bytes(v.capacity_bytes)}</td>
        <td className={`num${fullState(v, HUB_ALERT_DEFAULT)}`}>{v.used_percent === null ? "-" : <><Meter value={v.used_percent} />{Math.round(v.used_percent)}%</>}</td>
        <td className={v.guard?.stuck ? "is-bad" : undefined}>{v.guard ? guardText(v) : <span className="muted">Alert only</span>}</td>
        {deletedCells(v)}
      </tr>)}</tbody>
    </table></div>}
  </section>;
}

/** How much a disk can still grow, in words. */
function roomText(c: ObsHubClaim): string {
  if (!c.expandable) return "Cannot grow";
  if (c.max_growth_gib < 0) return "Room to grow not known yet";
  if (c.max_growth_gib === 0) return "No room to grow";
  return `Room for ${c.max_growth_gib} GiB more`;
}

type SettingsDraft = {
  guards: Record<string, ObsHubGuardSettings>;
  retention: Record<string, number>;
  volumes: Record<string, number>;
  alerts: Record<string, ObsHubVolumeAlert>;
  /** Auto-grow by claim; null when the volume only alerts. */
  grow: Record<string, ObsHubAutoGrow | null>;
  /** Null while the hub's controller does not manage metric retention. */
  metricDays: number | null;
  /** What stays of older traces. */
  thin: ObsHubTraceThin;
};

/** The metric retention the hub runs now, in days, or null when its controller does not say. */
function metricDaysNow(state: ObsHubSettingsState): number | null {
  return state.settings.metric_retention_days || hubMetricRetentionDays(state.metric_retention);
}

function draftOf(state: ObsHubSettingsState): SettingsDraft {
  const saved = state.settings.volume_gib ?? {};
  const alerts = state.settings.volume_alerts ?? {};
  return {
    guards: Object.fromEntries(HUB_GUARD_STORES.map(([store]) => [store, { ...state.settings.guards[store] }])),
    retention: Object.fromEntries(HUB_RETENTION_STORES.map(([kind]) => [kind, state.settings.retention_hours?.[kind] ?? 360])),
    volumes: Object.fromEntries((state.volumes ?? []).map((c) => [c.name, Math.max(saved[c.name] ?? 0, c.requested_gib)])),
    alerts: Object.fromEntries((state.volumes ?? []).map((c) => [c.name, { ...(alerts[c.name] ?? HUB_ALERT_DEFAULT) }])),
    grow: Object.fromEntries((state.volumes ?? []).map((c) => [c.name, state.settings.auto_grow?.[c.name] ? { ...state.settings.auto_grow[c.name] } : null])),
    metricDays: metricDaysNow(state),
    thin: { ...(state.settings.trace_thin ?? hubTraceThinDefault()) },
  };
}

/**
 * The hub's disks, and everything an administrator sets about them in one
 * table: size, when each alerts, and what a guarded store deletes when full;
 * then how long each kind of data is kept. Saved here, the hub's controller
 * applies it within about a minute; only metric retention restarts a store.
 */
function HubDisks({ api, tick, volumes }: { api: ObservabilityApi; tick: number; volumes: ObsHubVolume[] }) {
  const [state, setState] = useState<ObsHubSettingsState | null>(null);
  const [draft, setDraft] = useState<SettingsDraft | null>(null);
  const [dirty, setDirty] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  /** The disk whose settings are open in the side panel. */
  const [editing, setEditing] = useState<string | null>(null);
  /** Opens a disk's panel at one of its groups, so a click on a summary lands on what it summarises. */
  const openAt = (key: string, group: "alerts" | "fills") => {
    setEditing(key);
    requestAnimationFrame(() => requestAnimationFrame(() => {
      const el = document.querySelector<HTMLElement>(`[data-hub-disk-group="${group}"]`);
      el?.scrollIntoView({ block: "start", behavior: "smooth" });
      el?.querySelector<HTMLElement>("input")?.focus({ preventScroll: true });
    }));
  };

  useEffect(() => {
    let live = true;
    api.hubSettings().then((next) => {
      if (!live) return;
      setState(next);
      setDraft((current) => (dirty && current ? current : draftOf(next)));
    }).catch((err: Error) => { if (live) setError(err.message); });
    return () => { live = false; };
  }, [api, tick, dirty]);

  if (!state || !draft) return <HubVolumes volumes={volumes} note={error ? `Settings could not be read: ${error}` : undefined} />;
  const claims = new Map((state.volumes ?? []).map((c) => [c.name, c]));
  const roleOf = new Map(volumes.filter((v) => v.claim).map((v) => [v.claim as string, v.role]));
  const guardStores = hubGuardStoresShown(volumes);
  const shown = new Set(guardStores.map(([store]) => store));
  const metricNow = metricDaysNow(state);
  /** Why one disk's settings cannot be saved as they are. */
  const rowProblems = (v: ObsHubVolume, c: ObsHubClaim | undefined, store: string): string[] => {
    const g = store ? draft.guards[store] : undefined;
    const grow = c ? draft.grow[c.name] : null;
    return [
      c ? hubVolumeProblem(c, draft.volumes[c.name]) : "",
      c ? hubAlertProblem(draft.alerts[c.name]) : "",
      c && grow ? hubGrowProblem(grow, c) : "",
      grow && g?.enabled && grow.at_percent >= g.high_percent ? `Grow below ${g.high_percent}%, where the oldest data starts being deleted, or it never grows.` : "",
      g ? hubGuardProblem(g) : "",
    ].filter(Boolean);
  };
  const base = draftOf(state);
  const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
  const rowChanged = (c: ObsHubClaim | undefined, store: string) =>
    (!!c && (draft.volumes[c.name] !== base.volumes[c.name] || !same(draft.alerts[c.name], base.alerts[c.name]) || !same(draft.grow[c.name], base.grow[c.name])))
    || (!!store && !same(draft.guards[store], base.guards[store]));
  const shownRows = volumes.map((v) => ({ v, claim: v.claim ? claims.get(v.claim) : undefined, store: v.guard?.store && shown.has(v.guard.store) ? v.guard.store : "" }));
  const shownStores = new Set(shownRows.map((r) => r.store).filter(Boolean));
  const problems = [
    // A guard whose store has no row here is still saved.
    ...guardStores.filter(([store]) => !shownStores.has(store)).map(([store, label]) => [label, hubGuardProblem(draft.guards[store])] as const),
    ...(claims.size ? HUB_RETENTION_STORES.map(([kind, label, guard]) => [`${label} retention`, hubRetentionProblem(draft.retention[kind], guard && shown.has(guard) ? draft.guards[guard] : undefined)] as const) : []),
    ...shownRows.flatMap((r) => rowProblems(r.v, r.claim, r.store).map((problem) => [r.v.role, problem] as const)),
    ...(claims.size ? [["Older traces", hubTraceThinProblem(draft.thin, draft.retention.traces)] as const] : []),
    ...(draft.metricDays !== null ? [["Metric retention", hubMetricRetentionProblem(draft.metricDays)] as const] : []),
  ].filter(([, problem]) => problem);
  // The open disk shows its own problems in the panel; the rest are listed under the form.
  const listed = problems.filter(([label]) => !shownRows.some((r) => r.v.role === label && editing === (r.v.claim ?? r.v.role)));
  const editable = shownRows.filter((r) => !!r.claim || !!r.store).map((r) => r.v.claim ?? r.v.role);
  /** Puts one disk's settings back to what is saved. */
  const revert = (c: ObsHubClaim | undefined, store: string) => edit((d) => ({
    ...d,
    ...(c ? { volumes: { ...d.volumes, [c.name]: base.volumes[c.name] }, alerts: { ...d.alerts, [c.name]: base.alerts[c.name] }, grow: { ...d.grow, [c.name]: base.grow[c.name] } } : {}),
    ...(store ? { guards: { ...d.guards, [store]: base.guards[store] } } : {}),
  }));
  const status = hubSettingsStatus(state, Date.now());
  const growth = hubVolumeGrowth([...claims.values()], draft.volumes);
  const metricChanged = draft.metricDays !== null && draft.metricDays !== metricNow;

  function edit(patch: (current: SettingsDraft) => SettingsDraft) {
    setDraft((current) => current && patch(current));
    setDirty(true);
  }
  const changeGuard = (store: string, patch: Partial<ObsHubGuardSettings>) => edit((d) => ({ ...d, guards: { ...d.guards, [store]: { ...d.guards[store], ...patch } } }));
  const changeRetention = (kind: string, hours: number) => edit((d) => ({ ...d, retention: { ...d.retention, [kind]: hours } }));
  const changeThin = (patch: Partial<ObsHubTraceThin>) => edit((d) => ({ ...d, thin: { ...d.thin, ...patch } }));
  const changeVolume = (name: string, gib: number) => edit((d) => ({ ...d, volumes: { ...d.volumes, [name]: gib } }));
  const changeAlert = (name: string, patch: Partial<ObsHubVolumeAlert>) => edit((d) => ({ ...d, alerts: { ...d.alerts, [name]: { ...d.alerts[name], ...patch } } }));
  const changeGrow = (name: string, patch: Partial<ObsHubAutoGrow> | null) => edit((d) => ({ ...d, grow: { ...d.grow, [name]: patch === null ? null : { ...(d.grow[name] ?? hubGrowDefault(claims.get(name)!)), ...patch } } }));

  async function save(event?: FormEvent) {
    event?.preventDefault();
    if (!draft || !state || problems.length) return;
    const notes = Object.entries(growth).map(([name, gib]) => `Grow ${roleOf.get(name) ?? name} to ${gib} GiB. Disks cannot be made smaller again.`);
    if (metricChanged) notes.push(`Keep metrics ${draft.metricDays} days instead of ${metricNow}. The metric store restarts one replica at a time${draft.metricDays! < (metricNow ?? 0) ? ", and metrics older than that are deleted" : ""}.`);
    if (notes.length && !window.confirm(notes.join("\n\n"))) return;
    setBusy(true); setError("");
    try {
      const next = await api.saveHubSettings(claims.size ? {
        guards: draft.guards,
        retention_hours: draft.retention,
        volume_gib: growth,
        volume_alerts: hubAlertOverrides(draft.alerts),
        auto_grow: Object.fromEntries(Object.entries(draft.grow).filter((e): e is [string, ObsHubAutoGrow] => e[1] !== null)),
        // Left at what the hub runs, the chart keeps deciding it.
        // Not saved before and not touched, the trace store keeps its own.
        ...(state.settings.trace_thin || !same(draft.thin, base.thin) ? { trace_thin: draft.thin } : {}),
        metric_retention_days: metricChanged ? draft.metricDays! : state.settings.metric_retention_days ?? 0,
      } : { guards: draft.guards });
      setState(next); setDraft(draftOf(next)); setDirty(false); setEditing(null);
    } catch (err) {
      setError((err as Error).message);
    } finally {
      setBusy(false);
    }
  }

  const number = (value: number) => (Number.isFinite(value) ? String(value) : "");
  const saved = state.settings.volume_gib ?? {};
  const field = (label: string, before: string, value: number, min: number, max: number, unit: string, onChange: (n: number) => void, disabled = false) =>
    <label className="hub-settings-field">{before && <span>{before}</span>}<input type="number" aria-label={label} min={min} max={max} step={1} disabled={disabled} value={number(value)} onChange={(e) => onChange(e.target.valueAsNumber)} /><span>{unit}</span></label>;
  let panel: ReactNode = null;
  return <section className="agent-install-card">
    <div className="manage-obs-head"><div><h3>Disks</h3><p>{DISK_INTRO} Edit a disk to set its size, its alerts and what it does when it fills. The hub's controller applies a saved change within about a minute; only metric retention restarts a store.</p></div></div>
    <form onSubmit={save}>
      <fieldset disabled={busy} className="hub-settings">
        {!volumes.length ? <p className="muted obs-empty">No figures yet: disk usage is read from the hub's nodes every minute.</p> :
        <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table hub-disks">
          <thead><tr><th>Component</th><th className="num">Used</th><th className="num">Size</th><th className="num">Full</th><th>Warn · critical</th><th>When full</th><th className="num">Deleted, 24h</th><th>Last deleted</th><th><span className="hub-sr-only">Edit</span></th></tr></thead>
          <tbody>{volumes.map((v) => {
            const key = v.claim ?? v.role;
            const claim = v.claim ? claims.get(v.claim) : undefined;
            const alert = claim ? draft.alerts[claim.name] : HUB_ALERT_DEFAULT;
            const store = v.guard?.store && shown.has(v.guard.store) ? v.guard.store : "";
            const g = store ? draft.guards[store] : undefined;
            const growing = claim ? hubVolumeState(claim, saved[claim.name]) : "";
            const grow = claim ? draft.grow[claim.name] : null;
            const canEdit = !!claim || !!g;
            const isOpen = canEdit && editing === key;
            const changed = rowChanged(claim, store);
            const issues = rowProblems(v, claim, store);
            const room = claim ? roomText(claim) : null;
            const size = claim ? draft.volumes[claim.name] : 0;
            const cantGrow = !!grow && !!claim && claim.max_growth_gib <= 0;
            const row = <tr key={key} className={isOpen ? "hub-disk-row is-open" : "hub-disk-row"}>
              <td><strong className="hub-disk-name">{v.role}</strong>{changed && <span className="obs-chip hub-disk-changed">Unsaved</span>}</td>
              <td className="num">{bytes(v.used_bytes)}</td>
              <td className="num">{!claim ? bytes(v.capacity_bytes) : <>
                {size} GiB{size > claim.requested_gib && <small className="muted obs-block">now {claim.requested_gib} GiB</small>}
                {growing ? <small className="muted obs-block">{growing}</small> : room && <small className="muted obs-block">{room}</small>}
              </>}</td>
              <td className={`num${fullState(v, alert)}`}>{v.used_percent === null ? "-" : <><Meter value={v.used_percent} />{Math.round(v.used_percent)}%</>}</td>
              <td>{(() => {
                const levels = <span className="hub-disk-alerts"><span className="hub-disk-level is-warn" title="Warning">{alert.warning_percent}%</span><span className="hub-disk-level is-bad" title="Critical">{alert.critical_percent}%</span></span>;
                return claim ? <button type="button" className="hub-disk-cell" aria-haspopup="dialog" aria-label={`${v.role}: change alerts`} onClick={() => openAt(key, "alerts")}>{levels}</button> : levels;
              })()}</td>
              <td className={v.guard?.stuck ? "is-bad" : undefined}>{(() => { const summary = <div className="hub-disk-summary">
                {grow && <span>Grows {grow.step_gib} GiB at {grow.at_percent}%, up to {grow.max_gib} GiB</span>}
                {cantGrow && <small className="hub-disk-warn">{claim!.max_growth_gib === 0 ? "Cannot grow now: no room on its nodes" : "Waits until the room on its nodes is known"}</small>}
                {g?.enabled && <span>Deletes oldest data from {g.high_percent}% to {g.low_percent}%</span>}
                {!grow && !g?.enabled && <span className="muted">Alerts only</span>}
                {v.guard?.stuck && <small>{guardText(v)}</small>}
                {issues.length > 0 && <small className="hub-disk-bad">{issues.length === 1 ? "1 problem" : `${issues.length} problems`}: edit to fix</small>}
              </div>;
                return canEdit ? <button type="button" className="hub-disk-cell" aria-haspopup="dialog" aria-label={`${v.role}: change what happens when it fills`} onClick={() => openAt(key, "fills")}>{summary}<span className="hub-disk-change" aria-hidden="true">Change</span></button> : summary;
              })()}</td>
              {deletedCells(v)}
              <td className="hub-disk-actions">{canEdit && <button type="button" className="btn btn-secondary btn-sm" aria-haspopup="dialog" onClick={() => setEditing(key)}>Edit</button>}</td>
            </tr>;
            if (!isOpen) return row;
            const at = editable.indexOf(key);
            panel = <SidePanel label={`${v.role} disk settings`} wide={false} onClose={() => setEditing(null)}
              steps={{ onPrev: at > 0 ? () => setEditing(editable[at - 1]) : undefined, onNext: at < editable.length - 1 ? () => setEditing(editable[at + 1]) : undefined, position: `${at + 1} of ${editable.length}` }}
              header={<div><small className="muted">Hub disk{changed ? " · unsaved changes" : ""}</small><h3 className="obs-panel-title">{v.role}</h3></div>}>
              <div className="hub-disk-facts">
                <span><small className="muted">Used</small><strong>{bytes(v.used_bytes)}</strong></span>
                <span><small className="muted">Size</small><strong>{claim ? `${claim.requested_gib} GiB` : bytes(v.capacity_bytes)}</strong></span>
                <span className={fullState(v, alert)}><small className="muted">Full</small><strong>{v.used_percent === null ? "-" : `${Math.round(v.used_percent)}%`}</strong></span>
              </div>
              <div className="hub-disk-edit">
              {claim && <fieldset className="hub-disk-group"><legend>Size</legend>
                {field(`${v.role}: size`, "", draft.volumes[claim.name], claim.requested_gib, HUB_VOLUME_MAX_GIB, "GiB", (n) => changeVolume(claim.name, n), !claim.expandable)}
                <small className="muted">{growing || (claim.expandable ? `${room}. Disks cannot be made smaller.` : "This disk cannot be resized.")}</small>
              </fieldset>}
              {claim && <fieldset className="hub-disk-group" data-hub-disk-group="alerts"><legend>Alerts</legend>
                {field(`${v.role}: warn at`, "Warn at", alert.warning_percent, 50, 98, "% full", (n) => changeAlert(claim.name, { warning_percent: n }))}
                {field(`${v.role}: critical at`, "Critical at", alert.critical_percent, 51, 99, "% full", (n) => changeAlert(claim.name, { critical_percent: n }))}
              </fieldset>}
              <fieldset className="hub-disk-group" data-hub-disk-group="fills"><legend>When it fills</legend>
                {claim?.expandable && <div className="hub-disk-option">
                  <label className="agent-clusters-auto"><input type="checkbox" checked={!!grow} onChange={(e) => changeGrow(claim.name, !e.target.checked ? null : g?.enabled ? { at_percent: Math.max(HUB_GROW_LIMITS.atMin, Math.min(hubGrowDefault(claim).at_percent, g.high_percent - 5)) } : {})} /><span>Grow the disk</span></label>
                  {grow && <div className="hub-guard-limits">
                    {field(`${v.role}: grows at`, "At", grow.at_percent, HUB_GROW_LIMITS.atMin, HUB_GROW_LIMITS.atMax, "% full,", (n) => changeGrow(claim.name, { at_percent: n }))}
                    {field(`${v.role}: grows by`, "add", grow.step_gib, 1, HUB_GROW_LIMITS.stepMax, "GiB,", (n) => changeGrow(claim.name, { step_gib: n }))}
                    {field(`${v.role}: grows up to`, "up to", grow.max_gib, claim.requested_gib, HUB_VOLUME_MAX_GIB, "GiB", (n) => changeGrow(claim.name, { max_gib: n }))}
                  </div>}
                  {cantGrow && <small className="hub-disk-warn">{claim.max_growth_gib === 0 ? "No room is left on the disks of the nodes holding its replicas. It grows once there is." : "The hub cannot tell the room on its nodes yet. It grows once it can."}</small>}
                  {grow && alert.critical_percent <= grow.at_percent && <small className="muted">The critical alert fires before it grows.</small>}
                </div>}
                {g && <div className="hub-disk-option">
                  <label className="agent-clusters-auto"><input type="checkbox" checked={g.enabled} onChange={(e) => changeGuard(store, { enabled: e.target.checked })} /><span>Delete the oldest data</span></label>
                  {g.enabled && <div className="hub-guard-limits">
                    {field(`${v.role}: starts deleting at`, "From", g.high_percent, 50, 95, "% full,", (n) => changeGuard(store, { high_percent: n }))}
                    {field(`${v.role}: deletes down to`, "delete down to", g.low_percent, 10, 90, "%,", (n) => changeGuard(store, { low_percent: n }))}
                    {field(`${v.role}: always keeps the newest, hours`, "keeping the newest", g.min_age_minutes / 60, 1, 168, "h", (n) => changeGuard(store, { min_age_minutes: Math.round(n * 60) }))}
                  </div>}
                </div>}
                {!claim?.expandable && !g && <small className="muted">This disk can only alert.</small>}
              </fieldset>
              {issues.map((problem) => <div key={problem} className="notice error hub-disk-problem" role="alert">{problem}</div>)}
              </div>
              <div className="button-row hub-disk-panel-actions">
                <button type="button" className="btn btn-primary" disabled={busy || !dirty || problems.length > 0} onClick={() => { void save(); }}>Save settings</button>
                <button type="button" className="btn btn-secondary" disabled={busy} onClick={() => { if (changed) revert(claim, store); setEditing(null); }}>{changed ? "Discard this disk's changes" : "Close"}</button>
              </div>
              {problems.length > issues.length && <small className="muted">Other disks or retention have problems to fix before saving.</small>}
              {error && <div className="notice error" role="alert">{error}</div>}
            </SidePanel>;
            return row;
          })}</tbody>
        </table></div>}
        {panel}
        {!claims.size && <p className="muted">Sizes, alerts and retention appear once the hub's controller reports its volumes.</p>}

        {claims.size > 0 && <>
        <h4>Retention</h4>
        <p className="muted">How long each kind of data is kept. Older data is deleted: {hubRetentionNote(guardStores)}.{guardStores.length > 0 && " A full disk can still make a guard delete sooner."}{draft.metricDays === null ? " Metrics are kept as the hub's chart sets them; a newer hub controller lets you set that here too." : " Changing metric retention restarts the metric store, one replica at a time."}</p>
        <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
          <thead><tr><th>Data</th><th>Keep for</th></tr></thead>
          <tbody>
            {draft.metricDays !== null && <tr>
              <td>Metrics<small className="muted obs-block">Full resolution; the long-term store keeps 5-minute averages for 13 months</small></td>
              <td><label className="hub-settings-field"><input type="number" aria-label="Metrics: keep for, days" min={HUB_METRIC_RETENTION_LIMITS.minDays} max={HUB_METRIC_RETENTION_LIMITS.maxDays} step={1} value={number(draft.metricDays)} onChange={(e) => { const n = e.target.valueAsNumber; edit((d) => ({ ...d, metricDays: n })); }} /><span>days</span></label>
                {metricChanged && <small className="muted obs-block">Now {metricNow} days; the metric store restarts</small>}</td>
            </tr>}
            {HUB_RETENTION_STORES.map(([kind, label]) => <tr key={kind}>
              <td>{label}</td>
              <td><label className="hub-settings-field"><input type="number" aria-label={`${label}: keep for, days`} min={1} max={30} step={1} value={number(draft.retention[kind] / 24)} onChange={(e) => changeRetention(kind, Math.round(e.target.valueAsNumber * 24))} /><span>days</span></label></td>
            </tr>)}
          </tbody>
        </table></div>
        <h4>Older traces</h4>
        <p className="muted">After some days, keep only the traces worth going back to: every one with an error, those unusually slow for their endpoint, examples of every endpoint each 15 minutes, and a sample of the rest. Dropped traces cannot be brought back, and searches of those days find only what was kept.</p>
        <label className="agent-clusters-auto"><input type="checkbox" checked={draft.thin.enabled} onChange={(e) => changeThin({ enabled: e.target.checked })} /><span>Keep only selected traces once they are old</span></label>
        {draft.thin.enabled && <div className="hub-thin-fields">
          {field("Keep every trace for, days", "Keep every trace for", draft.thin.full_days, 1, 29, "days", (n) => changeThin({ full_days: n }))}
          {field("Slow from, ms", "Slow from", draft.thin.slow_ms, 1, 3_600_000, "ms", (n) => changeThin({ slow_ms: n }))}
          {field("Sample of the rest, percent", "Sample of the rest", draft.thin.sample_percent, 0, 100, "%", (n) => changeThin({ sample_percent: n }))}
        </div>}
        </>}

        {listed.map(([label, problem]) => <div key={`${label}:${problem}`} className="notice error" role="alert">{label}: {problem}</div>)}
        {error && <div className="notice error" role="alert">{error}</div>}
        <p className="hub-settings-status"><span className="hub-signal"><span className={`hub-signal-dot${status.tone === "muted" ? "" : ` is-${status.tone}`}`} aria-hidden="true" /><span>{status.text}</span></span>
          {state.message && <small className="muted obs-block">Controller: {state.message}</small>}
          {state.changed_by && state.changed_at && <small className="muted obs-block">Last changed by {state.changed_by}, {when(state.changed_at)}.</small>}</p>
        <div className="button-row">
          <button type="submit" className="btn btn-primary" disabled={!dirty || problems.length > 0}>Save settings</button>
          {dirty && <button type="button" className="btn btn-secondary" onClick={() => { setDraft(draftOf(state)); setDirty(false); setError(""); setEditing(null); }}>Discard changes</button>}
        </div>
      </fieldset>
    </form>
  </section>;
}

export function HubTab({ api, tick }: { api: ObservabilityApi; tick: number }) {
  const { data, error } = usePageData(() => api.hub(), [api, tick]);
  if (error) return <div className="notice">{error}</div>;
  if (!data) return <Skeleton />;
  const notes = data.signals.filter((s) => s.note);
  return <div className="obs-agents manage-obs-stack">
    {data.alerts && <HubAlerts alerts={data.alerts} />}
    <section className="agent-install-card">
      <div className="manage-obs-head">
        <div><h3>Data arriving at the hub</h3><p>Lost over the last {data.window}, and over the last {data.recent_window} to show whether it is still happening. Agents drop what they cannot send, and sample a process's ordinary spans past its share (sampled is not lost: failures and slow requests are always kept); the store drops what is over its limits.</p></div>
        <div className="manage-obs-figure"><small>Active metric series, last hour</small><strong>{data.series === null ? "-" : <AnimatedText text={count(data.series)} />}</strong></div>
      </div>
      <HubFlow signals={data.signals} />
      <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table hub-signals">
        <thead><tr><th>Data</th><th className="num">Arriving</th><th className="hub-trend-col">Last {data.window}</th><th className="num">Lost, {data.window}</th><th className="num">Lost, {data.recent_window}</th><th className="num">Dropped</th><th>Where and why</th></tr></thead>
        <tbody>{data.signals.map((s) => {
          const now = s.now_per_second ?? s.per_second;
          const state = droppedState(s.recent_dropped_percent) ?? droppedState(s.dropped_percent);
          const dropped = s.dropped_by_agents + s.dropped_by_store;
          const causes = [...s.clusters, ...s.reasons];
          return <tr key={s.key}>
            <td><span className="hub-signal"><span className={`hub-signal-dot${state ? ` is-${state}` : s.measured ? " is-ok" : ""}`} aria-hidden="true" /><strong>{s.label}</strong></span></td>
            <td className="num">{!s.measured || now === null ? "-" : <>
              <strong className="hub-rate"><AnimatedText text={`${count(now)}/s`} /></strong>
              {s.now_per_second !== null && s.now_per_second !== undefined && s.per_second !== null && <small className="muted obs-block">avg {count(s.per_second)}/s</small>}
            </>}</td>
            <td className="hub-trend-col">{s.measured && s.trend ? <Sparkline points={s.trend} label={`${s.label} arriving over the last ${data.window}`} /> : <span className="muted">-</span>}</td>
            <td className={`num${stateClass(s.dropped_percent)}`}>{s.measured ? percentText(s.dropped_percent) : <span className="muted">Not measured</span>}</td>
            <td className={`num${stateClass(s.recent_dropped_percent)}`}>{s.measured ? percentText(s.recent_dropped_percent) : "-"}</td>
            <td className="num">{!s.measured ? "-" : <>
              {count(dropped)}
              {dropped > 0 && <small className="muted obs-block">agents {count(s.dropped_by_agents)} · store {count(s.dropped_by_store)}</small>}
              {s.sampled_by_agents ? <small className="muted obs-block">{count(s.sampled_by_agents)} sampled</small> : null}
            </>}</td>
            <td>{causes.length ? <span className="hub-causes">{chips(s.clusters)}{s.reasons.length > 0 && chips(s.reasons)}</span> : <span className="muted">{s.measured ? "Nothing lost" : "-"}</span>}</td>
          </tr>;
        })}</tbody>
      </table></div>
      {notes.map((s) => <p key={s.key} className="muted manage-obs-foot">{s.label}: {s.note}</p>)}
    </section>
    <HubDisks api={api} tick={tick} volumes={data.volumes ?? []} />
    <section className="agent-install-card">
      <div className="manage-obs-head"><div><h3>Components</h3><p>Memory against each pod's limit, and restarts in the last 24 hours.</p></div></div>
      {!data.components.length ? <p className="muted obs-empty">No figures: they come from the agent on the hub's own cluster, which is not reporting.</p> :
      <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
        <thead><tr><th>Component</th><th>Pod</th><th>Node</th><th className="num">Memory</th><th className="num">Of limit</th><th className="num">Restarts</th></tr></thead>
        <tbody>{data.components.map((c) => {
          const share = c.memory_bytes !== null && c.memory_limit_bytes ? c.memory_bytes / c.memory_limit_bytes : null;
          return <tr key={c.pod}>
            <td>{c.role}</td>
            <td>{c.pod}</td>
            <td>{c.node ?? "-"}</td>
            <td className="num">{c.memory_bytes === null ? "-" : bytes(c.memory_bytes)}</td>
            <td className={`num${share !== null && share >= MEMORY_WARN ? " is-warn" : ""}`}>{share === null ? "-" : <><Meter value={share * 100} />{Math.round(share * 100)}%</>}</td>
            <td className={`num${c.restarts >= 1 ? " is-warn" : ""}`}>{fixed(c.restarts, 0)}</td>
          </tr>;
        })}</tbody>
      </table></div>}
    </section>
  </div>;
}
