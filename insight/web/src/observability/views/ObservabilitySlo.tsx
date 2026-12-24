import { useMemo, useState } from "react";
import { issueTitle } from "../domain/observabilityIssue.ts";
import { KIND_FILTERS, countByKind, filterByKind, type KindFilter } from "../domain/observabilityServiceKinds.ts";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObservabilityApi, ObsErrors, ObsSloRow, ObsSlos, ObsSloStatus, ObsWorkspace } from "../api/observability.ts";
import { SloBudgetChart } from "./ObservabilitySloBudget.tsx";
import { Segmented, SidePanel } from "./observabilityKit.tsx";
import { Stat, TimeChart, usePageData, LoadError } from "./observabilityShared.tsx";
import { EntityLink } from "./observabilityEntity.tsx";
import { useUrlFilter } from "./observabilityUrl.ts";

// Observability phase 13.4: SLOs that explain themselves. Each service has its
// own targets (leaders and administrators set them), the page says how every
// number is computed, and a service's panel shows where its bad requests come
// from and when its budget runs out at the current rate.

type Props = { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number };

const STATUS: Record<ObsSloStatus, { label: string; chip: string; meaning: string }> = {
  breached: { label: "Breached", chip: "is-bad", meaning: "A budget is spent: the objective is missed for this window." },
  burning: { label: "Burning fast", chip: "is-bad", meaning: "The last hour spends budget fast enough to page (14.4× even, or 6× over both 1 h and 6 h)." },
  warning: { label: "Low budget", chip: "is-warn", meaning: "Less than a quarter of a budget is left." },
  ok: { label: "Healthy", chip: "is-ok", meaning: "Within both objectives with budget to spare." },
  "no-data": { label: "No traffic", chip: "", meaning: "No server requests in the window, so nothing to measure." },
};

const STATUS_ORDER: ObsSloStatus[] = ["breached", "burning", "warning", "ok", "no-data"];
const STATUS_DOT: Record<ObsSloStatus, string> = { breached: "bad", burning: "bad", warning: "warn", ok: "ok", "no-data": "idle" };

const pct = (v: number | null, digits = 2) => (v === null ? "-" : `${(v * 100).toFixed(digits)}%`);
const count = (v: number | null) => (v === null ? "-" : Math.round(v).toLocaleString("en-GB"));
const hours = (h: number | null) => (h === null ? null : h < 1 ? `${Math.max(1, Math.round(h * 60))} min` : h < 48 ? `${h.toFixed(h < 10 ? 1 : 0)} h` : `${(h / 24).toFixed(1)} days`);
const thresholdText = (ms: number) => (ms >= 1000 ? `${ms / 1000} s` : `${ms} ms`);
const budgetClass = (v: number | null) => (v === null ? "" : v <= 0 ? " is-bad" : v < 0.25 ? " is-warn" : "");
const burnClass = (v: number | null) => (v === null ? "" : v >= 14.4 ? " is-bad" : v >= 6 ? " is-warn" : "");

function Budget({ value }: { value: number | null }) {
  if (value === null) return <>-</>;
  return <span className="obs-slo-budget"><span className={`obs-bar is-budget${budgetClass(value)}`} aria-hidden="true"><span style={{ width: `${Math.max(0, Math.min(1, value)) * 100}%` }} /></span>{value <= 0 ? "spent" : `${Math.round(value * 100)}%`}</span>;
}

export function SloTab({ api, workspace, range, tick }: Props) {
  const [reload, setReload] = useState(0);
  const [f, setF] = useUrlFilter<{ open?: string; kind?: KindFilter; st?: ObsSloStatus; q?: string }>("slos", {});
  const open = f.open ?? null;
  const setOpen = (service: string | null) => setF({ ...f, open: service ?? undefined });
  const kind: KindFilter = f.kind ?? "application";
  const setKind = (k: KindFilter) => setF({ ...f, kind: k === "application" ? undefined : k });
  const { data, error } = usePageData<ObsSlos>(() => api.slos(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick, reload]);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={6} />;
  // Applications first, as in the Software Catalog: a telemetry or workflow
  // engine's long calls are not the workspace's own objectives.
  const counts = countByKind(data.services);
  const mixed = counts.application > 0 && counts.application < data.services.length;
  const kindRows = mixed ? filterByKind(data.services, kind) : data.services;
  const needle = (f.q ?? "").trim().toLowerCase();
  // Worst first: what is spent or burning is what someone acts on.
  const rows = kindRows.filter((r) => (!f.st || r.status === f.st) && (!needle || r.service.toLowerCase().includes(needle)))
    .sort((a, b) => STATUS_ORDER.indexOf(a.status) - STATUS_ORDER.indexOf(b.status) || (a.availability_budget_left ?? 2) - (b.availability_budget_left ?? 2) || a.service.localeCompare(b.service));
  const shown = new Set(kindRows.map((r) => r.service));
  const by = (s: ObsSloStatus) => kindRows.filter((r) => r.status === s).length;
  const row = data.services.find((r) => r.service === open);
  // The objective is the same for most services: said once above the table, and a
  // column only when some service has its own.
  const defaults = data.services.find((r) => !r.target.custom)?.target ?? data.services[0]?.target ?? { availability_target: data.availability_target, latency_target: data.latency_target, latency_threshold_ms: data.latency_threshold_ms, window_days: 7 };
  const custom = data.services.some((r) => r.target.custom);
  const burn = data.burn.filter((line) => shown.has(line.name) && line.points.some((p) => p.v > 0));
  const burning = burn.length > 0;
  return <div className="obs-page">
    <div className="card-grid obs-stats">
      <Stat label="Services measured" value={String(kindRows.filter((r) => r.status !== "no-data").length)} title="Counted over each SLO's window (7 days unless set), not the page range, so it can list more services than the Service Directory." note={`in their SLO window · ${kindRows.filter((r) => r.target.custom).length} with their own targets`} />
      <Stat label="Breached" value={String(by("breached"))} note="a budget is spent" state={by("breached") ? "bad" : undefined} />
      <Stat label="Burning fast" value={String(by("burning"))} note="would page now" state={by("burning") ? "bad" : undefined} />
      <Stat label="Low budget" value={String(by("warning"))} note="under 25% left" state={by("warning") ? "warn" : undefined} />
    </div>
    {!data.services.length ? <><p className="muted obs-empty">No service answered a request in this workspace yet. SLOs are measured on server spans, which appear once the agent sees HTTP or gRPC requests (or an app sends OpenTelemetry spans).</p><HowItWorks data={data} /></> : <>
      <div className="obs-section">
        <div className="obs-table-toolbar">
          {mixed && <Segmented label="Kind of service" value={kind} onChange={setKind} options={KIND_FILTERS.filter((f) => counts[f.id] > 0).map((f) => [f.id, f.label, counts[f.id]] as const)} />}
          <p className="obs-slo-default">Default objective: <strong>{pct(defaults.availability_target, 1)} of requests succeed</strong> and <strong>{pct(defaults.latency_target, 0)} finish under {thresholdText(defaults.latency_threshold_ms)}</strong>, over {defaults.window_days} days.{custom ? " Services with their own target show it in the table." : ""}</p>
        </div>
        <div className="obs-filter-bar obs-host-filter">
          <input type="search" className="obs-filter" aria-label="Filter services" placeholder="Filter by service" value={f.q ?? ""} onChange={(e) => setF({ ...f, q: e.target.value || undefined })} />
          <div className="obs-state-pills" role="group" aria-label="SLO status">
            {STATUS_ORDER.filter((st) => by(st) || f.st === st).map((st) => { const on = f.st === st;
              return <button key={st} type="button" aria-pressed={on} title={STATUS[st].meaning} className={`obs-state-pill${on ? " is-on" : ""}`} onClick={() => setF({ ...f, st: on ? undefined : st })}><span className={`obs-health-dot is-${STATUS_DOT[st]}`} aria-hidden="true" />{STATUS[st].label}<span className="obs-state-count">{by(st)}</span></button>; })}
          </div>
          <span className="obs-k8s-count muted">{rows.length === kindRows.length ? `${rows.length} services` : `${rows.length} of ${kindRows.length} services`}</span>
        </div>
        <div className="table-wrap ui-analytics-table-shell obs-phone-cards-wrap"><table className="ui-analytics-table obs-table obs-k8s-pods obs-phone-cards" data-own-filter="">
          <thead><tr><th>Service</th><th>Status</th><th className="num">Burn 1h / 6h</th><th className="num" title="When a budget runs out at the 6-hour burn rate (the 1-hour rate when there is no 6-hour one)">Runs out in</th><th className="num">Availability</th><th className="num" title="Availability budget left in the window">Budget left</th><th className="num">Latency</th><th className="num" title="Latency budget left in the window">Budget left</th>{custom && <th>Own target</th>}<th><span className="sr-only">Details</span></th></tr></thead>
          <tbody>{!rows.length && <tr><td colSpan={custom ? 10 : 9} className="muted obs-empty">No service matches this filter.</td></tr>}{rows.map((r) => {
            // Which budget runs out first, named: a breached service can still have one left to lose.
            const out = ([[r.exhaust_hours, "availability"], [r.latency_exhaust_hours, "latency"]] as const).filter((x): x is readonly [number, "availability" | "latency"] => x[0] !== null).sort((a, b) => a[0] - b[0]);
            return <tr key={r.service} className={`obs-row-open obs-k8s-row is-${r.status === "breached" || r.status === "burning" ? "failed" : r.status === "warning" ? "pending" : "running"}`} onClick={() => setOpen(r.service)}>
              <td><EntityLink entity={{ kind: "service", name: r.service }} className="obs-service-tag" /></td>
              <td data-label="Status"><span className={`obs-chip ${STATUS[r.status].chip}`} title={STATUS[r.status].meaning}>{STATUS[r.status].label}</span></td>
              <td data-label="Burn 1h / 6h" className="num obs-nowrap"><span className={burnClass(r.burn_1h)}>{r.burn_1h === null ? "-" : r.burn_1h.toFixed(1)}</span> / <span className={burnClass(r.burn_6h)}>{r.burn_6h === null ? "-" : r.burn_6h.toFixed(1)}</span></td>
              <td data-label="Runs out in" className="num">{out.length ? <>{hours(out[0][0])}<small className="muted obs-block">{out[0][1]} budget</small></> : <RunsOutNone row={r} />}</td>
              <td data-label="Availability" className="num">{pct(r.availability_7d)}<small className="muted obs-block">{count(r.bad_requests)} of {count(r.requests)} failed</small></td>
              <td data-label="Availability budget" className={`num${budgetClass(r.availability_budget_left)}`}><Budget value={r.availability_budget_left} /></td>
              <td data-label="Latency" className="num">{pct(r.latency_7d)}</td>
              <td data-label="Latency budget" className={`num${budgetClass(r.latency_budget_left)}`}><Budget value={r.latency_budget_left} /></td>
              {custom && <td data-label="Own target">{r.target.custom ? <small className="obs-nowrap">{pct(r.target.availability_target, r.target.availability_target >= 0.999 ? 2 : 1)} · {pct(r.target.latency_target, 0)} &lt; {thresholdText(r.target.latency_threshold_ms)} · {r.target.window_days}d</small> : <span className="muted">default</span>}</td>}
              <td className="obs-phone-cards-action"><button type="button" className="btn btn-secondary obs-btn-sm" onClick={(e) => { e.stopPropagation(); setOpen(r.service); }}>Details</button></td>
            </tr>;
          })}</tbody>
        </table></div>
      </div>
      {burning ? <TimeChart title="Availability burn rate (1 hour window)" hint="1 = spending the budget exactly over the window" series={burn} rangeKey={data.range} format={(v) => `${v.toFixed(1)}×`} />
        : <p className="muted obs-slo-quiet">No service spent availability budget in this range, so there is no burn rate to draw.</p>}
      <HowItWorks data={data} />
    </>}
    {row && <SloPanel api={api} workspace={workspace} range={range} row={row} slos={data} onClose={() => setOpen(null)} onSaved={() => setReload((v) => v + 1)} />}
  </div>;
}

function HowItWorks({ data }: { data: ObsSlos }) {
  return <details className="obs-callout obs-howto">
    <summary><strong>How these SLOs work</strong> <span className="muted">what is measured, from where, and what the numbers mean</span></summary>
    <dl className="obs-kv">
      <dt>Requests counted</dt><dd>Every <strong>server span</strong> a service answers (HTTP or gRPC handled by it), from the span metrics the Artemis Sensor derives from traces. Calls a service makes to others are counted at the callee, not here.</dd>
      <dt>Availability</dt><dd>Share of requests whose server span did <strong>not end in an error</strong> (span status ERROR: a 5xx, an unhandled exception, or what the app marks as failed). <code>1 − errors ÷ requests</code> over the window.</dd>
      <dt>Latency</dt><dd>Share of requests that finished <strong>under the threshold</strong>, read from the duration histogram: <code>requests under T ÷ requests</code>. The threshold must be a bucket edge ({data.thresholds_ms.map(thresholdText).join(", ")}), because a histogram only knows how many fell under each edge.</dd>
      <dt>Window</dt><dd>A rolling window ({data.windows_days.join(", ")} days) ending now; the defaults are {pct(data.availability_target, 1)} availability and {pct(data.latency_target, 0)} under {data.latency_threshold_ms} ms over 7 days.</dd>
      <dt>Error budget</dt><dd>The bad requests the objective allows: <code>(1 − target) × requests</code>. At 99.5%, 10,000 requests may include 50 failures. "Budget" is the share of that still unspent; at 0 the objective is missed.</dd>
      <dt>Burn rate</dt><dd>How fast the budget is being spent compared with spending it evenly across the window: <code>bad ratio in the last hour ÷ (1 − target)</code>. 1 means the budget lasts exactly the window; 14.4 spends a 30-day budget in about 2 days.</dd>
      <dt>Status</dt><dd><strong>Burning fast</strong> uses the multi-window rule from Google's SRE workbook: 1 h burn ≥ 14.4, or both 1 h and 6 h ≥ 6, so a short spike does not page and a slow leak does. <strong>Runs out in</strong> is <code>budget left × window ÷ 1 h burn</code>.</dd>
      <dt>Targets</dt><dd>Leaders and administrators set a service's own objectives in its details; nothing about the data changes, only what it is compared with. Services without their own targets use the defaults.</dd>
    </dl>
  </details>;
}

function SloPanel({ api, workspace, range, row, slos, onClose, onSaved }: { api: ObservabilityApi; workspace: ObsWorkspace; range: string; row: ObsSloRow; slos: ObsSlos; onClose: () => void; onSaved: () => void }) {
  const errors = usePageData<ObsErrors>(() => api.errors(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range]);
  const issues = useMemo(() => (errors.data?.issues ?? []).filter((i) => i.service === row.service).sort((a, b) => b.count - a.count).slice(0, 6), [errors.data, row.service]);
  const t = row.target;
  const avail = row.exhaust_hours, slow = row.latency_exhaust_hours;
  const sentence = row.status === "no-data" ? `${row.service} answered no requests in the last ${t.window_days} days.`
    : row.status === "breached" ? `${row.service} missed its ${row.availability_budget_left !== null && row.availability_budget_left <= 0 ? "availability" : "latency"} objective for this ${t.window_days}-day window.`
    : avail !== null || slow !== null ? `At the last hour's rate, ${row.service}'s ${avail !== null && (slow === null || avail <= slow) ? "availability" : "latency"} budget runs out in ${hours(Math.min(...[avail, slow].filter((v): v is number => v !== null)))}.`
    : `${row.service} is within its objectives and is not spending budget right now.`;
  return <SidePanel label={`SLO ${row.service}`} onClose={onClose} header={<div><small className="muted">Service level objectives</small><h3 className="obs-panel-title">{row.service}</h3>
    <div className="obs-pod-badges"><span className={`obs-chip ${STATUS[row.status].chip}`}>{STATUS[row.status].label}</span>{t.custom ? <span className="obs-chip">own targets{t.updated_by ? ` · set by ${t.updated_by}` : ""}</span> : <span className="obs-chip">default targets</span>}</div></div>}>
    <div className="obs-page">
      <p className="obs-critical-summary">{sentence} <span className="muted">{STATUS[row.status].meaning}</span></p>
      <div className="obs-slo-cards">
        <section className="card obs-slo-card"><h4>Availability</h4>
          <p className="obs-slo-big">{pct(row.availability_7d)} <small className="muted">target {pct(t.availability_target, 2)}</small></p>
          <p>{count(row.bad_requests)} of {count(row.requests)} requests failed; the budget allows {count(row.allowed_bad)}.</p>
          <Budget value={row.availability_budget_left} />
          <p className="muted">Burn {row.burn_1h?.toFixed(1) ?? "-"}× (1 h), {row.burn_6h?.toFixed(1) ?? "-"}× (6 h){avail !== null ? ` · runs out in ${hours(avail)}` : ""}</p>
        </section>
        <section className="card obs-slo-card"><h4>Latency under {thresholdText(t.latency_threshold_ms)}</h4>
          <p className="obs-slo-big">{pct(row.latency_7d)} <small className="muted">target {pct(t.latency_target, 1)}</small></p>
          <p>{row.latency_7d === null || row.requests === null ? "-" : `${count(row.requests * (1 - row.latency_7d))} requests were slower than ${thresholdText(t.latency_threshold_ms)}; the budget allows ${count(row.requests * (1 - t.latency_target))}.`}</p>
          <Budget value={row.latency_budget_left} />
          <p className="muted">Burn {row.slow_burn_1h?.toFixed(1) ?? "-"}× (1 h), {row.slow_burn_6h?.toFixed(1) ?? "-"}× (6 h){slow !== null ? ` · runs out in ${hours(slow)}` : ""}</p>
        </section>
      </div>
      {row.status !== "no-data" && <SloBudgetChart api={api} workspace={workspace} row={row} />}
      <section className="obs-section"><h4>Where the failed requests come from</h4>
        {!errors.data ? <Skeleton lines={3} /> : !issues.length ? <p className="muted obs-empty">No error issues for {row.service} in the selected range{errors.data.capped ? " (Error Inbox reads the newest 7 days)" : ""}. Widen the range, or open the service's Errors tab.</p>
          : <ul className="obs-finding-list">{issues.map((i) => <li key={i.id} className="is-bad"><div className="obs-finding-head"><strong>{issueTitle(i)}</strong><code className="muted">{i.operation}</code><span className="obs-chip">{i.count.toLocaleString("en-GB")}×</span></div></li>)}</ul>}
        <p className="muted">Open <EntityLink entity={{ kind: "service", name: row.service }} /> for its endpoints, error issues and traces.</p>
      </section>
      {slos.can_edit && <TargetEditor api={api} workspace={workspace} row={row} slos={slos} onSaved={onSaved} />}
    </div>
  </SidePanel>;
}

function TargetEditor({ api, workspace, row, slos, onSaved }: { api: ObservabilityApi; workspace: ObsWorkspace; row: ObsSloRow; slos: ObsSlos; onSaved: () => void }) {
  const t = row.target;
  const [availability, setAvailability] = useState(String(+(t.availability_target * 100).toFixed(3)));
  const [latency, setLatency] = useState(String(+(t.latency_target * 100).toFixed(2)));
  const [threshold, setThreshold] = useState(t.latency_threshold_ms);
  const [window, setWindow] = useState(t.window_days);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<{ ok: boolean; text: string } | null>(null);
  const a = Number(availability) / 100, l = Number(latency) / 100;
  const valid = a >= 0.9 && a <= 0.99999 && l >= 0.5 && l <= 0.9999;
  const run = async (action: () => Promise<unknown>, done: string) => {
    setBusy(true); setMessage(null);
    try { await action(); setMessage({ ok: true, text: done }); onSaved(); } catch (e) { setMessage({ ok: false, text: e instanceof Error ? e.message : "Could not save" }); } finally { setBusy(false); }
  };
  return <section className="obs-section"><h4>Targets</h4>
    <p className="muted">Changes what {row.service} is compared with from now on; the measurements stay the same. {row.requests !== null && valid ? `With ${count(row.requests)} requests in the window, ${availability}% allows ${count(row.requests * (1 - a))} failures.` : ""}</p>
    <div className="obs-filter-bar obs-slo-form">
      <label><span>Availability %</span><input type="number" step="0.01" min={90} max={99.999} value={availability} onChange={(e) => setAvailability(e.target.value)} /></label>
      <label><span>Fast requests %</span><input type="number" step="0.5" min={50} max={99.99} value={latency} onChange={(e) => setLatency(e.target.value)} /></label>
      <label><span>Under</span><select value={threshold} onChange={(e) => setThreshold(Number(e.target.value))}>{slos.thresholds_ms.map((ms) => <option key={ms} value={ms}>{thresholdText(ms)}</option>)}</select></label>
      <label><span>Window</span><select value={window} onChange={(e) => setWindow(Number(e.target.value))}>{slos.windows_days.map((d) => <option key={d} value={d}>{d} day{d > 1 ? "s" : ""}</option>)}</select></label>
      <button type="button" className="btn btn-primary" disabled={busy || !valid} onClick={() => void run(() => api.setSloTarget(workspace.cluster, workspace.project, { service: row.service, availability_target: a, latency_target: l, latency_threshold_ms: threshold, window_days: window }), "Saved. The numbers above use the new targets.")}>Save targets</button>
      {t.custom && <button type="button" className="btn btn-secondary" disabled={busy} onClick={() => void run(() => api.resetSloTarget(workspace.cluster, workspace.project, row.service), "Back on the defaults.")}>Use defaults</button>}
    </div>
    {!valid && <p className="notice error">Availability must be 90–99.999% and fast requests 50–99.99%.</p>}
    {message && <p className={message.ok ? "muted" : "notice error"}>{message.text}</p>}
  </section>;
}

/**
 * "Runs out in" when no budget has an end in sight: a spent budget is already
 * out (brand-a read "not burning" at -185% with a 6 h burn of 25), and no
 * traffic in the last 6 hours says nothing about burning.
 */
function RunsOutNone({ row }: { row: ObsSloRow }) {
  const spent = ([[row.availability_budget_left, "availability"], [row.latency_budget_left, "latency"]] as const).find(([left]) => left !== null && left <= 0);
  if (spent) return <span className="obs-slo-out">already out<small className="muted obs-block">{spent[1]} budget</small></span>;
  if (row.burn_1h === null && row.slow_burn_1h === null && row.burn_6h === null && row.slow_burn_6h === null) return <span className="muted" title="No requests in the last 6 hours">no traffic (6h)</span>;
  return <span className="muted">not burning</span>;
}
