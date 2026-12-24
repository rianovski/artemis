import { useCallback, useEffect, useMemo, useState } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObservabilityApi, ObsProfile, ObsProfiling, ObsWorkspace } from "../api/observability.ts";
import { formatQuery, parseQuery } from "../domain/observabilityQuery.ts";
import { APPLICATION, collapseGroups, compareProfiles, mainChange, functionShares, groupByName, groupColor, groupsOf, hideGroups, profileInsights, sandwich, type FlameBox, type FlameData, type ProfileInsight } from "../domain/observabilityProfile.ts";
import { averageOf, groupedSeries, profiledRows, type ProfiledRow } from "../domain/profilingGroups.ts";
import { cpuShift, shiftTimes, type CpuShift } from "../domain/cpuShift.ts";
import { EmptyState, Sparkline, Stat, TimeChart, usePageData, LoadError } from "./observabilityShared.tsx";
import { QueryBar, Tabs } from "./observabilityKit.tsx";
import { useUrlFilter } from "./observabilityUrl.ts";
import { FlameGraph, profileValue, shadeToken } from "./observabilityFlame.tsx";
import { CallGraph } from "./ObservabilityCallGraph.tsx";

// Datadog's Profiles page: Overview, Explorer (flame graph with collapsed
// libraries, call graph, function list), Comparison (A and B side by side) and
// Insights (fixed rules over the numbers). Thread timeline and the single
// profile list are not here: profiles are merged by the store, not kept one by one.

interface TabProps { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number }
interface ProfileState { color?: string; tab?: string; view?: string; q?: string; type?: string; find?: string; a?: string; aq?: string; bq?: string; hidden?: string; expand?: boolean; /** A change of level in the CPU line, "from-at-to": compares what ran before and after it. */ cut?: string }

const PERIODS: Record<string, { label: string; shift: (seconds: number) => number }> = {
  previous: { label: "Previous period", shift: (seconds) => seconds },
  day: { label: "Same time yesterday", shift: () => 86400 },
  week: { label: "Same time last week", shift: () => 604800 },
};

const dataOf = (profile: ObsProfile): FlameData => ({ names: profile.names, nodes: profile.nodes, total: profile.total });
const perMinuteOf = (profile: ObsProfile) => 60 / (profile.seconds || 3600);

function queryParts(text: string) {
  const parsed = parseQuery(text);
  const take = (key: string) => parsed.terms.find((t) => t.key === key && !t.negate)?.value;
  return { service: take("service"), pod: take("pod"), node: take("node") };
}

/** One card per profile type, with its average per minute. */
function TypeCards({ api, workspace, range, service, filter, types, type, onType }: { api: ObservabilityApi; workspace: ObsWorkspace; range: string; service: string; filter: { pod?: string; node?: string }; types: NonNullable<ObsProfiling["types"]>; type: string; onType: (key: string) => void }) {
  const { data } = usePageData(() => Promise.all(types.map((t) => api.profile(workspace.cluster, workspace.project, range, service, { type: t.key, ...filter }).catch(() => null))),
    [api, workspace.cluster, workspace.project, range, service, filter.pod, filter.node, types.length]);
  return <div className="obs-profile-cards">{types.map((t, i) => {
    const profile = data?.[i];
    return <button key={t.key} type="button" className="obs-profile-card" aria-pressed={t.key === type} onClick={() => onType(t.key)}>
      <small>{t.key === "cpu" ? "Execution" : t.unit === "bytes" ? "Memory" : "Elapsed time"}</small>
      <strong>{t.label}</strong>
      <span>{!data ? "…" : !profile ? "-" : `${profileValue(profile.total * perMinuteOf(profile), t.unit)} per minute`}</span>
    </button>;
  })}</div>;
}

function Groups({ data, perMinute, unit, hidden, onHidden, needle, selected, onSelect }: { data: FlameData; perMinute: number; unit: string; hidden: Set<string>; onHidden: (next: Set<string>) => void; needle: string; selected: string | null; onSelect: (name: string) => void }) {
  const [open, setOpen] = useState<string | null>(null);
  const [mode, setMode] = useState<"groups" | "functions">("groups");
  const [find, setFind] = useState("");
  const { groups, functions } = useMemo(() => {
    const byName = new Map<string, string>();
    const of = groupsOf(data);
    const sums = new Map<string, number>();
    data.nodes.forEach((node, i) => {
      if (!of[i]) return;
      sums.set(of[i], (sums.get(of[i]) ?? 0) + node.self);
      byName.set(data.names[node.name], of[i]);
    });
    return { groups: [...sums.entries()].filter(([, self]) => self > 0).sort((a, b) => b[1] - a[1]), functions: functionShares(data).map((fn) => ({ ...fn, group: byName.get(fn.name) ?? APPLICATION })) };
  }, [data]);
  const max = Math.max(1, ...groups.map(([, self]) => self));
  const query = (find || needle).trim().toLowerCase();
  const fnRow = (fn: { name: string; self: number }) => <li key={fn.name}>
    <button type="button" className={`obs-fn${selected === fn.name ? " is-hit" : ""}`} aria-pressed={selected === fn.name} onClick={() => onSelect(fn.name)} title={fn.name}>
      <code>{fn.name}</code><strong>{profileValue(fn.self * perMinute, unit)}</strong>
    </button>
  </li>;
  return <div className="card obs-top-functions">
    <div className="obs-chart-heading"><h3>Average per minute</h3></div>
    <div className="obs-profile-flame-tools">
      <select aria-label="Group by" value={mode} onChange={(event) => setMode(event.target.value as "groups" | "functions")}>
        <option value="groups">Library</option>
        <option value="functions">Function</option>
      </select>
      <input type="search" aria-label="Search function" placeholder="Search function" value={find} onChange={(event) => setFind(event.target.value)} />
    </div>
    {mode === "functions" || query
      ? <ol>{functions.filter((fn) => fn.self > 0 && (!query || fn.name.toLowerCase().includes(query))).slice(0, 80).map(fnRow)}</ol>
      : <ul className="obs-group-list">{groups.map(([name, self]) => <li key={name}>
        <div className="obs-group-row">
          <input type="checkbox" aria-label={`Show ${name}`} checked={!hidden.has(name)} onChange={(event) => { const next = new Set(hidden); if (event.target.checked) next.delete(name); else next.add(name); onHidden(next); }} />
          <button type="button" className="obs-group-toggle" aria-expanded={open === name} aria-label={`Functions in ${name}`} onClick={() => setOpen(open === name ? null : name)}>{open === name ? "▾" : "▸"}</button>
          <i className="obs-swatch" style={{ background: `var(${groupColor(name)})` }} aria-hidden="true" />
          <span className="obs-group-name" title={name}>{name}</span>
          <small>{profileValue(self * perMinute, unit)}</small>
          <span className="obs-toplist-bar"><span style={{ width: `${(self / max) * 100}%` }} /></span>
        </div>
        {open === name && <ol className="obs-group-fns">{functions.filter((fn) => fn.group === name && fn.self > 0).slice(0, 25).map(fnRow)}</ol>}
      </li>)}</ul>}
    <small className="muted">Libraries are read from function names, so some may be misjudged. Untick one to drop its frames; their time counts towards the caller.</small>
  </div>;
}

function CallPanel({ view, name, onClear, unit, perMinute }: { view: FlameData; name: string; onClear: () => void; unit: string; perMinute: number }) {
  const calls = useMemo(() => sandwich(view, name), [view, name]);
  if (!calls) return null;
  return <div className="card obs-flame obs-profile-flame">
    <div className="obs-chart-heading">
      <h3><code className="obs-break">{name}</code></h3>
      <button type="button" className="btn btn-secondary" onClick={onClear}>Clear selection</button>
    </div>
    <h4>Called by</h4>
    <FlameGraph data={calls.callers} unit={unit} perMinute={perMinute} />
    <h4>Calls</h4>
    <FlameGraph data={calls.callees} unit={unit} perMinute={perMinute} />
  </div>;
}

function FunctionTable({ data, perMinute, unit, onSelect }: { data: FlameData; perMinute: number; unit: string; onSelect: (name: string) => void }) {
  const rows = useMemo(() => functionShares(data).slice(0, 200), [data]);
  return <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
    <thead><tr><th>Function</th><th>Library</th><th className="num">Self per minute</th><th className="num">Self</th><th className="num">Total</th></tr></thead>
    <tbody>{rows.map((fn) => <tr key={fn.name} className="obs-row-open" onClick={() => onSelect(fn.name)}><td><code className="obs-break">{fn.name}</code></td><td>{fn.library}</td>
      <td className="num">{profileValue(fn.self * perMinute, unit)}</td><td className="num">{((100 * fn.self) / (data.total || 1)).toFixed(1)}%</td><td className="num">{((100 * fn.total) / (data.total || 1)).toFixed(1)}%</td></tr>)}</tbody>
  </table></div>;
}

function InsightChips({ insights, onOpen }: { insights: ProfileInsight[]; onOpen: () => void }) {
  return <div className="obs-insight-chips"><h4>Insights</h4>
    {insights.length ? insights.slice(0, 4).map((i) => <button key={i.key} type="button" className={`obs-insight-chip is-${i.severity}`} onClick={onOpen}>{i.title}</button>) : <small className="muted">Nothing stands out.</small>}
  </div>;
}

function useInsights(api: ObservabilityApi, workspace: ObsWorkspace, range: string, service: string, filter: { pod?: string; node?: string }) {
  const { data, error } = usePageData<ObsProfile | null>(() => (service ? api.profile(workspace.cluster, workspace.project, range, service, { type: "cpu", ...filter }) : Promise.resolve(null)), [api, workspace.cluster, workspace.project, range, service, filter.pod, filter.node]);
  const insights = useMemo(() => (data ? profileInsights(dataOf(data), data.throttle_pct, data.baseline_total, data.seconds, data.seconds) : []), [data]);
  return { insights, loading: Boolean(service) && !data && !error };
}

function Explorer({ api, workspace, range, service, filter, types, state, set, insights }: { api: ObservabilityApi; workspace: ObsWorkspace; range: string; service: string; filter: { pod?: string; node?: string }; types: NonNullable<ObsProfiling["types"]>; state: ProfileState; set: (next: ProfileState) => void; insights: ProfileInsight[] }) {
  const type = types.some((t) => t.key === state.type) ? state.type! : types[0].key;
  const { data, error } = usePageData<ObsProfile>(() => api.profile(workspace.cluster, workspace.project, range, service, { type, ...filter }), [api, workspace.cluster, workspace.project, range, service, type, filter.pod, filter.node]);
  const hidden = useMemo(() => new Set((state.hidden ?? "").split(",").filter(Boolean)), [state.hidden]);
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const [selected, setSelected] = useState<string | null>(null);
  useEffect(() => { setSelected(null); setExpanded(new Set()); }, [service, type]);
  const raw = useMemo(() => (data ? hideGroups(dataOf(data), hidden) : null), [data, hidden]);
  const shown = useMemo(() => (raw ? collapseGroups(raw, state.expand ? "all" : expanded) : null), [raw, state.expand, expanded]);
  const typeInfo = types.find((t) => t.key === type)!;
  const groupNames = useMemo(() => (raw ? groupByName(raw) : new Map<string, string>()), [raw]);
  const colorBy = state.color ?? "library";
  const frameColor = useCallback((name: string, box: FlameBox) => {
    if (colorBy === "self") return shadeToken(box, raw?.total ?? 0);
    const group = box.group ?? groupNames.get(name);
    return group ? groupColor(group) : null;
  }, [colorBy, groupNames, raw?.total]);
  const view = state.view ?? "flame";
  const needle = state.find ?? "";
  return <>
    <TypeCards api={api} workspace={workspace} range={range} service={service} filter={filter} types={types} type={type} onType={(key) => set({ ...state, type: key })} />
    {type === "off_cpu" && <p className="muted">Where threads sit waiting instead of running: locks, I/O, sleeps and idle workers. Only Node, .NET, Java, Python and other interpreted processes are measured, and only about 1 wait in 100 is recorded, so read the shares rather than the times.</p>}
    <div className="obs-profile-chartrow">
      {data?.series?.length ? <TimeChart title={typeInfo.label} hint={typeInfo.unit === "nanoseconds" ? "seconds per second; drag to profile that window" : "drag to profile that window"} series={data.series.map((line) => ({ ...line, points: typeInfo.unit === "nanoseconds" ? line.points.map((p) => ({ t: p.t, v: p.v / 1e9 })) : line.points }))} rangeKey={data.range} format={(value) => value.toFixed(3)} /> : <div />}
      <InsightChips insights={insights} onOpen={() => set({ ...state, tab: "insights" })} />
    </div>
    <div className="obs-profile-flame-tools">
      <Tabs value={view} onChange={(next) => set({ ...state, view: next })} label="View" tabs={[["flame", "Flame Graph"], ["calls", "Call Graph"], ["table", "Function List"]]} />
      <span className="button-row">
        {view === "flame" && <select aria-label="Color frames by" value={colorBy} onChange={(event) => set({ ...state, color: event.target.value === "library" ? undefined : event.target.value })}>
          <option value="library">Color by library</option>
          <option value="self">Color by self time</option>
        </select>}
        <input type="search" aria-label="Filter flame graph" placeholder="Filter flame graph" value={needle} onChange={(event) => set({ ...state, find: event.target.value || undefined })} />
        <button type="button" className="btn btn-secondary" onClick={() => set({ ...state, expand: state.expand ? undefined : true })}>{state.expand ? "Collapse libraries" : "Expand all"}</button>
      </span>
    </div>
    {error ? <LoadError message={error} /> : !data || !shown || !raw ? <Skeleton lines={8} /> : <>
      <div className={`obs-profile-explore${view === "flame" ? "" : " is-wide"}`}>
        <div className="card obs-flame obs-profile-flame">
          <p className="obs-flame-total">Average {typeInfo.label}, per minute: {profileValue(data.total * perMinuteOf(data), typeInfo.unit)}</p>
          {view === "flame" && <FlameGraph data={shown} color={frameColor} highlight={selected} search={needle} unit={typeInfo.unit} perMinute={perMinuteOf(data)} onSelect={setSelected} onExpand={(group) => setExpanded(new Set([...expanded, group]))} />}
          {view === "calls" && <CallGraph data={raw} unit={typeInfo.unit} perMinute={perMinuteOf(data)} selected={selected} onSelect={setSelected} />}
          {view === "table" && <FunctionTable data={raw} perMinute={perMinuteOf(data)} unit={typeInfo.unit} onSelect={setSelected} />}
        </div>
        {view === "flame" && <Groups data={raw} perMinute={perMinuteOf(data)} unit={typeInfo.unit} hidden={hidden} onHidden={(next) => set({ ...state, hidden: [...next].join(",") || undefined })} needle={needle} selected={selected} onSelect={setSelected} />}
      </div>
      {selected && <CallPanel view={raw} name={selected} onClear={() => setSelected(null)} unit={typeInfo.unit} perMinute={perMinuteOf(data)} />}
    </>}
  </>;
}

const cutOf = (text: string | undefined) => { const m = /^(\d+)-(\d+)-(\d+)$/.exec(text ?? ""); return m ? { from: m[1], at: m[2], to: m[3] } : null; };

/** The two windows: B is the page's range, A is that range moved back; or what lies before and after a change of level. */
function windowsOf(range: string, generatedAt: string, seconds: number, period: string, cut: ReturnType<typeof cutOf>) {
  if (period === "cut" && cut) return { a: `abs:${cut.from}-${cut.at}`, b: `abs:${cut.at}-${cut.to}` };
  const end = Math.floor(new Date(generatedAt).getTime() / 1000);
  const shift = PERIODS[period]?.shift(seconds) ?? seconds;
  return { a: `abs:${end - seconds - shift}-${end - shift}`, b: range };
}

function CompareSide({ side, title, query, onQuery, facets, profile, error, data, color, unit, perMinute, needle, note }: { side: "a" | "b"; title: string; query: string; onQuery: (next: string) => void; facets: Record<string, string[]>; profile: ObsProfile | null; error: string | null; data: FlameData | null; color: (name: string) => string | null; unit: string; perMinute: number; needle: string; note: (name: string) => string | null }) {
  return <section className="obs-compare-side" aria-label={`Profile ${side.toUpperCase()}`}>
    <header><span className={`obs-compare-badge is-${side}`}>{side.toUpperCase()}</span><small className="muted">{title}</small></header>
    <QueryBar value={query} onSubmit={onQuery} facets={facets} placeholder="service:orders pod:orders-1" />
    {error ? <LoadError message={error} /> : !profile || !data ? <Skeleton lines={6} /> : <>
      <p className="obs-flame-total">Average per minute: {profileValue(profile.total * perMinute, unit)}</p>
      <FlameGraph data={data} color={color} search={needle} unit={unit} perMinute={perMinute} note={note} />
    </>}
  </section>;
}

function Comparison({ api, workspace, range, base, facets, types, state, set, generatedAt, seconds }: { api: ObservabilityApi; workspace: ObsWorkspace; range: string; base: string; facets: Record<string, string[]>; types: NonNullable<ObsProfiling["types"]>; state: ProfileState; set: (next: ProfileState) => void; generatedAt: string; seconds: number }) {
  const type = types.some((t) => t.key === state.type) ? state.type! : types[0].key;
  const unit = types.find((t) => t.key === type)!.unit;
  const cut = cutOf(state.cut);
  const period = state.a === "cut" && cut ? "cut" : state.a && PERIODS[state.a] ? state.a : "previous";
  const windows = windowsOf(range, generatedAt, seconds, period, cut);
  const cutAt = cut ? shiftClock(Number(cut.at), Number(cut.to) - Number(cut.from)) : "";
  const periods: Array<[string, string]> = [...(cut ? [["cut", `Before ${cutAt}`] as [string, string]] : []), ...Object.entries(PERIODS).map(([key, p]) => [key, p.label] as [string, string])];
  const aq = state.aq ?? base, bq = state.bq ?? base;
  const left = queryParts(aq), right = queryParts(bq);
  const a = usePageData<ObsProfile>(() => left.service ? api.profile(workspace.cluster, workspace.project, windows.a, left.service, { type, pod: left.pod, node: left.node }) : Promise.reject(new Error("Name a service in A.")), [api, workspace.cluster, workspace.project, windows.a, aq, type]);
  const b = usePageData<ObsProfile>(() => right.service ? api.profile(workspace.cluster, workspace.project, windows.b, right.service, { type, pod: right.pod, node: right.node }) : Promise.reject(new Error("Name a service in B.")), [api, workspace.cluster, workspace.project, windows.b, bq, type]);
  const [grouped, setGrouped] = useState(true);
  const [mode, setMode] = useState<"flame" | "table">("flame");
  const dataA = useMemo(() => (a.data ? dataOf(a.data) : null), [a.data]);
  const dataB = useMemo(() => (b.data ? dataOf(b.data) : null), [b.data]);
  const rows = useMemo(() => (dataA && dataB && a.data && b.data ? compareProfiles(dataA, a.data.seconds || seconds, dataB, b.data.seconds || seconds) : []), [dataA, dataB, a.data, b.data, seconds]);
  const byName = useMemo(() => new Map(rows.map((row) => [row.name, row])), [rows]);
  const main = useMemo(() => mainChange(rows), [rows]);
  const biggest = Math.max(1, ...rows.map((row) => Math.abs(row.change)));
  const colorFor = (side: "a" | "b") => (name: string) => {
    const row = byName.get(name);
    if (!row) return null;
    if (!row.a && row.b) return side === "b" ? "--blue-400" : null;
    if (!row.b && row.a) return side === "a" ? "--purple-400" : null;
    const share = Math.abs(row.change) / biggest;
    if (share < 0.05) return "--neutral-200";
    return row.change > 0 ? (share >= 0.4 ? "--red-400" : "--red-200") : share >= 0.4 ? "--green-400" : "--green-200";
  };
  const note = (name: string) => {
    const row = byName.get(name);
    return row && Math.abs(row.change) > 0 ? `${row.change > 0 ? "+" : ""}${profileValue(Math.abs(row.change), unit)} per minute of its own time in B (${row.change > 0 ? "more" : "less"})` : null;
  };
  const totalA = a.data ? a.data.total * perMinuteOf(a.data) : 0, totalB = b.data ? b.data.total * perMinuteOf(b.data) : 0;
  const change = totalA ? ((totalB - totalA) / totalA) * 100 : null;
  return <>
    <div className="obs-compare-tools obs-filter-bar">
      <label><span>Compare by</span><select aria-label="Compare by" value={type} onChange={(event) => set({ ...state, type: event.target.value })}>{types.map((t) => <option key={t.key} value={t.key}>{t.label}</option>)}</select></label>
      <label><span>A is</span><select aria-label="Period A" value={period} onChange={(event) => set({ ...state, a: event.target.value })}>{periods.map(([key, label]) => <option key={key} value={key}>{label}</option>)}</select></label>
      <label><span>Show as</span><select aria-label="Show as" value={mode} onChange={(event) => setMode(event.target.value as "flame" | "table")}><option value="flame">Flame Graph</option><option value="table">Table</option></select></label>
      <label className="obs-check"><input type="checkbox" checked={grouped} onChange={(event) => setGrouped(event.target.checked)} /> Collapse libraries</label>
      <button type="button" className="btn btn-secondary" aria-label="Swap A and B queries" onClick={() => set({ ...state, aq: bq, bq: aq })}>⇄ Swap</button>
      {change !== null && <strong className={change > 5 ? "is-bad" : change < -5 ? "is-good" : ""}>B is {change >= 0 ? "+" : ""}{change.toFixed(0)}% against A</strong>}
    </div>
    {main && <p className="obs-compare-main"><code>{main.name}</code> accounts for {Math.round(main.share * 100)}% of the {main.change > 0 ? "increase" : "decrease"}: {profileValue(Math.abs(main.change), unit)} {main.change > 0 ? "more" : "less"} per minute in B.</p>}
    <p className="obs-flame-legend"><span className="is-more" /> more in B <span className="is-less" /> less in B <span className="is-same" /> unchanged; purple only in A, blue only in B.</p>
    {mode === "flame" ? <div className="obs-compare">
      <CompareSide side="a" title={periods.find(([key]) => key === period)?.[1] ?? ""} query={aq} onQuery={(next) => set({ ...state, aq: next })} facets={facets} profile={a.data} error={a.error} data={dataA && (grouped ? collapseGroups(dataA, new Set()) : dataA)} color={colorFor("a")} unit={unit} perMinute={a.data ? perMinuteOf(a.data) : 1} needle={state.find ?? ""} note={note} />
      <CompareSide side="b" title={period === "cut" ? `Since ${cutAt}` : "The selected range"} query={bq} onQuery={(next) => set({ ...state, bq: next })} facets={facets} profile={b.data} error={b.error} data={dataB && (grouped ? collapseGroups(dataB, new Set()) : dataB)} color={colorFor("b")} unit={unit} perMinute={b.data ? perMinuteOf(b.data) : 1} needle={state.find ?? ""} note={note} />
    </div> : <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
      <thead><tr><th>Function</th><th className="num">A per minute</th><th className="num">B per minute</th><th className="num">Change</th></tr></thead>
      <tbody>{rows.slice(0, 200).map((row) => <tr key={row.name}><td><code className="obs-break">{row.name}</code></td><td className="num">{profileValue(row.a, unit)}</td><td className="num">{profileValue(row.b, unit)}</td>
        <td className={`num ${row.change > 0 ? "is-bad" : "is-good"}`}>{row.change > 0 ? "+" : "−"}{profileValue(Math.abs(row.change), unit)}</td></tr>)}</tbody>
    </table></div>}
    {a.data && a.data.total === 0 && <p className="muted">A holds no samples, so there is nothing to compare with.</p>}
  </>;
}

function Insights({ insights, service, loading }: { insights: ProfileInsight[]; service: string; loading: boolean }) {
  if (loading) return <Skeleton lines={4} />;
  if (!insights.length) return <p className="muted obs-empty">Nothing stands out in {service}'s CPU profile for this range.</p>;
  return <div className="obs-insight-list">
    {insights.map((i) => <article key={i.key} className="card obs-insight">
      <div><strong>{i.title}</strong><span className={`obs-chip${i.severity === "high" ? " is-bad" : ""}`}>{i.severity}</span><span className="obs-chip">{i.category}</span></div>
      <p>{i.detail}</p>
    </article>)}
    <p className="muted">Read by fixed rules from this range's CPU profile and CPU limits, not tracked over time.</p>
  </div>;
}

/** Cores as people read them: millicores below one core, so 0.004 is "4.0 mCPU" (thousandths of a core), not "0.00". */
export function coresText(v: number): string {
  if (v >= 1) return `${v.toFixed(2)} cores`;
  if (v <= 0) return "0 cores";
  const m = v * 1000;
  return `${m < 10 ? m.toFixed(1) : Math.round(m)} mCPU`;
}

const shiftClock = (t: number, seconds: number) => new Date(t * 1000).toLocaleString("en-GB", seconds > 86400 ? { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" } : { hour: "2-digit", minute: "2-digit" });
const whenOf = (shift: CpuShift) => shiftClock(shift.at, shift.end - shift.start);

/** Services whose CPU went to another level and stayed there: what to look at, and the comparison that shows which code it is. */
function Shifts({ rows, onCompare }: { rows: Array<{ row: ProfiledRow; shift: CpuShift; points: ObsProfiling["cpu"][number]["points"] }>; onCompare: (name: string, shift: CpuShift) => void }) {
  return <section className="card obs-cpu-shifts">
    <div className="obs-chart-heading"><h3>CPU that changed level <small className="muted"> · and stayed there</small></h3></div>
    <ol>{rows.map(({ row, shift, points }) => { const more = shift.after > shift.before; return <li key={row.name} className={more ? "is-more" : "is-less"}>
      <strong className="obs-cpu-shift-times">{shiftTimes(shift)}</strong>
      <div><p><b>{row.name}</b> uses {more ? "more" : "less"} CPU since {whenOf(shift)}</p><small className="muted">{coresText(shift.before)} before, {coresText(shift.after)} after</small></div>
      <Sparkline points={points} color={more ? "var(--red-500)" : "var(--green-500)"} label={`CPU of ${row.name}`} />
      <button type="button" className="btn btn-secondary" onClick={() => onCompare(row.open, shift)}>Compare before and after</button>
    </li>; })}</ol>
  </section>;
}

function Overview({ services, namespaces, kinds, cpu, rangeKey, onOpen, onCompare }: { onCompare: (name: string, shift: CpuShift) => void; services: string[]; namespaces: Record<string, string>; kinds: Record<string, string>; cpu: ObsProfiling["cpu"]; rangeKey: string; onOpen: (name: string) => void }) {
  // A CronJob's runs read as one job, so a busy schedule is one row, not dozens.
  const { rows, lines, cores } = useMemo(() => {
    const grouped = profiledRows(services, kinds);
    const series = groupedSeries(grouped, cpu);
    const byName = new Map(series.map((line) => [line.name, averageOf(line)]));
    return { rows: grouped.sort((a, b) => (byName.get(b.name) ?? 0) - (byName.get(a.name) ?? 0)), lines: series, cores: byName };
  }, [services, kinds, cpu]);
  const coreOf = (row: ProfiledRow) => cores.get(row.name) ?? 0;
  const isPlatform = (row: ProfiledRow) => row.kind === "platform";
  // The headline is about the workspace's own applications: the telemetry
  // stack profiling itself would otherwise always be the busiest service.
  const apps = rows.filter((row) => !isPlatform(row));
  const lead = apps.length ? apps : rows;
  const scope = apps.length && apps.length < rows.length ? "applications" : "services";
  // A job runs and ends: its line is steps by nature.
  const shifts = useMemo(() => new Map(lines.filter((line) => rows.some((row) => row.name === line.name && row.kind !== "job")).flatMap((line) => { const shift = cpuShift(line.points); return shift ? [[line.name, shift] as const] : []; })), [lines, rows]);
  const moved = rows.filter((row) => shifts.has(row.name) && !isPlatform(row)).map((row) => ({ row, shift: shifts.get(row.name)!, points: lines.find((line) => line.name === row.name)!.points }))
    .sort((a, b) => Math.abs(b.shift.after - b.shift.before) - Math.abs(a.shift.after - a.shift.before)).slice(0, 3);
  const busiest = Math.max(1e-9, ...rows.map(coreOf));
  const total = rows.reduce((sum, row) => sum + coreOf(row), 0);
  const leadTotal = lead.reduce((sum, row) => sum + coreOf(row), 0);
  const topFive = lead.slice(0, 5).reduce((sum, row) => sum + coreOf(row), 0);
  const platformCount = rows.length - apps.length;
  const jobs = rows.filter((row) => row.kind === "job").length;
  const top = new Set(lead.slice(0, 8).map((row) => row.name));
  const parts = [platformCount && apps.length ? `${apps.length - jobs} applications` : "", jobs ? `${jobs} scheduled ${jobs === 1 ? "job" : "jobs"}` : "", platformCount && apps.length ? `${platformCount} platform` : ""].filter(Boolean);
  return <>
    <div className="card-grid obs-stats">
      <Stat label="Profiled services" value={String(rows.length)} note={parts.length ? parts.join(" · ") : `${new Set(services.map((name) => namespaces[name]).filter(Boolean)).size} namespaces`} />
      <Stat label="CPU profiled" value={coresText(total)} note={platformCount && apps.length ? `${coresText(leadTotal)} in applications` : "average over the range"} />
      <Stat label={scope === "applications" ? "Busiest application" : "Busiest service"} value={lead[0] ? coresText(coreOf(lead[0])) : "-"} note={lead[0]?.name} />
      <Stat label="Top 5 share" value={leadTotal ? `${Math.round((topFive / leadTotal) * 100)}%` : "-"} note={`of ${scope === "applications" ? "application" : "all profiled"} CPU`} />
    </div>
    {moved.length > 0 && <Shifts rows={moved} onCompare={onCompare} />}
    <TimeChart title={scope === "applications" ? "CPU by application" : "CPU by service"} hint="the 8 busiest" series={lines.filter((line) => top.has(line.name))} rangeKey={rangeKey} format={coresText} />
    <div className="table-wrap ui-analytics-table-shell obs-phone-cards-wrap"><table className="ui-analytics-table obs-table obs-phone-cards">
    <thead><tr><th>Service</th><th>Namespace</th><th>Change of level</th><th className="num">Average CPU</th><th aria-hidden="true" /></tr></thead>
    <tbody>{rows.map((row) => <tr key={row.name} className="obs-row-open" onClick={() => onOpen(row.open)} title={row.members.length > 1 ? `${row.members.length} runs in this range; opens the latest, ${row.open}` : undefined}>
      <td><button type="button" className="obs-link">{row.name}</button>{isPlatform(row) && <span className="obs-chip">platform</span>}{row.kind === "job" && <span className="obs-chip">{row.members.length > 1 ? `job · ${row.members.length} runs` : "job"}</span>}</td>
      <td data-label="Namespace">{namespaces[row.open] ?? namespaces[row.name] ?? "-"}</td><td data-label="Change of level">{shifts.has(row.name) ? <span className={shifts.get(row.name)!.after > shifts.get(row.name)!.before ? "is-bad" : "is-good"}>{shiftTimes(shifts.get(row.name)!)} since {whenOf(shifts.get(row.name)!)}</span> : <span className="muted">Steady</span>}</td><td className="num" data-label="Average CPU">{coresText(coreOf(row))}</td>
      <td className="obs-row-bar obs-phone-cards-wide"><span className="obs-toplist-bar"><span style={{ width: `${(coreOf(row) / busiest) * 100}%` }} /></span></td></tr>)}</tbody>
  </table></div>
  </>;
}

export function ProfilingTab({ api, workspace, range, tick }: TabProps) {
  const { data, error } = usePageData<ObsProfiling>(() => api.profiling(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  const [state, set] = useUrlFilter<ProfileState>("profiling", {});
  const cores = useMemo(() => {
    const out = new Map<string, number>();
    for (const line of data?.cpu ?? []) out.set(line.name, line.points.length ? line.points.reduce((sum, p) => sum + p.v, 0) / line.points.length : 0);
    return out;
  }, [data]);
  const parts = queryParts(state.q ?? "");
  // Nothing is opened on the reader's behalf: the busiest service is often an agent, not what they came for.
  const service = parts.service && data?.services.includes(parts.service) ? parts.service : "";
  const filter = useMemo(() => ({ pod: parts.pod, node: parts.node }), [parts.pod, parts.node]);
  const picks = usePageData<ObsProfile | null>(() => (service ? api.profile(workspace.cluster, workspace.project, range, service) : Promise.resolve(null)), [api, workspace.cluster, workspace.project, range, service]);
  const { insights, loading } = useInsights(api, workspace, range, service, filter);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={6} />;
  if (!data.services.length) return <EmptyState kind="not-collected" what="CPU profiles come from the agent or from the profiling SDK in an application." />;
  const types = data.types?.length ? data.types : [{ key: "cpu", label: "CPU", unit: "nanoseconds" as const }];
  const tab = state.tab ?? (service ? "explorer" : "overview");
  const query = state.q ?? "";
  const facets = { service: [...data.services].sort((a, b) => (cores.get(b) ?? 0) - (cores.get(a) ?? 0)), pod: picks.data?.pods ?? [], node: picks.data?.hosts ?? [] };
  const seconds = picks.data?.seconds ?? 3600;
  const go = (next: ProfileState) => set(next);
  return <div className="obs-page">
    <Tabs value={tab} onChange={(next) => go({ ...state, tab: next })} label="Profiles" tabs={[["overview", "Overview"], ["explorer", "Explorer"], ["comparison", "Comparison"], ["insights", "Insights", insights.length || undefined]]} />
    {tab !== "overview" && tab !== "comparison" && <div className="obs-profile-top">
      <QueryBar value={query} onSubmit={(q) => go({ ...state, q: formatQuery(parseQuery(q)) || undefined })} facets={facets} placeholder="service:orders pod:orders-1 node:worker-1" />
      <select aria-label="Compare to" value="" onChange={(event) => event.target.value && go({ ...state, tab: "comparison", a: event.target.value, aq: query, bq: query })}>
        <option value="">Compare to…</option>
        {Object.entries(PERIODS).map(([key, p]) => <option key={key} value={key}>{p.label}</option>)}
      </select>
    </div>}
    {tab === "overview" && <Overview services={data.services} namespaces={data.namespaces ?? {}} kinds={data.kinds ?? {}} cpu={data.cpu ?? []} rangeKey={data.range} onOpen={(name) => go({ ...state, tab: "explorer", q: `service:${name}` })} onCompare={(name, shift) => go({ tab: "comparison", q: `service:${name}`, a: "cut", cut: `${shift.start}-${shift.at}-${shift.end}` })} />}
    {tab !== "overview" && !service && <div className="card obs-empty">
      <p>{parts.service ? `No profiles from ${parts.service} in this range. ` : ""}Choose a service to profile.</p>
      <button type="button" className="btn btn-secondary" onClick={() => go({ ...state, tab: "overview" })}>See all services</button>
    </div>}
    {tab === "explorer" && service && <Explorer api={api} workspace={workspace} range={range} service={service} filter={filter} types={types} state={state} set={go} insights={insights} />}
    {tab === "comparison" && service && <Comparison api={api} workspace={workspace} range={range} base={query} facets={facets} types={types} state={state} set={go} generatedAt={data.generated_at} seconds={seconds} />}
    {tab === "insights" && service && <Insights insights={insights} service={service} loading={loading} />}
  </div>;
}
