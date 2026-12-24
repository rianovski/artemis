import { useState } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObsNameCount, ObsRuntimePrograms, ObsRuntimeRow, ObsSecurityOverview, ObsRiskyWorkload, ObsCatalog, ObsClusterFinding, ObsDns, ObsExposure, ObsFindingDecision, ObservabilityApi, ObsFindingState, ObsFindingStatus, ObsImagePlacement, ObsImageRisk, ObsNetwork, ObsPriorityVuln, ObsScanners, ObsSecurity, ObsSecurityCheckDetail, ObsSecurityChecks, ObsSecurityPriorities, ObsSecurityTrend, ObsSecurityWorkload, ObsSeverity, ObsWorkloadFindings, ObsWorkspace } from "../api/observability.ts";
import { rate as perSecond } from "../domain/rate.ts";
import { CopyBlock, EmptyCard, EmptyState, Stat, TimeChart, fixed, ms, pct, usePageData, LoadError } from "./observabilityShared.tsx";
import { Paged } from "../components/Pager.tsx";
import { rangeText } from "../domain/observabilityQuery.ts";
import { SidePanel, Tabs } from "./observabilityKit.tsx";
import { useUrlFilter } from "./observabilityUrl.ts";
import { DataPathsView } from "./ObservabilityDataPaths.tsx";
import { NetworkFlowsView } from "./ObservabilityFlows.tsx";
import { EntityLink, useObsNav } from "./observabilityEntity.tsx";
import { byRuntime, namesCover, needsNames, programsOf, programsText } from "../domain/securityRuntime.ts";
import { GO_LABELS, actionGo, missingNote, overviewSummary, securityTabOf, sourceNotices, type ActionGo, type SecuritySubTab } from "../domain/securityOverview.ts";
import { download, expiringSoon, feedWarning, fixFirstCsv, imagesCsv, keyParts, matcherStopped, ownersOf, readAt, vulnKeys } from "../domain/securityTriage.ts";

// Observability phase 5: security posture and runtime, and network.

interface TabProps { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number }
interface SecurityProps extends TabProps { teams?: Map<string, string> }

const count = (value: number) => Math.round(value).toLocaleString("en-GB");

function SeverityCells({ counts }: { counts: ObsSeverity }) {
  return <>
    <td className={`num${counts.critical ? " is-bad" : ""}`}>{counts.critical}</td>
    <td className={`num${counts.high ? " is-warn" : ""}`}>{counts.high}</td>
    <td className="num">{counts.medium}</td>
    <td className="num">{counts.low}</td>
  </>;
}

const TYPE_LABELS: Record<string, string> = { PROCESS_EXEC: "process started", PROCESS_EXIT: "process exited", PROCESS_KPROBE: "kprobe", PROCESS_TRACEPOINT: "tracepoint", PROCESS_LSM: "LSM" };

const postureState = (c: { critical: number; high: number }) => (c.critical ? "bad" : c.high ? "warn" : "info");

function since(at: string | null, now: number): string {
  if (!at) return "never";
  const seconds = Math.max(0, Math.round((now - Date.parse(at)) / 1000));
  if (seconds < 90) return "just now";
  if (seconds < 5400) return `${Math.round(seconds / 60)}m ago`;
  if (seconds < 172800) return `${Math.round(seconds / 3600)}h ago`;
  return `${Math.round(seconds / 86400)}d ago`;
}

const stale = (at: string | null, hours: number, now: number) => !at || now - Date.parse(at) > hours * 3600_000;

const STATUS_LABELS: Record<ObsFindingStatus, string> = { open: "Open", accepted: "Accepted risk", false_positive: "False positive", resolved: "Resolved" };

/** What each source said when it was read, so an empty table reads as "not scanned" rather than "clean". */
function Scanners({ s, read }: { s: ObsScanners; read: number }) {
  const stopped = matcherStopped(s, read);
  const rows: Array<[string, string, string, "ok" | "warn" | "bad"]> = [
    ["Configuration checks", s.posture_at ? `Last scan ${since(s.posture_at, read)}` : "Not reporting",
      !s.posture_at ? "Needs agent 0.14 or later in the cluster." : s.posture_complete ? "Workloads, roles and network policies." : "Roles or network policies could not be read: upgrade the agent's Helm chart to 0.14.2 or later.",
      !s.posture_at || stale(s.posture_at, 1, read) ? "bad" : s.posture_complete ? "ok" : "warn"],
    stopped ? ["Image vulnerabilities", `Stopped since ${shortDate(stopped.at)}`,
      `The hub's CVE matcher last matched images ${since(stopped.at, read)}. Results are missing until it runs again.`, "bad"]
      : ["Image vulnerabilities", s.vulndb_at ? `Database ${since(s.vulndb_at, read)}` : s.images ? "Scanning" : "Not reporting",
        (s.running_images ? `${count(s.images)} of ${count(s.running_images)} running images scanned.` : "No running images reported yet.") + (!s.vulndb_at && s.images ? " The vulnerability database's age is not reported." : ""),
        !s.vulndb_at ? (s.images ? "warn" : "bad") : stale(s.vulndb_at, 48, read) ? "bad" : s.images < s.running_images ? "warn" : "ok"],
    ["Threat detection", s.threat ? (s.threat_watching ? `Watching ${count(s.threat_watching)} workload${s.threat_watching === 1 ? "" : "s"}` : "Learning") : "Not reporting",
      s.threat ? `${count(s.threat_learning)} workloads still learning their usual programs (7 days).` : "Needs agent 0.14 or later on the nodes.",
      s.threat ? "ok" : "bad"],
  ];
  return <div className="obs-scanners" role="list" aria-label="Security sources">
    {rows.map(([title, value, note, tone]) => <div key={title} role="listitem" className={`card obs-scanner is-${tone}`}>
      <small>{title}</small><strong>{value}</strong><small className="muted">{note}</small>
    </div>)}
  </div>;
}

function StateChip({ state }: { state?: ObsFindingState }) {
  if (!state) return null;
  const until = state.expires_at ? ` until ${new Date(state.expires_at).toLocaleDateString("en-GB", { day: "numeric", month: "short", year: "numeric" })}` : "";
  return <span className={`obs-chip${state.status === "resolved" ? " is-ok" : ""}`} title={`${state.reason || ""} (${state.updated_by})`}>{STATUS_LABELS[state.status]}{until}</span>;
}

/** Accept a risk (reason, expiry), mark a false positive, resolve or reopen. */
function Decide({ api, workspace, item, keys, onSaved }: { api: ObservabilityApi; workspace: ObsWorkspace; item?: { key: string; state?: ObsFindingState }; keys?: string[]; onSaved: () => void }) {
  const [open, setOpen] = useState(false);
  const [status, setStatus] = useState<ObsFindingStatus>(item?.state?.status ?? "accepted");
  const [reason, setReason] = useState(item?.state?.reason ?? "");
  const [days, setDays] = useState(90);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  if (!open) return <button type="button" className={keys ? "button" : "button-link"} disabled={keys && !keys.length} onClick={() => setOpen(true)}>{keys ? `Decide on ${keys.length} finding${keys.length === 1 ? "" : "s"}` : item?.state ? "Change" : "Triage"}</button>;
  const needsReason = status === "accepted" || status === "false_positive";
  const save = async (next: ObsFindingStatus) => {
    setBusy(true);
    setError("");
    try {
      const expires = next === "accepted" ? new Date(Date.now() + days * 86400_000).toISOString() : undefined;
      if (keys) await api.setFindingStates(workspace.cluster, workspace.project, keys, next, next === "open" ? "" : reason, expires);
      else if (item) await api.setFindingState(workspace.cluster, workspace.project, item.key, next, next === "open" ? "" : reason, expires);
      setOpen(false);
      onSaved();
    } catch (e) {
      setError(e instanceof Error ? e.message : "The decision could not be saved");
    } finally {
      setBusy(false);
    }
  };
  return <form className="obs-decide" onSubmit={(e) => { e.preventDefault(); void save(status); }}>
    <label>Decision<select value={status} onChange={(e) => setStatus(e.target.value as ObsFindingStatus)}>
      <option value="accepted">Accept risk</option><option value="false_positive">False positive</option><option value="resolved">Resolved</option>
    </select></label>
    {needsReason && <label>Reason<input value={reason} maxLength={1000} required onChange={(e) => setReason(e.target.value)} placeholder="Why this is acceptable" /></label>}
    {status === "accepted" && <label>For<select value={days} onChange={(e) => setDays(Number(e.target.value))}>
      <option value={30}>30 days</option><option value={90}>90 days</option><option value={180}>180 days</option><option value={365}>1 year</option>
    </select></label>}
    <div className="obs-decide-actions">
      <button type="submit" className="button primary" disabled={busy || (needsReason && !reason.trim())}>Save</button>
      {item?.state && <button type="button" className="button" disabled={busy} onClick={() => void save("open")}>Reopen</button>}
      <button type="button" className="button-link" onClick={() => setOpen(false)}>Cancel</button>
    </div>
    {error && <small className="notice error">{error}</small>}
  </form>;
}

function WorkloadPanel({ api, workspace, range, target, canTriage, onClose }: { api: ObservabilityApi; workspace: ObsWorkspace; range: string; target: ObsWorkloadFindings; canTriage: boolean; onClose: () => void }) {
  const [version, setVersion] = useState(0);
  const { data, error } = usePageData<ObsSecurityWorkload>(() => api.securityWorkload(workspace.cluster, workspace.project, range, target.namespace, target.workload, target.kind), [api, workspace.cluster, workspace.project, range, target.namespace, target.workload, target.kind, version]);
  const saved = () => setVersion((v) => v + 1);
  return <SidePanel label={`Security of ${target.workload}`} onClose={onClose} header={<div><small className="muted">{target.namespace || "cluster-wide"} · {target.kind}</small><h3 className="obs-panel-title">{target.workload}</h3></div>}>
    {error ? <LoadError message={error} /> : !data ? <Skeleton lines={6} /> : <>
      <section className="obs-section">
        <h4>Configuration ({data.controls.length})</h4>
        {!data.controls.length ? <p className="muted">Every configuration check passes.</p> : <ul className="obs-finding-list">
          {data.controls.map((c) => <li key={c.key} className={`is-${c.severity === "critical" ? "bad" : c.severity === "high" ? "warn" : "info"}`}>
            <div className="obs-finding-head"><span className="obs-chip">{c.severity}</span><strong>{c.title || c.control}</strong><code className="muted">{c.control}</code><StateChip state={c.state} /></div>
            {c.remediation && <p className="muted">{c.remediation}</p>}
            {canTriage && <Decide api={api} workspace={workspace} item={c} onSaved={saved} />}
          </li>)}
        </ul>}
      </section>
      {target.namespace !== "" && <section className="obs-section">
        <h4>Image vulnerabilities</h4>
        <p className="muted">{count(data.counts.critical)} critical · {count(data.counts.high)} high · {count(data.counts.medium)} medium · {count(data.counts.low)} low. Critical and high are listed, fixable first.</p>
        {!data.vulnerabilities.length ? null : <div className="table-wrap ui-analytics-table-shell">
          <table className="ui-analytics-table obs-table">
            <thead><tr><th>Vulnerability</th><th>Package</th><th>Installed</th><th>Fixed in</th><th>Container</th><th>Decision</th></tr></thead>
            <tbody>{data.vulnerabilities.map((v) => <tr key={`${v.container}|${v.id}|${v.package}`} className={`obs-event-row is-${v.severity === "critical" ? "bad" : "warn"}`}>
              <td><EntityLink entity={{ kind: "cve", id: v.id }} code /><small className="muted obs-block">{v.severity}</small></td>
              <td>{v.package}</td>
              <td><code>{v.version}</code></td>
              <td>{v.fixed ? <code>{v.fixed}</code> : <span className="muted">no fix yet</span>}</td>
              <td>{v.container}</td>
              <td><StateChip state={v.state} />{canTriage && <Decide api={api} workspace={workspace} item={v} onSaved={saved} />}</td>
            </tr>)}</tbody>
          </table>
        </div>}
      </section>}
    </>}
  </SidePanel>;
}

/** Where a finding runs: the first two workloads, then how many more. */
function RunsIn({ workloads }: { workloads: ObsImagePlacement[] }) {
  const seen = new Set<string>();
  const list = workloads.filter((p) => {
    const k = `${p.namespace}/${p.workload}`;
    if (seen.has(k)) return false;
    seen.add(k);
    return true;
  });
  // The same workload name in two namespaces reads as a duplicate without them.
  const names = new Map<string, number>();
  for (const p of list) names.set(p.workload, (names.get(p.workload) ?? 0) + 1);
  return <>
    {list.slice(0, 2).map((p) => <span key={`${p.namespace}/${p.workload}`} className="obs-block"><EntityLink entity={{ kind: "workload", namespace: p.namespace, name: p.workload }}>{(names.get(p.workload) ?? 0) > 1 ? `${p.namespace}/${p.workload}` : p.workload}</EntityLink></span>)}
    {list.length > 2 && <small className="muted obs-block">+{list.length - 2} more</small>}
  </>;
}

const reasonTone = (reason: string) => (/known exploited/i.test(reason) || reason === "Used by ransomware" ? " is-bad" : reason.startsWith("EPSS") ? " is-warn" : "");

const shortDigest = (id: string) => id.replace(/^sha256:/, "").slice(0, 12);

/** What the ranking could not use, so a plain severity order is not read as exploit data. */
function feedNote(sources: ObsSecurityPriorities["sources"]): string {
  const missing = [sources.kev !== "ok" && "CISA KEV", sources.epss !== "ok" && "FIRST EPSS"].filter(Boolean);
  if (!missing.length) return "";
  return `${missing.join(" and ")} could not be reached${sources.epss === "partial" ? " for every vulnerability" : ""}, so the order leans on severity, fix and spread alone.`;
}

const EXPOSURE_LABELS: Record<string, string> = { internet: "Internet", ingress: "Ingress" };

/** How the workload is reached from outside, from network flows. */
function ExposureChip({ exposed }: { exposed?: ObsExposure }) {
  if (!exposed) return null;
  return <span className={`obs-chip${exposed === "internet" ? " is-bad" : " is-warn"}`} title={exposed === "internet" ? "Takes connections from outside the cluster" : "Takes connections from the ingress controller"}>{EXPOSURE_LABELS[exposed]}</span>;
}

const today = () => new Date().toISOString().slice(0, 10);

/** The vulnerabilities to fix first: exploited, likely exploited, critical, fixable, widespread. */
function FixFirst({ data, scanned, api, workspace, canTriage, owners, onSaved }: {
  data: ObsSecurityPriorities; scanned: boolean; api: ObservabilityApi; workspace: ObsWorkspace; canTriage: boolean;
  owners: (v: ObsPriorityVuln) => string[]; onSaved: () => void;
}) {
  const note = feedNote(data.sources);
  const [chosen, setChosen] = useState<Set<string>>(new Set());
  const picked = data.fix_first.filter((v) => chosen.has(v.id));
  const toggle = (id: string) => setChosen((prev) => { const next = new Set(prev); if (next.has(id)) next.delete(id); else next.add(id); return next; });
  const all = data.fix_first.length > 0 && picked.length === data.fix_first.length;
  return <div className="obs-section">
    <div className="ui-analytics-section-heading">
      <div><h3>Fix first</h3><p className="muted">Critical and high vulnerabilities in this workspace's running images, ranked by known exploitation (CISA KEV), the chance of exploitation in the next 30 days (FIRST EPSS), exposure to the internet or an ingress, severity, an available fix and how many workloads run them. A decision on a workload's finding takes it off this list for that workload.</p></div>
      {data.fix_first.length > 0 && <button type="button" className="button" onClick={() => download(`fix-first-${workspace.project}-${today()}.csv`, fixFirstCsv(data.fix_first))}>Export CSV</button>}
    </div>
    {note && <p className="notice obs-block">{note}</p>}
    {!data.fix_first.length && !scanned ? <EmptyCard icon="alert" title="Not scanned yet">
      <small className="muted obs-block">The ranking appears once image vulnerabilities report (see the sources above).</small></EmptyCard> : !data.fix_first.length ? <EmptyCard icon="check" tone="ok" title="Nothing to fix first">
      <small className="muted obs-block">{data.suppressed ? `${count(data.suppressed)} vulnerabilities have a decision on every workload that runs them.` : "No critical or high vulnerability in the running images."}</small></EmptyCard> : <>
      {canTriage && picked.length > 0 && <div className="obs-bulk" role="region" aria-label="Selected vulnerabilities">
        <strong>{picked.length} selected</strong><small className="muted">The decision applies to every workload that runs them.</small>
        <Decide key={[...chosen].join(",")} api={api} workspace={workspace} keys={vulnKeys(picked)} onSaved={() => { setChosen(new Set()); onSaved(); }} />
        <button type="button" className="button-link" onClick={() => setChosen(new Set())}>Clear</button>
      </div>}
      <div className="table-wrap ui-analytics-table-shell">
        <table className="ui-analytics-table obs-table obs-fix-first">
          <thead><tr>
            {canTriage && <th className="obs-check"><input type="checkbox" aria-label="Select all" checked={all} onChange={() => setChosen(all ? new Set() : new Set(data.fix_first.map((v) => v.id)))} /></th>}
            <th className="num">#</th><th>Vulnerability</th><th>Package</th><th>Why it ranks here</th><th>Runs in</th><th>Owner</th>
          </tr></thead>
          <tbody>{data.fix_first.map((v, i) => {
            const who = owners(v);
            return <tr key={v.id} className={`obs-event-row is-${v.kev ? "bad" : v.severity === "critical" ? "bad" : "warn"}${chosen.has(v.id) ? " is-selected" : ""}`}>
              {canTriage && <td className="obs-check"><input type="checkbox" aria-label={`Select ${v.id}`} checked={chosen.has(v.id)} onChange={() => toggle(v.id)} /></td>}
              <td className="num">{i + 1}</td>
              <td><EntityLink entity={{ kind: "cve", id: v.id }} code /><small className="muted obs-block">{v.severity}</small></td>
              <td><strong>{v.package}</strong><small className="muted obs-block">{v.fixed ? <><code>{v.version}</code> → <code>{v.fixed}</code></> : <><code>{v.version}</code> · no fix yet</>}{v.other_versions > 0 && <> · +{v.other_versions} other version{v.other_versions === 1 ? "" : "s"}</>}</small></td>
              <td><span className="obs-reasons">{v.reasons.map((r) => <span key={r} className={`obs-chip${reasonTone(r)}`}>{r}</span>)}</span></td>
              <td><RunsIn workloads={v.workloads} />{v.images > 1 && <small className="muted obs-block">in {v.images} images</small>}</td>
              <td>{who.length ? who.join(", ") : <span className="muted" title="No catalog entry names a team for these workloads">Unassigned</span>}</td>
            </tr>;
          })}</tbody>
        </table>
      </div>
      <p className="muted">Top {data.fix_first.length} of {count(data.total)} open critical and high vulnerabilities{data.suppressed ? `; ${count(data.suppressed)} more have a decision on every workload` : ""}. Owners come from the service catalog.</p>
    </>}
  </div>;
}

/** Images, most to gain first: one upgrade there fixes every workload that runs it. */
function ImagesView({ data, scanned, project }: { data: ObsSecurityPriorities | null; scanned: boolean; project: string }) {
  if (!data) return <Skeleton lines={4} />;
  if (!data.images.length && !scanned) return <EmptyCard icon="alert" title="Not scanned yet"><small className="muted obs-block">Results appear once the source above reports.</small></EmptyCard>;
  if (!data.images.length) return <EmptyCard icon="check" tone="ok" title="No vulnerable images"><small className="muted obs-block">No running image in this workspace carries a known vulnerability.</small></EmptyCard>;
  return <>
    <div className="obs-toolbar-end"><button type="button" className="button" onClick={() => download(`images-${project}-${today()}.csv`, imagesCsv(data.images))}>Export CSV</button></div>
    <div className="table-wrap ui-analytics-table-shell">
      <table className="ui-analytics-table obs-table">
        <thead><tr><th>Image</th><th>Runs in</th><th className="num">Critical</th><th className="num">High</th><th className="num">Fixable</th><th>Upgrade to remove the most</th></tr></thead>
        <tbody>{data.images.map((img: ObsImageRisk) => <tr key={img.image_id} className={`obs-event-row is-${postureState(img.counts)}`}>
          <td><strong>{img.containers.join(", ") || "image"}</strong>{img.tag && <code className="muted"> :{img.tag}</code>}
            <small className="muted obs-block"><EntityLink entity={{ kind: "image", name: img.image_id }} code>{shortDigest(img.image_id)}</EntityLink>{img.known_exploited > 0 && <> · <span className="obs-chip is-bad">{img.known_exploited} known exploited</span></>}{img.exposed && <> · <ExposureChip exposed={img.exposed} /></>}</small></td>
          <td><RunsIn workloads={img.workloads} /></td>
          <td className={`num${img.counts.critical ? " is-bad" : ""}`}>{img.counts.critical}</td>
          <td className={`num${img.counts.high ? " is-warn" : ""}`}>{img.counts.high}</td>
          <td className="num">{img.fixable}</td>
          <td>{!img.upgrades.length ? <span className="muted">{img.counts.critical + img.counts.high ? "No fix published yet" : "-"}</span> : <ul className="obs-upgrades">
            {img.upgrades.slice(0, 3).map((u) => <li key={u.package}><strong>{u.package}</strong> <code>{u.from}</code> → <code>{u.to}</code> <small className="muted">fixes {u.fixes}</small></li>)}
            {img.upgrades.length > 3 && <li><small className="muted">+{img.upgrades.length - 3} more packages</small></li>}
          </ul>}</td>
        </tr>)}</tbody>
      </table>
    </div>
  </>;
}

/** Roles, bindings and other cluster-wide objects: owned by the cluster admins, not one workspace. */
function ClusterView({ api, workspace, range, tick, canTriage, onOpen }: { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number; canTriage: boolean; onOpen: (f: ObsClusterFinding) => void }) {
  const [version, setVersion] = useState(0);
  const { data, error } = usePageData<{ findings: ObsClusterFinding[] }>(() => api.securityCluster(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick, version]);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={4} />;
  const findings = data.findings.filter((f) => !f.default);
  const defaults = data.findings.filter((f) => f.default);
  const table = (list: ObsClusterFinding[], triage: boolean) => <div className="table-wrap ui-analytics-table-shell">
    <table className="ui-analytics-table obs-table">
      <thead><tr><th>Object</th><th>Check</th><th>Severity</th>{triage && <th>Decision</th>}</tr></thead>
      <tbody>{list.map((f) => <tr key={f.key} className={`obs-event-row is-${f.state || f.default ? "info" : f.severity === "critical" ? "bad" : f.severity === "high" ? "warn" : "info"}`}>
        <td><button type="button" className="button-link" onClick={() => onOpen(f)}><strong>{f.object}</strong></button><small className="muted obs-block">{f.kind}</small></td>
        <td>{f.title || f.control}<small className="muted obs-block"><code>{f.control}</code>{f.remediation && !f.default && <> · {f.remediation}</>}</small></td>
        <td><span className="obs-chip">{f.severity}</span></td>
        {triage && <td><StateChip state={f.state} />{canTriage && <Decide api={api} workspace={workspace} item={f} onSaved={() => setVersion((n) => n + 1)} />}</td>}
      </tr>)}</tbody>
    </table>
  </div>;
  return <>
    {findings.length ? table(findings, true) : <EmptyCard icon="check" tone="ok" title="No cluster-level findings"><small className="muted obs-block">Every role, binding and cluster-wide object passes its checks{defaults.length ? ", apart from Kubernetes' own defaults below" : ""}.</small></EmptyCard>}
    {defaults.length > 0 && <details className="obs-explain-more obs-defaults">
      <summary>Kubernetes defaults ({defaults.length})</summary>
      <p className="muted">These objects ship with Kubernetes and fail a check by design: system:public-info-viewer lets anyone read the version and health endpoints, older clusters bind discovery to unauthenticated callers, and the admin and edit roles read secrets. They are shown as information and count nowhere. They are recognised by name.</p>
      {table(defaults, false)}
    </details>}
  </>;
}

const severityTone = (severity: string) => (severity === "critical" ? "bad" : severity === "high" ? "warn" : "info");

/** One configuration check and the workloads that fail it, with the manifest lines that fix it. */
function CheckPanel({ api, workspace, range, control, canTriage, onClose, onWorkload, onSaved }: {
  api: ObservabilityApi; workspace: ObsWorkspace; range: string; control: string; canTriage: boolean;
  onClose: () => void; onWorkload: (w: ObsWorkloadFindings) => void; onSaved: () => void;
}) {
  const [version, setVersion] = useState(0);
  const [chosen, setChosen] = useState<Set<string>>(new Set());
  const { data, error } = usePageData<ObsSecurityCheckDetail>(() => api.securityCheck(workspace.cluster, workspace.project, range, control), [api, workspace.cluster, workspace.project, range, control, version]);
  const saved = () => { setChosen(new Set()); setVersion((n) => n + 1); onSaved(); };
  const toggle = (key: string) => setChosen((prev) => { const next = new Set(prev); if (next.has(key)) next.delete(key); else next.add(key); return next; });
  const open = data?.workloads.filter((w) => !w.state || w.state.status === "open") ?? [];
  return <SidePanel label={`Check ${control}`} onClose={onClose} header={<div><small className="muted">{control}{data ? ` · ${data.check.severity}` : ""}</small><h3 className="obs-panel-title">{data?.check.title || control}</h3></div>}>
    {error ? <LoadError message={error} /> : !data ? <Skeleton lines={6} /> : <>
      <section className="obs-section">
        <h4>Fix</h4>
        <p className="muted">{data.check.remediation}</p>
        {data.check.snippet && <CopyBlock code={data.check.snippet} label="Manifest" />}
      </section>
      <section className="obs-section">
        <h4>Workloads ({count(data.check.workloads)}{data.check.decided ? `, ${count(data.check.decided)} decided` : ""})</h4>
        {canTriage && chosen.size > 0 && <div className="obs-bulk" role="region" aria-label="Selected workloads">
          <strong>{chosen.size} selected</strong>
          <Decide key={[...chosen].join(",")} api={api} workspace={workspace} keys={[...chosen]} onSaved={saved} />
          <button type="button" className="button-link" onClick={() => setChosen(new Set())}>Clear</button>
        </div>}
        <Paged rows={data.workloads} reset={control}>{(page, pager) => <>
          <div className="table-wrap ui-analytics-table-shell">
            <table className="ui-analytics-table obs-table">
              <thead><tr>
                {canTriage && <th className="obs-check"><input type="checkbox" aria-label="Select every open workload" checked={open.length > 0 && open.every((w) => chosen.has(w.key))} onChange={() => setChosen(open.every((w) => chosen.has(w.key)) ? new Set() : new Set(open.map((w) => w.key)))} /></th>}
                <th>Namespace</th><th>Workload</th><th>Decision</th>
              </tr></thead>
              <tbody>{page.map((w) => <tr key={w.key} className={chosen.has(w.key) ? "is-selected" : undefined}>
                {canTriage && <td className="obs-check"><input type="checkbox" aria-label={`Select ${w.workload}`} checked={chosen.has(w.key)} onChange={() => toggle(w.key)} /></td>}
                <td><EntityLink entity={{ kind: "namespace", name: w.namespace }} /></td>
                <td><button type="button" className="obs-link" onClick={() => onWorkload({ namespace: w.namespace, workload: w.workload, kind: w.kind, containers: [], vulnerabilities: { critical: 0, high: 0, medium: 0, low: 0 }, misconfigurations: { critical: 0, high: 0, medium: 0, low: 0 } })}><strong>{w.workload}</strong></button><small className="muted obs-block">{w.kind}</small></td>
                <td><StateChip state={w.state} />{canTriage && <Decide api={api} workspace={workspace} item={w} onSaved={saved} />}</td>
              </tr>)}</tbody>
            </table>
          </div>
          {pager}
        </>}</Paged>
      </section>
    </>}
  </SidePanel>;
}

/** Configuration checks across the workspace's workloads, one row each: what fails where, and how to fix it. */
function ChecksView({ api, workspace, range, tick, canTriage, open, setOpen, onWorkload }: {
  api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number; canTriage: boolean;
  open: string | null; setOpen: (control: string | null) => void; onWorkload: (w: ObsWorkloadFindings) => void;
}) {
  const [version, setVersion] = useState(0);
  const { data, error } = usePageData<ObsSecurityChecks>(() => api.securityChecks(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick, version]);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={5} />;
  if (!data.checks.length) return <EmptyCard icon="check" tone="ok" title="No misconfigurations"><small className="muted obs-block">Every workload in this workspace passes its configuration checks.</small></EmptyCard>;
  const h = data.hardening;
  return <>
    {h && <div className="card obs-hardening">
      <strong>One change clears {count(h.findings)} findings on {count(h.workloads)} workloads</strong>
      <small className="muted">Most workloads fail the same hygiene checks together ({h.controls.join(", ")}). This pod spec fixes them at once. Leave out automountServiceAccountToken for an app that calls the Kubernetes API, and mount an emptyDir wherever the app writes files.</small>
      <details className="obs-explain-more"><summary>Show the pod spec</summary><CopyBlock code={h.snippet} label="Pod spec" /></details>
    </div>}
    <div className="table-wrap ui-analytics-table-shell">
      <table className="ui-analytics-table obs-table">
        <thead><tr><th>Check</th><th>Severity</th><th className="num">Workloads</th><th>How to fix</th></tr></thead>
        <tbody>{data.checks.map((c) => <tr key={c.control} className={`obs-row-open obs-event-row is-${c.workloads ? severityTone(c.severity) : "info"}`} tabIndex={0} onClick={() => setOpen(c.control)} onKeyDown={(e) => { if (e.key === "Enter") setOpen(c.control); }}>
          <td className="wrap-cell obs-check-title"><strong>{c.title || c.control}</strong><small className="muted obs-block"><code>{c.control}</code></small></td>
          <td><span className="obs-chip">{c.severity}</span></td>
          <td className="num" data-sort={c.workloads}>{count(c.workloads)}<small className="muted obs-block">{count(c.namespaces)} namespace{c.namespaces === 1 ? "" : "s"}</small>{c.decided > 0 && <small className="muted obs-block">+{count(c.decided)} decided</small>}</td>
          <td className="obs-check-fix"><small className="muted">{c.remediation}</small></td>
        </tr>)}</tbody>
      </table>
    </div>
    <p className="muted">{count(data.findings)} open findings on {count(data.workloads)} workloads. Open a check for the workloads that fail it and the manifest lines that fix it.</p>
    {open && <CheckPanel api={api} workspace={workspace} range={range} control={open} canTriage={canTriage} onClose={() => setOpen(null)} onWorkload={onWorkload} onSaved={() => setVersion((n) => n + 1)} />}
  </>;
}

const KIND_LABELS: Record<string, string> = { vuln: "Vulnerability", control: "Configuration", signal: "Threat signal" };

/** Every stored decision, accepted risks ending soonest first, so none lapses unseen. */
function Decisions({ api, workspace, tick, version, canTriage, onSaved }: { api: ObservabilityApi; workspace: ObsWorkspace; tick: number; version: number; canTriage: boolean; onSaved: () => void }) {
  const [all, setAll] = useState(false);
  const { data, error } = usePageData<{ decisions: ObsFindingDecision[] }>(() => api.securityDecisions(workspace.cluster, workspace.project), [api, workspace.cluster, workspace.project, tick, version]);
  if (error) return <div className="obs-section"><h3>Decisions</h3><LoadError message={error} /></div>;
  if (!data) return null;
  const soon = expiringSoon(data.decisions);
  const rows = all ? data.decisions : soon;
  return <div className="obs-section">
    <div className="ui-analytics-section-heading">
      <div><h3>Decisions</h3><p className="muted">{soon.length ? `${count(soon.length)} accepted risk${soon.length === 1 ? " ends" : "s end"} within 14 days or already ended: renew it with a new reason, or fix it.` : `No accepted risk ends within 14 days. ${count(data.decisions.length)} decision${data.decisions.length === 1 ? "" : "s"} in this workspace.`}</p></div>
      {data.decisions.length > 0 && <div className="obs-subtabs" role="tablist" aria-label="Decisions shown">
        <button type="button" role="tab" aria-selected={!all} className={!all ? "active" : ""} onClick={() => setAll(false)}>Ending soon ({soon.length})</button>
        <button type="button" role="tab" aria-selected={all} className={all ? "active" : ""} onClick={() => setAll(true)}>All ({data.decisions.length})</button>
      </div>}
    </div>
    {rows.length > 0 && <div className="table-wrap ui-analytics-table-shell">
      <table className="ui-analytics-table obs-table">
        <thead><tr><th>Finding</th><th>Where</th><th>Decision</th><th>Reason</th><th>By</th><th /></tr></thead>
        <tbody>{rows.map((d) => {
          const k = keyParts(d.key);
          const ended = d.expires_at && Date.parse(d.expires_at) < Date.now();
          return <tr key={d.key} className={`obs-event-row is-${ended ? "bad" : soon.includes(d) ? "warn" : "info"}`}>
            <td>{k.kind === "vuln" ? <EntityLink entity={{ kind: "cve", id: k.id }} code /> : <code>{k.id}</code>}<small className="muted obs-block">{KIND_LABELS[k.kind] ?? k.kind}</small></td>
            <td>{k.namespace ? <>{k.namespace} / {k.workload}</> : <>{k.workload} <small className="muted">cluster-wide</small></>}</td>
            <td><StateChip state={d} />{ended && <small className="obs-block is-bad">ended</small>}</td>
            <td>{d.reason || "-"}</td>
            <td>{d.updated_by}<small className="muted obs-block">{d.updated_at ? shortDate(d.updated_at) : ""}</small></td>
            <td>{canTriage && <Decide api={api} workspace={workspace} item={{ key: d.key, state: d }} onSaved={onSaved} />}</td>
          </tr>;
        })}</tbody>
      </table>
    </div>}
  </div>;
}

const days = (v: number | null | undefined) => (v === null || v === undefined ? "-" : v < 1 ? "under a day" : `${v.toFixed(v < 10 ? 1 : 0)} days`);
const shortDate = (at: string) => new Date(at).toLocaleDateString("en-GB", { day: "numeric", month: "short", year: "numeric" });

/** How the workspace's critical and high vulnerabilities change, and which stay open past their window. */
function TrendSla({ api, workspace, tick, version }: { api: ObservabilityApi; workspace: ObsWorkspace; tick: number; version: number }) {
  const [span, setSpan] = useState<"30d" | "90d">("30d");
  const { data, error } = usePageData<ObsSecurityTrend>(() => api.securityTrend(workspace.cluster, workspace.project, span), [api, workspace.cluster, workspace.project, span, tick, version]);
  const overdue = data ? data.overdue.critical + data.overdue.high : 0;
  return <div className="obs-section">
    <div className="ui-analytics-section-heading">
      <div><h3>Trend and SLA</h3><p className="muted">{data ? `Critical findings are due within ${data.policy.critical_days} days, high within ${data.policy.high_days}, and known exploited ones (CISA KEV) within ${data.policy.kev_days}. A finding is one vulnerability in one workload; it counts as fixed once it has been gone for two hours.` : "How open critical and high vulnerabilities change, and which stay open past their fix window."}</p></div>
      <div className="obs-subtabs" role="tablist" aria-label="Trend range">
        {(["30d", "90d"] as const).map((k) => <button key={k} type="button" role="tab" aria-selected={span === k} className={span === k ? "active" : ""} onClick={() => setSpan(k)}>{k === "30d" ? "30 days" : "90 days"}</button>)}
      </div>
    </div>
    {error ? <LoadError message={error} /> : !data ? <Skeleton lines={5} /> : <>
      {!data.tracking_since ? <EmptyCard icon="alert" title="History not recorded yet"><small className="muted obs-block">Ages, overdue findings and time to fix appear after the first pass, within 30 minutes. The chart below already reads the past.</small></EmptyCard> : <div className="card-grid obs-stats">
        <Stat label="Overdue" value={count(overdue)} state={overdue ? "bad" : undefined} note={`${count(data.overdue.critical)} critical · ${count(data.overdue.high)} high${data.overdue_kev ? ` · ${count(data.overdue_kev)} known exploited` : ""}`} />
        <Stat label="Open critical and high" value={count(data.open_now.critical + data.open_now.high)} note={`${count(data.open_now.critical)} critical · ${count(data.open_now.high)} high${data.decided ? ` · ${count(data.decided)} more with a decision` : ""}`} />
        <Stat label="New / fixed" value={`+${count(data.new.critical + data.new.high)} / −${count(data.fixed.critical + data.fixed.high)}`} note={`in the last ${span === "30d" ? "30" : "90"} days`} state={data.new.critical + data.new.high > data.fixed.critical + data.fixed.high ? "warn" : undefined} />
        <Stat label="Mean time to fix" value={days(data.mean_days_to_fix.critical)} note={`critical · high ${days(data.mean_days_to_fix.high)}`} />
      </div>}
      <TimeChart title="Open vulnerabilities" hint="critical and high, in running workloads" series={data.open.map((s) => ({ ...s, name: s.name === "critical" ? "Critical" : "High" }))} rangeKey={data.range} format={(v) => count(v)} integer />
      {data.tracking_since && <>
        <div className="table-wrap ui-analytics-table-shell">
          <table className="ui-analytics-table obs-table obs-age-table">
            <caption className="muted">How long open findings have been open</caption>
            <thead><tr><th>Severity</th>{data.ages.map((a) => <th key={a.label} className="num">{a.label}</th>)}</tr></thead>
            <tbody>
              <tr><td>Critical</td>{data.ages.map((a, i) => <td key={a.label} className={`num${a.critical && i >= 2 ? " is-bad" : ""}`}>{count(a.critical)}</td>)}</tr>
              <tr><td>High</td>{data.ages.map((a, i) => <td key={a.label} className={`num${a.high && i >= 3 ? " is-bad" : ""}`}>{count(a.high)}</td>)}</tr>
            </tbody>
          </table>
        </div>
        <h4 className="obs-subhead">Longest overdue</h4>
        {!data.oldest_overdue.length ? <p className="muted">Nothing is past its fix window.</p> : <div className="table-wrap ui-analytics-table-shell">
          <table className="ui-analytics-table obs-table">
            <thead><tr><th>Vulnerability</th><th>Workload</th><th>Package</th><th className="num">Open for</th><th className="num">Window</th><th className="num">Overdue by</th></tr></thead>
            <tbody>{data.oldest_overdue.map((f) => <tr key={`${f.namespace}/${f.workload}/${f.vuln}`} className={`obs-event-row is-${f.kev || f.severity === "critical" ? "bad" : "warn"}`}>
              <td><EntityLink entity={{ kind: "cve", id: f.vuln }} code /><small className="muted obs-block">{f.severity}{f.kev ? " · known exploited" : ""}</small></td>
              <td><EntityLink entity={{ kind: "workload", namespace: f.namespace, name: f.workload }} /><small className="muted obs-block">{f.namespace}</small></td>
              <td>{f.package || "-"}<small className="muted obs-block">{f.fixed ? <>fixed in <code>{f.fixed}</code></> : "no fix yet"}</small></td>
              <td className="num">{days(f.age_days)}{f.estimated && <small className="muted obs-block">estimated</small>}</td>
              <td className="num">{f.due_days} days</td>
              <td className="num is-bad">{days(f.overdue_days)}</td>
            </tr>)}</tbody>
          </table>
        </div>}
        <p className="muted">History recorded since {shortDate(data.tracking_since)}.{data.estimated ? ` ${count(data.estimated)} findings that were already open then are dated from when their workload started running the image, as far back as the hub's metrics reach, so their real age can be longer (marked estimated). They do not count as new.` : ""}</p>
      </>}
    </>}
  </div>;
}

type PostureView = "vulnerabilities" | "misconfigurations" | "images" | "cluster";

/** The Security page's address filter: f.security={"tab":"misconfigurations","check":"AE-017"}. */
type SecurityUi = { tab?: Exclude<SecuritySubTab, "overview">; posture?: Exclude<PostureView, "vulnerabilities">; by?: "workload"; check?: string; programs?: "new" };

const NO_COUNTS = { critical: 0, high: 0, medium: 0, low: 0 };

/** A workload's security panel opened from a name alone: it reads its own findings. */
const panelTarget = (namespace: string, workload: string, kind: string): ObsWorkloadFindings => ({ namespace, workload, kind, containers: [], vulnerabilities: NO_COUNTS, misconfigurations: NO_COUNTS });

const RISK_PARTS: ReadonlyArray<readonly [keyof ObsRiskyWorkload["parts"], string]> = [["known_exploited", "Known exploited"], ["signals", "Open signals"], ["fixable", "Critical with a fix"], ["checks", "Failed checks"], ["overdue", "Past the fix window"]];

/** A workload's risk against the riskiest one, split by what it comes from. */
function RiskBar({ w, top }: { w: ObsRiskyWorkload; top: number }) {
  const parts = RISK_PARTS.filter(([k]) => w.parts[k] > 0);
  const text = parts.map(([k, label]) => `${label} ${Math.round(w.parts[k])}`).join(" · ");
  return <span className="obs-risk" title={text}><b>{Math.round(w.score)}</b>
    <span className="obs-risk-track" role="img" aria-label={text}>{parts.map(([k]) => <i key={k} className={`is-${k}`} style={{ width: `${(w.parts[k] / top) * 100}%` }} />)}</span></span>;
}

/** Security › Overview: what to do first, the riskiest workloads and the last 30 days. */
function SecurityOverviewView({ api, workspace, range, tick, version, onGo, onWorkload }: { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number; version: number; onGo: (go: ActionGo) => void; onWorkload: (w: ObsRiskyWorkload) => void }) {
  const { data, error } = usePageData<ObsSecurityOverview>(() => api.securityOverview(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick, version]);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={6} />;
  const summary = overviewSummary(data.totals);
  const missing = missingNote(data.missing);
  const trend = data.trend;
  return <>
    {sourceNotices(data.sources).map((s) => <p key={s.name} className={`notice obs-block${s.state === "stopped" ? " error" : s.state === "stale" ? " warning" : ""}`} role={s.state === "stopped" ? "alert" : undefined}><strong>{s.label}:</strong> {s.note}</p>)}
    {missing && <p className="notice warning obs-block">{missing}</p>}
    <div className="obs-section">
      <div className="ui-analytics-section-heading"><div><h3>What to do first</h3><p className="muted">Known exploited vulnerabilities on workloads reached from outside come first, then high signals not closed, other known exploited vulnerabilities, failed checks on exposed workloads, findings past their fix window, cluster objects and accepted risks that end soon. Open an item where it is handled; a decision takes it off this list.</p>
        {summary.length > 0 && <p className="obs-block"><strong>Waiting:</strong> {summary.join(" · ")}</p>}</div></div>
      {!data.actions.length ? <EmptyCard icon="check" tone="ok" title="Nothing urgent">
        <small className="muted obs-block">No known exploited vulnerability, open high signal or high failed check on an exposed workload{data.missing.length ? " in what could be read" : ""}.</small></EmptyCard> : <div className="table-wrap ui-analytics-table-shell">
        <table className="ui-analytics-table obs-table">
          <thead><tr><th className="num">#</th><th>What</th><th>Where</th><th>Why it ranks here</th></tr></thead>
          <tbody>{data.actions.map((a, i) => <tr key={`${a.kind}|${a.target ?? ""}|${a.namespace ?? ""}|${a.workload ?? ""}`} className={`obs-event-row is-${a.severity === "critical" || a.severity === "high" ? "bad" : "warn"}`}>
            <td className="num">{i + 1}</td>
            <td><button type="button" className="obs-link obs-action-title" title={GO_LABELS[a.view]} onClick={() => onGo(actionGo(a))}>{a.title}</button><small className="muted obs-block">{a.severity}{a.detail ? ` · ${a.detail}` : ""}</small></td>
            <td>{a.workload ? <><EntityLink entity={{ kind: "workload", namespace: a.namespace ?? "", name: a.workload }} /><small className="muted obs-block">{a.namespace}</small></> : a.kind === "cluster" ? "cluster-wide" : "-"}</td>
            <td><span className="obs-reasons">{a.reasons.map((r) => <span key={r} className={`obs-chip${reasonTone(r)}`}>{r}</span>)}</span></td>
          </tr>)}</tbody>
        </table>
      </div>}
      {data.more_actions > 0 && <p className="muted obs-block">{count(data.more_actions)} more in the tabs above.</p>}
    </div>
    <div className="obs-section">
      <div className="ui-analytics-section-heading"><div><h3>Riskiest workloads</h3><p className="muted">Weighed by known exploited and fixable critical vulnerabilities, failed checks, open signals and findings past their fix window; a workload reached from outside weighs more. Open one for what to fix.</p>
        {data.workloads.length > 0 && <p className="obs-risk-key">{RISK_PARTS.filter(([k]) => data.workloads.some((w) => w.parts[k] > 0)).map(([k, label]) => <span key={k}><i className={`is-${k}`} aria-hidden="true" />{label}</span>)}</p>}</div></div>
      {!data.workloads.length ? <p className="muted obs-empty">No workload carries a known exploited vulnerability, a critical finding or an open signal.</p> : <div className="table-wrap ui-analytics-table-shell">
        <table className="ui-analytics-table obs-table obs-risk-table" data-own-filter="">
          <thead><tr><th>Workload</th><th>Risk</th><th>Why it ranks here</th></tr></thead>
          <tbody>{data.workloads.map((w) => <tr key={`${w.namespace}/${w.kind}/${w.workload}`} className="obs-row-open" tabIndex={0} onClick={() => onWorkload(w)} onKeyDown={(e) => { if (e.key === "Enter") onWorkload(w); }}>
            <td><strong>{w.workload}</strong><small className="muted obs-block">{w.namespace} · {w.kind}</small></td>
            <td data-sort={w.score}><RiskBar w={w} top={data.workloads[0]!.score} /></td>
            <td><span className="obs-reasons">{w.reasons.map((r) => <span key={r} className={`obs-chip${reasonTone(r)}`}>{r}</span>)}</span></td>
          </tr>)}</tbody>
        </table>
      </div>}
    </div>
    {(trend.vulnerabilities.length > 0 || trend.misconfigurations.length > 0 || trend.detections.length > 0) && <div className="obs-section">
      <div className="ui-analytics-section-heading"><div><h3>Last 30 days</h3><p className="muted">Open critical and high vulnerabilities and failed checks in this workspace's workloads, and threat detections by severity.</p></div></div>
      <div className="obs-chart-grid is-three">
        <TimeChart title="Open vulnerabilities" hint="critical and high" series={trend.vulnerabilities.map((s) => ({ ...s, name: s.name === "critical" ? "Critical" : "High" }))} rangeKey="30d" format={count} integer />
        <TimeChart title="Failed checks" hint="critical and high" series={trend.misconfigurations.map((s) => ({ ...s, name: s.name === "critical" ? "Critical" : "High" }))} rangeKey="30d" format={count} integer />
        <TimeChart title="Threat detections" hint="per severity" series={trend.detections} rangeKey="30d" format={count} integer />
      </div>
    </div>}
  </>;
}

/** The programs behind a Runtime row; names is null until the exec log answered. */
function RuntimeProgramsCell({ row, names, failed, range }: { row: ObsRuntimeRow; names: ObsRuntimePrograms | null; failed: boolean; range: string }) {
  if (row.binary) return <code>{row.binary}</code>;
  if (!names) return <span className="muted">{failed ? "Not read" : "Reading…"}</span>;
  const found = programsOf(row, names);
  if (!found) return <span className="muted">None logged</span>;
  const name = (p: ObsNameCount) => <span key={p.name}><code title={`Started ${count(p.count)} time${Math.round(p.count) === 1 ? "" : "s"} in ${namesCover(names, range)}`}>{p.name}</code>
    {byRuntime(p.name) && <small className="muted" title="Started by the container runtime, not by the workload: it sets up a process, such as a health check, or the pod itself. Any other program run from memory is a threat signal (TD-007)."> container runtime</small>}</span>;
  const hidden = found.rest.length + found.unnamed;
  return <>
    <span className="obs-programs">{found.shown.map(name)}</span>
    {hidden > 0 && <details className="obs-explain-more"><summary>{count(hidden)} more</summary>
      <span className="obs-programs">{found.rest.map(name)}{found.unnamed > 0 && <small className="muted">and {count(found.unnamed)} started less often</small>}</span>
    </details>}
  </>;
}

export function SecurityTab({ api, workspace, range, tick, teams }: SecurityProps) {
  const [version, setVersion] = useState(0);
  const { data, error } = usePageData<ObsSecurity>(() => api.security(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick, version]);
  // What is shown lives in the address, so a link opens the same view (and check).
  const [ui, setUi] = useUrlFilter<SecurityUi>("security", {});
  const tab = securityTabOf(ui);
  // Each tab has its own posture views: by workload or image, or in workloads or cluster-wide.
  const view: PostureView = tab === "misconfigurations" ? (ui.posture === "cluster" ? "cluster" : "misconfigurations") : ui.posture === "images" ? "images" : "vulnerabilities";
  const setTab = (next: SecuritySubTab) => setUi({ tab: next === "overview" ? undefined : next, by: ui.by, programs: ui.programs }, { push: true });
  const nav = useObsNav();
  // An Overview item opens where it is handled: its tab (and its CVE), or its signal on the Signals page.
  const go = (target: ActionGo) => {
    if ("signal" in target) {
      if (nav?.view) nav.view("siem", { signal: target.signal });
      else setTab("threats");
      return;
    }
    setUi({ tab: target.tab === "overview" ? undefined : target.tab, posture: target.posture, by: ui.by, programs: ui.programs }, { push: true });
    if (target.entity) nav?.open(target.entity);
  };
  const byCheck = ui.by !== "workload";
  const onlyNew = ui.programs === "new";
  const setView = (next: PostureView) => setUi({ ...ui, posture: next === "vulnerabilities" ? undefined : next, check: undefined });
  const setByCheck = (next: boolean) => setUi({ ...ui, by: next ? undefined : "workload", check: undefined });
  const setOnlyNew = (next: boolean) => setUi({ ...ui, programs: next ? "new" : undefined });
  const setCheck = (control: string | null) => setUi({ ...ui, check: control ?? undefined }, { push: control !== null });
  // Fix first and Images are on the Vulnerabilities tab: read there only.
  const vulnTab = tab === "vulnerabilities";
  // Owners only: without the catalog the column reads Unassigned.
  const catalog = usePageData<ObsCatalog | null>(() => (vulnTab ? api.catalog(workspace.cluster, workspace.project) : Promise.resolve(null)), [api, workspace.cluster, workspace.project, vulnTab]);
  const owners = (v: ObsPriorityVuln) => ownersOf(v.workloads, catalog.data?.services ?? [], teams ?? new Map());
  const priorities = usePageData<ObsSecurityPriorities | null>(() => (vulnTab ? api.securityPriorities(workspace.cluster, workspace.project, range) : Promise.resolve(null)), [api, workspace.cluster, workspace.project, range, tick, version, vulnTab]);
  const [selected, setSelected] = useState<ObsWorkloadFindings | null>(null);
  // A read of the exec log: only with the Threats tab open and a workload to name programs for.
  const named = tab === "threats" && needsNames(data?.runtime);
  const programs = usePageData<ObsRuntimePrograms | null>(() => (named ? api.securityPrograms(workspace.cluster, workspace.project, range) : Promise.resolve(null)), [api, workspace.cluster, workspace.project, range, tick, named]);
  const names = programs.error ? null : programs.data;
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={6} />;
  const v = data.vulnerabilities;
  const m = data.misconfigurations;
  const clusterTotal = data.cluster_findings.critical + data.cluster_findings.high + data.cluster_findings.medium + data.cluster_findings.low;
  const rows = data.workloads.filter((w) => {
    const c = view === "misconfigurations" ? w.misconfigurations : w.vulnerabilities;
    return c.critical + c.high + c.medium + c.low > 0;
  });
  const signals = data.signals ?? [];
  const openSignals = signals.filter((s) => !s.state);
  const scanned = view === "misconfigurations" ? Boolean(data.scanners?.posture_at) : Boolean(data.scanners?.vulndb_at);
  const feed = feedWarning(data.scanners, readAt(data.generated_at));
  const fresh = data.runtime.filter((r) => r.new);
  const runtime = onlyNew && !data.runtime_new_missing ? fresh : data.runtime;
  const saved = () => setVersion((n) => n + 1);
  // The posture section, on the Vulnerabilities and Misconfigurations tabs with their own views.
  const posture = <div className="obs-section">
      <div className="ui-analytics-section-heading">
        <div><h3>{tab === "misconfigurations" ? "Failed checks" : "Where they run"}</h3><p className="muted">{view === "cluster" ? "Roles, bindings and other cluster-wide objects that fail a check. The cluster admins own these; they affect every workspace in the cluster." : view === "images" ? "Running images by what upgrading them removes: one image upgrade fixes every workload that runs it. Open an image for its full list." : view === "misconfigurations" && byCheck ? "Kubernetes configuration checks across this workspace's workloads, one row per check. Open a check for the workloads that fail it and the fix." : view === "misconfigurations" ? "Kubernetes configuration checks per workload in this workspace's namespaces. Open a workload for what to fix." : "Image vulnerabilities per workload in this workspace's namespaces. Open a workload for what to fix."}</p></div>
        <div className="obs-subtabs" role="tablist" aria-label="Shown">
          {(tab === "misconfigurations" ? [["misconfigurations", "In workloads"], ["cluster", `Cluster-wide${clusterTotal ? ` (${count(clusterTotal)})` : ""}`]] as const : [["vulnerabilities", "By workload"], ["images", "By image"]] as const).map(([id, text]) => <button key={id} type="button" role="tab" aria-selected={view === id} className={view === id ? "active" : ""} onClick={() => setView(id)}>{text}</button>)}
        </div>
      </div>
      {view === "misconfigurations" && Boolean(data.scanners?.posture_at) && <div className="obs-subtabs obs-block" role="tablist" aria-label="Misconfigurations shown">
        <button type="button" role="tab" aria-selected={byCheck} className={byCheck ? "active" : ""} onClick={() => setByCheck(true)}>By check</button>
        <button type="button" role="tab" aria-selected={!byCheck} className={!byCheck ? "active" : ""} onClick={() => setByCheck(false)}>By workload</button>
      </div>}
      {view === "misconfigurations" && byCheck && Boolean(data.scanners?.posture_at) ? <ChecksView api={api} workspace={workspace} range={range} tick={tick} canTriage={data.can_triage} open={ui.check ?? null} setOpen={setCheck} onWorkload={setSelected} />
        : view === "cluster" ? <ClusterView api={api} workspace={workspace} range={range} tick={tick} canTriage={data.can_triage} onOpen={(f) => setSelected({ namespace: "", workload: f.object, kind: f.kind, containers: [], vulnerabilities: { critical: 0, high: 0, medium: 0, low: 0 }, misconfigurations: { critical: 0, high: 0, medium: 0, low: 0 } })} />
        : view === "images" ? (priorities.error ? <LoadError message={priorities.error} /> : <ImagesView data={priorities.data} scanned={scanned} project={workspace.project} />) : !rows.length ? <EmptyCard icon={scanned ? "check" : "alert"} tone={scanned ? "ok" : undefined} title={!scanned ? "Not scanned yet" : view === "vulnerabilities" ? "No CVE findings" : "No misconfigurations"}>
        <small className="muted obs-block">{scanned ? "Every workload in this workspace passes." : "Results appear once the source above reports."}</small></EmptyCard> : <div className="table-wrap ui-analytics-table-shell">
        <table className="ui-analytics-table obs-table">
          <thead><tr><th>Namespace</th><th>Workload</th><th>Container</th><th className="num">Critical</th><th className="num">High</th><th className="num">Medium</th><th className="num">Low</th></tr></thead>
          <tbody>{rows.map((w) => <tr key={`${w.namespace}/${w.kind}/${w.workload}`} className={`obs-row-open obs-event-row is-${postureState(view === "vulnerabilities" ? w.vulnerabilities : w.misconfigurations)}`} tabIndex={0} onClick={() => setSelected(w)} onKeyDown={(e) => { if (e.key === "Enter") setSelected(w); }}>
            <td>{w.namespace ? <EntityLink entity={{ kind: "namespace", name: w.namespace }} /> : "cluster-wide"}</td>
            <td><EntityLink entity={{ kind: "workload", namespace: w.namespace, name: w.workload }} /><small className="muted obs-block">{w.kind}</small></td>
            <td>{w.containers.join(", ") || "-"}</td>
            <SeverityCells counts={view === "misconfigurations" ? w.misconfigurations : w.vulnerabilities} />
          </tr>)}</tbody>
        </table>
      </div>}
    </div>;
  return <div className="obs-page">
    {feed && <p className="notice error obs-block" role="alert"><strong>Vulnerability results may be out of date.</strong> {feed}</p>}
    <div className="card-grid obs-stats">
      <Stat label="CVE critical" value={count(v.critical)} state={v.critical ? "bad" : undefined} note={`${count(v.high)} high · ${count(v.medium)} medium`} />
      <Stat label="Misconfig high+" value={count(m.critical + m.high)} state={m.critical + m.high ? "warn" : undefined} note={`${count(m.medium + m.low)} other`} />
      <Stat label="Threat signals" value={count(openSignals.length)} state={openSignals.some((s) => s.severity === "critical" || s.severity === "high") ? "bad" : openSignals.length ? "warn" : undefined} note={`open, in ${rangeText(data.range)}`} />
      <Stat label="Cluster-level findings" value={count(clusterTotal)} note="roles and bindings: owned by the cluster admins" />
    </div>
    {data.scanners && <Scanners s={data.scanners} read={readAt(data.generated_at)} />}
    <Tabs value={tab} onChange={setTab} label="Security views" tabs={[["overview", "Overview"], ["vulnerabilities", "Vulnerabilities"], ["misconfigurations", "Misconfigurations"], ["threats", "Threats", openSignals.length || undefined], ["paths", "Paths to data"], ["decisions", "Decisions"]]} />
    {tab === "overview" && <SecurityOverviewView api={api} workspace={workspace} range={range} tick={tick} version={version} onGo={go} onWorkload={(w) => setSelected(panelTarget(w.namespace, w.workload, w.kind))} />}
    {tab === "vulnerabilities" && <>
      {priorities.error ? <LoadError message={priorities.error} /> : priorities.data ? <FixFirst data={priorities.data} scanned={Boolean(data.scanners?.vulndb_at || data.scanners?.images)} api={api} workspace={workspace} canTriage={data.can_triage} owners={owners} onSaved={saved} /> : <Skeleton lines={4} />}
      <TrendSla api={api} workspace={workspace} tick={tick} version={version} />
      {posture}
    </>}
    {tab === "misconfigurations" && posture}
    {tab === "paths" && <DataPathsView api={api} workspace={workspace} range={range} tick={tick} security={data} onWorkload={(n) => setSelected(panelTarget(n.namespace, n.name, "Deployment"))} />}
    {tab === "threats" && <>
      <div className="obs-section">
        <div className="ui-analytics-section-heading">
          <div><h3>Threat signals</h3><p className="muted">Unusual programs in this workspace's pods: shells, network or package tools, programs run from temporary directories or memory, and programs a workload never ran while it was learning.</p></div>
        </div>
        {!signals.length ? <EmptyCard icon="check" tone="ok" title="No threat signals">
          <small className="muted obs-block">{data.scanners?.threat ? "Nothing unusual in this range." : "Threat detection is not reporting for this workspace."}</small></EmptyCard> : <div className="table-wrap ui-analytics-table-shell">
          <table className="ui-analytics-table obs-table">
            <thead><tr><th>Signal</th><th>Where</th><th className="num">Times</th><th>Decision</th></tr></thead>
            <tbody>{signals.map((sig) => <tr key={sig.key} className={`obs-event-row is-${sig.state ? "info" : sig.severity === "critical" || sig.severity === "high" ? "bad" : "warn"}`}>
              <td><strong>{sig.title || sig.rule}</strong><small className="muted obs-block">{sig.severity} · {sig.rule}</small></td>
              <td><EntityLink entity={{ kind: "namespace", name: sig.namespace }} /> / <EntityLink entity={{ kind: "workload", namespace: sig.namespace, name: sig.workload }} /></td>
              <td className="num">{count(sig.count)}</td>
              <td><StateChip state={sig.state} />{data.can_triage && <Decide api={api} workspace={workspace} item={sig} onSaved={() => setVersion((n) => n + 1)} />}</td>
            </tr>)}</tbody>
          </table>
        </div>}
      </div>
      <div className="obs-section">
        <div className="ui-analytics-section-heading"><div><h3>Runtime</h3><p className="muted">Process events captured by the agent's eBPF probe in this workspace's pods and on its own hosts{data.host_events ? ` (${count(data.host_events)} on the host)` : ""}. New marks a workload that started nothing, or a host's program that did not run, in the 7 days before this range.</p>
            {named && programs.error && <p className="muted obs-block">The program names could not be read from the exec log right now. The counts are complete.</p>}
            {named && names && <p className="muted obs-block">A workload's programs come from the exec log of {namesCover(names, range)}, most often started first. A container's own health checks are counted but not logged, so a workload that runs nothing else shows none, or only the container runtime.</p>}
            {data.runtime_new_missing && <p className="muted obs-block">New marks are missing: the hub did not answer the comparison with the 7 days before this range. It refuses it while busy, and when those days hold too many workload names (often a CronJob whose every run is its own workload).</p>}</div>
          {data.runtime.length > 0 && !data.runtime_new_missing && <div className="obs-subtabs" role="tablist" aria-label="Programs shown">
            <button type="button" role="tab" aria-selected={!onlyNew} className={!onlyNew ? "active" : ""} onClick={() => setOnlyNew(false)}>All</button>
            <button type="button" role="tab" aria-selected={onlyNew} className={onlyNew ? "active" : ""} onClick={() => setOnlyNew(true)}>New ({fresh.length})</button>
          </div>}</div>
        <TimeChart title="Process events" hint="per second" series={data.activity.map((a) => ({ ...a, name: TYPE_LABELS[a.name] ?? a.name }))} rangeKey={data.range} format={(value) => value.toFixed(1)} />
        {!runtime.length ? <p className="muted obs-empty">{onlyNew ? "Every workload and host program in this range ran in the week before too." : "No process events in this range."}</p> : <div className="table-wrap ui-analytics-table-shell">
          <table className="ui-analytics-table obs-table">
            <thead><tr><th>Where</th><th>Programs</th><th className="num">Times started</th></tr></thead>
            <tbody>{runtime.map((row, index) => <tr key={index} className={row.new ? "obs-event-row is-warn" : undefined}>
              <td>{row.node ? <>host <strong><EntityLink entity={{ kind: "node", name: row.node }} /></strong></> : <>{row.workload ? <EntityLink entity={{ kind: "workload", namespace: row.namespace, name: row.workload }} /> : "-"}{row.new && !row.binary && <> <span className="obs-chip is-warn" title="Started nothing in the 7 days before this range">New</span></>}<small className="muted obs-block"><EntityLink entity={{ kind: "namespace", name: row.namespace }} /></small></>}</td>
              <td className="obs-programs-cell" data-sort={programsText(row, names)}><RuntimeProgramsCell row={row} names={names} failed={Boolean(programs.error)} range={range} />{row.new && row.binary && <> <span className="obs-chip is-warn" title="Did not run on this host in the 7 days before this range">New</span></>}</td>
              <td className="num">{count(row.execs)}</td>
            </tr>)}</tbody>
          </table>
        </div>}
      </div>
    </>}
    {tab === "decisions" && <Decisions api={api} workspace={workspace} tick={tick} version={version} canTriage={data.can_triage} onSaved={saved} />}
    {selected && <WorkloadPanel api={api} workspace={workspace} range={range} target={selected} canTriage={data.can_triage} onClose={() => setSelected(null)} />}
  </div>;
}

/** Axis labels stay short: KiB/s without the unit. */
const compact = (value: number) => (value >= 1 << 20 ? `${(value / (1 << 20)).toFixed(1)}M` : `${Math.round(value / 1024)}K`);

function rate(value: number | null): string {
  if (value === null) return "-";
  if (value >= 1 << 20) return `${(value / (1 << 20)).toFixed(1)} MiB/s`;
  return `${(value / 1024).toFixed(1)} KiB/s`;
}

/** Datadog's Network page: flows first, then per-pod traffic (phase 11.7). */
export function NetworkTab(props: TabProps) {
  const [state, setState] = useUrlFilter<{ view?: "flows" | "pods" | "dns" }>("network", {});
  const view = state.view ?? "flows";
  return <div className="obs-page">
    <Tabs value={view} onChange={(v) => setState({ view: v === "flows" ? undefined : v })} label="Network view" tabs={[["flows", "Flows"], ["pods", "Pod traffic"], ["dns", "DNS"]]} />
    {view === "flows" ? <NetworkFlowsView {...props} /> : view === "dns" ? <DnsView {...props} /> : <PodTraffic {...props} />}
  </div>;
}

/** Under a second of delay needs a decimal; the rest reads as whole milliseconds. */
const dnsLatency = (v: number | null) => (v === null ? "-" : v < 1 ? `${v.toFixed(2)} ms` : ms(v));

/** Pods ranked by how badly their DNS lookups go: failures, then unanswered queries. */
function DnsView({ api, workspace, range, tick }: TabProps) {
  const { data, error } = usePageData<ObsDns>(() => api.dns(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={6} />;
  if (!data.available || !data.pods.length) return <EmptyState kind="not-collected" what="DNS is read by the node agent's network capture from version 0.15.5." />;
  const requests = data.pods.reduce((t, p) => t + (p.requests_per_sec ?? 0), 0);
  const timeouts = data.pods.reduce((t, p) => t + (p.timeouts_per_sec ?? 0), 0);
  const failing = data.pods.filter((p) => (p.error_pct ?? 0) > 0 || (p.timeouts_per_sec ?? 0) > 0).length;
  return <div className="obs-page">
    <div className="card-grid obs-stats">
      <Stat label="DNS queries" value={`${perSecond(requests)}/s`} note={`${data.pods.length} pods`} />
      <Stat label="No answer" value={`${perSecond(timeouts)}/s`} note="no reply within 5 seconds" state={timeouts > 0 ? "warn" : undefined} />
      <Stat label="Pods with failures" value={String(failing)} state={failing ? "warn" : undefined} />
    </div>
    <div className="table-wrap ui-analytics-table-shell">
      <table className="ui-analytics-table obs-table">
        <thead><tr><th>Namespace</th><th>Pod</th><th className="num">Queries/s</th><th className="num">Failed</th><th className="num">Not found</th><th className="num">No answer/s</th><th className="num">Average time</th></tr></thead>
        <tbody>{data.pods.map((p) => <tr key={`${p.namespace}/${p.pod}`}>
          <td><EntityLink entity={{ kind: "namespace", name: p.namespace }} /></td>
          <td><EntityLink entity={{ kind: "pod", namespace: p.namespace, name: p.pod }} code /></td>
          <td className="num">{perSecond(p.requests_per_sec)}</td>
          <td className={`num${(p.error_pct ?? 0) >= 5 ? " is-bad" : p.error_pct ? " is-warn" : ""}`}>{pct(p.error_pct)}</td>
          <td className="num">{pct(p.nxdomain_pct)}</td>
          <td className={`num${p.timeouts_per_sec ? " is-warn" : ""}`}>{perSecond(p.timeouts_per_sec)}</td>
          <td className="num">{dnsLatency(p.mean_latency_ms)}</td>
        </tr>)}</tbody>
      </table>
    </div>
    <p className="muted">Failed is the share of a pod's queries the resolver could not answer (SERVFAIL, REFUSED, FORMERR or NOTIMP). Not found is NXDOMAIN, a name that does not exist; it is often normal, because pods try each search domain in turn before the real name, so a high share alone is not a fault. Averaged over the last 5 minutes, worst pods first.</p>
  </div>;
}

function PodTraffic({ api, workspace, range, tick }: TabProps) {
  const { data, error } = usePageData<ObsNetwork>(() => api.network(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={6} />;
  if (!data.pods.length) return <p className="muted obs-empty">No pod traffic for this workspace yet.</p>;
  const http = data.http_status.reduce((sum, s) => sum + s.count, 0);
  const http5xx = data.http_status.filter((s) => s.name.startsWith("5")).reduce((sum, s) => sum + s.count, 0);
  return <div className="obs-page">
    <div className="card-grid obs-stats">
      <Stat label="Inbound" value={perSecond(data.rx_bytes_per_sec)} />
      <Stat label="Outbound" value={perSecond(data.tx_bytes_per_sec)} />
      <Stat label="Interface errors" value={perSecond(data.errors_per_sec)} note="per second" state={data.errors_per_sec ? "warn" : undefined} />
      <Stat label="HTTP captured" value={`${perSecond(http)}/s`} note={http ? `${pct((100 * http5xx) / http)} 5xx` : "no SDK, from eBPF"} state={http5xx ? "warn" : undefined} />
    </div>
    <div className="obs-chart-grid">
      {data.pending?.includes("traffic") ? <><Skeleton lines={5} label="Loading inbound traffic" /><Skeleton lines={5} label="Loading outbound traffic" /></> : <>
        <TimeChart title="Inbound per pod" hint="top 10, KiB/s" series={data.receive} rangeKey={data.range} format={compact} />
        <TimeChart title="Outbound per pod" hint="top 10, KiB/s" series={data.transmit} rangeKey={data.range} format={compact} />
      </>}
    </div>
    <div className="table-wrap ui-analytics-table-shell">
      <table className="ui-analytics-table obs-table">
        <thead><tr><th>Namespace</th><th>Pod</th><th className="num">Inbound</th><th className="num">Outbound</th><th className="num">Error/s</th><th className="num">HTTP/s</th><th className="num">HTTP error</th><th className="num">Average HTTP</th></tr></thead>
        <tbody>{data.pods.map((p) => <tr key={`${p.namespace}/${p.pod}`}>
          <td><EntityLink entity={{ kind: "namespace", name: p.namespace }} /></td>
          <td><EntityLink entity={{ kind: "pod", namespace: p.namespace, name: p.pod }} code /></td>
          <td className="num">{perSecond(p.rx_bytes_per_sec)}</td>
          <td className="num">{perSecond(p.tx_bytes_per_sec)}</td>
          <td className={`num${p.errors_per_sec ? " is-warn" : ""}`}>{perSecond(p.errors_per_sec)}</td>
          <td className="num">{fixed(p.http_rps, 2)}</td>
          <td className={`num${p.http_error_pct ? " is-bad" : ""}`}>{pct(p.http_error_pct)}</td>
          <td className="num">{ms(p.http_mean_ms)}</td>
        </tr>)}</tbody>
      </table>
    </div>
    <p className="muted">Traffic from container statistics; the HTTP columns come from Pixie (eBPF) without an SDK, averaged over the last 30 seconds.</p>
  </div>;
}
