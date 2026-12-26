import { Fragment, useState, type FormEvent } from "react";
import { explainMonitor } from "../domain/observabilityExplain.ts";
import { ExplainCard } from "./observabilityErrorParts.tsx";
import { Dialog } from "../components/Dialog.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObsMonitor, ObsMonitorChannel, ObsMonitorEvent, ObsMonitorInput, ObsMonitorStatus, ObsMonitorTemplate, ObservabilityApi, ObsSilence, ObsSilenceInput, ObsWorkspace } from "../api/observability.ts";
import { EmptyCard, Stat, usePageData, LoadError } from "./observabilityShared.tsx";
import { monitorLanes, troubleShare } from "../domain/monitorHistory.ts";
import { sortGroups, sortMonitors, worstGroup } from "../domain/monitorOrder.ts";
import { Segmented } from "./observabilityKit.tsx";
import { NotifySection } from "./ObservabilityNotify.tsx";
import { SilenceEditor, SilencesSection } from "./ObservabilitySilences.tsx";
import { emptySilence, monitorSilence } from "../domain/observabilitySilences.ts";
import { ChannelChoice } from "./ObservabilityNotifyChannels.tsx";
import { monitorDestination } from "../domain/observabilityNotify.ts";
import { MonitorChart } from "./ObservabilityMonitorChart.tsx";
import { Paged } from "../components/Pager.tsx";

// Monitors: a threshold on a fixed template, evaluated every minute by core-api.
// Notifications are off until an administrator turns them on (see NotifySection).

const STATUS_LABEL: Record<ObsMonitorStatus, string> = { ok: "OK", warn: "Warn", critical: "Critical", no_data: "No data" };
const STATUS_CLASS: Record<ObsMonitorStatus, string> = { ok: "is-ok", warn: "is-warn", critical: "is-bad", no_data: "" };
const clock = (iso: string) => new Date(iso).toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" });

function withUnit(unit: string, value: number): string {
  const text = value.toLocaleString("en-GB", { maximumFractionDigits: unit === "count" || unit === "failing" ? 0 : 1 });
  if (unit === "percent") return `${text}%`;
  if (unit === "ms") return `${text} ms`;
  if (unit === "seconds") return value < 120 ? `${text} s` : value < 7200 ? `${Math.round(value / 60)} min` : `${(value / 3600).toFixed(1)} h`;
  if (unit === "minutes") return `${text} min`;
  if (unit === "MB") return `${text} MB`;
  if (unit === "times") return `${text}×`;
  return text;
}

const LANE_SPANS = [["1", "24 hours"], ["7", "7 days"], ["30", "30 days"]] as const;
/** What the server sends at most (monitorEventsShown): with that many, older time is unknown. */
const EVENTS_SHOWN = 500;

/** Each monitor's status over time as a coloured lane: what was wrong together, and for how long. */
function MonitorLanes({ monitors, events, onOpen }: { monitors: ObsMonitor[]; events: ObsMonitorEvent[]; onOpen: (id: number) => void }) {
  const [days, setDays] = useState<(typeof LANE_SPANS)[number][0]>("1");
  const to = Date.now() / 1000, from = to - Number(days) * 86400;
  const oldest = events.length >= EVENTS_SHOWN ? Math.min(...events.map((e) => Date.parse(e.at) / 1000)) : -Infinity;
  const lanes = monitorLanes(monitors, events, Math.max(from, oldest), to)
    .sort((a, b) => (troubleShare(b) ?? -1) - (troubleShare(a) ?? -1) || a.name.localeCompare(b.name));
  if (!lanes.length) return null;
  const at = (t: number) => `${((t - from) / (to - from)) * 100}%`;
  const label = (t: number) => new Date(t * 1000).toLocaleString("en-GB", days === "1" ? { hour: "2-digit", minute: "2-digit" } : { day: "2-digit", month: "short" });
  return <section className="card obs-lanes">
    <div className="obs-chart-heading"><h3>Status over time</h3><Segmented label="Time shown" value={days} onChange={setDays} options={LANE_SPANS} /></div>
    <div className="obs-lanes-grid">
      {lanes.map((lane, i) => { const share = troubleShare(lane);
        return <Fragment key={lane.id}>
          <button type="button" className="obs-link" onClick={() => onOpen(lane.id)}>{lane.name}</button>
          <span className="obs-lane-share">{share === null ? "-" : share === 0 ? "all OK" : `${share < 0.01 ? "<1" : Math.round(share * 100)}% in trouble`}</span>
          <div className="obs-lane" style={{ ["--i" as string]: i }} role="img" aria-label={`${lane.name}: ${lane.changes} status changes, ${share === null ? "no history" : `${Math.round(share * 100)}% of the time warning or critical`}`}>
            {lane.spans.map((s) => <i key={s.from} className={`is-${s.status}`} style={{ left: at(s.from), width: `calc(${((s.to - s.from) / (to - from)) * 100}% + .5px)` }} title={`${STATUS_LABEL[s.status]}: ${clock(new Date(s.from * 1000).toISOString())} to ${s.to >= to ? "now" : clock(new Date(s.to * 1000).toISOString())}`} />)}
          </div>
        </Fragment>; })}
      <div className="obs-lane-axis" aria-hidden="true">{[0, 1, 2, 3].map((k) => <span key={k}>{label(from + ((to - from) * k) / 4)}</span>)}<span>now</span></div>
    </div>
  </section>;
}

function Status({ status }: { status: ObsMonitorStatus }) {
  return <span className={`obs-chip ${STATUS_CLASS[status]}`}>{STATUS_LABEL[status]}</span>;
}

function MonitorEditor({ api, workspace, templates, channels, initial, onSave, onClose }: {
  api: ObservabilityApi; workspace: ObsWorkspace;
  templates: ObsMonitorTemplate[]; channels: ObsMonitorChannel[]; initial: ObsMonitor | null; onSave: (m: ObsMonitorInput) => Promise<void>; onClose: () => void;
}) {
  const [template, setTemplate] = useState(initial?.template ?? templates[0].key);
  const chosen = templates.find((t) => t.key === template) ?? templates[0];
  const [name, setName] = useState(initial?.name ?? "");
  const [service, setService] = useState(initial?.service ?? "");
  const [pattern, setPattern] = useState(initial?.pattern ?? "");
  const [warn, setWarn] = useState(initial ? (initial.warn === null ? "" : String(initial.warn)) : chosen.default_warn === undefined ? "" : String(chosen.default_warn));
  const [critical, setCritical] = useState(String(initial?.critical ?? chosen.default_critical));
  const [hold, setHold] = useState(String(initial?.for_minutes ?? chosen.default_for_minutes));
  // A chosen channel that is gone is dropped, as the server does when sending.
  const [sendTo, setSendTo] = useState((initial?.channels ?? []).filter((id) => channels.some((c) => c.id === id)));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  function chooseTemplate(key: string) {
    const next = templates.find((t) => t.key === key) ?? templates[0];
    setTemplate(next.key);
    setWarn(next.default_warn === undefined ? "" : String(next.default_warn));
    setCritical(String(next.default_critical));
    setHold(String(next.default_for_minutes));
    if (!next.service) setService("");
    if (!next.pattern) setPattern("");
  }

  const warnValue = warn.trim() === "" ? null : Number(warn);
  const criticalValue = Number(critical);
  const orderWrong = warnValue !== null && warnValue >= criticalValue;

  async function submit(event: FormEvent) {
    event.preventDefault();
    setBusy(true); setError("");
    try {
      await onSave({ name: name.trim(), template, service: service.trim(), pattern: pattern.trim(), warn: warnValue, critical: criticalValue, for_minutes: Number(hold), enabled: initial?.enabled ?? true, channels: channels.length ? sendTo : undefined });
    } catch (err) { setError((err as Error).message); setBusy(false); }
  }

  return <Dialog label={initial ? "Edit monitor" : "New monitor"} className="obs-incident-dialog" onClose={() => { if (!busy) onClose(); }}>
    <h3>{initial ? "Edit monitor" : "New monitor"}</h3>
    <form onSubmit={submit}>
      <fieldset disabled={busy} className="obs-page obs-editor">
        <label><span>Name</span><input required maxLength={120} value={name} onChange={(e) => setName(e.target.value)} /></label>
        <label><span>What to watch</span>
          <select aria-label="What to watch" value={template} onChange={(e) => chooseTemplate(e.target.value)}>{templates.map((t) => <option key={t.key} value={t.key}>{t.label}</option>)}</select>
          <small className="muted">One alert per {chosen.grouped_by}.</small>
        </label>
        {chosen.service && <label><span>{chosen.key.startsWith("azure_") ? "Azure resource name (optional)" : "Service (optional)"}</span><input maxLength={253} placeholder={chosen.key.startsWith("azure_") ? "Every checked resource" : "Every service"} value={service} onChange={(e) => setService(e.target.value)} /></label>}
        {chosen.pattern && <label><span>Log text</span><input required maxLength={200} value={pattern} onChange={(e) => setPattern(e.target.value)} /></label>}
        <div className="obs-monitor-thresholds">
          <label><span>Warn at ({chosen.unit})</span><input type="number" min="0" step="any" value={warn} onChange={(e) => setWarn(e.target.value)} /></label>
          <label><span>Critical at ({chosen.unit})</span><input required type="number" min="0" step="any" value={critical} onChange={(e) => setCritical(e.target.value)} /></label>
          <label><span>Lasting (minutes)</span><input required type="number" min="0" max="1440" step="1" value={hold} onChange={(e) => setHold(e.target.value)} /></label>
        </div>
        <MonitorChart api={api} workspace={workspace} template={chosen} format={(v) => withUnit(chosen.unit, v)}
          monitor={{ service: service.trim(), pattern: pattern.trim(), warn: orderWrong ? null : warnValue, critical: criticalValue, for_minutes: Number(hold) || 0 }} />
        {channels.length > 0 && <ChannelChoice channels={channels} value={sendTo} onChange={setSendTo} />}
        {orderWrong && <div className="notice error" role="alert">Warn must be below critical.</div>}
        {error && <div className="notice error" role="alert">{error}</div>}
        <div className="button-row">
          <button type="submit" className="btn btn-primary" disabled={!name.trim() || !(criticalValue > 0) || orderWrong}>Save monitor</button>
          <button type="button" className="btn btn-secondary" onClick={onClose}>Cancel</button>
        </div>
      </fieldset>
    </form>
  </Dialog>;
}

// What most workspaces want watched first; each one covers every service, host or pod at once.
const SUGGESTED: Array<{ template: string; name: string; why: string }> = [
  // An Azure application's (only these are offered to it).
  { template: "azure_appservice_5xx_rate", name: "App Service 5xx error rate", why: "Any checked App Service whose requests start failing." },
  { template: "azure_appservice_response", name: "App Service slow responses", why: "Any checked App Service whose average response time climbs." },
  { template: "azure_appservice_memory", name: "App Service memory", why: "App Services growing toward their plan's memory." },
  { template: "azure_cpu", name: "Azure resource CPU", why: "VMs, plans, AKS nodes, databases and caches running hot." },
  { template: "azure_storage", name: "Azure database storage", why: "Databases and AKS node disks filling up." },
  { template: "service_error_rate", name: "Service error rate", why: "Any service whose requests start failing." },
  { template: "service_latency_p95", name: "Service latency p95", why: "Any service that slows down for most callers." },
  { template: "endpoint_error_rate", name: "Endpoint error rate", why: "One route failing while the service as a whole looks fine." },
  { template: "service_apdex", name: "Apdex below target", why: "Services where too many requests are slow." },
  { template: "faulty_deployment", name: "Deployment that got worse", why: "A new version with more errors or slower requests." },
  { template: "web_error_sessions", name: "Web app failing in the browser", why: "Visitors hitting JavaScript errors no server sees." },
  { template: "web_lcp", name: "Web pages load slowly", why: "What people wait for, not what the server measures." },
  { template: "pod_restarts", name: "Pods restarting", why: "Crash loops and out-of-memory kills." },
  { template: "container_oom_kills", name: "Processes killed for memory", why: "Workers killed inside containers that keep running." },
  { template: "host_memory", name: "Host memory", why: "Nodes about to evict pods." },
  { template: "host_disk", name: "Host disk", why: "Nodes running out of disk." },
  { template: "pvc_full", name: "Persistent volume filling up", why: "Databases and queues that will stop writing." },
  { template: "connect_failures", name: "Connections fail to open", why: "Something refuses or never answers, while the app only looks slow." },
  { template: "host_disk_forecast", name: "Host disk full within a day", why: "Fires from the trend, while there is still time to act." },
  { template: "pvc_forecast", name: "Persistent volume full within a day", why: "A volume growing too fast, long before it is 80% full." },
  { template: "database_down", name: "Database or cache not answering", why: "PostgreSQL, MySQL, SQL Server or Redis out of reach." },
  { template: "redis_memory_used", name: "Redis almost out of memory", why: "Before it starts to refuse writes or drop keys." },
  { template: "queue_unread", name: "Queue nobody reads", why: "Messages arriving with no consumer connected." },
  { template: "queue_wait", name: "Messages wait too long", why: "RabbitMQ queues and Kafka groups falling behind, in time instead of messages." },
  { template: "host_cpu", name: "Host CPU", why: "Nodes saturated for minutes at a time." },
  { template: "agent_silent", name: "Agent stopped reporting", why: "A gap in monitoring itself." },
  { template: "threat_signal", name: "Threat signal", why: "A shell, miner or program from a temporary directory in a pod." },
  { template: "critical_vulnerabilities", name: "Critical image vulnerabilities", why: "Images that need a rebuild." },
];

function MonitorSuggestions({ templates, used, canEdit, onCreate }: { templates: ObsMonitorTemplate[]; used: Set<string>; canEdit: boolean; onCreate: (m: ObsMonitorInput) => Promise<void> }) {
  const [busy, setBusy] = useState("");
  const list = SUGGESTED.filter((s) => !used.has(s.template)).flatMap((s) => {
    const t = templates.find((x) => x.key === s.template);
    return t ? [{ ...s, t }] : [];
  });
  if (!list.length) return null;
  async function create(s: (typeof list)[number]) {
    setBusy(s.template);
    try { await onCreate({ name: s.name, template: s.template, service: "", pattern: "", warn: s.t.default_warn ?? null, critical: s.t.default_critical, for_minutes: s.t.default_for_minutes, enabled: true }); }
    finally { setBusy(""); }
  }
  return <section className="obs-suggested" aria-label="Suggested monitors">
    <h4>Suggested monitors</h4>
    <p className="muted">{canEdit ? "Each one watches the whole workspace with the usual thresholds; adjust them afterwards from the table." : "Someone with staff access can add these."}</p>
    <div className="obs-suggested-grid">{list.map((s) => <article key={s.template} className="obs-suggested-card">
      <strong>{s.name}</strong>
      <small className="muted">{s.why}</small>
      <small>{s.t.default_warn !== undefined && <>Warn {withUnit(s.t.unit, s.t.default_warn)} · </>}Critical {withUnit(s.t.unit, s.t.default_critical)} · for {s.t.default_for_minutes}m</small>
      {canEdit && <button type="button" className="btn btn-secondary" disabled={!!busy} onClick={() => void create(s)}>{busy === s.template ? "Creating…" : "Create"}</button>}
    </article>)}</div>
  </section>;
}

export function MonitorsTab({ api, workspace, tick, showToast, isAdmin = false }: { api: ObservabilityApi; workspace: ObsWorkspace; tick: number; showToast: (m: string) => void; isAdmin?: boolean }) {
  const [reload, setReload] = useState(0);
  const { data, error } = usePageData(() => api.monitors(workspace.cluster, workspace.project), [api, workspace.cluster, workspace.project, tick, reload]);
  const [editing, setEditing] = useState<ObsMonitor | "new" | null>(null);
  const [open, setOpen] = useState<number | null>(null);
  const [silencing, setSilencing] = useState<{ start: ObsSilenceInput; id?: number } | null>(null);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={6} />;
  const { monitors, events, templates, can_edit } = data;
  const templateOf = (key: string) => templates.find((t) => t.key === key);
  const firing = (status: ObsMonitorStatus) => monitors.filter((m) => m.enabled && (m.evaluated_at || m.groups.length) && m.status === status).length;

  async function save(monitor: ObsMonitorInput, id?: number) {
    await api.saveMonitor(workspace.cluster, workspace.project, monitor, id);
    setEditing(null);
    setReload((v) => v + 1);
    showToast("Monitor saved");
  }
  async function remove(m: ObsMonitor) {
    if (!window.confirm(`Delete monitor "${m.name}" and its history?`)) return;
    try { await api.deleteMonitor(workspace.cluster, workspace.project, m.id); setReload((v) => v + 1); showToast("Monitor deleted"); }
    catch (err) { showToast((err as Error).message); }
  }
  async function saveSilence(silence: ObsSilenceInput, id?: number) {
    await api.saveSilence(workspace.cluster, workspace.project, silence, id);
    setSilencing(null);
    setReload((v) => v + 1);
    showToast("Silence saved");
  }
  async function removeSilence(s: ObsSilence) {
    if (!window.confirm(s.active ? `End "${s.name}" now? What is still wrong is announced.` : `Delete silence "${s.name}"?`)) return;
    try { await api.deleteSilence(workspace.cluster, workspace.project, s.id); setReload((v) => v + 1); showToast(s.active ? "Silence ended" : "Silence deleted"); }
    catch (err) { showToast((err as Error).message); }
  }
  async function toggle(m: ObsMonitor) {
    const { name, template, service, pattern, warn, critical, for_minutes } = m;
    try { await api.saveMonitor(workspace.cluster, workspace.project, { name, template, service, pattern, warn, critical, for_minutes, enabled: !m.enabled }, m.id); setReload((v) => v + 1); }
    catch (err) { showToast((err as Error).message); }
  }

  return <div className="obs-page">
    <div className="obs-dash-head">
      <p className="muted">Checked every minute. Use this page to see what would fire and tune the thresholds; alerts are sent only when an administrator has turned notifications on.</p>
      {can_edit && <button type="button" className="btn btn-primary" onClick={() => setEditing("new")}>New monitor</button>}
    </div>
    {!monitors.length && <EmptyCard icon="bell" title="No monitors yet">
      <small className="muted obs-block">{can_edit ? "Start from a suggestion below, or create one to watch a service, a host, a pod, a synthetic check or a log pattern." : "Someone on your team with staff access can create the first one."}</small>
    </EmptyCard>}
    {!monitors.length && <MonitorSuggestions templates={templates} used={new Set(monitors.map((m) => m.template))} canEdit={can_edit} onCreate={save} />}
    {monitors.length > 0 && <>
      <div className="card-grid obs-stats">
        <Stat label="Critical" value={String(firing("critical"))} state={firing("critical") ? "bad" : undefined} />
        <Stat label="Warn" value={String(firing("warn"))} state={firing("warn") ? "warn" : undefined} />
        <Stat label="No data" value={String(firing("no_data"))} />
        <Stat label="OK" value={String(firing("ok"))} />
      </div>
      <MonitorLanes monitors={monitors} events={events} onOpen={setOpen} />
      <div className="table-wrap ui-analytics-table-shell obs-phone-cards-wrap">
        <table className="ui-analytics-table obs-table obs-phone-cards">
          <thead><tr><th>Status</th><th>Monitor</th><th>Watching</th><th className="num">Warn</th><th className="num">Critical</th><th className="num">Lasting</th><th className="num">Affected</th><th>Checked</th></tr></thead>
          <tbody>{sortMonitors(monitors).map((m) => {
            const t = templateOf(m.template);
            const unit = t?.unit ?? "";
            const affected = m.groups.filter((g) => g.status !== "ok");
            const silence = m.enabled ? monitorSilence(m) : "";
            const worst = m.enabled ? worstGroup(m.groups) : null;
            return <Fragment key={m.id}>
              <tr className={m.enabled && m.status !== "ok" ? `obs-event-row ${STATUS_CLASS[m.status]}` : undefined}>
                <td>{!m.enabled ? <span className="obs-chip">Off</span> : m.evaluated_at || m.groups.length ? <Status status={m.status} /> : <span className="obs-chip">Not read yet</span>}{silence && <small className="muted obs-block" title={silence}>Silenced</small>}</td>
                <td className="obs-phone-cards-wide"><button type="button" className="obs-link" aria-expanded={open === m.id} onClick={() => setOpen(open === m.id ? null : m.id)}>{m.name}</button>
                  {worst && <small className="muted obs-block obs-break">{worst.group}{worst.value !== null && ` at ${withUnit(unit, worst.value)}`} since {clock(worst.since)}</small>}</td>
                <td className="obs-phone-cards-wide" data-label="Watching">{t?.label ?? m.template}{m.service && <small className="muted obs-block">{m.service}</small>}{m.pattern && <small className="muted obs-block">"{m.pattern}"</small>}</td>
                <td className="num" data-label="Warn">{m.warn === null ? "-" : withUnit(unit, m.warn)}</td>
                <td className="num" data-label="Critical">{withUnit(unit, m.critical)}</td>
                <td className="num" data-label="Lasting">{m.for_minutes ? `${m.for_minutes} min` : "At once"}</td>
                <td className="num" data-label="Affected">{affected.length} of {m.groups.length}</td>
                <td className="obs-nowrap" data-label="Checked">{m.evaluation_failed ? <span className="obs-chip is-warn">Could not check</span> : m.evaluated_at ? clock(m.evaluated_at) : "Waiting"}</td>
              </tr>
              {open === m.id && <tr><td colSpan={8}>
                {can_edit && <div className="button-row obs-monitor-actions">
                  <button type="button" className="btn btn-secondary" onClick={() => setEditing(m)}>Edit</button>
                  <button type="button" className="btn btn-secondary" onClick={() => setSilencing({ start: { ...emptySilence(), name: `Maintenance: ${m.name}`.slice(0, 120), monitor_id: m.id } })}>Silence</button>
                  <button type="button" className="btn btn-secondary" onClick={() => void toggle(m)}>{m.enabled ? "Turn off" : "Turn on"}</button>
                  <button type="button" className="btn btn-secondary" onClick={() => void remove(m)}>Delete</button>
                </div>}
                {data.channels && <p className="muted obs-monitor-chart-note">Alerts go to: {monitorDestination(m.channels, data.channels)}</p>}
                {affected.length > 0 && <ExplainCard x={explainMonitor(m.template, m.groups)} />}
                {t && <MonitorChart api={api} workspace={workspace} template={t} monitor={m} format={(v) => withUnit(unit, v)} tick={tick} />}
                {!m.groups.length ? <p className="muted obs-empty">Nothing read for this monitor yet.</p> :
                  <table className="ui-analytics-table obs-table obs-phone-cards">
                    <thead><tr><th>{t ? t.grouped_by[0].toUpperCase() + t.grouped_by.slice(1) : "Group"}</th><th>Status</th><th className="num">Value</th><th>Since</th><th>Heading to</th></tr></thead>
                    <tbody>{sortGroups(m.groups).map((g) => <tr key={g.group}>
                      <td>{g.group}</td><td data-label="Status"><Status status={g.status} />{g.silenced_by && <small className="muted obs-block">Silenced by {g.silenced_by}</small>}</td>
                      <td className="num" data-label="Value">{g.value === null ? "-" : withUnit(unit, g.value)}</td>
                      <td data-label="Since">{clock(g.since)}</td>
                      <td data-label="Heading to">{g.pending ? STATUS_LABEL[g.pending] : "-"}</td>
                    </tr>)}</tbody>
                  </table>}
              </td></tr>}
            </Fragment>;
          })}</tbody>
        </table>
      </div>
      <SilencesSection silences={data.silences ?? []} monitors={monitors} canEdit={can_edit} onNew={(repeats) => setSilencing({ start: emptySilence(repeats) })}
        onEdit={(s) => setSilencing({ start: s, id: s.id })} onDelete={(s) => void removeSilence(s)} />
      <div className="obs-section-head"><h3>History</h3><span className="muted">Latest status changes, kept for 90 days</span></div>
      {!events.length ? <p className="muted obs-empty">No status changes yet.</p> :
        <Paged rows={events} reset={null}>{(page, pager) => <><div className="table-wrap ui-analytics-table-shell obs-phone-cards-wrap">
          <table className="ui-analytics-table obs-table obs-phone-cards">
            <thead><tr><th>When</th><th>Monitor</th><th>Affected</th><th>Change</th><th className="num">Value</th></tr></thead>
            <tbody>{page.map((e, index) => {
              const unit = templateOf(monitors.find((m) => m.id === e.monitor_id)?.template ?? "")?.unit ?? "";
              return <tr key={index}>
                <td>{clock(e.at)}</td><td data-label="Monitor">{e.monitor}</td><td data-label="Affected">{e.group}</td>
                <td data-label="Change"><Status status={e.from} /> → <Status status={e.to} /></td>
                <td className="num" data-label="Value">{e.value === null ? "-" : withUnit(unit, e.value)}</td>
              </tr>;
            })}</tbody>
          </table>
        </div>{pager}</>}</Paged>}
    </>}
    {monitors.length > 0 && <MonitorSuggestions templates={templates} used={new Set(monitors.map((m) => m.template))} canEdit={can_edit} onCreate={save} />}
    {isAdmin && <NotifySection api={api} showToast={showToast} />}
    {silencing && <SilenceEditor start={silencing.start} isNew={!silencing.id} monitors={monitors} labels={data.silence_labels ?? []} onSave={(s) => saveSilence(s, silencing.id)} onClose={() => setSilencing(null)} />}
    {editing && <MonitorEditor api={api} workspace={workspace} templates={templates} channels={data.channels ?? []} initial={editing === "new" ? null : editing}
      onSave={(m) => save(m, editing === "new" ? undefined : editing.id)} onClose={() => setEditing(null)} />}
  </div>;
}
