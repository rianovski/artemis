import { useMemo, type ReactNode } from "react";
import { Bar, BarChart, CartesianGrid, Legend, ResponsiveContainer, Tooltip, XAxis, YAxis } from "recharts";
import type { ObservabilityApi, ObsMobileCounts, ObsMobileIssues, ObsMobileResource, ObsMobileSummary, ObsMobileVital, ObsMobileVitalDetail, ObsMobileVitalRow, ObsWorkspace } from "../api/observability.ts";
import { MOBILE_ISSUE_KINDS, mobileIssueBadges, mobileIssueTitle } from "../domain/observabilityMobileIssues.ts";
import { VITAL_RATINGS, crashFreeSeries, deploymentRows, formatVital, ratePoints, recentCrashes, stackRows, vitalBandText, vitalState } from "../domain/observabilityMobileVitals.ts";
import { assignColors, spansDays } from "../domain/observabilityQuery.ts";
import { countDelta } from "../domain/observabilityMobileFilter.ts";
import type { Delta } from "../domain/observabilityCompare.ts";
import { Skeleton } from "../components/Skeleton.tsx";
import { EmptyState, LoadError, SERIES_COLORS, Sparkline, TimeChart, bytes, ms, usePageData, METRIC_HUES, metricHue, type ChartThreshold } from "./observabilityShared.tsx";
import { Badge, SidePanel } from "./observabilityKit.tsx";
import { Spark } from "./ObservabilityApm.tsx";

// Mobile phase M2: the Summary, Datadog's mobile RUM summary page — crash and
// error over time, the vitals against their bands, traffic per version,
// deployments, the calls that fail or are slow, the newest crashes. Phase M5:
// a vital opens its panel, per screen and version, with the sessions that had
// its poor events (each opens with its replay).

const count = (value: number) => value.toLocaleString("en-GB");
const percent = (value: number | null | undefined) => value === null || value === undefined ? "-" : `${(value * 100).toFixed(value === 1 ? 0 : 1)}%`;
const clock = (iso: string) => new Date(iso).toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" });

const FAILURE_NAMES = { crash: "Crashes", anr: "ANRs", error: "Errors" } as const;

export const SUMMARY_SECTIONS = [
  ["crash", "Crash & Error"], ["performance", "Performance"], ["traffic", "Traffic"], ["deployments", "Deployments"], ["resources", "Resources"], ["crashes", "Recent crashes"],
] as const;

function Section({ id, title, note, children }: { id?: string; title: string; note?: string; children: ReactNode }) {
  return <div className="obs-section" id={id}><div className="ui-analytics-section-heading"><div><h3>{title}</h3>{note && <p className="muted">{note}</p>}</div></div>{children}</div>;
}

function Table({ head, children }: { head: ReactNode; children: ReactNode }) {
  return <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table"><thead><tr>{head}</tr></thead><tbody>{children}</tbody></table></div>;
}

function DeltaChip({ delta }: { delta: Delta | null }) {
  if (!delta) return null;
  return <small className={`obs-delta is-${delta.tone}`}>{delta.arrow} {delta.text}</small>;
}

/** The vital's line wears its rating; the bands are drawn as the lines it is judged against. */
const RATING_LINE = { ok: "var(--blue-500)", warn: "var(--amber-500)", bad: "var(--red-500)" } as const;
function vitalThresholds(v: ObsMobileVital): ChartThreshold[] {
  const out: ChartThreshold[] = [];
  if (v.good !== undefined) out.push({ value: v.good, label: `good ≤ ${formatVital(v.good, v.unit)}`, tone: "ok" });
  if (v.poor !== undefined) out.push({ value: v.poor, label: `poor ≥ ${formatVital(v.poor, v.unit)}`, tone: "bad" });
  return out;
}

/** One vital as a card; the button opens its panel (M5). */
function VitalTile({ vital, onOpen }: { vital: ObsMobileVital; onOpen: () => void }) {
  const state = vitalState(vital.rating);
  return <article className={`card obs-stat obs-vital is-hue-${metricHue(vital.label)}${state ? ` is-${state}` : ""}${vital.points.length > 1 ? " has-trend" : ""}`}>
    <small>{vital.label}</small>
    <h3>{formatVital(vital.value, vital.unit)}</h3>
    <DeltaChip delta={countDelta(vital.value, vital.previous, "higher")} />
    <small className="muted">{vital.rating ? `${VITAL_RATINGS[vital.rating]} · ` : ""}{vitalBandText(vital) || vital.about}</small>
    <button type="button" className="obs-link obs-vital-open" onClick={onOpen} aria-label={`Investigate ${vital.label}`}>Investigate</button>
    {vital.points.length > 1 && <span className="obs-stat-trend"><Sparkline points={vital.points} color={state === "bad" ? "var(--red-500)" : state === "warn" ? "var(--amber-500)" : METRIC_HUES[metricHue(vital.label)]} /></span>}
  </article>;
}

/** Screen views per version, stacked per step of the range. */
function TrafficChart({ series, range }: { series: Record<string, Array<{ t: number; v: number }>>; range: string }) {
  const { keys, rows } = useMemo(() => stackRows(series), [series]);
  const colors = useMemo(() => assignColors(keys, SERIES_COLORS), [keys]);
  const long = spansDays(range);
  const label = (t: number) => {
    const date = new Date(t * 1000);
    const time = date.toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" });
    return long ? `${date.toLocaleDateString("en-GB", { day: "2-digit", month: "short" })} ${time}` : time;
  };
  return <article className="card obs-chart">
    <div className="obs-chart-heading"><h3>Screen views by version</h3><small className="muted">per step of the range</small></div>
    {!rows.length ? <EmptyState kind="no-data" /> : <ResponsiveContainer width="100%" height={180}>
      <BarChart data={rows} margin={{ top: 4, right: 8, left: 0, bottom: 0 }}>
        <CartesianGrid strokeDasharray="3 3" vertical={false} stroke="color-mix(in srgb, var(--blue-600) 13%, transparent)" />
        <XAxis dataKey="t" tickFormatter={label} axisLine={false} tickLine={false} tick={{ fill: "var(--text-muted)", fontSize: 11 }} minTickGap={36} />
        <YAxis width={36} allowDecimals={false} domain={[0, (max: number) => Math.max(1, max)]} axisLine={false} tickLine={false} tick={{ fill: "var(--text-muted)", fontSize: 11 }} />
        <Tooltip labelFormatter={(value) => label(Number(value))} />
        <Legend wrapperStyle={{ fontSize: 11 }} />
        {keys.map((key) => <Bar key={key} dataKey={key} stackId="version" fill={key === "Other" ? "var(--neutral-400)" : colors.get(key)} isAnimationActive={false} />)}
      </BarChart>
    </ResponsiveContainer>}
  </article>;
}

function ResourceName({ r }: { r: ObsMobileResource }) {
  return <><code className="obs-break">{r.name}</code><small className="muted obs-block">{r.type === "http" ? "HTTP" : `GraphQL ${r.type === "graphql" ? "" : r.type}`.trim()}</small></>;
}

function PointsChip({ points }: { points: number | null }) {
  if (points === null || Math.abs(points) < .1) return null;
  return <small className={`obs-delta is-${points > 0 ? "worse" : "better"}`}>{points > 0 ? "▲" : "▼"} {Math.abs(points)} pts</small>;
}

type SummaryProps = {
  summary: { data: ObsMobileSummary | null; error: string }; counts: ObsMobileCounts | null; issues: ObsMobileIssues | null; range: string;
  attention: ReactNode; onVital: (key: string) => void; onIssue: (id: string) => void; onVersion: (version: string) => void; onIssues: () => void;
};

export function MobileSummary({ summary, counts, issues, range, attention, onVital, onIssue, onVersion, onIssues }: SummaryProps) {
  const s = summary.data;
  const crashFree = useMemo(() => counts ? crashFreeSeries(counts.series.sessions, counts.series.crashed_sessions) : [], [counts]);
  const failures = useMemo(() => {
    const events = counts?.series.events ?? {};
    return (["crash", "anr", "error"] as const).filter((k) => events[k]?.length).map((k) => ({ name: FAILURE_NAMES[k], points: events[k] }));
  }, [counts]);
  const deployments = useMemo(() => s ? deploymentRows(s.versions, counts?.versions ?? [], issues?.issues ?? []) : [], [s, counts, issues]);
  const recent = useMemo(() => recentCrashes(issues?.issues ?? []), [issues]);
  const jump = (id: string) => document.getElementById(`mobile-summary-${id}`)?.scrollIntoView({ behavior: "smooth", block: "start" });
  // "On this page" sits beside the sections on wide screens only (DESIGN.md › Where things go):
  // below 1280px it would push the first answer down, and the page scrolls fine without it.
  return <div className="obs-msum">
    <nav className="obs-onpage" aria-label="On this page">
      <small>On this page</small>
      {SUMMARY_SECTIONS.map(([id, label]) => <button key={id} type="button" onClick={() => jump(id)}>{label}</button>)}
    </nav>
    <div className="obs-msum-main">
    {attention}
    <Section id="mobile-summary-crash" title="Crash & Error" note="Crash-free sessions per version (the five with most sessions), and failures per step.">
      {crashFree.length || failures.length ? <div className="obs-chart-grid">
        <TimeChart title="Crash-free sessions" hint="by version, axis zoomed in" zoom series={crashFree} rangeKey={range} format={(v) => `${v.toFixed(v >= 99.95 ? 0 : 1)}%`} />
        <TimeChart title="Crashes, ANRs and errors" hint="per step" series={failures} rangeKey={range} format={(v) => Number.isInteger(v) ? count(v) : v.toFixed(1)} />
      </div> : counts ? <EmptyState kind="no-data" /> : <Skeleton lines={3} />}
    </Section>
    <Section id="mobile-summary-performance" title="Performance" note="Each vital at its 75th percentile (or share) over the range, against bands from Google Play's Android vitals where it has one. Investigate shows it per screen and version, and the sessions that had it.">
      {summary.error ? <LoadError message={summary.error} /> : !s ? <Skeleton lines={4} /> : <div className="card-grid obs-stats obs-vitals">
        {s.vitals.map((v) => <VitalTile key={v.key} vital={v} onOpen={() => onVital(v.key)} />)}
      </div>}
      {s?.distinct_capped && <p className="muted">Some session counts were too many to count and are left out.</p>}
    </Section>
    <Section id="mobile-summary-traffic" title="Traffic" note="How much each version is used.">
      {!s ? <Skeleton lines={3} /> : <TrafficChart series={s.screen_views} range={range} />}
    </Section>
    <Section id="mobile-summary-deployments" title="Deployments" note="Newest version first. New issues were first seen in that version (not only since events were kept); people are those the sessions name.">
      {!s ? <Skeleton lines={3} /> : !deployments.length ? <p className="muted obs-empty">No versions in this range.</p> : <Table head={<><th>Version</th><th className="num">Views</th><th className="num">Sessions</th><th className="num">Crash-free</th><th className="num" title="75th percentile">Cold start / drawn</th><th className="num">New issues</th></>}>
        {deployments.map((d) => <tr key={d.version} className={`obs-event-row is-${d.crashFree !== null && d.crashFree < .95 ? "bad" : d.newIssues ? "warn" : "ok"}`}>
          <td><button type="button" className="obs-link" onClick={() => onVersion(d.version)}><strong>{d.version || "unknown"}</strong></button></td>
          <td className="num">{count(d.screenViews)}</td><td className="num">{d.sessions === null ? "-" : count(d.sessions)}</td><td className="num">{percent(d.crashFree)}</td>
          <td className="num">{ms(d.coldStart)}<span className="muted"> / {ms(d.ttfd)}</span></td>
          <td className="num">{d.newIssues ? <button type="button" className="obs-link" onClick={onIssues}>{count(d.newIssues)}</button> : "0"}{d.peopleHit ? <small className="muted obs-block">{count(d.peopleHit)} {d.peopleHit === 1 ? "person" : "people"} hit</small> : null}</td>
        </tr>)}
      </Table>}
    </Section>
    <Section id="mobile-summary-resources" title="Resources" note="Calls by HTTP route or GraphQL operation. Failed is HTTP 4xx/5xx, no answer at all (DNS, timeout, offline), or a GraphQL error answered with HTTP 200; the change is against the period before.">
      {!s ? <Skeleton lines={3} /> : <div className="obs-mobile-breakdowns">
        <div><h4>Failing</h4>{!s.failing.length ? <p className="muted obs-empty">No failed calls.</p> : <Table head={<><th>Call</th><th className="num">Failed</th><th className="num">Error rate</th><th className="num">Sessions</th></>}>
          {s.failing.map((r) => <tr key={`${r.type}/${r.name}`}><td><ResourceName r={r} /></td><td className="num">{count(r.failed)}<small className="muted obs-block">of {count(r.calls)}</small></td>
            <td className="num">{percent(r.error_rate)} <PointsChip points={ratePoints(r.error_rate, r.prev_error_rate)} /></td><td className="num">{r.sessions === null ? "-" : count(r.sessions)}</td></tr>)}
        </Table>}</div>
        <div><h4>Slowest</h4>{!s.slowest.length ? <p className="muted obs-empty">No call was made 5 times or more.</p> : <Table head={<><th>Call</th><th className="num">Average</th><th className="num">Size</th><th className="num">Calls</th></>}>
          {s.slowest.map((r) => <tr key={`${r.type}/${r.name}`}><td><ResourceName r={r} /></td><td className="num">{ms(r.avg_ms)} <DeltaChip delta={countDelta(r.avg_ms, r.prev_avg_ms, "higher")} /></td>
            <td className="num">{r.avg_bytes === null ? "-" : bytes(r.avg_bytes)}</td><td className="num">{count(r.calls)}</td></tr>)}
        </Table>}</div>
      </div>}
    </Section>
    <Section id="mobile-summary-crashes" title="Recent crashes" note="The newest crashes and ANRs that are open.">
      {!issues ? <Skeleton lines={3} /> : !recent.length ? <p className="muted obs-empty">No open crash or ANR in this range.</p> : <ul className="obs-mobile-recent">
        {recent.map((i) => <li key={i.id}>
          <div><button type="button" className="obs-link" onClick={() => onIssue(i.id)}><strong>{mobileIssueTitle(i)}</strong></button>
            <small className="muted obs-block">{MOBILE_ISSUE_KINDS[i.kind]} · {i.app} · {i.latest_version || "?"} · last {clock(i.last_seen)}</small>
            {i.message && <small className="obs-block obs-break">{i.message}</small>}
            <span className="obs-chip-row">{mobileIssueBadges(i).map((b) => <Badge key={b.text} tone={b.tone}>{b.text}</Badge>)}</span></div>
          <span className="obs-wide-col"><Spark points={i.points} /></span>
          <span className="num">{count(i.count)}<small className="muted obs-block">{count(i.sessions)} sessions</small></span>
        </li>)}
      </ul>}
    </Section>
    </div>
  </div>;
}

function VitalRows({ rows, vital, label, onPick }: { rows: ObsMobileVitalRow[]; vital: ObsMobileVital; label: string; onPick?: (name: string) => void }) {
  const banded = vital.poor !== undefined;
  if (!rows.length) return <p className="muted obs-empty">Nothing measured.</p>;
  return <Table head={<><th>{label}</th><th className="num">{vital.unit === "percent" || vital.unit === "s_per_hour" ? "Value" : "p75"}</th><th className="num">Events</th>{banded && <th className="num">Poor</th>}</>}>
    {rows.map((r) => { const state = vitalState(r.rating); return <tr key={r.name} className={`obs-event-row is-${state ?? "ok"}`}>
      <td className="obs-break">{onPick ? <button type="button" className="obs-link" onClick={() => onPick(r.name)}>{r.name}</button> : r.name}</td>
      <td className="num">{formatVital(r.value, vital.unit)} <DeltaChip delta={countDelta(r.value, r.previous, "higher")} /></td>
      <td className="num">{count(r.events)}</td>
      {banded && <td className="num">{count(r.poor)}{r.poor_share !== null && <small className="muted obs-block">{percent(r.poor_share)}</small>}</td>}
    </tr>; })}
  </Table>;
}

/** Phase M5: one vital, investigated. */
export function MobileVitalPanel({ api, workspace, range, tick, app, search, vital, onClose, onSession, onPick }: {
  api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number; app: string; search: string; vital: string;
  onClose: () => void; onSession: (id: string, app: string) => void; onPick: (key: string, value: string) => void;
}) {
  const { data, error } = usePageData<ObsMobileVitalDetail>(() => api.mobileVital(workspace.cluster, workspace.project, range, vital, app || undefined, search), [api, workspace.cluster, workspace.project, range, tick, app, search, vital]);
  const v = data?.vital;
  const state = v ? vitalState(v.rating) : undefined;
  return <SidePanel label="Mobile vital" onClose={onClose} header={<div><small className="muted">Mobile vital</small><h3 className="obs-panel-title">{v?.label ?? "Vital"}</h3></div>}>
    {error ? <LoadError message={error} /> : !data || !v ? <Skeleton lines={6} /> : <div className="obs-page">
      <p className="muted">{v.about}{v.poor_event ? ` A poor event is ${v.poor_event}.` : ""}</p>
      <div className="card-grid obs-stats">
        <article className={`card obs-stat${state ? ` is-${state}` : ""}`}><small>Over the range</small><h3>{formatVital(v.value, v.unit)}</h3><DeltaChip delta={countDelta(v.value, v.previous, "higher")} /><small className="muted">{v.rating ? VITAL_RATINGS[v.rating] : "No band"}{vitalBandText(v) ? ` · ${vitalBandText(v)}` : ""}</small></article>
        {v.poor !== undefined && <article className={`card obs-stat${data.poor ? " is-warn" : ""}`}><small>Poor events</small><h3>{count(data.poor)}</h3><small className="muted">{data.poor_share === null ? `of ${count(data.events)}` : `${percent(data.poor_share)} of ${count(data.events)}`}</small></article>}
      </div>
      <TimeChart title={v.label} hint="over the range" series={[{ name: v.label, points: v.points }]} rangeKey={range} format={(x) => formatVital(x, v.unit)}
        colorOf={() => RATING_LINE[state ?? "ok"]} thresholds={vitalThresholds(v)} />
      <Section title="By screen" note="Worst first: most poor events, then most events. Click a screen to filter the page to it.">
        <VitalRows rows={data.screens} vital={v} label="Screen" onPick={(name) => onPick("screen", name)} />
      </Section>
      <Section title="By version">
        <VitalRows rows={data.versions} vital={v} label="Version" onPick={(name) => onPick("version", name)} />
      </Section>
      {v.poor !== undefined && <Section title="Sessions with poor events" note="Newest first; open one to watch its replay where the app records one.">
        {!data.poor_sessions.length ? <p className="muted obs-empty">No poor events in this range.</p> : <Table head={<><th>Session</th><th>Version</th><th>Screen</th><th>Device</th><th className="num">Worst</th><th className="num">Poor</th><th>Last</th></>}>
          {data.poor_sessions.map((p) => <tr key={`${p.app}/${p.session}`}>
            <td><button type="button" className="obs-link obs-mono" onClick={() => onSession(p.session, p.app)}>{p.session.slice(0, 10)}</button></td>
            <td>{p.version || "-"}</td><td className="obs-break">{p.screen || "-"}</td><td className="obs-break">{p.device || "-"}</td>
            <td className="num">{v.unit === "ms" ? ms(p.worst) : p.worst ? count(p.worst) : "-"}</td><td className="num">{count(p.count)}</td><td className="obs-nowrap">{clock(p.last)}</td>
          </tr>)}
        </Table>}
      </Section>}
    </div>}
  </SidePanel>;
}
