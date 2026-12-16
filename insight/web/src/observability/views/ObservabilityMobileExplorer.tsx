import { useMemo, type ReactNode } from "react";
import { Bar, BarChart, CartesianGrid, ResponsiveContainer, Tooltip, XAxis, YAxis } from "recharts";
import type { ObservabilityApi, ObsMobileExplorer, ObsMobileExplorerMeasure, ObsMobileExplorerQuery, ObsMobileExplorerType, ObsMobileExplorerViz, ObsWorkspace } from "../api/observability.ts";
import { EXPLORER_TYPES, EXPLORER_VIZS, bucketLabel, explorerQuery, ownKey, funnelRates, groupsFor, measuresFor, vizsFor } from "../domain/observabilityMobileExplorer.ts";
import { Skeleton } from "../components/Skeleton.tsx";
import { EmptyState, LoadError, TimeChart, ms, usePageData } from "./observabilityShared.tsx";
import { Tabs } from "./observabilityKit.tsx";
import { RankList, TraceLink } from "./ObservabilityTelemetry.tsx";
import { Avatar, ControlMark, EventMark, Flag, OsLogo } from "./mobileBrand.tsx";
import { eventLine, osName } from "../domain/mobileRecordings.ts";

/** Event kinds as a person would name them. */
const KIND_LABEL: Record<string, string> = { action: "Action", screen: "View", crash: "Crash", anr: "Not responding", error: "Error", request: "Request", app_start: "App start", freeze: "Freeze", long_task: "Long task", vital: "Vital", journey: "Journey" };
import { shortSpan } from "../domain/errorInbox.ts";

// Mobile phase M3: the Mobile RUM Explorer. One event type shown one way;
// charts are counted over the whole range, the list, distribution and funnel
// read the newest lines and say so.

const count = (value: number) => value.toLocaleString("en-GB");
const percent = (value: number | null) => value === null ? "-" : `${(value * 100).toFixed(value === 1 || value === 0 ? 0 : 1)}%`;
const clock = (iso: string) => new Date(iso).toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit", second: "2-digit" });

function Table({ head, children }: { head: ReactNode; children: ReactNode }) {
  return <div className="table-wrap aira-analytics-table-shell"><table className="aira-analytics-table obs-table"><thead><tr>{head}</tr></thead><tbody>{children}</tbody></table></div>;
}

function Select<T extends string>({ label, value, options, onChange }: { label: string; value: T; options: Array<readonly [T, string]>; onChange: (v: T) => void }) {
  return <label className="obs-inline-label"><span>{label}</span><select aria-label={label} value={value} onChange={(e) => onChange(e.target.value as T)}>
    {options.map(([v, text]) => <option key={v} value={v}>{text}</option>)}
  </select></label>;
}

const WITH_LABELS = [["replay", "With replay"], ["trace", "With backend trace"], ["crash", "With crash"]] as const;

type Props = {
  api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number; app: string; search: string;
  query: ObsMobileExplorerQuery; onQuery: (q: ObsMobileExplorerQuery) => void;
  attributes: string[]; screens: string[]; countryName: (code: string) => string;
  onSession: (id: string, app: string) => void; onTrace: (id: string) => void; onPick: (key: string, value: string) => void;
};

export function MobileExplorerView({ api, workspace, range, tick, app, search, query, onQuery, attributes, screens, countryName, onSession, onTrace, onPick }: Props) {
  const q = explorerQuery(query);
  const key = JSON.stringify(q);
  const { data, error } = usePageData<ObsMobileExplorer>(() => api.mobileExplorer(workspace.cluster, workspace.project, range, q, app || undefined, search),
    [api, workspace.cluster, workspace.project, range, tick, app, search, key]);
  const groups = useMemo(() => [["", "Nothing"] as [string, string], ...groupsFor(q.type), ...attributes.map((a) => [ownKey(a), a] as [string, string])], [q.type, attributes]);
  const set = (next: Partial<ObsMobileExplorerQuery>) => onQuery(explorerQuery({ ...q, ...next }));
  const grouped = q.viz === "timeseries" || q.viz === "toplist" || q.viz === "table";
  const measured = q.viz !== "list" && q.viz !== "distribution" && q.viz !== "funnel";
  const valueFormat = (v: number) => q.measure === "p75" || q.measure === "p95" ? ms(v) : count(Math.round(v));
  const steps = q.steps ?? [];
  return <div className="obs-mobile-rum-explorer">
    <Tabs label="Event type" value={q.type} onChange={(type: ObsMobileExplorerType) => set({ type, measure: undefined, group: undefined, steps: undefined })} tabs={EXPLORER_TYPES} />
    <div className="obs-dash-head obs-explorer-controls">
      <Select label="Visualize as" value={q.viz} options={EXPLORER_VIZS.filter(([v]) => vizsFor(q.type).includes(v))} onChange={(viz: ObsMobileExplorerViz) => set({ viz })} />
      {measured && <Select label="Measure" value={q.measure} options={measuresFor(q.type)} onChange={(measure: ObsMobileExplorerMeasure) => set({ measure })} />}
      {grouped && <Select label="Group by" value={q.group ?? ""} options={groups} onChange={(group) => set({ group: group || undefined })} />}
      {q.viz === "list" && q.type === "sessions" && <fieldset className="obs-toggle-row"><legend className="obs-sr-only">Only sessions</legend>
        {WITH_LABELS.map(([w, text]) => <label key={w} className="obs-check"><input type="checkbox" checked={q.with?.includes(w) ?? false}
          onChange={(e) => set({ with: e.target.checked ? [...(q.with ?? []), w] : (q.with ?? []).filter((x) => x !== w) })} /> {text}</label>)}
      </fieldset>}
      {q.viz === "funnel" && <div className="obs-funnel-steps">
        {steps.map((step, i) => <span key={`${step}/${i}`} className="obs-chip">{i + 1}. {step}<button type="button" className="obs-link" aria-label={`Remove step ${step}`} onClick={() => set({ steps: steps.filter((_, j) => j !== i) })}>×</button></span>)}
        {steps.length < 6 && <Select label="Add a step" value="" options={[["", steps.length ? "Then…" : "First screen…"], ...screens.map((s) => [s, s] as [string, string])]} onChange={(s) => s && set({ steps: [...steps, s] })} />}
      </div>}
    </div>
    {data && <p className="muted">{data.sampled ? `From the ${count(data.lines)} newest matching events${data.truncated ? ", the newest part of this range" : ""}; a sample, not a count.` : "Counted over the whole range."}
      {data.distinct_capped ? " Some groups were too many to count." : ""}{q.viz === "funnel" && !steps.length && data.funnel.length ? " Without steps the funnel follows the busiest screens in the order sessions reach them; add steps to choose." : ""}</p>}
    {error ? <LoadError message={error === "invalid explorer request" ? "This combination cannot be shown." : error} /> : !data ? <Skeleton lines={6} /> : <ExplorerBody data={data} q={q} valueFormat={valueFormat} countryName={countryName} onSession={onSession} onTrace={onTrace} onPick={onPick} range={range} />}
  </div>;
}

const GROUP_FILTER: Record<string, string> = { version: "version", os: "os", country: "country", device: "device", "device.type": "device.type", network: "network", screen: "screen" };

function ExplorerBody({ data, q, valueFormat, countryName, onSession, onTrace, onPick, range }: {
  data: ObsMobileExplorer; q: ReturnType<typeof explorerQuery>; valueFormat: (v: number) => string; countryName: (code: string) => string;
  onSession: (id: string, app: string) => void; onTrace: (id: string) => void; onPick: (key: string, value: string) => void; range: string;
}) {
  const filterKey = q.group && (GROUP_FILTER[q.group] ?? (q.group.startsWith("custom.") || q.group.startsWith("flag.") ? q.group : undefined));
  const nameOf = (name: string) => q.group === "country" ? countryName(name) : name;
  switch (q.viz) {
    case "timeseries":
      return <TimeChart title={EXPLORER_VIZS.find(([v]) => v === q.viz)?.[1] ?? ""} hint={q.group ? `by ${q.group}` : "all"} series={data.series.map((s) => ({ ...s, name: nameOf(s.name) }))} rangeKey={range} format={valueFormat} />;
    case "toplist":
      return <RankList title={`Top ${q.group || "total"}`} rows={data.rows.map((r) => ({ name: nameOf(r.name), count: r.value ?? 0 }))} empty="Nothing in this range." format={valueFormat} />;
    case "geomap": {
      const total = data.rows.reduce((sum, r) => sum + (r.value ?? 0), 0);
      return !data.rows.length ? <EmptyState kind="no-data" /> : <Table head={<><th>Country</th><th className="num">{q.measure === "count" ? "Events" : q.measure === "users" ? "People" : "Sessions"}</th><th className="num">Share</th></>}>
        {data.rows.map((r) => <tr key={r.name}><td>{r.name === "unknown" ? "Unknown" : <button type="button" className="obs-link" onClick={() => onPick("country", r.name)}>{countryName(r.name)}</button>}</td>
          <td className="num">{valueFormat(r.value ?? 0)}</td><td className="num"><span className="obs-mobile-bar" aria-hidden="true"><span style={{ width: `${total ? ((r.value ?? 0) / total) * 100 : 0}%` }} /></span> {percent(total ? (r.value ?? 0) / total : null)}</td></tr>)}
      </Table>;
    }
    case "table":
      return !data.rows.length ? <EmptyState kind="no-data" /> : <Table head={<><th>{q.group || "All"}</th><th className="num">{measuresFor(q.type).find(([m]) => m === q.measure)?.[1]}</th><th className="num">Events</th><th className="num">Sessions</th>{data.rows.some((r) => r.p75 !== null) && <th className="num">p75</th>}</>}>
        {data.rows.map((r) => <tr key={r.name}><td className="obs-break">{filterKey && r.name !== "unknown" ? <button type="button" className="obs-link" onClick={() => onPick(filterKey, r.name)}>{nameOf(r.name)}</button> : nameOf(r.name)}</td>
          <td className="num">{valueFormat(r.value ?? 0)}</td><td className="num">{count(r.count)}</td><td className="num">{r.sessions === null ? "-" : count(r.sessions)}</td>{data.rows.some((x) => x.p75 !== null) && <td className="num">{ms(r.p75)}</td>}</tr>)}
      </Table>;
    case "distribution": {
      const rows = data.buckets.map((b) => ({ name: bucketLabel(b), count: b.count }));
      return !rows.some((r) => r.count) ? <EmptyState kind="no-data" /> : <article className="card obs-chart">
        <div className="obs-chart-heading"><h3>Duration</h3><small className="muted">events per range of time</small></div>
        <ResponsiveContainer width="100%" height={200}>
          <BarChart data={rows} margin={{ top: 4, right: 8, left: 0, bottom: 0 }}>
            <CartesianGrid strokeDasharray="3 3" vertical={false} stroke="color-mix(in srgb, var(--blue-600) 13%, transparent)" />
            <XAxis dataKey="name" axisLine={false} tickLine={false} tick={{ fill: "var(--text-muted)", fontSize: 11 }} interval={0} angle={-20} textAnchor="end" height={44} />
            <YAxis width={36} allowDecimals={false} axisLine={false} tickLine={false} tick={{ fill: "var(--text-muted)", fontSize: 11 }} />
            <Tooltip />
            <Bar dataKey="count" name="Events" fill="var(--blue-500)" isAnimationActive={false} />
          </BarChart>
        </ResponsiveContainer>
      </article>;
    }
    case "funnel": {
      const steps = funnelRates(data.funnel);
      return !steps.length ? <EmptyState kind="no-data" /> : <ol className="obs-mobile-funnel">
        {steps.map((s) => <li key={s.name}><span className="obs-break"><strong>{s.name}</strong></span>
          <span className="obs-mobile-bar" aria-hidden="true"><span style={{ width: `${(s.ofFirst ?? 0) * 100}%` }} /></span>
          <span className="num">{count(s.sessions)} sessions<small className="muted obs-block">{s.ofPrevious === null ? "start" : `${percent(s.ofPrevious)} of the step before`}</small></span></li>)}
      </ol>;
    }
  }
  if (q.type === "sessions") {
    return !data.sessions.length ? <p className="muted obs-empty">No sessions match.</p> : <Table head={<><th>Date</th><th>Application</th><th className="num">Time spent</th><th className="num">Views</th><th className="num">Errors</th><th className="num">Actions</th><th className="num">Frustration</th><th>Initial screen</th><th>Last screen</th><th>Device</th><th>Network</th><th>Version</th><th>User</th><th>Country</th><th>Replay</th></>}>
      {data.sessions.map((s) => <tr key={`${s.app}/${s.id}`} className={`obs-row-open obs-event-row is-${s.crashes ? "bad" : s.errors || s.frustrations ? "warn" : "ok"}`} onClick={() => onSession(s.id, s.app)}>
        <td className="obs-nowrap"><button type="button" className="obs-link" onClick={(e) => { e.stopPropagation(); onSession(s.id, s.app); }}>{clock(s.start)}</button></td><td><span className="obs-web-agent-row"><OsLogo os={s.os} size={13} />{s.app}</span></td>
        <td className="num obs-nowrap" title={ms(s.time_spent_ms)}>{s.time_spent_ms < 10_000 ? ms(s.time_spent_ms) : shortSpan(s.time_spent_ms)}</td><td className="num">{count(s.views)}</td><td className="num">{count(s.errors)}</td><td className="num">{count(s.actions)}</td><td className="num">{count(s.frustrations)}</td>
        <td className="obs-ident" title={s.initial_screen || undefined}>{s.initial_screen || "-"}</td><td className="obs-ident" title={s.last_screen || undefined}>{s.last_screen || "-"}</td><td className="obs-nowrap">{s.device || "-"}{s.os && <small className="muted obs-block">{osName(s.os) || s.os}</small>}</td>
        <td>{s.network || "-"}</td><td>{s.version || "-"}</td><td className="obs-nowrap" title={s.user || undefined}><span className="obs-web-agent-row obs-mobile-user"><Avatar seed={s.user || s.id} size={16} /><span>{s.user || "Anonymous"}</span></span></td>
        <td className="obs-nowrap">{s.country ? <span className="obs-web-agent-row"><Flag code={s.country} />{countryName(s.country)}</span> : "-"}</td>
        <td>{s.replay ? <span className="obs-replay-pill" title="Has a replay"><ControlMark name="play" size={12} />Replay</span> : <span className="muted">-</span>}{s.traced && <small className="muted obs-block">traced</small>}</td>
      </tr>)}
    </Table>;
  }
  return !data.events.length ? <p className="muted obs-empty">No events match.</p> : <Table head={<><th>Time</th><th>Kind</th><th>Screen</th><th>What</th><th className="num">Duration</th><th className="num">Status</th><th>Session</th><th>Trace</th></>}>
    {data.events.map((e, i) => { const line = eventLine(e); return <tr key={`${e.time}/${i}`} className={`obs-event-row is-${e.kind === "crash" || e.kind === "anr" ? "bad" : e.kind === "error" || (e.status ?? 0) >= 400 ? "warn" : "ok"}${e.session ? " obs-row-open" : ""}`} onClick={e.session ? () => onSession(e.session, e.app) : undefined}>
      <td className="obs-nowrap">{clock(e.time)}</td><td className="obs-nowrap"><span className={`obs-web-agent-row obs-event-kind is-${line.tone}`}><EventMark icon={line.icon} />{KIND_LABEL[e.kind] ?? e.kind}</span></td><td className="obs-ident" title={e.screen || undefined}>{e.screen || "-"}</td>
      <td className="obs-break">{line.verb && <span className="muted">{line.verb} </span>}<strong>{line.subject}</strong>{e.detail && e.detail !== line.subject && <code className="obs-block">{e.detail}</code>}{e.message && e.message !== line.subject && <small className="obs-block">{e.message}</small>}</td>
      <td className="num">{e.duration_ms === undefined || e.duration_ms === null ? "-" : ms(e.duration_ms)}</td><td className="num">{e.status || "-"}</td>
      <td>{e.session ? <button type="button" className="obs-link obs-mono" onClick={(ev) => { ev.stopPropagation(); onSession(e.session, e.app); }}>{e.session.slice(0, 8)}</button> : "-"}</td>
      <td onClick={(ev) => ev.stopPropagation()}>{e.trace_id ? <TraceLink id={e.trace_id} onTrace={onTrace} /> : "-"}</td>
    </tr>; })}
  </Table>;
}
