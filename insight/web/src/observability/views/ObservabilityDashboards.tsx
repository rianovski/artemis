import { useEffect, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import { NoteText } from "./observabilityNote.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObservabilityApi, ObsDashboard, ObsDashboardVariable, ObsLogs, ObsMetricLabels, ObsTraces, ObsWidget, ObsWidgetType, ObsWorkspace } from "../api/observability.ts";
import { EmptyCard, ms, usePageData, LoadError } from "./observabilityShared.tsx";
import { Icon } from "../components/Icon.tsx";
import { SidePanel } from "./observabilityKit.tsx";
import { EMPTY_QUERY, MetricChart, QueryBuilder } from "./ObservabilityExplore.tsx";
import { LogTable, TraceLink } from "./ObservabilityTelemetry.tsx";
import { useUrlFilter } from "./observabilityUrl.ts";
import { settle } from "../domain/observabilityGrid.ts";
import { availablePresets } from "../domain/observabilityPresets.ts";
import { useObsNav } from "./observabilityEntity.tsx";

// Observability phase 10.5: Datadog-style dashboards — a 12-column grid with
// widgets moved and resized in place, template variables that filter every
// widget, more widget types (table, note, log stream, trace list), a TV mode
// and cloning.

interface TabProps { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number }

const COLUMNS = 12;
const ROW = 80;
const GAP = 12;

const WIDGET_LABELS: Record<ObsWidgetType, string> = { line: "Timeseries", stat: "Query Value", toplist: "Top List", table: "Table", note: "Note", log_stream: "Log Stream", trace_list: "Trace List" };
const METRIC_TYPES: ObsWidgetType[] = ["line", "stat", "toplist", "table"];

// Favourite dashboards are a per-viewer convenience, kept in the browser.
const FAVOURITES = "artemis.observability.dashboard_favourites";
const OLD_FAVOURITES = "console_observability_dashboard_favourites";
function readFavourites(): string[] {
  try { return JSON.parse(localStorage.getItem(FAVOURITES) ?? localStorage.getItem(OLD_FAVOURITES) ?? "[]") as string[]; } catch { return []; }
}

const clock = (iso: string) => new Date(iso).toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" });

/** Older widgets have no place: lay them out two per row. */
function placed(widgets: ObsWidget[]): ObsWidget[] {
  let y = 0;
  return widgets.map((w, i) => {
    if (w.w && w.h) { y = Math.max(y, (w.y ?? 0) + w.h); return w; }
    const width = w.type === "stat" ? 3 : 6;
    const next = { ...w, x: (i % 2) * 6, y: y + Math.floor(i / 2) * 3, w: width, h: w.type === "note" || w.type === "stat" ? 2 : 3 };
    return next;
  });
}

/** Metric label → search key for log and trace widgets. */
const SEARCH_KEYS: Record<string, string> = { service_name: "service", deployment_environment_name: "env", service_version: "version", k8s_namespace_name: "namespace", namespace: "namespace", pod: "pod", k8s_pod_name: "pod", node: "host" };

function applyVariables(widget: ObsWidget, variables: ObsDashboardVariable[], values: Record<string, string>): ObsWidget {
  const chosen = variables.filter((v) => values[v.name]);
  if (!chosen.length) return widget;
  if (METRIC_TYPES.includes(widget.type)) {
    return { ...widget, query: { ...widget.query, filters: [...widget.query.filters, ...chosen.map((v) => ({ label: v.label, op: "=" as const, value: values[v.name] }))] } };
  }
  if (widget.type === "log_stream" || widget.type === "trace_list") {
    const extra = chosen.map((v) => `${SEARCH_KEYS[v.label] ?? v.label}:${values[v.name]}`).join(" ");
    return { ...widget, search: [widget.search, extra].filter(Boolean).join(" ") };
  }
  return widget;
}

function NoteWidget({ widget }: { widget: ObsWidget }) {
  return <article className="card obs-chart obs-note">{widget.title && <div className="obs-chart-heading"><h3>{widget.title}</h3></div>}<NoteText text={widget.text ?? ""} /></article>;
}

function LogStreamWidget({ api, workspace, range, tick, widget, onTrace }: TabProps & { widget: ObsWidget; onTrace: (id: string) => void }) {
  const { data, error } = usePageData<ObsLogs>(() => api.logs(workspace.cluster, workspace.project, range, { search: widget.search }), [api, workspace.cluster, workspace.project, range, tick, widget.search]);
  return <article className="card obs-chart obs-widget-scroll"><div className="obs-chart-heading"><h3>{widget.title || "Log Stream"}</h3><small className="muted">{widget.search || "all logs"}</small></div>
    {error ? <p className="muted">Logs could not be read.</p> : !data ? <Skeleton lines={3} /> : !data.lines.length ? <p className="muted obs-empty">No logs.</p> : <LogTable lines={data.lines.slice(0, 50)} onTrace={onTrace} />}
  </article>;
}

function TraceListWidget({ api, workspace, range, tick, widget, onTrace }: TabProps & { widget: ObsWidget; onTrace: (id: string) => void }) {
  const { data, error } = usePageData<ObsTraces>(() => api.traces(workspace.cluster, workspace.project, range, { search: widget.search }), [api, workspace.cluster, workspace.project, range, tick, widget.search]);
  return <article className="card obs-chart obs-widget-scroll"><div className="obs-chart-heading"><h3>{widget.title || "Trace List"}</h3><small className="muted">{widget.search || "all traces"}</small></div>
    {error ? <p className="muted">Traces could not be read.</p> : !data ? <Skeleton lines={3} /> : !data.traces.length ? <p className="muted obs-empty">No traces.</p>
      : <table className="ui-analytics-table obs-table"><tbody>{data.traces.slice(0, 20).map((t) => <tr key={t.trace_id}><td><code>{t.root_name}</code><small className="muted obs-block">{t.root_service}</small></td>
        <td className="num">{ms(t.duration_ms)}</td><td><TraceLink id={t.trace_id} onTrace={onTrace} /></td></tr>)}</tbody></table>}
  </article>;
}

/** Where a widget drills down to: the explorer that runs the same query. */
function drillOf(widget: ObsWidget): { view: string; filter: object; label: string } | null {
  if (METRIC_TYPES.includes(widget.type) && widget.query.metric) return { view: "explorer", filter: { query: widget.query, type: widget.type }, label: "Open in Metrics Explorer" };
  if (widget.type === "log_stream") return { view: "logs", filter: widget.search ? { search: widget.search } : {}, label: "Open in Log Explorer" };
  if (widget.type === "trace_list") return { view: "traces", filter: widget.search ? { search: widget.search } : {}, label: "Open in Trace Explorer" };
  return null;
}

function Drill({ widget }: { widget: ObsWidget }) {
  const nav = useObsNav();
  const drill = drillOf(widget);
  if (!drill || !nav?.view) return null;
  return <button type="button" className="obs-widget-drill" title={drill.label} aria-label={`${drill.label}: ${widget.title || WIDGET_LABELS[widget.type]}`} onClick={() => nav.view?.(drill.view, drill.filter)}>↗</button>;
}

function WidgetView(props: TabProps & { widget: ObsWidget; onTrace: (id: string) => void }) {
  return <div className="obs-widget-wrap"><WidgetBody {...props} /><Drill widget={props.widget} /></div>;
}

function WidgetBody(props: TabProps & { widget: ObsWidget; onTrace: (id: string) => void }) {
  const { widget } = props;
  if (widget.type === "note") return <NoteWidget widget={widget} />;
  if (widget.type === "log_stream") return <LogStreamWidget {...props} />;
  if (widget.type === "trace_list") return <TraceListWidget {...props} />;
  return <MetricChart api={props.api} workspace={props.workspace} range={props.range} tick={props.tick} widget={widget} />;
}

// --- Grid ---

/** What a widget's preview tile draws, on a 40 by 20 field. */
const PREVIEW_SHAPES: Record<ObsWidgetType, JSX.Element> = {
  line: <><path className="is-fill" d="M2 14 L10 9 L18 12 L26 5 L38 8 V20 H2 Z" /><path d="M2 14 L10 9 L18 12 L26 5 L38 8" /></>,
  stat: <><path className="is-strong" d="M9 6 V14 M15 6 H20 V14 H15 Z M26 6 H31 V10 H26 V14 H31" /></>,
  toplist: <path className="is-bars" d="M4 5 H34 M4 10 H25 M4 15 H15" />,
  table: <path d="M4 5 H36 M4 10 H36 M4 15 H36 M15 4 V16" />,
  note: <path d="M4 6 H30 M4 10 H34 M4 14 H20" />,
  log_stream: <path className="is-dashed" d="M4 5 H36 M4 10 H30 M4 15 H34" />,
  trace_list: <path className="is-bars" d="M4 5 H20 M12 10 H30 M24 15 H36" />,
};

/** A dashboard drawn small: its first rows, each widget in its place. */
function DashboardPreview({ widgets }: { widgets: ObsWidget[] }) {
  const placed = widgets.slice(0, 8).filter((w) => (w.y ?? 0) < 8);
  return <span className="obs-dash-preview" aria-hidden="true">
    {placed.map((w, i) => <span key={i} className={`is-${w.type}`} style={{ gridColumn: `${(w.x ?? 0) + 1} / span ${w.w ?? 6}`, gridRow: `${(w.y ?? 0) + 1} / span ${w.h ?? 3}`, ["--i" as string]: i }}>
      <svg viewBox="0 0 40 20" preserveAspectRatio="none">{PREVIEW_SHAPES[w.type]}</svg></span>)}
  </span>;
}

function Grid({ widgets, editing, onMove, render, onEdit, onRemove }: {
  widgets: ObsWidget[]; editing: boolean; onMove: (index: number, next: ObsWidget) => void; render: (w: ObsWidget, i: number) => JSX.Element;
  onEdit?: (index: number) => void; onRemove?: (index: number) => void;
}) {
  const box = useRef<HTMLDivElement>(null);
  const drag = (index: number, mode: "move" | "resize") => (event: ReactPointerEvent) => {
    if (!editing || !box.current) return;
    event.preventDefault();
    const start = { x: event.clientX, y: event.clientY };
    const from = { ...widgets[index] } as Required<Pick<ObsWidget, "x" | "y" | "w" | "h">> & ObsWidget;
    const column = (box.current.clientWidth + GAP) / COLUMNS;
    const target = event.currentTarget as HTMLElement;
    target.setPointerCapture(event.pointerId);
    const move = (e: PointerEvent) => {
      const dx = Math.round((e.clientX - start.x) / column), dy = Math.round((e.clientY - start.y) / (ROW + GAP));
      if (mode === "move") onMove(index, { ...from, x: Math.max(0, Math.min(COLUMNS - from.w, from.x + dx)), y: Math.max(0, from.y + dy) });
      else onMove(index, { ...from, w: Math.max(2, Math.min(COLUMNS - from.x, from.w + dx)), h: Math.max(2, Math.min(12, from.h + dy)) });
    };
    const up = () => { target.removeEventListener("pointermove", move); target.removeEventListener("pointerup", up); };
    target.addEventListener("pointermove", move);
    target.addEventListener("pointerup", up);
  };
  return <div ref={box} className={`obs-dash-board${editing ? " is-editing" : ""}`} style={{ gridAutoRows: `${ROW}px`, gap: `${GAP}px` }}>
    {widgets.map((w, i) => <div key={i} className="obs-dash-cell" style={{ gridColumn: `${(w.x ?? 0) + 1} / span ${w.w ?? 6}`, gridRow: `${(w.y ?? 0) + 1} / span ${w.h ?? 3}` }}>
      {editing && <div className="obs-dash-cell-bar">
        <button type="button" className="obs-dash-drag" onPointerDown={drag(i, "move")} aria-label={`Move widget ${i + 1}`} title="Drag to move">⠿ {w.title || WIDGET_LABELS[w.type]}</button>
        <span className="obs-dash-cell-actions">
          {onEdit && <button type="button" onClick={() => onEdit(i)} aria-label={`Edit widget ${i + 1}`}>Edit</button>}
          {onRemove && <button type="button" onClick={() => onRemove(i)} aria-label={`Remove widget ${i + 1}`}>Delete</button>}
        </span>
      </div>}
      <div className="obs-dash-cell-body">{render(w, i)}</div>
      {editing && <button type="button" className="obs-dash-resize" onPointerDown={drag(i, "resize")} aria-label={`Resize widget ${i + 1}`} title="Drag to resize" />}
    </div>)}
  </div>;
}

// --- Widget editor ---

function WidgetEditor({ api, workspace, initial, onSave, onClose }: { api: ObservabilityApi; workspace: ObsWorkspace; initial: ObsWidget; onSave: (w: ObsWidget) => void; onClose: () => void }) {
  const [draft, setDraft] = useState<ObsWidget>(initial);
  const metric = METRIC_TYPES.includes(draft.type);
  const valid = draft.type === "note" ? Boolean(draft.text?.trim()) : metric ? Boolean(draft.query.metric) : true;
  return <SidePanel label="Widget" onClose={onClose} wide={false} header={<h3 className="obs-panel-title">{initial.title ? `Edit ${initial.title}` : "New widget"}</h3>}>
    <div className="obs-page obs-editor">
      <div className="obs-widget-types" role="radiogroup" aria-label="Widget type">{(Object.keys(WIDGET_LABELS) as ObsWidgetType[]).map((t) => <button key={t} type="button" role="radio" aria-checked={draft.type === t}
        className={draft.type === t ? "active" : ""} onClick={() => setDraft({ ...draft, type: t })}>{WIDGET_LABELS[t]}</button>)}</div>
      <label className="obs-notebook-field"><span>Title</span><input value={draft.title} maxLength={120} onChange={(e) => setDraft({ ...draft, title: e.target.value })} /></label>
      {metric && <QueryBuilder api={api} workspace={workspace} value={draft.query} onChange={(query) => setDraft({ ...draft, query })} />}
      {draft.type === "note" && <label className="obs-notebook-field"><span>Text</span><textarea rows={6} maxLength={4000} value={draft.text ?? ""} onChange={(e) => setDraft({ ...draft, text: e.target.value })} /></label>}
      {(draft.type === "log_stream" || draft.type === "trace_list") && <label className="obs-notebook-field"><span>Search</span><input value={draft.search ?? ""} maxLength={1000} placeholder={draft.type === "log_stream" ? "e.g. service:orders level:error" : "e.g. service:orders status:error"} onChange={(e) => setDraft({ ...draft, search: e.target.value })} /></label>}
      <div className="button-row"><button type="button" className="btn btn-primary" disabled={!valid} onClick={() => onSave(draft)}>Apply</button><button type="button" className="btn btn-secondary" onClick={onClose}>Cancel</button></div>
    </div>
  </SidePanel>;
}

// --- Variables ---

function VariableBar({ api, workspace, variables, widgets, values, onChange }: { api: ObservabilityApi; workspace: ObsWorkspace; variables: ObsDashboardVariable[]; widgets: ObsWidget[]; values: Record<string, string>; onChange: (name: string, value: string) => void }) {
  // Values come from the labels of the first metric widget that has the label.
  const metrics = useMemo(() => [...new Set(widgets.filter((w) => METRIC_TYPES.includes(w.type) && w.query.metric).map((w) => w.query.metric))].slice(0, 4), [widgets]);
  const { data } = usePageData<ObsMetricLabels[]>(() => Promise.all(metrics.map((m) => api.metricLabels(workspace.cluster, workspace.project, m).catch(() => null))).then((list) => list.filter(Boolean) as ObsMetricLabels[]),
    [api, workspace.cluster, workspace.project, metrics.join(",")]);
  if (!variables.length) return null;
  return <div className="obs-dash-vars">{variables.map((v) => {
    const options = [...new Set((data ?? []).flatMap((l) => l.values[v.label] ?? []))].sort();
    return <label key={v.name} className="obs-pill-select"><span>${v.name}</span><select aria-label={`Variables ${v.name}`} value={values[v.name] ?? ""} onChange={(e) => onChange(v.name, e.target.value)}>
      <option value="">All</option>{[...new Set([...options, values[v.name]].filter(Boolean))].map((o) => <option key={o} value={o}>{o}</option>)}
    </select></label>;
  })}</div>;
}

function VariablesEditor({ variables, onChange }: { variables: ObsDashboardVariable[]; onChange: (v: ObsDashboardVariable[]) => void }) {
  return <div className="obs-section"><h4>Template variable</h4>
    {variables.map((v, i) => <div key={i} className="obs-filter-row obs-var-row">
      <input aria-label={`Variable name ${i + 1}`} value={v.name} placeholder="service" onChange={(e) => onChange(variables.map((x, j) => j === i ? { ...x, name: e.target.value.toLowerCase().replace(/[^a-z0-9_]/g, "") } : x))} />
      <input aria-label={`Metric label of variable ${i + 1}`} value={v.label} placeholder="service_name" onChange={(e) => onChange(variables.map((x, j) => j === i ? { ...x, label: e.target.value.replace(/[^A-Za-z0-9_]/g, "") } : x))} />
      <input aria-label={`Default value of variable ${i + 1}`} value={v.default} placeholder="(all)" onChange={(e) => onChange(variables.map((x, j) => j === i ? { ...x, default: e.target.value } : x))} />
      <button type="button" className="btn btn-secondary" aria-label={`Remove variable ${i + 1}`} onClick={() => onChange(variables.filter((_, j) => j !== i))}>×</button>
    </div>)}
    {variables.length < 6 && <button type="button" className="btn btn-secondary" onClick={() => onChange([...variables, { name: "", label: "", default: "" }])}>+ Variable</button>}
    <p className="muted">Variables filter every widget by that metric label; Log Stream and Trace List use the same search key (service, env, namespace, pod).</p>
  </div>;
}

// --- Page ---

export function DashboardsTab({ api, workspace, range, tick, showToast, onTrace }: TabProps & { showToast: (m: string) => void; onTrace: (id: string) => void }) {
  const [reload, setReload] = useState(0);
  const { data, error } = usePageData(() => api.dashboards(workspace.cluster, workspace.project), [api, workspace.cluster, workspace.project, reload]);
  const [state, setState] = useUrlFilter<{ id?: number; preset?: string; vars?: Record<string, string>; q?: string }>("dashboards", {});
  const catalog = usePageData(() => api.metricsCatalog(workspace.cluster, workspace.project), [api, workspace.cluster, workspace.project]);
  const presets = useMemo(() => availablePresets(new Set(catalog.data?.metrics.map((m) => m.name) ?? [])), [catalog.data]);
  const [favourites, setFavourites] = useState<string[]>(readFavourites);
  const favKey = (id: number | string) => `${workspace.cluster}/${workspace.project}/${id}`;
  const toggleFavourite = (id: number | string) => {
    const key = favKey(id);
    const next = favourites.includes(key) ? favourites.filter((k) => k !== key) : [...favourites, key];
    setFavourites(next);
    try { localStorage.setItem(FAVOURITES, JSON.stringify(next)); } catch { /* the star is a convenience */ }
  };
  const [editing, setEditing] = useState<ObsDashboard | null>(null);
  const [widgetIndex, setWidgetIndex] = useState<number | null>(null);
  const [busy, setBusy] = useState(false);
  const [tv, setTv] = useState(false);
  const board = useRef<HTMLDivElement>(null);
  const preset = presets.find((p) => p.key === state.preset) ?? null;
  const current: ObsDashboard | null = data?.dashboards.find((d) => d.id === state.id)
    ?? (preset ? { id: 0, name: preset.name, widgets: preset.widgets, variables: [], created_by: "built-in", updated_by: "", updated_at: "", can_edit: false } : null);
  useEffect(() => {
    const exit = () => { if (!document.fullscreenElement) setTv(false); };
    document.addEventListener("fullscreenchange", exit);
    return () => document.removeEventListener("fullscreenchange", exit);
  }, []);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={4} />;

  const save = async (d: ObsDashboard, asNew = false) => {
    setBusy(true);
    try {
      const { dashboard } = await api.saveDashboard(workspace.cluster, workspace.project, { id: asNew ? undefined : d.id || undefined, name: d.name, widgets: placed(d.widgets), variables: (d.variables ?? []).filter((v) => v.name && v.label) });
      showToast(asNew ? "Dashboard duplicated" : "Dashboard saved");
      setEditing(null); setReload((v) => v + 1); setState({ ...state, id: dashboard.id });
    } catch (err) { showToast((err as Error).message); } finally { setBusy(false); }
  };

  if (editing) {
    const widgets = placed(editing.widgets);
    return <div className="obs-page">
      <div className="obs-dash-head">
        <label className="obs-dash-name"><span>Dashboard name</span><input value={editing.name} maxLength={120} disabled={busy} onChange={(e) => setEditing({ ...editing, name: e.target.value })} /></label>
        <div className="button-row">
          <button type="button" className="btn btn-secondary" disabled={widgets.length >= 24} onClick={() => setWidgetIndex(-1)}>+ Widget</button>
          <button type="button" className="btn btn-primary" disabled={busy || !editing.name.trim()} onClick={() => void save(editing)}>Save</button>
          <button type="button" className="btn btn-secondary" disabled={busy} onClick={() => setEditing(null)}>Cancel</button>
        </div>
      </div>
      <VariablesEditor variables={editing.variables ?? []} onChange={(variables) => setEditing({ ...editing, variables })} />
      <p className="muted">Drag a widget's title to move it and its bottom-right corner to resize it.</p>
      {!widgets.length ? <p className="muted obs-empty">No widgets yet. Add one with "+ Widget".</p> : <Grid widgets={widgets} editing
        onMove={(i, next) => setEditing({ ...editing, widgets: settle(widgets, i, next) })}
        onEdit={setWidgetIndex} onRemove={(i) => setEditing({ ...editing, widgets: widgets.filter((_, j) => j !== i) })}
        render={(w) => <WidgetView api={api} workspace={workspace} range={range} tick={tick} widget={w} onTrace={onTrace} />} />}
      {widgetIndex !== null && <WidgetEditor api={api} workspace={workspace} initial={widgetIndex >= 0 ? widgets[widgetIndex] : { title: "", type: "line", query: EMPTY_QUERY }}
        onClose={() => setWidgetIndex(null)} onSave={(w) => {
          const bottom = widgets.reduce((m, x) => Math.max(m, (x.y ?? 0) + (x.h ?? 3)), 0);
          const next = widgetIndex >= 0 ? widgets.map((x, j) => (j === widgetIndex ? { ...x, ...w } : x)) : [...widgets, { ...w, x: 0, y: bottom, w: w.type === "stat" ? 3 : 6, h: w.type === "stat" || w.type === "note" ? 2 : 3 }];
          setEditing({ ...editing, widgets: next }); setWidgetIndex(null);
        }} />}
    </div>;
  }

  if (current) {
    const variables = current.variables ?? [];
    const values: Record<string, string> = Object.fromEntries(variables.map((v) => [v.name, state.vars?.[v.name] ?? v.default ?? ""]));
    const widgets = placed(current.widgets).map((w) => applyVariables(w, variables, values));
    return <div className={`obs-page${tv ? " obs-tv" : ""}`} ref={board}>
      <div className="obs-dash-head">
        <button type="button" className="obs-back" onClick={() => setState({})}>← All dashboards</button>
        <h3>{current.name}</h3>
        <small className="muted">{preset ? "Built-in integration dashboard; duplicate it to edit." : `created by ${current.created_by || "unknown"} · edited ${clock(current.updated_at)}`}</small>
        <div className="button-row">
          <button type="button" className="btn btn-secondary" onClick={() => {
            if (document.fullscreenElement) void document.exitFullscreen();
            else void board.current?.requestFullscreen?.().then(() => setTv(true)).catch(() => setTv((v) => !v));
          }}>{tv ? "Exit TV" : "TV mode"}</button>
          {data.can_create && <button type="button" className="btn btn-secondary" disabled={busy} onClick={() => void save({ ...current, name: (preset ? current.name : `Copy of ${current.name}`).slice(0, 120) }, true)}>Duplicate</button>}
          {current.can_edit && <button type="button" className="btn btn-secondary" onClick={() => setEditing({ ...current, widgets: placed(current.widgets), variables: current.variables ?? [] })}>Edit</button>}
          {current.can_edit && <button type="button" className="btn btn-secondary" disabled={busy} onClick={async () => {
            if (!window.confirm(`Delete dashboard "${current.name}"?`)) return;
            try { await api.deleteDashboard(workspace.cluster, workspace.project, current.id); setState({}); setReload((v) => v + 1); showToast("Dashboard deleted"); } catch (err) { showToast((err as Error).message); }
          }}>Delete</button>}
        </div>
      </div>
      <VariableBar api={api} workspace={workspace} variables={variables} widgets={current.widgets} values={values} onChange={(name, value) => setState({ ...state, vars: { ...(state.vars ?? {}), [name]: value } })} />
      {!widgets.length ? <p className="muted obs-empty">This dashboard has no widgets yet.</p>
        : <Grid widgets={widgets} editing={false} onMove={() => undefined} render={(w) => <WidgetView api={api} workspace={workspace} range={range} tick={tick} widget={w} onTrace={onTrace} />} />}
    </div>;
  }

  const search = (state.q ?? "").trim().toLowerCase();
  const own = data.dashboards.filter((d) => !search || d.name.toLowerCase().includes(search));
  const builtIn = presets.filter((p) => !search || p.name.toLowerCase().includes(search));
  const starred = [...own.filter((d) => favourites.includes(favKey(d.id))), ...builtIn.filter((p) => favourites.includes(favKey(p.key)))];
  const star = (id: number | string, name: string) => {
    const on = favourites.includes(favKey(id));
    return <button type="button" className={`obs-star obs-dash-star${on ? " is-on" : ""}`} aria-pressed={on} aria-label={on ? `Favourites: ${name}, remove` : `Favourites: ${name}`} onClick={() => toggleFavourite(id)}>{on ? "★" : "☆"}</button>;
  };
  const ownCard = (d: ObsDashboard) => <div key={d.id} className="card obs-dash-card">
    <button type="button" className="obs-dash-open" onClick={() => setState({ id: d.id })}><DashboardPreview widgets={d.widgets} /><strong>{d.name}</strong>
      <small className="muted">{d.widgets.length} widget{d.widgets.length === 1 ? "" : "s"}{d.variables?.length ? ` · ${d.variables.map((v) => `$${v.name}`).join(" ")}` : ""} · {d.created_by || "unknown"}</small></button>
    {star(d.id, d.name)}
  </div>;
  const presetCard = (p: (typeof presets)[number]) => <div key={p.key} className="card obs-dash-card">
    <button type="button" className="obs-dash-open" onClick={() => setState({ preset: p.key })}><DashboardPreview widgets={p.widgets} /><strong>{p.name}</strong><small className="muted">{p.widgets.length} widgets · built-in</small></button>
    {star(p.key, p.name)}
  </div>;
  return <div className="obs-page">
    <div className="obs-dash-head">
      <input type="search" className="obs-filter" aria-label="Search dashboards" placeholder="Search dashboards" value={state.q ?? ""} onChange={(e) => setState({ ...state, q: e.target.value || undefined })} />
      {data.can_create && <button type="button" className="btn btn-primary" onClick={() => setEditing({ id: 0, name: "", widgets: [], variables: [], created_by: "", updated_by: "", updated_at: "" })}>+ New dashboard</button>}
    </div>
    {starred.length > 0 && <section className="obs-section"><h3>Favourites</h3><div className="card-grid obs-stats">{starred.map((d) => "key" in d ? presetCard(d) : ownCard(d))}</div></section>}
    <section className="obs-section"><h3>Workspace dashboards</h3>
      <p className="muted">Owned by this workspace; every team with access to it can see them.</p>
      {!own.length ? search ? <p className="muted obs-empty">No matching dashboards.</p> : <EmptyCard icon="chart" title="No dashboards yet">
        <small className="muted obs-block">{data.can_create ? "Create one with + New dashboard, or duplicate a built-in one below." : "Duplicate a built-in dashboard below, or ask someone who can edit this workspace."}</small></EmptyCard> : <div className="card-grid obs-stats">{own.map(ownCard)}</div>}
    </section>
    {builtIn.length > 0 && <section className="obs-section"><h3>Built-in integrations</h3>
      <p className="muted">Shown for integrations whose metrics this workspace sends. Duplicate one to edit it.</p>
      <div className="card-grid obs-stats">{builtIn.map(presetCard)}</div>
    </section>}
  </div>;
}
