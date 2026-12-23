import { useMemo } from "react";
import { Area, AreaChart, CartesianGrid, ResponsiveContainer, Tooltip, XAxis, YAxis } from "recharts";
import { Icon } from "../components/Icon.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObsFinding, ObsServiceInsights } from "../api/observability.ts";
import { findingActions, type FindingAction } from "../domain/observabilityInsights.ts";
import { spansDays } from "../domain/observabilityQuery.ts";
import { UNNAMED_OPERATION_HINT, isUnnamedOperation, operationLabel } from "../domain/observabilityOperations.ts";
import { CoverageChip, rps } from "./observabilityShared.tsx";
import { useObsNav } from "./observabilityEntity.tsx";

// Phase 15.1: the top of the service page. What needs attention (built in
// core-api from deterministic rules), the HTTP status classes and the
// endpoints answering 4xx/5xx most.

const SOURCE_LABELS: Record<string, string> = {
  endpoints: "endpoints and dependencies", error_rate: "error rate", objective: "objective", errors: "new errors", pods: "pods", versions: "versions",
  status_codes: "status codes", apdex: "Apdex",
};

export interface InsightActions {
  onEndpoint: (name: string) => void;
  onTrace: (id: string) => void;
  onOpen: (service: string) => void;
  onTab: (tab: "dependencies" | "deployments" | "errors" | "summary") => void;
}

function useAct(actions: InsightActions) {
  const nav = useObsNav();
  return (a: FindingAction) => {
    switch (a.kind) {
      case "endpoint": actions.onEndpoint(a.name); break;
      case "trace": actions.onTrace(a.id); break;
      case "dependency": actions.onOpen(a.name); break;
      case "tab": actions.onTab(a.tab); break;
      case "pod": nav?.open({ kind: "pod", namespace: a.namespace, name: a.name }); break;
      case "issue": if (nav?.view) nav.view("errors", { issue: a.id }); else actions.onTab("errors"); break;
    }
  };
}

const SEVERITY_LABEL: Record<ObsFinding["severity"], string> = { critical: "Critical", warning: "Warning", info: "Note" };

function FindingItem({ finding, act }: { finding: ObsFinding; act: (a: FindingAction) => void }) {
  const actions = findingActions(finding);
  return <li className={`obs-attention-item is-${finding.severity}`}>
    <span className="obs-attention-mark" aria-hidden="true"><Icon name={finding.severity === "info" ? "clock" : "alert"} /></span>
    <div className="obs-attention-body">
      <div className="obs-attention-head"><span className={`obs-chip ${finding.severity === "critical" ? "is-bad" : finding.severity === "warning" ? "is-warn" : ""}`}>{SEVERITY_LABEL[finding.severity]}</span><strong>{finding.title}</strong></div>
      <p className="muted">{finding.detail}</p>
      {finding.evidence && <p className="obs-attention-evidence">{finding.evidence}</p>}
    </div>
    {actions.length > 0 && <div className="obs-attention-actions">{actions.map((a) => <button key={`${a.kind}:${a.label}`} type="button" className="btn btn-secondary" onClick={() => act(a)}>{a.label}</button>)}</div>}
  </li>;
}

/** "What needs attention": the findings, or a calm line saying what was checked. */
export function AttentionCard({ insights, error, actions }: { insights: ObsServiceInsights | null; error: string; actions: InsightActions }) {
  const act = useAct(actions);
  if (error) return <section className="card obs-attention" aria-label="What needs attention"><h3>What needs attention</h3><p className="muted obs-empty">This could not be read right now. It tries again at the next refresh.</p></section>;
  if (!insights) return <section className="card obs-attention" aria-label="What needs attention"><h3>What needs attention</h3><Skeleton lines={3} /></section>;
  const missing = insights.unavailable.map((id) => SOURCE_LABELS[id] ?? id);
  const pending = insights.pending ?? [];
  return <section className="card obs-attention" aria-label="What needs attention">
    <div className="obs-attention-title"><h3>What needs attention</h3>{insights.findings.length > 0 && <span className="obs-tab-count">{insights.findings.length}</span>}</div>
    {insights.findings.length ? <ul className="obs-attention-list">{insights.findings.map((f) => <FindingItem key={f.id} finding={f} act={act} />)}</ul>
      : pending.length ? <Skeleton lines={3} />
      : <div className="obs-attention-calm"><span className="obs-all-clear-mark" aria-hidden="true"><Icon name="check" /></span>
        <div><strong>Nothing needs attention in this range</strong>
          <small className="muted">{insights.checked.length ? `Checked ${insights.checked.join(", ")}.` : "Nothing could be checked."}</small></div></div>}
    {pending.length > 0 && <small className="muted obs-attention-missing" role="status">Still checking {pending.join(", ")}…</small>}
    {missing.length > 0 && <small className="muted obs-attention-missing">Could not be read: {missing.join(", ")}. The rest is shown.</small>}
  </section>;
}

// Success, neutral, warning and danger: the tokens' state colours.
const CLASS_COLORS: Record<string, string> = { "2xx": "var(--green-500)", "3xx": "var(--neutral-500)", "4xx": "var(--amber-500)", "5xx": "var(--red-500)" };

/** Requests per second by HTTP status class, stacked, with the endpoints answering 4xx/5xx most. */
export function StatusCodesSection({ insights, rangeKey, onEndpoint }: { insights: ObsServiceInsights | null; rangeKey: string; onEndpoint: (name: string) => void }) {
  const codes = insights?.status_codes ?? null;
  const rows = useMemo(() => {
    const byTime = new Map<number, Record<string, number>>();
    for (const line of codes?.series ?? []) for (const p of line.points) byTime.set(p.t, { ...(byTime.get(p.t) ?? { t: p.t }), t: p.t, [line.name]: p.v });
    return [...byTime.values()].sort((a, b) => a.t - b.t);
  }, [codes]);
  if (!insights) return null;
  if (!codes && insights.pending?.includes("status codes")) return <section className="obs-section"><div className="obs-section-head"><h3>Status codes</h3></div><Skeleton lines={4} /></section>;
  if (!codes) return <section className="obs-section"><div className="obs-section-head"><h3>Status codes</h3></div><p className="muted obs-empty">Status codes cannot be read right now.</p></section>;
  const names = codes.series.map((s) => s.name);
  const long = spansDays(rangeKey) && !codes.capped;
  const label = (t: number) => { const d = new Date(t * 1000); const time = d.toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" }); return long ? `${d.toLocaleDateString("en-GB", { day: "2-digit", month: "short" })} ${time}` : time; };
  return <section className="obs-section obs-status-codes">
    <div className="obs-section-head"><h3>Status codes</h3>{codes.capped && <span className="obs-chip">Newest 7 days</span>}<CoverageChip coveredFrom={codes.covered_from} /><small className="muted obs-section-note">requests per second by HTTP status class</small></div>
    <div className="obs-columns is-wide-first">
      <article className="card obs-chart">
        {!rows.length ? <p className="muted obs-empty">No HTTP requests with a status code in this range.</p> : <>
          <ResponsiveContainer width="100%" height={200}>
            <AreaChart data={rows} margin={{ top: 6, right: 12, left: 0, bottom: 0 }}>
              <CartesianGrid strokeDasharray="3 3" stroke="color-mix(in srgb, var(--blue-600) 13%, transparent)" />
              <XAxis dataKey="t" type="number" domain={["dataMin", "dataMax"]} scale="time" tickFormatter={label} tick={{ fill: "var(--text-muted)", fontSize: 11 }} axisLine={false} tickLine={false} />
              <YAxis width={44} tickFormatter={(v: number) => rps(v)} tick={{ fill: "var(--text-muted)", fontSize: 11 }} axisLine={false} tickLine={false} />
              <Tooltip labelFormatter={(t) => label(Number(t))} formatter={(v, n) => [`${rps(Number(v))}/s`, String(n)]} />
              {names.map((name) => <Area key={name} type="monotone" dataKey={name} stackId="status" stroke={CLASS_COLORS[name]} fill={CLASS_COLORS[name]} fillOpacity={0.55} isAnimationActive={false} />)}
            </AreaChart>
          </ResponsiveContainer>
          <ul className="obs-status-legend">{names.map((name) => <li key={name}><span style={{ background: CLASS_COLORS[name] }} aria-hidden="true" />{name}</li>)}</ul>
        </>}
      </article>
      <div>
        {!insights.top_status_endpoints.length ? <p className="muted obs-empty">No operation answered 4xx or 5xx.</p> : <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
          <thead><tr><th>Resource</th><th>Status</th><th className="num">Requests/s</th></tr></thead>
          <tbody>{insights.top_status_endpoints.map((e) => <tr key={`${e.endpoint}|${e.code}`}>
            <td><button type="button" className="obs-link" onClick={() => onEndpoint(e.endpoint)}><code title={isUnnamedOperation(e.endpoint, e.display_name) ? UNNAMED_OPERATION_HINT : undefined}>{operationLabel(e.endpoint, e.display_name)}</code></button></td>
            <td><span className={`obs-chip ${e.class === "5xx" ? "is-bad" : "is-warn"}`}>{e.code}</span></td><td className="num">{rps(e.rps)}</td></tr>)}</tbody>
        </table></div>}
      </div>
    </div>
  </section>;
}
