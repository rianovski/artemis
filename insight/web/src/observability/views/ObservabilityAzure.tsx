// Integrations › Azure: the Azure resources this application's workspace
// monitors, checked by an administrator under Manage Observability › Setup ›
// Azure (2026-12-16; before, every subscription for administrators only). Artemis Insight reads them
// from Azure Monitor every minute, per resource type; a resource opens its charts.
import { useEffect, useMemo, useState } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObsAzure, ObsAzureCost, ObsAzureDetail, ObsAzureEndpoints, ObsAzureKind, ObsAzureKindCost, ObsAzureResource, ObsAzureUnit, ObservabilityApi } from "../api/observability.ts";
import { setupLink } from "../domain/observabilitySetupCatalog.ts";
import { azureReasons, azureTone, azureTroubles, failedShare, fullTone, resourceTone, worstResources, type AzureTone } from "../domain/azureTrouble.ts";
import { SidePanel, Tabs } from "./observabilityKit.tsx";
import { RankList } from "./ObservabilityTelemetry.tsx";
import { urlParams, useUrlFilter, writeUrl } from "./observabilityUrl.ts";
import { Stat, TimeChart, bytes, fixed, ms, pct, rps, usePageData, LoadError } from "./observabilityShared.tsx";

/** Traffic is often a few KiB/s, below what bytes() shows. */
export function rate(value: number): string {
  const units = ["B", "KiB", "MiB", "GiB"];
  let i = 0;
  while (value >= 1024 && i < units.length - 1) { value /= 1024; i++; }
  return `${value.toFixed(value >= 100 || i === 0 ? 0 : 1)} ${units[i]}/s`;
}

function formatUnit(unit: ObsAzureUnit, value: number | null | undefined): string {
  if (value === null || value === undefined) return "-";
  switch (unit) {
    case "percent": return pct(value);
    case "bytes": return bytes(value);
    case "bytes_per_second": return rate(value);
    case "per_second": return `${rps(value)}/s`;
    case "ms": return ms(value);
    case "seconds": return ms(value * 1000);
    case "cores": return `${fixed(value, value >= 10 ? 0 : 2)} cores`;
    case "ratio": return value >= 0.5 ? "Up" : "Down";
    default: return fixed(value, 0);
  }
}

/** A tone as a cell's class: only trouble is coloured. */
const toneClass = (tone: AzureTone) => (tone === "bad" ? " is-bad" : tone === "warn" ? " is-warn" : "");
const statTone = (tone: AzureTone) => (tone === "bad" || tone === "warn" ? tone : undefined);

/** The managed databases Azure reports, in the order Integrations › Databases lists them. */
const DATABASE_KINDS = ["postgres", "mysql", "sql", "redis", "cosmos"];

const ATTENTION_ROWS = 10;

function CostCell({ cost }: { cost?: ObsAzureKindCost }) {
  if (!cost) return <td className="num">-</td>;
  const change = costChange(cost);
  return <td className="num">{usd(cost.recent)}{change && <small className="muted obs-block">{change}</small>}</td>;
}

function fullIn(days: number | undefined): string {
  if (days === undefined) return "-";
  if (days < 1) return "Under a day";
  if (days >= 365) return "Over a year";
  return `${Math.round(days)} days`;
}

const usd = (value: number) => new Intl.NumberFormat("en-US", { style: "currency", currency: "USD", maximumFractionDigits: 0 }).format(value);

/** Change against the previous 30 days; nothing when there is no earlier bill to compare with. */
function costChange(cost: ObsAzureKindCost): string {
  if (cost.previous <= 0) return "";
  const change = (cost.recent - cost.previous) / cost.previous * 100;
  return `${change >= 0 ? "+" : "−"}${Math.abs(change).toFixed(0)}%`;
}

/** Why a resource needs a look, worst first. */
function reasonsText(kind: ObsAzureKind, r: ObsAzureResource): string[] {
  return azureReasons(kind, r).map(({ column: c }) => {
    if (!c) return `storage full in ${fullIn(r.storage_days_left).toLowerCase()}`;
    const share = failedShare(c.key, r.values), value = formatUnit(c.unit, r.values[c.key]);
    if (share !== null) return c.key === "http5xx" ? `${pct(share)} of requests answer 5xx` : `${pct(share)} of requests fail`;
    if (c.unit === "ratio") return "not available";
    if (c.key === "response") return `answers in ${value} on average`;
    return `${c.label} ${value}`;
  });
}

/** The workspace a page reads Azure for. */
export type AzurePair = { cluster: string; project: string };

/** Managed databases on Azure this workspace monitors, summed per type, on Integrations › Databases. */
export function CloudDatabases({ api, workspace, tick, onOpen, isAdmin }: { api: ObservabilityApi; workspace: AzurePair; tick: number; onOpen: (kind: string) => void; isAdmin: boolean }) {
  const { data, error } = usePageData<ObsAzure>(() => api.azure(workspace.cluster, workspace.project), [api, workspace.cluster, workspace.project, tick]);
  // Billing (administrators) is read once per visit (it changes daily); an install without it answers empty.
  const { data: billing } = usePageData<ObsAzureCost | null>(() => isAdmin ? api.azureCost() : Promise.resolve(null), [api, isAdmin]);
  const cost = billing?.through ? billing : null;
  if (error || !data) return null;
  const kinds = DATABASE_KINDS.map((key) => data.kinds.find((k) => k.key === key)).filter((k): k is ObsAzureKind => Boolean(k && k.count > 0));
  if (!kinds.length) return null;
  const attention = kinds.flatMap((kind) => data.resources.filter((r) => r.kind === kind.key).map((r) => ({ kind, r, level: resourceTone(kind, r) === "bad" ? 0 : 1, reasons: reasonsText(kind, r) })))
    .filter((row) => row.reasons.length)
    .sort((a, b) => a.level - b.level || (a.r.storage_days_left ?? Infinity) - (b.r.storage_days_left ?? Infinity) || a.r.name.localeCompare(b.r.name));
  const rows = kinds.map((kind) => {
    const resources = data.resources.filter((r) => r.kind === kind.key);
    const states = resources.map((r) => resourceTone(kind, r));
    return { kind, bad: states.filter((s) => s === "bad").length, warn: states.filter((s) => s === "warn").length,
      subscriptions: new Set(resources.map((r) => r.subscription).filter(Boolean)).size };
  });
  const total = kinds.reduce((sum, kind) => sum + kind.count, 0);
  const busy = rows.reduce((sum, row) => sum + row.bad, 0);
  return <details className="obs-cloud-db-box">
    <summary><strong>Azure databases</strong> <span className="muted">{total.toLocaleString("en-GB")} resources{busy ? ` · ${busy} busy` : ""}</span></summary>
    <div className="obs-page">
    <div className="table-wrap ui-analytics-table-shell obs-phone-cards-wrap">
      <table className="ui-analytics-table obs-table obs-cloud-db obs-phone-cards">
        <thead><tr><th>Type</th><th className="num">Resources</th><th className="num">Busy</th><th className="num">Watch</th><th className="num">Subscriptions</th>{cost && <th className="num">Cost, 30 days</th>}</tr></thead>
        <tbody>{rows.map(({ kind, bad, warn, subscriptions }) => <tr key={kind.key} className={`obs-row-open obs-event-row is-${bad ? "bad" : warn ? "warn" : "ok"}`} onClick={() => onOpen(kind.key)}>
          <td><button type="button" className="obs-link" onClick={(e) => { e.stopPropagation(); onOpen(kind.key); }}>{kind.label}</button></td>
          <td className="num" data-label="Resources">{kind.count.toLocaleString("en-GB")}</td>
          <td className={`num${bad ? " is-bad" : ""}`} data-label="Busy">{bad.toLocaleString("en-GB")}</td>
          <td className={`num${warn ? " is-warn" : ""}`} data-label="Watch">{warn.toLocaleString("en-GB")}</td>
          <td className="num" data-label="Subscriptions">{subscriptions.toLocaleString("en-GB")}</td>
          {cost && <CostCell cost={cost.kinds.find((c) => c.kind === kind.key)} />}
        </tr>)}</tbody>
      </table>
    </div>
    {attention.length > 0 && <>
      <div className="obs-section-head"><h3>Needs a look</h3><span className="muted">{attention.length.toLocaleString("en-GB")} resources{attention.length > ATTENTION_ROWS ? `, worst ${ATTENTION_ROWS} shown` : ""}</span></div>
      <div className="table-wrap ui-analytics-table-shell">
        <table className="ui-analytics-table obs-table obs-azure">
          <thead><tr><th>Name</th><th>Type</th><th>Why</th></tr></thead>
          <tbody>{attention.slice(0, ATTENTION_ROWS).map(({ kind, r, level, reasons }) => <tr key={r.id} className={`obs-event-row is-${level === 0 ? "bad" : "warn"}`}>
            <td><button type="button" className="obs-link" onClick={() => onOpen(kind.key)}>{r.name}</button><small className="muted obs-block">{r.subscription}</small></td>
            <td>{kind.label}</td>
            <td>{reasons.join(" · ")}</td>
          </tr>)}</tbody>
        </table>
      </div>
    </>}
    <p className="muted">From Azure Monitor every minute, read-only. Busy: CPU, memory, storage or RU at 90% or more; watch: 75% or more, or failed connections and deadlocks. A type opens its resources under Azure.{cost ? ` Cost runs through ${cost.through}, per type: Azure's billing here does not split it per resource.` : ""}</p>
    </div>
  </details>;
}

const FULL_SORT = "storage_days_left";

const NAME_SORT = "name";
const LOOKS_SHOWN = 5;

/** Every monitored resource as a square under its type, and in words what is wrong with the worst. */
function AzureOverview({ kinds, resources, current, onKind, onOpen }: { kinds: ObsAzureKind[]; resources: ObsAzureResource[]; current: string; onKind: (key: string) => void; onOpen: (r: ObsAzureResource) => void }) {
  const troubles = useMemo(() => azureTroubles(kinds, resources), [kinds, resources]);
  const bad = troubles.filter((t) => t.tone === "bad").length;
  return <section className="card obs-spread obs-azure-overview">
    <div className="obs-chart-heading"><h3>{troubles.length ? `${troubles.length.toLocaleString("en-GB")} of ${resources.length.toLocaleString("en-GB")} resources need a look` : `All ${resources.length.toLocaleString("en-GB")} resources look fine`}</h3><small className="muted">one square per resource</small></div>
    {troubles.length > 0 && <ol className="obs-azure-looks">{troubles.slice(0, LOOKS_SHOWN).map((t) => <li key={t.resource.id} className={`is-${t.tone}`}>
      <button type="button" className="obs-link" onClick={() => onOpen(t.resource)}>{t.resource.name}</button> <small className="muted">{t.kind.label}</small>
      <span>{reasonsText(t.kind, t.resource).join(", ")}</span></li>)}
      {troubles.length > LOOKS_SHOWN && <li className="muted">and {troubles.length - LOOKS_SHOWN} more{bad > LOOKS_SHOWN ? `, ${bad - LOOKS_SHOWN} of them as bad` : ""}; each type lists its worst first</li>}</ol>}
    <ul>{kinds.map((k, i) => { const own = worstResources(k, resources.filter((r) => r.kind === k.key)), need = own.filter((r) => ["bad", "warn"].includes(resourceTone(k, r))).length, tone = own.length ? resourceTone(k, own[0]) : "idle";
      return <li key={k.key} className={need ? `is-${tone}` : undefined} style={{ ["--i" as string]: i }}>
        <div><button type="button" className="obs-link" aria-pressed={current === k.key} onClick={() => onKind(k.key)}>{k.label}</button></div>
        <div className="obs-spread-pods">{own.slice(0, SQUARES).map((r) => { const say = reasonsText(k, r).join(", ") || (resourceTone(k, r) === "idle" ? "no reading yet" : "fine");
          return <button key={r.id} type="button" className={`is-${resourceTone(k, r)}`} title={`${r.name}: ${say}`} aria-label={`Open ${r.name}, ${say}`} onClick={() => onOpen(r)} />; })}{own.length > SQUARES && <small className="muted">+{own.length - SQUARES}</small>}</div>
        <small className={need ? "" : "muted"}>{need ? `${need} of ${own.length} need a look` : `${own.length} fine`}</small>
      </li>; })}</ul>
  </section>;
}
/** Past this many squares a type says how many more there are. */
const SQUARES = 60;

/** A checked resource Azure has not answered for yet. */
const waiting = (r: ObsAzureResource) => Object.values(r.values).every((v) => v === null || v === undefined);

export function AzureTab({ api, workspace, range, tick, initialKind, isAdmin }: { api: ObservabilityApi; workspace: AzurePair; range: string; tick: number; initialKind?: string; isAdmin: boolean }) {
  const [filter, setFilter] = useUrlFilter<{ kind?: string; sub?: string; q?: string; sort?: string }>("azure", {});
  const { data: cost } = usePageData<ObsAzureCost | null>(() => isAdmin ? api.azureCost() : Promise.resolve(null), [api, isAdmin]);
  const [open, setOpen] = useState<ObsAzureResource | null>(null);
  const { data, error } = usePageData<ObsAzure>(() => api.azure(workspace.cluster, workspace.project), [api, workspace.cluster, workspace.project, tick]);
  // Opened from APM (an Azure application's App Service): its panel opens once the list is read.
  const [wanted, setWanted] = useState(() => urlParams().get("resource"));
  useEffect(() => {
    if (!wanted || !data) return;
    const found = data.resources.find((r) => r.name === wanted && r.kind === "appservice") ?? data.resources.find((r) => r.name === wanted);
    if (found) { setFilter({ ...filter, kind: found.kind }); setOpen(found); }
    setWanted(null);
    writeUrl({ resource: null });
  }, [wanted, data]);
  const kinds = data?.kinds.filter((k) => k.count > 0) ?? [];
  const kind = kinds.find((k) => k.key === (filter.kind ?? initialKind)) ?? kinds[0];
  const rows = useMemo(() => {
    if (!data || !kind) return [];
    const needle = (filter.q ?? "").trim().toLowerCase();
    const found = data.resources.filter((r) => r.kind === kind.key && (!filter.sub || r.subscription === filter.sub)
      && (!needle || [r.name, r.resource_group, r.subscription].some((v) => v.toLowerCase().includes(needle))));
    // Trouble first unless a column or the name is asked for; the highest first, what reports nothing last.
    if (!filter.sort) return worstResources(kind, found);
    if (filter.sort === FULL_SORT) return [...found].sort((a, b) => (a.storage_days_left ?? Infinity) - (b.storage_days_left ?? Infinity));
    if (filter.sort && kind.columns.some((c) => c.key === filter.sort)) {
      const column = filter.sort;
      return [...found].sort((a, b) => (b.values[column] ?? -Infinity) - (a.values[column] ?? -Infinity));
    }
    return found;
  }, [data, kind, filter.sub, filter.q, filter.sort]);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={8} />;
  if (!kind) return <section className="obs-empty-state">
    <h4>No Azure resource monitored yet</h4>
    <p>{isAdmin
      ? "Check the App Services, VMs, databases and other Azure resources this workspace owns; they show here within two or three minutes."
      : "An administrator checks the App Services, VMs, databases and other Azure resources this workspace owns under Manage Observability › Setup › Azure."}</p>
    {isAdmin && <a className="btn btn-primary" href={setupLink("azure", workspace)}>Choose Azure resources</a>}
  </section>;
  const hasStorage = kind.columns.some((c) => c.key === "storage");
  const kindCost = cost?.kinds.find((c) => c.kind === kind.key);
  const change = kindCost ? costChange(kindCost) : "";
  return <div className="obs-page">
    <AzureOverview kinds={kinds} resources={data.resources} current={kind.key} onKind={(key) => setFilter({ ...filter, kind: key })} onOpen={(r) => { setFilter({ ...filter, kind: r.kind }); setOpen(r); }} />
    <Tabs value={kind.key} onChange={(key) => setFilter({ ...filter, kind: key })} label="Azure resource type" tabs={kinds.map((k) => [k.key, k.label, k.count] as const)} />
    <div className="obs-filter-bar">
      <label><span>Subscription</span>
        <select aria-label="Subscription" value={filter.sub ?? ""} onChange={(e) => setFilter({ ...filter, sub: e.target.value || undefined })}>
          <option value="">All subscriptions</option>
          {data.subscriptions.map((name) => <option key={name} value={name}>{name}</option>)}
        </select>
      </label>
      <label><span>Sort by</span>
        <select aria-label="Sort by" value={filter.sort ?? ""} onChange={(e) => setFilter({ ...filter, sort: e.target.value || undefined })}>
          <option value="">Needs a look first</option>
          <option value={NAME_SORT}>Name</option>
          {kind.columns.map((c) => <option key={c.key} value={c.key}>{c.label}</option>)}
          {hasStorage && <option value={FULL_SORT}>Storage full soonest</option>}
        </select>
      </label>
      <input type="search" className="obs-filter" aria-label="Filter resources" placeholder="Filter by name or resource group" value={filter.q ?? ""} onChange={(e) => setFilter({ ...filter, q: e.target.value || undefined })} />
    </div>
    {kindCost && <div className="obs-azure-cost">
      <Stat label="Cost, last 30 days" value={usd(kindCost.recent)} note={change ? `${change} against the 30 days before` : undefined} />
      <RankList title="Cost by subscription" rows={kindCost.subscriptions.slice(0, 5).map((c) => ({ name: c.name, count: c.cost }))} empty="No cost in this period." format={usd} />
    </div>}
    {!rows.length ? <p className="muted obs-empty">No {kind.label.toLowerCase()} match the filter.</p> :
      <div className="table-wrap ui-analytics-table-shell">
        <table className="ui-analytics-table obs-table obs-azure" data-own-filter="">
          <thead><tr><th>Name</th><th>Subscription</th>{kind.columns.map((c) => <th key={c.key} className="num">{c.label}</th>)}{hasStorage && <th className="num">Storage full in</th>}</tr></thead>
          <tbody>{rows.map((r) => { const tone = resourceTone(kind, r); return <tr key={r.id} className={tone === "bad" || tone === "warn" ? `obs-event-row is-${tone}` : undefined}>
            <td><button type="button" className="obs-link" onClick={() => setOpen(r)}>{r.name}</button><small className="muted obs-block">{r.resource_group}{waiting(r) ? " · waiting for first data" : ""}</small></td>
            <td>{r.subscription || "-"}</td>
            {kind.columns.map((c) => { const share = failedShare(c.key, r.values); return <td key={c.key} className={`num${toneClass(azureTone(c, r.values))}`}>{formatUnit(c.unit, r.values[c.key])}{share !== null && share > 0 && <small className="muted obs-block">{pct(share)}</small>}</td>; })}
            {hasStorage && <td className={`num${toneClass(fullTone(r.storage_days_left))}`}>{fullIn(r.storage_days_left)}</td>}
          </tr>; })}</tbody>
        </table>
      </div>}
    <p className="muted">From Azure Monitor every minute, about two minutes behind. {rows.length.toLocaleString("en-GB")} of {kind.count.toLocaleString("en-GB")} {kind.count === 1 ? "resource" : "resources"}.{hasStorage ? " Storage full in follows the last seven days' growth." : ""}{kindCost ? ` Cost runs through ${cost?.through}.` : ""}{isAdmin ? <> <a className="obs-link" href={setupLink("azure", workspace)}>Change what is monitored</a>.</> : null}</p>
    {open && <AzurePanel api={api} workspace={workspace} resource={open} label={kind.label} range={range} tick={tick} onClose={() => setOpen(null)} />}
  </div>;
}

/** An App Service's busiest routes over the range, from Application Insights or its HTTP logs (Log Analytics). */
function AzureEndpointsTable({ api, workspace, resource, range, tick }: { api: ObservabilityApi; workspace: AzurePair; resource: ObsAzureResource; range: string; tick: number }) {
  const { data, error } = usePageData<ObsAzureEndpoints>(() => api.azureEndpoints(workspace.cluster, workspace.project, resource.id, range), [api, workspace.cluster, workspace.project, resource.id, range, tick]);
  const source = data?.source === "insights" ? "From Application Insights requests." : data?.source === "http_logs" ? "From the App Service's HTTP logs; ids in paths read as {id}; Azure's own probes are left out." : "";
  return <section className="obs-azure-endpoints">
    <h4 className="obs-subhead">Endpoints</h4>
    {error ? <LoadError message={error} /> : !data ? <Skeleton lines={3} />
      : data.source === "" ? <p className="muted">This App Service sends neither HTTP logs nor Application Insights to Log Analytics, so its routes are not known. Turn on a diagnostic setting (AppServiceHTTPLogs) or Application Insights in Azure to see them.</p>
      : data.endpoints.length === 0 ? <p className="muted">No requests in this range. {source}</p>
      : <>
        <div className="table-wrap ui-analytics-table-shell">
          <table className="ui-analytics-table obs-table">
            <thead><tr><th>Endpoint</th><th className="num">Requests/s</th><th className="num">Requests</th><th className="num">Error</th><th className="num">p50</th><th className="num">p95</th><th className="num">p99</th></tr></thead>
            <tbody>
              {data.endpoints.map((e) => <tr key={`${e.method} ${e.route}`}>
                <td><code>{e.method ? `${e.method} ` : ""}{e.route || "/"}</code></td>
                <td className="num">{rps(e.rps)}</td>
                <td className="num">{fixed(e.requests, 0)}</td>
                <td className={`num${(e.error_pct ?? 0) >= 5 ? " is-bad" : (e.error_pct ?? 0) >= 1 ? " is-warn" : ""}`}>{e.error_pct === null ? "-" : pct(e.error_pct)}</td>
                <td className="num">{e.p50_ms === null ? "-" : ms(e.p50_ms)}</td>
                <td className="num">{e.p95_ms === null ? "-" : ms(e.p95_ms)}</td>
                <td className="num">{e.p99_ms === null ? "-" : ms(e.p99_ms)}</td>
              </tr>)}
            </tbody>
          </table>
        </div>
        <p className="muted">{source}</p>
      </>}
  </section>;
}

function AzurePanel({ api, workspace, resource, label, range, tick, onClose }: { api: ObservabilityApi; workspace: AzurePair; resource: ObsAzureResource; label: string; range: string; tick: number; onClose: () => void }) {
  const { data, error } = usePageData<ObsAzureDetail>(() => api.azureResource(workspace.cluster, workspace.project, resource.id, range), [api, workspace.cluster, workspace.project, resource.id, range, tick]);
  return <SidePanel label={`${label} ${resource.name}`} onClose={onClose} header={<div><small className="muted">{label} · {resource.subscription} · {resource.resource_group}</small><h3 className="obs-panel-title">{resource.name}</h3></div>}>
    <div className="obs-page">
      {error ? <LoadError message={error} /> : !data ? <Skeleton lines={6} /> : <>
        <div className="card-grid obs-stats">
          {data.columns.filter((c) => !c.detail).map((c) => {
            const share = failedShare(c.key, data.resource.values);
            return <Stat key={c.key} label={c.label} value={formatUnit(c.unit, data.resource.values[c.key])} note={share ? `${pct(share)} of requests` : undefined} state={statTone(azureTone(c, data.resource.values))} />;
          })}
          {resource.storage_days_left !== undefined && <Stat label="Storage full in" value={fullIn(resource.storage_days_left)} note="at the last seven days' growth" state={statTone(fullTone(resource.storage_days_left))} />}
        </div>
        <div className="obs-chart-grid">
          {data.columns.filter((c) => !c.detail).map((c) => <TimeChart key={c.key} title={c.label} series={data.series[c.key] ?? []} rangeKey={data.range} format={(value) => formatUnit(c.unit, value)} />)}
        </div>
        {data.columns.some((c) => c.detail) && <>
          <h4 className="obs-subhead">More metrics</h4>
          <div className="obs-chart-grid">
            {data.columns.filter((c) => c.detail).map((c) => <TimeChart key={c.key} title={c.label} series={data.series[c.key] ?? []} rangeKey={data.range} format={(value) => formatUnit(c.unit, value)} />)}
          </div>
        </>}
      </>}
      {resource.kind === "appservice" && <AzureEndpointsTable api={api} workspace={workspace} resource={resource} range={range} tick={tick} />}
    </div>
  </SidePanel>;
}
