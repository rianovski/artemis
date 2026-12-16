import { useEffect, useMemo, useState } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import { listedRow, previewReads } from "./servicePrefetch.ts";
import type { ObsOverview, ObservabilityApi, ObsServiceDetail, ObsServiceInsights, ObsServiceLinks, ObsWorkspace } from "../api/observability.ts";
import { delta } from "../domain/observabilityCompare.ts";
import { TechMark, languageMark } from "./techBrand.tsx";
import { useServiceLanguages } from "./useServiceLanguages.ts";
import { ownerName, rangeNumbers, serviceHealth, serviceKindLabel, topEndpointsByTime, topFindings, topPeers } from "../domain/observabilityServicePage.ts";
import { countText, spentText } from "../domain/observabilityServiceTables.ts";
import { DeltaChip } from "./ObservabilityCompare.tsx";
import { EmptyState, LoadError, Stat, errorState, ms, pct, rps, seriesOf, usePageData } from "./observabilityShared.tsx";
import { Badge, SidePanel } from "./observabilityKit.tsx";
import { Icon } from "../components/Icon.tsx";
import { useObsNav } from "./observabilityEntity.tsx";

// Phase 15.7: the numbers a service page opens with, in the header, and the
// preview a Software Catalog row opens before the full page.

type Compare = ObsServiceDetail["compare"];

const apdexText = (score: number | null | undefined) => (score === null || score === undefined ? "-" : score.toFixed(2));

/** The header's second row: the four numbers (against the compare window when it is on) and who owns the service. */
/** Who owns the service and who is on call: metadata beside the name, not a number among the metrics. */
export function OwnerLine({ links, teams, onCatalog }: { links: { data: ObsServiceLinks | null; error: string }; teams: ReadonlyMap<string, string>; onCatalog: () => void }) {
  if (!links.data && !links.error) return <p className="obs-owner-line muted" aria-busy="true">Looking up the owner…</p>;
  const owner = ownerName(links.data?.catalog?.team_id, teams);
  return <p className="obs-owner-line">
    <span><span className="muted">Owner</span> {links.error ? <span className="muted">unknown</span> : owner || <button type="button" className="obs-link" onClick={onCatalog}>No owner set: set one</button>}</span>
    <span><span className="muted">On call today</span> {links.data?.on_call || <span className="muted">nobody listed</span>}</span>
  </p>;
}

export function ServiceFacts({ data, insights, links, teams, onCatalog, numbers = true, owner: showOwner = true }: {
  data: ObsServiceDetail; insights: ObsServiceInsights | null; links: { data: ObsServiceLinks | null; error: string }; teams: ReadonlyMap<string, string>; onCatalog: () => void;
  /** False on the Summary tab, whose cards already show the four numbers with their trends. */
  numbers?: boolean;
  /** False where the owner already shows as metadata beside the name. */
  owner?: boolean;
}) {
  const s = data.service;
  const compare: Compare = data.compare ?? null;
  const apdex = insights?.apdex?.score ?? null;
  const owner = ownerName(links.data?.catalog?.team_id, teams);
  const chip = (now: number | null | undefined, before: number | null | undefined, worse: "higher" | "lower" | "neither") => compare && <DeltaChip mode={compare.mode} delta={delta(now, before, worse)} />;
  return <dl className={`obs-service-facts${numbers ? "" : " is-owner-only"}`} aria-label="Service at a glance">
    {numbers && <>
    <div className="obs-fact"><dt>Requests/s</dt><dd>{rps(s.rps)}</dd>{chip(compare?.current.rps, compare?.previous.rps, "neither")}</div>
    <div className={`obs-fact${errorState(s.error_pct) ? ` is-${errorState(s.error_pct)}` : ""}`}><dt>Error rate</dt><dd>{pct(s.error_pct)}</dd>{chip(compare?.current.error_pct, compare?.previous.error_pct, "higher")}</div>
    <div className="obs-fact"><dt>p95</dt><dd>{ms(s.p95_ms)}</dd>{chip(compare?.current.p95_ms, compare?.previous.p95_ms, "higher")}</div>
    <div className="obs-fact"><dt>Apdex</dt><dd>{apdexText(apdex)}</dd>{chip(compare?.current.apdex, compare?.previous.apdex, "lower")}</div>
    </>}
    {showOwner && <>
    <div className="obs-fact is-owner"><dt>Owner</dt><dd>{links.data ? (owner || <button type="button" className="obs-link" onClick={onCatalog}>No owner set: set one</button>) : links.error ? "unknown" : "Looking up…"}</dd></div>
    <div className="obs-fact is-owner"><dt>On call today</dt><dd>{links.data ? links.data.on_call || "nobody listed" : links.error ? "unknown" : "Looking up…"}</dd></div>
    </>}
  </dl>;
}

/** The preview: numbers, where the time goes, who it talks to and what needs attention. */
export function ServicePreviewPanel({ api, workspace, range, service, teams, onClose }: {
  api: ObservabilityApi; workspace: ObsWorkspace; range: string; service: string; teams?: ReadonlyMap<string, string>; onClose: () => void;
}) {
  const nav = useObsNav();
  // A panel left open reads again each minute: it kept the answer it opened with, so the
  // service page next to it could say Warning while the preview still said Healthy.
  const [beat, setBeat] = useState(0);
  useEffect(() => { const id = window.setInterval(() => setBeat((b) => b + 1), 60_000); return () => window.clearInterval(id); }, []);
  // Reads a hover already started are taken over (servicePrefetch.ts).
  const detail = usePageData<ObsServiceDetail>(() => previewReads.detail(api, workspace, range, service), [api, workspace.cluster, workspace.project, service, range, beat]);
  const links = usePageData<ObsServiceLinks>(() => previewReads.links(api, workspace, range, service), [api, workspace.cluster, workspace.project, service, range]);
  const insights = usePageData<ObsServiceInsights>(() => previewReads.insights(api, workspace, range, service), [api, workspace.cluster, workspace.project, service, range, beat]);
  // The service list's row is kept on the server and answers in milliseconds: the panel
  // opens on its numbers and fills the charts and lists when the full read lands.
  const overview = usePageData<ObsOverview>(() => api.overview(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range]);
  const d = detail.data && detail.data.service.name === service ? detail.data : null;
  const row = d?.service ?? overview.data?.services.find((r) => r.name === service) ?? listedRow(workspace, range, service);
  const l = links.data && links.data.service.name === service ? links.data : null;
  const findings = insights.data?.findings ?? null;
  const health = row ? serviceHealth(findings, row.rps, row.error_pct, !insights.data && !insights.error) : null;
  const top = useMemo(() => topEndpointsByTime(d?.endpoints ?? [], 5), [d]);
  const owner = ownerName(l?.catalog?.team_id, teams ?? new Map());
  const language = languageMark(useServiceLanguages(api, workspace).get(service));
  const header = <div className="obs-preview-head">
    <span className="muted">Service preview</span>
    <h2 className="obs-panel-title">{service}</h2>
    {/* Who it is on one line: health and kind as badges, where it runs as plain facts. */}
    <div className="obs-preview-tags">
      {health && <span className={`obs-service-badge is-${health.tone}`}><span className="obs-health-dot" aria-hidden="true" />{health.label}</span>}
      {language && <span className="obs-preview-fact obs-service-lang"><TechMark tech={language.tech} size={15} />{language.label}</span>}
      {row && <Badge>{serviceKindLabel(row.kind)}</Badge>}
      {row?.namespace && <span className="obs-preview-fact"><span className="muted">namespace</span> {row.namespace}</span>}
      {row?.environment && <span className="obs-preview-fact"><span className="muted">env</span> {row.environment}</span>}
    </div>
    <div className="obs-preview-actions">
      <button type="button" className="btn btn-primary" onClick={() => openFull()}>Open service</button>
      <button type="button" className="btn btn-secondary" onClick={() => openTraces()}>Open traces</button>
    </div>
  </div>;
  function openFull() { nav?.open({ kind: "service", name: service }); }
  function openTraces() { nav?.view?.("traces", { search: `service:${service}` }); }
  const topTotal = Math.max(0, ...top.map((e) => e.total_s ?? 0));
  // Nothing in the current window but requests earlier in the range: show the range's numbers.
  const quiet = row && !row.rps && d ? rangeNumbers(d.endpoints ?? [], range) : null;
  const shown = quiet ?? row;
  const quietNote = quiet ? `No request in the last few minutes; ${range} average` : undefined;
  return <SidePanel label={`Service preview ${service}`} onClose={onClose} header={header} wide={false}>
    {detail.error && !row ? <LoadError message={detail.error} /> : !row ? <Skeleton lines={8} /> : <div className="obs-preview">
      <div className="card-grid obs-stats obs-preview-stats">
        <Stat label="Requests/s" value={rps(shown!.rps)} note={quietNote} trend={d?.requests[0]?.points} />
        <Stat label="Error rate" value={pct(shown!.error_pct)} state={errorState(shown!.error_pct)} note={quietNote} trend={d?.error_pct[0]?.points} />
        <Stat label="p95" value={ms(shown!.p95_ms)} note={quiet ? `Slowest endpoint, ${range}` : undefined} trend={d ? seriesOf(d.latency, "p95") : undefined} />
        <Stat label="Apdex" value={apdexText(insights.data?.apdex?.score)} trend={insights.data?.apdex?.series} hue="count" />
      </div>

      <section className="obs-preview-section">
        <h3>What needs attention {findings && findings.length > 0 && <span className="obs-tab-count">{findings.length}</span>}</h3>
        {insights.error ? <EmptyState kind="no-data" what="This could not be read right now." />
          : !insights.data ? <Skeleton lines={2} />
          : !findings!.length ? <p className="muted">Nothing needs attention in this range.</p>
          : <ul className="obs-preview-findings">{topFindings(findings, 2).map((f) => <li key={f.id} className={`is-${f.severity}`}>
            <Badge tone={f.severity === "critical" ? "bad" : f.severity === "warning" ? "warn" : "info"}>{f.severity === "info" ? "Note" : f.severity === "critical" ? "Critical" : "Warning"}</Badge>
            <div><strong>{f.title}</strong><p className="muted">{f.detail}</p></div>
          </li>)}</ul>}
        {findings && findings.length > 2 && <small className="muted">and {findings.length - 2} more on the service page.</small>}
      </section>

      <section className="obs-preview-section">
        <h3>Top resources by time</h3>
        {detail.error ? <EmptyState kind="no-data" what="This could not be read right now." /> : !d ? <Skeleton lines={3} label="Loading resources" /> : !top.length ? <EmptyState kind="no-data" what="No requests in this range." /> : <ol className="obs-preview-list obs-preview-ranked" data-hue="latency">{top.map((e) => <li key={e.name}>
          <code title={e.name}>{e.display_name || e.name}</code>
          <span className="obs-preview-num"><strong>{spentText(e.total_s)}</strong> <span className="muted">{countText(e.requests)} req</span></span>
          <span className="obs-preview-share" aria-hidden="true"><span style={{ width: `${topTotal ? Math.max(3, ((e.total_s ?? 0) / topTotal) * 100) : 0}%` }} /></span>
        </li>)}</ol>}
      </section>

      <div className="obs-preview-columns">
        <PeerList title="Called by" rows={l?.callers} error={links.error} />
        <PeerList title="Calls" rows={l?.dependencies} error={links.error} />
      </div>

      {l && <p className="obs-owner-line obs-preview-owner"><Icon name="users" />
        <span><span className="muted">Owner</span> {owner || <span className="muted">not set</span>}</span>
        <span><span className="muted">On call today</span> {l.on_call || <span className="muted">nobody listed</span>}</span></p>}
    </div>}
  </SidePanel>;
}

function PeerList({ title, rows, error }: { title: string; rows: ObsServiceLinks["callers"] | undefined; error: string }) {
  const top = rows ? topPeers(rows, 3) : [];
  return <section className="obs-preview-section">
    <h3>{title} {rows && <span className="obs-tab-count">{rows.length}</span>}</h3>
    {error ? <EmptyState kind="no-data" what="This could not be read right now." /> : !rows ? <Skeleton lines={2} /> : !top.length ? <p className="muted">None in this range.</p>
      : <ul className="obs-preview-list obs-preview-ranked" data-hue="throughput">{top.map((r) => <li key={r.id ?? r.service}>
        <span className="obs-preview-name" title={r.service}>{r.service}</span><span className="obs-preview-num"><strong>{rps(r.rps)}</strong><span className="muted">/s</span></span>
        <span className="obs-preview-share" aria-hidden="true"><span style={{ width: `${peerMax(top) ? Math.max(3, ((r.rps ?? 0) / peerMax(top)) * 100) : 0}%` }} /></span>
      </li>)}</ul>}
  </section>;
}

const peerMax = (rows: ObsServiceLinks["callers"]) => Math.max(0, ...rows.map((r) => r.rps ?? 0));
